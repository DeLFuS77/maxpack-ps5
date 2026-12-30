//! Copy a `.p5z` as it is to another drive's homebrew (DESIGN.md "Copy a .p5z"): `POST /api/copy/start` and
//! `/api/copy/cancel`, and the `copy` of `/api/state`. The page asks for a list of games and a drive; the checks
//! (maxpack_logic::copy::check_start) refuse the whole request or queue all of it. A thread of its own copies them one
//! after the other: each is read and written to `<drive>/homebrew/<name>.maxpack-copy` (its length checked, flushed),
//! checked with the engine's quick verify against its own index (src/verify.rs `engine_quick`), and only then renamed
//! to `<name>`, where the library's next pass finds it. With "delete the original", the original goes then: its
//! cache stays, and the scan relinks it to the copy (`moved ... relinking`), nothing extracted again. Never beside
//! another job of the engine (src/jobs.rs): a start is refused while one runs, and none starts while copies are under
//! way or wait. A cancel, a failure or a quit deletes the file being written; one a crash left goes at the next start.
use crate::scan::Kind;
use crate::web::State;
use maxpack_logic::copy::{self as logic, CancelReq, DriveFacts, End, Item, Refusal, SourceFacts};
use maxpack_logic::verify::QuickOutcome;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// The copy at work.
struct Cur {
    item: Item,
    /// "copiando" (reading and writing) or "comprobando" (the quick verify), as the installer's stages.
    stage: &'static str,
    done: u64,
    total: u64,
    cancel: bool,
}

#[derive(Default)]
struct Copier {
    queue: VecDeque<Item>,
    cur: Option<Cur>,
    /// The last copy's end, for the page (`seq` grows with each).
    last: Option<Value>,
    seq: u64,
    /// The thread runs (it ends when the queue is empty).
    thread: bool,
}

static COPY: Mutex<Option<Copier>> = Mutex::new(None);
static QUIT: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Arc<State>> = OnceLock::new();
/// Read and written this much at a time.
const CHUNK: usize = 8 << 20;

fn copier() -> MutexGuard<'static, Option<Copier>> {
    COPY.lock().unwrap_or_else(|e| e.into_inner())
}

fn with<T>(f: impl FnOnce(&mut Copier) -> T) -> T {
    let mut g = copier();
    f(g.get_or_insert_with(Copier::default))
}

/// At start: the files a copy cut short by a crash or a power loss left in each drive's homebrew go (they are only
/// ever this module's: nothing else writes `.maxpack-copy`).
pub fn init(state: Arc<State>) {
    let _ = STATE.set(state);
    for d in crate::storage::drives() {
        let hb = Path::new(&d.mount).join("homebrew");
        let Ok(dir) = fs::read_dir(&hb) else { continue };
        for e in dir.flatten() {
            let name = e.file_name();
            if !name.to_string_lossy().ends_with(logic::PARTIAL_SUFFIX) || !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            match fs::remove_file(e.path()) {
                Ok(()) => log!("copy: deleted {} (a copy cut short)", e.path().display()),
                Err(err) => log!("copy: delete {}: {err}", e.path().display()),
            }
        }
    }
}

/// A copy is under way or waits: no other job of the engine starts (src/jobs.rs).
pub fn active() -> bool {
    with(|c| c.cur.is_some() || !c.queue.is_empty())
}

/// A copy reads from or writes to the drive mounted at `mount` (eject refuses it).
pub fn uses(mount: &Path) -> bool {
    let on = |p: &Path| p.starts_with(mount);
    with(|c| c.cur.iter().map(|x| &x.item).chain(c.queue.iter()).any(|i| on(Path::new(&i.path)) || on(&i.dest)))
}

