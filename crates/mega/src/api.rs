//! MEGA's API: a POST of a JSON array of commands to `/cs`, answered by an array of results
//! where a negative number is that command's error. The whole answer can also be a single
//! number (`-3`: busy, ask again), and since 2024 a login can be refused with HTTP 402 and an
//! `X-Hashcash` challenge to solve first (see [`crate::hashcash`]).

use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use openexplorer_i18n::{t, tr};
use serde_json::Value;

use crate::Result;
use crate::hashcash::Challenge;

/// Where the API answers.
pub const API: &str = "https://g.api.mega.co.nz";

/// A command that failed: MEGA's error code, or what went wrong on the way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    Code(i64),
    Other(String),
}

impl Fail {
    pub fn text(&self) -> String {
        match self {
            Fail::Code(c) => error_text(*c),
            Fail::Other(e) => e.clone(),
        }
    }
}

impl From<Fail> for String {
    fn from(f: Fail) -> String {
        f.text()
    }
}

// MEGA's error codes (the SDK's `error` enum).
pub const EAGAIN: i64 = -3;
pub const ERATELIMIT: i64 = -4;
pub const EFAILED: i64 = -5;
pub const ETOOMANY: i64 = -6;
pub const ENOENT: i64 = -9;
pub const EACCESS: i64 = -11;
pub const EEXIST: i64 = -12;
pub const EKEY: i64 = -14;
pub const ESID: i64 = -15;
pub const EBLOCKED: i64 = -16;
pub const EOVERQUOTA: i64 = -17;
pub const ETEMPUNAVAIL: i64 = -18;
pub const EMFAREQUIRED: i64 = -26;

/// An error code in the user's words.
pub fn error_text(code: i64) -> String {
    match code {
        -1 => t!("mega.mega_had_an_internal_error").into(),
        -2 => t!("mega.mega_turned_the_request_down").into(),
        EAGAIN | ETEMPUNAVAIL => t!("mega.mega_is_busy_right_now").into(),
        ERATELIMIT | ETOOMANY => t!("mega.too_many_requests_to_mega").into(),
        EFAILED => t!("mega.mega_couldnt_do_that").into(),
        -8 => t!("mega.the_mega_link_or_session").into(),
        ENOENT => t!("mega.not_found_on_mega_the").into(),
        -10 => t!("mega.mega_refused_that_would_make").into(),
        EACCESS => t!("mega.no_permission_for_that_on").into(),
        EEXIST => t!("mega.that_already_exists_on_mega").into(),
        -13 => t!("mega.the_request_to_mega_was").into(),
        EKEY => t!("mega.the_encryption_key_doesnt_match").into(),
        ESID => t!("mega.the_mega_session_is_no").into(),
        EBLOCKED => t!("mega.the_account_or_the_file").into(),
        EOVERQUOTA => t!("mega.out_of_storage_or_transfer").into(),
        -19 => t!("mega.too_many_connections_to_mega").into(),
        -24 => t!("mega.the_upload_would_go_over").into(),
        EMFAREQUIRED => t!("mega.this_account_uses_two_factor").into(),
        -29 => t!("mega.the_mega_account_is_locked").into(),
        c => tr!("mega.mega_answered_with_error_code", code = c),
    }
}

/// Where request timings and events go: the app points it at its log.
static LOG: RwLock<Option<fn(&str)>> = RwLock::new(None);

pub fn set_log(f: fn(&str)) {
    *LOG.write().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

pub(crate) fn log(line: &str) {
    if let Some(f) = *LOG.read().unwrap_or_else(|e| e.into_inner()) {
        f(line);
    }
}

/// The connection to the API of one session.
pub struct Api {
    agent: ureq::Agent,
    base: String,
    seq: AtomicU64,
    sid: RwLock<Option<String>>,
    /// Turned on to stop a hashcash search midway (the dialog was closed).
    pub stop: AtomicBool,
    /// How many times a request that didn't reach MEGA is sent again.
    retries: u32,
}

impl Default for Api {
    fn default() -> Api {
        Api::new(API)
    }
}

/// An agent that hands back error statuses instead of failing, so the 402 challenge and MEGA's
/// bodies can be read.
/// The one agent every upload and download shares, so their connections to MEGA's storage
/// servers are kept and used again (a file often goes to a server an earlier one went to):
/// each transfer opening its own, a file of 512 KiB took 2 s to send, against 0.65 s over a
/// connection already open.
pub(crate) fn transfers() -> ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT
        .get_or_init(|| {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(30)))
                .timeout_recv_response(Some(Duration::from_secs(120)))
                .timeout_per_read(Some(Duration::from_secs(120)))
                .max_idle_connections(64)
                .max_idle_connections_per_host(16)
                .user_agent("OpenExplorer")
                .build()
                .into()
        })
        .clone()
}

pub(crate) fn agent(read: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(read))
        .timeout_per_read(Some(read))
        .user_agent("OpenExplorer")
        .build()
        .into()
}

impl Api {
    pub fn new(base: &str) -> Api {
        let seq = u64::from_le_bytes(crate::crypto::random::<8>()) >> 34;
        Api { agent: agent(Duration::from_secs(180)), base: base.trim_end_matches('/').to_string(), seq: AtomicU64::new(seq), sid: RwLock::new(None), stop: AtomicBool::new(false), retries: 3 }
    }

