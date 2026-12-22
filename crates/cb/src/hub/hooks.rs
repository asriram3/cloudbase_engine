//! Incoming webhooks: `cb serve`'s second, optional listener (`hub.hooks.listen`). It serves only
//! `POST /hooks/<name>`, so it alone can be exposed publicly through a reverse proxy, while the hub's
//! API stays on the private network.
//!
//! Each hook is an entry in the base, `workflows/hooks/<name>.md` (type `hook`): how calls are
//! checked (`verify`: github, hmac or bearer), the event kind it becomes, its sensitivity, limits and
//! whether it is enabled. Its secret is the file `secrets/hooks/<name>`, never an entry or a setting.
//! Both are read on every call, so editing an entry or rotating a secret needs no restart.
//!
//! What a caller can learn is kept to the status code: 404 for a hook that does not exist or is
//! disabled (the same answer for both), 401 for a bad signature or token, 413 for a body over the
//! limit, 429 when a hook is called too often, 202 when the call became an event.

use super::store::Store;
use super::valid_id;
use axum::body::{to_bytes, Body};
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use hmac::{KeyInit, Mac};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Where hook entries live in a base.
pub const HOOKS_DIR: &str = "workflows/hooks";
/// Where their secrets live in a base, one file per hook.
pub const SECRETS_DIR: &str = "secrets/hooks";
pub const DEFAULT_MAX_BODY: usize = 1024 * 1024;
pub const DEFAULT_RATE: &str = "60/m";
/// The most of a payload an event keeps.
const MAX_DATA: usize = 4096;
/// The longest text value kept from a payload.
const MAX_TEXT: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verify {
    /// GitHub's `X-Hub-Signature-256: sha256=<hex HMAC-SHA256 of the body>`.
    Github,
    /// An HMAC-SHA256 of the body, in hex, in a header of the hook's choosing.
    Hmac,
    /// `Authorization: Bearer <secret>`.
    Bearer,
}

impl Verify {
    pub fn name(&self) -> &'static str {
        match self {
            Verify::Github => "github",
            Verify::Hmac => "hmac",
            Verify::Bearer => "bearer",
        }
    }
}

/// A calls-per-period limit, e.g. 60/m.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rate {
    pub calls: u32,
    pub per_secs: u32,
}

impl Rate {
    pub fn parse(t: &str) -> Result<Rate, String> {
        let err = || format!("rate {t:?} must be calls per period, such as 60/m, 10/s or 500/h");
        let (n, unit) = t.trim().split_once('/').ok_or_else(err)?;
        let calls: u32 = n.trim().parse().map_err(|_| err())?;
        let per_secs = match unit.trim() {
            "s" => 1,
            "m" => 60,
            "h" => 3600,
            "d" => 86400,
            _ => return Err(err()),
        };
        if calls == 0 {
            return Err(err());
        }
        Ok(Rate { calls, per_secs })
    }
}

/// 1048576, 512k or 2m (bytes, KiB, MiB).
pub fn parse_size(t: &str) -> Result<usize, String> {
    let t = t.trim().to_lowercase();
    let err = || format!("size {t:?} must be bytes, or a number with k or m, such as 512k");
    let (num, mult) = match t.strip_suffix('k').or_else(|| t.strip_suffix("kb")) {
        Some(n) => (n, 1024),
        None => match t.strip_suffix('m').or_else(|| t.strip_suffix("mb")) {
            Some(n) => (n, 1024 * 1024),
            None => (t.as_str(), 1),
        },
    };
    let n: usize = num.trim().parse().map_err(|_| err())?;
    if n == 0 {
        return Err(err());
    }
    Ok(n * mult)
}

/// Defaults for hooks that set no limits of their own (`hub.hooks.max_body`, `hub.hooks.rate`).
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_body: usize,
    pub rate: Rate,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_body: DEFAULT_MAX_BODY, rate: Rate::parse(DEFAULT_RATE).expect("default rate parses") }
    }
}

