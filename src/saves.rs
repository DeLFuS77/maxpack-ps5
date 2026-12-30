//! Save backups (DESIGN.md "Saves"): `GET /api/saves` lists each user's PS5 saves (savedata.db's rows and the images
//! on disk), `POST /api/saves/backup` writes one as a `.mpsave` (a stored zip, maxpack_logic::saves) to the console or
//! to a USB/extended drive, `GET /api/saves/file` gives a finished one back, `/api/saves/cancel` stops the one at work.
//! The user's savedata folders are only read: an "encrypted" (exact) backup is the image as it is; a "decrypted"
//! (open) one mounts a COPY of the image (ps5/saves.c) and packs the files inside. One backup at a time, never beside
//! another job of the engine (src/jobs.rs).
use crate::web::State;
use maxpack_logic::saves::{self as logic, zip::{ZipEntry, ZipWriter}, DbRow, FileMeta, Image, Kind, Manifest, ReadManifest};
use maxpack_logic::sha256::{self, Sha256};
use serde_json::{json, Value};
use std::ffi::{c_char, c_int, CString};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

extern "C" {
    fn mp_saves_mount(img: *const c_char, mnt: *const c_char) -> c_int;
    fn mp_saves_probe(img: *const c_char, keyfile: *const c_char, mnt: *const c_char, out: *mut c_char, cap: usize) -> c_int;
    fn mp_saves_mount_key(img: *const c_char, keyfile: *const c_char, mnt: *const c_char, first: *mut c_int) -> c_int;
    fn mp_saves_umount(mnt: *const c_char) -> c_int;
    fn mp_saves_db_rows(db_copy: *const c_char, out: *mut c_char, cap: usize) -> c_int;
}

