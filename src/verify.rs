//! "Verify quickly" and "Verify fully" on the game sheet of a library `.p5z` or image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`)
//! (`POST /api/verify/<TID>`; DESIGN.md "Verify on the console"), on a thread of their own, their progress, speed and
//! cancel in `/api/state` `verify`. Which check runs is maxpack_logic::verify::gate's (Ruling R13). Quick is the
//! MaxPack engine's quick verify (ps5/verify.c: mp_p5z_verify_quick, `maxpack verify --quick`): each volume's and
//! stored file's SHA-256 and each volume's header, at the speed of the disk; of an `.exfat`, mp_exfat_verify_quick,
//! of an `.ffpkg`, mp_ffpkg_verify_quick (through the engine's UFS2 reader), of an `.ffpfs`, mp_ffpfs_verify_quick,
//! and of an `.ffpfsc`, mp_ffpfsc_verify_quick, check each file stored in it against its maxpack.sums the same way,
//! without mounting it. Full runs the quick one first, which names what a damaged copy
//! has wrong and stops there; if it passes, the engine's own full verify (mp_verify_p5z, what `maxpack verify` runs
//! on the PC; mp_verify_exfat, mp_verify_ffpkg, mp_verify_ffpfs or mp_verify_ffpfsc, which also decode the dump's packed originals from the image's
//! packs) with THREADS threads. An image sent from the PC is checked quickly by the SHA-256 of the whole file against
//! the one it was sent with (and fully too when it has no maxpack.sums). One console job at a time (src/jobs.rs), never
//! started while any game runs. What it found goes to `/data/maxpack/verified.json` (maxpack_logic::verify::Store, by
//! the path of the `.p5z` or the image file): the sheet and the report show it while the file is the one verified.
//! The receive from the PC (src/receive.rs) runs the same quick verify of a `.p5z` through `engine_quick`, and hashes a
//! whole image through `engine_sha256`.
use crate::web::State;
use maxpack_logic::images::ImageFs;
use maxpack_logic::job::Rate;
use maxpack_logic::verify::{self as logic, Check, Facts, Kind, QuickOutcome, Record, Refusal, Store, What};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// ps5/verify.c's counts (its own struct, not the engine's).
#[repr(C)]
#[derive(Default)]
struct Counts {
    files_ok: u64,
    files_bad: u64,
    bytes_checked: u64,
    /// An image's replaced originals, which only a `.p5z` keeps: not checked (0 for a `.p5z`).
    files_skipped: u64,
}

type HookFn = extern "C" fn(*mut c_void, *const c_char, u64, u64);
/// The quick verify's progress (bytes read of all) and cancel (non-zero stops it), from its own thread.
pub type QuickProgressFn = extern "C" fn(*mut c_void, u64, u64);
pub type QuickCancelFn = extern "C" fn(*mut c_void) -> c_int;

