//! The HTTP server, std only: one thread per connection (at most EMBEDBLAZE_MAX_CONNECTIONS), one answer per
//! connection (Connection: close), a bounded queue in front of the one engine with a priority lane for queries, a
//! deadline on every read and every write, a constant-time token check, a panic answered 500 without taking the
//! process down, a graceful stop on SIGTERM, and one JSON log line per request that never holds text or vectors.
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::{model_key, Engine, Kind, DIMS};

pub const MAX_BODY: usize = 512 * 1024;
pub const MAX_TEXTS: usize = 64;
pub const MAX_CHARS: usize = 8000;
pub const TOKEN_MIN: usize = 32;
pub const MAX_HEAD: usize = 8192;
const DRAIN: Duration = Duration::from_secs(2);
const BUSY: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 15\r\n\
Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{\"code\":\"busy\"}";
const JSON: &str = "application/json";

pub struct Settings {
    pub token: Vec<u8>,
    /// EMBEDBLAZE_METRICS_TOKEN: when set, `/metrics` asks for it; unset, `/metrics` is open.
    pub metrics_token: Option<Vec<u8>>,
    pub max_connections: usize,
    pub max_pending: usize,
    pub header_timeout: Duration,
    pub body_timeout: Duration,
    pub io_timeout: Duration,
    pub queue_wait: Duration,
    pub shutdown_timeout: Duration,
}

impl Settings {
    /// EMBEDBLAZE_TOKEN (required: 32+ characters, no spaces or control characters), EMBEDBLAZE_METRICS_TOKEN
    /// (optional, the same rules) and the EMBEDBLAZE_* limits.
    pub fn from_env() -> Result<Settings, String> {
        let token = std::env::var("EMBEDBLAZE_TOKEN").unwrap_or_default();
        if !good_token(&token) {
            return Err(format!(
                "EMBEDBLAZE_TOKEN must be set to {TOKEN_MIN}+ characters without spaces (openssl rand -hex 32)"
            ));
        }
        let metrics_token = std::env::var("EMBEDBLAZE_METRICS_TOKEN").ok().filter(|t| !t.is_empty());
        if metrics_token.as_deref().is_some_and(|t| !good_token(t)) {
            return Err(format!(
                "EMBEDBLAZE_METRICS_TOKEN must be {TOKEN_MIN}+ characters without spaces (openssl rand -hex 32), or unset"
            ));
        }
        let secs = |name, default| Ok::<_, String>(Duration::from_secs_f64(env_num(name, default)?));
        Ok(Settings {
            token: token.into_bytes(),
            metrics_token: metrics_token.map(String::into_bytes),
            max_connections: env_count("EMBEDBLAZE_MAX_CONNECTIONS", 16, 1024)?,
            max_pending: env_count("EMBEDBLAZE_MAX_PENDING", 8, 256)?,
            header_timeout: secs("EMBEDBLAZE_HEADER_TIMEOUT_S", 5.0)?,
            body_timeout: secs("EMBEDBLAZE_BODY_TIMEOUT_S", 10.0)?,
            io_timeout: secs("EMBEDBLAZE_IO_TIMEOUT_S", 10.0)?,
            queue_wait: secs("EMBEDBLAZE_QUEUE_WAIT_S", 30.0)?,
            shutdown_timeout: secs("EMBEDBLAZE_SHUTDOWN_S", 20.0)?,
        })
    }
}

/// A setting: None when unset; set but not UTF-8 is an error, not "unset".
fn env(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(v) => Ok(Some(v)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{name}: not UTF-8")),
    }
}

/// Seconds from the environment (0.001 to 86400), or `default` when unset.
pub fn env_num(name: &str, default: f64) -> Result<f64, String> {
    match env(name)? {
        None => Ok(default),
        Some(v) => v
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| (0.001..=86_400.0).contains(v))
            .ok_or(format!("{name}: {v:?} (seconds, 0.001 to 86400)")),
    }
}

/// A whole number from 1 to `max` from the environment, or `default` when unset.
pub fn env_count(name: &str, default: usize, max: usize) -> Result<usize, String> {
    match env(name)? {
        None => Ok(default),
        Some(v) => v
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or(format!("{name}: {v:?} (a whole number from 1 to {max})")),
    }
}

// ---------------------------------------------------------------- stopping

static STOP: AtomicBool = AtomicBool::new(false);

/// Stop accepting: `serve` closes the listener, waits for the connections in flight, and returns. Returns whether a
/// stop had already been asked for.
pub fn request_stop() -> bool {
    STOP.swap(true, Ordering::SeqCst)
}
pub fn stop_requested() -> bool {
    STOP.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------- semaphores, with a deadline

struct Sem(Mutex<usize>, Condvar);
struct Permit(Arc<Sem>);
impl Drop for Permit {
    fn drop(&mut self) {
        *self.0 .0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0 .1.notify_all();
    }
}
fn sem(n: usize) -> Arc<Sem> {
    Arc::new(Sem(Mutex::new(n), Condvar::new()))
}
/// A permit, waiting until `until` (None: don't wait).
fn acquire(s: &Arc<Sem>, until: Option<Instant>) -> Option<Permit> {
    let mut n = s.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if *n > 0 {
            *n -= 1;
            return Some(Permit(s.clone()));
        }
        let wait = until?.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        n = s.1.wait_timeout(n, wait).unwrap_or_else(|e| e.into_inner()).0;
    }
}
/// Waits until all `total` permits are back or `until` passes: how many are still out.
fn wait_all(s: &Sem, total: usize, until: Instant) -> usize {
    let mut n = s.0.lock().unwrap_or_else(|e| e.into_inner());
    while *n < total {
        let Some(wait) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { break };
        n = s.1.wait_timeout(n, wait).unwrap_or_else(|e| e.into_inner()).0;
    }
    total - *n
}