/// One hook, read from its entry.
#[derive(Debug, Clone)]
pub struct Hook {
    pub name: String,
    pub verify: Verify,
    pub enabled: bool,
    /// The event kind each accepted call becomes; always `hook.` something (default `hook.<name>`).
    pub event: String,
    pub sensitivity: String,
    /// For verify: hmac, the header holding the signature (default X-Signature).
    pub header: String,
    /// For verify: hmac, text before the hex signature, such as `sha256=`.
    pub prefix: String,
    pub max_body: usize,
    pub rate: Rate,
    /// A project code: the chat adapter posts the hook's events in that project's channel.
    pub project: Option<String>,
    /// A task id the events belong to.
    pub task: Option<String>,
    /// For GitHub: only these event types (X-GitHub-Event) become events; others are accepted and dropped.
    pub events: Vec<String>,
    /// JSON pointers (e.g. /repository/full_name) of payload fields to keep in the event.
    pub keep: Vec<String>,
}

/// Reads `workflows/hooks/<name>.md`. Ok(None) when there is no such file.
pub fn load(base: &Path, name: &str, limits: &Limits, default_sensitivity: &str) -> Result<Option<Hook>, String> {
    if !valid_id(name) {
        return Ok(None);
    }
    let path = base.join(HOOKS_DIR).join(format!("{name}.md"));
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
    parse(name, &text, limits, default_sensitivity).map(Some)
}

pub fn parse(name: &str, text: &str, limits: &Limits, default_sensitivity: &str) -> Result<Hook, String> {
    let (front, _) = crate::entries::split(text)?;
    let front = front.ok_or("no front matter")?;
    let get = |k: &str| front.get(k);
    let text_of = |k: &str| get(k).and_then(crate::config::value_to_plain);
    if text_of("type").as_deref() != Some("hook") {
        return Err("its type is not hook".into());
    }
    let verify = match text_of("verify").as_deref() {
        Some("github") => Verify::Github,
        Some("hmac") => Verify::Hmac,
        Some("bearer") => Verify::Bearer,
        Some(v) => return Err(format!("verify {v:?} must be github, hmac or bearer")),
        None => return Err("verify is not set (github, hmac or bearer)".into()),
    };
    let enabled = match get("enabled") {
        None => false,
        Some(v) => v.as_bool().ok_or("enabled must be true or false")?,
    };
    let event = text_of("event").unwrap_or_else(|| format!("hook.{name}"));
    if !event.starts_with("hook.") || !event.split('.').all(valid_id) {
        return Err(format!("event {event:?} must be hook.<words>, e.g. hook.github-push"));
    }
    let sensitivity = text_of("sensitivity").unwrap_or_else(|| default_sensitivity.to_string());
    if !super::store::LEVELS.contains(&sensitivity.as_str()) {
        return Err(format!("sensitivity {sensitivity:?} must be open, personal or private"));
    }
    let max_body = match text_of("max_body") {
        Some(t) => parse_size(&t)?,
        None => limits.max_body,
    };
    let rate = match text_of("rate") {
        Some(t) => Rate::parse(&t)?,
        None => limits.rate,
    };
    let id_field = |k: &str| -> Result<Option<String>, String> {
        match text_of(k) {
            Some(v) => {
                let v = v.trim_start_matches("[[").trim_end_matches("]]").to_string();
                if valid_id(&v) {
                    Ok(Some(v))
                } else {
                    Err(format!("{k} {v:?} must be an id"))
                }
            }
            None => Ok(None),
        }
    };
    let list = |k: &str| -> Vec<String> {
        get(k).and_then(|v| v.as_sequence()).map(|s| s.iter().filter_map(crate::config::value_to_plain).collect()).unwrap_or_default()
    };
    Ok(Hook {
        name: name.to_string(),
        verify,
        enabled,
        event,
        sensitivity,
        header: text_of("header").unwrap_or_else(|| "X-Signature".into()),
        prefix: text_of("prefix").unwrap_or_default(),
        max_body,
        rate,
        project: id_field("project")?,
        task: id_field("task")?,
        events: list("events"),
        keep: list("keep"),
    })
}