extern "C" {
    // ps5/verify.c: 0 (counts filled), or -1 with the reason in err ("cancelled" after maxpack_verify_cancel).
    fn maxpack_verify_full(p5z: *const c_char, threads: c_uint, progress: Option<HookFn>, ctx: *mut c_void,
        counts: *mut Counts, err: *mut c_char, errlen: usize) -> c_int;
    // ps5/verify.c: the same, of an .exfat (mp_verify_exfat); one without maxpack.sums is -1 with the engine's reason.
    fn maxpack_verify_full_exfat(path: *const c_char, threads: c_uint, progress: Option<HookFn>, ctx: *mut c_void,
        counts: *mut Counts, err: *mut c_char, errlen: usize) -> c_int;
    // ps5/verify.c: the same, of an .ffpkg (mp_verify_ffpkg); one without maxpack.sums is -1 with the engine's reason.
    fn maxpack_verify_full_ffpkg(path: *const c_char, threads: c_uint, progress: Option<HookFn>, ctx: *mut c_void,
        counts: *mut Counts, err: *mut c_char, errlen: usize) -> c_int;
    // ps5/verify.c: the same, of an .ffpfs (mp_verify_ffpfs) and of an .ffpfsc (mp_verify_ffpfsc).
    fn maxpack_verify_full_ffpfs(path: *const c_char, threads: c_uint, progress: Option<HookFn>, ctx: *mut c_void,
        counts: *mut Counts, err: *mut c_char, errlen: usize) -> c_int;
    fn maxpack_verify_full_ffpfsc(path: *const c_char, threads: c_uint, progress: Option<HookFn>, ctx: *mut c_void,
        counts: *mut Counts, err: *mut c_char, errlen: usize) -> c_int;
    fn maxpack_verify_cancel();
    fn maxpack_verify_cancel_reset();
    // ps5/verify.c: malloc'd JSON of the quick verify (maxpack_verify_free), NULL when out of memory.
    fn maxpack_verify_quick(p5z: *const c_char, progress: Option<QuickProgressFn>, cancel: Option<QuickCancelFn>,
        ctx: *mut c_void) -> *mut c_char;
    // ps5/verify.c: the same, of an .exfat (mp_exfat_verify_quick), and {"result":-3} for one without maxpack.sums.
    fn maxpack_verify_quick_exfat(path: *const c_char, progress: Option<QuickProgressFn>, cancel: Option<QuickCancelFn>,
        ctx: *mut c_void) -> *mut c_char;
    // ps5/verify.c: the same, of an .ffpkg (mp_ffpkg_verify_quick), and {"result":-3} for one without maxpack.sums.
    fn maxpack_verify_quick_ffpkg(path: *const c_char, progress: Option<QuickProgressFn>, cancel: Option<QuickCancelFn>,
        ctx: *mut c_void) -> *mut c_char;
    // ps5/verify.c: the same, of an .ffpfs (mp_ffpfs_verify_quick) and of an .ffpfsc (mp_ffpfsc_verify_quick).
    fn maxpack_verify_quick_ffpfs(path: *const c_char, progress: Option<QuickProgressFn>, cancel: Option<QuickCancelFn>,
        ctx: *mut c_void) -> *mut c_char;
    fn maxpack_verify_quick_ffpfsc(path: *const c_char, progress: Option<QuickProgressFn>, cancel: Option<QuickCancelFn>,
        ctx: *mut c_void) -> *mut c_char;
    fn maxpack_verify_free(p: *mut c_char);
    // ps5/verify.c: the engine's SHA-256 of the whole file (exactly size bytes): 0 with 64 lowercase hex digits and a
    // NUL in hex, -1 with the reason in err, -2 when cancel said stop.
    fn maxpack_sha256_file(path: *const c_char, size: u64, progress: Option<QuickProgressFn>, cancel: Option<QuickCancelFn>,
        ctx: *mut c_void, hex: *mut c_char, err: *mut c_char, errlen: usize) -> c_int;
    // ps5/verify.c: 1 when the engine's SHA-256 runs on the CPU's SHA instructions.
    fn maxpack_sha256_accel() -> c_int;
}

/// The engine's threads for a full verify: as the test compression found, 5 is what the payload gets of the console.
const THREADS: u32 = 5;
const STORE_PATH: &str = "/data/maxpack/verified.json";
const ERR_LEN: usize = 512;
/// The longest a quit waits for a cancelled verify to end (web::take_port retries for 5 s).
const STOP_WAIT_MS: u64 = 3000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Running,
    Done,
    Failed,
    Cancelled,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Running => "running",
            Stage::Done => "done",
            Stage::Failed => "failed",
            Stage::Cancelled => "cancelled",
        }
    }
}

/// The verify of this run (the last one stays for the page until another starts).
struct Job {
    tid: String,
    /// The file verified: the `.p5z`, or an image game's file (Source::origin).
    path: PathBuf,
    /// What the sheet asked for, and the check that runs for it (maxpack_logic::verify::gate).
    kind: Kind,
    check: Check,
    /// The file is an image game's image, of this kind: the engine's verify of that kind runs, never the `.p5z` one.
    image: Option<ImageFs>,
    /// The SHA-256 the PC sent with the image (Check::Sha256 compares the whole file with it).
    sent: Option<String>,
    /// What runs (Check::name): the whole file's SHA-256, the quick verify (also the first part of a full one), or
    /// the engine's full verify.
    phase: &'static str,
    stage: Stage,
    cancel: bool,
    /// The engine's full verify runs: a cancel sets the engine's flag only then.
    engine: bool,
    started_ms: u64,
    ended_ms: Option<u64>,
    /// The phase's progress: bytes read (quick) or bytes of the files checked (full), of all.
    done: u64,
    total: u64,
    rate: Rate,
    error: Option<String>,
}

