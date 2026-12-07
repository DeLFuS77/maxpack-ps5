//! Save backups (DESIGN.md "Saves"): `GET /api/saves` lists each user's PS5 saves (savedata.db's rows and the images
//! on disk), `POST /api/saves/backup` writes one as a `.mpsave` (a stored zip, maxpack_logic::saves) to the console or
//! to a USB/extended drive, `GET /api/saves/file` gives a finished one back, `/api/saves/cancel` stops the one at work.
//! The user's savedata folders are only read: an "encrypted" (exact) backup is the image as it is; a "decrypted"
//! (open) one mounts a COPY of the image (ps5/saves.c) and packs the files inside. One backup at a time, never beside
//! another job of the engine (src/jobs.rs).
use crate::web::State;
use maxpack_logic::saves::{self as logic, zip::ZipWriter, DbRow, FileMeta, Image, Kind, Manifest};
use maxpack_logic::sha256::{self, Sha256};
use serde_json::{json, Value};
use std::ffi::{c_char, c_int, CString};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

extern "C" {
    fn mp_saves_mount(img: *const c_char, mnt: *const c_char) -> c_int;
    fn mp_saves_umount(mnt: *const c_char) -> c_int;
    fn mp_saves_db_rows(db_copy: *const c_char, out: *mut c_char, cap: usize) -> c_int;
}

/// Where backups go on the internal drive; `<mount>/maxpack-saves` on the others.
const HOME: &str = "/data/maxpack/saves";
/// Copies of images and of savedata.db while a backup or a list works (emptied at start and after each use): the
/// list's in `list/`, the backup's in `job/`, so a list never waits for a backup.
const WORK: &str = "/data/maxpack/saves/.work";
const WORK_LIST: &str = "/data/maxpack/saves/.work/list";
const WORK_JOB: &str = "/data/maxpack/saves/.work/job";
/// Kept free on /data besides the image copy (the system writes saves there too).
const DATA_MARGIN: u64 = 256 << 20;
/// Where an image copy is mounted for an open backup.
const MNT: &str = "/mnt/pfs/maxpack_saves";
const CHUNK: usize = 1 << 20;

struct Cur {
    title_id: String,
    dir: String,
    kind: Kind,
    drive: String,
    /// "copy_image", "mount", "pack".
    stage: &'static str,
    done: u64,
    total: u64,
    cancel: bool,
}

#[derive(Default)]
struct Saver {
    cur: Option<Cur>,
    last: Option<Value>,
    seq: u64,
}

static SAVER: Mutex<Option<Saver>> = Mutex::new(None);
static QUIT: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Arc<State>> = OnceLock::new();
/// One list at a time in WORK_LIST (a backup has WORK_JOB to itself: one backup at a time).
static LIST_LOCK: Mutex<()> = Mutex::new(());

fn saver() -> MutexGuard<'static, Option<Saver>> {
    SAVER.lock().unwrap_or_else(|e| e.into_inner())
}

fn with<T>(f: impl FnOnce(&mut Saver) -> T) -> T {
    let mut g = saver();
    f(g.get_or_insert_with(Saver::default))
}

fn cstr(p: &str) -> CString {
    CString::new(p).unwrap_or_default()
}

/// At start: what a crash or a power loss left goes (the mount, the work copies, unfinished `.part` backups).
pub fn init(state: Arc<State>) {
    let _ = STATE.set(state);
    let r = unsafe { mp_saves_umount(cstr(MNT).as_ptr()) };
    if r == 0 {
        log!("saves: took down a mount left at {MNT}");
    }
    let _ = fs::remove_dir_all(WORK);
    for (_, dir) in drives() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".mpsave.part") && e.file_type().is_ok_and(|t| t.is_file()) {
                match fs::remove_file(e.path()) {
                    Ok(()) => log!("saves: deleted {} (a backup cut short)", e.path().display()),
                    Err(err) => log!("saves: delete {}: {err}", e.path().display()),
                }
            }
        }
    }
}

/// A backup is under way: no other job of the engine starts (src/jobs.rs).
pub fn active() -> bool {
    with(|s| s.cur.is_some())
}

/// A backup writes to the drive mounted at `mount` (eject refuses it).
pub fn uses(mount: &Path) -> bool {
    let Some(drive) = with(|s| s.cur.as_ref().map(|c| c.drive.clone())) else { return false };
    drive_dir(&drive).is_some_and(|d| d.starts_with(mount))
}