/// The engine, one text at a time, first come first served within each lane. A waiting query goes before a waiting
/// passage text, so a query waits for the text in hand (~0.35 s at 512 tokens on 1 thread) and the queries ahead of
/// it, never for a whole passage batch. Once passages have had no turn for STARVED since the last passage text ended,
/// the next one goes before the queries: a query storm slows a backfill but never stops it. Batches sent at the same
/// time take turns text by text; a passage waiting while another passage runs is taking turns, not starving, so
/// queries still go between their texts.
#[derive(Default)]
struct Turns {
    state: Mutex<Lane>,
    cv: Condvar,
}
#[derive(Default)]
struct Lane {
    running: bool,
    passage_running: bool,          // the turn in hand is a passage's
    next: u64,                      // the next ticket
    queries: VecDeque<u64>,         // tickets waiting, in order
    passages: VecDeque<u64>,        // tickets waiting, in order
    passage_ended: Option<Instant>, // when the last passage text ended
    starving: bool,                 // the first passage waiting has waited STARVED: queries hold back
}
const STARVED: Duration = Duration::from_millis(250);
struct Turn<'a>(&'a Turns, bool); // the lane, whether a passage
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        s.running = false;
        s.passage_running = false;
        if self.1 {
            s.passage_ended = Some(Instant::now());
        }
        drop(s);
        self.0.cv.notify_all();
    }
}
impl Turns {
    fn take(&self, query: bool, until: Instant) -> Option<Turn<'_>> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let me = s.next;
        s.next += 1;
        let arrived = Instant::now();
        if query {
            s.queries.push_back(me)
        } else {
            s.passages.push_back(me)
        }
        loop {
            let now = Instant::now();
            // the first passage waiting goes before queries from this time
            let starve_at = s.passage_ended.map_or(arrived, |e| e.max(arrived)) + STARVED;
            let first = if query { s.queries.front() } else { s.passages.front() } == Some(&me);
            // waiting while another passage holds the engine is taking turns, not starving
            let passage_holds = s.running && s.passage_running;
            if !query && first && !passage_holds && now >= starve_at {
                s.starving = true;
            }
            let go = !s.running && first && if query { !s.starving } else { s.queries.is_empty() || s.starving };
            if go || now >= until {
                if query {
                    s.queries.retain(|&t| t != me);
                } else {
                    s.passages.retain(|&t| t != me);
                    s.starving &= !first;
                }
                if go {
                    s.running = true;
                    s.passage_running = !query;
                    return Some(Turn(self, !query));
                }
                drop(s);
                self.cv.notify_all(); // those behind this one may go now
                return None;
            }
            // the first passage wakes to starve; everyone else is woken when a turn ends or a waiter leaves
            let wake = if !query && first && !s.starving && !passage_holds { until.min(starve_at) } else { until };
            s = self.cv.wait_timeout(s, wake - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// hmac.compare_digest: the time depends on the token's length only.
fn ct_eq(given: &[u8], token: &[u8]) -> bool {
    let mut diff = u8::from(given.len() != token.len());
    let given = if given.len() == token.len() { given } else { token };
    for (x, y) in given.iter().zip(token) {
        diff |= std::hint::black_box(x ^ y);
    }
    diff == 0
}

// ---------------------------------------------------------------- requests (pure: also the fuzz targets' entry)

#[derive(Debug, PartialEq)]
pub enum Fail {
    Code(u16, &'static str),
    Gone, // the client stalled or went away: nothing to answer
}
const fn code(status: u16, code: &'static str) -> Fail {
    Fail::Code(status, code)
}

pub struct Head {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
}
impl Head {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// The request line and headers out of `buf`: Ok(None) while "\r\n\r\n" hasn't come yet, else the head and where the
/// body starts. More than MAX_HEAD bytes of head: 431.
pub fn parse_head(buf: &[u8]) -> Result<Option<(Head, usize)>, Fail> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        if buf.windows(2).any(|w| w == b"\n\n") {
            return Err(code(400, "bad_request")); // bare LF line ends: not waited on until the deadline
        }
        return if buf.len() > MAX_HEAD { Err(code(431, "headers_too_large")) } else { Ok(None) };
    };
    if end > MAX_HEAD {
        return Err(code(431, "headers_too_large"));
    }
    let text = std::str::from_utf8(&buf[..end]).map_err(|_| code(400, "bad_request"))?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(path), Some(version), None) = (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(code(400, "bad_request"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(code(400, "bad_request"));
    }
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(code(400, "bad_request"))?;
        if name.is_empty() || name.bytes().any(|c| !c.is_ascii_graphic()) {
            return Err(code(400, "bad_request")); // also refuses obsolete line folding
        }
        if value.bytes().any(|c| (c < b' ' && c != b'\t') || c == 0x7f) {
            return Err(code(400, "bad_request")); // NUL, bare CR and other control bytes (RFC 9110 5.5)
        }
        headers.push((name.to_string(), value.trim_matches([' ', '\t']).to_string()));
    }
    Ok(Some((Head { method: method.into(), path: path.into(), headers }, end + 4)))
}

fn good_token(t: &str) -> bool {
    t.chars().count() >= TOKEN_MIN && !t.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// `Authorization: Bearer <token>`, compared in constant time.
fn bearer(head: &Head, token: &[u8]) -> bool {
    let auth = head.get("Authorization").unwrap_or("");
    let (scheme, given) = auth.split_once(' ').unwrap_or((auth, ""));
    scheme.eq_ignore_ascii_case("bearer") && ct_eq(given.trim().as_bytes(), token)
}

/// A POST /v1/embed's head checked: the token, then the body's declared length (no chunked bodies).
pub fn embed_length(head: &Head, token: &[u8]) -> Result<usize, Fail> {
    if !bearer(head, token) {
        return Err(code(401, "unauthorized"));
    }
    if head.get("Transfer-Encoding").is_some() {
        return Err(code(411, "length_required"));
    }
    let length = head.get("Content-Length").ok_or(code(411, "length_required"))?;
    if head.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("Content-Length")).count() > 1
        || length.is_empty()
        || !length.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(code(400, "bad_request"));
    }
    let length = length.trim_start_matches('0');
    if length.len() > 9 || length.parse::<usize>().unwrap_or(0) > MAX_BODY {
        return Err(code(413, "body_too_large"));
    }
    Ok(length.parse().unwrap_or(0))
}

#[derive(serde::Deserialize)]
struct EmbedRequest {
    kind: Option<String>,
    texts: Option<Texts>,
}

/// At most MAX_TEXTS strings: the 65th ends the parse at once, so a 512 KB body of 130,000 tiny strings never becomes
/// 130,000 Strings (measured: 7 MB of heap per such body before, a 169 MiB container peak with 8 of them).
struct Texts(Vec<String>);
const TOO_MANY: &str = "too_many_texts";
impl<'de> serde::Deserialize<'de> for Texts {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Texts, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Texts;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list of strings")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Texts, A::Error> {
                let mut v = Vec::new();
                while let Some(t) = seq.next_element::<String>()? {
                    if v.len() == MAX_TEXTS {
                        return Err(serde::de::Error::custom(TOO_MANY));
                    }
                    v.push(t);
                }
                Ok(Texts(v))
            }
        }
        d.deserialize_seq(V)
    }
}