    /// An API that gives up at once when MEGA can't be reached, for tests without a network.
    #[cfg(test)]
    pub(crate) fn unreachable() -> Api {
        Api { retries: 0, ..Api::new("http://127.0.0.1:9") }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn set_sid(&self, sid: Option<String>) {
        *self.sid.write().unwrap_or_else(|e| e.into_inner()) = sid;
    }

    pub fn sid(&self) -> Option<String> {
        self.sid.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sends `cmds` and gives each command's result, its error as a negative number in place.
    /// Sends again when MEGA is busy, and solves a login's hashcash challenge.
    pub fn batch(&self, cmds: &[Value]) -> std::result::Result<Vec<Value>, Fail> {
        self.batch_with(cmds, &[])
    }

    pub fn batch_with(&self, cmds: &[Value], query: &[(&str, &str)]) -> std::result::Result<Vec<Value>, Fail> {
        let what = cmds.iter().filter_map(|c| c.get("a").and_then(Value::as_str)).collect::<Vec<_>>().join(",");
        let body = serde_json::to_vec(cmds).expect("commands are JSON");
        let mut delay = Duration::from_millis(250);
        let mut hashcash: Option<String> = None;
        let mut solved = 0;
        // The same id for every try: MEGA ties a retry (and a solved challenge) to it.
        let id = self.seq.fetch_add(1, Ordering::Relaxed).to_string();
        for attempt in 0..8 {
            if attempt > 0 && hashcash.is_none() {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_secs(16));
            }
            let started = Instant::now();
            let sid = self.sid();
            let mut req = self.agent.post(format!("{}/cs", self.base)).query("id", &id).header("Content-Type", "application/json");
            if let Some(sid) = &sid {
                req = req.query("sid", sid);
            }
            for (k, v) in query {
                req = req.query(*k, *v);
            }
            if let Some(h) = hashcash.take() {
                req = req.header("X-Hashcash", &h);
            }
            let mut resp = match req.send(&body[..]) {
                Ok(r) => r,
                Err(e) => {
                    log(&format!("MEGA {what} falhou em {} ms: {e}", started.elapsed().as_millis()));
                    if attempt < self.retries {
                        continue;
                    }
                    return Err(Fail::Other(tr!("mega.no_connection_to_mega_error", error = e)));
                }
            };
            let status = resp.status().as_u16();
            if status == 402
                && let Some(c) = resp.headers().get("X-Hashcash").and_then(|v| v.to_str().ok()).and_then(Challenge::parse)
                && solved < 3
            {
                solved += 1;
                let t0 = Instant::now();
                let Some(h) = c.solve(&self.stop) else {
                    return Err(Fail::Other(t!("mega.mega_asked_for_a_security").into()));
                };
                log(&format!("MEGA {what}: hashcash (facilidade {}) resolvido em {} ms", c.easiness, t0.elapsed().as_millis()));
                hashcash = Some(h);
                continue;
            }
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            log(&format!("MEGA {what} {status} em {} ms", started.elapsed().as_millis()));
            if status == 500 || status == 503 {
                continue;
            }
            if status != 200 {
                return Err(Fail::Other(tr!("mega.mega_answered_http_status", status)));
            }
            let value: Value = serde_json::from_str(&text).map_err(|e| Fail::Other(tr!("mega.unexpected_answer_from_mega_error", error = e)))?;
            match value {
                Value::Number(n) => {
                    let code = n.as_i64().unwrap_or(-1);
                    if matches!(code, EAGAIN | ERATELIMIT | ETOOMANY) {
                        continue;
                    }
                    if code == 0 {
                        return Ok(vec![Value::from(0); cmds.len()]);
                    }
                    return Err(Fail::Code(code));
                }
                Value::Array(results) => {
                    // A command turned away for being busy goes again, with the others (each
                    // carries its own id, so what went through isn't done twice).
                    if results.iter().any(|r| r.as_i64() == Some(EAGAIN)) {
                        continue;
                    }
                    return Ok(results);
                }
                _ => return Err(Fail::Other(t!("mega.unexpected_answer_from_mega").into())),
            }
        }
        Err(Fail::Code(EAGAIN))
    }

    /// Sends one command; its error comes back as `Err`.
    pub fn call(&self, cmd: Value) -> std::result::Result<Value, Fail> {
        let mut out = self.batch(std::slice::from_ref(&cmd))?;
        let v = if out.is_empty() { Value::from(0) } else { out.swap_remove(0) };
        match v.as_i64() {
            Some(code) if code < 0 => Err(Fail::Code(code)),
            _ => Ok(v),
        }
    }

    /// [`Api::call`] with the error in words.
    pub fn run(&self, cmd: Value) -> Result<Value> {
        self.call(cmd).map_err(String::from)
    }

    /// A GET whose answer is JSON (the `sc` channel).
    pub fn get_json(&self, url: &str) -> std::result::Result<Value, Fail> {
        let started = Instant::now();
        let mut resp = self.agent.get(url).call().map_err(|e| Fail::Other(tr!("mega.no_connection_to_mega_error", error = e)))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        log(&format!("MEGA sc {status} em {} ms", started.elapsed().as_millis()));
        if status != 200 {
            return Err(Fail::Other(tr!("mega.mega_answered_http_status", status)));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| Fail::Other(tr!("mega.unexpected_answer_from_mega_error", error = e)))?;
        match v.as_i64() {
            Some(code) if code < 0 => Err(Fail::Code(code)),
            _ => Ok(v),
        }
    }
}

/// A request id that makes a change safe to send twice: MEGA does it once.
pub fn request_id() -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    crate::crypto::random::<10>().iter().map(|b| CHARS[usize::from(*b) % CHARS.len()] as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_read_in_words() {
        assert!(error_text(ENOENT).contains("senha"));
        assert!(error_text(-1234).contains("-1234"));
        assert_eq!(String::from(Fail::Other("x".into())), "x");
    }

    #[test]
    fn request_ids_are_ten_letters() {
        let a = request_id();
        assert_eq!(a.len(), 10);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, request_id());
    }
}
