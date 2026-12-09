//! The HTTP server, std only, in ocrblaze's pattern: one thread per connection (at most EMBEDBLAZE_MAX_CONNECTIONS),
//! one answer per connection (Connection: close), a bounded queue in front of the one engine, a deadline on every
//! read and write, a constant-time token check, and one JSON log line per request that never holds text or vectors.
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::{model_key, Engine, Kind, DIMS};

pub const MAX_BODY: usize = 512 * 1024;
pub const MAX_TEXTS: usize = 64;
pub const MAX_CHARS: usize = 8000;
pub const TOKEN_MIN: usize = 32;
const MAX_HEAD: usize = 8192;
const DRAIN: Duration = Duration::from_secs(2);
const BUSY: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 15\r\n\
Cache-Control: no-store\r\nConnection: close\r\n\r\n{\"code\":\"busy\"}";

pub struct Settings {
    pub token: Vec<u8>,
    pub max_connections: usize,
    pub max_pending: usize,
    pub header_timeout: Duration,
    pub body_timeout: Duration,
    pub io_timeout: Duration,
    pub queue_wait: Duration,
}

impl Settings {
    /// EMBEDBLAZE_TOKEN (required: 32+ characters, no spaces or control characters) and the EMBEDBLAZE_* limits.
    pub fn from_env() -> Result<Settings, String> {
        let token = std::env::var("EMBEDBLAZE_TOKEN").unwrap_or_default();
        if token.chars().count() < TOKEN_MIN || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(format!(
                "EMBEDBLAZE_TOKEN must be set to {TOKEN_MIN}+ characters without spaces (openssl rand -hex 32)"
            ));
        }
        let secs = |name, default| Ok::<_, String>(Duration::from_secs_f64(env_num(name, default)?));
        Ok(Settings {
            token: token.into_bytes(),
            max_connections: env_num("EMBEDBLAZE_MAX_CONNECTIONS", 16.0)?.max(1.0) as usize,
            max_pending: env_num("EMBEDBLAZE_MAX_PENDING", 8.0)?.max(1.0) as usize,
            header_timeout: secs("EMBEDBLAZE_HEADER_TIMEOUT_S", 5.0)?,
            body_timeout: secs("EMBEDBLAZE_BODY_TIMEOUT_S", 10.0)?,
            io_timeout: secs("EMBEDBLAZE_IO_TIMEOUT_S", 10.0)?,
            queue_wait: secs("EMBEDBLAZE_QUEUE_WAIT_S", 30.0)?,
        })
    }
}

/// A positive number from the environment, or `default` when unset.
pub fn env_num(name: &str, default: f64) -> Result<f64, String> {
    match std::env::var(name) {
        Err(_) => Ok(default),
        Ok(v) => v.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0).ok_or(format!("{name}: {v:?}")),
    }
}

// ---------------------------------------------------------------- semaphores (ocrblaze's, with a deadline)

struct Sem(Mutex<usize>, Condvar);
struct Permit(Arc<Sem>);
impl Drop for Permit {
    fn drop(&mut self) {
        *self.0 .0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0 .1.notify_one();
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

/// hmac.compare_digest: the time depends on the token's length only.
fn ct_eq(given: &[u8], token: &[u8]) -> bool {
    let mut diff = u8::from(given.len() != token.len());
    let given = if given.len() == token.len() { given } else { token };
    for (x, y) in given.iter().zip(token) {
        diff |= std::hint::black_box(x ^ y);
    }
    diff == 0
}

// ---------------------------------------------------------------- requests

#[derive(Debug, PartialEq)]
pub enum Fail {
    Code(u16, &'static str),
    Gone, // the client stalled or went away: nothing to answer
}
const fn code(status: u16, code: &'static str) -> Fail {
    Fail::Code(status, code)
}

struct Head {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}
impl Head {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// The request line and headers (at most MAX_HEAD bytes), and whatever of the body came with them.
fn read_head(sock: &mut TcpStream, until: Instant) -> Result<(Head, Vec<u8>), Fail> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(code(431, "headers_too_large"));
        }
        read_some(sock, &mut chunk, until).and_then(|n| if n == 0 { Err(Fail::Gone) } else { Ok(n) }).map(|n| {
            buf.extend_from_slice(&chunk[..n]);
        })?;
    };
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
        headers.push((name.to_string(), value.trim_matches([' ', '\t']).to_string()));
    }
    let rest = buf[end + 4..].to_vec();
    Ok((Head { method: method.into(), path: path.into(), headers }, rest))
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

#[derive(serde::Deserialize)]
struct EmbedRequest {
    kind: Option<String>,
    texts: Option<Vec<String>>,
}

/// The JSON body checked against the contract: (kind, texts) or the 400 code.
pub fn parse_embed(body: &[u8]) -> Result<(Kind, Vec<String>), Fail> {
    let r: EmbedRequest = serde_json::from_slice(body).map_err(|_| code(400, "bad_json"))?;
    let kind = match r.kind.as_deref() {
        Some("query") => Kind::Query,
        Some("passage") => Kind::Passage,
        _ => return Err(code(400, "bad_kind")),
    };
    let texts = r.texts.unwrap_or_default();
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

// ---------------------------------------------------------------- the server

pub struct Server {
    pub engine: Engine,
    pub s: Settings,
    key: String,
    slots: Arc<Sem>,
    pending: Arc<Sem>,
    busy_engine: Arc<Sem>,
}

#[derive(Default)]
struct Log {
    texts: usize,
    chars: usize,
    tokens: usize,
    queue_ms: u128,
    infer_ms: u128,
}

impl Server {
    pub fn new(engine: Engine, s: Settings) -> Arc<Server> {
        Arc::new(Server {
            slots: sem(s.max_connections),
            pending: sem(s.max_pending),
            busy_engine: sem(1),
            key: model_key(),
            engine,
            s,
        })
    }

    /// Accepts forever. Past EMBEDBLAZE_MAX_CONNECTIONS a connection is answered 503 busy and closed at once.
    pub fn serve(self: Arc<Self>, listener: TcpListener) -> io::Result<()> {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { continue };
            let Some(slot) = acquire(&self.slots, None) else {
                let _ = sock.set_write_timeout(Some(Duration::from_millis(200)));
                let _ = sock.write_all(BUSY);
                // take what the client already sent, so closing doesn't reset the answer away (20 ms at most)
                let _ = sock.shutdown(Shutdown::Write);
                let _ = sock.set_read_timeout(Some(Duration::from_millis(20)));
                let _ = sock.read(&mut [0u8; 16384]);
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
        Ok(())
    }

    fn connection(&self, mut sock: TcpStream) {
        let started = Instant::now();
        let _ = sock.set_write_timeout(Some(self.s.io_timeout));
        let _ = sock.set_nodelay(true);
        let mut lg = Log::default();
        let mut route = "-";
        let mut body_read = false;
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            self.request(&mut sock, &mut lg, &mut route, &mut body_read, started)
        }))
        .unwrap_or(Err(code(500, "internal")));
        let status = match res {
            Ok(body) => self.write(&mut sock, 200, &body).map_or(0, |_| 200),
            Err(Fail::Gone) => 499,
            Err(Fail::Code(status, c)) => {
                let wrote = self.write(&mut sock, status, &format!("{{\"code\":\"{c}\"}}"));
                if wrote.is_ok() && !body_read {
                    drain(&mut sock); // unread body: let the client read our answer instead of a reset
                }
                status
            }
        };
        if route != "/health" || status != 200 {
            log(format!(
                "{{\"event\":\"request\",\"route\":\"{route}\",\"status\":{status},\"texts\":{},\"chars\":{},\"tokens\":{},\"queue_ms\":{},\"infer_ms\":{},\"total_ms\":{}}}",
                lg.texts,
                lg.chars,
                lg.tokens,
                lg.queue_ms,
                lg.infer_ms,
                started.elapsed().as_millis()
            ));
        }
    }

