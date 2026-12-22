//! The Discord adapter: its own bot, through Discord's gateway (to read messages) and REST API (to
//! post, and to make channels and threads), with the twilight crates.
//!
//! The gateway runs on a small tokio runtime of its own and hands each message to the adapter's
//! loop; REST calls are made from the loop's thread with `Handle::block_on`.
//!
//! Gateway intents: GUILDS, GUILD_MESSAGES, DIRECT_MESSAGES and MESSAGE_CONTENT (privileged: turn
//! it on in the Developer Portal, or messages in task threads arrive without their text).

use super::{Chat, ChatSettings, Incoming, Input, PostError};
use anyhow::{anyhow, Context, Result};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use twilight_gateway::{Event, EventTypeFlags, Intents, Shard, ShardId, ShardState, StreamExt as _};
use twilight_http::error::ErrorType;
use twilight_http::request::channel::reaction::RequestReactionType;
use twilight_model::channel::message::AllowedMentions;
use twilight_model::channel::thread::AutoArchiveDuration;
use twilight_model::channel::ChannelType;
use twilight_model::id::marker::{ChannelMarker, GuildMarker, MessageMarker, UserMarker};
use twilight_model::id::Id;

/// What the bot may do, as Discord's permission bits: view channels, send messages, manage
/// channels (to make project channels), read message history, add reactions, create public threads
/// and send messages in threads.
pub const PERMISSIONS: u64 = (1 << 10) | (1 << 11) | (1 << 4) | (1 << 16) | (1 << 6) | (1 << 35) | (1 << 38);

/// The invite link for a Discord application's bot with [`PERMISSIONS`].
pub fn invite_url(application_id: &str) -> String {
    format!("https://discord.com/oauth2/authorize?client_id={application_id}&scope=bot&permissions={PERMISSIONS}")
}

pub struct Discord {
    http: Arc<twilight_http::Client>,
    rt: tokio::runtime::Handle,
    guild: Id<GuildMarker>,
    category: Option<Id<ChannelMarker>>,
}

fn id<T>(s: &str, what: &str) -> Result<Id<T>> {
    s.trim().parse::<Id<T>>().map_err(|_| anyhow!("{what} {s:?} is not a Discord id (digits)"))
}

fn post_error(e: twilight_http::Error) -> PostError {
    match e.kind() {
        ErrorType::Response { status, .. } if status.get() == 404 => PostError::Gone,
        _ => PostError::Other(anyhow!("Discord: {e}")),
    }
}

