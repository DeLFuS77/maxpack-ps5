//! Game images (DESIGN.md "Images"): an `.exfat` (exfatfs) or an `.ffpkg` (ufs) in a scan root, read first without
//! attaching it (`probe`), is attached through /dev/lvdctl as /dev/lvdN with its filesystem's LVD profile and mounted
//! read-only on /mnt/maxpack/<name> with its filesystem's nmount options; the game inside
//! is then an ordinary folder source. /data/maxpack/image-mounts/<mount name> records `<unit>\n<image path>` so a later
//! copy of the payload (no reboot) finds, reuses or releases its mounts. Nothing is released when the payload quits:
//! the mounts outlive it on purpose, and the next copy reuses them.
//! Ported from Kraken Mount v0.4.2 src/image.rs (sakulsol, quer3q), itself a port of ShadowMountPlus sm_image.c / sm_mount_device.c.
//! The UFS profile and options are ShadowMountPlus's (include/sm_mount_defs.h).
mod probe;

pub use probe::{end_probe_pass, probe, read_game, Probe, ProbeError};

use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use maxpack_logic::image_mount::{
    backs_a_mount, decide_seen, fs_options, live_of, parse_record, record_text, recordable, release_list, titles_on,
    unit_to_release, profile, FileStamp, Live, LvdProfile, MountAction, MountFailures, Repeats, Statfs, MNT_NOATIME, STATE_DIR,
};
use maxpack_logic::images::{mount_of, mount_point, ImageFs, MOUNT_BASE};

const LVD_CTRL: &str = "/dev/lvdctl";
const LVD_IOC_ATTACH_V0: libc::c_ulong = 0xC028_6D00;
const LVD_IOC_DETACH: libc::c_ulong = 0xC028_6D01;
const LVD_ENTRY_TYPE_FILE: u16 = 1;
const LVD_ENTRY_FLAG_NO_BITMAP: u16 = 0x1;

#[repr(C)]
struct LvdLayer {
    source_type: u16,
    flags: u16,
    reserved0: u32,
    path: *const libc::c_char,
    offset: u64,
    size: u64,
    bitmap_path: *const libc::c_char,
    bitmap_offset: u64,
    bitmap_size: u64,
}

#[repr(C)]
struct LvdAttach {
    io_version: u32,
    device_id: i32,
    sector_size: u32,
    secondary_unit: u32,
    flags: u16,
    image_type: u16,
    layer_count: u32,
    device_size: u64,
    layers: *mut LvdLayer,
}

#[repr(C)]
struct LvdDetach {
    reserved0: u32,
    device_id: i32,
    reserved: [u8; 0x20],
}

const _: () = assert!(std::mem::size_of::<LvdAttach>() == 0x28);
const _: () = assert!(std::mem::size_of::<LvdDetach>() == 0x28);

/// The image each of our mount points held when this run mounted it or first reused it: its device, size and mtime
/// (FileStamp). A reuse of a file that is no longer that one (rewritten, or on its drive mounted again) mounts it
/// again (maxpack_logic::image_mount::decide_seen), and only the first reuse of a mount an earlier copy of the payload
/// left is logged (Ruling R20, the console test of a restart).
static STAMPS: Mutex<Vec<(PathBuf, FileStamp)>> = Mutex::new(Vec::new());

/// The scan's mount failures (maxpack_logic::image_mount::MountFailures), of the attach path only (`Failed::Attach`):
/// believed when the next pass fails again for the same file (FileStamp), then not tried again while it stays as it
/// is (on the same drive mount) and its mount point is not cleared (`release`).
static FAILURES: OnceLock<Mutex<MountFailures<PathBuf>>> = OnceLock::new();

/// Lines a pass may meet again each time (maxpack_logic::image_mount::Repeats), logged when they change.
static REPEATS: Mutex<Repeats> = Mutex::new(Repeats::new());

fn stamp_of(mp: &Path) -> Option<FileStamp> {
    STAMPS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(p, _)| p == mp).map(|(_, s)| *s)
}

fn remember(mp: &Path, stamp: FileStamp) {
    let mut stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    stamps.retain(|(p, _)| p != mp);
    stamps.push((mp.to_path_buf(), stamp));
}

