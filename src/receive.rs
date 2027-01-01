//! Receive a `.p5z`, or an image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`), from MaxPack on the PC (`maxpack send`; DESIGN.md "Receive from the PC", the
//! shared contract, v4): the `/api/receive/*` routes of the page's server, each behind the switch (Settings >
//! "Receive games from the PC", `receive_from_pc`), the pairing code (`X-MaxPack-Code`, `receive_code`) and its
//! lockout (maxpack_logic::receive::Lockout), besides the page's own Host and Origin checks. The bytes go only to
//! `<drive>/homebrew/<name>.maxpack-recv` (a plain `.p5z` or image name, a drive the scan lists, never through a
//! link), pwrite'd at the offset the receive has and flushed before each answer. `finish` checks what arrived on a
//! thread of its own: a `.p5z` with the engine's quick verify (src/verify.rs `engine_quick`), against its own index;
//! an image by the SHA-256 of the whole file, read back with the engine's SHA (`engine_sha256`) and compared with
//! the one the PC sent with the finish, then with the engine's reader of its filesystem for a game MaxPack plays (src/image.rs
//! `read_game`). Only a file that checks out is renamed to `<name>` for the library's next pass (an image keeps
//! the SHA-256 it was sent with in its verify record). One receive at a time, never beside another job of the engine
//! (src/jobs.rs). Nothing else is written.
use crate::verify::Hashed;
use crate::web::State;
use maxpack_logic::inst::header;
use maxpack_logic::job::Rate;
use maxpack_logic::receive::{
    self as logic, Active, Arrival, DriveFacts, ExfatFound, NoGame, PauseReason, Readback, RecvKind, Refusal, Start, StartFacts,
    State as Stage, VerifyProgress,
};
use maxpack_logic::verify::QuickOutcome;
use serde_json::{json, Value};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// An answer of `/api/receive/*`: a status and a JSON body.
pub struct Answer {
    pub status: u16,
    pub body: Value,
}

impl From<Refusal> for Answer {
    fn from(r: Refusal) -> Answer {
        Answer { status: r.status(), body: r.json() }
    }
}

fn ok(status: u16, body: Value) -> Answer {
    Answer { status, body }
}

/// The receive of this run (the last one stays until another starts or the payload quits).
struct Recv {
    /// The token the PC goes on with.
    id: String,
    /// For the page: which receive this is (the token is never shown).
    seq: u64,
    name: String,
    /// Its drive's id and mount.
    drive: String,
    mount: String,
    partial: PathBuf,
    dest: PathBuf,
    size: u64,
    have: u64,
    /// Where this receive started: more than 0 when it resumed a `.maxpack-recv`.
    from: u64,
    stage: Stage,
    verify: Option<VerifyProgress>,
    error: Option<String>,
    /// The SHA-256 of the whole file that the PC sent with its finish: an image's (a `.p5z` is
    /// checked against its own index).
    sha256: Option<String>,
    /// Which check of an image failed, for the page (`/api/state` `receive.failed_check`):
    /// "sha256" or "image".
    failed_check: Option<&'static str>,
    /// A stop of its verify: Some(true) deletes the file (a cancel), Some(false) keeps it (Stop, or the payload
    /// quits: the receive pauses).
    stop: Option<bool>,
    started_ms: u64,
    /// The last request that carried its token (or its start): idle for IDLE_MS, it pauses (`sweep`).
    last_ms: u64,
    /// The last data request (a PUT, or the start): a discard lets go of a receiving receive only after
    /// DISCARD_QUIET_MS without one (the contract's v3.1).
    data_ms: u64,
    /// Bumped by every pause: a PUT writes and counts only in the generation it was checked in
    /// (maxpack_logic::receive::put_goes_on), so nothing of before a pause lands after the resume.
    gen: u64,
    /// Why it last paused (a stale PUT's 409 `paused` says it).
    paused_for: PauseReason,
    ended_ms: Option<u64>,
    rate: Rate,
}

static RECV: Mutex<Option<Recv>> = Mutex::new(None);
/// Held by the PUT that writes (one at a time) and by finish and cancel while they take the file.
static WRITER: Mutex<()> = Mutex::new(());
static LOCK: Mutex<Option<logic::Lockout>> = Mutex::new(None);
/// The `.maxpack-recv` files whose verify failed in this run: a start of one again begins from 0.
static FAILED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The same file on the console's drives: the same path in any ASCII case (exFAT and FAT32 ignore it; the
/// contract's v3.1 takes that rule everywhere, maxpack_logic::receive::same_file).
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

fn failed_has(p: &Path) -> bool {
    FAILED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|f| same_path(f, p))
}

fn failed_forget(p: &Path) {
    FAILED.lock().unwrap_or_else(|e| e.into_inner()).retain(|f| !same_path(f, p));
}

/// The `.maxpack-recv` files of an image whose check ended unreadable in this run, with their
/// receive's size: the second such end of the same one starts from 0 (maxpack_logic::receive::exfat_arrival).
/// Forgotten once the file is put aside (FAILED), received or deleted.
static UNREAD: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(Vec::new());

fn unread_has(p: &Path, size: u64) -> bool {
    UNREAD.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(f, s)| same_path(f, p) && *s == size)
}

fn unread_add(p: &Path, size: u64) {
    let mut u = UNREAD.lock().unwrap_or_else(|e| e.into_inner());
    u.retain(|(f, _)| !same_path(f, p));
    u.push((p.to_path_buf(), size));
}

fn unread_forget(p: &Path) {
    UNREAD.lock().unwrap_or_else(|e| e.into_inner()).retain(|(f, _)| !same_path(f, p));
}
static SEQ: AtomicU64 = AtomicU64::new(0);
/// Mounts where a write failed with EFBIG in this run: FAT32 that the type check did not tell (start refuses it).
static FAT32_SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// To wake the scan loop once a `.p5z` is in place.
static STATE: OnceLock<Arc<State>> = OnceLock::new();
/// How long a PUT, a finish or a cancel waits for a PUT whose connection is going (its reads time out in 5 s).
const WRITER_WAIT_MS: u64 = 10_000;
/// The longest a cancel or a quit waits for the verify to stop.
const STOP_WAIT_MS: u64 = 3000;
const PIECE: usize = 1 << 20;

fn recv() -> MutexGuard<'static, Option<Recv>> {
    RECV.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn init(state: Arc<State>) {
    let _ = STATE.set(state);
}

/// RECV, with a receive that has been idle for IDLE_MS paused first (maxpack_logic::receive::idle): a PC that went
/// away never holds the other jobs for long, and its file stays for a send to go on with.
fn swept() -> MutexGuard<'static, Option<Recv>> {
    let mut g = recv();
    if let Some(r) = g.as_mut().filter(|r| logic::idle(r.stage, r.last_ms, crate::sys::uptime_ms())) {
        pause(r, PauseReason::Idle, None, &format!("nothing from the PC for {} min", logic::IDLE_MS / 60_000));
    }
    g
}

/// Pauses a receive: its file stays and it keeps its token while the payload runs (its status says `paused` with
/// `reason`, data and finish answer 409 `paused`), and a start of the same file goes on with it. `error`: what
/// stopped it, for the page (a full drive...); None for idle or Stop.
fn pause(r: &mut Recv, reason: PauseReason, error: Option<String>, why: &str) {
    (r.stage, r.error, r.ended_ms) = (Stage::Paused(reason), error, Some(crate::sys::uptime_ms()));
    (r.gen, r.paused_for) = (r.gen + 1, reason);
    log!("receive: {}: paused at {} of {} bytes ({why}); {} stays: a send of it again goes on where it was", r.name, r.have,
        r.size, r.partial.display());
}

/// The receive whose token is `id` (a paused one too; 404 `unknown_id` only for a token this run does not know);
/// the request counts as the PC being there.
fn by_id<'a>(g: &'a mut Option<Recv>, id: &str) -> Option<&'a mut Recv> {
    let r = g.as_mut().filter(|r| r.id == id)?;
    r.last_ms = crate::sys::uptime_ms();
    Some(r)
}

