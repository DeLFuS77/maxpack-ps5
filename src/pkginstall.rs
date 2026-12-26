//! Installs the `.pkg` the PC sent, one after another in the order it gave, with the console's own installer
//! (ps5/pkginstall.c; maxpack_logic::pkginstall; DESIGN.md "Install packages from the PC"). Not tried on a console yet.
//!
//! While it runs the scan loop waits (`State::work` is held), so nothing is registered or mounted beside the installer. The
//! installer's tasks are never cancelled from here: cancelling a local update can delete the game under it. Stop only keeps
//! the rest from starting. The packages stay in `<drive>/homebrew/pkg-install/` afterwards (the installer copies them).
use crate::receive::Answer;
use crate::web::State;
use maxpack_logic::pkginstall::{self as logic, Item, Sample, Verdict};
use serde_json::{json, Value};
use std::ffi::{c_char, c_int, CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

pub use maxpack_logic::pkginstall::FOLDER;

extern "C" {
    fn mp_pkg_begin(path: *const c_char, title: *const c_char, content_id: *mut c_char, kind: *mut c_int) -> c_int;
    fn mp_pkg_status(content_id: *const c_char, kind: c_int, state: *mut c_char, done: *mut u64, total: *mut u64, copy: *mut c_int, code: *mut c_int) -> c_int;
}

static STATE: OnceLock<Arc<State>> = OnceLock::new();
pub fn init(state: Arc<State>) {
    let _ = STATE.set(state);
}

/// How long a package may go without any change in what the installer says before it counts as stuck.
const STUCK: Duration = Duration::from_secs(15 * 60);
const POLL: Duration = Duration::from_secs(1);

#[derive(Clone)]
struct Pkg {
    name: String,
    /// "queued", "installing", "done", "failed" or "skipped".
    state: &'static str,
    error: Option<String>,
    done: u64,
    total: u64,
    copy: i32,
}

struct Run {
    pkgs: Vec<Pkg>,
    /// The run is over (every package has its end).
    over: bool,
}

static RUN: Mutex<Option<Run>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);

fn run() -> MutexGuard<'static, Option<Run>> {
    RUN.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn active() -> bool {
    run().as_ref().is_some_and(|r| !r.over)
}

fn answer(status: u16, body: Value) -> Answer {
    Answer { status, body }
}

fn refuse(status: u16, code: &str, detail: &str) -> Answer {
    answer(status, json!({"error": code, "detail": detail}))
}

/// POST /api/receive/install: the packages of the request, in its order, started on a thread of their own.
pub fn start(state: &State, body: &[u8]) -> Answer {
    let req = match logic::parse_req(body) {
        Ok(r) => r,
        Err(e) => return refuse(400, "bad_request", &e),
    };
    let Some(shared) = STATE.get().cloned() else { return refuse(500, "not_ready", "the install is not set up") };
    let _gate = crate::jobs::gate();
    if active() {
        return refuse(409, "busy", "packages are being installed already");
    }
    if let Some(b) = crate::jobs::busy() {
        return refuse(409, "busy", &format!("{b:?}: another job of the console is at work"));
    }
    if let Some(why) = crate::jobs::game_running(state) {
        return refuse(409, "game_running", &why);
    }
    let Some(mount) = maxpack_logic::receive::drive_mount(&req.drive) else { return refuse(400, "bad_request", "no such drive") };
    let folder = PathBuf::from(&mount).join("homebrew").join(FOLDER);
    // Every package is there before any is started: a missing one is told now, not halfway.
    for it in &req.items {
        match std::fs::symlink_metadata(folder.join(&it.name)) {
            Ok(m) if m.is_file() => {}
            _ => return refuse(404, "missing", &it.name),
        }
    }
    STOP.store(false, Ordering::SeqCst);
    *run() = Some(Run {
        pkgs: req.items.iter().map(|i| Pkg { name: i.name.clone(), state: "queued", error: None, done: 0, total: 0, copy: 0 }).collect(),
        over: false,
    });
    let items = req.items;
    if let Err(e) = std::thread::Builder::new().name("pkg-install".into()).spawn(move || work(shared, folder, items)) {
        *run() = None;
        return refuse(500, "thread", &e.to_string());
    }
    log!("pkg-install: {} packages from {}", run().as_ref().map_or(0, |r| r.pkgs.len()), mount);
    answer(202, status_json())
}

/// GET /api/receive/install.
pub fn status() -> Answer {
    answer(200, status_json())
}