/// The JSON body checked against the contract: (kind, texts) or the 400 code.
pub fn parse_embed(body: &[u8]) -> Result<(Kind, Vec<String>), Fail> {
    let r: EmbedRequest = serde_json::from_slice(body).map_err(|e| {
        let too_many = e.is_data() && e.to_string().starts_with(TOO_MANY);
        code(400, if too_many { TOO_MANY } else { "bad_json" })
    })?;
    let kind = match r.kind.as_deref() {
        Some("query") => Kind::Query,
        Some("passage") => Kind::Passage,
        _ => return Err(code(400, "bad_kind")),
    };
    let texts = r.texts.map(|t| t.0).unwrap_or_default();
    if texts.is_empty() {
        return Err(code(400, "no_texts"));
    }
    if texts.len() > MAX_TEXTS {
        return Err(code(400, "too_many_texts"));
    }
    if texts.iter().any(|t| t.len() > MAX_CHARS && t.chars().count() > MAX_CHARS) {
        return Err(code(400, "text_too_long"));
    }
    Ok((kind, texts))
}

#[derive(serde::Serialize)]
struct EmbedAnswer<'a> {
    model: &'a str,
    dims: usize,
    vectors: Vec<Vec<f32>>,
}

/// Reads until the head is complete (at most MAX_HEAD bytes, by `until`): the head and whatever of the body came.
fn read_head(sock: &mut TcpStream, until: Instant) -> Result<(Head, Vec<u8>), Fail> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        let n = read_some(sock, &mut chunk, until)?;
        if n == 0 {
            return Err(Fail::Gone);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some((head, at)) = parse_head(&buf)? {
            return Ok((head, buf.split_off(at)));
        }
    }
}

/// One read, waiting at most until `until`: a client that trickles bytes still meets the deadline.
fn read_some(sock: &mut TcpStream, buf: &mut [u8], until: Instant) -> Result<usize, Fail> {
    loop {
        let left = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or(Fail::Gone)?;
        sock.set_read_timeout(Some(left)).map_err(|_| Fail::Gone)?;
        match sock.read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Fail::Gone),
        }
    }
}

/// Writes all of `buf` by `until`: a client that reads slowly can't hold the connection past it.
fn write_until(sock: &mut TcpStream, mut buf: &[u8], until: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        let left = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero());
        sock.set_write_timeout(Some(left.ok_or(io::ErrorKind::TimedOut)?))?;
        match sock.write(buf) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- metrics

const BUCKETS: [f64; 13] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0];
const KINDS: [&str; 2] = ["query", "passage"];
const LIMITS: [&str; 3] = ["connections", "pending", "engine"];

#[derive(Default)]
struct Hist {
    counts: [AtomicU64; BUCKETS.len() + 1], // per bucket, not cumulative; the last is +Inf
    sum_us: AtomicU64,
}