impl Discord {
    /// Connects: checks the token over REST, then starts the gateway, which sends each message to
    /// `tx`. The runtime must be kept alive for as long as the adapter runs.
    pub fn start(s: &ChatSettings, token: &str, tx: Sender<Input>) -> Result<(Discord, tokio::runtime::Runtime)> {
        // rustls needs one crypto provider for the process; a second install is harmless. ring is
        // marked deprecated (no post-quantum key exchange) in favour of aws-lc-rs, a far heavier C
        // build; classical TLS 1.3 is what Discord needs, so the lean one stays.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let guild: Id<GuildMarker> =
            id(s.server.as_deref().context("chat.server is not set: the Discord server (guild) id")?, "chat.server")?;
        let category = s.category.as_deref().map(|c| id(c, "chat.category")).transpose()?;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let http = Arc::new(twilight_http::Client::new(token.to_string()));
        let me = rt
            .block_on(async { http.current_user().await?.model().await.map_err(anyhow::Error::from) })
            .map_err(|e| anyhow!("Discord refused the bot token ({e}); check the token file (see `cb help chat`)"))?;
        let bot: Id<UserMarker> = me.id;
        eprintln!("cb chat: Discord bot {} ({bot})", me.name);
        let intents = Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::DIRECT_MESSAGES | Intents::MESSAGE_CONTENT;
        let mut shard = Shard::new(ShardId::ONE, token.to_string(), intents);
        rt.spawn(async move {
            loop {
                let Some(item) = shard.next_event(EventTypeFlags::MESSAGE_CREATE | EventTypeFlags::READY).await else {
                    let _ = tx.send(Input::Fatal(anyhow!("the Discord gateway connection ended")));
                    return;
                };
                let event = match item {
                    Ok(e) => e,
                    Err(e) => {
                        if shard.state() == ShardState::FatallyClosed {
                            let _ = tx.send(Input::Fatal(anyhow!(
                                "Discord closed the gateway for good ({e}): check the token, and that the Message Content intent is on"
                            )));
                            return;
                        }
                        eprintln!("cb chat: Discord gateway: {e}");
                        continue;
                    }
                };
                match event {
                    Event::Ready(r) => eprintln!("cb chat: Discord gateway ready ({} server(s))", r.guilds.len()),
                    Event::MessageCreate(m) => {
                        // Only the configured server, and direct messages.
                        if m.guild_id.is_some_and(|g| g != guild) {
                            continue;
                        }
                        let mentioned = m.mentions.iter().any(|u| u.id == bot);
                        let text = m.content.replace(&format!("<@{bot}>"), "").replace(&format!("<@!{bot}>"), "");
                        let name = m
                            .member
                            .as_ref()
                            .and_then(|mb| mb.nick.clone())
                            .or_else(|| m.author.global_name.clone())
                            .unwrap_or_else(|| m.author.name.clone());
                        let msg = Incoming {
                            place: m.channel_id.to_string(),
                            message: m.id.to_string(),
                            user: m.author.id.to_string(),
                            name,
                            text: text.trim().to_string(),
                            mentioned,
                            direct: m.guild_id.is_none(),
                            from_bot: m.author.bot || m.author.id == bot,
                        };
                        if tx.send(Input::Incoming(msg)).is_err() {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        });
        Ok((Discord { http, rt: rt.handle().clone(), guild, category }, rt))
    }
}

impl Chat for Discord {
    fn name(&self) -> &str {
        "discord"
    }

    fn channel(&mut self, name: &str, topic: &str) -> Result<String> {
        let http = self.http.clone();
        let (guild, category) = (self.guild, self.category);
        self.rt.block_on(async move {
            let existing = http.guild_channels(guild).await?.models().await?;
            if let Some(c) = existing.iter().find(|c| c.kind == ChannelType::GuildText && c.name.as_deref() == Some(name)) {
                return Ok(c.id.to_string());
            }
            let mut req = http.create_guild_channel(guild, name).kind(ChannelType::GuildText).topic(topic);
            if let Some(cat) = category {
                req = req.parent_id(cat);
            }
            let c = req.await.map_err(|e| anyhow!("cannot make the channel #{name} ({e}); the bot needs Manage Channels"))?.model().await?;
            eprintln!("cb chat: made channel #{name}");
            Ok::<_, anyhow::Error>(c.id.to_string())
        })
    }

    fn thread(&mut self, channel: &str, name: &str) -> Result<String> {
        let channel: Id<ChannelMarker> = id(channel, "channel")?;
        let http = self.http.clone();
        self.rt.block_on(async move {
            let t = http
                .create_thread(channel, name, ChannelType::PublicThread)
                .auto_archive_duration(AutoArchiveDuration::Week)
                .await
                .map_err(|e| anyhow!("cannot make a thread ({e}); the bot needs Create Public Threads"))?
                .model()
                .await?;
            Ok::<_, anyhow::Error>(t.id.to_string())
        })
    }

    fn post(&mut self, place: &str, text: &str, reply_to: Option<&str>) -> Result<(), PostError> {
        let channel: Id<ChannelMarker> = id(place, "channel")?;
        let reply: Option<Id<MessageMarker>> = reply_to.and_then(|r| r.parse().ok());
        let http = self.http.clone();
        // Whatever an agent writes, a post never pings @everyone, roles or users; an answer pings
        // only the person it answers.
        let mentions = AllowedMentions { replied_user: reply.is_some(), ..Default::default() };
        self.rt.block_on(async move {
            let mut req = http.create_message(channel).content(text).allowed_mentions(Some(&mentions));
            if let Some(r) = reply {
                req = req.reply(r);
            }
            req.await.map(|_| ()).map_err(post_error)
        })
    }

    fn post_user(&mut self, user: &str, text: &str) -> Result<(), PostError> {
        let user: Id<UserMarker> = id(user, "user")?;
        let http = self.http.clone();
        let dm = self.rt.block_on(async move {
            let c = http.create_private_channel(user).await.map_err(post_error)?.model().await.map_err(|e| PostError::Other(e.into()))?;
            Ok::<_, PostError>(c.id)
        })?;
        self.post(&dm.to_string(), text, None)
    }

    fn ack(&mut self, place: &str, message: &str) -> Result<()> {
        let channel: Id<ChannelMarker> = id(place, "channel")?;
        let message: Id<MessageMarker> = id(message, "message")?;
        let http = self.http.clone();
        self.rt.block_on(async move {
            let emoji = RequestReactionType::Unicode { name: "📨" };
            http.create_reaction(channel, message, &emoji).await.map_err(|e| anyhow!("Discord: {e}"))?;
            Ok::<_, anyhow::Error>(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_link_and_ids() {
        assert_eq!(PERMISSIONS, 309_237_714_000, "the number docs/chat.md gives");
        assert!(invite_url("123").ends_with("client_id=123&scope=bot&permissions=309237714000"));
        assert!(id::<GuildMarker>("123456789012345678", "chat.server").is_ok());
        assert!(id::<GuildMarker>("my server", "chat.server").is_err());
    }
}