/// Every hook entry in the base, by name, read or with the reason it cannot be: for `cb doctor`.
pub fn list(base: &Path, limits: &Limits, default_sensitivity: &str) -> Vec<(String, Result<Hook, String>)> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(base.join(HOOKS_DIR)) else { return out };
    for f in dir.flatten() {
        let p = f.path();
        let (Some(stem), Some("md")) = (p.file_stem().and_then(|s| s.to_str()), p.extension().and_then(|s| s.to_str())) else {
            continue;
        };
        let r = match std::fs::read_to_string(&p) {
            Ok(t) if valid_id(stem) => parse(stem, &t, limits, default_sensitivity),
            Ok(_) => Err("its file name is not a valid hook name (lowercase letters, digits and dashes)".into()),
            Err(e) => Err(e.to_string()),
        };
        out.push((stem.to_string(), r));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub fn secret_path(base: &Path, name: &str) -> PathBuf {
    base.join(SECRETS_DIR).join(name)
}

/// The hook's secret, trimmed; None when the file is missing or empty.
pub fn secret(base: &Path, name: &str) -> Option<Vec<u8>> {
    let t = std::fs::read_to_string(secret_path(base, name)).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.as_bytes().to_vec())
}

fn header<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// Compares in time that depends only on the lengths, so a caller learns nothing from timing.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hmac_matches(secret: &[u8], body: &[u8], hex_sig: &str) -> bool {
    let Ok(sig) = hex::decode(hex_sig.trim()) else { return false };
    let Ok(mut mac) = hmac::Hmac::<Sha256>::new_from_slice(secret) else { return false };
    mac.update(body);
    // verify_slice compares in constant time.
    mac.verify_slice(&sig).is_ok()
}

/// Whether the call carries the hook's signature or token.
pub fn verify(hook: &Hook, headers: &HeaderMap, body: &[u8], secret: &[u8]) -> bool {
    match hook.verify {
        Verify::Github => match header(headers, "x-hub-signature-256").and_then(|s| s.strip_prefix("sha256=")) {
            Some(sig) => hmac_matches(secret, body, sig),
            None => false,
        },
        Verify::Hmac => match header(headers, &hook.header).and_then(|s| s.strip_prefix(hook.prefix.as_str())) {
            Some(sig) => hmac_matches(secret, body, sig),
            None => false,
        },
        Verify::Bearer => match header(headers, "authorization").and_then(|s| s.strip_prefix("Bearer ")) {
            // Hashing both sides first makes the comparison independent of the token's length.
            Some(t) => ct_eq(&Sha256::digest(t.trim().as_bytes()), &Sha256::digest(secret)),
            None => false,
        },
    }
}

fn short(v: &Value) -> Option<Value> {
    match v {
        Value::String(s) => {
            let first = s.lines().next().unwrap_or("");
            let mut t: String = first.chars().take(MAX_TEXT).collect();
            if t.len() < s.len() {
                t.push('…');
            }
            Some(Value::String(t))
        }
        Value::Number(_) | Value::Bool(_) => Some(v.clone()),
        _ => None,
    }
}

