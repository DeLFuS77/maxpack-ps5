//! The value finder of the Cheats tab (DESIGN.md "Value finder"): look for a number in the running game's memory,
//! narrow the places down while the number changes in the game, then set or freeze the place left, and save it as a
//! cheat when it lies in the game's own image. What matches and what a step keeps is maxpack_logic::finder; the game's
//! memory is read through ps5/cheats.c (its page tables, so the game is never stopped or attached).
//!
//! One search at a time, in a thread of its own; the page polls GET /api/cheats/finder. The places found are kept in
//! /data/maxpack/finder (a list of hits, and a snapshot of memory when the starting number is not known).
use crate::cheats::{refuse, running_game, Game};
use maxpack_logic::finder::{self as logic, Hit, Kind, Step, RECORD};
use serde_json::{json, Value};
use std::ffi::c_int;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

extern "C" {
    fn mp_proc_runs(pid: c_int, out: *mut Run, cap: usize, n: *mut usize) -> c_int;
    fn mp_phys_read(paddr: u64, buf: *mut u8, len: usize) -> c_int;
    fn mp_proc_read(pid: c_int, addr: u64, buf: *mut u8, len: usize) -> c_int;
    fn mp_proc_write(pid: c_int, addr: u64, buf: *const u8, len: usize) -> c_int;
}

/// ps5/cheats.c `struct mp_run`: `len` bytes of the game's writable memory from `vaddr`, at physical `paddr`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Run {
    vaddr: u64,
    paddr: u64,
    len: u64,
}

const DIR: &str = "/data/maxpack/finder";
const HITS: &str = "/data/maxpack/finder/hits.bin";
const HITS_NEW: &str = "/data/maxpack/finder/hits.new";
/// The snapshot when the starting number is not known: `SNAP_IDX` holds (vaddr, len) pairs, `SNAP` their bytes.
const SNAP: &str = "/data/maxpack/finder/snap.bin";
const SNAP_IDX: &str = "/data/maxpack/finder/snap.idx";
/// More places than this and the step stops: the page asks for a rarer number, or a step from a snapshot.
const MAX_HITS: u64 = 20_000_000;
/// No snapshot larger than this (the game's writable memory, a few GB at most).
const MAX_SNAP: u64 = 12 << 30;
/// Memory is read this much at a time (one kernel lock each).
const CHUNK: usize = 1 << 20;
/// With this many places or fewer, the page shows them with their value now.
const SHOW: u64 = 50;
/// A frozen place is written again this often.
const FREEZE_EVERY: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Nothing searched yet.
    Empty,
    /// A snapshot is waiting for the first step (the starting number was not known).
    Snapshot,
    /// A list of places (`count` of them).
    List,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Empty => "empty",
            Stage::Snapshot => "snapshot",
            Stage::List => "list",
        }
    }
}

struct Frozen {
    addr: u64,
    kind: Kind,
    bytes: Vec<u8>,
}

struct Finder {
    /// The game the search belongs to (title id, version, pid); another game or a restart empties it.
    game: Option<(String, String, libc::pid_t)>,
    stage: Stage,
    count: u64,
    steps: u32,
    busy: bool,
    /// Bytes done and in all of the step at work.
    done: u64,
    total: u64,
    /// How the last step ended: None, or an error code and its detail.
    error: Option<(String, String)>,
    frozen: Vec<Frozen>,
    freezer: bool,
}

static FINDER: Mutex<Finder> = Mutex::new(Finder {
    game: None,
    stage: Stage::Empty,
    count: 0,
    steps: 0,
    busy: false,
    done: 0,
    total: 0,
    error: None,
    frozen: Vec::new(),
    freezer: false,
});
static CANCEL: AtomicBool = AtomicBool::new(false);

fn finder() -> MutexGuard<'static, Finder> {
    FINDER.lock().unwrap_or_else(|e| e.into_inner())
}

/// The game's writable memory now, in address order.
fn runs(pid: libc::pid_t) -> Option<Vec<Run>> {
    let mut v = vec![Run::default(); 16_384];
    loop {
        let mut n = 0usize;
        // SAFETY: `v` has room for `v.len()` runs; the C side writes no more and says how many there are.
        if unsafe { mp_proc_runs(pid, v.as_mut_ptr(), v.len(), &mut n) } != 0 {
            return None;
        }
        if n <= v.len() {
            v.truncate(n);
            return Some(v);
        }
        v = vec![Run::default(); n + 1024];
    }
}

