//! Game discovery over the scan roots (DESIGN.md).
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use maxpack_logic::dups::{claim, RANK_FOLDER, RANK_P5Z, RANK_PKG};
use maxpack_logic::image_mount::Hold;
use maxpack_logic::images::ImageFs;
use maxpack_logic::p5z::{refusal, Refusal, Unplayable};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Packing {
    Plain,
    Zstd,
    Lz4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Pkg,
    Folder(Packing),
    /// A .p5z played without installing it (crate::p5z).
    P5z,
}

/// /api/state's `kind` and `packing` of a source ("pkg" | "folder" | "p5z"; "plain" | "zstd" | "lz4" for a
/// folder), the names maxpack_logic takes them by.
pub fn kind_names(kind: Kind) -> (&'static str, Option<&'static str>) {
    match kind {
        Kind::Pkg => ("pkg", None),
        Kind::Folder(Packing::Plain) => ("folder", Some("plain")),
        Kind::Folder(Packing::Zstd) => ("folder", Some("zstd")),
        Kind::Folder(Packing::Lz4) => ("folder", Some("lz4")),
        Kind::P5z => ("p5z", None),
    }
}

#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub kind: Kind,
    pub title_id: String,
    pub title_name: String,
    pub version: String,
    /// Mount of the drive holding `path` ("/data", "/mnt/usb0"); an image game's is its image's.
    pub drive: String,
    /// .pkg, .p5z or image file size; 0 for folders.
    pub size: u64,
    pub backport: Option<PathBuf>,
    /// The image (`.exfat` or `.ffpkg`) that holds the game folder `path` (mounted under
    /// maxpack_logic::images::MOUNT_BASE, crate::image); for a duplicate or a held image, `path` is this file too (it
    /// is never mounted).
    pub image: Option<PathBuf>,
    /// The tool that has this image mounted (maxpack_logic::image_mount::foreign_mount, Ruling R6): `path` is the
    /// image file then, and the loop never builds, registers or mounts this source. None for every other source.
    pub held_by: Option<&'static str>,
}

impl Source {
    /// What lies in the scan root: an image game's image file, else `path`. The loop's exclude check goes by it.
    pub fn origin(&self) -> &Path {
        self.image.as_deref().unwrap_or(&self.path)
    }
}

/// The kind of an image game's image (`.exfat` or `.ffpkg`), by `src.image`'s file name; None for every other source.
pub fn image_fs(src: &Source) -> Option<ImageFs> {
    ImageFs::of_name(&src.image.as_ref()?.file_name()?.to_string_lossy())
}

pub struct ScanResult {
    pub games: Vec<Source>,
    pub duplicates: Vec<Source>,
    pub errors: Vec<(PathBuf, String)>,
    /// Sources still being copied (stability_wait_seconds), and the images in `retry_images`: path and title
    /// id when known. Skipped this pass, but not gone: the caller keeps their entry, registration and cache.
    pub unstable: Vec<(PathBuf, Option<String>)>,
    /// Disk images where a source could be: the ShadowMountPlus kinds, listed and never mounted (design stage 3),
    /// and each image (.exfat or .ffpkg), read without mounting it, with its title id or why MaxPack does not play it.
    pub images: Vec<Image>,
    /// .p5z files the engine refuses (cut short, damaged, too many volumes): not games.
    pub unplayable: Vec<(PathBuf, Unplayable)>,
    /// Images (.exfat or .ffpkg) tried again next pass as they are (MaxPack does not mount now, or they or the mount
    /// table could not be read now): in `unstable` too, so their title is held and their entry and registration kept as
    /// for a source still being copied; unlike one being copied, their mount, if any, is kept (main.rs, Ruling R7).
    pub retry_images: Vec<PathBuf>,
    /// Excluded images (.exfat or .ffpkg, never opened) another tool has mounted, or may have (the mount table could
    /// not be read), with the titles MaxPack may know each by (maxpack_logic::image_mount::{hold, image_titles}). Not
    /// games: main.rs only keeps their titles out of purge and auto-remove, and a held one's launch gets no overlay of
    /// ours.
    pub excluded_held: Vec<(PathBuf, Hold, Vec<String>)>,
    /// The titles MaxPack may know each excluded image by, held or not (maxpack_logic::image_mount::image_titles):
    /// auto-remove leaves them alone, so an excluded image's tile stays although our mount of it is released.
    pub excluded_titles: Vec<String>,
}

/// The title of an earlier cache of a game folder in `image`'s mount point (its stamp source), the smallest if
/// several, so it is the same every pass.
fn cached_image_title(cached: &HashMap<PathBuf, String>, image: &Path) -> Option<String> {
    let mp = PathBuf::from(maxpack_logic::images::mount_point(image.to_str()?));
    cached.iter().filter(|(s, _)| s.starts_with(&mp)).map(|(_, t)| t.clone()).min()
}