/// The small part of a payload an event keeps: the hook's `keep` pointers, or for GitHub the event
/// type, repository, ref, sender and what the event is about, or else the payload's top-level
/// plain values. Long text is cut to its first line and 300 characters, and the whole to 4 KiB.
pub fn summarize(hook: &Hook, headers: &HeaderMap, body: &[u8]) -> Value {
    let mut out = Map::new();
    let payload: Option<Value> = serde_json::from_slice(body).ok();
    if hook.verify == Verify::Github {
        if let Some(e) = header(headers, "x-github-event") {
            out.insert("github_event".into(), json!(e));
        }
        if let Some(d) = header(headers, "x-github-delivery") {
            out.insert("delivery".into(), json!(d));
        }
    }
    if let Some(p) = &payload {
        let pointers: Vec<(&str, &str)> = if !hook.keep.is_empty() {
            hook.keep.iter().map(|k| (k.as_str(), k.as_str())).collect()
        } else if hook.verify == Verify::Github {
            vec![
                ("action", "/action"),
                ("repository", "/repository/full_name"),
                ("ref", "/ref"),
                ("sender", "/sender/login"),
                ("compare", "/compare"),
                ("head", "/head_commit/id"),
                ("message", "/head_commit/message"),
                ("number", "/pull_request/number"),
                ("title", "/pull_request/title"),
                ("url", "/pull_request/html_url"),
                ("issue", "/issue/number"),
                ("issue_title", "/issue/title"),
                ("conclusion", "/workflow_run/conclusion"),
                ("workflow", "/workflow_run/name"),
            ]
        } else {
            Vec::new()
        };
        if pointers.is_empty() {
            if let Value::Object(m) = p {
                for (k, v) in m.iter().take(20) {
                    if let Some(v) = short(v) {
                        out.insert(k.chars().take(60).collect(), v);
                    }
                }
            }
        } else {
            for (name, ptr) in pointers {
                if let Some(v) = p.pointer(ptr).and_then(short) {
                    out.insert(name.trim_start_matches('/').replace('/', "."), v);
                }
            }
            if hook.verify == Verify::Github {
                if let Some(n) = p.get("commits").and_then(Value::as_array).map(Vec::len) {
                    out.insert("commits".into(), json!(n));
                }
            }
        }
    } else {
        out.insert("bytes".into(), json!(body.len()));
        if let Some(ct) = header(headers, "content-type") {
            out.insert("content_type".into(), json!(ct.chars().take(100).collect::<String>()));
        }
    }
    let mut v = Value::Object(out);
    if v.to_string().len() > MAX_DATA {
        v = json!({ "truncated": true, "bytes": body.len() });
    }
    if let Some(p) = &hook.project {
        v["project"] = json!(p);
    }
    v
}

/// Token buckets, one per hook: each holds up to `calls` and refills at calls/per_secs.
#[derive(Default)]
pub struct Limiter {
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl Limiter {
    /// Takes one call from the hook's bucket. Err(seconds until the next call is allowed) when empty.
    pub fn take(&self, name: &str, rate: Rate, now: Instant) -> Result<(), u64> {
        let cap = rate.calls as f64;
        let per_sec = cap / rate.per_secs as f64;
        let mut b = self.buckets.lock().unwrap();
        let (tokens, at) = b.entry(name.to_string()).or_insert((cap, now));
        *tokens = (*tokens + now.saturating_duration_since(*at).as_secs_f64() * per_sec).min(cap);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - *tokens) / per_sec).ceil().max(1.0) as u64)
        }
    }
}

#[derive(Clone)]
pub struct HooksState {
    pub store: Store,
    /// The base the hooks and their secrets are read from.
    pub base: PathBuf,
    pub limits: Limits,
    pub default_sensitivity: String,
    pub limiter: Arc<Limiter>,
}