fn phys(paddr: u64, buf: &mut [u8]) -> bool {
    // SAFETY: `buf` is writable for its length.
    unsafe { mp_phys_read(paddr, buf.as_mut_ptr(), buf.len()) == 0 }
}

/// Reads the game's bytes at `vaddr` into `buf` through `runs` (the map of this step). False if any part is not mapped
/// writable now.
fn read_virt(runs: &[Run], mut vaddr: u64, mut buf: &mut [u8]) -> bool {
    while !buf.is_empty() {
        let i = runs.partition_point(|r| r.vaddr + r.len <= vaddr);
        let Some(r) = runs.get(i).filter(|r| r.vaddr <= vaddr) else { return false };
        let off = vaddr - r.vaddr;
        let n = ((r.len - off) as usize).min(buf.len());
        let (head, rest) = buf.split_at_mut(n);
        if !phys(r.paddr + off, head) {
            return false;
        }
        buf = rest;
        vaddr += n as u64;
    }
    true
}

fn progress(done: u64) {
    finder().done = done;
}

fn cancelled() -> Result<(), (String, String)> {
    if CANCEL.load(Ordering::SeqCst) {
        Err(("cancelled".into(), "the search was cancelled".into()))
    } else {
        Ok(())
    }
}

fn io(e: std::io::Error) -> (String, String) {
    ("io".into(), e.to_string())
}

fn too_many(count: u64) -> (String, String) {
    ("too_many".into(), format!("more than {MAX_HITS} places hold it ({count} so far)"))
}

/// Writes hits to a list file, counting them.
struct Out {
    w: BufWriter<File>,
    count: u64,
}

impl Out {
    fn create(path: &str) -> Result<Out, (String, String)> {
        Ok(Out { w: BufWriter::with_capacity(1 << 20, File::create(path).map_err(io)?), count: 0 })
    }

    fn put(&mut self, hits: &[Hit]) -> Result<(), (String, String)> {
        for h in hits {
            self.w.write_all(&logic::to_record(h)).map_err(io)?;
        }
        self.count += hits.len() as u64;
        if self.count > MAX_HITS {
            return Err(too_many(self.count));
        }
        Ok(())
    }

    fn finish(mut self) -> Result<u64, (String, String)> {
        self.w.flush().map_err(io)?;
        self.w.get_ref().sync_all().map_err(io)?;
        Ok(self.count)
    }
}

/// First step with a known number: every place in the game's writable memory that holds it.
fn scan_value(pid: libc::pid_t, target: f64) -> Result<u64, (String, String)> {
    let runs = runs(pid).ok_or(("no_memory".to_string(), "the game's memory could not be listed".to_string()))?;
    finder().total = runs.iter().map(|r| r.len).sum();
    let mut out = Out::create(HITS)?;
    let (mut buf, mut hits, mut done) = (vec![0u8; CHUNK], Vec::new(), 0u64);
    for r in &runs {
        let mut off = 0;
        while off < r.len {
            cancelled()?;
            let n = ((r.len - off) as usize).min(CHUNK);
            if phys(r.paddr + off, &mut buf[..n]) {
                hits.clear();
                logic::first_scan(&buf[..n], r.vaddr + off, target, &mut hits);
                out.put(&hits)?;
            }
            off += n as u64;
            done += n as u64;
            progress(done);
        }
    }
    out.finish()
}

/// First step with no number: a copy of the game's writable memory, for the next step to compare with.
fn snapshot(pid: libc::pid_t) -> Result<(), (String, String)> {
    let runs = runs(pid).ok_or(("no_memory".to_string(), "the game's memory could not be listed".to_string()))?;
    let total: u64 = runs.iter().map(|r| r.len).sum();
    if total > MAX_SNAP {
        return Err(("too_big".into(), format!("{total} bytes of memory to copy")));
    }
    finder().total = total;
    let mut data = BufWriter::with_capacity(1 << 20, File::create(SNAP).map_err(io)?);
    let mut idx = BufWriter::new(File::create(SNAP_IDX).map_err(io)?);
    let (mut buf, mut done) = (vec![0u8; CHUNK], 0u64);
    for r in &runs {
        let mut off = 0;
        while off < r.len {
            cancelled()?;
            let n = ((r.len - off) as usize).min(CHUNK);
            // A part that cannot be read is left out of the snapshot (and so of the search).
            if phys(r.paddr + off, &mut buf[..n]) {
                idx.write_all(&(r.vaddr + off).to_le_bytes()).and_then(|()| idx.write_all(&(n as u64).to_le_bytes())).map_err(io)?;
                data.write_all(&buf[..n]).map_err(io)?;
            }
            off += n as u64;
            done += n as u64;
            progress(done);
        }
    }
    data.flush().map_err(io)?;
    idx.flush().map_err(io)?;
    Ok(())
}