/// A receive is under way (receiving or verifying): every other job of the engine waits (src/jobs.rs).
pub fn active() -> bool {
    swept().as_ref().is_some_and(|r| r.stage.active())
}

/// A receive under way writes at or under `path` (a drive's mount): eject waits.
pub fn uses(path: &Path) -> bool {
    swept().as_ref().is_some_and(|r| r.stage.active() && r.partial.starts_with(path))
}

/// `n` random bytes: the system's /dev/urandom, else std's keyed SipHash (a secret per run) over a counter and
/// the clocks.
fn random(buf: &mut [u8]) {
    if File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)).is_ok() {
        return;
    }
    use std::hash::{BuildHasher, Hasher};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    for chunk in buf.chunks_mut(8) {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
        h.write_u64(crate::sys::uptime_ms());
        h.write_u64(crate::verify::now_secs());
        chunk.copy_from_slice(&h.finish().to_le_bytes()[..chunk.len()]);
    }
}

/// A new pairing code (maxpack_logic::receive::code_from: even over the million codes).
pub fn new_code() -> String {
    loop {
        let mut b = [0u8; 4];
        random(&mut b);
        if let Some(c) = logic::code_from(u32::from_le_bytes(b)) {
            return c;
        }
    }
}

/// The gate of every `/api/receive/*` route: the switch, then the lockout and the code (maxpack_logic::receive::gate).
/// A wrong code is logged with its address, never with what was sent.
/// A request whose query names the token of the receive under way passes the lock of every address (its own
/// address's lock still holds): a stranger's flood of wrong codes must not stall a send. Lockouts are logged once
/// each when they start, with the address only; single wrong codes are not logged.
pub fn gate(state: &State, head: &str, query: &str, peer: IpAddr) -> Result<(), Refusal> {
    let (on, code) = {
        let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        (s.receive_from_pc, s.receive_code.clone())
    };
    let presented = header(head, "x-maxpack-code");
    let key = logic::addr_key(peer);
    let carries_token = logic::query_param(query, "id")
        .is_some_and(|id| recv().as_ref().is_some_and(|r| r.id == id && r.stage.active()));
    let (r, events) = {
        let mut l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let l = l.get_or_insert_with(logic::Lockout::default);
        (logic::gate(on, l, &key, crate::sys::uptime_ms(), presented, &code, carries_token), l.take_events())
    };
    for e in events {
        match e {
            logic::LockEvent::Address(k) => log!("receive: {k} locked out for {} s after {} wrong pairing codes in a row",
                logic::LOCK_MS / 1000, logic::MAX_WRONG),
            logic::LockEvent::All { wrong, addresses } => log!("receive: {wrong} wrong pairing codes from {addresses} \
                address(es) within a minute: every address locked out for {} s (a send under way goes on)", logic::LOCK_MS / 1000),
        }
    }
    r
}

/// The scan roots and exclusions of the settings, as the scan takes them.
fn roots(state: &State) -> (Vec<String>, Vec<String>) {
    let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    let roots = if s.scan_paths.is_empty() { crate::storage::default_scan_roots() } else { s.scan_paths.clone() };
    (roots, s.exclude.clone())
}

/// A drive's homebrew can take the file: a folder, or not there yet (made at start); never a link or a file.
fn homebrew_ok(p: &Path) -> bool {
    match fs::symlink_metadata(p) {
        Ok(m) => m.is_dir(),
        Err(e) => e.kind() == ErrorKind::NotFound,
    }
}

/// The drives the PC may send to: each mounted drive whose homebrew the scan lists (DriveFacts::usable).
pub(crate) fn usable_drives(state: &State) -> Vec<(String, crate::storage::Drive)> {
    let (roots, exclude) = roots(state);
    crate::storage::drives().into_iter().filter_map(|d| {
        let id = logic::drive_id(&d.mount)?;
        let hb = format!("{}/homebrew", d.mount);
        (logic::scanned(&hb, &roots, &exclude) && homebrew_ok(Path::new(&hb))).then_some((id, d))
    }).collect()
}

/// GET /api/receive/drives.
pub fn drives(state: &State) -> Answer {
    let list: Vec<Value> = usable_drives(state).into_iter()
        .map(|(id, d)| json!({"id": id, "free": d.free, "total": d.total, "fs": d.fs}))
        .collect();
    ok(200, json!({"drives": list}))
}

/// What is at a `.maxpack-recv` path, as StartFacts::partial takes it: a file's length, u64::MAX for anything else.
fn partial_len(p: &Path) -> Option<u64> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_file() => Some(m.len()),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        _ => Some(u64::MAX),
    }
}

/// POST /api/receive/start, body `{"name","size","drive"}` (maxpack_logic::receive::start_gate).
pub fn start(state: &State, body: &[u8]) -> Answer {
    let req = match logic::parse_start(body) {
        Ok(r) => r,
        Err(r) => return r.into(),
    };
    // From the first look at the drive: a discard (which holds it too) never deletes the file between this start's
    // look at it and its use of it.
    let _gate = crate::jobs::gate();
    // A start that sets the file's length (maxpack_logic::receive::start_needs_writer) holds the writer, so a PUT of
    // before (stuck in a write when its receive paused) is never still writing into it. Tried without waiting first:
    // a resume of the receive under way and every refusal need none.
    let w = try_writer();
    if let Some(a) = start_once(state, &req, w.is_some()) {
        return a;
    }
    let Some(_w) = writer() else {
        log!("receive: {} to {}: a PUT of before is still writing into it: busy", req.name, req.drive);
        return Refusal::Busy(maxpack_logic::job::Busy::Receive).into();
    };
    start_once(state, &req, true).unwrap_or_else(|| Refusal::Busy(maxpack_logic::job::Busy::Receive).into())
}

