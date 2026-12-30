//! The value finder of the Cheats tab (DESIGN.md "Value finder"): look for a number in the running game's memory,
//! narrow the places down while the number changes in the game, then set or freeze the place left, and save it as a
//! cheat when it lies in the game's own image. What matches and what a step keeps is maxpack_logic::finder; the game's
//! memory is read through ps5/cheats.c (its page tables, so the game is never stopped or attached).
//!
//! One search at a time, in a thread of its own; the page polls GET /api/cheats/finder. The places found are kept in
//! /data/maxpack/finder (a list of hits, and a snapshot of memory when the starting number is not known).
use crate::cheats::{refuse, running_game, Game};
use maxpack_logic::finder::{self as logic, Hit, Kind, Step, RECORD};
use maxpack_logic::pointers;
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
/// The first step of a search for a small number (one byte): the number, then groups of offsets (logic::GROUP).
const BYTES: &str = "/data/maxpack/finder/bytes.bin";
/// At most this many bytes kept by that first step (4 bytes each on disk).
const MAX_BYTES: u64 = 300_000_000;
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
    /// The bytes holding a small number (`count` of them), waiting for the next step.
    Bytes,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Empty => "empty",
            Stage::Snapshot => "snapshot",
            // To the page it is a list too: it asks for the next step the same way.
            Stage::List | Stage::Bytes => "list",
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
/// Whether the step running is a look for pointer chains (the page says so instead of "searching").
static CHAINING: AtomicBool = AtomicBool::new(false);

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