static JOB: Mutex<Option<Job>> = Mutex::new(None);
/// verified.json, read once.
static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn job() -> MutexGuard<'static, Option<Job>> {
    JOB.lock().unwrap_or_else(|e| e.into_inner())
}

/// A verify runs now.
pub fn running() -> bool {
    job().as_ref().is_some_and(|j| j.stage == Stage::Running)
}

/// A running verify reads at or under `path` (the `.p5z` or the image, or a drive's mount): delete and eject wait.
pub fn uses(path: &Path) -> bool {
    job().as_ref().is_some_and(|j| j.stage == Stage::Running && j.path.starts_with(path))
}

fn store<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(|| match std::fs::read_to_string(STORE_PATH) {
        Ok(t) => logic::parse(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::new(),
        Err(e) => {
            log!("verify: read {STORE_PATH}: {e}; no earlier results");
            Store::new()
        }
    });
    f(s)
}

/// (size, mtime) of the file at `path` now.
fn identity(path: &Path) -> Option<(u64, i64)> {
    std::fs::metadata(path).ok().map(|m| (m.len(), m.mtime()))
}

/// The last verify of the `.p5z` or image at `path` while it is the file verified (maxpack_logic::verify::current).
pub fn last(path: &Path) -> Option<Record> {
    let (size, mtime) = identity(path)?;
    store(|s| logic::current(s, &path.to_string_lossy(), size, mtime).cloned())
}

/// The SHA-256 the PC sent with the image at `path`, while it is the file it was sent with
/// (maxpack_logic::verify::sent_sha).
pub fn sent_sha(path: &Path) -> Option<String> {
    let (size, mtime) = identity(path)?;
    store(|s| logic::sent_sha(s, &path.to_string_lossy(), size, mtime).map(str::to_owned))
}

/// Records what a verify found, and writes verified.json (temp + rename); a failed write is logged, the record
/// stays for this run.
pub fn remember(path: &Path, rec: Record) {
    let text = store(|s| {
        logic::put(s, &path.to_string_lossy(), rec);
        logic::render(s)
    });
    let tmp = format!("{STORE_PATH}.tmp");
    crate::rest::wait_awake();
    if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, STORE_PATH)) {
        log!("verify: write {STORE_PATH}: {e} (the result stays until MaxPack stops)");
    }
}

