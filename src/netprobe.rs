//! SPIKE, not for release: `GET /api/netprobe?host=<PC IPv4>&port=<n>&size=<bytes>[&local=<path>]` measures reading a
//! file a PC serves over HTTP with Range requests (`GET /f`, `tools/netprobe-pc`), the way network play (design B1)
//! would read a `.p5z`: the time of one small read, throughput by block size and parallel connections at random
//! offsets, the same reads from a file on a local drive (`local`), and the loopback hop ampr-emu-ng would add
//! (127.0.0.1). Answers one JSON object; reads only, writes nothing.

use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One probe at a time: two would share the link and measure each other.
static RUN: Mutex<()> = Mutex::new(());

const BUDGET: u64 = 256 << 20; // bytes per throughput run
const MAX_RUN: Duration = Duration::from_secs(6); // and at most this long
const LOOP_BUDGET: u64 = 1 << 30;

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v))
}

/// `%XX` and `+` of a query value.
fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(x) => {
                        out.push(x);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn other(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::Other, msg)
}

/// xorshift64*, enough to spread reads over the file.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// A 4 KiB-aligned offset where `len` bytes still fit in `size`.
    fn offset(&mut self, size: u64, len: u64) -> u64 {
        let room = size.saturating_sub(len) / 4096;
        if room == 0 { 0 } else { (self.next() % room) * 4096 }
    }
}

/// One kept-alive HTTP/1.1 connection to the PC.
struct Conn {
    r: BufReader<TcpStream>,
}

impl Conn {
    fn open(addr: SocketAddr) -> io::Result<Conn> {
        let s = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        s.set_read_timeout(Some(Duration::from_secs(15)))?;
        s.set_write_timeout(Some(Duration::from_secs(15)))?;
        let _ = s.set_nodelay(true);
        Ok(Conn { r: BufReader::with_capacity(256 << 10, s) })
    }

    /// `len` bytes at `off` of the PC's file into `buf`.
    fn get(&mut self, off: u64, len: usize, buf: &mut Vec<u8>) -> io::Result<()> {
        let req = format!("GET /f HTTP/1.1\r\nHost: maxpack\r\nRange: bytes={}-{}\r\n\r\n", off, off + len as u64 - 1);
        self.r.get_mut().write_all(req.as_bytes())?;
        let mut line = String::new();
        if self.r.read_line(&mut line)? == 0 {
            return Err(other("the PC closed the connection".into()));
        }
        if !line.starts_with("HTTP/1.1 206") {
            return Err(other(format!("the PC answered {}", line.trim())));
        }
        let mut clen = None;
        loop {
            line.clear();
            if self.r.read_line(&mut line)? == 0 {
                return Err(other("the PC closed the connection in the headers".into()));
            }
            let t = line.trim_end();
            if t.is_empty() {
                break;
            }
            if let Some((k, v)) = t.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    clen = v.trim().parse::<usize>().ok();
                }
            }
        }
        match clen {
            Some(n) if n == len => {}
            n => return Err(other(format!("the PC sent {n:?} bytes for {len}"))),
        }
        buf.resize(len, 0);
        self.r.read_exact(buf)
    }
}

/// Milliseconds of sorted latencies: p50, p95, max.
fn lat(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    json!({"p50_ms": round(at(0.5)), "p95_ms": round(at(0.95)), "max_ms": round(v[v.len() - 1]), "reads": v.len()})
}