/// Before the payload quits: the backup at work stops, deletes its `.part` and takes its mount down.
pub fn stop() {
    QUIT.store(true, Ordering::SeqCst);
    with(|s| {
        if let Some(c) = s.cur.as_mut() {
            c.cancel = true;
        }
    });
    for _ in 0..30 {
        if !active() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `/api/state` `saves` for the network: only whether a backup runs (what it is and how the last ended are in
/// `/api/saves`, behind the pairing code).
pub fn busy_json() -> Value {
    json!({"busy": active()})
}

/// The backup at work and the last end: `/api/state` `saves` for the console's own page, and in `/api/saves`.
pub fn json() -> Value {
    with(|s| {
        let job = s.cur.as_ref().map(|c| {
            json!({"title_id": c.title_id, "dir": c.dir, "kind": c.kind.as_str(), "drive": c.drive, "stage": c.stage,
                   "done": c.done, "total": c.total})
        });
        json!({"job": job, "last": s.last})
    })
}

/// The drives a backup may go to: `internal` (`/data/maxpack/saves`), and each mounted USB or extended drive
/// (`usb0`.., `ext0`..: `<mount>/maxpack-saves`).
fn drives() -> Vec<(String, PathBuf)> {
    crate::storage::drives().into_iter().filter_map(|d| {
        if d.kind == "internal" {
            Some(("internal".to_string(), PathBuf::from(HOME)))
        } else {
            let id = Path::new(&d.mount).file_name()?.to_string_lossy().into_owned();
            Some((id, Path::new(&d.mount).join("maxpack-saves")))
        }
    }).collect()
}

fn drive_dir(id: &str) -> Option<PathBuf> {
    drives().into_iter().find(|(i, _)| i == id).map(|(_, d)| d)
}

/// The users with a home: `/user/home/<8 hex digits>`.
fn users() -> Vec<u32> {
    let mut v: Vec<u32> = fs::read_dir("/user/home").into_iter().flatten().flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n.len() == 8).then(|| u32::from_str_radix(&n, 16).ok()).flatten()
        })
        .collect();
    v.sort_unstable();
    v
}

/// The rows of a user's savedata.db, read from a copy in `work` (the system keeps the real one open).
fn db_rows(uid: u32, work: &str) -> Result<Vec<DbRow>, String> {
    let src = format!("/system_data/savedata_prospero/{uid:08x}/db/user/savedata.db");
    if !Path::new(&src).exists() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(work).map_err(|e| format!("{work}: {e}"))?;
    let copy = format!("{work}/savedata-{uid:08x}.db");
    for ext in ["", "-wal", "-shm"] {
        let (s, d) = (format!("{src}{ext}"), format!("{copy}{ext}"));
        let _ = fs::remove_file(&d);
        if Path::new(&s).exists() {
            fs::copy(&s, &d).map_err(|e| format!("copy {s}: {e}"))?;
        }
    }
    let mut out = vec![0u8; 4 << 20];
    let n = unsafe { mp_saves_db_rows(cstr(&copy).as_ptr(), out.as_mut_ptr().cast(), out.len()) };
    for ext in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{copy}{ext}"));
    }
    let end = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    let text = String::from_utf8_lossy(&out[..end]).into_owned();
    if n < 0 {
        return Err(format!("savedata.db of {uid:08x}: {}", if n == -2 { "too many rows" } else { text.as_str() }));
    }
    serde_json::from_str(&text).map_err(|e| format!("savedata.db of {uid:08x}: {e}"))
}

fn image_path(uid: u32, title_id: &str, dir: &str) -> PathBuf {
    PathBuf::from(format!("/user/home/{uid:08x}/savedata_prospero/{title_id}/sdimg_{dir}"))
}