/// WRITER when no one holds it now (a poisoned lock is taken), else None.
fn try_writer() -> Option<MutexGuard<'static, ()>> {
    match WRITER.try_lock() {
        Ok(w) => Some(w),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// start's checks and what follows them, under the jobs gate; `writer`: the caller holds WRITER. None (nothing done)
/// when the start would set the file's length without it.
fn start_once(state: &State, req: &logic::StartReq, writer: bool) -> Option<Answer> {
    let req = req.clone();
    let mount = logic::drive_mount(&req.drive);
    let drive = mount.as_ref().and_then(|m| usable_or_not(state, m));
    let homebrew = mount.as_ref().map(|m| PathBuf::from(m).join("homebrew"));
    // Paths are made of the name only once it is known to be plain (start_gate refuses it otherwise).
    let (dest, partial) = match (&homebrew, logic::valid_name(&req.name)) {
        // A package to install waits in its own folder, which the scan does not list: it must never be played as a game
        // by being mounted while the console installs it.
        (Some(h), true) => {
            let folder = if logic::kind_of(&req.name) == Some(RecvKind::Pkg) { h.join(crate::pkginstall::FOLDER) } else { h.clone() };
            (Some(folder.join(&req.name)), Some(h.join(format!("{}{}", req.name, logic::PARTIAL_SUFFIX))))
        }
        _ => (None, None),
    };
    let dest_exists = dest.as_ref().is_some_and(|d| !matches!(fs::symlink_metadata(d), Err(e) if e.kind() == ErrorKind::NotFound));
    let partial_len = partial.as_deref().and_then(partial_len);
    let failed_before = partial.as_deref().is_some_and(failed_has);
    let mut g = swept();
    let active = g.as_ref().map(|r| Active {
        state: r.stage, same: logic::same_file(&r.name, &r.drive, &req.name, &req.drive) && r.size == req.size, have: r.have,
    });
    // The switch again, under the gate: turning it off (set_on, which holds the gate) cannot race this start.
    if !state.settings.lock().unwrap_or_else(|e| e.into_inner()).receive_from_pc {
        return Some(Refusal::Off.into());
    }
    let busy = maxpack_logic::job::busy(!crate::installer::idle(), crate::verify::running(), false, crate::copy::active(), crate::saves::active());
    let facts = StartFacts { req: req.clone(), drive, dest_exists, partial: partial_len, failed_before, active, busy };
    let verdict = logic::start_gate(&facts);
    if verdict.as_ref().is_ok_and(|s| logic::start_needs_writer(*s) && !writer) {
        return None;
    }
    let have = match verdict {
        Ok(Start::Resume { have }) => {
            let id = g.as_mut().map(|r| {
                (r.last_ms, r.data_ms) = (crate::sys::uptime_ms(), crate::sys::uptime_ms());
                r.id.clone()
            }).unwrap_or_default();
            log!("receive: {} to {}: the PC goes on at {have} of {} bytes", req.name, req.drive, req.size);
            return Some(ok(200, json!({"id": id, "have": have})));
        }
        Ok(Start::Unpause { have }) => {
            let Some(r) = g.as_mut() else { return Some(Refusal::UnknownId.into()) };
            if let Err(e) = prepare(r.partial.parent().unwrap_or(Path::new("/")), &r.partial, have) {
                log!("receive: {}: {e}", r.partial.display());
                return Some(ok(500, json!({"error": "write", "detail": e.to_string()})));
            }
            log!("receive: {}: going on with its token at {have} of {} bytes (it was paused)", r.name, r.size);
            let now = crate::sys::uptime_ms();
            (r.stage, r.have, r.from, r.error, r.stop, r.verify) = (Stage::Receiving, have, have, None, None, None);
            (r.last_ms, r.data_ms, r.ended_ms, r.rate) = (now, now, None, Rate::default());
            // Its finish sends the SHA-256 again.
            (r.sha256, r.failed_check) = (None, None);
            return Some(ok(200, json!({"id": r.id, "have": have})));
        }
        Ok(Start::New { have }) => have,
        Err(r) => {
            log!("receive: {:?} ({} bytes) to {:?} refused: {}", req.name, req.size, req.drive, r.detail());
            if r == Refusal::Exists {
                // What is there, so that a PC whose receive was at its finish when the payload started again can
                // tell whether it is its own file: the size of a file, and the SHA-256 an image was sent with.
                drop(g);
                let dest = dest.as_deref();
                let size = dest.and_then(|d| fs::symlink_metadata(d).ok()).filter(|m| m.is_file()).map(|m| m.len());
                let sha = dest.filter(|_| size.is_some()).and_then(crate::verify::sent_sha);
                return Some(ok(409, logic::exists_json(size, sha.as_deref())));
            }
            return Some(r.into());
        }
    };
    let (Some(homebrew), Some(dest), Some(partial), Some(mount)) = (homebrew, dest, partial, mount) else {
        return Some(Refusal::NoDrive.into());
    };
    if let Err(e) = prepare(&homebrew, &partial, have) {
        log!("receive: {}: {e}", partial.display());
        return Some(ok(500, json!({"error": "write", "detail": e.to_string()})));
    }
    failed_forget(&partial);
    let mut t = [0u8; 16];
    random(&mut t);
    let id = logic::token(&t);
    let now = crate::sys::uptime_ms();
    log!("receive: {} ({} bytes) to {}: {}", req.name, req.size, partial.display(),
        if have > 0 { format!("resuming the file there at {have} bytes") } else { "from the start".into() });
    *g = Some(Recv {
        id: id.clone(), seq: SEQ.fetch_add(1, Ordering::Relaxed) + 1, name: req.name, drive: req.drive, mount, partial, dest,
        size: req.size, have, from: have, stage: Stage::Receiving, verify: None, error: None, sha256: None, failed_check: None,
        stop: None, started_ms: now, last_ms: now, data_ms: now, gen: 0, paused_for: PauseReason::Idle, ended_ms: None,
        rate: Rate::default(),
    });
    Some(ok(200, json!({"id": id, "have": have})))
}

/// The start's view of the drive at `mount`: None when it is not mounted.
fn usable_or_not(state: &State, mount: &str) -> Option<DriveFacts> {
    let d = crate::storage::drives().into_iter().find(|d| d.mount == mount)?;
    let usable = usable_drives(state).iter().any(|(_, u)| u.mount == mount);
    let seen = FAT32_SEEN.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|m| m == mount);
    Some(DriveFacts { free: d.free, fat32: logic::is_fat32(&d.fs) || seen, usable })
}

/// The homebrew folder made when missing, and the `.maxpack-recv` file there at `have` bytes (created, never
/// through a link).
fn prepare(homebrew: &Path, partial: &Path, have: u64) -> std::io::Result<()> {
    match fs::create_dir(homebrew) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let f = OpenOptions::new().write(true).create(true).custom_flags(libc::O_NOFOLLOW).mode(0o666).open(partial)?;
    // A longer file (another of the same name, or a failed one) starts over; a resumed one is as long as `have`.
    if f.metadata()?.len() != have {
        f.set_len(have)?;
    }
    f.sync_all()
}

/// The id and the offset of a query.
fn id_of(query: &str) -> Result<&str, Refusal> {
    logic::query_param(query, "id").filter(|i| logic::valid_token(i)).ok_or_else(|| Refusal::BadRequest("expected ?id=<token>".into()))
}

/// WRITER, waited for up to WRITER_WAIT_MS.
fn writer() -> Option<MutexGuard<'static, ()>> {
    let deadline = crate::sys::uptime_ms() + WRITER_WAIT_MS;
    loop {
        match WRITER.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if crate::sys::uptime_ms() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    }
}

/// Reads and drops what is left of a refused body, `len` bytes of it at most (maxpack_logic::receive::drain_len),
/// so the client reads the answer rather than a reset connection. Never with WRITER held.
fn drain(conn: &mut TcpStream, pre: usize, len: u64) {
    let mut left = len.saturating_sub(pre as u64);
    let mut buf = vec![0u8; 64 << 10];
    while left > 0 {
        let want = buf.len().min(left as usize);
        match conn.read(&mut buf[..want]) {
            Ok(0) | Err(_) => return,
            Ok(n) => left -= n as u64,
        }
    }
}