/// Prometheus counters: requests by route and status, 503 busy by the limit that was full, embed latency by kind,
/// texts and tokens by kind. Counts only: never a text, a vector or the token.
#[derive(Default)]
struct Metrics {
    requests: Mutex<BTreeMap<(&'static str, u16), u64>>,
    busy: [AtomicU64; 3],
    seconds: [Hist; 2],
    texts: [AtomicU64; 2],
    tokens: [AtomicU64; 2],
}

fn kind_at(k: Kind) -> usize {
    usize::from(k == Kind::Passage)
}

impl Metrics {
    fn render(&self, open: usize) -> String {
        use std::fmt::Write as _;
        let mut o = String::with_capacity(4096);
        let _ = writeln!(o, "# HELP embedblaze_build_info The version and the model key served.\n# TYPE embedblaze_build_info gauge\nembedblaze_build_info{{version=\"{}\",model=\"{}\"}} 1", env!("CARGO_PKG_VERSION"), model_key());
        o.push_str("# HELP embedblaze_requests_total Requests answered, by route and status (499: the client went away).\n# TYPE embedblaze_requests_total counter\n");
        for ((route, status), n) in self.requests.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let _ = writeln!(o, "embedblaze_requests_total{{route=\"{route}\",status=\"{status}\"}} {n}");
        }
        o.push_str("# HELP embedblaze_busy_total Requests answered 503 busy, by the limit that was full.\n# TYPE embedblaze_busy_total counter\n");
        for (l, n) in LIMITS.iter().zip(&self.busy) {
            let _ = writeln!(o, "embedblaze_busy_total{{limit=\"{l}\"}} {}", n.load(Ordering::Relaxed));
        }
        o.push_str("# HELP embedblaze_embed_seconds Time to answer a POST /v1/embed with 200, queue included, by kind.\n# TYPE embedblaze_embed_seconds histogram\n");
        for (k, h) in KINDS.iter().zip(&self.seconds) {
            let mut total = 0;
            for (i, c) in h.counts.iter().enumerate() {
                total += c.load(Ordering::Relaxed);
                let le = BUCKETS.get(i).map_or("+Inf".to_string(), |b| b.to_string());
                let _ = writeln!(o, "embedblaze_embed_seconds_bucket{{kind=\"{k}\",le=\"{le}\"}} {total}");
            }
            let sum = h.sum_us.load(Ordering::Relaxed) as f64 / 1e6;
            let _ = writeln!(o, "embedblaze_embed_seconds_sum{{kind=\"{k}\"}} {sum}\nembedblaze_embed_seconds_count{{kind=\"{k}\"}} {total}");
        }
        for (name, what, v) in
            [("texts", "Texts embedded", &self.texts), ("tokens", "Tokens run through the model", &self.tokens)]
        {
            let _ =
                writeln!(o, "# HELP embedblaze_{name}_total {what}, by kind.\n# TYPE embedblaze_{name}_total counter");
            for (k, n) in KINDS.iter().zip(v) {
                let _ = writeln!(o, "embedblaze_{name}_total{{kind=\"{k}\"}} {}", n.load(Ordering::Relaxed));
            }
        }
        let _ = writeln!(o, "# HELP embedblaze_connections_open Connections being served.\n# TYPE embedblaze_connections_open gauge\nembedblaze_connections_open {open}");
        if let Some(rss) = rss_bytes() {
            let _ = writeln!(o, "# HELP process_resident_memory_bytes Resident memory size in bytes.\n# TYPE process_resident_memory_bytes gauge\nprocess_resident_memory_bytes {rss}");
        }
        o
    }
}

/// Resident memory now (Linux: /proc/self/statm).
pub fn rss_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = s.split(' ').nth(1)?.parse().ok()?;
    Some(pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64)
}

// ---------------------------------------------------------------- the server

pub struct Server {
    pub engine: Engine,
    pub s: Settings,
    key: String,
    slots: Arc<Sem>,
    pending: Arc<Sem>,
    batches: Arc<Sem>,
    turns: Turns,
    metrics: Metrics,
}

/// What one connection's log line and metrics need.
struct Cx {
    route: &'static str,
    kind: Option<Kind>,
    unread: bool, // bytes the client sent that weren't read: drained after the answer, so it isn't reset away
    allow: &'static str, // a 405's Allow header: the methods of that path
    texts: usize,
    chars: usize,
    tokens: usize,
    queue_ms: u128,
    infer_ms: u128,
}