/// The images in a user's `savedata_prospero/<title>/` (names after `sdimg_`).
fn images(uid: u32) -> Vec<Image> {
    let base = PathBuf::from(format!("/user/home/{uid:08x}/savedata_prospero"));
    let mut v = Vec::new();
    for t in fs::read_dir(&base).into_iter().flatten().flatten() {
        let title_id = t.file_name().to_string_lossy().into_owned();
        if !logic::valid_title_id(&title_id) {
            continue;
        }
        for f in fs::read_dir(t.path()).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let Some(dir) = name.strip_prefix("sdimg_") else { continue };
            let Ok(m) = fs::symlink_metadata(f.path()) else { continue };
            if m.is_file() {
                v.push(Image { title_id: title_id.clone(), dir: dir.to_string(), size: m.len(), mtime: m.mtime() });
            }
        }
    }
    v
}

/// The finished backups on each drive.
fn backups() -> Vec<Value> {
    let mut v = Vec::new();
    for (id, dir) in drives() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(m) = fs::symlink_metadata(e.path()) else { continue };
            if logic::is_backup_name(&name) && m.is_file() {
                v.push(json!({"name": name, "drive": id, "size": m.len(), "mtime": m.mtime()}));
            }
        }
    }
    v.sort_by(|a, b| b["mtime"].as_i64().cmp(&a["mtime"].as_i64()));
    v
}

/// GET /api/saves.
pub fn list() -> (u16, Value) {
    let _w = LIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for uid in users() {
        let rows = db_rows(uid, WORK_LIST).unwrap_or_else(|e| {
            log!("saves: {e}");
            errors.push(e);
            Vec::new()
        });
        out.push(json!({"uid": format!("{uid:08x}"), "saves": logic::merge(&rows, &images(uid))}));
    }
    let drives: Vec<Value> = drives().into_iter().map(|(id, _)| json!(id)).collect();
    let mut v = json();
    v["users"] = json!(out);
    v["backups"] = json!(backups());
    v["drives"] = json!(drives);
    v["errors"] = json!(errors);
    (200, v)
}

fn refuse(status: u16, code: &str, detail: impl Into<String>) -> (u16, Value) {
    (status, json!({"ok": false, "code": code, "detail": detail.into()}))
}

/// POST /api/saves/backup `{"uid","title_id","dir","kind","drive"}`: (status, JSON).
pub fn start(state: &State, body: &[u8]) -> (u16, Value) {
    let Ok(req) = serde_json::from_slice::<Value>(body) else { return refuse(400, "bad_request", "expected a JSON object") };
    let s = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (uid_s, title_id, dir, drive) = (s("uid"), s("title_id"), s("dir"), s("drive"));
    let uid = u32::from_str_radix(&uid_s, 16).ok().filter(|_| uid_s.len() == 8);
    let kind = Kind::parse(&s("kind"));
    let (Some(uid), Some(kind)) = (uid, kind) else {
        return refuse(400, "bad_request", "expected uid (8 hex digits), title_id, dir, kind (encrypted|decrypted), drive");
    };
    if !logic::valid_title_id(&title_id) || !logic::valid_dir(&dir) {
        return refuse(400, "bad_request", "bad title_id or dir");
    }
    if logic::is_ps4(&title_id) {
        return refuse(400, "ps4_later", "PS4 saves are not backed up yet");
    }
    if QUIT.load(Ordering::SeqCst) {
        return refuse(503, "stopping", "MaxPack is quitting");
    }
    let img = image_path(uid, &title_id, &dir);
    let size = match fs::symlink_metadata(&img) {
        Ok(m) if m.is_file() => m.len(),
        _ => return refuse(404, "no_such_save", format!("{} is not there: this save has no image to back up", img.display())),
    };
    let Some(dest) = drive_dir(&drive) else { return refuse(400, "no_drive", format!("no drive {drive}")) };
    // The work copy of the image goes to /data (beside the system's own saves: a margin stays free), the backup to
    // its drive (about the image's size; both on /data when it is the internal one).
    let mount = dest.parent().filter(|_| drive != "internal").map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("/data"));
    let data_need = size.saturating_add(DATA_MARGIN).saturating_add(if drive == "internal" { size } else { 0 });
    if crate::storage::free("/data").is_ok_and(|f| f < data_need) {
        return refuse(507, "no_space", format!("/data needs about {data_need} bytes free"));
    }
    if drive != "internal" && crate::storage::free(&mount.to_string_lossy()).is_ok_and(|f| f < size.saturating_add(16 << 20)) {
        return refuse(507, "no_space", format!("{} needs about {size} bytes free", mount.display()));
    }
    if let Some(g) = crate::jobs::game_running(state) {
        if g.contains(&title_id) || g.starts_with("the process list") {
            return refuse(409, "game_running", format!("close the game first ({g})"));
        }
    }
    let _gate = crate::jobs::gate();
    if let Some(b) = maxpack_logic::job::busy(!crate::installer::idle(), crate::verify::running(), crate::receive::active(),
        crate::copy::active(), active())
    {
        return refuse(409, b.code(), b.detail());
    }
    with(|s| {
        s.cur = Some(Cur { title_id: title_id.clone(), dir: dir.clone(), kind, drive: drive.clone(), stage: "copy_image",
            done: 0, total: size, cancel: false })
    });
    let job = Job { uid, title_id, dir, kind, dest, img, size };
    if let Err(e) = std::thread::Builder::new().name("saves".into()).spawn(move || worker(job)) {
        with(|s| s.cur = None);
        return refuse(500, "io_error", format!("cannot start the backup: {e}"));
    }
    (200, json!({"ok": true}))
}

