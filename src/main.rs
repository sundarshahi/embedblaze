//! embedblaze: the HTTP embedding server (README.md). Settings are EMBEDBLAZE_* environment variables.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use embedblaze::server::{env_num, log, quiet_panics, Server, Settings};
use embedblaze::{model_dir, model_key, Engine, Kind};

const HELP: &str = "embedblaze: multilingual-e5-small text embeddings over HTTP

Usage:
  embedblaze            serve (EMBEDBLAZE_TOKEN required; README.md)
  embedblaze --health   exit 0 if this machine's server answers GET /health with 200
  embedblaze --bench    load the model and time it: one JSON line (latency percentiles, memory)
  embedblaze --memory-peak   print this container's cgroup memory peak in bytes
  embedblaze --help | --version";

fn fatal(why: &str) -> ! {
    log(format!("{{\"event\":\"fatal\",\"error\":{}}}", serde_json::Value::from(why)));
    std::process::exit(1)
}

fn bind() -> String {
    std::env::var("EMBEDBLAZE_BIND").unwrap_or_else(|_| "127.0.0.1:8869".into())
}

fn threads() -> usize {
    env_num("EMBEDBLAZE_THREADS", 1.0).unwrap_or_else(|e| fatal(&e)) as usize
}

/// macOS keeps freed large blocks in a cache, read from MallocLargeCache when the process starts: over texts of varied
/// lengths it held ~85 MB (measured, vmmap "Malloc Large (empty)"). Off, by starting again with it set.
/// Linux needs nothing: the image's MALLOC_MMAP_THRESHOLD_ returns large blocks to the kernel when freed.
#[cfg(target_os = "macos")]
fn without_large_cache() {
    use std::os::unix::process::CommandExt;
    if std::env::var_os("MallocLargeCache").is_none() {
        let mut args = std::env::args_os();
        let me = std::env::current_exe().ok().or_else(|| args.next().map(Into::into));
        if let Some(me) = me {
            let err =
                std::process::Command::new(me).args(std::env::args_os().skip(1)).env("MallocLargeCache", "0").exec();
            eprintln!("re-exec without the large-block cache failed: {err}"); // carries on with it
        }
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    without_large_cache();
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("--help" | "-h") => return println!("{HELP}"),
        Some("--version" | "-V") => return println!("embedblaze {} {}", env!("CARGO_PKG_VERSION"), model_key()),
        Some("--health") => std::process::exit(health()),
        Some("--bench") => return bench(),
        Some("--memory-peak") => match std::fs::read_to_string("/sys/fs/cgroup/memory.peak") {
            Ok(s) => return print!("{}", s.trim()),
            Err(e) => fatal(&format!("cgroup v2 memory.peak: {e}")),
        },
        Some(a) => {
            eprintln!("unknown argument {a:?}\n\n{HELP}");
            std::process::exit(2)
        }
    }
    // the token first: without one, nothing is loaded and nothing listens
    let settings = Settings::from_env().unwrap_or_else(|e| fatal(&e));
    quiet_panics();
    let t = Instant::now();
    let engine = Engine::load(&model_dir(), threads()).unwrap_or_else(|e| fatal(&e));
    let listener = TcpListener::bind(bind()).unwrap_or_else(|e| fatal(&format!("EMBEDBLAZE_BIND {}: {e}", bind())));
    let addr = listener.local_addr().map(|a| a.to_string()).unwrap_or_default();
    log(format!(
        "{{\"event\":\"ready\",\"model\":\"{}\",\"listen\":\"{addr}\",\"threads\":{},\"load_ms\":{}}}",
        model_key(),
        threads(),
        t.elapsed().as_millis()
    ));
    if let Err(e) = Server::new(engine, settings).serve(listener) {
        fatal(&e.to_string());
    }
}