/// POST /api/verify/<TID>, body `quick` or `full`: checks the request and picks the check (maxpack_logic::verify::gate)
/// and starts the verify on its own thread. Err with why it does not start.
pub fn start(state: &State, tid: &str, body: &[u8]) -> Result<(), Refusal> {
    let kind = logic::kind(body).ok_or(Refusal::BadRequest)?;
    let src = crate::scan::valid_tid(tid).then(|| state.source(tid)).flatten();
    // An image game's file: the SHA-256 the PC sent with it, and whether it has maxpack.sums, from the
    // probe (its memo, else a read of the image: before GATE). One the probe cannot answer for counts as having it,
    // and the engine says otherwise when it runs (Ruling R14).
    let sent = src.as_ref().filter(|s| crate::scan::image_fs(s).is_some()).and_then(|s| sent_sha(s.origin()));
    let what = match &src {
        None => What::NotFound,
        Some(s) if s.kind == crate::scan::Kind::P5z => What::P5z,
        Some(s) if crate::scan::image_fs(s).is_some() => {
            let origin = s.origin();
            What::Exfat {
                sent_sha: sent.is_some(),
                sums: identity(origin).map_or(true, |(z, m)| crate::image::probe(origin, z, m).map_or(true, |p| p.sums)),
            }
        }
        Some(_) => What::Other,
    };
    let _gate = crate::jobs::gate();
    // Any game, whoever started it (`paused` only knows MaxPack's); a walk that failed refuses too.
    let game = crate::jobs::game_running(state);
    let facts = Facts { what, busy: crate::jobs::busy(), game_running: game.is_some() };
    let check = match logic::gate(&facts, kind) {
        Ok(c) => c,
        Err(r) => {
            let why = match (r, &game) {
                (Refusal::GameRunning, Some(g)) => format!(" ({g})"),
                _ => String::new(),
            };
            log!("{tid}: verify refused: {}{why}", r.detail());
            return Err(r);
        }
    };
    let Some(src) = src else { return Err(Refusal::NotFound) };
    let (path, image) = (src.origin().to_path_buf(), crate::scan::image_fs(&src));
    // The whole file's SHA-256 runs alone; the engine's checks start with the quick verify.
    let phase = if check == Check::Sha256 { Check::Sha256.name() } else { Check::Quick.name() };
    let now = crate::sys::uptime_ms();
    *job() = Some(Job {
        tid: tid.to_string(), path: path.clone(), kind, check, image, sent, phase, stage: Stage::Running, cancel: false,
        engine: false, started_ms: now, ended_ms: None, done: 0, total: 0, rate: Rate::default(), error: None,
    });
    let by = match (image, check) {
        (None, _) => "",
        (Some(_), Check::Sha256) => ", by the whole file's SHA-256",
        (Some(_), _) => ", by its maxpack.sums",
    };
    log!("{tid}: verify ({}{by}) of {}", kind.name(), path.display());
    // A thread the system refuses ends the job as failed, never leaves it running.
    if let Err(e) = std::thread::Builder::new().name("verify".into()).spawn(run) {
        log!("{tid}: verify: could not start its thread: {e}");
        end(Stage::Failed, Some(format!("could not start the job's thread: {e}")));
    }
    Ok(())
}

/// POST /api/verify/cancel: false when no verify runs. The quick verify stops before its next piece, the full one
/// at the engine's next check.
pub fn cancel() -> bool {
    let mut g = job();
    let Some(j) = g.as_mut().filter(|j| j.stage == Stage::Running) else { return false };
    if !j.cancel {
        j.cancel = true;
        log!("{}: verify: cancel requested", j.tid);
        // Under JOB and only while the engine runs, so the flag is never set after the job's reset (run).
        if j.engine {
            // SAFETY: sets the engine's atomic flag.
            unsafe { maxpack_verify_cancel() };
        }
    }
    true
}