/// The step after a snapshot: every place whose bytes then and now fit `step`.
fn step_snapshot(pid: libc::pid_t, step: Step) -> Result<u64, (String, String)> {
    let runs = runs(pid).ok_or(("no_memory".to_string(), "the game's memory could not be listed".to_string()))?;
    let idx = fs::read(SNAP_IDX).map_err(io)?;
    finder().total = fs::metadata(SNAP).map_err(io)?.len();
    let mut data = BufReader::with_capacity(1 << 20, File::open(SNAP).map_err(io)?);
    let mut out = Out::create(HITS)?;
    let (mut old, mut new, mut hits, mut done) = (vec![0u8; CHUNK], vec![0u8; CHUNK], Vec::new(), 0u64);
    for e in idx.chunks_exact(16) {
        cancelled()?;
        let vaddr = u64::from_le_bytes(e[..8].try_into().unwrap());
        let n = u64::from_le_bytes(e[8..].try_into().unwrap()) as usize;
        if n > CHUNK {
            return Err(("bad_snapshot".into(), format!("a part of {n} bytes")));
        }
        data.read_exact(&mut old[..n]).map_err(io)?;
        if read_virt(&runs, vaddr, &mut new[..n]) {
            hits.clear();
            logic::compare_snapshot(&old[..n], &new[..n], vaddr, step, &mut hits);
            out.put(&hits)?;
        }
        done += n as u64;
        progress(done);
    }
    let count = out.finish()?;
    let _ = fs::remove_file(SNAP);
    let _ = fs::remove_file(SNAP_IDX);
    Ok(count)
}

/// A step on the list: each place read now (a page at a time) and kept if it fits `step`.
fn step_list(pid: libc::pid_t, step: Step, count: u64) -> Result<u64, (String, String)> {
    let runs = runs(pid).ok_or(("no_memory".to_string(), "the game's memory could not be listed".to_string()))?;
    finder().total = count;
    let mut input = BufReader::with_capacity(1 << 20, File::open(HITS).map_err(io)?);
    let mut out = Out::create(HITS_NEW)?;
    let (mut rec, mut page_at, mut page, mut page_ok) = ([0u8; RECORD], u64::MAX, [0u8; 4096], false);
    let (mut kept, mut done) = (Vec::new(), 0u64);
    loop {
        match input.read_exact(&mut rec) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(io(e)),
        }
        let Some(h) = logic::from_record(&rec) else { continue };
        let p = logic::page(h.addr);
        if p != page_at {
            if done % 65_536 == 0 {
                cancelled()?;
            }
            page_at = p;
            page_ok = read_virt(&runs, p, &mut page);
        }
        done += 1;
        let off = (h.addr - p) as usize;
        if page_ok && off + h.kind.size() <= page.len() && logic::keep(step, h.kind, &h.last, &page[off..]) {
            kept.push(Hit::new(h.addr, h.kind, &page[off..]));
            if kept.len() >= 4096 {
                out.put(&kept)?;
                kept.clear();
            }
        }
        if done % 65_536 == 0 {
            progress(done);
        }
    }
    out.put(&kept)?;
    let n = out.finish()?;
    fs::rename(HITS_NEW, HITS).map_err(io)?;
    Ok(n)
}

/// Clears every file of the last search.
fn clear_files() {
    for f in [HITS, HITS_NEW, SNAP, SNAP_IDX] {
        let _ = fs::remove_file(f);
    }
}

/// The game now, checked against the search's: a search of a game that closed (or another game) starts over.
fn same_game(f: &mut Finder, g: &Game) {
    if f.game.as_ref().is_some_and(|(t, v, p)| (t, v, *p) != (&g.tid, &g.version, g.pid)) {
        f.game = None;
        f.stage = Stage::Empty;
        f.count = 0;
        f.steps = 0;
        f.frozen.clear();
        clear_files();
    }
}