/// POST /api/saves/cancel.
pub fn cancel() -> (u16, Value) {
    let found = with(|s| s.cur.as_mut().map(|c| c.cancel = true).is_some());
    if !found {
        return refuse(404, "not_found", "no backup under way");
    }
    log!("saves: cancel");
    (200, json!({"ok": true}))
}

/// GET /api/saves/file?drive=<id>&name=<backup>: the path and size of a finished backup, or the refusal.
pub fn file(query: &str) -> Result<(PathBuf, u64, String), (u16, Value)> {
    let q = |k: &str| maxpack_logic::receive::query_param(query, k).unwrap_or("").to_string();
    let (drive, name) = (q("drive"), q("name"));
    if !logic::is_backup_name(&name) {
        return Err(refuse(404, "not_found", "no such backup"));
    }
    let dir = drive_dir(&drive).ok_or_else(|| refuse(404, "not_found", "no such drive"))?;
    let p = dir.join(&name);
    match fs::symlink_metadata(&p) {
        Ok(m) if m.is_file() => Ok((p, m.len(), name)),
        _ => Err(refuse(404, "not_found", "no such backup")),
    }
}

struct Job {
    uid: u32,
    title_id: String,
    dir: String,
    kind: Kind,
    dest: PathBuf,
    img: PathBuf,
    size: u64,
}

fn cancelled() -> bool {
    QUIT.load(Ordering::SeqCst) || with(|s| s.cur.as_ref().is_none_or(|c| c.cancel))
}

fn progress(stage: &'static str, done: u64, total: u64) {
    with(|s| {
        if let Some(c) = s.cur.as_mut() {
            (c.stage, c.done, c.total) = (stage, done, total);
        }
    });
}

/// Takes the mount down when it goes out of scope (an error, a cancel or the end).
struct Mounted;

impl Drop for Mounted {
    fn drop(&mut self) {
        let r = unsafe { mp_saves_umount(cstr(MNT).as_ptr()) };
        if r != 0 {
            log!("saves: unmount {MNT}: 0x{r:08x}");
        }
    }
}

const STOPPED: &str = "cancelled";

/// Copies `from` to `to` in chunks, with progress over `base + done` of `total`; stops on a cancel.
fn copy_file(from: &Path, to: &Path, stage: &'static str, base: u64, total: u64) -> Result<u64, String> {
    let mut r = File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut w = File::create(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        if cancelled() {
            return Err(STOPPED.into());
        }
        let n = r.read(&mut buf).map_err(|e| format!("read {}: {e}", from.display()))?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n]).map_err(|e| format!("write {}: {e}", to.display()))?;
        done += n as u64;
        progress(stage, base + done, total);
    }
    w.sync_all().map_err(|e| format!("sync {}: {e}", to.display()))?;
    Ok(done)
}