type Reply = (&'static str, String); // content type, body

impl Server {
    pub fn new(engine: Engine, s: Settings) -> Arc<Server> {
        Arc::new(Server {
            slots: sem(s.max_connections),
            pending: sem(s.max_pending),
            batches: sem(s.max_pending.div_ceil(2)),
            turns: Turns::default(),
            metrics: Metrics::default(),
            key: model_key(),
            engine,
            s,
        })
    }

    /// Accepts until `request_stop`, then closes the listener and waits up to `shutdown_timeout` for the connections
    /// in flight. Returns how many were still open at that deadline. Past EMBEDBLAZE_MAX_CONNECTIONS a connection is
    /// answered 503 busy and closed by a helper thread, so a flood never slows the accept loop.
    pub fn serve(self: Arc<Self>, listener: TcpListener) -> io::Result<usize> {
        listener.set_nonblocking(true)?;
        let reject = rejector();
        while !STOP.load(Ordering::SeqCst) {
            let mut pfd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
                continue; // timeout or a signal: look at STOP again
            }
            let sock = match listener.accept() {
                Ok((sock, _)) => sock,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(_) => {
                    thread::sleep(Duration::from_millis(10)); // e.g. out of file descriptors: don't spin
                    continue;
                }
            };
            let _ = sock.set_nonblocking(false); // BSDs pass the listener's O_NONBLOCK on
            let Some(slot) = acquire(&self.slots, None) else {
                self.metrics.busy[0].fetch_add(1, Ordering::Relaxed);
                let _ = reject.try_send(sock); // its queue full: dropped, the client sees the connection close
                continue;
            };
            let srv = self.clone();
            let spawned = thread::Builder::new().stack_size(256 * 1024).spawn(move || {
                let _slot = slot;
                srv.connection(sock);
            });
            if spawned.is_err() {
                log("{\"event\":\"spawn_failed\"}".into());
            }
        }
        drop(listener);
        Ok(wait_all(&self.slots, self.s.max_connections, Instant::now() + self.s.shutdown_timeout))
    }

    fn connection(&self, mut sock: TcpStream) {
        let started = Instant::now();
        let _ = sock.set_nodelay(true);
        let mut cx = Cx {
            route: "-",
            kind: None,
            unread: false,
            allow: "",
            texts: 0,
            chars: 0,
            tokens: 0,
            queue_ms: 0,
            infer_ms: 0,
        };
        let res = guarded(|| self.request(&mut sock, &mut cx, started));
        if cx.route == "/v1/embed" {
            crate::trim(); // errors too: a refused 512 KB body's heap goes back as well
        }
        let status = finish(&mut sock, res, cx.unread, cx.allow, Instant::now() + self.s.io_timeout);
        self.observe(&cx, status, started.elapsed());
        if !matches!(cx.route, "/health" | "/metrics") || status != 200 {
            log(format!(
                "{{\"event\":\"request\",\"route\":\"{}\",\"kind\":\"{}\",\"status\":{status},\"texts\":{},\"chars\":{},\"tokens\":{},\"queue_ms\":{},\"infer_ms\":{},\"total_ms\":{}}}",
                cx.route,
                cx.kind.map_or("-", |k| KINDS[kind_at(k)]),
                cx.texts,
                cx.chars,
                cx.tokens,
                cx.queue_ms,
                cx.infer_ms,
                started.elapsed().as_millis()
            ));
        }
    }

    fn observe(&self, cx: &Cx, status: u16, took: Duration) {
        *self.metrics.requests.lock().unwrap_or_else(|e| e.into_inner()).entry((cx.route, status)).or_default() += 1;
        if let (Some(k), 200) = (cx.kind, status) {
            let k = kind_at(k);
            let h = &self.metrics.seconds[k];
            let i = BUCKETS.iter().position(|b| took.as_secs_f64() <= *b).unwrap_or(BUCKETS.len());
            h.counts[i].fetch_add(1, Ordering::Relaxed);
            h.sum_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
            self.metrics.texts[k].fetch_add(cx.texts as u64, Ordering::Relaxed);
            self.metrics.tokens[k].fetch_add(cx.tokens as u64, Ordering::Relaxed);
        }
    }

    fn busy(&self, limit: usize) -> Fail {
        self.metrics.busy[limit].fetch_add(1, Ordering::Relaxed);
        code(503, "busy")
    }

    fn request(&self, sock: &mut TcpStream, cx: &mut Cx, started: Instant) -> Result<Reply, Fail> {
        cx.unread = true; // until the head is read: a refused head (431, 400) may leave bytes behind
        let (head, mut body) = read_head(sock, started + self.s.header_timeout)?;
        cx.unread = !body.is_empty();
        let path = head.path.split('?').next().unwrap_or("");
        match (head.method.as_str(), path) {
            ("GET", "/health") => {
                cx.route = "/health";
                return Ok((JSON, format!("{{\"status\":\"ready\",\"model\":\"{}\",\"dims\":{DIMS}}}", self.key)));
            }
            ("GET", "/metrics") => {
                cx.route = "/metrics";
                if self.s.metrics_token.as_deref().is_some_and(|t| !bearer(&head, t)) {
                    return Err(code(401, "unauthorized"));
                }
                let open = self.s.max_connections - *self.slots.0.lock().unwrap_or_else(|e| e.into_inner());
                return Ok(("text/plain; version=0.0.4", self.metrics.render(open)));
            }
            ("POST", "/v1/embed") => cx.route = "/v1/embed",
            (_, "/health" | "/metrics" | "/v1/embed") => {
                cx.allow = if path == "/v1/embed" { "POST" } else { "GET" };
                return Err(code(405, "method_not_allowed"));
            }
            _ => return Err(code(404, "not_found")),
        }
        let length = embed_length(&head, &self.s.token)?;
        let pending = acquire(&self.pending, None).ok_or_else(|| self.busy(1))?;
        if body.len() > length {
            return Err(code(400, "bad_request")); // more than declared: no pipelining here
        }
        body.reserve_exact(length - body.len());
        let until = Instant::now() + self.s.body_timeout;
        let mut chunk = vec![0u8; 16384];
        while body.len() < length {
            let n = read_some(sock, &mut chunk[..(length - body.len()).min(16384)], until)?;
            if n == 0 {
                return Err(Fail::Gone);
            }
            body.extend_from_slice(&chunk[..n]);
        }
        cx.unread = false;
        let (kind, texts) = parse_embed(&body)?;
        drop(body);
        // A passage batch waiting for the engine holds a place in its own queue (half of EMBEDBLAZE_MAX_PENDING), not
        // in the one for bodies, so a backfill sending many batches at once can't leave queries without a place.
        let _place = if kind == Kind::Passage {
            let p = acquire(&self.batches, None).ok_or_else(|| self.busy(1))?;
            drop(pending);
            (None, Some(p))
        } else {
            (Some(pending), None)
        };
        cx.kind = Some(kind);
        cx.texts = texts.len();
        cx.chars = texts.iter().map(|t| t.chars().count()).sum();
        let ids = self.engine.encode(kind, &texts);
        drop(texts);
        cx.tokens = ids.iter().map(Vec::len).sum();
        let mut vectors = Vec::with_capacity(ids.len());
        for ids in &ids {
            if hung_up(sock) {
                return Err(Fail::Gone); // its caller timed out: the rest of the batch would be for nobody
            }
            // each text waits up to EMBEDBLAZE_QUEUE_WAIT_S for its turn
            let t = Instant::now();
            let turn = self.turns.take(kind == Kind::Query, t + self.s.queue_wait).ok_or_else(|| self.busy(2))?;
            cx.queue_ms += t.elapsed().as_millis();
            let t = Instant::now();
            let v = self.engine.run_one(ids).map_err(|e| {
                log(format!("{{\"event\":\"engine_error\",\"error\":{}}}", serde_json::Value::from(e)));
                code(500, "internal")
            })?;
            drop(turn);
            cx.infer_ms += t.elapsed().as_millis();
            vectors.push(v);
        }
        let answer = EmbedAnswer { model: &self.key, dims: DIMS, vectors };
        serde_json::to_string(&answer).map(|b| (JSON, b)).map_err(|_| code(500, "internal"))
    }
}