/// A `.ffpkg`, `.exfat`, `.ffpfs` or `.ffpfsc` file (maxpack_logic::images::smp_image_kind).
#[derive(Clone, Debug)]
pub struct Image {
    pub path: PathBuf,
    pub kind: &'static str,
    /// From an image's (.exfat or .ffpkg) own param.json once it was read, else from a `[PPSA01234]` in the file name;
    /// None without one.
    pub title_id: Option<String>,
    /// Why MaxPack does not play this image (.exfat or .ffpkg): "not_exfat", "not_ufs2", "unreadable", "no_game",
    /// "bad_param" or "mount_failed". None for one it plays and for every other format.
    pub code: Option<&'static str>,
    /// The English reason of `code`.
    pub detail: Option<String>,
}

/// Seconds since the youngest max(mtime, ctime) of `paths` when that is under `wait` (SMP
/// sm_stability.c); None = stable. A clock in the future (negative age) counts as stable, as in SMP.
/// A path that cannot be stat'ed is ignored here (the scan reports it).
pub fn still_written(paths: &[PathBuf], wait: u64) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    if wait == 0 {
        return None;
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as i64;
    paths.iter().filter_map(|p| fs::metadata(p).ok())
        .map(|m| now - m.mtime().max(m.ctime()))
        .filter(|&age| (0..wait as i64).contains(&age))
        .min()
        .map(|age| age as u64)
}

/// Records an unstable source; logs it once until it is stable again.
fn skip_unstable(result: &mut ScanResult, path: PathBuf, tid: Option<String>, age: u64) {
    let logged = UNSTABLE.get_or_init(|| Mutex::new(HashSet::new()));
    if logged.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone()) {
        let label = tid.clone().unwrap_or_else(|| path.display().to_string());
        log!("{label}: source still being written (changed {age} s ago), waiting");
    }
    result.unstable.push((path, tid));
}

/// Unstable sources already logged.
static UNSTABLE: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

type PkgParam = Result<(String, String, String), String>;
type PkgMemo = HashMap<PathBuf, (u64, SystemTime, PkgParam)>;
static PKG_MEMO: OnceLock<Mutex<PkgMemo>> = OnceLock::new();

fn pkg_param(path: &Path, size: u64, mtime: SystemTime) -> PkgParam {
    let memo = PKG_MEMO.get_or_init(|| Mutex::new(HashMap::new()));
    let mut memo = memo.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((old_size, old_mtime, result)) = memo.get(path) {
        if *old_size == size && *old_mtime == mtime {
            return result.clone();
        }
    }
    let result = crate::cache::peek_pkg(path);
    // Only deterministic results are memoized; a transient I/O error (USB waking up) retries next scan.
    let deterministic = match &result {
        Ok(_) => true,
        Err(e) => matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof),
    };
    let result = result.map_err(|e| e.to_string());
    if deterministic {
        memo.insert(path.to_path_buf(), (size, mtime, result.clone()));
    } else {
        memo.remove(path);
    }
    result
}

type P5zParam = Result<(String, String, String), Unplayable>;
type P5zMemo = HashMap<PathBuf, (u64, SystemTime, P5zParam)>;
static P5Z_MEMO: OnceLock<Mutex<P5zMemo>> = OnceLock::new();
/// The engine's refusals of the last pass not believed yet (maxpack_logic::p5z::refusal), by path:
/// (size, mtime, verdict). `scan` keeps them for the next pass only.
type P5zPending = HashMap<PathBuf, (u64, SystemTime, Unplayable)>;
static P5Z_PENDING: OnceLock<Mutex<P5zPending>> = OnceLock::new();