/// Where backups go on the internal drive; `<mount>/maxpack-saves` on the others.
const HOME: &str = "/data/maxpack/saves";
/// The exact backups a restore makes of the slot first (never deleted by MaxPack); listed as the drive `auto`.
const AUTO: &str = "/data/maxpack/saves/auto";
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
    /// "encrypted" or "decrypted" (a backup), or "restore".
    kind: &'static str,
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
    // A restore cut short leaves at most `.sdimg_<dir>.maxpack-new` (and for a PS4 save `.<dir>.bin.maxpack-new`)
    // beside the slot: the only names deleted there.
    for uid in users() {
        let roots = [format!("/user/home/{uid:08x}/savedata_prospero"), format!("/user/home/{uid:08x}/savedata")];
        for t in roots.iter().flat_map(|r| fs::read_dir(r).into_iter().flatten().flatten()) {
            // what is there before anything goes: a ready image is judged by the new key beside it at start
            let found: Vec<fs::DirEntry> = fs::read_dir(t.path()).into_iter().flatten().flatten().collect();
            let names: std::collections::HashSet<String> = found.iter().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
            for f in found {
                let n = f.file_name().to_string_lossy().into_owned();
                // A ready image whose new key went in (no `.<dir>.bin.maxpack-new` left) takes its place now; with
                // the new key still beside it, the slot was not changed and both go.
                if let Some(dir) = n.strip_prefix(".sdimg_").and_then(|d| d.strip_suffix(".maxpack-ready")) {
                    if !names.contains(&format!(".{}.maxpack-new", logic::key_name(dir))) && f.file_type().is_ok_and(|t| t.is_file()) {
                        let slot = t.path().join(format!("sdimg_{dir}"));
                        match fs::rename(f.path(), &slot) {
                            Ok(()) => log!("saves: finished a restore cut short: {} is in place with its new key", slot.display()),
                            Err(err) => log!("saves: finish the restore of {}: {err} (restore its automatic backup)", slot.display()),
                        }
                        continue;
                    }
                }
                let ours = (n.ends_with(".maxpack-new") && (n.starts_with(".sdimg_") || (n.starts_with('.') && n.ends_with(".bin.maxpack-new"))))
                    || (n.starts_with(".sdimg_") && n.ends_with(".maxpack-ready"))
                    || (n.starts_with('.') && n.ends_with(".maxpack-probe"));
                if ours && f.file_type().is_ok_and(|t| t.is_file()) {
                    match fs::remove_file(f.path()) {
                        Ok(()) => log!("saves: deleted {} (a restore cut short; the slot was not changed)", f.path().display()),
                        Err(err) => log!("saves: delete {}: {err}", f.path().display()),
                    }
                }
            }
        }
    }
    for (_, dir) in source_dirs() {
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

/// A backup or a restore is under way, or an upload from the PC sent a piece within UPLOAD_IDLE_MS: no other job of
/// the engine starts (src/jobs.rs).
pub fn active() -> bool {
    with(|s| s.cur.is_some()) || uploading()
}

/// An upload counts as under way this long after its last piece (the PC sends the next one at once).
const UPLOAD_IDLE_MS: u64 = 60_000;
/// When the last piece of an upload came (crate::sys::uptime_ms), 0 when none is under way.
static UPLOAD_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn uploading() -> bool {
    let at = UPLOAD_AT.load(Ordering::SeqCst);
    at != 0 && crate::sys::uptime_ms().saturating_sub(at) < UPLOAD_IDLE_MS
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
            json!({"title_id": c.title_id, "dir": c.dir, "kind": c.kind, "drive": c.drive, "stage": c.stage,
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

/// Where finished backups are: each drive, and `auto` (the restores' automatic backups).
fn source_dirs() -> Vec<(String, PathBuf)> {
    let mut v = drives();
    v.push(("auto".to_string(), PathBuf::from(AUTO)));
    v
}

fn source_dir(id: &str) -> Option<PathBuf> {
    source_dirs().into_iter().find(|(i, _)| i == id).map(|(_, d)| d)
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

/// The rows of a user's savedata.db of PS5 saves and of PS4 saves, read from copies in `work` (the system keeps the
/// real ones open).
fn db_rows(uid: u32, work: &str) -> Result<Vec<DbRow>, String> {
    let (rows, errors) = db_rows_each(uid, work);
    match errors.into_iter().next() {
        Some(e) if rows.is_empty() => Err(e),
        _ => Ok(rows),
    }
}

/// The rows of both of a user's savedata.db, each read on its own: one that cannot be read leaves the other's rows.
fn db_rows_each(uid: u32, work: &str) -> (Vec<DbRow>, Vec<String>) {
    let (mut rows, mut errors) = (Vec::new(), Vec::new());
    for kind in ["savedata_prospero", "savedata"] {
        match db_rows_of(uid, work, kind) {
            Ok(r) => rows.extend(r),
            Err(e) => errors.push(e),
        }
    }
    (rows, errors)
}

fn db_rows_of(uid: u32, work: &str, kind: &str) -> Result<Vec<DbRow>, String> {
    let src = format!("/system_data/{kind}/{uid:08x}/db/user/savedata.db");
    if !Path::new(&src).exists() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(work).map_err(|e| format!("{work}: {e}"))?;
    let copy = format!("{work}/{kind}-{uid:08x}.db");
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

/// Where a user's saves of a game are: `savedata_prospero/` for a PS5 game, `savedata/` for a PS4 one (CUSA).
fn save_root(uid: u32, title_id: &str) -> PathBuf {
    PathBuf::from(format!("/user/home/{uid:08x}/{}", if logic::is_ps4(title_id) { "savedata" } else { "savedata_prospero" }))
}

fn image_path(uid: u32, title_id: &str, dir: &str) -> PathBuf {
    save_root(uid, title_id).join(title_id).join(format!("sdimg_{dir}"))
}

/// A PS4 save's sealed key, `<dir>.bin` beside its image; None for a PS5 save (its key is in its image).
fn key_path(uid: u32, title_id: &str, dir: &str) -> Option<PathBuf> {
    logic::is_ps4(title_id).then(|| save_root(uid, title_id).join(title_id).join(logic::key_name(dir)))
}

/// Mounts the image `img` at MNT, with its key from `key` (a PS4 save) or from the image (PS5).
fn mount(img: &Path, key: Option<&Path>) -> c_int {
    let (i, m) = (cstr(&img.to_string_lossy()), cstr(MNT));
    match key {
        Some(k) => {
            let k = cstr(&k.to_string_lossy());
            let mut first: c_int = 0;
            let r = unsafe { mp_saves_mount_key(i.as_ptr(), k.as_ptr(), m.as_ptr(), &mut first) };
            if first != 0 {
                log!("saves: mount {} with its key: 0x{:08x}; with more credentials: 0x{:08x}", img.display(), first as u32, r as u32);
            }
            r
        }
        None => unsafe { mp_saves_mount(i.as_ptr(), m.as_ptr()) },
    }
}

/// The images in a user's `savedata_prospero/<title>/` and `savedata/<title>/` (names after `sdimg_`).
fn images(uid: u32) -> Vec<Image> {
    let mut v = Vec::new();
    let roots = [PathBuf::from(format!("/user/home/{uid:08x}/savedata_prospero")), PathBuf::from(format!("/user/home/{uid:08x}/savedata"))];
    for t in roots.iter().flat_map(|r| fs::read_dir(r).into_iter().flatten().flatten()) {
        let title_id = t.file_name().to_string_lossy().into_owned();
        // savedata/ holds PS4 games only, savedata_prospero/ PS5 ones
        if !logic::valid_title_id(&title_id) || t.path().parent().is_some_and(|p| p.ends_with("savedata")) != logic::is_ps4(&title_id) {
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
    for (id, dir) in source_dirs() {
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

/// How long the games' names are kept before they are read again (a game installed or removed meanwhile).
const TITLES_KEPT: Duration = Duration::from_secs(30);

/// The game `id` as the console shows an installed one, `{"name", "region"}` (each when known): from a PS5 game's
/// param.json or a PS4 game's param.sfo under /user/appmeta/<title id>; the region is its content id's
/// (logic::content_region). None for a game that is not installed: a save says its own titles, not its game's.
fn game_title(id: &str) -> Option<Value> {
    if !crate::scan::valid_tid(id) {
        return None;
    }
    let dir = Path::new("/user/appmeta").join(id);
    let (mut name, mut content) = (None, None);
    if let Ok(b) = fs::read(dir.join("param.json")) {
        name = crate::scan::parse_param(&b).ok().map(|(_, name, _)| name).filter(|name| !name.trim().is_empty() && name != id);
        content = serde_json::from_slice::<Value>(&b).ok().and_then(|v| v["contentId"].as_str().map(str::to_owned));
    } else if let Some(fields) = fs::read(dir.join("param.sfo")).ok().and_then(|b| logic::sfo_fields(&b)) {
        name = logic::sfo_title(&fields);
        content = logic::sfo_content_id(&fields);
    }
    let region = content.as_deref().and_then(logic::content_region);
    if name.is_none() && region.is_none() {
        return None;
    }
    let mut v = serde_json::Map::new();
    if let Some(name) = name {
        v.insert("name".into(), json!(name));
    }
    if let Some(region) = region {
        v.insert("region".into(), json!(region));
    }
    Some(Value::Object(v))
}

/// The games of these title ids, by title id (those the console has), read at most every TITLES_KEPT.
fn game_titles(ids: &std::collections::BTreeSet<String>) -> Value {
    type Kept = (std::time::Instant, std::collections::HashMap<String, Option<Value>>);
    static KEPT: OnceLock<Mutex<Kept>> = OnceLock::new();
    let mut kept = KEPT.get_or_init(|| Mutex::new((std::time::Instant::now(), Default::default()))).lock().unwrap_or_else(|e| e.into_inner());
    if kept.0.elapsed() > TITLES_KEPT {
        *kept = (std::time::Instant::now(), Default::default());
    }
    let mut out = serde_json::Map::new();
    for id in ids {
        let name = kept.1.entry(id.clone()).or_insert_with(|| game_title(id));
        if let Some(game) = name {
            out.insert(id.clone(), game.clone());
        }
    }
    Value::Object(out)
}

/// GET /api/saves.
pub fn list() -> (u16, Value) {
    let _w = LIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    for uid in users() {
        let (rows, errs) = db_rows_each(uid, WORK_LIST);
        for e in errs {
            log!("saves: {e}");
            errors.push(e);
        }
        let saves = logic::merge(&rows, &images(uid));
        ids.extend(saves.iter().map(|s| s.title_id.clone()));
        out.push(json!({"uid": format!("{uid:08x}"), "saves": saves}));
    }
    let drives: Vec<Value> = drives().into_iter().map(|(id, _)| json!(id)).collect();
    let mut v = json();
    v["users"] = json!(out);
    v["backups"] = json!(backups());
    v["drives"] = json!(drives);
    v["errors"] = json!(errors);
    // the games' names and regions, for the lists that group the saves by game
    v["games"] = game_titles(&ids);
    (200, v)
}

fn refuse(status: u16, code: &str, detail: impl Into<String>) -> (u16, Value) {
    (status, json!({"ok": false, "code": code, "detail": detail.into()}))
}

/// POST /api/saves/backup `{"uid","title_id","dir","kind","drive"}`: (status, JSON).
pub fn start(state: &State, body: &[u8]) -> (u16, Value) {
    begin(state, body, false)
}

/// POST /api/saves/convert `{"uid","title_id","dir","new_title_id","drive"}`: an exact backup of the save made under
/// another title id (a region change, for another console; DESIGN.md "Saves", A converted backup). (status, JSON).
pub fn convert(state: &State, body: &[u8]) -> (u16, Value) {
    begin(state, body, true)
}

fn begin(state: &State, body: &[u8], convert: bool) -> (u16, Value) {
    let Ok(req) = serde_json::from_slice::<Value>(body) else { return refuse(400, "bad_request", "expected a JSON object") };
    let s = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (uid_s, title_id, dir, drive) = (s("uid"), s("title_id"), s("dir"), s("drive"));
    let uid = u32::from_str_radix(&uid_s, 16).ok().filter(|_| uid_s.len() == 8);
    let kind = if convert { Some(Kind::Encrypted) } else { Kind::parse(&s("kind")) };
    let (Some(uid), Some(kind)) = (uid, kind) else {
        return refuse(400, "bad_request", "expected uid (8 hex digits), title_id, dir, kind (encrypted|decrypted), drive");
    };
    if !logic::valid_title_id(&title_id) || !logic::valid_dir(&dir) {
        return refuse(400, "bad_request", "bad title_id or dir");
    }
    let as_title = convert.then(|| s("new_title_id"));
    if let Some(Err(code)) = as_title.as_ref().map(|new| logic::check_convert(&title_id, new)) {
        return refuse(400, code, match code {
            "same_game" => "that is the save's own title id",
            "other_platform" => "a PS5 save stays a PS5 save, and a PS4 one a PS4 one",
            "ps4" => "a PS4 save is not converted: restore an open backup of it into the other game's save",
            _ => "expected new_title_id: four letters and five digits",
        });
    }
    if QUIT.load(Ordering::SeqCst) {
        return refuse(503, "stopping", "MaxPack is quitting");
    }
    let img = image_path(uid, &title_id, &dir);
    let size = match fs::symlink_metadata(&img) {
        Ok(m) if m.is_file() => m.len(),
        _ => return refuse(404, "no_such_save", format!("{} is not there: this save has no image to back up", img.display())),
    };
    let key = key_path(uid, &title_id, &dir);
    if key.as_ref().is_some_and(|k| !fs::symlink_metadata(k).is_ok_and(|m| m.is_file())) {
        return refuse(404, "no_such_save", format!("{}: the PS4 save has no key beside its image", img.display()));
    }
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
        s.cur = Some(Cur { title_id: title_id.clone(), dir: dir.clone(), kind: kind.as_str(), drive: drive.clone(), stage: "copy_image",
            done: 0, total: size, cancel: false })
    });
    let job = Job { uid, title_id, dir, kind, dest, img, key, size, from: None, as_title };
    if let Err(e) = std::thread::Builder::new().name("saves".into()).spawn(move || worker(job)) {
        with(|s| s.cur = None);
        return refuse(500, "io_error", format!("cannot start the backup: {e}"));
    }
    (200, json!({"ok": true}))
}

/// POST /api/saves/open {"drive","name"}: an exact backup on a drive (one MaxPack on the PC brought from another
/// console and uploaded) is opened: its image is mounted here and an open backup of its files is written beside it,
/// as a backup of a slot is. No slot of this console is read or changed. The job is a backup's (`kind` `decrypted`);
/// its end names the open backup. Whether this console can mount an image another console sealed is the console's
/// to say: a mount that fails ends the job with its code.
pub fn open(_state: &State, body: &[u8]) -> (u16, Value) {
    let Ok(req) = serde_json::from_slice::<Value>(body) else { return refuse(400, "bad_request", "expected a JSON object") };
    let s = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (drive, name) = (s("drive"), s("name"));
    if !logic::is_backup_name(&name) {
        return refuse(400, "bad_request", "expected drive and name (a .mpsave)");
    }
    if QUIT.load(Ordering::SeqCst) {
        return refuse(503, "stopping", "MaxPack is quitting");
    }
    let Some(dest) = drive_dir(&drive) else { return refuse(400, "no_drive", format!("no drive {drive}")) };
    let from = dest.join(&name);
    if !fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
        return refuse(404, "not_found", "no such backup");
    }
    let m = match open_backup(&from) {
        Ok((_, _, m)) => m,
        Err(e) => return refuse(422, "bad_backup", e),
    };
    if m.kind != Kind::Encrypted {
        return refuse(409, "not_exact", "only an exact backup is opened: an open one is open already");
    }
    let img_name = format!("image/sdimg_{}", m.dir_name);
    let Some(size) = m.files.iter().find(|f| f.0 == img_name).map(|f| f.1) else {
        return refuse(422, "bad_backup", "the backup has no save image");
    };
    let key_name = format!("image/{}", logic::key_name(&m.dir_name));
    if logic::is_ps4(&m.title_id) && !m.files.iter().any(|f| f.0 == key_name) {
        return refuse(422, "bad_backup", "the backup of a PS4 save has no key beside its image");
    }
    // the image out of the backup on /data, and the open backup on its drive (both on /data for the internal one)
    let data_need = size.saturating_add(DATA_MARGIN).saturating_add(if drive == "internal" { size } else { 0 });
    if crate::storage::free("/data").is_ok_and(|f| f < data_need) {
        return refuse(507, "no_space", format!("/data needs about {data_need} bytes free"));
    }
    let _gate = crate::jobs::gate();
    if let Some(b) = maxpack_logic::job::busy(!crate::installer::idle(), crate::verify::running(), crate::receive::active(),
        crate::copy::active(), active())
    {
        return refuse(409, b.code(), b.detail());
    }
    with(|s| {
        s.cur = Some(Cur { title_id: m.title_id.clone(), dir: m.dir_name.clone(), kind: Kind::Decrypted.as_str(), drive: drive.clone(),
            stage: "copy_image", done: 0, total: size, cancel: false })
    });
    let job = Job { uid: m.uid, title_id: m.title_id.clone(), dir: m.dir_name.clone(), kind: Kind::Decrypted, dest, img: from.clone(),
        key: None, size, from: Some((from, m.account_id, m.console.clone())), as_title: None };
    if let Err(e) = std::thread::Builder::new().name("saves".into()).spawn(move || worker(job)) {
        with(|s| s.cur = None);
        return refuse(500, "io_error", format!("cannot start: {e}"));
    }
    (200, json!({"ok": true}))
}

/// A changed open backup put back into the exact backup it was opened from (`seal`).
struct Seal {
    /// The exact backup, and the open backup whose files go into its image.
    base: PathBuf,
    changed: PathBuf,
    dest: PathBuf,
    title_id: String,
    dir: String,
    uid: u32,
    account: Option<i64>,
    console: String,
    size: u64,
}

/// POST /api/saves/seal {"drive","name","with"}: the way back of `open`. `name` is an exact backup on a drive (one
/// brought from another console) and `with` an open backup of the same save, with files changed by the editor or a
/// cheat. A copy of the exact backup's image is mounted, the files outside `sce_sys/` are replaced by the open
/// backup's (`sce_sys/keystone` and `sce_sys/param.sfo` stay the image's own, so the save is still that console's
/// and that user's), read back, and written as a new exact backup beside them, named for the same save and user and
/// with the same `console` as `name`. No slot of this console is read or changed. The job is a backup's (`kind`
/// `encrypted`); `last` names the new backup. It rests on this console mounting an image another console sealed.
pub fn seal(_state: &State, body: &[u8]) -> (u16, Value) {
    let Ok(req) = serde_json::from_slice::<Value>(body) else { return refuse(400, "bad_request", "expected a JSON object") };
    let s = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (drive, name, with_name) = (s("drive"), s("name"), s("with"));
    if !logic::is_backup_name(&name) || !logic::is_backup_name(&with_name) {
        return refuse(400, "bad_request", "expected drive, name (an exact .mpsave) and with (an open .mpsave)");
    }
    if QUIT.load(Ordering::SeqCst) {
        return refuse(503, "stopping", "MaxPack is quitting");
    }
    let Some(dest) = drive_dir(&drive) else { return refuse(400, "no_drive", format!("no drive {drive}")) };
    let (base, changed) = (dest.join(&name), dest.join(&with_name));
    for p in [&base, &changed] {
        if !fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) {
            return refuse(404, "not_found", "no such backup");
        }
    }
    let m = match open_backup(&base) {
        Ok((_, _, m)) => m,
        Err(e) => return refuse(422, "bad_backup", e),
    };
    let w = match open_backup(&changed) {
        Ok((_, _, w)) => w,
        Err(e) => return refuse(422, "bad_backup", e),
    };
    if m.kind != Kind::Encrypted || w.kind != Kind::Decrypted {
        return refuse(409, "not_exact", "name must be an exact backup and with an open one");
    }
    if m.title_id != w.title_id || m.dir_name != w.dir_name {
        return refuse(409, "other_game", "the two backups are not of the same save");
    }
    if !w.skipped.is_empty() {
        return refuse(409, "incomplete_backup", "the open backup left files out");
    }
    if !w.files.iter().any(|f| f.0.starts_with("files/")) {
        return refuse(422, "bad_backup", "the open backup has no file of the save");
    }
    let img_name = format!("image/sdimg_{}", m.dir_name);
    let Some(size) = m.files.iter().find(|f| f.0 == img_name).map(|f| f.1) else {
        return refuse(422, "bad_backup", "the exact backup has no save image");
    };
    let key_name = format!("image/{}", logic::key_name(&m.dir_name));
    if logic::is_ps4(&m.title_id) && !m.files.iter().any(|f| f.0 == key_name) {
        return refuse(422, "bad_backup", "the backup of a PS4 save has no key beside its image");
    }
    // the image out of the backup, its copy that is changed, and the new backup: three times the image on /data
    let data_need = size.saturating_mul(3).saturating_add(DATA_MARGIN);
    if crate::storage::free("/data").is_ok_and(|f| f < data_need) {
        return refuse(507, "no_space", format!("/data needs about {data_need} bytes free"));
    }
    let _gate = crate::jobs::gate();
    if let Some(b) = maxpack_logic::job::busy(!crate::installer::idle(), crate::verify::running(), crate::receive::active(),
        crate::copy::active(), active())
    {
        return refuse(409, b.code(), b.detail());
    }
    with(|c| {
        c.cur = Some(Cur { title_id: m.title_id.clone(), dir: m.dir_name.clone(), kind: Kind::Encrypted.as_str(), drive: drive.clone(),
            stage: "copy_image", done: 0, total: size, cancel: false })
    });
    let job = Seal { base, changed, dest, title_id: m.title_id.clone(), dir: m.dir_name.clone(), uid: m.uid, account: m.account_id,
        console: m.console.clone(), size };
    if let Err(e) = std::thread::Builder::new().name("saves".into()).spawn(move || seal_worker(job)) {
        with(|c| c.cur = None);
        return refuse(500, "io_error", format!("cannot start: {e}"));
    }
    (200, json!({"ok": true}))
}

fn seal_run(job: &Seal) -> Result<PathBuf, String> {
    let _ = fs::remove_dir_all(WORK_JOB);
    let _work = WorkJob;
    let work_dir = Path::new(WORK_JOB).join(&job.title_id);
    fs::create_dir_all(&work_dir).map_err(|e| format!("{}: {e}", work_dir.display()))?;
    fs::create_dir_all(&job.dest).map_err(|e| format!("{}: {e}", job.dest.display()))?;
    // 1. The exact backup's image (and a PS4 save's key), as they are in it.
    let work_img = work_dir.join(format!("sdimg_{}", job.dir));
    let total = job.size.saturating_mul(3);
    let mut done = 0u64;
    let work_key = {
        let (mut f, entries, m) = open_backup(&job.base)?;
        unpack(&mut f, &entries, &m, &format!("image/sdimg_{}", job.dir), &work_img, &mut done, total)?;
        let key_name = format!("image/{}", logic::key_name(&job.dir));
        if entries.iter().any(|e| e.name == key_name) {
            let to = work_dir.join(logic::key_name(&job.dir));
            let mut key_done = done;
            unpack(&mut f, &entries, &m, &key_name, &to, &mut key_done, total)?;
            Some(to)
        } else {
            None
        }
    };
    // 2. A copy of that image with the open backup's files in it, built and read back as a restore builds a slot's
    // new image: the image stands where the slot's would.
    let (file, entries, manifest) = open_backup(&job.changed)?;
    let build = Restore { src: job.changed.clone(), file, entries, uid: job.uid, title_id: job.title_id.clone(), dir: job.dir.clone(),
        kind: Kind::Decrypted, manifest, slot: work_img.clone(), key: work_key.clone(), size: job.size, transfer: true };
    let new = Path::new(WORK_JOB).join("new");
    let _ = fs::create_dir_all("/mnt/pfs");
    build_image(&build, &new)?;
    // 3. The new image as an exact backup of the same save, of the console the first one names.
    let name = logic::backup_name(&job.title_id, &job.dir, job.uid, now_unix(), Kind::Encrypted);
    let part = job.dest.join(logic::part_name(&name));
    let fin = job.dest.join(&name);
    let out = File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let result = (|| -> Result<(), String> {
        let mut z = ZipWriter::new(BufWriter::with_capacity(CHUNK, out));
        let mut files = Vec::new();
        let mut packed = job.size.saturating_mul(2);
        files.push(add_file(&mut z, &new, &format!("image/sdimg_{}", job.dir), &mut packed, total)?);
        if let Some(k) = &work_key {
            files.push(add_file(&mut z, k, &format!("image/{}", logic::key_name(&job.dir)), &mut packed, total)?);
        }
        let m = Manifest {
            kind: Kind::Encrypted,
            title_id: job.title_id.clone(),
            dir_name: job.dir.clone(),
            uid: job.uid,
            account_id: job.account,
            db_row: None,
            fw: crate::sys::firmware().unwrap_or_default(),
            console: job.console.clone(),
            created: now_unix(),
            maxpack: env!("CARGO_PKG_VERSION").to_string(),
            files,
            skipped: Vec::new(),
            converted_from: None,
        };
        let text = serde_json::to_vec_pretty(&logic::manifest_json(&m)).map_err(|e| e.to_string())?;
        z.start_file("manifest.json", m.created, 0o644).map_err(|e| e.to_string())?;
        z.write_data(&text).map_err(|e| format!("write the backup: {e}"))?;
        let w = z.finish().map_err(|e| format!("write the backup: {e}"))?;
        let f = w.into_inner().map_err(|e| format!("write the backup: {}", e.error()))?;
        f.sync_all().map_err(|e| format!("sync the backup: {e}"))?;
        Ok(())
    })();
    match result {
        Ok(()) => match fs::rename(&part, &fin) {
            Ok(()) => Ok(fin),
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

fn seal_worker(job: Seal) {
    log!("saves: seal {} with the files of {}", job.base.display(), job.changed.display());
    let r = seal_run(&job);
    let end = match &r {
        Ok(p) => {
            let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            log!("saves: wrote {} ({size} bytes)", p.display());
            json!({"end": "done", "name": p.file_name().map(|n| n.to_string_lossy().into_owned()), "size": size, "skipped": 0})
        }
        Err(e) if e == STOPPED => {
            log!("saves: seal of {}/{} cancelled", job.title_id, job.dir);
            json!({"end": "cancelled"})
        }
        Err(e) => {
            log!("saves: seal of {}/{} failed: {e}", job.title_id, job.dir);
            json!({"end": "failed", "detail": e})
        }
    };
    with(|s| {
        s.seq += 1;
        let mut v = end;
        v["seq"] = json!(s.seq);
        v["title_id"] = json!(job.title_id);
        v["dir"] = json!(job.dir);
        v["kind"] = json!(Kind::Encrypted.as_str());
        s.last = Some(v);
        s.cur = None;
    });
    if let Some(state) = STATE.get() {
        state.wake();
    }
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
    let dir = source_dir(&drive).ok_or_else(|| refuse(404, "not_found", "no such drive"))?;
    let p = dir.join(&name);
    match fs::symlink_metadata(&p) {
        Ok(m) if m.is_file() => Ok((p, m.len(), name)),
        _ => Err(refuse(404, "not_found", "no such backup")),
    }
}

/// The most a save's icon may be: the system's are a few hundred KiB.
const ICON_MOST: u64 = 4 << 20;

/// `GET /api/saves/icon?uid=&title_id=&dir=`: the icon the system keeps of a save beside its images (a PNG), for a
/// game the console no longer has installed (an installed one has its own, `/icon/<title id>`). 404 for none.
pub fn icon(query: &str) -> Result<(PathBuf, u64), (u16, Value)> {
    let q = |k: &str| maxpack_logic::receive::query_param(query, k).unwrap_or("").to_string();
    let p = logic::save_icon_path(&q("uid"), &q("title_id"), &q("dir")).map(PathBuf::from)
        .ok_or_else(|| refuse(400, "bad_request", "expected uid, title_id, dir"))?;
    match fs::symlink_metadata(&p) {
        Ok(m) if m.is_file() && m.len() <= ICON_MOST => Ok((p, m.len())),
        _ => Err(refuse(404, "not_found", "no icon for this save")),
    }
}

struct Job {
    uid: u32,
    title_id: String,
    dir: String,
    kind: Kind,
    dest: PathBuf,
    img: PathBuf,
    /// A PS4 save's key file (`<dir>.bin`), None for a PS5 save.
    key: Option<PathBuf>,
    size: u64,
    /// An exact backup to open instead of a slot (`open`): its path, the account its manifest names and the console
    /// it says it is of. The image comes out of it, and the open backup made says whose save it is.
    from: Option<(PathBuf, Option<i64>, String)>,
    /// A converted backup: the title id the backup's image, name and manifest say instead of the slot's.
    as_title: Option<String>,
}

fn cancel_asked() -> bool {
    QUIT.load(Ordering::SeqCst) || with(|s| s.cur.as_ref().is_none_or(|c| c.cancel))
}

/// Asked before each piece and before each step that writes: in rest mode it waits there for the wake first (a cancel
/// or a quit ends the wait), so nothing is read or written while the console rests (DESIGN.md "Rest mode").
fn cancelled() -> bool {
    crate::rest::wait_awake_or(cancel_asked);
    cancel_asked()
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

impl Mounted {
    /// Takes the mount down now and says whether it went (an image still mounted is never copied into a slot).
    fn finish(self) -> Result<(), String> {
        std::mem::forget(self);
        let r = unsafe { mp_saves_umount(cstr(MNT).as_ptr()) };
        if r != 0 {
            return Err(format!("the new image could not be unmounted (0x{:08x}); nothing was restored", r as u32));
        }
        Ok(())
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
    // Only an id that is kept is given: a new one each time would make every exact backup "another console's".
    if fs::write(p, &id).is_err() || fs::read_to_string(p).ok().as_deref() != Some(id.as_str()) {
        log!("saves: {p} cannot be written: exact backups made now will not restore");
        return String::new();
    }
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

/// A converted backup's image: the work copy's own `sce_sys/param.sfo` says `new` instead of the slot's title id
/// (`logic::sfo_set_title_id`), written over the same file (its size, mode and owner stay), then read back from a
/// fresh mount. Only ever the copy in WORK_JOB: the slot is as it was.
fn retitle(img: &Path, new: &str) -> Result<(), String> {
    let _ = fs::create_dir_all("/mnt/pfs");
    let sfo = Path::new(MNT).join("sce_sys/param.sfo");
    let open = || match mount(img, None) {
        0 => Ok(Mounted),
        r => Err(format!("cannot open the save to convert it (mount 0x{:08x})", r as u32)),
    };
    let shut = |m: Mounted| m.finish().map_err(|_| "the converted image could not be unmounted; no backup was made".to_string());
    let m = open()?;
    // a plain file inside the image, never a link out of it: this is the one write of the job
    if !fs::symlink_metadata(&sfo).is_ok_and(|x| x.is_file()) || !fs::symlink_metadata(sfo.parent().unwrap_or(&sfo)).is_ok_and(|x| x.is_dir()) {
        return Err("the save has no plain sce_sys/param.sfo".into());
    }
    let old = fs::read(&sfo).map_err(|e| format!("the save's param.sfo: {e}"))?;
    let want = logic::sfo_set_title_id(&old, new).ok_or("the save's param.sfo has no title id that can be changed")?;
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW).open(&sfo).map_err(|e| format!("the save's param.sfo: {e}"))?
    };
    f.write_all(&want).and_then(|()| f.sync_all()).map_err(|e| format!("write the save's param.sfo: {e}"))?;
    drop(f);
    shut(m)?;
    let m = open()?;
    if fs::read(&sfo).ok().as_ref() != Some(&want) {
        return Err("param.sfo reads back wrong from the converted image; no backup was made".into());
    }
    shut(m)
}

fn run(job: &Job) -> Result<(PathBuf, usize), String> {
    let _ = fs::remove_dir_all(WORK_JOB);
    let _work = WorkJob;
    fs::create_dir_all(WORK_JOB).map_err(|e| format!("{WORK_JOB}: {e}"))?;
    fs::create_dir_all(&job.dest).map_err(|e| format!("{}: {e}", job.dest.display()))?;
    // The row only describes the save in the manifest: a savedata.db that cannot be read does not stop the backup.
    // (a backup opened is of another console's save: this console's savedata.db has no row of it)
    let row = match db_rows(job.uid, WORK_JOB) {
        _ if job.from.is_some() => None,
        Ok(rows) => rows.into_iter().find(|r| r.title_id == job.title_id && r.dir_name == job.dir),
        Err(e) => {
            log!("saves: {e} (the backup goes on without its row)");
            None
        }
    };
    // The image is copied first, so the hashes and the zip are of one state of it; if it changed while it was copied
    // (the game started and saved), the copy may mix two states: refused.
    // named as the slot's own (`<title>/sdimg_<dir>`, the key `<dir>.bin` beside it), as a PS4 save is
    let work_dir = Path::new(WORK_JOB).join(&job.title_id);
    fs::create_dir_all(&work_dir).map_err(|e| format!("{}: {e}", work_dir.display()))?;
    let work_img = work_dir.join(format!("sdimg_{}", job.dir));
    let total = job.size.saturating_mul(2);
    let (copied, work_key) = match &job.from {
        // the image (and a PS4 save's key) out of the exact backup, each checked against the backup's own hashes
        Some((from, _, _)) => {
            let (mut f, entries, m) = open_backup(from)?;
            let mut done = 0u64;
            let img_name = format!("image/sdimg_{}", job.dir);
            unpack(&mut f, &entries, &m, &img_name, &work_img, &mut done, total)?;
            let key_name = format!("image/{}", logic::key_name(&job.dir));
            let key = if entries.iter().any(|e| e.name == key_name) {
                let to = work_dir.join(logic::key_name(&job.dir));
                let mut key_done = done;
                unpack(&mut f, &entries, &m, &key_name, &to, &mut key_done, total)?;
                Some(to)
            } else {
                None
            };
            (done, key)
        }
        None => {
            let before = stamp(&job.img);
            let key_before = job.key.as_ref().map(|k| stamp(k));
            let copied = copy_file(&job.img, &work_img, "copy_image", 0, total)?;
            // A PS4 save's key goes with its image (the same state of both)
            let work_key = match &job.key {
                Some(k) => {
                    let to = work_dir.join(logic::key_name(&job.dir));
                    fs::copy(k, &to).map_err(|e| format!("{}: {e}", k.display()))?;
                    Some(to)
                }
                None => None,
            };
            if before.is_none() || stamp(&job.img) != before || copied != before.map_or(0, |b| b.0)
                || job.key.as_ref().map(|k| stamp(k)) != key_before
            {
                return Err("the save changed while it was copied (is its game running?); try again with the game closed".into());
            }
            (copied, work_key)
        }
    };
    // A converted backup: the copy's param.sfo changes title id; the name, the manifest and the row follow it.
    let out_title = job.as_title.as_deref().unwrap_or(&job.title_id);
    if let Some(new) = &job.as_title {
        if cancelled() {
            return Err(STOPPED.into());
        }
        progress("mount", copied, total);
        retitle(&work_img, new)?;
    }
    let name = logic::backup_name(out_title, &job.dir, job.uid, now_unix(), job.kind);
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
                if let Some(k) = &work_key {
                    files.push(add_file(&mut z, k, &format!("image/{}", logic::key_name(&job.dir)), &mut done, total)?);
                }
            }
            Kind::Decrypted => {
                progress("mount", done, total);
                let _ = fs::create_dir_all("/mnt/pfs");
                let r = mount(&work_img, work_key.as_deref());
                if r != 0 {
                    if job.from.is_some() {
                        // another console sealed this image: this console may not have what opens it
                        return Err(format!("this console cannot open the other console's save (mount 0x{:08x})", r as u32));
                    }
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
        let meta_root = if logic::is_ps4(&job.title_id) { "savedata_meta" } else { "savedata_prospero_meta" };
        let meta = PathBuf::from(format!("/user/home/{:08x}/{meta_root}/user/{}", job.uid, job.title_id));
        for n in [format!("{}.sfo", job.dir), format!("{}_icon0.png", job.dir), format!("sce_bu_{}.sfo", job.dir),
                  format!("sce_bu_{}_icon0.png", job.dir)] {
            let p = meta.join(&n);
            // the system's own copy of param.sfo says the slot's title id: a converted backup leaves it out
            if job.as_title.is_some() && n.ends_with(".sfo") {
                continue;
            }
            // (the system's metadata here is of this console's saves, not of a backup opened)
            if job.from.is_none() && fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
                files.push(add_file(&mut z, &p, &format!("meta/{n}"), &mut done, total)?);
            }
        }
        let m = Manifest {
            kind: job.kind,
            title_id: out_title.to_string(),
            dir_name: job.dir.clone(),
            uid: job.uid,
            account_id: row.as_ref().map(|r| r.account_id).or(job.from.as_ref().and_then(|f| f.1)),
            db_row: row.clone().map(|r| if job.as_title.is_some() { r.with_title(out_title) } else { r }),
            fw: crate::sys::firmware().unwrap_or_default(),
            // an open backup of another console's save says that console, as the backup it came from does
            console: job.from.as_ref().map(|f| f.2.clone()).unwrap_or_else(console_id),
            created: now_unix(),
            maxpack: env!("CARGO_PKG_VERSION").to_string(),
            files,
            skipped,
            converted_from: job.as_title.as_ref().map(|_| job.title_id.clone()),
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
    if let Some((from, _, _)) = &job.from {
        log!("saves: open {} into an open backup", from.display());
    }
    log!("saves: {} backup of {}/{} (user {:08x}) to {}{}", job.kind.as_str(), job.title_id, job.dir, job.uid, job.dest.display(),
        job.as_title.as_ref().map(|t| format!(", converted to {t}")).unwrap_or_default());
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
        if let Some(t) = &job.as_title {
            v["as_title_id"] = json!(t);
        }
        s.last = Some(v);
        s.cur = None;
    });
    if let Some(state) = STATE.get() {
        state.wake();
    }
}

// ---- Restore: a backup back into its own slot (DESIGN.md "Saves", Restore) ----

/// A backup opened for a restore: its entries and its manifest, checked against each other.
fn open_backup(path: &Path) -> Result<(File, Vec<ZipEntry>, ReadManifest), String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let entries = logic::zip::read_index(&mut f, len)?;
    let me = entries.iter().find(|e| e.name == "manifest.json").ok_or("no manifest.json")?;
    if me.size > 16 << 20 {
        return Err("manifest.json is too large".into());
    }
    let mut bytes = vec![0u8; me.size as usize];
    f.seek(SeekFrom::Start(me.data_offset)).and_then(|_| f.read_exact(&mut bytes)).map_err(|e| format!("read manifest.json: {e}"))?;
    if logic::zip::crc32(0, &bytes) != me.crc {
        return Err("manifest.json is damaged (CRC)".into());
    }
    let m = logic::parse_manifest(&bytes)?;
    for (path, size, _, _) in &m.files {
        if !entries.iter().any(|e| &e.name == path && e.size == *size) {
            return Err(format!("{path} is missing or of another size"));
        }
    }
    Ok((f, entries, m))
}

/// Writes an entry of the backup to `to`, checking its CRC and its SHA-256 as it goes; the file is synced.
fn extract(f: &mut File, e: &ZipEntry, sha: &str, to: &Path, mode: u32, base: &mut u64, total: u64) -> Result<(), String> {
    f.seek(SeekFrom::Start(e.data_offset)).map_err(|err| format!("seek: {err}"))?;
    let mut w = File::create(to).map_err(|err| format!("{}: {err}", to.display()))?;
    let (mut left, mut crc, mut h) = (e.size, 0u32, Sha256::new());
    let mut buf = vec![0u8; CHUNK];
    while left > 0 {
        if cancelled() {
            return Err(STOPPED.into());
        }
        let n = left.min(CHUNK as u64) as usize;
        f.read_exact(&mut buf[..n]).map_err(|err| format!("read {}: {err}", e.name))?;
        crc = logic::zip::crc32(crc, &buf[..n]);
        h.update(&buf[..n]);
        w.write_all(&buf[..n]).map_err(|err| match err.raw_os_error() {
            Some(28) => format!("{} does not fit in the save (no space left in it)", e.name),
            _ => format!("write {}: {err}", to.display()),
        })?;
        left -= n as u64;
        *base += n as u64;
        progress("restore_write", *base, total);
    }
    if crc != e.crc || sha256::hex(&h.finish()) != sha {
        return Err(format!("{} is damaged in the backup", e.name));
    }
    w.sync_all().map_err(|err| format!("sync {}: {err}", to.display()))?;
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(to, fs::Permissions::from_mode(mode & 0o7777));
    Ok(())
}

/// Writes the entry `name` of a backup opened to `to`, checked against the backup's CRC and SHA-256 of it, for a
/// backup's job (its progress is the stage `copy_image`).
fn unpack(f: &mut File, entries: &[ZipEntry], m: &ReadManifest, name: &str, to: &Path, done: &mut u64, total: u64) -> Result<(), String> {
    let e = entries.iter().find(|e| e.name == name).ok_or_else(|| format!("{name} is not in the backup"))?;
    let sha = m.files.iter().find(|x| x.0 == name).map(|x| x.3.clone()).ok_or_else(|| format!("{name} is not in the backup's manifest"))?;
    f.seek(SeekFrom::Start(e.data_offset)).map_err(|err| format!("seek: {err}"))?;
    let mut w = File::create(to).map_err(|err| format!("{}: {err}", to.display()))?;
    let (mut left, mut crc, mut h) = (e.size, 0u32, Sha256::new());
    let mut buf = vec![0u8; CHUNK];
    while left > 0 {
        if cancelled() {
            return Err(STOPPED.into());
        }
        let n = left.min(CHUNK as u64) as usize;
        f.read_exact(&mut buf[..n]).map_err(|err| format!("read {name}: {err}"))?;
        crc = logic::zip::crc32(crc, &buf[..n]);
        h.update(&buf[..n]);
        w.write_all(&buf[..n]).map_err(|err| format!("write {}: {err}", to.display()))?;
        left -= n as u64;
        *done += n as u64;
        progress("copy_image", *done, total);
    }
    if crc != e.crc || sha256::hex(&h.finish()) != sha {
        return Err(format!("{name} is damaged in the backup"));
    }
    w.sync_all().map_err(|err| format!("sync {}: {err}", to.display()))
}

/// The SHA-256 of a file.
fn sha_of(p: &Path) -> Result<String, String> {
    let mut r = File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let (mut h, mut buf) = (Sha256::new(), vec![0u8; CHUNK]);
    loop {
        let n = r.read(&mut buf).map_err(|e| format!("read {}: {e}", p.display()))?;
        if n == 0 {
            return Ok(sha256::hex(&h.finish()));
        }
        h.update(&buf[..n]);
    }
}

/// The system (or a game) has this save image mounted now: getmntinfo shows it as a mount's source.
fn mounted(img: &Path) -> bool {
    let want = img.to_string_lossy().into_owned();
    let mut p: *mut libc::statfs = std::ptr::null_mut();
    let n = unsafe { libc::getmntinfo(&mut p, libc::MNT_NOWAIT) };
    if n <= 0 || p.is_null() {
        // Unknown: counted as mounted, the restore is refused.
        return true;
    }
    unsafe { std::slice::from_raw_parts(p, n as usize) }.iter()
        .any(|fs| crate::launch::c_field(&fs.f_mntfromname).contains(&want))
}

/// What keeps a slot from being written now: its game runs (or the process list cannot be read), or it is mounted.
/// Any game counts (one may use another title's saves), and a process list that cannot be read too.
fn slot_busy(state: &State, img: &Path) -> Option<(&'static str, String)> {
    if let Some(g) = crate::jobs::game_running(state) {
        return Some(("game_running", format!("close the game first ({g})")));
    }
    mounted(img).then(|| ("save_in_use", format!("{} is in use by the system; close the game or restart the console", img.display())))
}

struct Restore {
    src: PathBuf,
    /// The backup as it was opened and checked in `restore`: the job reads only through this handle.
    file: File,
    entries: Vec<ZipEntry>,
    manifest: ReadManifest,
    uid: u32,
    title_id: String,
    dir: String,
    kind: Kind,
    slot: PathBuf,
    /// The slot's key file, for a PS4 save (`<dir>.bin`).
    key: Option<PathBuf>,
    size: u64,
    /// The backup goes to another user's or another save's slot than its own.
    transfer: bool,
}

/// POST /api/saves/restore `{"drive","name","uid","title_id","dir"[,"other_game":true]}`: the backup goes into the
/// target slot `uid`, `title_id`, `dir` (`logic::check_restore` says which: its own for an exact one, any save of the
/// same game for an open one, which then becomes the target user's; with `other_game` an open one also into a save
/// of another game of the same console family, a region change). (status, JSON).
pub fn restore(state: &State, body: &[u8]) -> (u16, Value) {
    let Ok(req) = serde_json::from_slice::<Value>(body) else { return refuse(400, "bad_request", "expected a JSON object") };
    let s = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (drive, name, uid_s, title_id, dir) = (s("drive"), s("name"), s("uid"), s("title_id"), s("dir"));
    let other_game = req.get("other_game").and_then(Value::as_bool).unwrap_or(false);
    let uid = u32::from_str_radix(&uid_s, 16).ok().filter(|_| uid_s.len() == 8);
    let Some(uid) = uid.filter(|_| logic::is_backup_name(&name) && logic::valid_title_id(&title_id) && logic::valid_dir(&dir)) else {
        return refuse(400, "bad_request", "expected drive, name, and the target slot: uid, title_id, dir");
    };
    if dir.starts_with("sce_bu_") {
        return refuse(400, "bad_request", "the system's spare copy is never a target");
    }
    let Some(src) = source_dir(&drive).map(|d| d.join(&name)).filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_file())) else {
        return refuse(404, "not_found", "no such backup");
    };
    if QUIT.load(Ordering::SeqCst) {
        return refuse(503, "stopping", "MaxPack is quitting");
    }
    let (file, entries, m) = match open_backup(&src) {
        Ok(x) => x,
        Err(e) => return refuse(422, "bad_backup", e),
    };
    if m.kind == Kind::Decrypted && !m.skipped.is_empty() {
        return refuse(409, "incomplete_backup", format!("this backup left out {}: restoring it would lose them", m.skipped.join("; ")));
    }
    if m.kind == Kind::Decrypted && !m.files.iter().any(|f| f.0.starts_with("files/")) {
        return refuse(422, "bad_backup", "this backup has no file of the save");
    }
    // An exact backup of a PS4 save carries its key: one without it is not whole
    if m.kind == Kind::Encrypted && logic::is_ps4(&m.title_id) {
        let k = format!("image/{}", logic::key_name(&m.dir_name));
        if !m.files.iter().any(|f| f.0 == k) {
            return refuse(422, "bad_backup", format!("this backup of a PS4 save has no {k}"));
        }
    }
    // The target is the one the page asked for; the manifest (not the file name) says whether the backup may go there.
    if let Err(r) = logic::check_restore(&m, uid, &title_id, &dir, &console_id(), other_game) {
        return refuse(409, r.code(), match r {
            logic::RestoreRefusal::OtherConsole => "an exact backup goes back only to the console that made it".to_string(),
            logic::RestoreRefusal::OtherSlot => "an exact backup goes back only to its own save".to_string(),
            logic::RestoreRefusal::OtherGame => format!("this backup is of another game ({})", m.title_id),
            logic::RestoreRefusal::Converted => format!("this backup was converted from {} for another console: send it there; here, \
                restore an open backup into the other game's save", m.converted_from.as_deref().unwrap_or("another title")),
        });
    }
    let slot = image_path(uid, &title_id, &dir);
    let size = match fs::symlink_metadata(&slot) {
        Ok(x) if x.is_file() => x.len(),
        _ => return refuse(404, "no_slot", format!("{} is not there: play the game and save once with that user, then restore", slot.display())),
    };
    let key = key_path(uid, &title_id, &dir);
    if key.as_ref().is_some_and(|k| !fs::symlink_metadata(k).is_ok_and(|x| x.is_file())) {
        return refuse(404, "no_slot", format!("{}: the PS4 save has no key beside its image", slot.display()));
    }
    let transfer = logic::is_transfer(&m, uid, &title_id, &dir, &console_id());
    // An open backup's files must fit in the target slot's image (its own size, as the game made it): refused here,
    // before the automatic backup, rather than failing half way inside the work copy.
    let files: u64 = m.files.iter().filter(|f| f.0.starts_with("files/") && !f.0.starts_with("files/sce_sys/")).map(|f| f.1).sum();
    if m.kind == Kind::Decrypted && files > size {
        return refuse(507, "too_big", format!("the backup's files ({files} bytes) do not fit in that save's image ({size} bytes)"));
    }
    if let Some((code, detail)) = slot_busy(state, &slot) {
        return refuse(409, code, detail);
    }
    // The automatic backup (on /data) and the new image's work copy, with the margin of a backup.
    let need = size.saturating_mul(3).saturating_add(DATA_MARGIN);
    if crate::storage::free("/data").map_or(true, |f| f < need) {
        return refuse(507, "no_space", format!("/data needs about {need} bytes free"));
    }
    let _gate = crate::jobs::gate();
    if let Some(b) = maxpack_logic::job::busy(!crate::installer::idle(), crate::verify::running(), crate::receive::active(),
        crate::copy::active(), active())
    {
        return refuse(409, b.code(), b.detail());
    }
    with(|c| {
        c.cur = Some(Cur { title_id: title_id.clone(), dir: dir.clone(), kind: "restore", drive: drive.clone(),
            stage: "restore_check", done: 0, total: size, cancel: false })
    });
    let job = Restore { src, file, entries, uid, title_id, dir, kind: m.kind, manifest: m, slot, key, size, transfer };
    if let Err(e) = std::thread::Builder::new().name("saves".into()).spawn(move || restore_worker(job)) {
        with(|c| c.cur = None);
        return refuse(500, "io_error", format!("cannot start the restore: {e}"));
    }
    (200, json!({"ok": true}))
}

/// The new image of the slot, built in WORK_JOB/new: the backup's image (exact), or the slot's own image with the
/// backup's files put in it (open: its `sce_sys/keystone` and `sce_sys/param.sfo` are the slot's, kept).
fn build_image(job: &Restore, new: &Path) -> Result<String, String> {
    let mut f = job.file.try_clone().map_err(|e| format!("the backup: {e}"))?;
    let (entries, m) = (&job.entries, &job.manifest);
    let entry = |p: &str| entries.iter().find(|e| e.name == p).cloned().ok_or(format!("{p} is not in the backup"));
    match job.kind {
        Kind::Encrypted => {
            let p = format!("image/sdimg_{}", job.dir);
            let (_, _, mode, sha) = m.files.iter().find(|x| x.0 == p).ok_or(format!("{p} is not in the manifest"))?.clone();
            let e = entry(&p)?;
            let mut base = 0;
            extract(&mut f, &e, &sha, new, mode, &mut base, e.size)?;
            // A PS4 save's key comes with its image (WORK_JOB/new.bin), checked as any file of the backup
            if job.key.is_some() {
                let k = format!("image/{}", logic::key_name(&job.dir));
                let (_, _, kmode, ksha) = m.files.iter().find(|x| x.0 == k).ok_or(format!("{k} is not in the manifest"))?.clone();
                let ke = entry(&k)?;
                let mut kbase = 0;
                extract(&mut f, &ke, &ksha, &new.with_extension("bin"), kmode, &mut kbase, ke.size)?;
            }
            Ok(sha)
        }
        Kind::Decrypted => {
            let before = stamp(&job.slot);
            let copied = copy_file(&job.slot, new, "restore_write", 0, job.size.saturating_mul(2))?;
            if before.is_none() || stamp(&job.slot) != before || copied != before.map_or(0, |b| b.0) {
                return Err("the save changed while it was copied (is its game running?); try again with the game closed".into());
            }
            let r = mount(new, job.key.as_deref());
            if r != 0 {
                return Err(format!("cannot open the slot's image (mount 0x{:08x})", r as u32));
            }
            let kept = |rel: &str| rel == "sce_sys/keystone" || rel == "sce_sys/param.sfo";
            let wanted: Vec<(String, u32, String)> = m.files.iter()
                .filter_map(|(p, _, mode, sha)| p.strip_prefix("files/").map(|r| (r.to_string(), *mode, sha.clone())))
                .filter(|(r, _, _)| !kept(r))
                .collect();
            {
                let _m = Mounted;
                // The files take the owner of the slot's own sce_sys/param.sfo.
                let owner = fs::symlink_metadata(Path::new(MNT).join("sce_sys/param.sfo")).map(|x| (x.uid(), x.gid())).unwrap_or((0, 0));
                // What the slot had besides sce_sys goes; the backup's files come in their place.
                let (mut old, mut skipped) = (Vec::new(), Vec::new());
                walk(Path::new(MNT), "", &mut old, &mut skipped);
                if !skipped.is_empty() {
                    return Err(format!("the slot's image cannot be read whole: {}", skipped.join("; ")));
                }
                for rel in old.iter().filter(|r| !r.starts_with("sce_sys/")) {
                    fs::remove_file(Path::new(MNT).join(rel)).map_err(|e| format!("remove {rel} in the slot's image: {e}"))?;
                }
                // The folders left empty outside sce_sys go too (deepest first).
                let mut dirs: Vec<PathBuf> = old.iter().filter(|r| !r.starts_with("sce_sys/"))
                    .flat_map(|r| Path::new(r).ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()).map(Path::to_path_buf).collect::<Vec<_>>())
                    .collect();
                dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
                dirs.dedup();
                for d in dirs {
                    let _ = fs::remove_dir(Path::new(MNT).join(d));
                }
                let mut base = copied;
                let total = copied.saturating_add(wanted.iter().map(|(r, _, _)| entry(&format!("files/{r}")).map_or(0, |e| e.size)).sum());
                for (rel, mode, sha) in &wanted {
                    let to = Path::new(MNT).join(rel);
                    if let Some(parent) = to.parent() {
                        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                        let mut a = Path::new(rel).parent();
                        while let Some(d) = a.filter(|d| !d.as_os_str().is_empty()) {
                            let _ = std::os::unix::fs::chown(Path::new(MNT).join(d), Some(owner.0), Some(owner.1));
                            a = d.parent();
                        }
                    }
                    let mode = if mode & 0o777 == 0 { 0o644 } else { *mode };
                    extract(&mut f, &entry(&format!("files/{rel}"))?, sha, &to, mode, &mut base, total)?;
                    std::os::unix::fs::chown(&to, Some(owner.0), Some(owner.1)).map_err(|e| format!("chown {rel}: {e}"))?;
                }
            }
            // Read back from a fresh mount: every file as the backup has it.
            let r = mount(new, job.key.as_deref());
            if r != 0 {
                return Err(format!("cannot open the new image to check it (mount 0x{:08x})", r as u32));
            }
            let m = Mounted;
            for (rel, _, sha) in &wanted {
                if &sha_of(&Path::new(MNT).join(rel))? != sha {
                    return Err(format!("{rel} reads back wrong from the new image"));
                }
            }
            m.finish()?;
            sha_of(new)
        }
    }
}

fn restore_run(state: &State, job: &Restore) -> Result<String, String> {
    let before = stamp(&job.slot);
    // 1. The slot as it is now, as an exact backup that MaxPack never deletes.
    progress("auto_backup", 0, job.size);
    let auto = Job { uid: job.uid, title_id: job.title_id.clone(), dir: job.dir.clone(), kind: Kind::Encrypted,
        dest: PathBuf::from(AUTO), img: job.slot.clone(), key: job.key.clone(), size: job.size, from: None, as_title: None };
    let (auto_path, _) = run(&auto).map_err(|e| if e == STOPPED { e } else { format!("the automatic backup failed, nothing was restored: {e}") })?;
    let auto_name = auto_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // 2. The new image, apart.
    let _ = fs::remove_dir_all(WORK_JOB);
    let _work = WorkJob;
    fs::create_dir_all(WORK_JOB).map_err(|e| format!("{WORK_JOB}: {e}"))?;
    let new_dir = Path::new(WORK_JOB).join(&job.title_id);
    fs::create_dir_all(&new_dir).map_err(|e| format!("{}: {e}", new_dir.display()))?;
    let new = new_dir.join(format!("sdimg_{}", job.dir));
    let new_sha = build_image(job, &new)?;
    // 3. Beside the slot, then over it in one rename; never with the game open or the save mounted, nor when the
    // slot changed since its automatic backup.
    progress("restore_swap", 0, job.size);
    let folder = job.slot.parent().ok_or("no slot folder")?;
    let tmp = folder.join(format!(".sdimg_{}.maxpack-new", job.dir));
    // An exact backup of a PS4 save brings its key too: it goes in with the image (an open one keeps the slot's)
    let new_key = Some(new.with_extension("bin")).filter(|_| job.kind == Kind::Encrypted && job.key.is_some());
    let tmp_key = folder.join(format!(".{}.maxpack-new", logic::key_name(&job.dir)));
    let meta = fs::symlink_metadata(&job.slot).map_err(|e| format!("{}: {e}", job.slot.display()))?;
    let placed = (|| -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        copy_file(&new, &tmp, "restore_swap", 0, job.size)?;
        if sha_of(&tmp)? != new_sha {
            return Err("the image copied beside the slot reads back wrong; nothing was restored".into());
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(meta.mode() & 0o7777)).map_err(|e| format!("chmod: {e}"))?;
        std::os::unix::fs::chown(&tmp, Some(meta.uid()), Some(meta.gid())).map_err(|e| format!("chown: {e}"))?;
        let key_before = job.key.as_ref().map(|k| stamp(k));
        let (key, old_key) = match (&new_key, &job.key) {
            // the same key as the slot's (the usual case): only the image changes
            (Some(nk), Some(k)) if fs::read(nk).ok().is_some_and(|n| fs::read(k).ok().as_ref() == Some(&n)) => (None, None),
            (Some(nk), Some(k)) => {
                let km = fs::symlink_metadata(k).map_err(|e| format!("{}: {e}", k.display()))?;
                let old = fs::read(k).map_err(|e| format!("{}: {e}", k.display()))?;
                fs::copy(nk, &tmp_key).map_err(|e| format!("{}: {e}", tmp_key.display()))?;
                File::open(&tmp_key).and_then(|f| f.sync_all()).map_err(|e| format!("sync {}: {e}", tmp_key.display()))?;
                if sha_of(&tmp_key)? != sha_of(nk)? {
                    return Err("the key copied beside the slot reads back wrong; nothing was restored".into());
                }
                fs::set_permissions(&tmp_key, fs::Permissions::from_mode(km.mode() & 0o7777)).map_err(|e| format!("chmod: {e}"))?;
                std::os::unix::fs::chown(&tmp_key, Some(km.uid()), Some(km.gid())).map_err(|e| format!("chown: {e}"))?;
                (Some(k.clone()), Some((old, km)))
            }
            _ => (None, None),
        };
        if cancelled() {
            return Err(STOPPED.into());
        }
        if let Some((_, detail)) = slot_busy(state, &job.slot) {
            return Err(detail);
        }
        if stamp(&job.slot) != before || job.key.as_ref().map(|k| stamp(k)) != key_before {
            return Err("the save changed since its automatic backup (is its game running?); nothing was restored".into());
        }
        // A new key and image: the image is first made ".maxpack-ready", then the key goes in, then the image. Cut
        // short there, `saves::init` finishes it: a ready image with no new key left is put in place.
        let tmp = if key.is_some() {
            let ready = folder.join(format!(".sdimg_{}.maxpack-ready", job.dir));
            fs::rename(&tmp, &ready).map_err(|e| format!("rename {}: {e}", tmp.display()))?;
            if let Ok(d) = File::open(folder) {
                let _ = d.sync_all();
            }
            ready
        } else {
            tmp.clone()
        };
        if let Some(k) = &key {
            if let Err(e) = fs::rename(&tmp_key, k) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("rename over {}: {e}", k.display()));
            }
            if let Ok(d) = File::open(folder) {
                let _ = d.sync_all();
            }
        }
        if let Err(e) = fs::rename(&tmp, &job.slot) {
            if let (Some(k), Some((old, km))) = (&key, &old_key) {
                let back = (|| -> std::io::Result<()> {
                    fs::write(&tmp_key, old)?;
                    fs::set_permissions(&tmp_key, fs::Permissions::from_mode(km.mode() & 0o7777))?;
                    std::os::unix::fs::chown(&tmp_key, Some(km.uid()), Some(km.gid()))?;
                    fs::rename(&tmp_key, k)
                })();
                if let Err(be) = back {
                    log!("saves: put the old key of {} back: {be}", k.display());
                    let _ = fs::remove_file(&tmp);
                    return Err(format!("rename over {}: {e}; the save's key was changed and could not be put back: \
                        restore the automatic backup", job.slot.display()));
                }
            }
            let _ = fs::remove_file(&tmp);
            return Err(format!("rename over {}: {e}", job.slot.display()));
        }
        if let Ok(d) = File::open(folder) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = placed {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&tmp_key);
        return Err(e);
    }
    Ok(auto_name)
}

fn restore_worker(job: Restore) {
    log!("saves: restore {} into {} ({}{}{})", job.src.display(), job.slot.display(), job.kind.as_str(),
        if job.transfer { ", from another user or save" } else { "" },
        if job.manifest.title_id != job.title_id { format!(", from another game: {}", job.manifest.title_id) } else { String::new() });
    let state = STATE.get().cloned();
    let r = match &state {
        Some(st) => restore_run(st, &job),
        None => Err("not ready".into()),
    };
    let end = match &r {
        Ok(auto) => {
            log!("saves: restored {} (the slot as it was: {AUTO}/{auto})", job.slot.display());
            json!({"end": "done", "auto": auto})
        }
        Err(e) if e == STOPPED => {
            log!("saves: restore into {} cancelled; the slot was not changed", job.slot.display());
            json!({"end": "cancelled"})
        }
        Err(e) => {
            log!("saves: restore into {} failed: {e}", job.slot.display());
            json!({"end": "failed", "detail": e})
        }
    };
    with(|s| {
        s.seq += 1;
        let mut v = end;
        v["seq"] = json!(s.seq);
        v["title_id"] = json!(job.title_id);
        v["dir"] = json!(job.dir);
        v["kind"] = json!("restore");
        v["uid"] = json!(format!("{:08x}", job.uid));
        v["transfer"] = json!(job.transfer);
        s.last = Some(v);
        s.cur = None;
    });
    if let Some(st) = state {
        st.wake();
    }
}

// ---- Upload: a backup from the PC (DESIGN.md "Saves", Upload) ----

/// One upload at a time: its pieces and its finish.
static UPLOAD: Mutex<()> = Mutex::new(());

fn upload_part(name: &str) -> PathBuf {
    Path::new(HOME).join(logic::part_name(name))
}

/// PUT /api/saves/upload?name=<n>&offset=<o>: the body (Content-Length `len`, of which `pre` came with the head)
/// goes at `offset` of `<HOME>/<n>.part` (0 starts it again). Behind the pairing code. `Expect: 100-continue` is
/// answered only once the piece is taken, so a refused one is never sent. (status, JSON).
pub fn upload_put(state: &State, head: &str, query: &str, pre: &[u8], len: Option<u64>, conn: &mut std::net::TcpStream, peer: std::net::IpAddr) -> (u16, Value) {
    use maxpack_logic::receive::{parse_offset, query_param};
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    if let Err(r) = crate::receive::gate(state, head, query, peer) {
        let a: crate::receive::Answer = r.into();
        return (a.status, a.body);
    }
    let Some(len) = len else { return refuse(411, "length_required", "a piece needs its Content-Length") };
    let (Some(name), Some(offset)) = (query_param(query, "name"), query_param(query, "offset").and_then(parse_offset)) else {
        return refuse(400, "bad_request", "expected ?name=<backup>&offset=<n>");
    };
    let _lock = match UPLOAD.try_lock() {
        Ok(l) => l,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return refuse(409, "upload_running", "another upload is under way"),
    };
    if QUIT.load(Ordering::SeqCst) {
        return refuse(503, "stopping", "MaxPack is quitting");
    }
    let part = upload_part(name);
    let have = fs::symlink_metadata(&part).ok().filter(|m| m.is_file()).map(|m| m.len());
    if let Err((status, code, detail)) = logic::upload_check(name, offset, have, len) {
        return refuse(status, code, detail);
    }
    if Path::new(HOME).join(name).exists() {
        return refuse(409, "exists", format!("{name} is already on the console"));
    }
    // An upload starts only with no other job at work (and none starts while it goes on: `active`).
    if offset == 0 {
        if let Some(b) = maxpack_logic::job::busy(!crate::installer::idle(), crate::verify::running(), crate::receive::active(),
            crate::copy::active(), with(|s| s.cur.is_some()))
        {
            return refuse(409, b.code(), b.detail());
        }
    }
    // What came so far is on /data already: only this piece needs room.
    let need = len.saturating_add(DATA_MARGIN);
    if crate::storage::free("/data").map_or(true, |f| f < need) {
        return refuse(507, "no_space", format!("/data needs about {need} bytes free"));
    }
    UPLOAD_AT.store(crate::sys::uptime_ms().max(1), Ordering::SeqCst);
    if let Err(e) = fs::create_dir_all(HOME) {
        return refuse(500, "io_error", format!("{HOME}: {e}"));
    }
    let f = match fs::OpenOptions::new().write(true).create(true).truncate(offset == 0).custom_flags(libc::O_NOFOLLOW).open(&part) {
        Ok(f) => f,
        Err(e) => return refuse(500, "io_error", format!("{}: {e}", part.display())),
    };
    let expect = head.lines().any(|l| l.split_once(':').is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("expect") && v.trim().eq_ignore_ascii_case("100-continue")));
    if expect && conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
        return refuse(400, "bad_request", "the connection went");
    }
    let mut buf = vec![0u8; CHUNK];
    let mut written = 0u64;
    let mut pre = &pre[..pre.len().min(len as usize)];
    while written < len {
        let n = if !pre.is_empty() {
            let n = pre.len().min(CHUNK);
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
        // Rest mode: the piece waits for the wake; a connection gone meantime ends the piece as any cut does.
        crate::rest::wait_awake();
        if let Err(e) = f.write_all_at(&buf[..n], offset + written) {
            return refuse(500, "io_error", format!("write {}: {e}", part.display()));
        }
        written += n as u64;
        UPLOAD_AT.store(crate::sys::uptime_ms().max(1), Ordering::SeqCst);
    }
    // A piece cut short: what came stays, and the PC goes on from `have`.
    let _ = f.sync_all();
    let have = offset + written;
    if written < len {
        return (400, json!({"ok": false, "code": "short", "detail": "the piece was cut short", "have": have}));
    }
    (200, json!({"ok": true, "have": have}))
}

/// POST /api/saves/upload/finish `{"name","size"}`: the upload must be `size` bytes and a whole backup (its zip
/// index, its manifest, and every file listed with its CRC and SHA-256); then it is listed under its name. One that
/// is not is deleted. (status, JSON).
pub fn upload_finish(body: &[u8]) -> (u16, Value) {
    let Ok(req) = serde_json::from_slice::<Value>(body) else { return refuse(400, "bad_request", "expected a JSON object") };
    let name = req.get("name").and_then(Value::as_str).unwrap_or("");
    let Some(size) = req.get("size").and_then(Value::as_u64).filter(|_| logic::is_backup_name(name)) else {
        return refuse(400, "bad_request", "expected name (a .mpsave) and size");
    };
    let _lock = match UPLOAD.try_lock() {
        Ok(l) => l,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return refuse(409, "upload_running", "another upload is under way"),
    };
    let (part, to) = (upload_part(name), Path::new(HOME).join(name));
    let have = fs::symlink_metadata(&part).ok().filter(|m| m.is_file()).map(|m| m.len());
    if have != Some(size) {
        return refuse(409, "bad_offset", format!("the upload has {} bytes, not {size}", have.unwrap_or(0)));
    }
    if to.exists() {
        return refuse(409, "exists", format!("{name} is already on the console"));
    }
    let checked = check_whole(&part).and_then(|m| {
        if logic::name_matches(name, &m) { Ok(()) } else { Err(format!("{name} is not the name of the backup inside ({}, {}, {:08x})", m.title_id, m.dir_name, m.uid)) }
    });
    UPLOAD_AT.store(0, Ordering::SeqCst);
    if let Err(e) = checked {
        let _ = fs::remove_file(&part);
        log!("saves: upload {name} refused: {e}");
        return refuse(422, "bad_backup", e);
    }
    if let Err(e) = fs::rename(&part, &to) {
        return refuse(500, "io_error", format!("rename {}: {e}", part.display()));
    }
    if let Ok(d) = File::open(HOME) {
        let _ = d.sync_all();
    }
    log!("saves: uploaded {name} ({size} bytes)");
    (200, json!({"ok": true, "name": name}))
}

/// A backup is whole: `open_backup`, and every file its manifest lists reads with its CRC and SHA-256. Its manifest.
fn check_whole(path: &Path) -> Result<ReadManifest, String> {
    let (mut f, entries, m) = open_backup(path)?;
    let mut buf = vec![0u8; CHUNK];
    for (p, _, _, sha) in &m.files {
        let e = entries.iter().find(|e| &e.name == p).ok_or(format!("{p} is not in the backup"))?;
        f.seek(SeekFrom::Start(e.data_offset)).map_err(|err| format!("seek: {err}"))?;
        let (mut left, mut crc, mut h) = (e.size, 0u32, Sha256::new());
        while left > 0 {
            let n = left.min(CHUNK as u64) as usize;
            f.read_exact(&mut buf[..n]).map_err(|err| format!("read {p}: {err}"))?;
            crc = logic::zip::crc32(crc, &buf[..n]);
            h.update(&buf[..n]);
            left -= n as u64;
        }
        if crc != e.crc || &sha256::hex(&h.finish()) != sha {
            return Err(format!("{p} is damaged in the backup"));
        }
    }
    Ok(m)
}

// ---- Diagnosis: a save that does not mount (DESIGN.md "Saves", probe) ----

/// GET /api/saves/probe?uid=&title_id=&dir=: copies of the save's image (and a PS4 save's key) are made in
/// `.work/probe/<title>/` and, beside the slot, as `.sdimg_<dir>.maxpack-probe` (`.<dir>.bin.maxpack-probe`); each is
/// tried with `mp_saves_probe` and deleted. Nothing of the slot itself is mounted or changed. (status, JSON).
pub fn probe(query: &str) -> (u16, Value) {
    use maxpack_logic::receive::query_param;
    let q = |k: &str| query_param(query, k).unwrap_or("").to_string();
    let (uid_s, title_id, dir) = (q("uid"), q("title_id"), q("dir"));
    let Some(uid) = u32::from_str_radix(&uid_s, 16).ok().filter(|_| uid_s.len() == 8 && logic::valid_title_id(&title_id) && logic::valid_dir(&dir)) else {
        return refuse(400, "bad_request", "expected uid, title_id, dir");
    };
    let _gate = crate::jobs::gate();
    if active() {
        return refuse(409, "saves_running", "a backup or restore is under way");
    }
    let img = image_path(uid, &title_id, &dir);
    let key = key_path(uid, &title_id, &dir);
    let folder = img.parent().map(Path::to_path_buf).unwrap_or_default();
    let work = Path::new(WORK).join("probe").join(&title_id);
    let places = [
        (work.join(format!("sdimg_{dir}")), key.as_ref().map(|_| work.join(logic::key_name(&dir)))),
        (folder.join(format!(".sdimg_{dir}.maxpack-probe")), key.as_ref().map(|_| folder.join(format!(".{}.maxpack-probe", logic::key_name(&dir))))),
    ];
    let _ = fs::create_dir_all(&work);
    let _ = fs::create_dir_all("/mnt/pfs");
    let mut results = Vec::new();
    for (i, (pimg, pkey)) in places.iter().enumerate() {
        let made = fs::copy(&img, pimg).and_then(|_| match (&key, pkey) {
            (Some(k), Some(pk)) => fs::copy(k, pk).map(|_| ()),
            _ => Ok(()),
        });
        let mut v = json!({"place": i, "image": pimg.display().to_string()});
        match made {
            Err(e) => v["copy_error"] = json!(e.to_string()),
            Ok(()) => {
                let mut out = vec![0u8; 1024];
                let k = pkey.as_ref().map(|p| cstr(&p.to_string_lossy()));
                let r = unsafe {
                    mp_saves_probe(cstr(&pimg.to_string_lossy()).as_ptr(), k.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                        cstr(MNT).as_ptr(), out.as_mut_ptr().cast(), out.len())
                };
                let end = out.iter().position(|&b| b == 0).unwrap_or(out.len());
                v["probe"] = if r == 0 { serde_json::from_slice(&out[..end]).unwrap_or(Value::Null) } else { json!("out too small") };
            }
        }
        let _ = fs::remove_file(pimg);
        if let Some(pk) = pkey {
            let _ = fs::remove_file(pk);
        }
        results.push(v);
    }
    let _ = fs::remove_dir_all(Path::new(WORK).join("probe"));
    log!("saves: probe of {title_id}/{dir}: {}", json!(results));
    (200, json!({"ok": true, "results": results}))
}