/// PUT /api/receive/data?id=<token>&offset=<n>: the body (Content-Length `len`, of which `pre` came with the head)
/// written at `offset` of the `.maxpack-recv` file and flushed before the answer. `Expect: 100-continue` is
/// answered once the request passes. A refused body is read and dropped first only up to MAX_DRAIN and never for
/// the gate's refusals (maxpack_logic::receive::drain_len), with WRITER let go. A write that fails pauses the
/// receive (its file stays): a full drive answers 507 with what is missing, a file FAT32 cannot grow 400 `fat32`.
pub fn put(state: &State, head: &str, query: &str, pre: &[u8], len: Option<u64>, conn: &mut TcpStream, peer: IpAddr) -> Answer {
    let expect = header(head, "expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue"));
    let refuse = |conn: &mut TcpStream, r: Refusal| -> Answer {
        let n = logic::drain_len(&r, len.unwrap_or(0), expect);
        if n > 0 {
            drain(conn, pre.len(), n);
        }
        r.into()
    };
    if let Err(r) = gate(state, head, query, peer) {
        return refuse(conn, r);
    }
    let Some(len) = len else { return Refusal::LengthRequired.into() };
    let (id, offset) = match (id_of(query), logic::query_param(query, "offset").and_then(logic::parse_offset)) {
        (Ok(id), Some(o)) => (id.to_string(), o),
        _ => return refuse(conn, Refusal::BadRequest("expected ?id=<token>&offset=<n>".into())),
    };
    let Some(w) = writer() else {
        let have = recv().as_ref().filter(|r| r.id == id).map_or(0, |r| r.have);
        return refuse(conn, Refusal::Offset(have));
    };
    let checked = {
        let mut g = swept();
        match by_id(&mut g, &id) {
            None => Err(Refusal::UnknownId),
            Some(r) => logic::data_check(r.stage, r.have, r.size, offset, len).map(|()| {
                r.data_ms = r.last_ms;
                (r.partial.clone(), r.mount.clone(), r.size, r.gen)
            }),
        }
    };
    let (path, mount, size, gen) = match checked {
        Ok(c) => c,
        Err(e) => {
            drop(w);
            return refuse(conn, e);
        }
    };
    if expect && conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
        return Refusal::BadRequest("the connection went".into()).into();
    }
    let f = match OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW).open(&path) {
        Ok(f) => f,
        Err(e) => {
            log!("receive: open {}: {e}", path.display());
            return paused_by(&id, gen, format!("open {}: {e}", path.display()), ok(500, json!({"error": "write", "detail": e.to_string()})));
        }
    };
    let mut buf = vec![0u8; PIECE];
    let mut written = 0u64;
    let mut pre = &pre[..pre.len().min(len as usize)];
    // (the answer, and the error that pauses the receive when there is one)
    let mut failure: Option<(Answer, Option<String>)> = None;
    while written < len {
        let n = if !pre.is_empty() {
            let n = pre.len().min(PIECE);
            buf[..n].copy_from_slice(&pre[..n]);
            pre = &pre[n..];
            n
        } else {
            let want = buf.len().min((len - written) as usize);
            match conn.read(&mut buf[..want]) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            }
        };
        // Rest mode: the piece waits for the wake (no write meanwhile). A connection that went in the meantime then
        // ends the PUT as any cut does: what was written stays, and the PC goes on from `have`.
        crate::rest::wait_awake();
        // Not a byte after a pause (or a cancel): checked before each piece, and again before it is counted.
        if let Err(r) = goes_on(&id, gen) {
            failure = Some((r.into(), None));
            break;
        }
        if let Err(e) = f.write_all_at(&buf[..n], offset + written) {
            log!("receive: write {} at {}: {e}", path.display(), offset + written);
            let at = offset + written;
            failure = Some(match e.raw_os_error() {
                Some(libc::ENOSPC) => {
                    let free = crate::storage::free(&mount).unwrap_or(0);
                    let missing = logic::missing(free, size, at).unwrap_or(1);
                    (Refusal::NoSpace { need: missing, have: at }.into(), Some(format!("the drive is full: {missing} more bytes needed")))
                }
                Some(libc::EFBIG) => {
                    FAT32_SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(mount.clone());
                    (Refusal::Fat32.into(), Some("the drive keeps no file of 4 GiB or more (FAT32)".into()))
                }
                _ => (ok(500, json!({"error": "write", "detail": e.to_string()})), Some(format!("write: {e}"))),
            });
            break;
        }
        written += n as u64;
        let mut g = recv();
        let Some(r) = g.as_mut().filter(|r| r.id == id) else {
            failure = Some((Refusal::UnknownId.into(), None));
            break;
        };
        // Paused, cancelled or stopped meanwhile: not counted (a cancel deletes the file once this lets WRITER go).
        if let Err(e) = logic::put_goes_on(r.stage, r.gen, gen, r.have, r.paused_for) {
            failure = Some((e.into(), None));
            break;
        }
        r.have = offset + written;
        r.last_ms = crate::sys::uptime_ms();
        r.data_ms = r.last_ms;
        r.rate.add(r.last_ms, r.have - r.from);
    }
    // What arrived is on the disk before the answer (or before the PC asks again after a cut).
    if let Err(e) = f.sync_data() {
        log!("receive: flush {}: {e}", path.display());
        return paused_by(&id, gen, format!("flush: {e}"), ok(500, json!({"error": "write", "detail": format!("flush: {e}")})));
    }
    match failure {
        Some((a, Some(why))) => return paused_by(&id, gen, why, a),
        Some((a, None)) => return a,
        None => {}
    }
    if written < len {
        // The connection was cut: the bytes that came stay, and the PC goes on from `have`.
        return Refusal::BadRequest(format!("the body ended after {written} of {len} bytes")).into();
    }
    // Paused after its last piece was counted: said, not 200 (the PC then goes on as for any pause).
    if let Err(e) = goes_on(&id, gen) {
        return e.into();
    }
    ok(200, json!({"have": offset + len}))
}

/// The receive `id` takes the next piece of a PUT checked in generation `gen` (maxpack_logic::receive::put_goes_on).
fn goes_on(id: &str, gen: u64) -> Result<(), Refusal> {
    match recv().as_ref().filter(|r| r.id == id) {
        None => Err(Refusal::UnknownId),
        Some(r) => logic::put_goes_on(r.stage, r.gen, gen, r.have, r.paused_for),
    }
}

/// The receive `id`, still in generation `gen`, paused by a failed write (`why`, shown on the page), answered with `a`.
fn paused_by(id: &str, gen: u64, why: String, a: Answer) -> Answer {
    if let Some(r) = recv().as_mut().filter(|r| r.id == id && r.stage == Stage::Receiving && r.gen == gen) {
        pause(r, PauseReason::WriteError, Some(why.clone()), &why);
    }
    a
}

fn status_of(r: &Recv) -> Value {
    logic::status_json(r.have, r.size, r.stage, r.verify.as_ref(), r.error.as_deref(), r.sha256.as_deref())
}

/// GET /api/receive/status?id=<token>.
pub fn status(query: &str) -> Answer {
    let id = match id_of(query) {
        Ok(i) => i,
        Err(r) => return r.into(),
    };
    match by_id(&mut swept(), id) {
        Some(r) => ok(200, status_of(r)),
        None => Refusal::UnknownId.into(),
    }
}

/// POST /api/receive/finish?id=<token>, body `{"sha256":"<64 lowercase hex>"}` (the contract's v4: required for an
/// image, optional for a `.p5z`): every byte there (finish_check), then the body (maxpack_logic::receive::
/// parse_finish), and the verify starts on its own thread: 202. A body refused leaves the receive as it is.
pub fn finish(query: &str, body: &[u8]) -> Answer {
    let id = match id_of(query) {
        Ok(i) => i.to_string(),
        Err(r) => return r.into(),
    };
    let Some(_w) = writer() else { return Refusal::State(Stage::Receiving).into() };
    let mut g = swept();
    let Some(r) = by_id(&mut g, &id) else { return Refusal::UnknownId.into() };
    // Start takes only .p5z and image (.exfat, .ffpkg, .ffpfs, .ffpfsc) names; anything else would be checked as a .p5z, as before the v4.
    let kind = logic::kind_of(&r.name).unwrap_or(RecvKind::P5z);
    if let Err(e) = logic::finish_check(r.stage, r.have, r.size) {
        // A finish taken already: this one's SHA-256 against it (another send of the same name and size shares the
        // receive), and the SHA-256 it verifies said (maxpack_logic::receive::finish_refused).
        let sent = logic::parse_finish(body, kind).ok().flatten();
        let (e, body) = logic::finish_refused(e, r.sha256.as_deref(), sent.as_deref());
        if e == Refusal::ShaMismatch {
            log!("receive: {}: a finish of another SHA-256 refused: it verifies another send's", r.name);
        }
        return ok(e.status(), body);
    }
    let sha = match logic::parse_finish(body, kind) {
        Ok(s) => s,
        Err(e) => {
            log!("receive: {}: finish refused: {}", r.name, e.detail());
            return e.into();
        }
    };
    if kind == RecvKind::P5z && sha.is_some() {
        log!("receive: {}: the PC sent a SHA-256; a .p5z is checked against its own index", r.name);
    } else {
        r.sha256 = sha;
    }
    r.stage = Stage::Verifying;
    r.verify = Some(VerifyProgress::default());
    r.rate = Rate::default();
    log!("receive: {}: every byte arrived ({} bytes, {} of them in this receive); verifying it", r.name, r.size, r.size - r.from);
    let body = status_of(r);
    drop(g);
    if let Err(e) = std::thread::Builder::new().name("receive-verify".into()).spawn(move || verify_received(&id)) {
        log!("receive: could not start the verify's thread: {e}");
        if let Some(r) = recv().as_mut() {
            (r.stage, r.error, r.ended_ms) = (Stage::Failed, Some(format!("could not start the verify: {e}")), Some(crate::sys::uptime_ms()));
        }
    }
    ok(202, body)
}

extern "C" fn on_verify(_ctx: *mut c_void, done: u64, total: u64) {
    if let Some(r) = recv().as_mut().filter(|r| r.stage == Stage::Verifying) {
        if let Some(v) = r.verify.as_mut() {
            (v.bytes, v.total) = (done, total);
        }
        r.rate.add(crate::sys::uptime_ms(), done);
    }
}