/// Whether the client has closed its end. The whole request was read (more than declared is refused), so a readable
/// socket with nothing to read is the client's FIN or reset. Clients that half-close after sending are taken as gone.
fn hung_up(sock: &TcpStream) -> bool {
    let mut pfd = libc::pollfd { fd: sock.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    if unsafe { libc::poll(&mut pfd, 1, 0) } <= 0 {
        return false;
    }
    if pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
        return true;
    }
    let mut b = 0u8;
    let n = unsafe { libc::recv(sock.as_raw_fd(), (&mut b as *mut u8).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
    n == 0 || (n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock)
}

/// Runs one request; a panic in it is answered 500 internal (and logged by place by `quiet_panics`): the
/// connection's thread ends normally, every lock it held is released, and the process serves on.
fn guarded(handler: impl FnOnce() -> Result<Reply, Fail>) -> Result<Reply, Fail> {
    panic::catch_unwind(AssertUnwindSafe(handler)).unwrap_or(Err(code(500, "internal")))
}

/// Writes the answer (by `until`), drains what the client sent and wasn't read, and returns the status to log.
fn finish(sock: &mut TcpStream, res: Result<Reply, Fail>, unread: bool, allow: &str, until: Instant) -> u16 {
    let (status, ctype, body) = match res {
        Ok((ctype, body)) => (200, ctype, body),
        Err(Fail::Gone) => return 499,
        Err(Fail::Code(status, c)) => (status, JSON, format!("{{\"code\":\"{c}\"}}")),
    };
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let extra = match status {
        401 => "WWW-Authenticate: Bearer\r\n".to_string(),
        405 => format!("Allow: {allow}\r\n"),
        _ => String::new(),
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body.as_bytes());
    drop(body);
    if write_until(sock, &out, until).is_err() {
        return 499;
    }
    if unread {
        drain(sock);
    }
    status
}

/// Answers turned-away connections 503 busy on one thread of its own, at most 64 waiting.
fn rejector() -> mpsc::SyncSender<TcpStream> {
    let (tx, rx) = mpsc::sync_channel::<TcpStream>(64);
    let _ = thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        for mut sock in rx {
            let _ = sock.set_write_timeout(Some(Duration::from_millis(200)));
            let _ = sock.write_all(BUSY);
            // take what the client already sent, so closing doesn't reset the answer away (20 ms at most)
            let _ = sock.shutdown(Shutdown::Write);
            let _ = sock.set_read_timeout(Some(Duration::from_millis(20)));
            let _ = sock.read(&mut [0u8; 16384]);
        }
    });
    tx
}

/// After answering with bytes unread: half-close, then read and drop what the client still sends (at most twice
/// the body limit, for 2 s). Closing on unread data would send a reset.
fn drain(sock: &mut TcpStream) {
    if sock.shutdown(Shutdown::Write).is_err() {
        return;
    }
    let until = Instant::now() + DRAIN;
    let mut budget = 2 * MAX_BODY;
    let mut chunk = [0u8; 16384];
    while budget > 0 {
        match read_some(sock, &mut chunk, until) {
            Ok(0) | Err(_) => break,
            Ok(n) => budget = budget.saturating_sub(n),
        }
    }
}

pub fn log(line: String) {
    let mut e = io::stderr().lock();
    let _ = e.write_all(format!("{line}\n").as_bytes());
}