fn round(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// `threads` workers, each running `read(block, rng)` until the bytes reach `budget` or `MAX_RUN` passes.
fn run<F, S>(threads: usize, block: usize, budget: u64, max: Duration, setup: S) -> Value
where
    S: Fn(u64) -> io::Result<F> + Sync,
    F: FnMut(&mut Vec<u8>, &mut Rng) -> io::Result<()>,
{
    let done = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let lats = Mutex::new(Vec::new());
    let errors = Mutex::new(Vec::<String>::new());
    let start = Instant::now();
    std::thread::scope(|sc| {
        for t in 0..threads {
            let (done, stop, lats, errors, setup) = (&done, &stop, &lats, &errors, &setup);
            sc.spawn(move || {
                let mut read = match setup(t as u64) {
                    Ok(f) => f,
                    Err(e) => {
                        errors.lock().unwrap_or_else(|e| e.into_inner()).push(e.to_string());
                        return;
                    }
                };
                let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ ((t as u64 + 1) << 32) ^ crate::sys::uptime_ms());
                let mut buf = Vec::with_capacity(block);
                let mut mine = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let t0 = Instant::now();
                    if let Err(e) = read(&mut buf, &mut rng) {
                        errors.lock().unwrap_or_else(|e| e.into_inner()).push(e.to_string());
                        break;
                    }
                    mine.push(t0.elapsed().as_secs_f64() * 1000.0);
                    let total = done.fetch_add(block as u64, Ordering::Relaxed) + block as u64;
                    if total >= budget || start.elapsed() >= max {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                lats.lock().unwrap_or_else(|e| e.into_inner()).extend(mine);
            });
        }
    });
    let secs = start.elapsed().as_secs_f64();
    let bytes = done.load(Ordering::Relaxed);
    let errors = errors.into_inner().unwrap_or_default();
    json!({
        "block_kib": block / 1024, "parallel": threads, "mb_s": round(bytes as f64 / 1e6 / secs.max(1e-9)),
        "bytes": bytes, "secs": round(secs), "latency": lat(lats.into_inner().unwrap_or_default()),
        "errors": errors.len(), "first_error": errors.first(),
    })
}

/// A loopback server that answers each 8-byte little-endian length with that many bytes (zeros).
fn loopback_server() -> io::Result<SocketAddr> {
    let l = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = l.local_addr()?;
    std::thread::spawn(move || {
        // The probe's five connections (one, then four), then the thread ends.
        for c in l.incoming().take(5) {
            let Ok(mut c) = c else { break };
            std::thread::spawn(move || {
                let _ = c.set_nodelay(true);
                let zeros = vec![0u8; 2 << 20];
                let mut n = [0u8; 8];
                while c.read_exact(&mut n).is_ok() {
                    let mut left = u64::from_le_bytes(n);
                    if left == 0 {
                        return; // the end of the probe
                    }
                    while left > 0 {
                        let k = left.min(zeros.len() as u64) as usize;
                        if c.write_all(&zeros[..k]).is_err() {
                            return;
                        }
                        left -= k as u64;
                    }
                }
            });
        }
    });
    Ok(addr)
}

/// (HTTP status, JSON body).
pub fn handle(query: &str) -> (u16, String) {
    let host: Option<Ipv4Addr> = param(query, "host").and_then(|h| h.parse().ok());
    let port: Option<u16> = param(query, "port").and_then(|p| p.parse().ok());
    let size: Option<u64> = param(query, "size").and_then(|s| s.parse().ok());
    let (host, port, size) = match (host, port, size) {
        (Some(h), Some(p), Some(s)) if h.is_private() && p >= 1024 && s >= 16 << 20 => (h, p, s),
        _ => return (400, r#"{"error":"expected host=<private IPv4>&port=<1024..65535>&size=<file size, 16 MiB or more>"}"#.into()),
    };
    let local = param(query, "local").map(unescape).filter(|p| !p.is_empty());
    let Ok(_one) = RUN.try_lock() else {
        return (409, r#"{"error":"a probe is already running"}"#.into());
    };
    let addr = SocketAddr::V4(SocketAddrV4::new(host, port));
    log!("netprobe: started against {addr} ({size} bytes){}", local.as_deref().map(|l| format!(", local {l}")).unwrap_or_default());
    let began = Instant::now();

    // The time of one small read, one connection: what each of the game's reads pays on top.
    let small = match Conn::open(addr) {
        Ok(mut c) => {
            let (mut rng, mut buf, mut v) = (Rng(0x1234_5678 ^ crate::sys::uptime_ms()), Vec::new(), Vec::new());
            let mut err = None;
            for _ in 0..200 {
                let t0 = Instant::now();
                if let Err(e) = c.get(rng.offset(size, 4096), 4096, &mut buf) {
                    err = Some(e.to_string());
                    break;
                }
                v.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            json!({"block_kib": 4, "latency": lat(v), "error": err})
        }
        Err(e) => {
            let msg = format!("cannot reach the PC at {addr}: {e}");
            log!("netprobe: {msg}");
            return (502, json!({"error": msg}).to_string());
        }
    };

    let mut network = Vec::new();
    for block in [128usize << 10, 512 << 10, 2 << 20] {
        for threads in [1usize, 4, 8] {
            network.push(run(threads, block, BUDGET, MAX_RUN, |_| {
                let mut c = Conn::open(addr)?;
                Ok(move |buf: &mut Vec<u8>, rng: &mut Rng| c.get(rng.offset(size, block as u64), block, buf))
            }));
        }
    }

    let local_runs = match &local {
        None => Value::Null,
        Some(p) => match File::open(p).and_then(|f| f.metadata().map(|m| (f, m))) {
            Ok((_, m)) if !m.is_file() || m.len() < 16 << 20 => json!({"path": p, "error": "not a file of 16 MiB or more"}),
            Ok((f, m)) => {
                let (f, len) = (Arc::new(f), m.len());
                let runs: Vec<Value> = [1usize, 4, 8].iter().map(|&threads| {
                    let f = f.clone();
                    run(threads, 512 << 10, BUDGET, MAX_RUN, move |_| {
                        let f = f.clone();
                        Ok(move |buf: &mut Vec<u8>, rng: &mut Rng| {
                            buf.resize(512 << 10, 0);
                            f.read_exact_at(buf, rng.offset(len, 512 << 10))
                        })
                    })
                }).collect();
                json!({"path": p, "size": len, "runs": runs})
            }
            Err(e) => json!({"path": p, "error": e.to_string()}),
        },
    };

    let loopback = match loopback_server() {
        Err(e) => json!({"error": e.to_string()}),
        Ok(la) => {
            let runs: Vec<Value> = [1usize, 4].iter().map(|&threads| {
                run(threads, 512 << 10, LOOP_BUDGET, Duration::from_secs(4), move |_| {
                    let mut s = TcpStream::connect(la)?;
                    let _ = s.set_nodelay(true);
                    Ok(move |buf: &mut Vec<u8>, _: &mut Rng| {
                        s.write_all(&(512u64 << 10).to_le_bytes())?;
                        buf.resize(512 << 10, 0);
                        s.read_exact(buf)
                    })
                })
            }).collect();
            json!({"runs": runs})
        }
    };

    let best = network.iter().filter_map(|r| r["mb_s"].as_f64()).fold(0.0f64, f64::max);
    log!("netprobe: done in {:.1} s, best network run {best:.1} MB/s", began.elapsed().as_secs_f64());
    (200, json!({
        "pc": addr.to_string(), "size": size, "secs": round(began.elapsed().as_secs_f64()),
        "small_reads": small, "network": network, "local": local_runs, "loopback": loopback,
    }).to_string())
}