/// Asked before each piece of a check: in rest mode it waits there for the wake (a Stop or a Delete ends the wait).
extern "C" fn verify_stopped(_ctx: *mut c_void) -> std::ffi::c_int {
    let stop = || recv().as_ref().is_none_or(|r| r.stop.is_some());
    crate::rest::wait_awake_or(stop);
    std::ffi::c_int::from(stop())
}

/// Deletes a `.maxpack-recv` file (already gone is fine), and forgets that its check ended unreadable; Err: the OS
/// error, as the page shows it.
fn delete(partial: &Path) -> Result<(), String> {
    match fs::remove_file(partial) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.to_string()),
        _ => {
            unread_forget(partial);
            Ok(())
        }
    }
}

/// A flush of a folder that failed for a reason other than the drive not flushing folders at all (EINVAL, ENOTSUP,
/// EOPNOTSUPP): the rename may not be on the disk.
fn flush_failed(e: &std::io::Error) -> bool {
    !matches!(e.raw_os_error(), Some(c) if c == libc::EINVAL || c == libc::ENOTSUP || c == libc::EOPNOTSUPP)
}

/// What arrived and checked out, renamed to its name for the library's next pass: only onto nothing, then its folder
/// flushed, and the receive is done. false when it could not be: the receive failed, and its error and the log say why;
/// or, when the folder could not be flushed, the file is renamed back and the receive pauses as a write error (the
/// rename may not be on the disk: the PC sends it again as after any write error, and it is verified again).
fn settle(r: &mut Recv, partial: &Path, dest: &Path) -> bool {
    if let Some(dir) = dest.parent() {
        // only a package's folder is not there already
        if let Err(e) = fs::create_dir_all(dir) {
            log!("receive: {}: {e}", dir.display());
        }
    }
    // Renamed only onto nothing. ponytail: checked, then renamed; a file put there in between is replaced
    // (rename(2) has no no-replace flag here, and exFAT has no link(2) to do it with).
    if fs::symlink_metadata(dest).is_ok() {
        r.stage = Stage::Failed;
        r.error = Some(format!("{} appeared meanwhile: what arrived stays as {}", dest.display(), partial.display()));
        log!("receive: {}: {}", r.name, r.error.as_deref().unwrap_or(""));
        return false;
    }
    if let Err(e) = fs::rename(partial, dest) {
        r.stage = Stage::Failed;
        r.error = Some(format!("rename {} to {}: {e}", partial.display(), dest.display()));
        log!("receive: {}: {}", r.name, r.error.as_deref().unwrap_or(""));
        return false;
    }
    if let Some(dir) = dest.parent() {
        match File::open(dir).and_then(|d| d.sync_all()) {
            Err(e) if flush_failed(&e) => {
                let why = format!("flush {}: {e}", dir.display());
                match fs::rename(dest, partial) {
                    Ok(()) => pause(r, PauseReason::WriteError, Some(why.clone()), &why),
                    Err(back) => {
                        r.stage = Stage::Failed;
                        r.error = Some(format!("{why}; renaming it back to {}: {back}: it is {}, which the drive may not \
                            keep", partial.display(), dest.display()));
                        log!("receive: {}: {}", r.name, r.error.as_deref().unwrap_or(""));
                    }
                }
                return false;
            }
            Err(e) => log!("receive: fsync {}: {e} (this drive does not flush a folder)", dir.display()),
            Ok(()) => {}
        }
    }
    r.stage = Stage::Done;
    true
}

/// The verify's thread: the file flushed, then checked by its kind (a `.p5z` by the engine's quick verify, an
/// image by `exfat_received`), then the rename (OK) or the failure.
fn verify_received(id: &str) {
    let Some((partial, dest, name, t0)) = recv().as_ref().filter(|r| r.id == id).map(|r| (r.partial.clone(), r.dest.clone(), r.name.clone(), r.started_ms))
    else { return };
    crate::rest::wait_awake();
    // On the disk before it is read back, and before it gets its name, flushed through a handle open for writing (as
    // prepare's, never through a link): a flush that fails pauses it as a write error (as a PUT's does), so the PC
    // sends it again and it is never verified or named as it may not be on the disk.
    let flushed = OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW).open(&partial).and_then(|f| f.sync_all());
    if let Err(e) = flushed {
        log!("receive: fsync {}: {e}", partial.display());
        let mut g = recv();
        let Some(r) = g.as_mut().filter(|r| r.id == id && r.stage == Stage::Verifying) else { return };
        if r.stop.is_some() {
            stopped(r, &partial);
        } else {
            let why = format!("flush: {e}");
            pause(r, PauseReason::WriteError, Some(why.clone()), &why);
        }
        return;
    }
    let before = fs::metadata(&partial).ok();
    if logic::kind_of(&name).and_then(RecvKind::image).is_some() {
        exfat_received(id, &partial, &dest, &name, t0, before);
        return;
    }
    if logic::kind_of(&name) == Some(RecvKind::Pkg) {
        pkg_received(id, &partial, &dest, &name, t0);
        return;
    }
    let outcome = crate::verify::engine_quick(&partial, on_verify, verify_stopped, std::ptr::null_mut());
    // Only the quick verify of an .exfat says "no maxpack.sums"; were the .p5z one to, it is an error, never a stop.
    let outcome = outcome.and_then(|o| match o {
        QuickOutcome::NotMaxpack => Err("not a .p5z".to_string()),
        o => Ok(o),
    });
    // The rename (or a cancel's delete) waits for the wake too.
    crate::rest::wait_awake();
    let mut g = recv();
    let Some(r) = g.as_mut().filter(|r| r.id == id) else { return };
    let now = crate::sys::uptime_ms();
    r.ended_ms = Some(now);
    let secs = (now - t0) / 1000;
    match outcome {
        Ok(QuickOutcome::Checked(q)) if q.ok && q.nbad == 0 && r.stop.is_none() => {
            r.verify = Some(logic::verify_progress(&q));
            if !settle(r, &partial, &dest) {
                return;
            }
            log!("receive: {name}: checks out ({} volumes and {} files, {} MB read) in {secs} s in all: now {}", q.volumes,
                q.files, q.bytes / 1_000_000, dest.display());
            drop(g);
            // The sheet shows it as verified quickly, as a "Verify quickly" there would.
            if let Some(m) = before {
                use std::os::unix::fs::MetadataExt;
                crate::verify::remember(&dest, maxpack_logic::verify::quick_record(&q, m.len(), m.mtime(), crate::verify::now_secs()));
            }
            if let Some(s) = STATE.get() {
                s.wake();
            }
        }
        Ok(QuickOutcome::Checked(q)) if r.stop.is_none() => {
            r.verify = Some(logic::verify_progress(&q));
            r.stage = Stage::Failed;
            r.error = Some(logic::failed_text(&q));
            FAILED.lock().unwrap_or_else(|e| e.into_inner()).push(partial.clone());
            log!("receive: {name}: damaged: {}; it stays as {}", r.error.as_deref().unwrap_or(""), partial.display());
        }
        Ok(QuickOutcome::Error(why)) | Err(why) if r.stop.is_none() => {
            r.stage = Stage::Failed;
            r.error = Some(why);
            FAILED.lock().unwrap_or_else(|e| e.into_inner()).push(partial.clone());
            log!("receive: {name}: could not be verified: {}; it stays as {}", r.error.as_deref().unwrap_or(""), partial.display());
        }
        _ => stopped(r, &partial),
    }
}

/// A verify that stopped: Delete removes what arrived; Stop or a quit keeps it (paused: a send again verifies it again).
fn stopped(r: &mut Recv, partial: &Path) {
    if r.stop == Some(true) {
        r.stage = Stage::Cancelled;
        r.error = delete(partial).err();
        match &r.error {
            None => log!("receive: {}: cancelled while verifying; deleted {}", r.name, partial.display()),
            Some(e) => log!("receive: {}: cancelled while verifying, but delete {}: {e}: it stays", r.name, partial.display()),
        }
    } else {
        pause(r, PauseReason::Stopped, None, "stopped while verifying");
    }
}