/// Runs `work` in a thread as the step at work; its result becomes the list (Ok(count)) or the error.
fn spawn(work: impl FnOnce() -> Result<(Stage, u64), (String, String)> + Send + 'static) {
    CANCEL.store(false, Ordering::SeqCst);
    std::thread::spawn(move || {
        let r = work();
        let mut f = finder();
        f.busy = false;
        match r {
            Ok((stage, count)) => {
                f.stage = stage;
                f.count = count;
                f.steps += 1;
                f.error = None;
            }
            Err(e) => {
                log!("finder: {}: {}", e.0, e.1);
                // A step that failed leaves the list as it was, except that a list cut short is no list.
                if e.0 == "too_many" || f.stage == Stage::Empty {
                    clear_files();
                    f.stage = Stage::Empty;
                    f.count = 0;
                }
                f.error = Some(e);
            }
        }
    });
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().replace(',', ".").parse().ok())).filter(|x: &f64| x.is_finite())
}

fn begin() -> Result<(MutexGuard<'static, Finder>, Game), (u16, Value)> {
    let g = running_game()?;
    let mut f = finder();
    if f.busy {
        return Err(refuse(409, "busy", "a search step is running"));
    }
    same_game(&mut f, &g);
    Ok((f, g))
}

/// POST /api/cheats/finder/start {value} (a number, or null when it is not known): a new search of the game running.
pub fn start(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let value = number(&req["value"]);
    let (mut f, g) = match begin() {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Err(e) = fs::create_dir_all(DIR) {
        return refuse(500, "io", e.to_string());
    }
    clear_files();
    f.game = Some((g.tid.clone(), g.version.clone(), g.pid));
    f.stage = Stage::Empty;
    f.count = 0;
    f.steps = 0;
    f.busy = true;
    f.done = 0;
    f.total = 0;
    f.error = None;
    drop(f);
    let pid = g.pid;
    log!("finder: {} {}: start ({})", g.tid, g.version, value.map_or("number not known".into(), |v| v.to_string()));
    spawn(move || match value {
        Some(v) => scan_value(pid, v).map(|n| (Stage::List, n)),
        None => snapshot(pid).map(|()| (Stage::Snapshot, 0)),
    });
    (202, json!({"ok": true}))
}

/// POST /api/cheats/finder/step {step: "is" (with value), "down", "up", "same" or "changed"}.
pub fn step(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let step = match req["step"].as_str() {
        Some("is") => match number(&req["value"]) {
            Some(v) => Step::Is(v),
            None => return refuse(400, "bad_request", "expected a number in value"),
        },
        Some("down") => Step::Down,
        Some("up") => Step::Up,
        Some("same") => Step::Same,
        Some("changed") => Step::Changed,
        _ => return refuse(400, "bad_request", "expected step: is, down, up, same or changed"),
    };
    let (mut f, g) = match begin() {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (stage, count) = (f.stage, f.count);
    if stage == Stage::Empty {
        return refuse(409, "no_search", "start a search first");
    }
    if stage == Stage::Snapshot && matches!(step, Step::Is(_)) {
        // Knowing the number now is a first step of its own: a plain search for it.
        drop(f);
        return start(serde_json::to_vec(&json!({"value": req["value"]})).unwrap_or_default().as_slice());
    }
    f.busy = true;
    f.done = 0;
    f.total = 0;
    f.error = None;
    drop(f);
    let pid = g.pid;
    spawn(move || match stage {
        Stage::Snapshot => step_snapshot(pid, step).map(|n| (Stage::List, n)),
        _ => step_list(pid, step, count).map(|n| (Stage::List, n)),
    });
    (202, json!({"ok": true}))
}

/// POST /api/cheats/finder/cancel: the step at work stops (the list stays as before it).
pub fn cancel() -> (u16, Value) {
    CANCEL.store(true, Ordering::SeqCst);
    (200, json!({"ok": true}))
}

/// POST /api/cheats/finder/reset: forget the search (frozen places are let go).
pub fn reset() -> (u16, Value) {
    let mut f = finder();
    if f.busy {
        return refuse(409, "busy", "a search step is running");
    }
    clear_files();
    f.game = None;
    f.stage = Stage::Empty;
    f.count = 0;
    f.steps = 0;
    f.error = None;
    f.frozen.clear();
    (200, json!({"ok": true}))
}

/// The places of the list with their value now, when there are few enough to show.
fn candidates(pid: libc::pid_t) -> Vec<Value> {
    let Ok(mut file) = File::open(HITS) else { return Vec::new() };
    let mut all = Vec::new();
    let _ = file.read_to_end(&mut all);
    let (image, base) = image(pid);
    all.chunks_exact(RECORD)
        .filter_map(logic::from_record)
        .map(|h| {
            let mut now = [0u8; 4];
            // SAFETY: `now` is writable for the kind's size (at most 4).
            let ok = unsafe { mp_proc_read(pid, h.addr, now.as_mut_ptr(), h.kind.size()) } == 0;
            let value = ok.then(|| h.kind.value(&now)).flatten();
            let stable = image.is_some_and(|len| logic::stable_offset(h.addr, base, len).is_some());
            json!({"addr": format!("0x{:x}", h.addr), "kind": h.kind.name(), "value": value, "stable": stable})
        })
        .collect()
}

/// The main module's load address and how far its image reaches (from the game's own eboot.bin), or (None, 0).
fn image(pid: libc::pid_t) -> (Option<u64>, u64) {
    let (base, _) = crate::cheats::base_of(pid, "eboot.bin");
    let Some(tid) = finder().game.as_ref().map(|g| g.0.clone()) else { return (None, base) };
    let elf = fs::read(format!("/mnt/sandbox/{tid}_000/app0/eboot.bin")).ok();
    (elf.and_then(|e| logic::image_len(&e)).filter(|_| base != 0), base)
}

/// GET /api/cheats/finder: the search and, with few places left, those places.
pub fn state() -> (u16, Value) {
    let game = running_game().ok();
    let mut f = finder();
    if let Some(g) = &game {
        if !f.busy {
            same_game(&mut f, g);
        }
    }
    let shown = (f.stage == Stage::List && !f.busy && f.count <= SHOW).then(|| f.game.as_ref().map(|g| g.2)).flatten();
    let frozen: Vec<Value> = f.frozen.iter().map(|z| json!({"addr": format!("0x{:x}", z.addr), "kind": z.kind.name(), "value": z.kind.value(&z.bytes)})).collect();
    let mut v = json!({
        "ok": true,
        "game": game.map(|g| json!({"title_id": g.tid, "version": g.version})),
        "stage": f.stage.name(),
        "count": f.count,
        "steps": f.steps,
        "busy": f.busy,
        "done": f.done,
        "total": f.total,
        "error": f.error.as_ref().map(|e| json!({"code": e.0, "detail": e.1})),
        "frozen": frozen,
        "places": Value::Null,
    });
    drop(f);
    if let Some(pid) = shown {
        v["places"] = Value::Array(candidates(pid));
    }
    (200, v)
}

/// The place `addr` of the list (its kind), or None if it is not in it.
fn listed(addr: u64) -> Option<Hit> {
    let all = fs::read(HITS).ok()?;
    all.chunks_exact(RECORD).filter_map(logic::from_record).find(|h| h.addr == addr)
}

fn parse_addr(v: &Value) -> Option<u64> {
    u64::from_str_radix(v.as_str()?.trim_start_matches("0x"), 16).ok()
}

/// Writes `bytes` at `addr` in the game and reads them back.
fn write(pid: libc::pid_t, addr: u64, bytes: &[u8]) -> bool {
    let mut back = vec![0u8; bytes.len()];
    // SAFETY: both buffers are valid for their lengths.
    let done = unsafe {
        mp_proc_write(pid, addr, bytes.as_ptr(), bytes.len()) == 0
            && mp_proc_read(pid, addr, back.as_mut_ptr(), back.len()) == 0
    };
    done && back.as_slice() == bytes
}

/// POST /api/cheats/finder/set {addr, value, freeze}: writes the number at a place of the list; with freeze, keeps
/// writing it until unfrozen or the game closes.
pub fn set(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let (Some(addr), Some(value)) = (parse_addr(&req["addr"]), number(&req["value"])) else {
        return refuse(400, "bad_request", "expected JSON {addr, value, freeze}");
    };
    let g = match running_game() {
        Ok(g) => g,
        Err(r) => return r,
    };
    let Some(h) = listed(addr) else { return refuse(404, "not_listed", "that place is not in the list") };
    let Some(bytes) = h.kind.encode(value) else {
        return refuse(422, "bad_value", format!("{value} does not fit a {}", h.kind.name()));
    };
    if !write(g.pid, addr, &bytes) {
        return refuse(500, "write_failed", format!("0x{addr:x} could not be written"));
    }
    log!("finder: {} 0x{addr:x} ({}) set to {value}{}", g.tid, h.kind.name(), if req["freeze"].as_bool() == Some(true) { ", frozen" } else { "" });
    if req["freeze"].as_bool() == Some(true) {
        let mut f = finder();
        f.frozen.retain(|z| z.addr != addr);
        f.frozen.push(Frozen { addr, kind: h.kind, bytes });
        if !f.freezer {
            f.freezer = true;
            std::thread::spawn(move || freezer(g.pid));
        }
    }
    (200, json!({"ok": true}))
}

/// Writes every frozen place while the game that has them runs; stops when none is left or the game is gone.
fn freezer(pid: libc::pid_t) {
    loop {
        std::thread::sleep(FREEZE_EVERY);
        let mut f = finder();
        let alive = f.game.as_ref().is_some_and(|g| g.2 == pid) && running_game().is_ok_and(|g| g.pid == pid);
        if f.frozen.is_empty() || !alive {
            f.frozen.clear();
            f.freezer = false;
            return;
        }
        for z in &f.frozen {
            // SAFETY: `z.bytes` is valid for its length.
            unsafe { mp_proc_write(pid, z.addr, z.bytes.as_ptr(), z.bytes.len()) };
        }
    }
}

/// POST /api/cheats/finder/unfreeze {addr}: that place is no longer written (no addr: none is).
pub fn unfreeze(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let mut f = finder();
    match parse_addr(&req["addr"]) {
        Some(a) => f.frozen.retain(|z| z.addr != a),
        None => f.frozen.clear(),
    }
    (200, json!({"ok": true}))
}

/// POST /api/cheats/finder/save {addr, value, name}: a place inside the game's image becomes a cheat named `name` that
/// writes `value` there, in `<TID>_<version>_finder.json` (the Cheats tab lists it like any cheat file).
pub fn save(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let (Some(addr), Some(value)) = (parse_addr(&req["addr"]), number(&req["value"])) else {
        return refuse(400, "bad_request", "expected JSON {addr, value, name}");
    };
    let name = req["name"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 80).unwrap_or("My cheat");
    let g = match running_game() {
        Ok(g) => g,
        Err(r) => return r,
    };
    let Some(h) = listed(addr) else { return refuse(404, "not_listed", "that place is not in the list") };
    let (image, base) = image(g.pid);
    let Some(offset) = image.and_then(|len| logic::stable_offset(addr, base, len)) else {
        return refuse(409, "not_stable", "this place moves every time the game starts: it can be set now but not saved");
    };
    let Some(on) = h.kind.encode(value) else {
        return refuse(422, "bad_value", format!("{value} does not fit a {}", h.kind.name()));
    };
    let mut off = vec![0u8; on.len()];
    // SAFETY: `off` is writable for its length.
    if unsafe { mp_proc_read(g.pid, addr, off.as_mut_ptr(), off.len()) } != 0 {
        return refuse(500, "read_failed", format!("0x{addr:x} could not be read"));
    }
    if off == on {
        // The bytes to restore when it is switched off must differ: the value at the last step is the best guess.
        off = h.last[..on.len()].to_vec();
    }
    let file = format!("{}_{}_finder.json", g.tid, g.version);
    let existing = fs::read_to_string(std::path::Path::new(crate::cheats::DIR).join(&file)).ok();
    let text = match logic::cheat_json(existing.as_deref(), &g.tid, &g.tid, &g.version, "eboot.bin", name, offset, &on, &off) {
        Ok(t) => t,
        Err(e) => return refuse(409, "bad_file", format!("{file}: {e}")),
    };
    if let Err(e) = crate::cheats::keep(&file, text.as_bytes()) {
        return refuse(500, "io", e.to_string());
    }
    log!("finder: saved {name:?} ({} at offset 0x{offset:x}) in {file}", h.kind.name());
    (200, json!({"ok": true, "file": file}))
}