/// Asked before each piece of a search: in rest mode it waits there for the wake first (a cancel ends the wait), so the
/// lists in /data are not written while the console rests.
fn cancelled() -> Result<(), (String, String)> {
    crate::rest::wait_awake_or(|| CANCEL.load(Ordering::SeqCst));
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

/// First step of a search for a small number: every byte of the game's writable memory that holds it.
fn scan_bytes(pid: libc::pid_t, target: u8) -> Result<u64, (String, String)> {
    let runs = runs(pid).ok_or(("no_memory".to_string(), "the game's memory could not be listed".to_string()))?;
    finder().total = runs.iter().map(|r| r.len).sum();
    let mut w = BufWriter::with_capacity(1 << 20, File::create(BYTES).map_err(io)?);
    w.write_all(&[target]).map_err(io)?;
    let (mut buf, mut offs, mut done, mut count) = (vec![0u8; CHUNK], Vec::new(), 0u64, 0u64);
    for r in &runs {
        let mut off = 0;
        while off < r.len {
            cancelled()?;
            let n = ((r.len - off) as usize).min(CHUNK);
            if phys(r.paddr + off, &mut buf[..n]) {
                offs.clear();
                logic::byte_scan(&buf[..n], target, &mut offs);
                if !offs.is_empty() {
                    w.write_all(&logic::group_header(r.vaddr + off, offs.len() as u32)).map_err(io)?;
                    for o in &offs {
                        w.write_all(&o.to_le_bytes()).map_err(io)?;
                    }
                    count += offs.len() as u64;
                    if count > MAX_BYTES {
                        return Err(("too_many".into(), format!("more than {MAX_BYTES} bytes hold it ({count} so far)")));
                    }
                }
            }
            off += n as u64;
            done += n as u64;
            progress(done);
        }
    }
    w.flush().map_err(io)?;
    w.get_ref().sync_all().map_err(io)?;
    Ok(count)
}

/// The step after `scan_bytes`: each part of memory read again and its bytes kept if they fit `step`, into a list.
fn step_bytes(pid: libc::pid_t, step: Step, count: u64) -> Result<u64, (String, String)> {
    let runs = runs(pid).ok_or(("no_memory".to_string(), "the game's memory could not be listed".to_string()))?;
    finder().total = count;
    let mut input = BufReader::with_capacity(1 << 20, File::open(BYTES).map_err(io)?);
    let mut old = [0u8; 1];
    input.read_exact(&mut old).map_err(io)?;
    let mut out = Out::create(HITS)?;
    let (mut head, mut mem, mut offs, mut hits, mut done) = ([0u8; logic::GROUP], vec![0u8; CHUNK], Vec::new(), Vec::new(), 0u64);
    loop {
        match input.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(io(e)),
        }
        cancelled()?;
        let Some((base, n)) = logic::parse_group_header(&head) else { break };
        let mut raw = vec![0u8; n as usize * 4];
        input.read_exact(&mut raw).map_err(io)?;
        offs.clear();
        offs.extend(raw.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())));
        // The part is read up to its last byte kept (a part is at most CHUNK long).
        let len = offs.last().map_or(0, |&o| o as usize + 1).min(CHUNK);
        if read_virt(&runs, base, &mut mem[..len]) {
            hits.clear();
            logic::keep_bytes(step, old[0], &mem[..len], base, &offs, &mut hits);
            out.put(&hits)?;
        }
        done += n as u64;
        progress(done);
    }
    let count = out.finish()?;
    let _ = fs::remove_file(BYTES);
    Ok(count)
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
    for f in [HITS, HITS_NEW, SNAP, SNAP_IDX, BYTES] {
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
    // A small number (one byte) is looked for on its own, when the usual search found only copies of it.
    let small = req["small"].as_bool().unwrap_or(false);
    let byte = match (small, value) {
        (false, _) => None,
        (true, Some(v)) => match Kind::U8.encode(v) {
            Some(b) => Some(b[0]),
            None => return refuse(422, "bad_value", format!("{v} is not a small number (0 to 255)")),
        },
        (true, None) => return refuse(400, "bad_request", "a search for a small number needs the number"),
    };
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
    log!("finder: {} {}: start ({}{})", g.tid, g.version, value.map_or("number not known".into(), |v| v.to_string()), if small { ", small" } else { "" });
    spawn(move || match (byte, value) {
        (Some(b), _) => scan_bytes(pid, b).map(|n| (Stage::Bytes, n)),
        (None, Some(v)) => scan_value(pid, v).map(|n| (Stage::List, n)),
        (None, None) => snapshot(pid).map(|()| (Stage::Snapshot, 0)),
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
        Stage::Bytes => step_bytes(pid, step, count).map(|n| (Stage::List, n)),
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
    drop(f);
    forget_chains();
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
        "chaining": f.busy && CHAINING.load(Ordering::SeqCst),
        "done": f.done,
        "total": f.total,
        "error": f.error.as_ref().map(|e| json!({"code": e.0, "detail": e.1})),
        "frozen": frozen,
        "places": Value::Null,
        "chains": Value::Null,
    });
    drop(f);
    if let Ok(g) = running_game() {
        v["chains"] = chains_state(&g.tid, &g.version);
    }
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

// ---- Pointer chains (maxpack_logic::pointers): a place that moves becomes a path from the game's image. ----

/// How far before a place (or a pointer of the level below) a pointer may land.
const MAX_OFF: u64 = 0x1000;
/// Levels of pointers looked for (the longest chain).
const MAX_DEPTH: usize = 4;
/// At most this many links per level, and this many chains kept.
const MAX_LINKS: usize = 1_000_000;
const MAX_CHAINS: usize = 5_000;
/// The chains of the game and the place they lead to, kept across loads and restarts of the game (not of MaxPack).
const CHAINS: &str = "/data/maxpack/finder/chains.json";

struct Chains {
    /// Title id and version the chains are for.
    game: Option<(String, String)>,
    kind: Kind,
    list: Vec<pointers::Chain>,
    /// How many checks after a load they have passed.
    checks: u32,
}

static CHAINS_NOW: Mutex<Chains> = Mutex::new(Chains { game: None, kind: Kind::I32, list: Vec::new(), checks: 0 });

fn chains_now() -> MutexGuard<'static, Chains> {
    CHAINS_NOW.lock().unwrap_or_else(|e| e.into_inner())
}

fn keep_chains(c: &Chains) {
    let v = json!({
        "game": c.game.as_ref().map(|g| json!([g.0, g.1])),
        "kind": c.kind.name(),
        "checks": c.checks,
        "chains": c.list.iter().map(|ch| pointers::chain_mod("", ch, c.kind.name(), 0.0)["pointer"].clone()).collect::<Vec<_>>(),
    });
    let _ = fs::create_dir_all(DIR);
    let _ = fs::write(CHAINS, v.to_string());
}

