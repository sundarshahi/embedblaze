//! The HTTP contract (docs/api.md), against real servers on 127.0.0.1. Needs the model files (EMBEDBLAZE_MODEL_DIR).
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use embedblaze::server::{Server, Settings};
use embedblaze::{model_dir, model_key, Engine, Kind};

const TOKEN: &str = "test-token-0123456789abcdef0123456789";

fn settings(max_connections: usize, max_pending: usize) -> Settings {
    Settings {
        token: TOKEN.into(),
        metrics_token: None,
        max_connections,
        max_pending,
        header_timeout: Duration::from_secs(2),
        body_timeout: Duration::from_secs(2),
        io_timeout: Duration::from_secs(5),
        queue_wait: Duration::from_secs(30),
        shutdown_timeout: Duration::from_secs(5),
    }
}

fn start(s: Settings) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = Server::new(Engine::load(&model_dir(), 1).unwrap(), s);
    std::thread::spawn(move || srv.serve(listener));
    addr
}

fn server() -> SocketAddr {
    static ADDR: OnceLock<SocketAddr> = OnceLock::new();
    *ADDR.get_or_init(|| start(settings(16, 8)))
}

fn engine() -> &'static Engine {
    static E: OnceLock<Engine> = OnceLock::new();
    E.get_or_init(|| Engine::load(&model_dir(), 1).unwrap())
}

/// Sends `raw`, returns (status, headers, body).
fn send(addr: SocketAddr, raw: &[u8]) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    s.write_all(raw).unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), head.to_string(), body.to_string())
}