/// The check of a package that arrived: its length and the SHA-256 of the whole file, read back with the engine's SHA,
/// against the one the PC sent with the finish. Nothing else is read of it (the console's installer reads the package;
/// MaxPack never opens it). A mismatch fails the receive and the file stays as `<name>.maxpack-recv`; the next start of it
/// begins from 0 (FAILED).
fn pkg_received(id: &str, partial: &Path, dest: &Path, name: &str, t0: u64) {
    let Some((size, sent)) = recv().as_ref().filter(|r| r.id == id).map(|r| (r.size, r.sha256.clone())) else { return };
    let Some(sent) = sent else { return };
    let hashed = if fs::metadata(partial).ok().map(|m| m.len()) == Some(size) {
        crate::verify::engine_sha256(partial, size, on_verify, verify_stopped, std::ptr::null_mut())
    } else {
        Err(format!("the file on the console is not {size} bytes long"))
    };
    crate::rest::wait_awake();
    let mut g = recv();
    let Some(r) = g.as_mut().filter(|r| r.id == id) else { return };
    let now = crate::sys::uptime_ms();
    r.ended_ms = Some(now);
    match hashed {
        Ok(Hashed::Sha256(found)) if r.stop.is_none() => match logic::sha_verdict(name, size, &sent, &found) {
            Ok(verify) => {
                r.verify = Some(verify);
                if !settle(r, partial, dest) {
                    return;
                }
                log!("receive: {name}: checks out (the whole file's SHA-256 is the PC's) in {} s in all: now {}", (now - t0) / 1000, dest.display());
            }
            Err((verify, error)) => {
                r.verify = Some(verify);
                (r.stage, r.error) = (Stage::Failed, Some(error));
                FAILED.lock().unwrap_or_else(|e| e.into_inner()).push(partial.to_path_buf());
                log!("receive: {name}: damaged: {}; it stays as {}", r.error.as_deref().unwrap_or(""), partial.display());
            }
        },
        Err(why) if r.stop.is_none() => {
            r.stage = Stage::Failed;
            r.error = Some(why);
            FAILED.lock().unwrap_or_else(|e| e.into_inner()).push(partial.to_path_buf());
            log!("receive: {name}: could not be read back: {}; it stays as {}", r.error.as_deref().unwrap_or(""), partial.display());
        }
        _ => stopped(r, partial),
    }
}

/// The check of an image that arrived (Rulings R10 and R11; its outcomes are
/// maxpack_logic::receive::exfat_arrival's), once it is on the disk: its length, then the SHA-256 of the whole file,
/// read back with the engine's SHA (it must be exactly the receive's size), against the one the PC sent with the
/// finish; then the game in it, read now with the engine's reader of the file's kind (and, for an `.ffpfsc`, of the image inside it) (src/image.rs
/// `read_game`: the rule the scan plays it by). An OS read error is tried once more (EXFAT_READS), and so is the
/// engine's refusal, which is believed when it comes back the same. What does not match fails the receive and says
/// what (`failed_check` for the page): the file stays as `<name>.maxpack-recv`, and the next start of it begins from 0
/// (FAILED). One that still could not be read is not put aside: a send of it again goes on from what arrived, and the
/// console only hashes it again; but the second such end of the same file in this run (UNREAD) is put aside, so that
/// the next send writes it whole again.
fn exfat_received(id: &str, partial: &Path, dest: &Path, name: &str, t0: u64, before: Option<fs::Metadata>) {
    let Some((size, sent)) = recv().as_ref().filter(|r| r.id == id).map(|r| (r.size, r.sha256.clone())) else { return };
    let stop = || verify_stopped(std::ptr::null_mut()) != 0;
    let len_now = || fs::metadata(partial).ok().map(|m| m.len());
    let mut found = ExfatFound { sent, unread_before: unread_has(partial, size), ..ExfatFound::default() };
    // Both reads without RECV held. A file of another length than the receive's is a fault of the transfer: not hashed.
    let hash_it = || {
        let hashed = logic::read_tries(|prev: Option<&Result<Hashed, String>>| {
            if let Some(Err(why)) = prev {
                log!("receive: {name}: could not read it back ({why}): reading it again");
            }
            crate::verify::engine_sha256(partial, size, on_verify, verify_stopped, std::ptr::null_mut())
        }, |h| h.is_err() && logic::wrong_length(len_now(), size).is_none(), stop);
        match hashed {
            Ok(Hashed::Sha256(s)) => Some(Readback::Sha256(s)),
            Ok(Hashed::Cancelled) => None,
            Err(why) => Some(logic::readback(Err(why), len_now(), size)),
        }
    };
    if found.sent.is_some() {
        found.hash = match logic::wrong_length(before.as_ref().map(|m| m.len()), size) {
            Some(n) => Some(Readback::Length(n)),
            None => hash_it(),
        };
        // Not the PC's: once more before it is put aside, so that a read-back fault does not cost the transfer.
        found.stop = stop();
        if logic::exfat_arrival(name, size, &found) == Arrival::HashAgain {
            log!("receive: {name}: the SHA-256 read back is not the PC's: reading it back once more");
            found.rehash = hash_it();
            if found.rehash.is_none() {
                found.hash = None;
            }
        }
    }
    found.stop = stop();
    if logic::exfat_arrival(name, size, &found) == Arrival::ReadGame {
        found.game = Some(logic::read_tries(|prev: Option<&Result<String, NoGame>>| {
            if let Some(Err(NoGame::Engine(why) | NoGame::Unreadable(why))) = prev {
                log!("receive: {name}: could not read the game in it ({why}): reading it again");
            }
            logic::believed(prev, crate::image::read_game(partial))
        }, |g| matches!(g, Err(NoGame::Engine(_) | NoGame::Unreadable(_))), stop));
    }
    crate::rest::wait_awake();
    let mut g = recv();
    let Some(r) = g.as_mut().filter(|r| r.id == id) else { return };
    let now = crate::sys::uptime_ms();
    r.ended_ms = Some(now);
    let secs = (now - t0) / 1000;
    found.stop = r.stop.is_some();
    match logic::exfat_arrival(name, size, &found) {
        Arrival::ChecksOut { tid, verify } => {
            r.verify = Some(verify);
            if !settle(r, partial, dest) {
                return;
            }
            unread_forget(partial);
            log!("receive: {name}: checks out (the whole file's SHA-256 is the PC's, {} MB hashed {}; a game of {tid} inside) in \
                {secs} s in all: now {}", size / 1_000_000, crate::verify::sha_how(), dest.display());
            drop(g);
            // The sheet shows it as checked by its whole SHA-256, which stays with the file (Ruling R12).
            if let (Some(m), Some(sent)) = (before, &found.sent) {
                use std::os::unix::fs::MetadataExt;
                crate::verify::remember(dest, maxpack_logic::verify::sha_record(sent, true, name, m.len(), m.mtime(),
                    crate::verify::now_secs()));
            }
            if let Some(s) = STATE.get() {
                s.wake();
            }
        }
        // A mismatch names the one file, with what was sent and what was found; not a game says why; not read now says
        // so and keeps what was read of it in the status, and is remembered until the second time.
        Arrival::Failed { verify, error, failed_check, from_zero, unread, log: line } => {
            if verify.is_some() {
                r.verify = verify;
            }
            (r.stage, r.error, r.failed_check) = (Stage::Failed, Some(error), failed_check);
            if from_zero {
                FAILED.lock().unwrap_or_else(|e| e.into_inner()).push(partial.to_path_buf());
                unread_forget(partial);
            } else if unread {
                unread_add(partial, size);
            }
            log!("receive: {name}: {line}; it stays as {}", partial.display());
        }
        // ReadGame and HashAgain do not come here (the game was read once the SHA-256 was the PC's; a mismatch was read twice): as a stop, at worst a pause.
        Arrival::Stopped | Arrival::ReadGame | Arrival::HashAgain => stopped(r, partial),
    }
}