/// The chains kept on disk for this game, if those in memory are not (MaxPack was started again).
fn load_chains(tid: &str, version: &str) {
    let mut c = chains_now();
    if c.game.as_ref().is_some_and(|g| (g.0.as_str(), g.1.as_str()) == (tid, version)) {
        return;
    }
    let Some(v) = fs::read(CHAINS).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return };
    if v["game"] != json!([tid, version]) {
        return;
    }
    let kind = logic::ALL_KINDS.iter().copied().find(|k| Some(k.name()) == v["kind"].as_str()).unwrap_or(Kind::I32);
    let list = v["chains"].as_array().map(|a| a.iter().filter_map(|p| pointers::parse_chain_mod(&json!({"pointer": p}))).map(|p| p.chain).collect()).unwrap_or_default();
    *c = Chains { game: Some((tid.into(), version.into())), kind, list, checks: v["checks"].as_u64().unwrap_or(0) as u32 };
}

/// Drops the chains, in memory and on disk.
fn forget_chains() {
    *chains_now() = Chains { game: None, kind: Kind::I32, list: Vec::new(), checks: 0 };
    let _ = fs::remove_file(CHAINS);
}

/// POST /api/cheats/finder/chains/forget: drops the chains looked for.
pub fn drop_chains() -> (u16, Value) {
    if finder().busy {
        return refuse(409, "busy", "a search step is running");
    }
    forget_chains();
    (200, json!({"ok": true}))
}

/// A 64-bit pointer in the game at `addr`, or None.
fn read_u64(pid: libc::pid_t, addr: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    // SAFETY: `b` is writable for 8 bytes.
    (unsafe { mp_proc_read(pid, addr, b.as_mut_ptr(), 8) } == 0).then(|| u64::from_le_bytes(b))
}

/// The number of kind `kind` at `addr` in the game now.
fn value_at(pid: libc::pid_t, addr: u64, kind: Kind) -> Option<f64> {
    let mut b = [0u8; 4];
    // SAFETY: `b` is writable for the kind's size (at most 4).
    (unsafe { mp_proc_read(pid, addr, b.as_mut_ptr(), kind.size()) } == 0).then(|| kind.value(&b)).flatten()
}

/// Every chain from the game's image to `place`: one pass over the game's writable memory per level.
fn scan_chains(pid: libc::pid_t, place: u64) -> Result<Vec<pointers::Chain>, (String, String)> {
    let runs = runs(pid).ok_or(("no_memory".to_string(), "the game's memory could not be listed".to_string()))?;
    let (Some(image_len), base) = image(pid) else {
        return Err(("no_image".into(), "the game's image could not be found".into()));
    };
    let per_level: u64 = runs.iter().map(|r| r.len).sum();
    finder().total = per_level * MAX_DEPTH as u64;
    let (mut buf, mut done) = (vec![0u8; CHUNK], 0u64);
    let mut levels = Vec::new();
    let mut targets = vec![place];
    for _ in 0..MAX_DEPTH {
        let mut links = Vec::new();
        'runs: for r in &runs {
            let mut off = 0;
            while off < r.len {
                cancelled()?;
                let n = ((r.len - off) as usize).min(CHUNK);
                if phys(r.paddr + off, &mut buf[..n]) && !pointers::scan_chunk(&buf[..n], r.vaddr + off, &targets, MAX_OFF, &mut links, MAX_LINKS) {
                    log!("finder: chains: more than {MAX_LINKS} pointers at one level, the rest skipped");
                    break 'runs;
                }
                off += n as u64;
                done += n as u64;
                progress(done);
            }
        }
        pointers::sort_level(&mut links);
        targets = pointers::next_targets(&links);
        // Pointers inside the image end their chains: they are not followed further.
        targets.retain(|&t| !(t >= base && t - base < image_len));
        levels.push(links);
        if targets.is_empty() {
            break;
        }
    }
    Ok(pointers::chains(&levels, place, base, image_len, MAX_CHAINS))
}