/// `/api/state` `copy`: the drives a copy may go to (each whose homebrew the library scans), the one at work (with
/// its stage and progress), the queue, and the last end.
pub fn json(state: &State) -> Value {
    let drives: Vec<String> = crate::receive::usable_drives(state).into_iter().map(|(_, d)| d.mount).collect();
    with(|c| {
        let job = c.cur.as_ref().map(|x| {
            let mut v = logic::item_json(&x.item);
            v["stage"] = json!(x.stage);
            v["done"] = json!(x.done);
            v["total"] = json!(x.total);
            v
        });
        json!({"drives": drives, "job": job, "queue": c.queue.iter().map(logic::item_json).collect::<Vec<_>>(), "last": c.last})
    })
}

/// What the console knows of a requested file: a regular file reached without a link from its drive's mount, its
/// size, and its title from the library's last scan (else its file name).
fn facts(state: &State, path: &str) -> SourceFacts {
    let p = Path::new(path);
    let linked = logic::drive_of(path).is_none_or(|mount| {
        p.ancestors().take_while(|a| a.starts_with(mount) && *a != Path::new(mount))
            .any(|a| fs::symlink_metadata(a).map(|m| m.file_type().is_symlink()).unwrap_or(true))
    });
    let meta = fs::symlink_metadata(p).ok().filter(|m| m.is_file());
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let (title_id, name) = state.games.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .find(|g| matches!(g.src.kind, Kind::P5z) && g.src.path == p)
        .map(|g| (g.src.title_id.clone(), g.src.title_name.clone()))
        .unwrap_or_else(|| (String::new(), stem));
    SourceFacts { path: path.to_string(), file: meta.is_some() && !linked, size: meta.map_or(0, |m| m.len()), title_id, name }
}

/// POST /api/copy/start: (status, JSON).
pub fn start(state: &State, body: &[u8]) -> (u16, Value) {
    let req = match logic::parse_start(body) {
        Ok(r) => r,
        Err(r) => return (r.status(), r.json()),
    };
    if QUIT.load(Ordering::SeqCst) {
        return (503, json!({"ok": false, "code": "stopping", "detail": "MaxPack is quitting"}));
    }
    // As a receive's start: the other jobs checked and the queue set while no other job can slip in.
    let _gate = crate::jobs::gate();
    if let Some(b) = maxpack_logic::job::busy(!crate::installer::idle(), crate::verify::running(), crate::receive::active(), false, crate::saves::active()) {
        let r = Refusal::Busy(b);
        return (r.status(), r.json());
    }
    let drive = crate::receive::usable_drives(state).into_iter().find(|(_, d)| d.mount == req.drive)
        .map(|(_, d)| DriveFacts { mount: d.mount, free: d.free });
    let sources: Vec<SourceFacts> = req.paths.iter().map(|p| facts(state, p)).collect();
    let taken: Vec<(String, std::path::PathBuf)> =
        with(|c| c.cur.iter().map(|x| &x.item).chain(c.queue.iter()).map(|i| (i.path.clone(), i.dest.clone())).collect());
    // What the copies to that drive will still write: the rest of the one at work, and each queued one with its margin.
    let reserved = with(|c| {
        let cur = c.cur.as_ref().filter(|x| x.item.drive == req.drive)
            .map_or(0, |x| (if x.stage == "copiando" { x.total.saturating_sub(x.done) } else { 0 }).saturating_add(logic::MARGIN));
        c.queue.iter().filter(|i| i.drive == req.drive).map(|i| i.size.saturating_add(logic::MARGIN)).fold(cur, u64::saturating_add)
    });
    let items = match logic::check_start(&req, &sources, drive.as_ref(), &taken, reserved, |p| fs::symlink_metadata(p).is_ok()) {
        Ok(items) => items,
        Err(r) => {
            log!("copy: refused {:?} to {}: {}", req.paths, req.drive, r.detail());
            return (r.status(), r.json());
        }
    };
    let n = items.len();
    let paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();
    for i in &items {
        log!("copy: queued {} -> {}{}", i.path, i.dest.display(), if i.delete_source { " (then the original goes)" } else { "" });
    }
    let spawn = with(|c| {
        c.queue.extend(items);
        !std::mem::replace(&mut c.thread, true)
    });
    if spawn {
        if let Err(e) = std::thread::Builder::new().name("copy".into()).spawn(worker) {
            // No thread: nothing of this request stays queued, so no job is held back by copies that never run.
            log!("copy: cannot start its thread: {e}");
            with(|c| {
                c.queue.retain(|i| !paths.contains(&i.path));
                c.thread = false;
            });
            return (500, json!({"ok": false, "code": "io_error", "detail": format!("cannot start the copy: {e}")}));
        }
    }
    (200, json!({"ok": true, "queued": n}))
}