fn forget(mp: &Path) {
    STAMPS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _)| p != mp);
}

fn failures() -> MutexGuard<'static, MountFailures<PathBuf>> {
    FAILURES.get_or_init(|| Mutex::new(MountFailures::new())).lock().unwrap_or_else(|e| e.into_inner())
}

/// Logs `line` unless it is the last one logged for `key`.
fn log_repeat(key: &str, line: &str) {
    if REPEATS.lock().unwrap_or_else(|e| e.into_inner()).changed(key, line) {
        log!("{line}");
    }
}

/// What `key` stood for is over: its next line is logged.
fn repeat_over(key: &str) {
    REPEATS.lock().unwrap_or_else(|e| e.into_inner()).reset(key);
}

/// The end of a scan pass for the mount failures (MountFailures::end_pass): an image the pass did not try is tried
/// again when it is back.
pub fn end_mount_pass() {
    failures().end_pass();
}

fn state_file(mp: &Path) -> PathBuf {
    Path::new(STATE_DIR).join(mp.file_name().unwrap_or_default())
}

/// (unit, image path) recorded for the mount point `mp` (maxpack_logic::image_mount::parse_record).
fn recorded(mp: &Path) -> Option<(i32, String)> {
    parse_record(&fs::read_to_string(state_file(mp)).ok()?)
}

fn c_path(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| Error::from(ErrorKind::InvalidInput))
}

/// The image's path as text: our mount points and records go by it, so one that is not UTF-8 is never mounted.
fn utf8(image: &Path) -> io::Result<&str> {
    image.to_str().ok_or_else(|| Error::new(ErrorKind::InvalidInput, "its path is not UTF-8"))
}

/// `mp` as text when it is one of our mount points (directly under MOUNT_BASE): what `release` and `release_tree`
/// act on, and nothing else.
fn ours(mp: &Path) -> io::Result<String> {
    let text = mp.to_string_lossy();
    if mount_of(&text).as_deref() == Some(&*text) {
        return Ok(text.into_owned());
    }
    Err(Error::new(ErrorKind::InvalidInput, format!("{text}: not a mount point under {MOUNT_BASE}")))
}

/// The mount table as (on, from).
fn pairs(table: &[(String, String, u64)]) -> Vec<(String, String)> {
    table.iter().map(|(on, from, _)| (on.clone(), from.clone())).collect()
}

/// statfs of `path` (maxpack_logic::image_mount::Statfs), with the error when it failed.
fn statfs_at(path: &Path) -> (Statfs, Option<Error>) {
    let c = match c_path(path) {
        Ok(c) => c,
        Err(e) => return (Statfs::Failed, Some(e)),
    };
    // SAFETY: a zeroed plain-data struct, filled by statfs.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a statfs struct, both outliving the call.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        let e = Error::last_os_error();
        return if e.kind() == ErrorKind::NotFound { (Statfs::Missing, None) } else { (Statfs::Failed, Some(e)) };
    }
    let (on, from) = (crate::launch::c_field(&st.f_mntonname), crate::launch::c_field(&st.f_mntfromname));
    (Statfs::Answer { on, from }, None)
}

/// What is at one of our mount points.
struct At {
    /// maxpack_logic::image_mount::live_of: what is reused, released and detached goes by it.
    live: Live,
    /// The mount table as (on, from), read only after a statfs error; empty otherwise.
    table: Vec<(String, String)>,
    /// The statfs error.
    error: Option<Error>,
}

/// What is at our mount point `mp`: its statfs and, after a statfs error, the mount table (a dead mount is one the
/// table still lists). Err when the table cannot be read then.
fn what_is_at(mp: &Path) -> io::Result<At> {
    let on = mp.to_string_lossy();
    let (statfs, error) = statfs_at(mp);
    let table = if statfs == Statfs::Failed {
        let why = error.as_ref().map_or_else(String::new, ToString::to_string);
        let table = crate::web::mount_table()
            .map_err(|t| Error::new(t.kind(), format!("statfs {on}: {why}; getfsstat: {t}")))?;
        pairs(&table)
    } else {
        Vec::new()
    };
    Ok(At { live: live_of(&on, &statfs, &table), table, error })
}