fn post_raw(addr: SocketAddr, auth: Option<&str>, body: &[u8]) -> (u16, String, String) {
    let auth = auth.map(|a| format!("Authorization: {a}\r\n")).unwrap_or_default();
    let mut raw = format!(
        "POST /v1/embed HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    send(addr, &raw)
}
fn post(auth: Option<&str>, body: &str) -> (u16, String, String) {
    post_raw(server(), auth, body.as_bytes())
}
fn embed(body: &str) -> (u16, String, String) {
    post(Some(&format!("Bearer {TOKEN}")), body)
}

#[derive(serde::Deserialize)]
struct Answer {
    model: String,
    dims: usize,
    vectors: Vec<Vec<f32>>,
}
fn vectors(kind: &str, texts: &[String]) -> Vec<Vec<f32>> {
    let (status, _, body) = embed(&serde_json::json!({"kind": kind, "texts": texts}).to_string());
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Answer>(&body).unwrap().vectors
}

#[test]
fn health_needs_no_token_and_names_the_model() {
    let (status, _, body) = send(server(), b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(status, 200);
    assert_eq!(body, format!("{{\"status\":\"ready\",\"model\":\"{}\",\"dims\":384}}", model_key()));
    assert!(model_key().starts_with("multilingual-e5-small-int8@") && model_key().len() == 27 + 12);
}

#[test]
fn token_is_required() {
    let body = r#"{"kind":"query","texts":["x"]}"#;
    for auth in [None, Some("Bearer wrong"), Some(&*format!("Basic {TOKEN}")), Some(&*format!("Bearer {TOKEN}x"))] {
        let (status, head, body) = post(auth, body);
        assert_eq!((status, body.as_str()), (401, r#"{"code":"unauthorized"}"#), "{auth:?}");
        assert!(head.contains("WWW-Authenticate: Bearer"));
    }
    assert_eq!(post(Some(&format!("bearer {TOKEN}")), body).0, 200);
}

#[test]
fn contract_error_codes() {
    let cases = [
        ("{", "bad_json"),
        (r#"{"kind":"query","texts":[null]}"#, "bad_json"),
        (r#"{"kind":"doc","texts":["x"]}"#, "bad_kind"),
        (r#"{"kind":"query","texts":[]}"#, "no_texts"),
        (r#"{"kind":"query"}"#, "no_texts"),
    ];
    for (body, code) in cases {
        let (status, _, got) = embed(body);
        assert_eq!((status, got), (400, format!("{{\"code\":\"{code}\"}}")), "{body}");
    }
    let many = serde_json::json!({"kind": "query", "texts": vec!["a"; 65]}).to_string();
    assert_eq!(embed(&many).2, r#"{"code":"too_many_texts"}"#);
    let long = serde_json::json!({"kind": "passage", "texts": ["ok", "न".repeat(8001)]}).to_string();
    assert_eq!(embed(&long).2, r#"{"code":"text_too_long"}"#);
}

#[test]
fn body_limit_is_checked_before_reading() {
    // 512 KB + 1 declared, never sent: answered at once, and the client reads the answer (no reset)
    let raw = format!(
        "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n",
        512 * 1024 + 1
    );
    let (status, _, body) = send(server(), raw.as_bytes());
    assert_eq!((status, body.as_str()), (413, r#"{"code":"body_too_large"}"#));
    // exactly at the limit is read (and then judged on its content)
    let json = r#"{"kind":"query","texts":["x"]}"#;
    let body = format!("{json}{}", " ".repeat(512 * 1024 - json.len()));
    assert_eq!(body.len(), 512 * 1024);
    assert_eq!(embed(&body).0, 200);
}

#[test]
fn unknown_routes_and_methods() {
    // Allow names the methods of that path only (RFC 9110)
    let (status, head, _) = send(server(), b"GET /v1/embed HTTP/1.1\r\n\r\n");
    assert_eq!((status, head.contains("\r\nAllow: POST\r\n")), (405, true), "{head}");
    let (status, head, _) = send(server(), b"POST /metrics HTTP/1.1\r\n\r\n");
    assert_eq!((status, head.contains("\r\nAllow: GET\r\n")), (405, true), "{head}");
    let (status, head, _) = send(server(), b"OPTIONS /health HTTP/1.1\r\n\r\n");
    assert_eq!((status, head.contains("\r\nAllow: GET\r\n")), (405, true), "{head}");
    assert_eq!(send(server(), b"GET /nope HTTP/1.1\r\n\r\n").0, 404);
}

#[test]
fn vectors_are_normalized_and_in_input_order() {
    let texts = ["बिदा कसरी लिने?", "how do I reset my password", "", "talab pachi kaha download garne"];
    let (status, head, body) = embed(&serde_json::json!({"kind": "query", "texts": texts}).to_string());
    assert_eq!(status, 200);
    assert!(head.contains("Content-Type: application/json"));
    let a: Answer = serde_json::from_str(&body).unwrap();
    assert_eq!((a.model, a.dims, a.vectors.len()), (model_key(), 384, 4));
    for (t, v) in texts.iter().zip(&a.vectors) {
        assert_eq!(v.len(), 384);
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
        let alone = &engine().embed(Kind::Query, &[t.to_string()]).unwrap()[0];
        assert_eq!(v, alone, "{t}"); // same text, same vector, in its own place
    }
    // query and passage prefixes give different vectors
    let p: Answer = serde_json::from_str(&embed(r#"{"kind":"passage","texts":[""]}"#).2).unwrap();
    assert_ne!(p.vectors[0], a.vectors[2]);
}

/// Hostile and odd text: each gets a unit vector (or a 400 when it isn't text at all), and the server stays up.
#[test]
fn odd_texts_never_break_it() {
    let auth = format!("Bearer {TOKEN}");
    // not UTF-8; lone surrogates in escapes; nesting past the JSON depth limit
    for body in [
        &b"{\"kind\":\"query\",\"texts\":[\"\xc3\x28 \xed\xa0\x80\"]}"[..],
        br#"{"kind":"query","texts":["\ud800"]}"#,
        br#"{"kind":"query","texts":["a\udfffb"]}"#,
        format!(r#"{{"kind":"query","texts":["x"],"x":{}}}"#, "[".repeat(100_000)).as_bytes(),
    ] {
        let (status, _, got) = post_raw(server(), Some(&auth), body);
        assert_eq!((status, got.as_str()), (400, r#"{"code":"bad_json"}"#));
    }
    let c = |ch: &str| ch.repeat(8000 / ch.chars().count());
    let texts = vec![
        "a\0b\u{1}\u{7f}".to_string(),
        "\0".repeat(8000),
        c("a"),
        c("क"),
        c("😀"),
        c("\u{200b}"), // zero-width space
        c("\u{200d}"), // zero-width joiner
        c("\u{301}"),  // combining acute, no base: one grapheme of 8,000 marks
        format!("a{}", c("\u{301}").chars().skip(1).collect::<String>()),
        c("क्षि"),      // Devanagari conjunct with virama and vowel sign
        c("\u{94d}"),  // virama alone
        c("ع"),        // Arabic (RTL)
        c("\u{202e}"), // right-to-left override
        c("👨‍👩‍👧"),       // ZWJ family
        c("🇳🇵"),       // regional indicators
        c("\u{feff}"), // BOM
        c("\u{fffd}"), // replacement character
        c("<s>"),
        c("</s><unk>"),
        c("▁"),
        c(" "),
        c("\n\t"),
        "a".repeat(7998) + " b",
    ];
    for t in &texts {
        assert!(t.chars().count() <= 8000);
    }
    for (kind, half) in
        [("query", &texts[..12]), ("passage", &texts[..12]), ("query", &texts[12..]), ("passage", &texts[12..])]
    {
        for (t, v) in half.iter().zip(vectors(kind, half)) {
            let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            assert!(v.len() == 384 && (norm - 1.0).abs() < 1e-4 && v.iter().all(|x| x.is_finite()), "{:?}", &t[..9]);
        }
    }
    assert_eq!(send(server(), b"GET /health HTTP/1.1\r\n\r\n").0, 200);
}

/// The model's limit is 512 ids: a text is cut there, so whatever follows it changes nothing.
#[test]
fn texts_are_cut_at_512_tokens() {
    let tok = &engine().tok;
    let mut text = String::new();
    while tok.encode(&format!("passage: {text}")).len() < 512 {
        text.push_str("बिदा leave ");
    }
    let ids = tok.encode(&format!("passage: {text}"));
    assert_eq!((ids.len(), ids[0], ids[511]), (512, 0, 2));
    let longer = format!("{text} and then a great deal more text that the model never sees");
    let v = vectors("passage", &[text, longer]);
    assert_eq!(v[0], v[1]);
}

#[test]
fn metrics_count_without_text_or_token() {
    let marker = "METRICS-MARKER-7f3a";
    assert_eq!(embed(&serde_json::json!({"kind": "passage", "texts": [marker]}).to_string()).0, 200);
    let (status, head, body) = send(server(), b"GET /metrics HTTP/1.1\r\n\r\n");
    assert_eq!(status, 200);
    assert!(head.contains("Content-Type: text/plain; version=0.0.4"));
    for want in [
        "embedblaze_requests_total{route=\"/v1/embed\",status=\"200\"}",
        "embedblaze_busy_total{limit=\"engine\"}",
        "embedblaze_embed_seconds_bucket{kind=\"passage\",le=\"+Inf\"}",
        "embedblaze_embed_seconds_count{kind=\"passage\"}",
        "embedblaze_texts_total{kind=\"passage\"}",
        "embedblaze_connections_open ",
        &format!("embedblaze_build_info{{version=\"{}\",model=\"{}\"}} 1", env!("CARGO_PKG_VERSION"), model_key()),
    ] {
        assert!(body.contains(want), "{want} not in\n{body}");
    }
    assert!(!body.contains(marker) && !body.contains(TOKEN));
}

#[test]
fn metrics_ask_for_their_token_when_one_is_set() {
    let other = "metrics-token-0123456789abcdef01234567";
    let addr = start(Settings { metrics_token: Some(other.into()), ..settings(16, 8) });
    let get = |auth: &str| send(addr, format!("GET /metrics HTTP/1.1\r\n{auth}\r\n").as_bytes());
    assert_eq!(get("").0, 401);
    assert_eq!(get(&format!("Authorization: Bearer {TOKEN}\r\n")).0, 401);
    let (status, _, body) = get(&format!("Authorization: Bearer {other}\r\n"));
    assert_eq!(status, 200);
    assert!(body.contains("embedblaze_build_info"));
    assert_eq!(send(addr, b"GET /health HTTP/1.1\r\n\r\n").0, 200);
}

#[test]
fn bounded_connections_and_queue() {
    let addr = start(settings(1, 1));
    // the one connection slot taken by an idle client: the next is turned away at once
    let idle = TcpStream::connect(addr).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let (status, head, body) = send(addr, b"GET /health HTTP/1.1\r\n\r\n");
    assert_eq!((status, body.as_str()), (503, r#"{"code":"busy"}"#));
    assert!(head.contains("\r\nX-Content-Type-Options: nosniff\r\n"), "{head}");
    drop(idle);
    std::thread::sleep(Duration::from_millis(2500)); // its header deadline (2 s) frees the slot
    assert_eq!(send(addr, b"GET /health HTTP/1.1\r\n\r\n").0, 200);

    let addr = start(settings(4, 1));
    // the one queue place held by a request whose body is still coming: the next is busy
    let mut slow = TcpStream::connect(addr).unwrap();
    write!(slow, "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 100\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let body = r#"{"kind":"query","texts":["x"]}"#;
    let (status, _, got) = post_raw(addr, Some(&format!("Bearer {TOKEN}")), body.as_bytes());
    assert_eq!((status, got.as_str()), (503, r#"{"code":"busy"}"#));
}

/// 300 connections at once against 4 slots: every one is answered 503 or closed, none hangs, and the server
/// answers normally right after.
#[test]
fn connection_flood_is_turned_away() {
    let addr = start(settings(4, 2));
    let t = Instant::now();
    let flood: Vec<TcpStream> = (0..300).filter_map(|_| TcpStream::connect(addr).ok()).collect();
    let mut busy = 0;
    for mut s in flood.into_iter().skip(4) {
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out); // a 503, or closed unanswered when the turn-away queue was full
        busy += usize::from(out.contains("503"));
    }
    assert!(busy > 0 && t.elapsed() < Duration::from_secs(10), "{busy} busy in {:?}", t.elapsed());
    std::thread::sleep(Duration::from_millis(2500)); // the 4 held slots time out (2 s)
    assert_eq!(send(addr, b"GET /health HTTP/1.1\r\n\r\n").0, 200);
}

/// A client sending its head one byte at a time is dropped at the header deadline (2 s here), unanswered.
#[test]
fn slowloris_is_dropped_at_the_deadline() {
    let mut s = TcpStream::connect(server()).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let t = Instant::now();
    let mut closed = false;
    for b in b"GET /health HTTP/1.1\r\nX-Slow: ".iter().cycle().take(200) {
        if s.write_all(&[*b]).is_err() || matches!(s.read(&mut [0u8; 64]), Ok(0)) {
            closed = true;
            break;
        }
    }
    assert!(closed && t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    // the same for a body that trickles
    let mut s = TcpStream::connect(server()).unwrap();
    write!(s, "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 1000\r\n\r\n{{").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let t = Instant::now();
    assert_eq!(s.read(&mut [0u8; 64]).unwrap_or(0), 0);
    assert!(t.elapsed() < Duration::from_secs(4));
}

#[test]
fn huge_headers_are_refused() {
    let raw = format!("GET /health HTTP/1.1\r\nX-Big: {}\r\n\r\n", "a".repeat(9000));
    let (status, _, body) = send(server(), raw.as_bytes());
    assert_eq!((status, body.as_str()), (431, r#"{"code":"headers_too_large"}"#));
    let raw = format!("GET /health HTTP/1.1\r\n{}\r\n", "X: y\r\n".repeat(2000));
    assert_eq!(send(server(), raw.as_bytes()).0, 431);
}

/// Chunked bodies are refused at once with 411, also while the client keeps sending chunks.
#[test]
fn chunked_bodies_are_refused_without_hanging() {
    let mut s = TcpStream::connect(server()).unwrap();
    write!(s, "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nTransfer-Encoding: chunked\r\n\r\n")
        .unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let t = Instant::now();
    let mut got = [0u8; 12];
    s.read_exact(&mut got).unwrap();
    assert_eq!(&got[9..12], b"411");
    for _ in 0..50 {
        if s.write_all(b"10\r\n0123456789abcdef\r\n").is_err() {
            break;
        }
    }
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest); // closed by the server within its 2 s drain
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
}

/// One answer per connection: a pipelined second request gets nothing, and the first answer isn't reset away.
#[test]
fn keep_alive_is_not_kept() {
    let raw =
        b"GET /health HTTP/1.1\r\nConnection: keep-alive\r\n\r\nGET /health HTTP/1.1\r\nConnection: keep-alive\r\n\r\n";
    let (status, head, body) = send(server(), raw);
    assert_eq!(status, 200);
    assert!(head.contains("Connection: close"));
    assert!(!body.contains("HTTP/1.1"), "{body}");
}

/// While a passage batch runs, queries go first: each waits at most for the text in hand.
#[test]
fn queries_overtake_a_passage_batch() {
    let addr = start(settings(8, 4));
    let mut text = String::new();
    while engine().tok.encode(&format!("passage: {text}")).len() < 512 {
        text.push_str("attendance बिदा salary ");
    }
    let batch = serde_json::json!({"kind": "passage", "texts": vec![text; 24]}).to_string();
    let auth = format!("Bearer {TOKEN}");
    let started = Instant::now();
    let backfill = {
        let auth = auth.clone();
        std::thread::spawn(move || (post_raw(addr, Some(&auth), batch.as_bytes()).0, started.elapsed()))
    };
    std::thread::sleep(Duration::from_millis(300));
    let mut worst = Duration::ZERO;
    for i in 0..5 {
        let t = Instant::now();
        let (status, _, _) =
            post_raw(addr, Some(&auth), format!(r#"{{"kind":"query","texts":["leave {i}"]}}"#).as_bytes());
        assert_eq!(status, 200);
        worst = worst.max(t.elapsed());
    }
    let queries_done = started.elapsed();
    let (status, batch_took) = backfill.join().unwrap();
    assert_eq!(status, 200);
    assert!(queries_done < batch_took, "the batch ({batch_took:?}) ended before the queries ({queries_done:?})");
    assert!(worst < Duration::from_millis(1500), "a query waited {worst:?} behind the batch ({batch_took:?})");
}

/// A backfill sending more batches at once than EMBEDBLAZE_MAX_PENDING: the surplus batches are refused, queries
/// still get a place and an answer.
#[test]
fn many_concurrent_batches_leave_room_for_queries() {
    let addr = start(settings(32, 8));
    let auth = format!("Bearer {TOKEN}");
    let batch =
        serde_json::json!({"kind": "passage", "texts": vec!["attendance बिदा salary ".repeat(40); 16]}).to_string();
    let backfill: Vec<_> = (0..10)
        .map(|_| {
            let (auth, batch) = (auth.clone(), batch.clone());
            std::thread::spawn(move || post_raw(addr, Some(&auth), batch.as_bytes()).0)
        })
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    for i in 0..5 {
        let t = Instant::now();
        let (status, _, _) =
            post_raw(addr, Some(&auth), format!(r#"{{"kind":"query","texts":["leave {i}"]}}"#).as_bytes());
        assert_eq!(status, 200, "query {i}");
        assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
        std::thread::sleep(Duration::from_millis(100));
    }
    let codes: Vec<u16> = backfill.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(codes.iter().all(|c| [200, 503].contains(c)) && codes.contains(&200), "{codes:?}");
}

/// Callers that time out and go away: their batches stop at the next text instead of running for nobody.
#[test]
fn abandoned_batches_stop() {
    let addr = start(settings(16, 8));
    let batch =
        serde_json::json!({"kind": "passage", "texts": vec!["attendance बिदा salary ".repeat(60); 32]}).to_string();
    for _ in 0..4 {
        let mut s = TcpStream::connect(addr).unwrap();
        let head = format!(
            "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n",
            batch.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(batch.as_bytes()).unwrap();
        drop(s); // ~11 s of work each, then nobody to answer
    }
    std::thread::sleep(Duration::from_millis(1500));
    let t = Instant::now();
    let (status, _, _) = post_raw(addr, Some(&format!("Bearer {TOKEN}")), br#"{"kind":"passage","texts":["x"]}"#);
    assert_eq!(status, 200);
    assert!(t.elapsed() < Duration::from_secs(3), "waited {:?} behind abandoned batches", t.elapsed());
}

// ---------------------------------------------------------------- the binary

fn binary(token: Option<&str>, env: &[(&str, &str)]) -> Child {
    let mut c = Command::new(env!("CARGO_BIN_EXE_embedblaze"));
    c.env_remove("EMBEDBLAZE_TOKEN").env("EMBEDBLAZE_BIND", "127.0.0.1:0").stderr(Stdio::piped());
    if let Some(t) = token {
        c.env("EMBEDBLAZE_TOKEN", t);
    }
    c.envs(env.iter().copied()).spawn().unwrap()
}

/// The binary, serving: its address (from the "ready" line) and its log.
fn serving(env: &[(&str, &str)]) -> (Child, SocketAddr, BufReader<ChildStderr>) {
    let mut child = binary(Some(TOKEN), env);
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["event"], "ready", "{line}");
    (child, ready["listen"].as_str().unwrap().parse().unwrap(), err)
}

fn sigterm(child: &Child) {
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
}

#[test]
fn refuses_to_start_without_a_strong_token_or_with_bad_settings() {
    for token in [None, Some(""), Some("short"), Some(&*format!("{} {}", &TOKEN[..20], &TOKEN[..20]))] {
        let out = binary(token, &[]).wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{token:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("EMBEDBLAZE_TOKEN"));
    }
    for (name, value) in [
        ("EMBEDBLAZE_THREADS", "0"),
        ("EMBEDBLAZE_THREADS", "1000"),
        ("EMBEDBLAZE_MAX_CONNECTIONS", "1.5"),
        ("EMBEDBLAZE_QUEUE_WAIT_S", "1e300"),
        ("EMBEDBLAZE_SHUTDOWN_S", "-1"),
        ("EMBEDBLAZE_METRICS_TOKEN", "short"),
    ] {
        let out = binary(Some(TOKEN), &[(name, value)]).wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{name}={value}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(name), "{name}");
    }
}

#[test]
fn flags_and_exit_codes() {
    let run = |args: &[&str], env: &[(&str, &str)]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_embedblaze"));
        c.args(args).envs(env.iter().copied()).output().unwrap()
    };
    let v = run(&["--version"], &[]);
    assert_eq!(v.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&v.stdout).trim(),
        format!("embedblaze {} {}", env!("CARGO_PKG_VERSION"), model_key())
    );
    let h = run(&["--help"], &[]);
    assert!(h.status.success() && String::from_utf8_lossy(&h.stdout).contains("EMBEDBLAZE_SHUTDOWN_S"));
    assert_eq!(run(&["--nope"], &[]).status.code(), Some(2));
    // --health: 0 against a live server, 1 against a closed port
    let (mut child, addr, _err) = serving(&[]);
    let bind = addr.to_string();
    assert_eq!(run(&["--healthcheck"], &[("EMBEDBLAZE_BIND", &bind)]).status.code(), Some(0));
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(run(&["--health"], &[("EMBEDBLAZE_BIND", &bind)]).status.code(), Some(1));
    // a bind that doesn't parse is a failed check, even with something healthy on the default port
    if let Ok(l) = TcpListener::bind("127.0.0.1:8869") {
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
            }
        });
        assert_eq!(run(&["--health"], &[("EMBEDBLAZE_BIND", "127.0.0.1:8869")]).status.code(), Some(0));
    }
    assert_eq!(run(&["--health"], &[("EMBEDBLAZE_BIND", "garbage")]).status.code(), Some(1));
}

/// SIGTERM: no new connections, the request in flight is answered, exit 0.
#[test]
fn sigterm_finishes_requests_in_flight_then_exits_0() {
    let (mut child, addr, mut err) = serving(&[]);
    let texts = vec!["attendance बिदा salary ".repeat(60); 6]; // ~2 s on 1 thread
    let body = serde_json::json!({"kind": "passage", "texts": texts}).to_string();
    let inflight = std::thread::spawn(move || post_raw(addr, Some(&format!("Bearer {TOKEN}")), body.as_bytes()).0);
    std::thread::sleep(Duration::from_millis(400));
    sigterm(&child);
    std::thread::sleep(Duration::from_millis(400));
    assert!(TcpStream::connect(addr).is_err(), "still accepting after SIGTERM");
    assert_eq!(inflight.join().unwrap(), 200);
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let mut log = String::new();
    err.read_to_string(&mut log).unwrap();
    assert!(log.contains(r#""event":"stopping""#) && log.contains(r#""event":"stopped","unfinished":0"#), "{log}");
}

/// SIGTERM with a request that outlasts EMBEDBLAZE_SHUTDOWN_S: exit 0 at the deadline, the request unfinished.
#[test]
fn sigterm_deadline_bounds_the_wait() {
    let (mut child, addr, mut err) = serving(&[("EMBEDBLAZE_SHUTDOWN_S", "1")]);
    let texts = vec!["attendance बिदा salary ".repeat(200); 64]; // ~20 s on 1 thread
    let body = serde_json::json!({"kind": "passage", "texts": texts}).to_string();
    let inflight = std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        let head = format!(
            "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        out.len()
    });
    std::thread::sleep(Duration::from_millis(500));
    let t = Instant::now();
    sigterm(&child);
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    assert_eq!(inflight.join().unwrap(), 0); // closed unanswered: the caller falls back
    let mut log = String::new();
    err.read_to_string(&mut log).unwrap();
    assert!(log.contains(r#""event":"stopped","unfinished":1"#), "{log}");
}

#[test]
fn logs_never_hold_text() {
    let (mut child, addr, mut err) = serving(&[]);
    let body = r#"{"kind":"passage","texts":["SECRET-MARKER salary of Ram is 50000"]}"#;
    assert_eq!(post_raw(addr, Some(&format!("Bearer {TOKEN}")), body.as_bytes()).0, 200);
    assert_eq!(post_raw(addr, Some(&format!("Bearer {TOKEN}")), b"SECRET-MARKER!").0, 400);
    sigterm(&child);
    let mut log = String::new();
    err.read_to_string(&mut log).unwrap();
    let _ = child.wait();
    assert!(!log.contains("SECRET") && !log.contains("50000") && !log.contains(TOKEN), "{log}");
    assert!(log.contains(r#""texts":1"#) && log.contains(r#""status":400"#), "{log}");
}

#[test]
fn files_are_checked_against_their_pins() {
    let dir = std::env::temp_dir().join(format!("embedblaze-pin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["body.onnx", "embeddings.bin"] {
        let _ = std::os::unix::fs::symlink(model_dir().join(f), dir.join(f));
    }
    let mut tok = std::fs::read(model_dir().join("tokenizer.json")).unwrap();
    tok.push(b' ');
    std::fs::write(dir.join("tokenizer.json"), tok).unwrap();
    let err = Engine::load(&dir, 1).err().unwrap();
    assert!(err.contains("tokenizer.json: SHA-256"), "{err}");
    // body.onnx is checked before ONNX Runtime parses it: bytes that aren't a model fail the pin, not the parser
    std::fs::remove_file(dir.join("body.onnx")).unwrap();
    std::fs::write(dir.join("body.onnx"), b"not a model").unwrap();
    let err = Engine::load(&dir, 1).err().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(err.contains("body.onnx: SHA-256"), "{err}");
}