/// POST /api/copy/cancel: one game (the one at work stops; one in the queue leaves it) or all of them.
pub fn cancel(body: &[u8]) -> (u16, Value) {
    let req = match logic::parse_cancel(body) {
        Ok(r) => r,
        Err(r) => return (r.status(), r.json()),
    };
    let found = with(|c| match &req {
        CancelReq::All => {
            let n = c.queue.len();
            c.queue.clear();
            if let Some(cur) = c.cur.as_mut() {
                cur.cancel = true;
            }
            n > 0 || c.cur.is_some()
        }
        CancelReq::One(path) => {
            if let Some(cur) = c.cur.as_mut().filter(|x| &x.item.path == path) {
                cur.cancel = true;
                return true;
            }
            let before = c.queue.len();
            c.queue.retain(|i| &i.path != path);
            c.queue.len() < before
        }
    });
    if !found {
        let r = Refusal::NotFound;
        return (r.status(), r.json());
    }
    log!("copy: cancel {}", match &req { CancelReq::All => "all".to_string(), CancelReq::One(p) => p.clone() });
    (200, json!({"ok": true}))
}

/// Before the payload quits: the queue is dropped, the copy at work stops and deletes what it wrote.
pub fn stop() {
    QUIT.store(true, Ordering::SeqCst);
    with(|c| {
        c.queue.clear();
        if let Some(cur) = c.cur.as_mut() {
            cur.cancel = true;
        }
    });
    for _ in 0..30 {
        if !with(|c| c.thread) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn cancel_asked() -> bool {
    QUIT.load(Ordering::SeqCst) || with(|c| c.cur.as_ref().is_none_or(|x| x.cancel))
}

/// Asked before each piece and before each step that writes: in rest mode it waits there for the wake first (a cancel
/// or a quit ends the wait), so nothing is read or written while the console rests (DESIGN.md "Rest mode").
fn cancelled() -> bool {
    crate::rest::wait_awake_or(cancel_asked);
    cancel_asked()
}

fn set_progress(stage: &'static str, done: u64, total: u64) {
    with(|c| {
        if let Some(cur) = c.cur.as_mut() {
            (cur.stage, cur.done, cur.total) = (stage, done, total);
        }
    });
}

extern "C" fn on_check(_ctx: *mut c_void, done: u64, total: u64) {
    set_progress("comprobando", done, total);
}

extern "C" fn check_stopped(_ctx: *mut c_void) -> c_int {
    c_int::from(cancelled())
}

/// The copies, one after the other, until the queue is empty.
fn worker() {
    loop {
        let item = with(|c| {
            let next = c.queue.pop_front();
            match &next {
                Some(i) => c.cur = Some(Cur { item: i.clone(), stage: "copiando", done: 0, total: i.size, cancel: false }),
                None => c.thread = false,
            }
            next
        });
        let Some(item) = item else { return };
        let t0 = crate::sys::uptime_ms();
        let end = run(&item);
        let secs = (crate::sys::uptime_ms() - t0) / 1000;
        match &end {
            End::Done { deleted, note } => log!("copy: {} -> {} in {secs} s{}{}", item.path, item.dest.display(),
                if *deleted { "; the original deleted" } else { "" }, note.as_deref().map(|n| format!("; {n}")).unwrap_or_default()),
            End::Cancelled => log!("copy: {}: cancelled after {secs} s", item.path),
            End::Failed(why) => log!("copy: {}: failed: {why}", item.path),
        }
        if let Some(state) = STATE.get() {
            if state.settings.lock().unwrap_or_else(|e| e.into_inner()).notify {
                let l = crate::i18n::lang();
                match &end {
                    End::Done { .. } => crate::sys::notify(&crate::i18n::copied(l, &item.name)),
                    End::Failed(_) => crate::sys::notify(&crate::i18n::copy_failed(l, &item.name)),
                    End::Cancelled => {}
                }
            }
            state.wake();
            // The scan skips a file changed less than the stability wait ago, and the rename made the copy look
            // just changed: once more after that, so the game is found (and its cache relinked) without waiting.
            if matches!(end, End::Done { .. }) {
                let wait = state.settings.lock().unwrap_or_else(|e| e.into_inner()).stability_wait_secs;
                if wait > 0 {
                    let _ = std::thread::Builder::new().name("copy-wake".into()).spawn(move || {
                        std::thread::sleep(Duration::from_secs(wait + 2));
                        if let Some(s) = STATE.get() {
                            s.wake();
                        }
                    });
                }
            }
        }
        with(|c| {
            c.seq += 1;
            c.last = Some(logic::last_json(c.seq, &item, &end));
            c.cur = None;
        });
    }
}

/// Deletes the file being written (already gone is fine).
fn drop_partial(partial: &Path) {
    if let Err(e) = fs::remove_file(partial) {
        if e.kind() != ErrorKind::NotFound {
            log!("copy: delete {}: {e}", partial.display());
        }
    }
}

fn run(item: &Item) -> End {
    // At its turn: the drive is still the one asked for (unplugged meanwhile, its mount is an empty folder or another
    // drive's), with room for it.
    match crate::storage::drives().into_iter().find(|d| d.mount == item.drive) {
        None => return End::Failed(format!("{} is no longer mounted", item.drive)),
        Some(d) if d.free < item.size.saturating_add(logic::MARGIN) =>
            return End::Failed(format!("{} has {} bytes free, {} needed", item.drive, d.free, item.size.saturating_add(logic::MARGIN))),
        Some(_) => {}
    }
    let partial = logic::partial_of(&item.dest);
    let source = match write_copy(item, &partial) {
        Ok(s) => s,
        Err(e) => {
            drop_partial(&partial);
            return if cancelled() { End::Cancelled } else { End::Failed(e) };
        }
    };
    // The copy against its own index, as a receive's .p5z: the volumes and the files it lists.
    set_progress("comprobando", 0, item.size);
    let outcome = crate::verify::engine_quick(&partial, on_check, check_stopped, std::ptr::null_mut());
    let checked = match outcome {
        Ok(QuickOutcome::Checked(q)) if q.ok && q.nbad == 0 && !cancelled() => q,
        Ok(QuickOutcome::Checked(q)) if !cancelled() => {
            drop_partial(&partial);
            return End::Failed(maxpack_logic::receive::failed_text(&q));
        }
        Ok(QuickOutcome::Error(why)) | Err(why) if !cancelled() => {
            drop_partial(&partial);
            return End::Failed(why);
        }
        Ok(QuickOutcome::NotMaxpack) if !cancelled() => {
            drop_partial(&partial);
            return End::Failed("not a .p5z".into());
        }
        _ => {
            drop_partial(&partial);
            return End::Cancelled;
        }
    };
    // A cancel up to here leaves nothing: the original stays, as the dialog says.
    if cancelled() {
        drop_partial(&partial);
        return End::Cancelled;
    }
    // Renamed only onto nothing (as a receive's settle).
    if fs::symlink_metadata(&item.dest).is_ok() {
        drop_partial(&partial);
        return End::Failed(format!("{} appeared meanwhile", item.dest.display()));
    }
    if let Err(e) = fs::rename(&partial, &item.dest) {
        drop_partial(&partial);
        return End::Failed(format!("rename {} to {}: {e}", partial.display(), item.dest.display()));
    }
    // The rename on the disk before the original may go: else a power cut could leave only the .maxpack-copy, which
    // the next start deletes.
    let synced = match item.dest.parent().map(|dir| File::open(dir).and_then(|d| d.sync_all())) {
        Some(Ok(())) => true,
        Some(Err(e)) => {
            log!("copy: fsync {}: {e} (the rename may not be on the disk yet)", item.dest.parent().unwrap_or(Path::new("")).display());
            false
        }
        None => false,
    };
    // The game's sheet shows it as verified quickly, as a "Verify quickly" there would.
    if let Ok(m) = fs::metadata(&item.dest) {
        use std::os::unix::fs::MetadataExt;
        crate::verify::remember(&item.dest, maxpack_logic::verify::quick_record(&checked, m.len(), m.mtime(), crate::verify::now_secs()));
    }
    if !item.delete_source {
        return End::Done { deleted: false, note: None };
    }
    if !synced {
        return End::Done { deleted: false, note: Some("the original stays: the copy's folder could not be flushed".into()) };
    }
    if cancelled() {
        return End::Done { deleted: false, note: Some("the original stays: cancelled once the copy was made".into()) };
    }
    match delete_original(item, &source) {
        Ok(()) => End::Done { deleted: true, note: None },
        Err(why) => End::Done { deleted: false, note: Some(format!("the original stays: {why}")) },
    }
}

/// The original as it was read: what is at its path later must still be this file for it to be deleted.
struct Original {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
}

/// Reads the original and writes the copy, 8 MiB at a time; its length must be the original's. Ok: the original as it
/// was read; Err: why (or a cancel).
fn write_copy(item: &Item, partial: &Path) -> Result<Original, String> {
    use std::os::unix::fs::MetadataExt;
    let hb = item.dest.parent().ok_or("no homebrew folder")?;
    match fs::symlink_metadata(hb) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(format!("{} is not a folder", hb.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => fs::create_dir(hb).map_err(|e| format!("create {}: {e}", hb.display()))?,
        Err(e) => return Err(format!("{}: {e}", hb.display())),
    }
    let mut from = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&item.path)
        .map_err(|e| format!("open {}: {e}", item.path))?;
    drop_partial(partial);
    let mut to = OpenOptions::new().write(true).create_new(true).custom_flags(libc::O_NOFOLLOW).mode(0o666).open(partial)
        .map_err(|e| format!("create {}: {e}", partial.display()))?;
    let meta = from.metadata().map_err(|e| e.to_string())?;
    let total = meta.len();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    set_progress("copiando", 0, total);
    loop {
        if cancelled() {
            return Err("cancelled".into());
        }
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read {}: {e}", item.path)),
        };
        to.write_all(&buf[..n]).map_err(|e| format!("write {}: {e}", partial.display()))?;
        done += n as u64;
        set_progress("copiando", done, total);
    }
    if done != total {
        return Err(format!("{} changed while it was copied ({done} of {total} bytes)", item.path));
    }
    to.sync_all().map_err(|e| format!("flush {}: {e}", partial.display()))?;
    Ok(Original { dev: meta.dev(), ino: meta.ino(), len: meta.len(), mtime: meta.mtime() })
}

/// The original, once its copy checked out: only a plain `.p5z` file, the very one that was read (not one put at its
/// path since), while its game does not run and nothing else reads it. Its cache stays for the copy (the scan relinks it).
fn delete_original(item: &Item, read: &Original) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let state = STATE.get().ok_or("no state")?;
    if !item.title_id.is_empty() && state.running.lock().unwrap_or_else(|e| e.into_inner()).contains(&item.title_id) {
        return Err("its game is running".into());
    }
    let p = Path::new(&item.path);
    if crate::verify::uses(p) || crate::receive::uses(p) {
        return Err("it is being verified or received".into());
    }
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_file() && (m.dev(), m.ino(), m.len(), m.mtime()) == (read.dev, read.ino, read.len, read.mtime) => {}
        Ok(m) if m.is_file() => return Err("it changed since it was copied".into()),
        Ok(_) => return Err("it is not a plain file".into()),
        Err(e) => return Err(e.to_string()),
    }
    fs::remove_file(p).map_err(|e| e.to_string())?;
    if let Some(dir) = p.parent() {
        let _ = File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}