/// GET /health on the configured port, on this machine: 0 if it answers 200 (the image's HEALTHCHECK).
fn health() -> i32 {
    let port = bind().to_socket_addrs().ok().and_then(|mut a| a.next()).map_or(8869, |a| a.port());
    let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)) else {
        return 1;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = s.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let mut head = [0u8; 12];
    match s.read_exact(&mut head) {
        Ok(()) if &head[9..12] == b"200" => 0,
        _ => 1,
    }
}

/// Peak resident memory so far, MiB.
fn peak_mib() -> u64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let kb = if cfg!(target_os = "macos") { ru.ru_maxrss as u64 / 1024 } else { ru.ru_maxrss as u64 };
    kb / 1024
}

/// Resident memory now, MiB (Linux: /proc; elsewhere: ps).
fn rss_mib() -> u64 {
    if let Ok(s) = std::fs::read_to_string("/proc/self/statm") {
        let pages: u64 = s.split(' ').nth(1).and_then(|p| p.parse().ok()).unwrap_or(0);
        return (pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64) >> 20;
    }
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok()).unwrap_or(0) >> 10
}

fn percentiles(mut ms: Vec<f64>) -> (f64, f64) {
    ms.sort_by(f64::total_cmp);
    let at = |p: f64| ms[((ms.len() as f64 * p).ceil() as usize).clamp(1, ms.len()) - 1];
    ((at(0.5) * 10.0).round() / 10.0, (at(0.95) * 10.0).round() / 10.0)
}

/// Latency of 1 query and of 32 passages of ~300 tokens; memory after load and after 64-text batches.
fn bench() {
    let engine = Engine::load(&model_dir(), threads()).unwrap_or_else(|e| fatal(&e));
    let (idle_peak, idle) = (peak_mib(), rss_mib());
    let queries = ["how do I take time off", "बिदा कसरी लिने?", "talab pachi kaha download garne", "exportar a csv"];
    let mut q_ms = Vec::new();
    for i in 0..200 {
        let t = Instant::now();
        engine.embed(Kind::Query, &[queries[i % queries.len()].to_string()]).unwrap_or_else(|e| fatal(&e));
        q_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let sentence = "Attendance, leave and salary records for every branch are checked by the HR team each month. \
                    कर्मचारीको हाजिरी र बिदाको विवरण मासिक रूपमा पठाइन्छ। ";
    let passage = |n: usize| -> String {
        let mut s = format!("{n} ");
        while engine.tok.encode(&s).len() < 300 {
            s.push_str(sentence);
        }
        s
    };
    let batch32: Vec<String> = (0..32).map(passage).collect();
    let tokens: usize = engine.encode(Kind::Passage, &batch32).iter().map(Vec::len).sum();
    let mut p_ms = Vec::new();
    for _ in 0..10 {
        let t = Instant::now();
        engine.embed(Kind::Passage, &batch32).unwrap_or_else(|e| fatal(&e));
        p_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let (after32_peak, after32) = (peak_mib(), rss_mib());
    let batch64: Vec<String> = (0..64).map(|n| passage(n).repeat(2)).collect(); // 512 ids each: the worst case
    for _ in 0..3 {
        engine.embed(Kind::Passage, &batch64).unwrap_or_else(|e| fatal(&e));
    }
    let (q50, q95) = percentiles(q_ms);
    let (p50, p95) = percentiles(p_ms);
    println!(
        "{{\"threads\":{},\"query_ms_p50\":{q50},\"query_ms_p95\":{q95},\"passages32_tokens\":{tokens},\"passages32_ms_p50\":{p50},\"passages32_ms_p95\":{p95},\"rss_mib_after_load\":{idle},\"rss_mib_after_32x300\":{after32},\"rss_mib_after_64x512\":{},\"peak_mib_load\":{idle_peak},\"peak_mib_32x300\":{after32_peak},\"peak_mib_64x512\":{}}}",
        threads(),
        rss_mib(),
        peak_mib()
    );
}