/// POST /api/cheats/finder/chains {addr}: look for the chains from the game's image to a place of the list.
pub fn find_chains(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let Some(addr) = parse_addr(&req["addr"]) else { return refuse(400, "bad_request", "expected JSON {addr}") };
    let Some(h) = listed(addr) else { return refuse(404, "not_listed", "that place is not in the list") };
    let (mut f, g) = match begin() {
        Ok(x) => x,
        Err(r) => return r,
    };
    f.busy = true;
    f.done = 0;
    f.total = 0;
    f.error = None;
    drop(f);
    let (pid, tid, version) = (g.pid, g.tid.clone(), g.version.clone());
    log!("finder: {tid} {version}: chains to 0x{addr:x} ({})", h.kind.name());
    CANCEL.store(false, Ordering::SeqCst);
    CHAINING.store(true, Ordering::SeqCst);
    std::thread::spawn(move || {
        let r = scan_chains(pid, addr);
        if let Ok(list) = &r {
            log!("finder: {} chains to 0x{addr:x}", list.len());
            let mut c = chains_now();
            *c = Chains { game: Some((tid, version)), kind: h.kind, list: list.clone(), checks: 0 };
            keep_chains(&c);
        }
        let mut f = finder();
        f.busy = false;
        CHAINING.store(false, Ordering::SeqCst);
        f.error = match r {
            Ok(l) if l.is_empty() => Some(("no_chains".into(), "no chain from the game's image reaches this place".into())),
            Ok(_) => None,
            Err(e) => {
                log!("finder: chains: {}: {}", e.0, e.1);
                Some(e)
            }
        };
    });
    (202, json!({"ok": true}))
}

/// POST /api/cheats/finder/chains/check {value}: after the game loaded again, keep the chains that lead to a place
/// holding `value` (the number the user sees now).
pub fn check_chains(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let Some(value) = number(&req["value"]) else { return refuse(400, "bad_request", "expected JSON {value}") };
    let g = match running_game() {
        Ok(g) => g,
        Err(r) => return r,
    };
    load_chains(&g.tid, &g.version);
    let (base, _) = crate::cheats::base_of(g.pid, "eboot.bin");
    let mut c = chains_now();
    if c.game.as_ref() != Some(&(g.tid.clone(), g.version.clone())) || c.list.is_empty() {
        return refuse(409, "no_chains", "look for the chains of a place first");
    }
    let (kind, pid) = (c.kind, g.pid);
    let kept = pointers::keep(&c.list, base, |a| read_u64(pid, a), |p| value_at(pid, p, kind) == Some(value));
    log!("finder: {} chains check ({value}): {} of {} kept", g.tid, kept.len(), c.list.len());
    if kept.is_empty() {
        // None left: the chains are kept as they were, so a wrong number typed can be typed again.
        return refuse(409, "no_chain_left", "no chain leads to that number now");
    }
    c.list = kept;
    c.checks += 1;
    keep_chains(&c);
    (200, json!({"ok": true, "count": c.list.len(), "checks": c.checks}))
}

/// The chains part of GET /api/cheats/finder: how many there are for the game running and how many checks they passed.
pub fn chains_state(tid: &str, version: &str) -> Value {
    load_chains(tid, version);
    let c = chains_now();
    match &c.game {
        Some(g) if (g.0.as_str(), g.1.as_str()) == (tid, version) => json!({"count": c.list.len(), "checks": c.checks, "kind": c.kind.name()}),
        _ => Value::Null,
    }
}