/// POST /api/receive/install/stop: the packages not started are skipped; the one at work goes on to its end.
pub fn stop() -> Answer {
    STOP.store(true, Ordering::SeqCst);
    answer(200, status_json())
}

fn status_json() -> Value {
    match run().as_ref() {
        None => json!({"state": "idle", "packages": []}),
        Some(r) => json!({
            "state": if r.over { "done" } else { "running" },
            "packages": r.pkgs.iter().map(|p| json!({
                "name": p.name, "state": p.state, "error": p.error, "done": p.done, "total": p.total, "copy": p.copy,
            })).collect::<Vec<_>>(),
        }),
    }
}

fn set(i: usize, f: impl FnOnce(&mut Pkg)) {
    if let Some(p) = run().as_mut().and_then(|r| r.pkgs.get_mut(i)) {
        f(p);
    }
}

fn work(state: Arc<State>, folder: PathBuf, items: Vec<Item>) {
    // The scan loop (scan, build, register, purge) waits for the whole run.
    let _work = state.work.lock().unwrap_or_else(|e| e.into_inner());
    crate::register::app_inst_ready();
    let mut failed: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if STOP.load(Ordering::SeqCst) {
            set(i, |p| (p.state, p.error) = ("skipped", Some("stopped".into())));
            continue;
        }
        if logic::skipped(item, &failed) {
            set(i, |p| (p.state, p.error) = ("skipped", Some("an earlier package of its game did not install".into())));
            continue;
        }
        set(i, |p| p.state = "installing");
        match install_one(i, &folder.join(&item.name), &item.name) {
            Ok(()) => set(i, |p| p.state = "done"),
            Err(why) => {
                log!("pkg-install: {}: {why}", item.name);
                set(i, |p| (p.state, p.error) = ("failed", Some(why)));
                if !item.title.is_empty() {
                    failed.push(item.title.clone());
                }
            }
        }
    }
    if let Some(r) = run().as_mut() {
        r.over = true;
    }
    log!("pkg-install: over");
}

fn install_one(i: usize, path: &std::path::Path, name: &str) -> Result<(), String> {
    let cpath = CString::new(path.to_string_lossy().as_bytes()).map_err(|_| "NUL in the path".to_string())?;
    let title = CString::new(name.trim_end_matches(".pkg")).map_err(|_| "NUL in the name".to_string())?;
    let mut cid = [0 as c_char; 48];
    let mut kind: c_int = -1;
    // SAFETY: NUL-terminated strings and a 48-byte buffer that outlive the call; the C side keeps nothing.
    let rc = unsafe { mp_pkg_begin(cpath.as_ptr(), title.as_ptr(), cid.as_mut_ptr(), &mut kind) };
    if rc == -1 {
        return Err("this firmware does not have the installer's call (not found)".into());
    }
    if rc != 0 {
        return Err(format!("the installer refused it: {:#x}", rc as u32));
    }
    let content = unsafe { CStr::from_ptr(cid.as_ptr()) }.to_string_lossy().into_owned();
    log!("pkg-install: {name}: accepted as {content} (type {kind})");
    let ccid = CString::new(content.clone()).map_err(|_| "NUL in the content id".to_string())?;
    let begun = Instant::now();
    let mut last_change = Instant::now();
    let mut last = (String::new(), 0u64, 0i32);
    let mut seen = false;
    loop {
        std::thread::sleep(POLL);
        let mut state = [0 as c_char; 16];
        let (mut done, mut total, mut copy, mut code) = (0u64, 0u64, 0 as c_int, 0 as c_int);
        let rc = unsafe { mp_pkg_status(ccid.as_ptr(), kind, state.as_mut_ptr(), &mut done, &mut total, &mut copy, &mut code) };
        if rc == -1 {
            return Err("this firmware does not have the installer's status call (not found)".into());
        }
        if rc != 0 {
            return Err(format!("the installer's status: {:#x}", rc as u32));
        }
        let text = unsafe { CStr::from_ptr(state.as_ptr()) }.to_string_lossy().into_owned();
        let sample = Sample { kind, state: text.clone(), done, total, copy, code };
        set(i, |p| (p.done, p.total, p.copy) = (done, total, copy));
        match logic::judge(&sample, seen, begun.elapsed().as_millis() as u64) {
            Verdict::Done => return Ok(()),
            Verdict::Failed(why) => return Err(why),
            Verdict::Working => seen = true,
            Verdict::Waiting => {}
        }
        let now = (text, done, copy);
        if now != last {
            (last, last_change) = (now, Instant::now());
        } else if last_change.elapsed() > STUCK {
            return Err("the installer has not moved for 15 minutes".into());
        }
    }
}