/// The block size of the filesystem holding `image` (`f_bsize`, else `f_iosize`); 0 when statfs fails.
fn backing_bsize(image: &Path) -> u64 {
    let Ok(c) = c_path(image) else { return 0 };
    // SAFETY: a zeroed plain-data struct, filled by statfs.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a statfs struct, both outliving the call.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return 0;
    }
    if st.f_bsize != 0 { st.f_bsize } else { st.f_iosize }
}

/// The game folder of `image` (a UTF-8 path whose record reads back, which the scan checks) in our mount of it:
/// `game` (the probe's game folder, "" for the image root) inside the mount point. An existing mount of this image
/// (this run or an earlier copy of the payload) is reused while the file is the one it was mounted from; anything
/// else at our mount point is released first, a dead mount (its drive was unplugged) or a changed image with what is
/// on top of it. `may_attach` is asked right before any attach, and before a release, and false gives Ok(None): not
/// attached now (Ruling R13); reusing a live mount of ours needs no such check. A failure of the attach path the next
/// pass gives again for the same file (device, size and mtime) is believed: not tried again until the file changes,
/// its drive is mounted again, its mount point is cleared, or the payload restarts.
pub fn ensure(image: &Path, game: &str, may_attach: &dyn Fn() -> bool) -> io::Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let fs = image.file_name().and_then(|n| n.to_str()).and_then(ImageFs::of_name)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "not an image MaxPack mounts"))?;
    let img = utf8(image)?;
    if !recordable(img) {
        return Err(Error::new(ErrorKind::InvalidInput, "its path cannot be recorded (a line break in it)"));
    }
    let meta = fs::metadata(image)?;
    // The device of the filesystem holding the image: a drive mounted again (a replug, rest mode) has another one.
    let stamp = FileStamp { dev: meta.dev(), size: meta.len(), mtime: meta.mtime() };
    let key = image.to_path_buf();
    if let Some(why) = failures().believed(&key, stamp) {
        return Err(Error::other(why));
    }
    match attach_or_reuse(image, img, fs, game, stamp, may_attach) {
        Ok(dir) => {
            if dir.is_some() {
                failures().mounted(&key);
            }
            Ok(dir)
        }
        // A look at the mount point or a release before any attach (a busy or dead mount there): it attaches nothing,
        // and the pass's release_unused may clear it. Tried again next pass, never believed.
        Err(Failed::Before(e)) => Err(e),
        Err(Failed::Attach(e)) => {
            if failures().failed(key, stamp, e.to_string()) {
                log!("{img}: its mount failed on two passes in a row: not tried again until the file changes or \
                    MaxPack restarts");
            }
            Err(e)
        }
    }
}

/// Why `attach_or_reuse` failed.
enum Failed {
    /// Before any attach: looking at the mount point, or releasing what was there.
    Before(Error),
    /// The attach path: `mount`, or the game folder check after it. Only these count toward a belief (MountFailures),
    /// so a mount that keeps failing does not attach and detach a unit every pass.
    Attach(Error),
}