/// Adds the file `from` to the zip as `name`, hashing it on the way.
fn add_file<W: Write>(z: &mut ZipWriter<W>, from: &Path, name: &str, base: &mut u64, total: u64) -> Result<FileMeta, String> {
    let m = fs::symlink_metadata(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut r = File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
    z.start_file(name, m.mtime(), m.mode() & 0o7777).map_err(|e| format!("zip {name}: {e}"))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut size = 0u64;
    loop {
        if cancelled() {
            return Err(STOPPED.into());
        }
        let n = r.read(&mut buf).map_err(|e| format!("read {}: {e}", from.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        z.write_data(&buf[..n]).map_err(|e| format!("write the backup: {e}"))?;
        size += n as u64;
        *base += n as u64;
        progress("pack", *base, total);
    }
    z.finish_file().map_err(|e| format!("write the backup: {e}"))?;
    Ok(FileMeta { path: name.to_string(), size, mode: m.mode() & 0o7777, uid: m.uid(), gid: m.gid(), sha256: sha256::hex(&h.finish()) })
}

/// The files under `root` (no links followed), as paths relative to it, sorted.
fn walk(root: &Path, rel: &str, out: &mut Vec<String>, skipped: &mut Vec<String>) {
    let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
    let Ok(rd) = fs::read_dir(&dir) else {
        skipped.push(format!("{rel}: cannot be read"));
        return;
    };
    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    for n in names {
        let r = if rel.is_empty() { n.clone() } else { format!("{rel}/{n}") };
        match fs::symlink_metadata(root.join(&r)) {
            Ok(m) if m.is_dir() => walk(root, &r, out, skipped),
            Ok(m) if m.is_file() => match logic::zip::clean_path(&r) {
                Some(p) => out.push(p),
                None => skipped.push(format!("{r}: not a safe name")),
            },
            Ok(_) => skipped.push(format!("{r}: not a regular file")),
            Err(e) => skipped.push(format!("{r}: {e}")),
        }
    }
}

/// An anonymous id of this console for the manifest: 16 random bytes made once (`/data/maxpack/console-id`), never a
/// serial number. Empty when it cannot be made.
fn console_id() -> String {
    let p = "/data/maxpack/console-id";
    if let Ok(s) = fs::read_to_string(p) {
        if s.trim().len() == 32 {
            return s.trim().to_string();
        }
    }
    let mut b = [0u8; 16];
    if File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        return String::new();
    }
    let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let _ = fs::write(p, &id);
    id
}

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Empties WORK_JOB when it goes out of scope (an error, a cancel or the end): an image copy never stays on /data.
struct WorkJob;

impl Drop for WorkJob {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(WORK_JOB);
    }
}

/// An image's size and mtime, to tell it did not change while it was copied.
fn stamp(p: &Path) -> Option<(u64, i64, i64)> {
    fs::symlink_metadata(p).ok().map(|m| (m.len(), m.mtime(), m.mtime_nsec()))
}

fn run(job: &Job) -> Result<(PathBuf, usize), String> {
    let _ = fs::remove_dir_all(WORK_JOB);
    let _work = WorkJob;
    fs::create_dir_all(WORK_JOB).map_err(|e| format!("{WORK_JOB}: {e}"))?;
    fs::create_dir_all(&job.dest).map_err(|e| format!("{}: {e}", job.dest.display()))?;
    // The row only describes the save in the manifest: a savedata.db that cannot be read does not stop the backup.
    let row = match db_rows(job.uid, WORK_JOB) {
        Ok(rows) => rows.into_iter().find(|r| r.title_id == job.title_id && r.dir_name == job.dir),
        Err(e) => {
            log!("saves: {e} (the backup goes on without its row)");
            None
        }
    };
    // The image is copied first, so the hashes and the zip are of one state of it; if it changed while it was copied
    // (the game started and saved), the copy may mix two states: refused.
    let work_img = Path::new(WORK_JOB).join("image");
    let total = job.size.saturating_mul(2);
    let before = stamp(&job.img);
    let copied = copy_file(&job.img, &work_img, "copy_image", 0, total)?;
    if before.is_none() || stamp(&job.img) != before || copied != before.map_or(0, |b| b.0) {
        return Err("the save changed while it was copied (is its game running?); try again with the game closed".into());
    }
    let name = logic::backup_name(&job.title_id, &job.dir, job.uid, now_unix(), job.kind);
    let part = job.dest.join(logic::part_name(&name));
    let fin = job.dest.join(&name);
    let out = File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let result = (|| -> Result<usize, String> {
        let mut z = ZipWriter::new(BufWriter::with_capacity(CHUNK, out));
        let mut files = Vec::new();
        let mut skipped = Vec::new();
        let mut done = copied;
        match job.kind {
            Kind::Encrypted => {
                files.push(add_file(&mut z, &work_img, &format!("image/sdimg_{}", job.dir), &mut done, total)?);
            }
            Kind::Decrypted => {
                progress("mount", done, total);
                let _ = fs::create_dir_all("/mnt/pfs");
                let r = unsafe { mp_saves_mount(cstr(&work_img.to_string_lossy()).as_ptr(), cstr(MNT).as_ptr()) };
                if r != 0 {
                    return Err(format!("cannot open the save (mount 0x{:08x})", r as u32));
                }
                let _m = Mounted;
                if fs::read_dir(MNT).is_err() {
                    return Err("the save was mounted but cannot be read".into());
                }
                let mut paths = Vec::new();
                walk(Path::new(MNT), "", &mut paths, &mut skipped);
                if paths.is_empty() {
                    return Err(format!("no file could be read from the save ({} left out)", skipped.len()));
                }
                for p in paths {
                    files.push(add_file(&mut z, &Path::new(MNT).join(&p), &format!("files/{p}"), &mut done, total)?);
                }
            }
        }
        // The system's metadata of the save beside the images (its param.sfo copy and icon), when there.
        let meta = PathBuf::from(format!("/user/home/{:08x}/savedata_prospero_meta/user/{}", job.uid, job.title_id));
        for n in [format!("{}.sfo", job.dir), format!("{}_icon0.png", job.dir), format!("sce_bu_{}.sfo", job.dir),
                  format!("sce_bu_{}_icon0.png", job.dir)] {
            let p = meta.join(&n);
            if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
                files.push(add_file(&mut z, &p, &format!("meta/{n}"), &mut done, total)?);
            }
        }
        let m = Manifest {
            kind: job.kind,
            title_id: job.title_id.clone(),
            dir_name: job.dir.clone(),
            uid: job.uid,
            account_id: row.as_ref().map(|r| r.account_id),
            db_row: row.clone(),
            fw: crate::sys::firmware().unwrap_or_default(),
            console: console_id(),
            created: now_unix(),
            maxpack: env!("CARGO_PKG_VERSION").to_string(),
            files,
            skipped,
        };
        let skipped_n = m.skipped.len();
        let text = serde_json::to_vec_pretty(&logic::manifest_json(&m)).map_err(|e| e.to_string())?;
        z.start_file("manifest.json", m.created, 0o644).map_err(|e| e.to_string())?;
        z.write_data(&text).map_err(|e| format!("write the backup: {e}"))?;
        let w = z.finish().map_err(|e| format!("write the backup: {e}"))?;
        let f = w.into_inner().map_err(|e| format!("write the backup: {}", e.error()))?;
        f.sync_all().map_err(|e| format!("sync the backup: {e}"))?;
        Ok(skipped_n)
    })();
    match result {
        Ok(skipped_n) => match fs::rename(&part, &fin) {
            Ok(()) => Ok((fin, skipped_n)),
            Err(e) => {
                let _ = fs::remove_file(&part);
                Err(format!("rename {}: {e}", part.display()))
            }
        },
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

fn worker(job: Job) {
    log!("saves: {} backup of {}/{} (user {:08x}) to {}", job.kind.as_str(), job.title_id, job.dir, job.uid, job.dest.display());
    let r = run(&job);
    let end = match &r {
        Ok((p, skipped)) => {
            let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            log!("saves: wrote {} ({size} bytes, {skipped} path(s) left out)", p.display());
            json!({"end": "done", "name": p.file_name().map(|n| n.to_string_lossy().into_owned()), "size": size, "skipped": skipped})
        }
        Err(e) if e == STOPPED => {
            log!("saves: backup of {}/{} cancelled", job.title_id, job.dir);
            json!({"end": "cancelled"})
        }
        Err(e) => {
            log!("saves: backup of {}/{} failed: {e}", job.title_id, job.dir);
            json!({"end": "failed", "detail": e})
        }
    };
    with(|s| {
        s.seq += 1;
        let mut v = end;
        v["seq"] = json!(s.seq);
        v["title_id"] = json!(job.title_id);
        v["dir"] = json!(job.dir);
        v["kind"] = json!(job.kind.as_str());
        s.last = Some(v);
        s.cur = None;
    });
    if let Some(state) = STATE.get() {
        state.wake();
    }
}