/// Before the payload quits: a running verify is cancelled and waited for (STOP_WAIT_MS at most).
pub fn stop() {
    if !cancel() {
        return;
    }
    let deadline = crate::sys::uptime_ms() + STOP_WAIT_MS;
    while running() && crate::sys::uptime_ms() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `/api/state` `verify`: the verify of this run, or null.
pub fn json() -> serde_json::Value {
    let g = job();
    let Some(j) = g.as_ref() else { return serde_json::Value::Null };
    let now = crate::sys::uptime_ms();
    serde_json::json!({
        "state": j.stage.name(),
        "cancelling": j.cancel && j.stage == Stage::Running,
        "title_id": j.tid,
        "path": j.path.to_string_lossy(),
        "kind": j.kind.name(),
        "phase": j.phase,
        "done": j.done,
        "total": j.total,
        "mbps": j.rate.mbps(10_000),
        "elapsed_ms": j.ended_ms.unwrap_or(now).saturating_sub(j.started_ms),
        "error": j.error,
    })
}

/// A record's JSON for the game sheet (`verified` in `/api/state`).
pub fn record_json(r: &Record) -> serde_json::Value {
    serde_json::json!({
        "kind": r.kind, "at": r.at, "ok": r.ok, "files_ok": r.files_ok, "files_bad": r.files_bad,
        "bad": r.bad.iter().map(|b| serde_json::json!({"what": b.what, "name": b.name})).collect::<Vec<_>>(),
    })
}

fn see(done: u64, total: u64) {
    if let Some(j) = job().as_mut() {
        (j.done, j.total) = (done, total);
        j.rate.add(crate::sys::uptime_ms(), done);
    }
}

/// The engine's progress hook (from its threads, with its phase lock held): into the job.
extern "C" fn on_hook(_ctx: *mut c_void, _phase: *const c_char, done: u64, total: u64) {
    see(done, total);
}

extern "C" fn on_quick(_ctx: *mut c_void, done: u64, total: u64) {
    see(done, total);
}

/// Asked before each piece of a quick check: in rest mode it waits there for the wake (a cancel ends the wait). The full
/// verify runs on the engine's threads, which the engine's pause holds (src/rest.rs).
extern "C" fn quick_cancelled(_ctx: *mut c_void) -> c_int {
    let stop = || job().as_ref().is_none_or(|j| j.cancel);
    crate::rest::wait_awake_or(stop);
    c_int::from(stop())
}

fn err_text(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    let s = String::from_utf8_lossy(&bytes).into_owned();
    if s.is_empty() { "no reason given".into() } else { s }
}

fn end(stage: Stage, error: Option<String>) {
    if let Some(j) = job().as_mut() {
        j.stage = stage;
        j.error = error;
        j.ended_ms = Some(crate::sys::uptime_ms());
    }
}

/// Ends a job whose thread returns without having ended it (as failed), so it never stays "running".
struct Unfinished;

impl Drop for Unfinished {
    fn drop(&mut self) {
        if running() {
            end(Stage::Failed, Some("the job's thread ended without a result".into()));
        }
    }
}

/// Unix seconds by the console's clock.
pub fn now_secs() -> u64 {
    // SAFETY: a plain query.
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    u64::try_from(t).unwrap_or(0)
}

/// A quick verify of ps5/verify.c, of a `.p5z` or an image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`): each kind has its own.
type QuickShim = unsafe extern "C" fn(*const c_char, Option<QuickProgressFn>, Option<QuickCancelFn>, *mut c_void) -> *mut c_char;

/// The engine's quick verify of the `.p5z` at `path` (ps5/verify.c): Err only when its report could not be had (out of
/// memory, a NUL in the path, a report that does not read). `progress` gets the bytes read, `cancel` is asked
/// before each piece; both get `ctx`. It touches no global of the engine, so it needs no reset.
pub fn engine_quick(path: &Path, progress: QuickProgressFn, cancel: QuickCancelFn, ctx: *mut c_void) -> Result<QuickOutcome, String> {
    quick_by(maxpack_verify_quick, path, progress, cancel, ctx)
}

/// The engine's quick verify of the image of kind `fs` at `path`, as `engine_quick`: each file stored in it against
/// its maxpack.sums, read without mounting it (the engine's exFAT, UFS2 or PFS reader); QuickOutcome::NotMaxpack for an
/// image without maxpack.sums.
fn engine_quick_image(fs: ImageFs, path: &Path, progress: QuickProgressFn, cancel: QuickCancelFn, ctx: *mut c_void)
    -> Result<QuickOutcome, String> {
    let shim: QuickShim = match fs {
        ImageFs::Exfat => maxpack_verify_quick_exfat,
        ImageFs::Ufs2 => maxpack_verify_quick_ffpkg,
        ImageFs::Pfs => maxpack_verify_quick_ffpfs,
        ImageFs::Pfsc => maxpack_verify_quick_ffpfsc,
    };
    quick_by(shim, path, progress, cancel, ctx)
}

fn quick_by(shim: QuickShim, path: &Path, progress: QuickProgressFn, cancel: QuickCancelFn, ctx: *mut c_void) -> Result<QuickOutcome, String> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "NUL in the path".to_string())?;
    // SAFETY: a NUL-terminated path that outlives the call; the callbacks are thread-safe and only called during it.
    let json = unsafe { shim(c.as_ptr(), Some(progress), Some(cancel), ctx) };
    if json.is_null() {
        return Err("the quick verify ran out of memory".into());
    }
    // SAFETY: NUL-terminated JSON the engine's wrapper allocated; freed right after the copy.
    let text = unsafe { CStr::from_ptr(json) }.to_string_lossy().into_owned();
    unsafe { maxpack_verify_free(json) };
    logic::parse_quick(&text)
}