    fn request(
        &self,
        sock: &mut TcpStream,
        lg: &mut Log,
        route: &mut &'static str,
        body_read: &mut bool,
        started: Instant,
    ) -> Result<String, Fail> {
        let (head, mut body) = read_head(sock, started + self.s.header_timeout)?;
        let path = head.path.split('?').next().unwrap_or("");
        match (head.method.as_str(), path) {
            ("GET", "/health") => {
                *route = "/health";
                *body_read = true;
                return Ok(format!("{{\"model\":\"{}\",\"dims\":{DIMS}}}", self.key));
            }
            ("POST", "/v1/embed") => *route = "/v1/embed",
            (_, "/health" | "/v1/embed") => return Err(code(405, "method_not_allowed")),
            _ => return Err(code(404, "not_found")),
        }
        let auth = head.get("Authorization").unwrap_or("");
        let (scheme, given) = auth.split_once(' ').unwrap_or((auth, ""));
        if !scheme.eq_ignore_ascii_case("bearer") || !ct_eq(given.trim().as_bytes(), &self.s.token) {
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
        if length.len() > 9 || length.parse::<usize>().unwrap_or(usize::MAX) > MAX_BODY {
            return Err(code(413, "body_too_large"));
        }
        let length: usize = length.parse().unwrap_or(0);
        let _pending = acquire(&self.pending, None).ok_or(code(503, "busy"))?;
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
        *body_read = true;
        let (kind, texts) = parse_embed(&body)?;
        drop(body);
        lg.texts = texts.len();
        lg.chars = texts.iter().map(|t| t.chars().count()).sum();
        let ids = self.engine.encode(kind, &texts);
        drop(texts);
        lg.tokens = ids.iter().map(Vec::len).sum();
        let t = Instant::now();
        let _engine = acquire(&self.busy_engine, Some(t + self.s.queue_wait)).ok_or(code(503, "busy"))?;
        lg.queue_ms = t.elapsed().as_millis();
        let t = Instant::now();
        let vectors = self.engine.run(&ids).map_err(|e| {
            log(format!("{{\"event\":\"engine_error\",\"error\":{}}}", serde_json::Value::from(e)));
            code(500, "internal")
        })?;
        lg.infer_ms = t.elapsed().as_millis();
        drop(_engine);
        serde_json::to_string(&EmbedAnswer { model: &self.key, dims: DIMS, vectors }).map_err(|_| code(500, "internal"))
    }

    fn write(&self, sock: &mut TcpStream, status: u16, body: &str) -> io::Result<()> {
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
            401 => "WWW-Authenticate: Bearer\r\n",
            405 => "Allow: GET, POST\r\n",
            _ => "",
        };
        let head = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{extra}Connection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(head.as_bytes())?;
        sock.write_all(body.as_bytes())?;
        sock.flush()
    }
}

/// After answering a request whose body was never read: half-close, then read and drop what the client still
/// sends (at most twice the body limit, for 2 s). Closing on unread data would send a reset.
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
    }
}