/// `ensure` for an image whose failures are not believed: `stamp` is its stamp now.
fn attach_or_reuse(image: &Path, img: &str, fs: ImageFs, game: &str, stamp: FileStamp, may_attach: &dyn Fn() -> bool)
    -> Result<Option<PathBuf>, Failed> {
    let mp = PathBuf::from(mount_point(img));
    let at = what_is_at(&mp).map_err(Failed::Before)?;
    let seen = stamp_of(&mp);
    let action = decide_seen(&at.live, recorded(&mp).as_ref(), img, seen, stamp);
    if action != MountAction::Reuse && !may_attach() {
        return Ok(None);
    }
    let key = format!("at {}", mp.display());
    match action {
        MountAction::Reuse => {
            if let (None, Live::Mounted(from)) = (seen, &at.live) {
                log!("{img}: reusing {from} on {}", mp.display());
                remember(&mp, stamp);
            }
        }
        MountAction::ReleaseOther => {
            if let Live::Mounted(from) = &at.live {
                log_repeat(&key, &format!("{img}: {} is a mount of {from}, not ours; releasing it", mp.display()));
            }
            release(&mp).map_err(Failed::Before)?;
        }
        MountAction::ReleaseDead => {
            let e = at.error.as_ref().map_or_else(String::new, ToString::to_string);
            log_repeat(&key, &format!("{img}: {}: {e}; releasing the dead mount", mp.display()));
            release_tree(&mp, &[]).map_err(Failed::Before)?;
        }
        MountAction::ReleaseChanged => {
            // Rewritten at the same path (an FTP re-upload): the mount would serve the old file, or a torn one. Or its
            // drive was mounted again since (unplugged and plugged back, rest mode): the mount reads through the
            // drive's old mount, and may still answer statfs while every read of the game fails.
            log_repeat(&key, &format!("{img}: changed since it was mounted on {}; mounting it again", mp.display()));
            let table = crate::web::mount_table().map_err(Failed::Before)?;
            release_tree(&mp, &table).map_err(Failed::Before)?;
        }
        MountAction::Mount => {}
    }
    let attached = action != MountAction::Reuse;
    if attached && !mount(image, img, fs, stamp, &mp, may_attach).map_err(Failed::Attach)? {
        return Ok(None);
    }
    let dir = if game.is_empty() { mp.clone() } else { mp.join(game) };
    if dir.join("eboot.bin").is_file() && dir.join("sce_sys/param.json").is_file() {
        repeat_over(&key);
        repeat_over(&format!("release {}", mp.display()));
        return Ok(Some(dir));
    }
    // The reader and the mounted filesystem disagree: nothing of it is kept.
    let e = Error::new(ErrorKind::InvalidData, format!(
        "the reader and the mounted filesystem disagree: no eboot.bin + sce_sys/param.json in {}", dir.display()));
    if let Err(r) = release_tree(&mp, &[]) {
        log!("{img}: release: {r}");
    }
    // Counted only after a mount this call made: a reused mount that disagrees is mounted afresh next pass.
    Err(if attached { Failed::Attach(e) } else { Failed::Before(e) })
}

fn attach(image: &Path, size: u64, p: &LvdProfile) -> io::Result<i32> {
    let path = c_path(image)?;
    let ctl = CString::new(LVD_CTRL).unwrap();
    // SAFETY: a NUL-terminated path.
    let fd = unsafe { libc::open(ctl.as_ptr(), libc::O_RDWR) };
    if fd < 0 {
        let e = Error::last_os_error();
        return Err(Error::new(e.kind(), format!("open {LVD_CTRL}: {e}")));
    }
    let mut layer = LvdLayer {
        source_type: LVD_ENTRY_TYPE_FILE, flags: LVD_ENTRY_FLAG_NO_BITMAP, reserved0: 0,
        path: path.as_ptr(), offset: 0, size, bitmap_path: std::ptr::null(), bitmap_offset: 0, bitmap_size: 0,
    };
    let mut req = LvdAttach {
        io_version: 0, device_id: -1, sector_size: p.sector, secondary_unit: p.secondary,
        flags: p.flags, image_type: p.image_type, layer_count: 1, device_size: size, layers: &mut layer,
    };
    // SAFETY: an open fd and a request whose layer and path outlive the call.
    let rc = unsafe { libc::ioctl(fd, LVD_IOC_ATTACH_V0, &mut req as *mut LvdAttach) };
    let e = Error::last_os_error();
    // SAFETY: the fd opened above, closed once.
    unsafe { libc::close(fd) };
    if rc != 0 {
        return Err(Error::new(e.kind(), format!("lvd attach: {e}")));
    }
    if req.device_id < 0 {
        return Err(Error::other(format!("lvd attach returned unit {}", req.device_id)));
    }
    Ok(req.device_id)
}