/// What the engine's SHA-256 of a whole file gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hashed {
    /// 64 lowercase hex digits.
    Sha256(String),
    /// The cancel said stop before the end.
    Cancelled,
}

/// The SHA-256 of the whole file at `path`, which must be exactly `size` bytes, read in 4 MiB pieces with the engine's
/// SHA (ps5/verify.c `maxpack_sha256_file`): Err with why it could not be had (open, read, another size, out of
/// memory). `progress` gets the bytes read, `cancel` is asked before each piece; both get `ctx`. It touches no global
/// of the engine, so it needs no reset.
pub fn engine_sha256(path: &Path, size: u64, progress: QuickProgressFn, cancel: QuickCancelFn, ctx: *mut c_void) -> Result<Hashed, String> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "NUL in the path".to_string())?;
    let mut hex = [0 as c_char; 65];
    let mut err = [0 as c_char; ERR_LEN];
    // SAFETY: a NUL-terminated path, a 65-byte hex buffer and an err buffer of err.len() bytes, all outliving the call;
    // the callbacks are thread-safe and only called during it.
    let rc = unsafe {
        maxpack_sha256_file(c.as_ptr(), size, Some(progress), Some(cancel), ctx, hex.as_mut_ptr(), err.as_mut_ptr(), err.len())
    };
    match rc {
        0 => {
            let digest: String = hex.iter().take_while(|&&c| c != 0).map(|&c| char::from(c as u8)).collect();
            if digest.len() == 64 && digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                Ok(Hashed::Sha256(digest))
            } else {
                Err(format!("the engine's SHA-256 does not read: {digest:?}"))
            }
        }
        -2 => Ok(Hashed::Cancelled),
        _ => Err(err_text(&err)),
    }
}

/// How the engine's SHA-256 runs on this console, for the log (the console test checks it).
pub fn sha_how() -> &'static str {
    // SAFETY: a plain query (the engine decides it once).
    if unsafe { maxpack_sha256_accel() } != 0 { "on the CPU's SHA instructions" } else { "with the portable SHA-256 code" }
}

/// A full verify of ps5/verify.c, of a `.p5z` or an image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`): each kind has its own.
type FullShim = unsafe extern "C" fn(*const c_char, c_uint, Option<HookFn>, *mut c_void, *mut Counts, *mut c_char, usize) -> c_int;

/// The engine's full verify of the `.p5z` at `path` (ps5/verify.c). Ok(counts) when it could check, Err(reason) when
/// not ("cancelled" after a cancel). The caller clears the engine's cancel flag after it (under JOB), so a cancel
/// that comes after the call is not left set for the installer.
fn engine_full(path: &Path) -> Result<Counts, String> {
    full_by(maxpack_verify_full, path)
}

/// The engine's full verify of the image of kind `fs` at `path`, as `engine_full`: each stored file against
/// maxpack.sums, then each packed original of the dump decoded from the image's packs; the replaced originals, which
/// only a `.p5z` keeps, are counted in `files_skipped`. An image without maxpack.sums is an Err with the engine's
/// reason.
fn engine_full_image(fs: ImageFs, path: &Path) -> Result<Counts, String> {
    let shim: FullShim = match fs {
        ImageFs::Exfat => maxpack_verify_full_exfat,
        ImageFs::Ufs2 => maxpack_verify_full_ffpkg,
        ImageFs::Pfs => maxpack_verify_full_ffpfs,
        ImageFs::Pfsc => maxpack_verify_full_ffpfsc,
    };
    full_by(shim, path)
}

fn full_by(shim: FullShim, path: &Path) -> Result<Counts, String> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "NUL in the path".to_string())?;
    let mut counts = Counts::default();
    let mut err = [0 as c_char; ERR_LEN];
    // SAFETY: a NUL-terminated path, our counts and err buffer, all outliving the call; the hook is thread-safe
    // and the engine drops it before it returns.
    let rc = unsafe { shim(c.as_ptr(), THREADS, Some(on_hook), std::ptr::null_mut(), &mut counts, err.as_mut_ptr(), err.len()) };
    if rc != 0 {
        return Err(err_text(&err));
    }
    Ok(counts)
}