/// (title id, name, version) of a .p5z from the engine's description; the name is the title id
/// when the .p5z has none. A refusal of the engine is memoized by (size, mtime) once believed, so a
/// copy that ends later (another size or mtime) is read again. A first "damaged" is not believed
/// (a read error looks the same): it goes to `pending` and is tried again next pass, as a file that
/// cannot be opened, which is never memoized; the same verdict for the same file in the next pass
/// (`last`) is believed.
fn p5z_param(path: &Path, size: u64, mtime: SystemTime, last: &P5zPending, pending: &mut P5zPending)
    -> Result<(String, String, String), crate::p5z::OpenError> {
    use crate::p5z::OpenError;
    let memo = P5Z_MEMO.get_or_init(|| Mutex::new(HashMap::new()));
    let mut memo = memo.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((old_size, old_mtime, result)) = memo.get(path) {
        if *old_size == size && *old_mtime == mtime {
            return result.clone().map_err(OpenError::Unplayable);
        }
    }
    let result = match crate::p5z::open(path) {
        Ok(play) => {
            let i = play.info;
            let name = if i.name.is_empty() { i.title_id.clone() } else { i.name };
            Ok((i.title_id, name, i.version))
        }
        Err(OpenError::Unplayable(u)) if refusal(last.get(path), size, &mtime, &u) == Refusal::Retry => {
            memo.remove(path);
            let why = format!("cannot be read now, tried again next pass: {}", crate::p5z::reason(&u));
            pending.insert(path.to_path_buf(), (size, mtime, u));
            return Err(OpenError::Io(Error::other(why)));
        }
        Err(OpenError::Unplayable(u)) => Err(u),
        Err(e @ OpenError::Io(_)) => {
            memo.remove(path);
            return Err(e);
        }
    };
    memo.insert(path.to_path_buf(), (size, mtime, result.clone()));
    result.map_err(OpenError::Unplayable)
}

/// SMP order (resolve_backport_path_for_title): the game's own scan root, the other roots,
/// then /data/homebrew (SMP's installed backports) even when custom scanpath lines replace it
/// (maxpack_logic::exclude::backport_dirs). An excluded `backports` folder is never opened, and an
/// excluded backport in it is never used.
fn backport_for(owner: &Path, roots: &[String], exclude: &[String], tid: &str) -> Option<PathBuf> {
    for dir in maxpack_logic::exclude::backport_dirs(&owner.to_string_lossy(), roots, exclude) {
        let dir = PathBuf::from(dir);
        let exact = dir.join(tid);
        if exact.is_dir() && !excluded(&exact, exclude) {
            return Some(exact);
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut matches: Vec<_> = entries.flatten().map(|e| e.path())
            .filter(|p| !excluded(p, exclude))
            .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(tid)))
            .collect();
        matches.sort();
        if let Some(path) = matches.into_iter().next() {
            return Some(path);
        }
    }
    None
}

/// Source path (.pkg, .p5z or folder) -> TID of each cache dir, from the "source" of its `.done` stamp.
fn cached_sources() -> HashMap<PathBuf, String> {
    let Ok(rd) = fs::read_dir(crate::cache::CACHES) else { return HashMap::new() };
    rd.flatten()
        .filter_map(|e| {
            let tid = e.file_name().to_string_lossy().into_owned();
            let stamp: serde_json::Value = serde_json::from_slice(&fs::read(e.path().join(crate::cache::DONE)).ok()?).ok()?;
            Some((PathBuf::from(stamp["source"].as_str()?), tid))
        })
        .collect()
}

/// (title id, name, version) from the cache's sce_sys/param.json when that cache was built from `pkg`
/// (a .pkg or .p5z) as it is now: its `.done` recorded the file's current size and mtime
/// (maxpack_logic::fresh), whatever the console clock says. ponytail: trusts the cache; the file is
/// not opened then.
fn cached_param(cached: &HashMap<PathBuf, String>, pkg: &Path, size: u64, mtime: SystemTime) -> Option<(String, String, String)> {
    let dir = crate::cache::dir(cached.get(pkg)?);
    let stamp: serde_json::Value = serde_json::from_slice(&fs::read(dir.join(crate::cache::DONE)).ok()?).ok()?;
    if maxpack_logic::fresh::recorded_of(&stamp, &pkg.to_string_lossy()) != Some((size, maxpack_logic::fresh::ns(mtime))) {
        return None;
    }
    parse_param(&fs::read(dir.join("sce_sys/param.json")).ok()?).ok()
}

fn scan_error(result: &mut ScanResult, path: PathBuf, error: impl std::fmt::Display) {
    let message = error.to_string();
    log_once(&path, &message);
    result.errors.push((path, message));
}

/// An image (.exfat or .ffpkg) MaxPack does not play, of `kind` (its ImageFs::ext): in `images` with `code` and
/// `detail` (the page and the PC learn why there, not from `errors`), with `title_id` (its param.json's once read, else
/// its file name's), and logged once.
fn image_refused(result: &mut ScanResult, path: PathBuf, kind: &'static str, title_id: Option<String>,
    code: &'static str, why: String) {
    log_once(&path, &format!("cannot be played ({code}): {why}"));
    result.images.push(Image { path, kind, title_id, code: Some(code), detail: Some(why) });
}