fn detach(unit: i32) -> io::Result<()> {
    let ctl = CString::new(LVD_CTRL).unwrap();
    // SAFETY: a NUL-terminated path.
    let fd = unsafe { libc::open(ctl.as_ptr(), libc::O_RDWR) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    let mut req = LvdDetach { reserved0: 0, device_id: unit, reserved: [0; 0x20] };
    // SAFETY: an open fd and a request outliving the call.
    let rc = unsafe { libc::ioctl(fd, LVD_IOC_DETACH, &mut req as *mut LvdDetach) };
    let e = Error::last_os_error();
    // SAFETY: the fd opened above, closed once.
    unsafe { libc::close(fd) };
    if rc != 0 { Err(e) } else { Ok(()) }
}

/// Attaches `image` (`img`, its path as text; `fs`, its kind; `stamp`, its device, size and mtime) and mounts it on `mp`, then records
/// it. Ok(false): `may_attach` said not now, and nothing was attached. Every failure after the attach detaches that
/// unit again (`fail`: it is the one this call attached), once nothing is mounted at `mp` any more.
fn mount(image: &Path, img: &str, fs: ImageFs, stamp: FileStamp, mp: &Path, may_attach: &dyn Fn() -> bool)
    -> io::Result<bool> {
    fs::create_dir_all(mp)?;
    fs::create_dir_all(STATE_DIR)?;
    // Nothing is mounted at `mp` now: a record left there (from before a reboot) never goes with the new unit.
    let _ = fs::remove_file(state_file(mp));
    let p = profile(fs, img, backing_bsize(image));
    if !may_attach() {
        return Ok(false);
    }
    let unit = attach(image, stamp.size, &p)?;
    let dev = format!("/dev/lvd{unit}");
    // SMP LVD_NODE_WAIT_RETRIES x LVD_NODE_WAIT_US.
    let mut node = false;
    for _ in 0..100 {
        if Path::new(&dev).exists() {
            node = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let fail = |e: Error| {
        if let Err(d) = detach(unit) {
            log!("{img}: detach {dev}: {d}");
        }
        e
    };
    if !node {
        return Err(fail(Error::new(ErrorKind::TimedOut, format!("{dev} did not appear"))));
    }
    let fspath = mp.to_string_lossy();
    // SMP perform_image_nmount: from and fspath, then the filesystem's options (without errmsg/force).
    let mut opts: Vec<(&str, Option<&str>)> = vec![("from", Some(&dev)), ("fspath", Some(&fspath))];
    opts.extend_from_slice(fs_options(fs));
    let flags = libc::MNT_RDONLY | if p.noatime { MNT_NOATIME } else { 0 };
    if let Err(e) = crate::sys::nmount_opt(&opts, flags) {
        return Err(fail(Error::new(e.kind(), format!("nmount {} {dev} -> {fspath}: {e}", fs.fstype()))));
    }
    // A mount that went wrong: the unit is detached only once the unmount worked or found nothing there (EINVAL);
    // otherwise a later pass releases what is left (no record: ReleaseOther, with the live mount's own unit).
    let undo = |e: Error| match crate::sys::unmount(&fspath, 0) {
        Ok(()) => fail(e),
        Err(u) if u.raw_os_error() == Some(libc::EINVAL) => fail(e),
        Err(u) => {
            log!("{img}: unmount {fspath}: {u}; {dev} is released on a later pass");
            e
        }
    };
    match statfs_at(mp) {
        (Statfs::Answer { on, from }, _) if on == fspath && from == dev => {}
        other => return Err(undo(Error::other(format!("{fspath}: not the expected mount of {dev}: {other:?}")))),
    }
    // A mount of ours always has its record: without one no later pass could prove the unit is ours.
    if let Err(e) = fs::write(state_file(mp), record_text(unit, img)) {
        return Err(undo(Error::new(e.kind(), format!("write {}: {e}", state_file(mp).display()))));
    }
    remember(mp, stamp);
    log!("{img}: mounted {dev} on {fspath} ({}, read-only, lvd type {} sector {} unit {:#x})",
        fs.fstype(), p.image_type, p.sector, p.secondary);
    Ok(true)
}

/// Unmounts `mp`, one of our mount points (never MNT_FORCE: EBUSY = a title or a running game still uses it), detaches
/// its LVD unit and forgets it (record and folder removed). The unit is maxpack_logic::image_mount::unit_to_release's:
/// the live mount's /dev/lvdN, or for a dead mount the recorded one when the mount table names it too (so attached
/// this boot); with nothing mounted at `mp` the record may be from before a reboot, its unit now another image's or the
/// system's: not detached. A unit another mount still uses (backs_a_mount) is never detached either.
/// ponytail: a unit whose mount went without its detach (a failed detach, the payload killed in between, an unmount
/// from elsewhere) stays attached until reboot: its number alone cannot tell.
pub fn release(mp: &Path) -> io::Result<()> {
    let fspath = ours(mp)?;
    let at = what_is_at(mp)?;
    let unit = unit_to_release(&fspath, &at.live, recorded(mp).map(|(u, _)| u), &at.table);
    match crate::sys::unmount(&fspath, 0) {
        Ok(()) => {}
        // EINVAL: nothing mounted there; ENOENT: no such dir.
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) => {}
        Err(e) => return Err(Error::new(e.kind(), format!("unmount {fspath}: {e}"))),
    }
    if let Some(unit) = unit {
        let dev = format!("/dev/lvd{unit}");
        match crate::web::mount_table() {
            Ok(t) if backs_a_mount(unit, &pairs(&t)) => log!("{fspath}: {dev} still backs another mount; not detached"),
            Ok(_) => {
                // ENXIO/ENOENT/EINVAL: the unit is already gone.
                if let Err(e) = detach(unit) {
                    if !matches!(e.raw_os_error(), Some(libc::ENXIO | libc::ENOENT | libc::EINVAL)) {
                        log!("{fspath}: detach {dev}: {e}");
                    }
                }
            }
            Err(e) => log!("{fspath}: getfsstat: {e}; {dev} not detached"),
        }
    }
    let _ = fs::remove_file(state_file(mp));
    let _ = fs::remove_dir(mp);
    forget(mp);
    // The mount point is clear now: an image on it whose mount was believed to fail is tried again.
    failures().forget_if(|image| image.to_str().is_some_and(|i| mount_point(i) == fspath));
    repeat_over(&format!("release {fspath}"));
    log!("{fspath}: released");
    Ok(())
}

/// Our image mounts: (mount point, image path) of every valid record in the state dir, sorted.
pub fn mounts() -> Vec<(PathBuf, PathBuf)> {
    let Ok(rd) = fs::read_dir(STATE_DIR) else { return Vec::new() };
    let mut out: Vec<(PathBuf, PathBuf)> = rd.flatten().filter_map(|e| {
        let mp = format!("{MOUNT_BASE}/{}", e.file_name().to_str()?);
        // Directly under our base only.
        if mount_of(&mp).as_deref() != Some(mp.as_str()) {
            return None;
        }
        let (_, image) = recorded(Path::new(&mp))?;
        Some((PathBuf::from(mp), PathBuf::from(image)))
    }).collect();
    out.sort();
    out
}

/// Releases `mp`, one of our mount points (anything else is refused before a title is touched), with everything on
/// top of it: the titles (/system_ex/app/<TID>) mounted from it (maxpack_logic::image_mount::titles_on), then `mp`
/// itself. `table` is the mount table (web::mount_table); an empty one unmounts no title.
pub fn release_tree(mp: &Path, table: &[(String, String, u64)]) -> io::Result<()> {
    let on = ours(mp)?;
    for tid in titles_on(&on, &pairs(table)) {
        crate::register::unmount_title(&tid)?;
    }
    release(mp)
}

/// After a scan: releases every mount of ours whose mount point is not in `keep` (its image is gone, moved, excluded,
/// being written, a duplicate or no longer a game), with the titles on it (maxpack_logic::image_mount::release_list).
/// A mount under a `running` title is left alone. A failure (busy) is tried again next pass, and logged when its
/// message changes.
pub fn release_unused(keep: &HashSet<String>, running: &[String]) {
    // Only mount points directly under our base (`mounts`).
    let ours: Vec<(String, String)> = mounts().into_iter()
        .filter_map(|(mp, image)| Some((mp.to_str()?.to_string(), image.to_str()?.to_string())))
        .collect();
    if ours.is_empty() {
        return;
    }
    let table = match crate::web::mount_table() {
        Ok(t) => {
            repeat_over("getfsstat");
            t
        }
        Err(e) => {
            log_repeat("getfsstat", &format!("images: getfsstat: {e}"));
            return;
        }
    };
    for mp in release_list(&ours, keep, &pairs(&table), running) {
        if let Err(e) = release_tree(Path::new(&mp), &table) {
            log_repeat(&format!("release {mp}"), &format!("{mp}: release: {e}"));
        }
    }
}