/// Clears the engine's cancel flag: nothing of the engine runs a job now (src/jobs.rs).
fn reset_cancel() {
    // SAFETY: clears the engine's atomic flag.
    unsafe { maxpack_verify_cancel_reset() };
}

/// Records `rec` against the file as it was when the verify started: one that changed meanwhile keeps none.
fn keep(tid: &str, path: &Path, before: Option<(u64, i64)>, rec: impl FnOnce(u64, i64) -> Record) {
    match (before, identity(path)) {
        (Some((size, mtime)), Some(now)) if now == (size, mtime) => remember(path, rec(size, mtime)),
        _ => log!("{tid}: {} changed or went during the verify: its result is not kept", path.display()),
    }
}

/// The job's thread: the whole file's SHA-256 (Check::Sha256), or the quick verify, then (Check::Full, when it passed)
/// the engine's full verify; then the record. An image is checked by the engine's verify of its kind (`.exfat`,
/// `.ffpkg`, `.ffpfs`, `.ffpfsc`), a `.p5z` by its `.p5z` one: the job says which (Ruling R15).
fn run() {
    let _unfinished = Unfinished;
    let Some((tid, path, check, image, sent, t0)) =
        job().as_ref().map(|j| (j.tid.clone(), j.path.clone(), j.check, j.image, j.sent.clone(), j.started_ms))
    else {
        return;
    };
    let before = identity(&path);
    let secs = || (crate::sys::uptime_ms() - t0) / 1000;
    if check == Check::Sha256 {
        whole_file(&tid, &path, sent.as_deref(), before, secs);
        return;
    }
    let quick = match image {
        Some(fs) => engine_quick_image(fs, &path, on_quick, quick_cancelled, std::ptr::null_mut()),
        None => engine_quick(&path, on_quick, quick_cancelled, std::ptr::null_mut()),
    };
    let q = match quick {
        Ok(QuickOutcome::Checked(q)) => q,
        Ok(QuickOutcome::Cancelled) => {
            log!("{tid}: verify cancelled after {} s", secs());
            end(Stage::Cancelled, None);
            return;
        }
        // An image the probe could not answer for, which has no maxpack.sums after all (Ruling R14).
        // A SHA-256 was sent: the whole file is checked against it instead; else there is nothing to check against.
        Ok(QuickOutcome::NotMaxpack) => {
            let Err(refusal) = logic::on_not_maxpack(sent.is_some()) else {
                log!("{tid}: {} has no maxpack.sums: checking the whole file against the SHA-256 sent", path.display());
                if let Some(j) = job().as_mut() {
                    (j.check, j.phase, j.done, j.total, j.rate) = (Check::Sha256, Check::Sha256.name(), 0, 0, Rate::default());
                }
                whole_file(&tid, &path, sent.as_deref(), before, secs);
                return;
            };
            let why = refusal.detail();
            log!("{tid}: verify failed after {} s: {why}", secs());
            end(Stage::Failed, Some(why.into()));
            return;
        }
        Ok(QuickOutcome::Error(why)) | Err(why) => {
            log!("{tid}: verify failed after {} s: {why}", secs());
            end(Stage::Failed, Some(why));
            return;
        }
    };
    let what: Vec<String> = q.bad.iter().map(|b| format!("{} {} ({})", b.what, b.name, b.why)).collect();
    log!("{tid}: quick verify of {}: {} in {} s: {} volumes and {} files, {} bad{}{} ({} MB read)", path.display(),
        if q.ok { "OK" } else { "damaged" }, secs(), q.volumes, q.files, q.nbad, if what.is_empty() { "" } else { ": " },
        what.join(", "), q.bytes / 1_000_000);
    // A quick verify, or a damaged copy that a full one need not read on: recorded as the quick one.
    if check == Check::Quick || !q.ok {
        keep(&tid, &path, before, |size, mtime| logic::quick_record(&q, size, mtime, now_secs()));
        end(Stage::Done, None);
        return;
    }
    // The engine's full verify starts only if no cancel came meanwhile; its flag is cleared first.
    {
        let mut g = job();
        let Some(j) = g.as_mut() else { return };
        if j.cancel {
            drop(g);
            log!("{tid}: verify cancelled after {} s", secs());
            end(Stage::Cancelled, None);
            return;
        }
        reset_cancel();
        (j.engine, j.phase, j.done, j.total, j.rate) = (true, Check::Full.name(), 0, 0, Rate::default());
    }
    let r = match image {
        Some(fs) => engine_full_image(fs, &path),
        None => engine_full(&path),
    };
    let cancelled = {
        // Under JOB: a cancel asked after this finds the engine done, so the flag is never left set.
        let mut g = job();
        reset_cancel();
        g.as_mut().is_some_and(|j| {
            j.engine = false;
            j.cancel
        })
    };
    let counts = match r {
        Ok(c) => c,
        Err(why) => {
            let stage = if cancelled && why == "cancelled" { Stage::Cancelled } else { Stage::Failed };
            log!("{tid}: verify {} after {} s: {why}", if stage == Stage::Cancelled { "cancelled" } else { "failed" }, secs());
            end(stage, (stage == Stage::Failed).then_some(why));
            return;
        }
    };
    let ok = counts.files_bad == 0;
    // An image keeps no replaced original of the dump (only a .p5z does): those are counted, not checked (Ruling R16).
    let skipped = match image {
        Some(fs) => format!(", {} skipped (not in the .{}: only a .p5z keeps them)", counts.files_skipped, fs.ext()),
        None => String::new(),
    };
    log!("{tid}: full verify of {}: {} in {} s: {} files OK, {} failed{skipped} ({} MB checked)", path.display(),
        if ok { "OK" } else { "damaged" }, secs(), counts.files_ok, counts.files_bad, counts.bytes_checked / 1_000_000);
    keep(&tid, &path, before, |size, mtime| Record {
        size, mtime, kind: Kind::Full.name().into(), at: now_secs(), ok, files_ok: counts.files_ok, files_bad: counts.files_bad,
        bad: Vec::new(), sha256: None,
    });
    end(Stage::Done, None);
}