/// POST /api/cheats/finder/chains/save {name, value}: the best chain left becomes a cheat of MaxPack's own (it writes
/// `value` through the chain while it is on), in `<TID>_<version>_finder.json`.
pub fn save_chain(body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let Some(value) = number(&req["value"]) else { return refuse(400, "bad_request", "expected JSON {name, value}") };
    let name = req["name"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 80).unwrap_or("My cheat");
    let g = match running_game() {
        Ok(g) => g,
        Err(r) => return r,
    };
    load_chains(&g.tid, &g.version);
    let mut c = chains_now();
    let Some(chain) = c.list.first().cloned().filter(|_| c.game.as_ref() == Some(&(g.tid.clone(), g.version.clone()))) else {
        return refuse(409, "no_chains", "look for the chains of a place first");
    };
    if c.kind.encode(value).is_none() {
        return refuse(422, "bad_value", format!("{value} does not fit a {}", c.kind.name()));
    }
    let file = format!("{}_{}_finder.json", g.tid, g.version);
    let path = std::path::Path::new(crate::cheats::DIR).join(&file);
    let mut doc = match fs::read_to_string(&path) {
        Ok(t) => match serde_json::from_str::<Value>(&t) {
            Ok(v) if v["mods"].is_array() => v,
            _ => return refuse(409, "bad_file", format!("{file} is not a cheat file")),
        },
        Err(_) => json!({"name": g.tid, "id": g.tid, "version": g.version, "process": "eboot.bin", "credits": ["Found with MaxPack's value finder"], "mods": []}),
    };
    if let Some(mods) = doc["mods"].as_array_mut() {
        mods.push(pointers::chain_mod(name, &chain, c.kind.name(), value));
    }
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    if let Err(e) = crate::cheats::keep(&file, text.as_bytes()) {
        return refuse(500, "io", e.to_string());
    }
    log!("finder: saved chain cheat {name:?} (eboot+0x{:x} {:x?}) in {file}", chain.base_off, chain.offsets);
    // Saved: the chains are done with (the cheat holds the one kept).
    *c = Chains { game: None, kind: Kind::I32, list: Vec::new(), checks: 0 };
    let _ = fs::remove_file(CHAINS);
    (200, json!({"ok": true, "file": file}))
}

// ---- Chain cheats switched on from the Cheats tab: written again and again while the game runs. ----

struct ChainOn {
    /// Cheat file and cheat name: what the switch shows as on.
    key: (String, String),
    pid: libc::pid_t,
    base: u64,
    chain: pointers::Chain,
    bytes: Vec<u8>,
}

static CHAINS_ON: Mutex<(Vec<ChainOn>, bool)> = Mutex::new((Vec::new(), false));

fn chains_on() -> MutexGuard<'static, (Vec<ChainOn>, bool)> {
    CHAINS_ON.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the chain cheat `name` of `file` is on for the game `pid`.
pub fn chain_is_on(file: &str, name: &str, pid: libc::pid_t) -> bool {
    chains_on().0.iter().any(|c| c.key.0 == file && c.key.1 == name && c.pid == pid)
}

/// Switches a chain cheat on (written every FREEZE_EVERY while the game runs) or off. Err when its value does not fit
/// its kind, or the chain leads nowhere now.
pub fn chain_switch(file: &str, name: &str, pid: libc::pid_t, base: u64, p: &pointers::PointerCheat, on: bool) -> Result<(), (u16, Value)> {
    let mut all = chains_on();
    all.0.retain(|c| !(c.key.0 == file && c.key.1 == name));
    if !on {
        return Ok(());
    }
    let kind = logic::ALL_KINDS.iter().copied().find(|k| k.name() == p.kind).unwrap_or(Kind::I32);
    let bytes = kind.encode(p.value).ok_or_else(|| refuse(422, "bad_value", format!("{} does not fit a {}", p.value, p.kind)))?;
    let place = pointers::resolve(&p.chain, base, |a| read_u64(pid, a)).ok_or_else(|| refuse(409, "chain_broken", "the chain leads nowhere now (load a game first)"))?;
    if !write(pid, place, &bytes) {
        return Err(refuse(500, "write_failed", format!("0x{place:x} could not be written")));
    }
    all.0.push(ChainOn { key: (file.into(), name.into()), pid, base, chain: p.chain.clone(), bytes });
    if !all.1 {
        all.1 = true;
        std::thread::spawn(chain_writer);
    }
    Ok(())
}

/// Follows each chain that is on and writes its value, while its game runs; a chain that leads nowhere for a moment
/// (a load screen) is tried again next time.
fn chain_writer() {
    loop {
        std::thread::sleep(FREEZE_EVERY);
        let pid_now = running_game().ok().map(|g| g.pid);
        let mut all = chains_on();
        all.0.retain(|c| Some(c.pid) == pid_now);
        if all.0.is_empty() {
            all.1 = false;
            return;
        }
        for c in &all.0 {
            if let Some(place) = pointers::resolve(&c.chain, c.base, |a| read_u64(c.pid, a)) {
                // SAFETY: `c.bytes` is valid for its length.
                unsafe { mp_proc_write(c.pid, place, c.bytes.as_ptr(), c.bytes.len()) };
            }
        }
    }
}
