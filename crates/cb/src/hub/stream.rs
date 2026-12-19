//! Live events for `cb serve`: one shared Postgres `LISTEN cb_events` connection, fanned out to
//! every Server-Sent Events client through a broadcast channel. Clients never hold a database
//! connection of their own; their catch-up reads borrow one from the pool briefly.
//!
//! A notification only says "something new"; the feed then reads the new rows itself, so a missed
//! notification (a dropped connection, a burst) costs nothing but a short delay. It also polls every
//! few seconds as a safety net. Event ids come from a sequence, and a transaction that took a lower
//! id can commit after one that took a higher id, so the feed rereads a small window behind the
//! newest id it has seen and skips ids it already sent.

use super::store::{kind_matches, Actor, Event, EventFilter, HubError, Store, EVENT_COLS};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event as SseEvent, KeepAlive, KeepAliveStream, Sse};
use serde::Deserialize;
use std::collections::{BTreeSet, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;

/// How far behind the newest id the feed rereads, for transactions that commit out of order.
const WINDOW: i64 = 50;
/// The feed reads new rows at least this often, even with no notification.
const POLL: Duration = Duration::from_secs(5);
/// A keep-alive comment goes to idle clients this often; clients treat 3x this as a dead hub.
pub const KEEPALIVE: Duration = Duration::from_secs(15);
/// Rows per catch-up read.
const PAGE: i64 = 500;

#[derive(Clone)]
pub struct Feed {
    pub store: Store,
    tx: broadcast::Sender<Arc<Event>>,
    stop: watch::Receiver<bool>,
}

impl Feed {
    /// Starts the shared listener. Setting `stop` to true ends every open stream (for shutdown).
    pub fn start(store: Store, stop: watch::Receiver<bool>) -> Feed {
        let (tx, _) = broadcast::channel(1024);
        let feed = Feed { store, tx, stop };
        let f = feed.clone();
        tokio::spawn(async move { f.listen().await });
        feed
    }

    async fn listen(self) {
        let mut seen: BTreeSet<i64> = BTreeSet::new();
        let mut last: i64 = 0;
        // Start from the newest event: what came before is catch-up, read per client.
        if let Ok((max,)) = sqlx::query_as::<_, (i64,)>("select coalesce(max(id), 0) from events").fetch_one(&self.store.pool).await {
            last = max;
            if let Ok(rows) = self.read_after(last - WINDOW).await {
                seen.extend(rows.iter().map(|e| e.id));
            }
        }
        let mut listener: Option<sqlx::postgres::PgListener> = None;
        let mut stop = self.stop.clone();
        loop {
            if listener.is_none() {
                match sqlx::postgres::PgListener::connect_with(&self.store.pool).await {
                    Ok(mut l) => match l.listen("cb_events").await {
                        Ok(()) => listener = Some(l),
                        Err(e) => eprintln!("cb serve: event feed: cannot LISTEN: {e}"),
                    },
                    Err(e) => eprintln!("cb serve: event feed: cannot connect to LISTEN: {e}"),
                }
            }
            let wait = async {
                match listener.as_mut() {
                    Some(l) => l.recv().await.map(|_| ()).map_err(|e| e.to_string()),
                    None => {
                        tokio::time::sleep(POLL).await;
                        Ok(())
                    }
                }
            };
            tokio::select! {
                r = tokio::time::timeout(POLL, wait) => {
                    if let Ok(Err(e)) = r {
                        eprintln!("cb serve: event feed: lost LISTEN ({e}); reconnecting, polling meanwhile");
                        listener = None;
                    }
                }
                _ = stop.changed() => return,
            }
            if *self.stop.borrow() {
                return;
            }
            // Read everything new, a page at a time.
            loop {
                let rows = match self.read_after(last - WINDOW).await {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("cb serve: event feed: {e}");
                        break;
                    }
                };
                let full = rows.len() as i64 >= PAGE;
                for e in rows {
                    if seen.insert(e.id) {
                        last = last.max(e.id);
                        // No receivers is fine: nobody is streaming.
                        let _ = self.tx.send(Arc::new(e));
                    }
                }
                let floor = last - WINDOW;
                seen = seen.split_off(&floor);
                if !full {
                    break;
                }
            }
        }
    }

    async fn read_after(&self, after: i64) -> Result<Vec<Event>, sqlx::Error> {
        sqlx::query_as(&format!("select {EVENT_COLS} from events where id > $1 order by id limit $2"))
            .bind(after)
            .bind(PAGE)
            .fetch_all(&self.store.pool)
            .await
    }
}