/// Check::Sha256 of the image at `path`: the SHA-256 of the whole file, read with the engine's
/// SHA, against the one the PC sent it with (`sent`). Recorded as maxpack_logic::verify::sha_record, which keeps the
/// SHA-256 sent whatever it found, so a damaged copy is still told by it.
fn whole_file(tid: &str, path: &Path, sent: Option<&str>, before: Option<(u64, i64)>, secs: impl Fn() -> u64) {
    // gate gives Check::Sha256 only with a SHA-256 sent, and the file was there a moment ago: guards.
    let (Some(sent), Some((size, _))) = (sent, before) else {
        let why = if sent.is_none() { "the PC sent no SHA-256 of the whole file" } else { "the file cannot be read now" };
        log!("{tid}: verify failed after {} s: {why}", secs());
        end(Stage::Failed, Some(why.into()));
        return;
    };
    let found = match engine_sha256(path, size, on_quick, quick_cancelled, std::ptr::null_mut()) {
        Ok(Hashed::Sha256(found)) => found,
        Ok(Hashed::Cancelled) => {
            log!("{tid}: verify cancelled after {} s", secs());
            end(Stage::Cancelled, None);
            return;
        }
        Err(why) => {
            log!("{tid}: verify failed after {} s: {why}", secs());
            end(Stage::Failed, Some(why));
            return;
        }
    };
    let ok = found == sent;
    log!("{tid}: SHA-256 of {}: {} in {} s ({} MB, {})", path.display(), if ok { "OK" } else { "damaged" }, secs(),
        size / 1_000_000, sha_how());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    keep(tid, path, before, |size, mtime| logic::sha_record(sent, ok, &name, size, mtime, now_secs()));
    end(Stage::Done, None);
}