/// Logs only new or changed messages per path: a bad entry would otherwise log every scan.
fn log_once(path: &Path, message: &str) {
    let logged = LOGGED.get_or_init(|| Mutex::new(HashMap::new()));
    let mut logged = logged.lock().unwrap_or_else(|e| e.into_inner());
    if logged.get(path).map(String::as_str) != Some(message) {
        log!("{}: {message}", path.display());
        logged.insert(path.to_path_buf(), message.to_string());
    }
}

/// Last logged scan error per path.
static LOGGED: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();

/// Sorted direct entries of `dir` without dot entries (macOS ._X.pkg AppleDouble files, as in
/// SMP); None when `dir` is gone.
fn list(dir: &Path, result: &mut ScanResult) -> Option<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        Err(e) => {
            scan_error(result, dir.to_path_buf(), e);
            return None;
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) if entry.file_name().to_string_lossy().starts_with('.') => {}
            Ok(entry) => paths.push(entry.path()),
            Err(e) => scan_error(result, dir.to_path_buf(), e),
        }
    }
    paths.sort();
    Some(paths)
}

/// `backports` in any case: an exFAT drive finds `Backports` under that name too (backport_for).
fn is_backports(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("backports"))
}

/// Candidate sources of one root: (its own entries sorted, the nested ones). Nested = the
/// entries, sorted, of each subfolder that is not a game folder, not `backports` and not itself a
/// root (SMP scan_depth=2). A path already in `listed` (this pass) is left out, and so is an `exclude`d
/// one (`excluded`), which is never opened: an excluded root is not listed, an excluded folder not
/// descended into. An excluded entry named as an image (.exfat or .ffpkg) goes to `skipped` (the scan only asks
/// whether another tool has it mounted).
/// ponytail: one level below a root only (SMP's default depth), and none below a drive root
/// (/mnt/usbN, /mnt/extN): its homebrew and etaHEN/games are roots of their own, and walking
/// every top folder of a drive (Movies/...) each pass costs too much on USB. A game two folders
/// down, or in another folder at a drive's root, needs its own scanpath line.
fn candidates(root: &Path, roots: &[String], exclude: &[String], listed: &mut HashSet<PathBuf>, result: &mut ScanResult,
    skipped: &mut Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut top, mut nested) = (Vec::new(), Vec::new());
    // Never opened: no listing, so no scan error for an unreadable one either.
    if excluded(root, exclude) {
        return (top, nested);
    }
    // By its name only: nothing excluded is opened, nor stat'ed.
    let mut skip = |path: PathBuf| {
        if path.file_name().is_some_and(|n| maxpack_logic::images::is_played_image_name(&n.to_string_lossy())) {
            skipped.push(path);
        }
    };
    let drive_root = root.parent() == Some(Path::new("/mnt"));
    for path in list(root, result).unwrap_or_default() {
        if excluded(&path, exclude) {
            skip(path);
            continue;
        }
        if is_backports(&path) || !listed.insert(path.clone()) {
            continue;
        }
        let descend = !drive_root && path.is_dir()
            && !(path.join("eboot.bin").is_file() && path.join("sce_sys/param.json").is_file())
            && !roots.iter().any(|r| Path::new(r) == path);
        if descend {
            for child in list(&path, result).unwrap_or_default() {
                if excluded(&child, exclude) {
                    skip(child);
                } else if !is_backports(&child) && listed.insert(child.clone()) {
                    nested.push(child);
                }
            }
        }
        top.push(path);
    }
    (top, nested)
}

/// The mount table as (on, from), or why it cannot be read: which images other tools have mounted
/// (maxpack_logic::image_mount::foreign_mount).
fn foreign_table() -> Result<Vec<(String, String)>, String> {
    crate::web::mount_table()
        .map(|t| t.into_iter().map(|(on, from, _)| (on, from)).collect())
        .map_err(|e| e.to_string())
}

/// `path` is an `exclude` entry or under one (whole components; maxpack_logic::exclude::excluded).
/// ponytail: a path that is not UTF-8 is compared by its lossy text, which keeps the UTF-8 entry above it.
pub fn excluded(path: &Path, exclude: &[String]) -> bool {
    !exclude.is_empty() && maxpack_logic::exclude::excluded(&path.to_string_lossy(), exclude)
}