#[derive(Debug, Default, Deserialize, Clone)]
pub struct StreamQuery {
    /// Send stored events after this id first, then live ones. Without it (and without a
    /// Last-Event-ID header) only new events are sent.
    pub after: Option<i64>,
    /// A kind (log), a family (work.* or work), or none for all.
    pub kind: Option<String>,
    pub work: Option<String>,
    pub task: Option<String>,
}

impl StreamQuery {
    fn matches(&self, actor: &Actor, e: &Event) -> bool {
        actor.may_read(&e.sensitivity)
            && kind_matches(self.kind.as_deref(), &e.kind)
            && self.work.as_ref().is_none_or(|w| e.work.as_ref() == Some(w))
            && self.task.as_ref().is_none_or(|t| e.task.as_ref() == Some(t))
    }
}

fn sse(e: &Event) -> SseEvent {
    SseEvent::default().id(e.id.to_string()).data(serde_json::to_string(e).unwrap_or_default())
}

/// `GET /v1/events/stream`: Server-Sent Events. Each event is `id: <id>` plus `data: <event JSON>`;
/// the comment `: caught-up` marks the end of catch-up, and `: keep-alive` comes when idle.
pub async fn handler(
    State(feed): State<Feed>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Result<Sse<KeepAliveStream<ReceiverStream<Result<SseEvent, Infallible>>>>, HubError> {
    let actor = super::serve::auth(&feed.store, &headers).await?;
    let after = q.after.or_else(|| headers.get("last-event-id").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok()));
    // Subscribe before catching up, so nothing falls between the two.
    let mut live = feed.tx.subscribe();
    let start = match after {
        Some(a) => a,
        None => {
            let (max,): (i64,) = sqlx::query_as("select coalesce(max(id), 0) from events").fetch_one(&feed.store.pool).await?;
            max
        }
    };
    let (out, rx) = mpsc::channel::<Result<SseEvent, Infallible>>(256);
    let mut stop = feed.stop.clone();
    tokio::spawn(async move {
        let mut sent: HashSet<i64> = HashSet::new();
        let mut last = start;
        if after.is_some() && !catch_up(&feed.store, &actor, &q, &mut last, &mut sent, &out).await {
            return;
        }
        if out.send(Ok(SseEvent::default().comment("caught-up"))).await.is_err() {
            return;
        }
        loop {
            tokio::select! {
                r = live.recv() => match r {
                    Ok(e) => {
                        if e.id <= start || sent.contains(&e.id) || !q.matches(&actor, &e) {
                            continue;
                        }
                        last = last.max(e.id);
                        if out.send(Ok(sse(&e))).await.is_err() {
                            return;
                        }
                    }
                    // This client fell behind the broadcast buffer: read what it missed from the table.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !catch_up(&feed.store, &actor, &q, &mut last, &mut sent, &out).await {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                _ = out.closed() => return,
                _ = stop.changed() => return,
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::new().interval(KEEPALIVE).text("keep-alive")))
}

/// Sends stored events after `last` that match. False when the client went away or the read failed.
async fn catch_up(
    store: &Store,
    actor: &Actor,
    q: &StreamQuery,
    last: &mut i64,
    sent: &mut HashSet<i64>,
    out: &mpsc::Sender<Result<SseEvent, Infallible>>,
) -> bool {
    loop {
        let f = EventFilter { since: Some(*last), kind: q.kind.clone(), work: q.work.clone(), task: q.task.clone(), limit: Some(PAGE) };
        let rows = match store.events(actor, f).await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("cb serve: event stream catch-up: {e}");
                return false;
            }
        };
        let full = rows.len() as i64 >= PAGE;
        for e in &rows {
            *last = (*last).max(e.id);
            if sent.insert(e.id) && out.send(Ok(sse(e))).await.is_err() {
                return false;
            }
        }
        if !full {
            return true;
        }
    }
}