/// POST /api/receive/cancel?id=<token> (the PC) and POST /api/pairing/cancel (the page's "Delete what arrived", `id`
/// None: the receive of this run, a paused or failed one too): the file deleted, state `cancelled`
/// (maxpack_logic::receive::cancel_check: never a receive that is done). Only that receive's file: the receive is
/// told by its `seq`, so a start that comes while the cancel waits for a PUT to end keeps its file.
pub fn cancel(id: Option<&str>) -> Answer {
    let (stage, seq) = {
        let mut g = swept();
        let found = match id {
            Some(i) => by_id(&mut g, i),
            None => g.as_mut(),
        };
        let Some(r) = found else { return Refusal::UnknownId.into() };
        if let Err(e) = logic::cancel_check(r.stage) {
            return e.into();
        }
        let stage = match r.stage {
            Stage::Receiving | Stage::Failed | Stage::Paused(_) => {
                // A PUT under way stops at its next piece (it sees the stage); the file goes below, once it has.
                (r.stage, r.ended_ms) = (Stage::Cancelled, Some(crate::sys::uptime_ms()));
                Stage::Receiving
            }
            Stage::Verifying => {
                r.stop = Some(true);
                Stage::Verifying
            }
            s => s,
        };
        (stage, r.seq)
    };
    match stage {
        Stage::Receiving => {
            let _w = writer();
            let mut g = recv();
            let Some(r) = g.as_mut().filter(|r| r.seq == seq) else {
                // Another receive started meanwhile (of the same file, from the PC): its file is not touched.
                log!("receive: a cancel found another receive in place: its file stays");
                return ok(200, json!({"state": Stage::Cancelled.name()}));
            };
            failed_forget(&r.partial);
            // A cancelled receive's error says only why what arrived is still there (the page shows it).
            r.error = delete(&r.partial).err();
            match &r.error {
                None => log!("receive: {}: cancelled at {} of {} bytes; deleted {}", r.name, r.have, r.size, r.partial.display()),
                Some(e) => log!("receive: {}: cancelled at {} of {} bytes, but delete {}: {e}: it stays", r.name, r.have, r.size,
                    r.partial.display()),
            }
            ok(200, status_of(r))
        }
        Stage::Verifying => {
            wait_verify(seq);
            match recv().as_ref().filter(|r| r.seq == seq) {
                Some(r) => ok(200, status_of(r)),
                None => Refusal::UnknownId.into(),
            }
        }
        _ => match recv().as_ref().filter(|r| r.seq == seq) {
            Some(r) => ok(200, status_of(r)),
            None => Refusal::UnknownId.into(),
        },
    }
}

/// POST /api/receive/discard, body `{"name","drive"}` (the contract's v3; maxpack_logic::receive::discard_gate): the
/// PC's "Delete what arrived" without a start, so it works on a full drive too. Deletes
/// `<drive>/homebrew/<name>.maxpack-recv` when a file is there (never anything else), and a receive of it that is
/// paused, failed or cancelled ends (its token is forgotten); one receiving with no data request in flight and none
/// for DISCARD_QUIET_MS pauses first and ends the same way, else 409 `busy` with `retry_after`; one verifying is 409
/// `busy`. The name is compared without regard to ASCII case (v3.1). One log line per discard; the code is never
/// logged.
pub fn discard(state: &State, body: &[u8]) -> Answer {
    let req = match logic::parse_discard(body) {
        Ok(r) => r,
        Err(r) => {
            log!("receive: a discard from the PC refused: {}", r.detail());
            return r.into();
        }
    };
    // As a start: neither looks at the file while the other changes it.
    let _gate = crate::jobs::gate();
    let mount = logic::drive_mount(&req.drive);
    let usable = mount.as_ref().is_some_and(|m| usable_drives(state).iter().any(|(_, d)| &d.mount == m));
    // A path is made of the name only once it is known to be plain (discard_gate refuses it otherwise).
    let partial = match (&mount, logic::valid_name(&req.name)) {
        (Some(m), true) => Some(PathBuf::from(m).join("homebrew").join(format!("{}{}", req.name, logic::PARTIAL_SUFFIX))),
        _ => None,
    };
    let mut g = swept();
    // The same file in any ASCII case (exFAT and FAT32 ignore it): that receive's own path is the one looked at.
    let same = g.as_ref().is_some_and(|r| logic::same_file(&r.name, &r.drive, &req.name, &req.drive));
    let partial = match g.as_ref().filter(|r| same && r.stage != Stage::Done) {
        Some(r) if partial.is_some() => Some(r.partial.clone()),
        _ => partial,
    };
    // A data request in flight holds the writer; held from here, none starts until this discard is done (they wait
    // for it, then find the receive gone).
    let writer = try_writer();
    let now = crate::sys::uptime_ms();
    let active = g.as_ref().map(|r| Active { state: r.stage, same, have: r.have });
    let quiet_ms = g.as_ref().filter(|_| same).map_or(u64::MAX, |r| now.saturating_sub(r.data_ms));
    let facts = logic::DiscardFacts {
        req: req.clone(), usable, partial: partial.as_deref().and_then(partial_len), active, writing: same && writer.is_none(), quiet_ms,
    };
    let (d, partial) = match (logic::discard_gate(&facts), partial) {
        (Ok(d), Some(p)) => (d, p),
        (Err(r), _) => {
            log!("receive: discard of {:?} on {:?} from the PC refused: {}", req.name, req.drive, r.detail());
            return r.into();
        }
        (Ok(_), None) => return Refusal::NoDrive.into(),
    };
    // Receiving with no data for DISCARD_QUIET_MS (a PC that went without saying so): paused first, as idle, then
    // deleted as a paused one (said in this discard's one log line).
    if d.paused_first {
        if let Some(r) = g.as_mut() {
            (r.stage, r.ended_ms, r.gen, r.paused_for) = (Stage::Paused(PauseReason::Idle), Some(now), r.gen + 1, PauseReason::Idle);
        }
    }
    // A file that went meanwhile was not deleted by this discard: nothing of it was there.
    let bytes = match d.bytes.map(|_| fs::remove_file(&partial)) {
        Some(Err(e)) if e.kind() != ErrorKind::NotFound => {
            log!("receive: discard of {} from the PC: delete {}: {e}; it stays", req.name, partial.display());
            return Refusal::DeleteFailed(e.to_string()).into();
        }
        Some(Ok(())) => d.bytes,
        _ => None,
    };
    if d.forget {
        *g = None;
    }
    drop(g);
    drop(writer);
    failed_forget(&partial);
    unread_forget(&partial);
    *LEFT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let ended = match (d.paused_first, d.forget) {
        (true, _) => format!("; this run's receive of it, with nothing from the PC for {} s, was paused and ended", quiet_ms / 1000),
        (false, true) => "; this run's receive of it ended".into(),
        _ => String::new(),
    };
    match bytes {
        Some(n) => log!("receive: discard of {} from the PC: deleted {} ({n} bytes){ended}", req.name, partial.display()),
        None => log!("receive: discard of {} from the PC: nothing of it at {}{ended}", req.name, partial.display()),
    }
    ok(200, logic::discard_json(bytes))
}

/// POST /api/receive/leave?id=<token> (the contract's v3.1): the PC stopped the send and kept what arrived (its Cancel,
/// its window closed, Ctrl+C). A receive that is receiving pauses with reason `left` (as idle: its file and token stay,
/// a start of the same file goes on, data and finish answer 409 `paused`), so the other jobs and a discard need not wait
/// for the idle pause; any other is left as it is. 200 `{"have":N}`; a token this run does not know 404 `unknown_id`.
pub fn leave(query: &str) -> Answer {
    let id = match id_of(query) {
        Ok(i) => i,
        Err(r) => return r.into(),
    };
    let mut g = swept();
    let Some(r) = by_id(&mut g, id) else { return Refusal::UnknownId.into() };
    if logic::leave_pauses(r.stage) {
        pause(r, PauseReason::Left, None, "the PC stopped the send and kept what arrived");
    }
    ok(200, json!({"have": r.have}))
}

