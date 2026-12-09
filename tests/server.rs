//! The HTTP contract (README.md), against real servers on 127.0.0.1. Needs the model files (EMBEDBLAZE_MODEL_DIR).
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use embedblaze::server::{Server, Settings};
use embedblaze::{model_dir, model_key, Engine, Kind};

const TOKEN: &str = "test-token-0123456789abcdef0123456789";

fn settings(max_connections: usize, max_pending: usize) -> Settings {
    Settings {
        token: TOKEN.into(),
        max_connections,
        max_pending,
        header_timeout: Duration::from_secs(2),
        body_timeout: Duration::from_secs(2),
        io_timeout: Duration::from_secs(5),
        queue_wait: Duration::from_secs(30),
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

/// Sends `raw`, returns (status, headers, body).
fn send(addr: SocketAddr, raw: &[u8]) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    s.write_all(raw).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), head.to_string(), body.to_string())
}

fn post(auth: Option<&str>, body: &str) -> (u16, String, String) {
    let auth = auth.map(|a| format!("Authorization: {a}\r\n")).unwrap_or_default();
    let raw = format!(
        "POST /v1/embed HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    send(server(), raw.as_bytes())
}
fn embed(body: &str) -> (u16, String, String) {
    post(Some(&format!("Bearer {TOKEN}")), body)
}

#[test]
fn health_needs_no_token_and_names_the_model() {
    let (status, _, body) = send(server(), b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(status, 200);
    assert_eq!(body, format!("{{\"model\":\"{}\",\"dims\":384}}", model_key()));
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
    assert_eq!(send(server(), b"GET /v1/embed HTTP/1.1\r\n\r\n").0, 405);
    assert_eq!(send(server(), b"GET /nope HTTP/1.1\r\n\r\n").0, 404);
    let raw = format!(
        "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
    );
    assert_eq!(send(server(), raw.as_bytes()).0, 411);
}

#[test]
fn vectors_are_normalized_and_in_input_order() {
    let texts = ["बिदा कसरी लिने?", "how do I reset my password", "", "talab pachi kaha download garne"];
    let (status, head, body) = embed(&serde_json::json!({"kind": "query", "texts": texts}).to_string());
    assert_eq!(status, 200);
    assert!(head.contains("Content-Type: application/json"));
    #[derive(serde::Deserialize)]
    struct Answer {
        model: String,
        dims: usize,
        vectors: Vec<Vec<f32>>,
    }
    let a: Answer = serde_json::from_str(&body).unwrap();
    assert_eq!((a.model, a.dims, a.vectors.len()), (model_key(), 384, 4));
    let engine = Engine::load(&model_dir(), 1).unwrap();
    for (t, v) in texts.iter().zip(&a.vectors) {
        assert_eq!(v.len(), 384);
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
        let alone = &engine.embed(Kind::Query, &[t.to_string()]).unwrap()[0];
        assert_eq!(v, alone, "{t}"); // same text, same vector, in its own place
    }
    // query and passage prefixes give different vectors
    let p: Answer = serde_json::from_str(&embed(r#"{"kind":"passage","texts":[""]}"#).2).unwrap();
    assert_ne!(p.vectors[0], a.vectors[2]);
}

#[test]
fn bounded_connections_and_queue() {
    let addr = start(settings(1, 1));
    // the one connection slot taken by an idle client: the next is turned away at once
    let idle = TcpStream::connect(addr).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let (status, _, body) = send(addr, b"GET /health HTTP/1.1\r\n\r\n");
    assert_eq!((status, body.as_str()), (503, r#"{"code":"busy"}"#));
    drop(idle);
    std::thread::sleep(Duration::from_millis(2500)); // its header deadline (2 s) frees the slot
    assert_eq!(send(addr, b"GET /health HTTP/1.1\r\n\r\n").0, 200);

    let addr = start(settings(4, 1));
    // the one queue place held by a request whose body is still coming: the next is busy
    let mut slow = TcpStream::connect(addr).unwrap();
    write!(slow, "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 100\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let body = r#"{"kind":"query","texts":["x"]}"#;
    let raw = format!(
        "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (status, _, got) = send(addr, raw.as_bytes());
    assert_eq!((status, got.as_str()), (503, r#"{"code":"busy"}"#));
}

fn binary(token: Option<&str>) -> std::process::Child {
    let mut c = Command::new(env!("CARGO_BIN_EXE_embedblaze"));
    c.env_remove("EMBEDBLAZE_TOKEN").env("EMBEDBLAZE_BIND", "127.0.0.1:0").stderr(Stdio::piped());
    if let Some(t) = token {
        c.env("EMBEDBLAZE_TOKEN", t);
    }
    c.spawn().unwrap()
}

#[test]
fn refuses_to_start_without_a_strong_token() {
    for token in [None, Some(""), Some("short"), Some(&*format!("{} {}", &TOKEN[..20], &TOKEN[..20]))] {
        let out = binary(token).wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{token:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("EMBEDBLAZE_TOKEN"));
    }
}

#[test]
fn logs_never_hold_text() {
    let mut child = binary(Some(TOKEN));
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    let addr: SocketAddr = ready["listen"].as_str().unwrap().parse().unwrap();
    let body = r#"{"kind":"passage","texts":["SECRET-MARKER salary of Ram is 50000"]}"#;
    let raw = format!(
        "POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(send(addr, raw.as_bytes()).0, 200);
    let bad =
        format!("POST /v1/embed HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 14\r\n\r\nSECRET-MARKER!");
    assert_eq!(send(addr, bad.as_bytes()).0, 400);
    child.kill().unwrap();
    let mut log = String::new();
    err.read_to_string(&mut log).unwrap();
    let _ = child.wait();
    assert!(!log.contains("SECRET") && !log.contains("50000"), "{log}");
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
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(err.contains("tokenizer.json: SHA-256"), "{err}");
}