fn answer(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

pub fn router(state: HooksState) -> Router {
    Router::new().route("/hooks/{name}", post(handle)).fallback(|| async { answer(StatusCode::NOT_FOUND, "not found") }).with_state(state)
}

async fn handle(State(st): State<HooksState>, UrlPath(name): UrlPath<String>, headers: HeaderMap, body: Body) -> Response {
    let not_found = || answer(StatusCode::NOT_FOUND, "no such hook");
    let hook = match load(&st.base, &name, &st.limits, &st.default_sensitivity) {
        Ok(Some(h)) if h.enabled => h,
        Ok(_) => return not_found(),
        Err(e) => {
            eprintln!("cb serve: hook {name}: its entry cannot be read ({e}); answering 404");
            return not_found();
        }
    };
    let Some(secret) = secret(&st.base, &hook.name) else {
        eprintln!("cb serve: hook {name}: no secret in {SECRETS_DIR}/{name}; answering 404");
        return not_found();
    };
    let declared = header(&headers, "content-length").and_then(|l| l.parse::<usize>().ok());
    if declared.is_some_and(|l| l > hook.max_body) {
        return answer(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
    }
    let Ok(body) = to_bytes(body, hook.max_body).await else {
        return answer(StatusCode::PAYLOAD_TOO_LARGE, "body too large");
    };
    if !verify(&hook, &headers, &body, &secret) {
        eprintln!("cb serve: hook {name}: refused a call with a bad signature or token");
        return answer(StatusCode::UNAUTHORIZED, "signature or token does not match");
    }
    // Only verified calls count against the limit, so a stranger cannot use it up and lock the real sender out.
    if let Err(wait) = st.limiter.take(&hook.name, hook.rate, Instant::now()) {
        let mut r = answer(StatusCode::TOO_MANY_REQUESTS, "too many calls; slow down");
        r.headers_mut().insert("retry-after", wait.into());
        return r;
    }
    let data = summarize(&hook, &headers, &body);
    if hook.verify == Verify::Github && !hook.events.is_empty() {
        let ev = header(&headers, "x-github-event").unwrap_or("");
        if !hook.events.iter().any(|e| e == ev) {
            return (StatusCode::ACCEPTED, Json(json!({ "ok": true, "ignored": true }))).into_response();
        }
    }
    match st.store.record_hook(&hook.name, &hook.event, hook.task.as_deref(), data, &hook.sensitivity).await {
        Ok(_) => (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response(),
        Err(e) => {
            eprintln!("cb serve: hook {name}: cannot record the event: {e}");
            answer(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "---\nid: gh\ntype: hook\ntitle: GitHub\ncreated: 2026-01-01\nupdated: 2026-01-01\nverify: github\nenabled: true\nevent: hook.github-push\nsensitivity: open\nrate: 2/m\nmax_body: 1k\nproject: \"[[base]]\"\nevents: [push]\n---\n";

    fn hook() -> Hook {
        parse("gh", ENTRY, &Limits::default(), "personal").unwrap()
    }

    #[test]
    fn entries_parse_with_defaults_and_checks() {
        let h = hook();
        assert_eq!(h.verify, Verify::Github);
        assert!(h.enabled);
        assert_eq!(h.event, "hook.github-push");
        assert_eq!(h.max_body, 1024);
        assert_eq!(h.rate, Rate { calls: 2, per_secs: 60 });
        assert_eq!(h.project.as_deref(), Some("base"));
        let plain = parse("x", "---\ntype: hook\nverify: bearer\n---\n", &Limits::default(), "personal").unwrap();
        assert!(!plain.enabled, "a hook is off until enabled");
        assert_eq!(plain.event, "hook.x");
        assert_eq!(plain.sensitivity, "personal");
        assert!(parse("x", "---\ntype: hook\nverify: md5\n---\n", &Limits::default(), "open").is_err());
        assert!(parse("x", "---\ntype: hook\nverify: bearer\nevent: work.done\n---\n", &Limits::default(), "open")
            .unwrap_err()
            .contains("hook."));
        assert!(parse("x", "---\ntype: note\nverify: bearer\n---\n", &Limits::default(), "open").is_err());
        assert_eq!(parse_size("512k").unwrap(), 512 * 1024);
        assert_eq!(parse_size("2m").unwrap(), 2 * 1024 * 1024);
        assert!(parse_size("lots").is_err());
        assert!(Rate::parse("0/m").is_err() && Rate::parse("5").is_err());
    }

    #[test]
    fn github_signatures() {
        // The example from GitHub's documentation on validating webhook deliveries.
        let secret = b"It's a Secret to Everybody";
        let body = b"Hello, World!";
        let mut h = HeaderMap::new();
        h.insert("x-hub-signature-256", "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17".parse().unwrap());
        assert!(verify(&hook(), &h, body, secret));
        assert!(!verify(&hook(), &h, b"Hello, World?", secret));
        assert!(!verify(&hook(), &h, body, b"another secret"));
        h.insert("x-hub-signature-256", "sha256=zz".parse().unwrap());
        assert!(!verify(&hook(), &h, body, secret));
        assert!(!verify(&hook(), &HeaderMap::new(), body, secret));
    }

    #[test]
    fn hmac_and_bearer() {
        let mut hm = hook();
        hm.verify = Verify::Hmac;
        hm.header = "X-Sig".into();
        hm.prefix = "v1=".into();
        let mut mac = hmac::Hmac::<Sha256>::new_from_slice(b"s3cret").unwrap();
        mac.update(b"{}");
        let sig = hex::encode(mac.finalize().into_bytes());
        let mut h = HeaderMap::new();
        h.insert("x-sig", format!("v1={sig}").parse().unwrap());
        assert!(verify(&hm, &h, b"{}", b"s3cret"));
        h.insert("x-sig", sig.parse().unwrap());
        assert!(!verify(&hm, &h, b"{}", b"s3cret"), "the prefix is required");

        let mut b = hook();
        b.verify = Verify::Bearer;
        let mut h = HeaderMap::new();
        h.insert("authorization", "Bearer tok".parse().unwrap());
        assert!(verify(&b, &h, b"", b"tok"));
        assert!(!verify(&b, &h, b"", b"tok2"));
        assert!(ct_eq(b"abc", b"abc") && !ct_eq(b"abc", b"abd") && !ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn payloads_are_kept_small() {
        let mut h = HeaderMap::new();
        h.insert("x-github-event", "push".parse().unwrap());
        let body = json!({
            "ref": "refs/heads/main",
            "repository": { "full_name": "someone/project", "private": true },
            "sender": { "login": "someone" },
            "head_commit": { "id": "abc123", "message": format!("Fix the parser\n\n{}", "x".repeat(5000)) },
            "commits": [{}, {}],
        });
        let d = summarize(&hook(), &h, body.to_string().as_bytes());
        assert_eq!(d["github_event"], "push");
        assert_eq!(d["repository"], "someone/project");
        assert_eq!(d["message"], "Fix the parser…");
        assert_eq!(d["commits"], 2);
        assert_eq!(d["project"], "base");
        let mut generic = hook();
        generic.verify = Verify::Bearer;
        generic.project = None;
        let d = summarize(&generic, &HeaderMap::new(), br#"{"state":"arrived","place":{"lat":1},"note":"hi"}"#);
        assert_eq!(d, json!({ "state": "arrived", "note": "hi" }));
        let d = summarize(&generic, &HeaderMap::new(), b"not json");
        assert_eq!(d["bytes"], 8);
        generic.keep = vec!["/place/lat".into()];
        assert_eq!(summarize(&generic, &HeaderMap::new(), br#"{"place":{"lat":1}}"#), json!({ "place.lat": 1 }));
    }

    #[test]
    fn rate_limits_refill() {
        let l = Limiter::default();
        let r = Rate { calls: 2, per_secs: 60 };
        let t = Instant::now();
        assert!(l.take("a", r, t).is_ok());
        assert!(l.take("a", r, t).is_ok());
        assert_eq!(l.take("a", r, t), Err(30));
        assert!(l.take("b", r, t).is_ok(), "each hook has its own bucket");
        assert!(l.take("a", r, t + std::time::Duration::from_secs(31)).is_ok());
    }
}