/// Panics are answered 500 and logged by place only: a message can quote the text being worked on.
pub fn quiet_panics() {
    panic::set_hook(Box::new(|info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        log(format!("{{\"event\":\"panic\",\"at\":{}}}", serde_json::Value::from(at)));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abd", b"abc"));
        assert!(!ct_eq(b"ab", b"abc"));
        assert!(!ct_eq(b"", b"abc"));
    }

    #[test]
    fn contract_errors() {
        let p = |s: &str| parse_embed(s.as_bytes()).err();
        assert_eq!(p("nope"), Some(code(400, "bad_json")));
        assert_eq!(p("[1]"), Some(code(400, "bad_json")));
        assert_eq!(p(r#"{"kind":"query","texts":[1]}"#), Some(code(400, "bad_json")));
        assert_eq!(p(r#"{"kind":"query","texts":"x"}"#), Some(code(400, "bad_json")));
        assert_eq!(p(r#"{"kind":"query","kind":"query","texts":["x"]}"#), Some(code(400, "bad_json")));
        assert_eq!(p(r#"{"texts":["x"]}"#), Some(code(400, "bad_kind")));
        assert_eq!(p(r#"{"kind":"Query","texts":["x"]}"#), Some(code(400, "bad_kind")));
        assert_eq!(p(r#"{"kind":"passage"}"#), Some(code(400, "no_texts")));
        assert_eq!(p(r#"{"kind":"passage","texts":[]}"#), Some(code(400, "no_texts")));
        let many = format!(r#"{{"kind":"query","texts":[{}]}}"#, vec!["\"a\""; 65].join(","));
        assert_eq!(p(&many), Some(code(400, "too_many_texts")));
        let ok64 = format!(r#"{{"kind":"query","texts":[{}]}}"#, vec!["\"a\""; 64].join(","));
        assert_eq!(p(&ok64), None);
        // 8,000 characters are fine however many bytes they take; 8,001 are not
        let dev = "क".repeat(8000);
        assert_eq!(p(&format!(r#"{{"kind":"query","texts":["{dev}"]}}"#)), None);
        assert_eq!(p(&format!(r#"{{"kind":"query","texts":["{dev}x"]}}"#)), Some(code(400, "text_too_long")));
        assert_eq!(p(r#"{"kind":"query","texts":[""],"extra":1}"#), None);
        // 130,000 tiny strings in 512 KB: refused at the 65th, before the rest becomes Strings
        let flood = format!(r#"{{"kind":"query","texts":[{}]}}"#, vec!["\"a\""; 130_000].join(","));
        assert_eq!(p(&flood), Some(code(400, "too_many_texts")));
        // ...and nothing after the 65th is even read: what follows it can be anything
        let stops = format!(r#"{{"kind":"query","texts":[{},"a",{}"#, vec!["\"a\""; 64].join(","), "\u{1}garbage");
        assert_eq!(p(&stops), Some(code(400, "too_many_texts")));
        assert_eq!(p(r#"{"kind":"query","texts":["too_many_texts"]}"#), None);
        assert_eq!(p(r#"{"kind":"query","texts":[1,"x"]}"#), Some(code(400, "bad_json")));
    }

    #[test]
    fn openapi_lists_every_error_code() {
        let spec = include_str!("../docs/openapi.yaml");
        let src = include_str!("server.rs");
        let codes: Vec<&str> = src
            .split("code(")
            .filter(|s| s.len() > 6 && s.as_bytes()[..3].iter().all(u8::is_ascii_digit) && &s[3..6] == ", \"")
            .filter_map(|s| s[6..].split('"').next())
            .collect();
        assert!(codes.len() > 10 && codes.contains(&"busy") && codes.contains(&"not_found"), "{codes:?}");
        for c in codes.iter().chain(&[TOO_MANY]) {
            assert!(spec.contains(&format!("            - {c}\n")), "docs/openapi.yaml lacks error code {c}");
        }
    }

    #[test]
    fn malformed_text_is_refused_or_kept_never_a_panic() {
        let p = |b: &[u8]| parse_embed(b);
        // not UTF-8, and lone surrogates in escapes: not JSON strings
        assert_eq!(p(b"{\"kind\":\"query\",\"texts\":[\"\xff\xfe\"]}").err(), Some(code(400, "bad_json")));
        assert_eq!(p(br#"{"kind":"query","texts":["\ud800"]}"#).err(), Some(code(400, "bad_json")));
        assert_eq!(p(br#"{"kind":"query","texts":["\udc00x"]}"#).err(), Some(code(400, "bad_json")));
        // NUL and a correct surrogate pair are text
        let (_, t) = p(br#"{"kind":"query","texts":["a\u0000b","\ud83d\ude00"]}"#).unwrap();
        assert_eq!(t, ["a\0b", "😀"]);
        // nesting far past serde_json's depth limit (128): an error, not a stack overflow, on a 256 KB stack
        let deep = format!(r#"{{"kind":"query","texts":["x"],"extra":{}}}"#, "[".repeat(200_000));
        let res = thread::Builder::new().stack_size(256 * 1024).spawn(move || parse_embed(deep.as_bytes()).err());
        assert_eq!(res.unwrap().join().unwrap(), Some(code(400, "bad_json")));
    }

    #[test]
    fn heads() {
        let ok = |s: &str| parse_head(s.as_bytes()).unwrap().unwrap();
        let (h, at) = ok("POST /v1/embed?x=1 HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}");
        assert_eq!(
            (h.method.as_str(), h.path.as_str(), h.get("content-length"), at),
            ("POST", "/v1/embed?x=1", Some("2"), 50)
        );
        assert!(parse_head(b"GET / HTTP/1.1\r\nHost: x\r\n").unwrap().is_none()); // not complete yet
        let bad = |s: &[u8]| parse_head(s).err();
        assert_eq!(bad(b"GET / HTTP/1.1 x\r\n\r\n"), Some(code(400, "bad_request")));
        assert_eq!(bad(b"GET / SPDY/3\r\n\r\n"), Some(code(400, "bad_request")));
        assert_eq!(bad(b"GET / HTTP/1.1\r\n folded: x\r\n\r\n"), Some(code(400, "bad_request")));
        assert_eq!(bad(b"GET / HTTP/1.1\r\nBad Name: x\r\n\r\n"), Some(code(400, "bad_request")));
        assert_eq!(bad(b"GET /\xff HTTP/1.1\r\n\r\n"), Some(code(400, "bad_request")));
        assert_eq!(bad(b"GET / HTTP/1.1\r\nX: a\0b\r\n\r\n"), Some(code(400, "bad_request")));
        assert_eq!(bad(b"GET / HTTP/1.1\r\nX: a\rb\r\n\r\n"), Some(code(400, "bad_request")));
        assert_eq!(ok("GET / HTTP/1.1\r\nX: a\tb\r\n\r\n").0.get("x"), Some("a\tb"));
        let huge = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert_eq!(bad(huge.as_bytes()), Some(code(431, "headers_too_large")));
        assert_eq!(bad("a".repeat(MAX_HEAD + 1).as_bytes()), Some(code(431, "headers_too_large")));

        let len = |extra: &str| {
            let (h, _) = ok(&format!("POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer tok\r\n{extra}\r\n"));
            embed_length(&h, b"tok")
        };
        assert_eq!(len("Content-Length: 10\r\n"), Ok(10));
        assert_eq!(len(""), Err(code(411, "length_required")));
        assert_eq!(len("Transfer-Encoding: chunked\r\n"), Err(code(411, "length_required")));
        assert_eq!(len("Content-Length: 1\r\nContent-Length: 1\r\n"), Err(code(400, "bad_request")));
        assert_eq!(len("Content-Length: +1\r\n"), Err(code(400, "bad_request")));
        assert_eq!(len("Content-Length: 524289\r\n"), Err(code(413, "body_too_large")));
        assert_eq!(len("Content-Length: 99999999999999999999999\r\n"), Err(code(413, "body_too_large")));
        assert_eq!(len("Content-Length: 000000000031\r\n"), Ok(31));
        assert_eq!(len("Content-Length: 0\r\n"), Ok(0));
        assert_eq!(bad(b"GET /health HTTP/1.1\nHost: x\n\n"), Some(code(400, "bad_request")));
    }

    #[test]
    fn settings_out_of_range_are_refused_not_a_panic() {
        // Duration::from_secs_f64 panics on huge values: they must be refused before
        std::env::set_var("EMBEDBLAZE_TEST_SECS", "1e300");
        assert!(env_num("EMBEDBLAZE_TEST_SECS", 1.0).is_err());
        std::env::set_var("EMBEDBLAZE_TEST_SECS", "NaN");
        assert!(env_num("EMBEDBLAZE_TEST_SECS", 1.0).is_err());
        std::env::set_var("EMBEDBLAZE_TEST_COUNT", "1.5");
        assert!(env_count("EMBEDBLAZE_TEST_COUNT", 1, 8).is_err());
        std::env::set_var("EMBEDBLAZE_TEST_COUNT", "9");
        assert!(env_count("EMBEDBLAZE_TEST_COUNT", 1, 8).is_err());
        std::env::set_var("EMBEDBLAZE_TEST_COUNT", "8");
        assert_eq!(env_count("EMBEDBLAZE_TEST_COUNT", 1, 8), Ok(8));
        // rounds to 0 s, which would drop every request: refused
        std::env::set_var("EMBEDBLAZE_TEST_SECS", "1e-10");
        assert!(env_num("EMBEDBLAZE_TEST_SECS", 1.0).is_err());
        // set but not UTF-8 is not "unset"
        use std::os::unix::ffi::OsStrExt;
        std::env::set_var("EMBEDBLAZE_TEST_COUNT", std::ffi::OsStr::from_bytes(b"\xff\xfe"));
        assert!(env_count("EMBEDBLAZE_TEST_COUNT", 1, 8).unwrap_err().contains("not UTF-8"));
    }

    /// A panic while answering: the client gets 500 internal, and the engine's turn it held is released.
    #[test]
    fn a_panic_is_answered_500_and_releases_the_engine() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut sock, _) = listener.accept().unwrap();
        let turns = Turns::default();
        let far = Instant::now() + Duration::from_secs(5);
        let res = guarded(|| {
            let _turn = turns.take(false, far).unwrap();
            panic!("boom")
        });
        assert_eq!(finish(&mut sock, res, false, "", far), 500);
        drop(sock);
        let mut got = String::new();
        client.read_to_string(&mut got).unwrap();
        assert!(got.starts_with("HTTP/1.1 500 ") && got.ends_with("\r\n\r\n{\"code\":\"internal\"}"), "{got}");
        assert!(turns.take(true, Instant::now()).is_some(), "the turn was not released");
    }

    #[test]
    fn queries_go_before_waiting_passages() {
        let turns = Arc::new(Turns::default());
        let far = Instant::now() + Duration::from_secs(10);
        let first = turns.take(false, far).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let spawn = |query: bool, name: &'static str, after: u64| {
            let (turns, order) = (turns.clone(), order.clone());
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(after));
                let _t = turns.take(query, far).unwrap();
                order.lock().unwrap().push(name);
            })
        };
        let p = spawn(false, "passage", 0);
        let q = spawn(true, "query", 50); // asks later, goes first
        thread::sleep(Duration::from_millis(150));
        drop(first);
        p.join().unwrap();
        q.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["query", "passage"]);
        // a passage kept waiting by queries past STARVED goes before the next query
        let held = turns.take(true, far).unwrap();
        let p = spawn(false, "late passage", 0);
        thread::sleep(STARVED + Duration::from_millis(50));
        let q = spawn(true, "late query", 0);
        thread::sleep(Duration::from_millis(50));
        drop(held);
        p.join().unwrap();
        q.join().unwrap();
        assert_eq!(order.lock().unwrap()[2..], ["late passage", "late query"]);
        // passages take turns in order: one that ran and asks again goes behind one already waiting
        let held = turns.take(false, far).unwrap();
        let b = spawn(false, "other batch", 0);
        thread::sleep(Duration::from_millis(50));
        drop(held);
        let again = turns.take(false, far).unwrap();
        order.lock().unwrap().push("same batch");
        drop(again);
        b.join().unwrap();
        assert_eq!(order.lock().unwrap()[4..], ["other batch", "same batch"]);
        // a query that gives up lets the passages behind it go
        let held = turns.take(false, far).unwrap();
        assert!(turns.take(true, Instant::now() + Duration::from_millis(20)).is_none());
        drop(held);
        assert!(turns.take(false, Instant::now()).is_some());
    }

    /// A passage's wait while another passage holds the engine is not starving: with two batches taking turns, a
    /// waiting query still goes next (audit 2026-12-11: queries waited 16 s behind two concurrent backfills).
    #[test]
    fn a_query_goes_next_while_passages_take_turns() {
        let turns = Arc::new(Turns::default());
        let far = Instant::now() + Duration::from_secs(10);
        let held = turns.take(false, far).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let spawn = |query: bool, name: &'static str| {
            let (turns, order) = (turns.clone(), order.clone());
            thread::spawn(move || {
                let _t = turns.take(query, far).unwrap();
                order.lock().unwrap().push(name);
            })
        };
        let p1 = spawn(false, "passage 1");
        let p2 = spawn(false, "passage 2");
        thread::sleep(STARVED + Duration::from_millis(150)); // a 512-token text takes longer than STARVED
        let q = spawn(true, "query");
        thread::sleep(Duration::from_millis(50));
        drop(held);
        for t in [p1, p2, q] {
            t.join().unwrap();
        }
        assert_eq!(order.lock().unwrap()[0], "query");
    }
}