/// Waits (up to STOP_WAIT_MS) for receive `seq`'s verify to stop.
fn wait_verify(seq: u64) {
    let deadline = crate::sys::uptime_ms() + STOP_WAIT_MS;
    while recv().as_ref().is_some_and(|r| r.seq == seq && r.stage == Stage::Verifying) && crate::sys::uptime_ms() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// POST /api/pairing/stop, the page's "Stop (keep what arrived)": the receive under way pauses (a verify under way
/// stops first); its file stays and a send of it again goes on where it was (maxpack_logic::receive::stop_check).
pub fn stop_receive() -> Answer {
    let seq = {
        let mut g = swept();
        let Some(r) = g.as_mut() else { return Refusal::UnknownId.into() };
        if let Err(e) = logic::stop_check(r.stage) {
            return e.into();
        }
        if r.stage == Stage::Verifying {
            r.stop = Some(false);
        } else {
            pause(r, PauseReason::Stopped, None, "stopped from the page");
        }
        r.seq
    };
    wait_verify(seq);
    match recv().as_ref().filter(|r| r.seq == seq) {
        Some(r) => ok(200, status_of(r)),
        None => Refusal::UnknownId.into(),
    }
}

/// Before the payload quits: a verify under way stops and keeps the file (a start after the next one resumes it,
/// whole, and verifies it again); a PUT under way ends with the process, and its bytes stay.
pub fn stop() {
    let seq = {
        let mut g = recv();
        match g.as_mut() {
            Some(r) if r.stage == Stage::Verifying && r.stop.is_none() => {
                r.stop = Some(false);
                r.seq
            }
            _ => return,
        }
    };
    wait_verify(seq);
}

/// `/api/state` `receive`: the receive of this run for the page (never its token), or null.
pub fn json() -> Value {
    let g = swept();
    let Some(r) = g.as_ref() else { return Value::Null };
    let now = crate::sys::uptime_ms();
    let verify = r.verify.as_ref().map(|v| json!({
        "bytes": v.bytes, "total": v.total, "nbad": v.nbad,
        "bad": v.bad.iter().map(|b| json!({"what": b.kind, "name": b.name, "why": b.why})).collect::<Vec<_>>(),
    }));
    json!({
        "seq": r.seq,
        "state": r.stage.name(),
        "reason": match r.stage {
            Stage::Paused(reason) => Some(reason.name()),
            _ => None,
        },
        "name": r.name,
        "drive": r.mount,
        "path": r.partial.to_string_lossy(),
        "dest": r.dest.to_string_lossy(),
        "size": r.size,
        "have": r.have,
        "from": r.from,
        "mbps": if r.stage.active() { r.rate.mbps(10_000) } else { None },
        "cancelling": r.stop == Some(true) && r.stage == Stage::Verifying,
        "verify": verify,
        // What stopped it (paused), what failed (failed), or why what arrived is still there (cancelled: the delete
        // failed); null for a cancel that deleted it.
        "error": r.error,
        // Which check of an image failed (failed): "sha256" or "image"; null otherwise. The PC's
        // status has no such key.
        "failed_check": if r.stage == Stage::Failed { r.failed_check } else { None },
        "elapsed_ms": r.ended_ms.unwrap_or(now).saturating_sub(r.started_ms),
    })
}

/// The `.maxpack-recv` files sends left in the homebrew of each drive the PC may send to (a paused, damaged or
/// abandoned receive; maxpack_logic::receive::leftover_name), but the one a receive under way writes: (path, size).
fn scan_leftovers(state: &State) -> Vec<(String, u64)> {
    let under_way = recv().as_ref().filter(|r| r.stage.active()).map(|r| r.partial.clone());
    let under_way_is = |p: &Path| under_way.as_deref().is_some_and(|u| same_path(u, p));
    let mut out = Vec::new();
    for (_, d) in usable_drives(state) {
        let hb = PathBuf::from(&d.mount).join("homebrew");
        let Ok(entries) = fs::read_dir(&hb) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if logic::leftover_name(&name).is_none() {
                continue;
            }
            let path = hb.join(&name);
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() && !under_way_is(&path) => out.push((path.to_string_lossy().into_owned(), m.len())),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// The leftovers as /api/state lists them, read again at most every 10 s (a folder listing per drive).
static LEFT: Mutex<Option<(u64, Vec<(String, u64)>)>> = Mutex::new(None);

/// `/api/state` `receive_left`: `[{path, name, size}]`.
pub fn leftovers_json(state: &State) -> Value {
    let now = crate::sys::uptime_ms();
    let mut g = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_none_or(|(at, _)| now.saturating_sub(*at) >= 10_000) {
        *g = Some((now, scan_leftovers(state)));
    }
    let list = g.as_ref().map(|(_, l)| l.as_slice()).unwrap_or(&[]);
    Value::Array(list.iter().map(|(p, size)| {
        let name = Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        json!({"path": p, "name": logic::leftover_name(&name).unwrap_or(&name), "size": size})
    }).collect())
}

/// POST /api/pairing/left, body: a leftover's path as the page showed it: deleted when the list has it now and no
/// receive under way writes it (maxpack_logic::receive::may_delete_leftover); the receive of this run that left
/// it (paused or failed) becomes cancelled. 204, else 404.
pub fn delete_leftover(state: &State, body: &[u8]) -> Result<(), (u16, String)> {
    // As a start and a discard: a start never looks at the file while this deletes it (it would resume a hole).
    let _gate = crate::jobs::gate();
    let path = String::from_utf8_lossy(body).into_owned();
    let listed: Vec<String> = scan_leftovers(state).into_iter().map(|(p, _)| p).collect();
    let mut g = recv();
    let under_way = g.as_ref().filter(|r| r.stage.active()).map(|r| r.partial.to_string_lossy().into_owned());
    if !logic::may_delete_leftover(&path, &listed, under_way.as_deref()) {
        return Err((404, "not a file a send left".into()));
    }
    if let Err(e) = delete(Path::new(&path)) {
        let e = format!("delete {path}: {e}");
        log!("receive: {e}");
        return Err((500, e));
    }
    if let Some(r) = g.as_mut().filter(|r| same_path(&r.partial, Path::new(&path))) {
        // Deleted: no error left to show (a pause's or a failed verify's no longer holds).
        (r.stage, r.error, r.ended_ms) = (Stage::Cancelled, None, r.ended_ms.or(Some(crate::sys::uptime_ms())));
    }
    drop(g);
    failed_forget(Path::new(&path));
    *LEFT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    log!("receive: deleted {path}, left by an earlier send");
    Ok(())
}

/// POST /api/pairing, body `on` or `off`: the switch, saved in config.toml; turned on with no code, a code is made.
/// Off is refused while a receive is under way (cancel it first).
pub fn set_on(state: &State, on: bool) -> Result<(), (u16, String)> {
    // Held across the check and the save: a start (which looks at the switch again under it) cannot slip in.
    let _gate = crate::jobs::gate();
    if !on && active() {
        return Err((409, "a game is arriving from the PC: stop it first".into()));
    }
    let mut cur = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    // From the file, not state.settings: a scan pass may have put an older copy there.
    let mut s = crate::config::load();
    s.receive_from_pc = on;
    if on && !logic::valid_code(&s.receive_code) {
        s.receive_code = new_code();
    }
    if let Err(e) = crate::config::save(&s) {
        log!("receive: save {}: {e}", crate::config::CONFIG_PATH);
        return Err((500, e.to_string()));
    }
    log!("receive: games from the PC {}", if on { "accepted (with the pairing code)" } else { "refused" });
    *cur = s;
    Ok(())
}

/// POST /api/pairing/new: a new code; the old one stops working at once.
pub fn renew(state: &State) -> Result<(), (u16, String)> {
    let mut cur = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    let mut s = crate::config::load();
    s.receive_code = new_code();
    if let Err(e) = crate::config::save(&s) {
        log!("receive: save {}: {e}", crate::config::CONFIG_PATH);
        return Err((500, e.to_string()));
    }
    log!("receive: a new pairing code was made");
    *cur = s;
    Ok(())
}