/// Finds the sources under `roots`: the .pkg, .p5z and image (.exfat or .ffpkg) files and game folders (eboot.bin and
/// sce_sys/param.json) directly in a root, and those one folder below it (see `candidates`).
/// A source in `exclude` (see `excluded`) is skipped before it can claim its title id. An image (.exfat or .ffpkg)
/// that wins its title is mounted (crate::image::ensure) while `may_mount` says MaxPack mounts now,
/// unless another tool has it mounted: then it is a game held by that tool (`Source::held_by`), never attached.
pub fn scan(roots: &[String], exclude: &[String], backports: bool, stability_wait: u64, may_mount: &dyn Fn() -> bool)
    -> ScanResult {
    let mut result =
        ScanResult { games: Vec::new(), duplicates: Vec::new(), errors: Vec::new(), unstable: Vec::new(), images: Vec::new(),
            unplayable: Vec::new(), retry_images: Vec::new(), excluded_held: Vec::new(), excluded_titles: Vec::new() };
    // Title id -> (rank of the winner, its index in `games`; None while the winner is still being copied).
    let mut seen: HashMap<String, (u8, Option<usize>)> = HashMap::new();
    // A slot is emptied when a later source beats it.
    let mut games: Vec<Option<Source>> = Vec::new();
    let cached = cached_sources();
    // The last pass's provisional .p5z refusals; this pass's replace them (p5z_param).
    let pending_lock = || P5Z_PENDING.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    let last = std::mem::take(&mut *pending_lock());
    let mut pending = P5zPending::new();
    // The mount table (`foreign_table`): read once per pass, at the first image (.exfat or .ffpkg) that wins its title
    // or is excluded, to see whether another tool has it mounted.
    let mut mounts: Option<Result<Vec<(String, String)>, String>> = None;
    // Every root's own entries first, in root order, then the nested ones: a nested copy never
    // beats a source found directly in a root (claim).
    let (mut listed, mut order, mut later, mut skipped) = (HashSet::new(), Vec::new(), Vec::new(), Vec::new());
    for root in roots {
        let root = Path::new(root);
        let (top, nested) = candidates(root, roots, exclude, &mut listed, &mut result, &mut skipped);
        order.extend(top.into_iter().map(|p| (root, p, false)));
        later.extend(nested.into_iter().map(|p| (root, p, true)));
    }
    order.extend(later);
    for (root, path, nested) in order {
        // Never a source there: a game's app0 is written (fix_access, the game's own writes, delete).
        // maxpack_logic::roots::never_source: the system, Sony's user data and installed games, the
        // sandboxes, MaxPack's and the other mounters' data folders.
        if maxpack_logic::roots::never_source(&path.to_string_lossy()).is_some() {
            continue;
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) => {
                scan_error(&mut result, path, e);
                continue;
            }
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // An image (.exfat or .ffpkg), before the other images: read without mounting it (crate::image::probe), then
        // mounted and played as a folder game (crate::image::ensure), held by the tool that has it mounted, or listed
        // with why MaxPack does not play it.
        if let Some(kind) = metadata.is_file().then(|| ImageFs::of_name(&name).map(ImageFs::ext)).flatten() {
            use crate::image::{Probe, ProbeError};
            use std::os::unix::fs::MetadataExt;
            let bracket = || maxpack_logic::images::bracket_title_id(&name).map(str::to_string);
            // A half-copied image is neither read nor attached. It is listed as before it is read (its file name's
            // title id, no code), so that title stays protected from auto-remove (main.rs missing_sources) for as
            // long as the copy takes; the title it holds is that of an earlier cache of a game folder in its mount.
            // Its mount, if any, is released meanwhile (main.rs): it would serve a file being rewritten.
            if let Some(age) = still_written(std::slice::from_ref(&path), stability_wait) {
                let title_id = bracket();
                result.images.push(Image { path: path.clone(), kind, title_id, code: None, detail: None });
                let tid = cached_image_title(&cached, &path);
                if let Some(t) = &tid {
                    claim(&mut seen, &mut games, &mut result.duplicates, t, RANK_FOLDER, nested, None);
                }
                skip_unstable(&mut result, path, tid, age);
                continue;
            }
            let probe: Probe = match crate::image::probe(&path, metadata.len(), metadata.mtime()) {
                Ok(probe) => probe,
                Err(ProbeError::Refused { code, why }) => {
                    image_refused(&mut result, path, kind, bracket(), code, why);
                    continue;
                }
                // Tried again next pass (a USB drive waking up, or a first refusal of the engine): unstable for this
                // pass, holding the title of an earlier cache in its mount, so its entry and registration stay and
                // another copy of that title does not take it over; its mount is kept (retry_images).
                Err(ProbeError::Io(e)) => {
                    let tid = cached_image_title(&cached, &path);
                    if let Some(t) = &tid {
                        claim(&mut seen, &mut games, &mut result.duplicates, t, RANK_FOLDER, nested, None);
                    }
                    result.unstable.push((path.clone(), tid));
                    result.retry_images.push(path.clone());
                    image_refused(&mut result, path, kind, bracket(), "unreadable", e.to_string());
                    continue;
                }
            };
            let (title_id, title_name, version) = match parse_param(&probe.param) {
                Ok(param) => param,
                Err(e) => {
                    image_refused(&mut result, path, kind, bracket(), "bad_param", e.to_string());
                    continue;
                }
            };
            // Our mount points and records go by the path's text, and the record must read back as this path; so do
            // the other tools' mount names (Ruling R6).
            let img = match path.to_str() {
                None => Err("its path is not UTF-8"),
                Some(p) if !maxpack_logic::image_mount::recordable(p) => {
                    Err("its path cannot be recorded (a line break in it)")
                }
                Some(p) => Ok(p.to_string()),
            };
            let img = match img {
                Ok(img) => img,
                Err(why) => {
                    image_refused(&mut result, path, kind, Some(title_id), "mount_failed", why.to_string());
                    continue;
                }
            };
            let backport = if backports { backport_for(root, roots, exclude, &title_id) } else { None };
            let source = |game: PathBuf, held_by: Option<&'static str>| Source {
                path: game, image: Some(path.clone()), kind: Kind::Folder(probe.packing), title_id: title_id.clone(),
                title_name: title_name.clone(), version: version.clone(), drive: crate::storage::drive_of(&path),
                size: metadata.len(), backport: backport.clone(), held_by,
            };
            // The copy that loses its title is never attached: a duplicate, by its image file.
            if !maxpack_logic::dups::wins(&seen, &title_id, RANK_FOLDER, nested) {
                let source = source(path.clone(), None);
                claim(&mut seen, &mut games, &mut result.duplicates, &title_id, RANK_FOLDER, nested, Some(source));
                continue;
            }
            let held = match mounts.get_or_insert_with(foreign_table).as_ref() {
                Ok(table) => maxpack_logic::image_mount::foreign_mount(&img, table),
                // Nothing is attached without it: tried again next pass as it is, as for a read error above (the title
                // held, its entry, registration and mount kept), and listed with why.
                Err(e) => {
                    let why = format!("cannot read the mount table: {e}");
                    claim(&mut seen, &mut games, &mut result.duplicates, &title_id, RANK_FOLDER, nested, None);
                    result.unstable.push((path.clone(), Some(title_id.clone())));
                    result.retry_images.push(path.clone());
                    image_refused(&mut result, path, kind, Some(title_id), "mount_failed", why);
                    continue;
                }
            };
            // Another tool has it mounted (Ruling R6): the game, by its image file, held by that tool. Never attached,
            // and nothing of that tool's mount is touched; its title is claimed, so no other copy is registered over it.
            if let Some(tool) = held {
                let source = source(path.clone(), Some(tool));
                claim(&mut seen, &mut games, &mut result.duplicates, &title_id, RANK_FOLDER, nested, Some(source));
                continue;
            }
            match crate::image::ensure(&path, &probe.game, None, may_mount) {
                Ok(Some(dir)) => {
                    let source = source(dir, None);
                    claim(&mut seen, &mut games, &mut result.duplicates, &title_id, RANK_FOLDER, nested, Some(source));
                }
                // Usually main.rs drops the pass anyway; if not, unstable for this pass as for a read error above:
                // the title held, its entry and registration kept, and its mount kept.
                Ok(None) => {
                    claim(&mut seen, &mut games, &mut result.duplicates, &title_id, RANK_FOLDER, nested, None);
                    result.unstable.push((path.clone(), Some(title_id)));
                    result.retry_images.push(path.clone());
                    scan_error(&mut result, path, "MaxPack does not mount now; tried again next pass");
                }
                // Believed once the next pass fails again for the same file (crate::image::ensure).
                Err(e) => image_refused(&mut result, path, kind, Some(title_id), "mount_failed", e.to_string()),
            }
            continue;
        }
        if let Some(kind) = metadata.is_file().then(|| maxpack_logic::images::smp_image_kind(&name)).flatten() {
            let title_id = maxpack_logic::images::bracket_title_id(&name).map(str::to_string);
            result.images.push(Image { path, kind, title_id, code: None, detail: None });
            continue;
        }
        let (kind, size, param) = if metadata.is_file()
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pkg")) {
            // Before the pkg is opened: a half-copied header is not parsed. The title id is
            // the one of an earlier cache of this path, if any.
            if let Some(age) = still_written(std::slice::from_ref(&path), stability_wait) {
                let tid = cached.get(&path).cloned();
                if let Some(t) = &tid {
                    claim(&mut seen, &mut games, &mut result.duplicates, t, RANK_PKG, nested, None);
                }
                skip_unstable(&mut result, path, tid, age);
                continue;
            }
            let mtime = match metadata.modified() {
                Ok(mtime) => mtime,
                Err(e) => {
                    scan_error(&mut result, path, e);
                    continue;
                }
            };
            let param = match cached_param(&cached, &path, metadata.len(), mtime) {
                Some(p) => Ok(p),
                None => pkg_param(&path, metadata.len(), mtime),
            };
            (Kind::Pkg, metadata.len(), param)
        } else if metadata.is_file() && maxpack_logic::p5z::is_p5z_name(&name) {
            // As a pkg: a half-copied .p5z is not opened, and an earlier cache of it holds its title id.
            if let Some(age) = still_written(std::slice::from_ref(&path), stability_wait) {
                let tid = cached.get(&path).cloned();
                if let Some(t) = &tid {
                    claim(&mut seen, &mut games, &mut result.duplicates, t, RANK_P5Z, nested, None);
                }
                skip_unstable(&mut result, path, tid, age);
                continue;
            }
            let mtime = match metadata.modified() {
                Ok(mtime) => mtime,
                Err(e) => {
                    scan_error(&mut result, path, e);
                    continue;
                }
            };
            let param = match cached_param(&cached, &path, metadata.len(), mtime) {
                Some(p) => Ok(p),
                None => match p5z_param(&path, metadata.len(), mtime, &last, &mut pending) {
                    Ok(p) => Ok(p),
                    Err(crate::p5z::OpenError::Unplayable(u)) => {
                        // Only in `unplayable` (the page's own section), not in `errors`: log line only.
                        log_once(&path, &format!("cannot be played ({}): {}", u.code(), crate::p5z::reason(&u)));
                        result.unplayable.push((path, u));
                        continue;
                    }
                    Err(crate::p5z::OpenError::Io(e)) => {
                        // Tried again next pass (a file that cannot be opened now, or a first
                        // "damaged"): as one still being copied, it holds the title of an earlier
                        // cache of this path, so another .p5z of that title cannot take it (and
                        // rebuild its cache) for this one pass.
                        if let Some(t) = cached.get(&path) {
                            claim(&mut seen, &mut games, &mut result.duplicates, t, RANK_P5Z, nested, None);
                        }
                        Err(e.to_string())
                    }
                },
            };
            (Kind::P5z, metadata.len(), param)
        } else if metadata.is_dir() && !is_backports(&path)
            && path.join("eboot.bin").is_file() && path.join("sce_sys/param.json").is_file() {
            // ponytail: only the folder itself, sce_sys/, its param.json and eboot.bin are checked, so
            // a big file deep inside can still be in flight; a full walk per pass costs too much on USB.
            let probe = [path.clone(), path.join("sce_sys"), path.join("sce_sys/param.json"), path.join("eboot.bin")];
            if let Some(age) = still_written(&probe, stability_wait) {
                // A param.json mid-copy does not parse: the title id of an earlier cache of this path.
                let tid = fs::read(path.join("sce_sys/param.json")).ok()
                    .and_then(|json| parse_param(&json).ok()).map(|(tid, _, _)| tid)
                    .or_else(|| cached.get(&path).cloned());
                if let Some(t) = &tid {
                    claim(&mut seen, &mut games, &mut result.duplicates, t, RANK_FOLDER, nested, None);
                }
                skip_unstable(&mut result, path, tid, age);
                continue;
            }
            let packing = if path.join("ampr_zstd.index").is_file() {
                Packing::Zstd
            } else if path.join("ampr_assets.index").is_file() {
                Packing::Lz4
            } else {
                Packing::Plain
            };
            (Kind::Folder(packing), 0, fs::read(path.join("sce_sys/param.json"))
                .and_then(|json| parse_param(&json)).map_err(|e| e.to_string()))
        } else {
            continue;
        };
        let (title_id, title_name, version) = match param {
            Ok(param) => param,
            Err(e) => {
                scan_error(&mut result, path, e);
                continue;
            }
        };
        if !valid_tid(&title_id) {
            scan_error(&mut result, path, format!("invalid title id {title_id:?}"));
            continue;
        }
        let source = Source {
            drive: crate::storage::drive_of(&path),
            backport: if backports { backport_for(root, roots, exclude, &title_id) } else { None },
            path, kind, title_id, title_name, version, size, image: None, held_by: None,
        };
        let rank = match source.kind {
            Kind::Folder(_) => RANK_FOLDER,
            Kind::Pkg => RANK_PKG,
            Kind::P5z => RANK_P5Z,
        };
        let tid = source.title_id.clone();
        claim(&mut seen, &mut games, &mut result.duplicates, &tid, rank, nested, Some(source));
    }
    *pending_lock() = pending;
    // An excluded image (.exfat or .ffpkg) is never opened. The titles MaxPack may know it by (its file name's, those
    // of the caches built from its mount) keep its tile from auto-remove; when another tool may have it mounted, they
    // are left to that tool, as a held game's are (main.rs).
    skipped.sort();
    skipped.dedup();
    let cached_text: Vec<(String, String)> = if skipped.is_empty() {
        Vec::new()
    } else {
        cached.iter().map(|(source, tid)| (source.to_string_lossy().into_owned(), tid.clone())).collect()
    };
    for path in skipped {
        let Some(img) = path.to_str() else { continue };
        let titles = maxpack_logic::image_mount::image_titles(img, &cached_text);
        result.excluded_titles.extend(titles.iter().cloned());
        let table = mounts.get_or_insert_with(foreign_table);
        if let Some(hold) = maxpack_logic::image_mount::hold(img, table.as_ref().ok().map(Vec::as_slice)) {
            result.excluded_held.push((path, hold, titles));
        }
    }
    result.excluded_titles.sort();
    result.excluded_titles.dedup();
    // The images (.exfat or .ffpkg) this pass did not probe are read again when they are back, and those it did not try
    // to mount are tried again.
    crate::image::end_probe_pass();
    crate::image::end_mount_pass();
    result.games = games.into_iter().flatten().collect();
    result.games.sort_by(|a, b| a.title_name.cmp(&b.title_name));
    // A fixed error that comes back is logged again.
    if let Some(logged) = LOGGED.get() {
        let errors: HashSet<&PathBuf> = result.errors.iter().map(|(p, _)| p)
            .chain(result.unplayable.iter().map(|(p, _)| p))
            .chain(result.images.iter().filter(|i| i.code.is_some()).map(|i| &i.path))
            .collect();
        logged.lock().unwrap_or_else(|e| e.into_inner()).retain(|p, _| errors.contains(p));
    }
    // A source copied again later is logged again.
    if let Some(logged) = UNSTABLE.get() {
        let unstable: HashSet<&PathBuf> = result.unstable.iter().map(|(p, _)| p).collect();
        logged.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| unstable.contains(p));
    }
    result
}
pub fn parse_param(json: &[u8]) -> io::Result<(String, String, String)> {
    let v: serde_json::Value = serde_json::from_slice(json)
        .map_err(|e| Error::new(ErrorKind::InvalidData, format!("param.json: {e}")))?;
    let tid = v["titleId"].as_str().or_else(|| v["title_id"].as_str()).unwrap_or_default();
    if !valid_tid(tid) {
        return Err(Error::new(ErrorKind::InvalidData, format!("param.json: bad titleId {tid:?}")));
    }
    let lp = &v["localizedParameters"];
    // ponytail: the console language at parse time; an unbuilt pkg's memoized name keeps the
    // language of its first read until the pkg changes or the payload restarts.
    let name = local_title(lp, crate::i18n::title_tag())
        .or_else(|| lp["defaultLanguage"].as_str().and_then(|lang| lp[lang]["titleName"].as_str()))
        .filter(|name| !name.is_empty())
        .or_else(|| lp["en-US"]["titleName"].as_str().filter(|name| !name.is_empty()))
        .or_else(|| lp.as_object().and_then(|langs| langs.values()
            .filter_map(|lang| lang["titleName"].as_str()).find(|name| !name.is_empty())))
        .unwrap_or(tid);
    Ok((tid.to_owned(), name.to_owned(), v["contentVersion"].as_str().unwrap_or_default().to_owned()))
}
/// The `localizedParameters` title for language tag `want`: that tag (any case), else the same
/// language in another region (es-419 -> es-ES, en-GB -> en-US), as Dump Forge's gameTitle; blank
/// names do not count.
fn local_title<'a>(lp: &'a serde_json::Value, want: &str) -> Option<&'a str> {
    let langs = lp.as_object()?;
    let base = |t: &str| t.split('-').next().unwrap_or("").to_ascii_lowercase();
    let name = |v: &'a serde_json::Value| v["titleName"].as_str().filter(|n| !n.trim().is_empty());
    let titles = || langs.iter().filter(|(k, _)| *k != "defaultLanguage");
    titles().find(|(k, _)| k.eq_ignore_ascii_case(want)).and_then(|(_, v)| name(v))
        .or_else(|| titles().filter(|(k, _)| base(k) == base(want)).find_map(|(_, v)| name(v)))
}

/// Game title ids only: NPXS ids are system apps (SMP is_supported_game_title_id;
/// maxpack_logic::titles, where the crash records check theirs too).
pub fn valid_tid(t: &str) -> bool {
    maxpack_logic::titles::valid_tid(t)
}
