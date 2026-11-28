//! Game images (DESIGN.md "Images"): an `.exfat` in a scan root, read first without attaching it (`probe`), is
//! attached through /dev/lvdctl as /dev/lvdN and mounted read-only (exfatfs) on /mnt/maxpack/<name>; the game inside
//! is then an ordinary folder source. /data/maxpack/image-mounts/<mount name> records `<unit>\n<image path>` so a later
//! copy of the payload (no reboot) finds, reuses or releases its mounts. Nothing is released when the payload quits:
//! the mounts outlive it on purpose, and the next copy reuses them.
//! Ported from Kraken Mount v0.4.2 src/image.rs (sakulsol, quer3q), itself a port of ShadowMountPlus sm_image.c / sm_mount_device.c.
mod probe;

pub use probe::{end_probe_pass, probe, Probe, ProbeError};

use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use maxpack_logic::image_mount::{
    decide, exfat_profile, parse_record, record_text, release_list, titles_on, unit_of, unit_to_detach, Live, LvdProfile,
    MountAction, STATE_DIR,
};
use maxpack_logic::images::{mount_of, mount_point, MOUNT_BASE};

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

/// The mount points mounted or reused in this run: a reuse is logged once per mount point, and only for a mount an
/// earlier copy of the payload left (Ruling R20, the console test of a payload restart).
static SEEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The last release failure logged per mount point: a busy mount is tried again every pass, and logged when its
/// message changes.
static RELEASE_LOGGED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn seen(mp: &Path) -> bool {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.iter().any(|p| p == mp) {
        return true;
    }
    seen.push(mp.to_path_buf());
    false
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

/// statfs of `mp` when it is a mount point: (fstype, from). Ok(None) when nothing is mounted there (the folder is gone,
/// or it is on its parent's filesystem); Err for any other statfs error.
fn mounted_at(mp: &Path) -> io::Result<Option<(String, String)>> {
    let c = c_path(mp)?;
    // SAFETY: a zeroed plain-data struct, filled by statfs.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a statfs struct, both outliving the call.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        let e = Error::last_os_error();
        return if e.kind() == ErrorKind::NotFound { Ok(None) } else { Err(e) };
    }
    if crate::launch::c_field(&st.f_mntonname) != mp.to_string_lossy() {
        return Ok(None);
    }
    Ok(Some((crate::launch::c_field(&st.f_fstypename), crate::launch::c_field(&st.f_mntfromname))))
}

/// What is at one of our mount points.
enum At {
    /// Nothing mounted there.
    Absent,
    /// A mount, with its source (`f_mntfromname`).
    Mounted(String),
    /// A mount whose statfs fails (its drive went away) while the mount table still lists it, so it was mounted this
    /// boot: the source its row names, and the statfs error.
    Dead(String, Error),
}

impl At {
    /// maxpack_logic::image_mount::Live, which decides what is reused, released and detached.
    fn live(&self) -> Live {
        match self {
            At::Absent => Live::Absent,
            At::Mounted(from) => Live::Mounted(from.clone()),
            At::Dead(..) => Live::Dead,
        }
    }
}

/// What is at our mount point `mp`. A statfs error is a dead mount only while the mount table lists `mp`; a missing
/// folder, or a statfs error at a path the table does not list, is nothing mounted. So a record from before a reboot
/// never gets its unit detached: that number may be another device's now. Err when the table cannot be read then.
fn what_is_at(mp: &Path) -> io::Result<At> {
    let e = match mounted_at(mp) {
        Ok(Some((_, from))) => return Ok(At::Mounted(from)),
        Ok(None) => return Ok(At::Absent),
        Err(e) => e,
    };
    let on = mp.to_string_lossy();
    let table = crate::web::mount_table()
        .map_err(|t| Error::new(t.kind(), format!("statfs {on}: {e}; getfsstat: {t}")))?;
    Ok(match table.into_iter().find(|(o, _, _)| *o == on) {
        Some((_, from, _)) => At::Dead(from, e),
        None => At::Absent,
    })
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

/// The game folder of `image` (a UTF-8 path, which the scan checks) in our mount of it: `game` (the probe's game
/// folder, "" for the image root) inside the mount point. An existing mount of this image (this run or an earlier copy
/// of the payload) is reused; anything else at our mount point is released first, a dead mount (its drive was
/// unplugged) with what is on top of it. `may_attach` is asked right before any attach, and before a release, and
/// false gives Ok(None): not attached now (Ruling R13); reusing a live mount of ours needs no such check.
pub fn ensure(image: &Path, game: &str, may_attach: &dyn Fn() -> bool) -> io::Result<Option<PathBuf>> {
    let img = utf8(image)?;
    let size = fs::metadata(image)?.len();
    let mp = PathBuf::from(mount_point(img));
    let at = what_is_at(&mp)?;
    let action = decide(&at.live(), recorded(&mp).as_ref(), img);
    if action != MountAction::Reuse && !may_attach() {
        return Ok(None);
    }
    match action {
        MountAction::Reuse => {
            if let (false, At::Mounted(from)) = (seen(&mp), &at) {
                log!("{img}: reusing {from} on {}", mp.display());
            }
        }
        MountAction::ReleaseOther => {
            if let At::Mounted(from) = &at {
                log!("{img}: {} is a mount of {from}, not ours; releasing it", mp.display());
            }
            release(&mp)?;
        }
        MountAction::ReleaseDead => {
            if let At::Dead(_, e) = &at {
                log!("{img}: {}: {e}; releasing the dead mount", mp.display());
            }
            release_tree(&mp, &[])?;
        }
        MountAction::Mount => {}
    }
    if action != MountAction::Reuse && !mount(image, img, size, &mp, may_attach)? {
        return Ok(None);
    }
    let dir = if game.is_empty() { mp.clone() } else { mp.join(game) };
    if dir.join("eboot.bin").is_file() && dir.join("sce_sys/param.json").is_file() {
        return Ok(Some(dir));
    }
    // The reader and the mounted filesystem disagree: nothing of it is kept.
    let e = Error::new(ErrorKind::InvalidData, format!(
        "the reader and the mounted filesystem disagree: no eboot.bin + sce_sys/param.json in {}", dir.display()));
    if let Err(r) = release_tree(&mp, &[]) {
        log!("{img}: release: {r}");
    }
    Err(e)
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

/// Attaches `image` (`img`, its path as text) and mounts it on `mp`, then records it. Ok(false): `may_attach` said
/// not now, and nothing was attached. Every failure after the attach detaches that unit again (`fail`): it is the
/// one this call attached.
fn mount(image: &Path, img: &str, size: u64, mp: &Path, may_attach: &dyn Fn() -> bool) -> io::Result<bool> {
    fs::create_dir_all(mp)?;
    fs::create_dir_all(STATE_DIR)?;
    // Nothing is mounted at `mp` now: a record left there (from before a reboot) never goes with the new unit.
    let _ = fs::remove_file(state_file(mp));
    let p = exfat_profile(img, backing_bsize(image));
    if !may_attach() {
        return Ok(false);
    }
    let unit = attach(image, size, &p)?;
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
    // SMP perform_image_nmount iov_exfat (without errmsg/force).
    let opts: [(&str, Option<&str>); 10] = [
        ("from", Some(&dev)), ("fspath", Some(&fspath)), ("fstype", Some("exfatfs")),
        ("budgetid", Some("game")), ("large", Some("yes")), ("timezone", Some("static")),
        ("async", None), ("noatime", None), ("ignoreacl", None), ("automounted", None),
    ];
    if let Err(e) = crate::sys::nmount_opt(&opts, libc::MNT_RDONLY) {
        return Err(fail(Error::new(e.kind(), format!("nmount exfatfs {dev} -> {fspath}: {e}"))));
    }
    match mounted_at(mp) {
        Ok(Some((_, from))) if from == dev => {}
        other => {
            let _ = crate::sys::unmount(&fspath, 0);
            return Err(fail(Error::other(format!("{fspath}: not the expected mount of {dev}: {other:?}"))));
        }
    }
    // A mount of ours always has its record: without one no later pass could prove the unit is ours.
    if let Err(e) = fs::write(state_file(mp), record_text(unit, img)) {
        let _ = crate::sys::unmount(&fspath, 0);
        return Err(fail(Error::new(e.kind(), format!("write {}: {e}", state_file(mp).display()))));
    }
    seen(mp);
    log!("{img}: mounted {dev} on {fspath} (exfatfs, read-only, lvd type {} sector {} unit {:#x})",
        p.image_type, p.sector, p.secondary);
    Ok(true)
}

/// Unmounts `mp`, one of our mount points (never MNT_FORCE: EBUSY = a title or a running game still uses it), detaches
/// its LVD unit and forgets it (record and folder removed). The unit is maxpack_logic::image_mount::unit_to_detach's:
/// the live mount's /dev/lvdN, or for a dead mount the recorded one when the mount table names it too (so attached
/// this boot); with nothing mounted at `mp` the record may be from before a reboot, its unit now another image's or the
/// system's: not detached. A unit another mount still uses is never detached either.
/// ponytail: a unit whose mount went without its detach (a failed detach, the payload killed in between, an unmount
/// from elsewhere) stays attached until reboot: its number alone cannot tell.
pub fn release(mp: &Path) -> io::Result<()> {
    let fspath = mp.to_string_lossy();
    if mount_of(&fspath).as_deref() != Some(&*fspath) {
        return Err(Error::new(ErrorKind::InvalidInput, format!("{fspath}: not a mount point under {MOUNT_BASE}")));
    }
    let at = what_is_at(mp)?;
    let record = recorded(mp).map(|(u, _)| u);
    let record = match &at {
        At::Dead(from, _) => record.filter(|u| unit_of(from) == Some(*u)),
        _ => record,
    };
    let unit = unit_to_detach(&at.live(), record);
    match crate::sys::unmount(&fspath, 0) {
        Ok(()) => {}
        // EINVAL: nothing mounted there; ENOENT: no such dir.
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) => {}
        Err(e) => return Err(Error::new(e.kind(), format!("unmount {fspath}: {e}"))),
    }
    if let Some(unit) = unit {
        let dev = format!("/dev/lvd{unit}");
        match crate::web::mount_table() {
            Ok(t) if t.iter().any(|(_, from, _)| *from == dev) => {
                log!("{fspath}: {dev} still backs another mount; not detached");
            }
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

/// Releases `mp` with everything on top of it: the titles (/system_ex/app/<TID>) mounted from it
/// (maxpack_logic::image_mount::titles_on), then `mp` itself. `table` is the mount table (web::mount_table); an empty
/// one unmounts no title.
pub fn release_tree(mp: &Path, table: &[(String, String, u64)]) -> io::Result<()> {
    let pairs: Vec<(String, String)> = table.iter().map(|(on, from, _)| (on.clone(), from.clone())).collect();
    for tid in titles_on(&mp.to_string_lossy(), &pairs) {
        crate::register::unmount_title(&tid)?;
    }
    release(mp)
}

/// After a scan: releases every mount of ours whose mount point is not in `keep` (its image is gone, moved, excluded,
/// a duplicate or no longer a game), with the titles on it (maxpack_logic::image_mount::release_list). A mount under a
/// `running` title is left alone. A failure (busy) is logged and tried again next pass.
pub fn release_unused(keep: &HashSet<String>, running: &[String]) {
    // Only mount points directly under our base (`mounts`).
    let ours: Vec<(String, String)> = mounts().into_iter()
        .filter_map(|(mp, image)| Some((mp.to_str()?.to_string(), image.to_str()?.to_string())))
        .collect();
    if ours.is_empty() {
        return;
    }
    let table = match crate::web::mount_table() {
        Ok(t) => t,
        Err(e) => {
            log!("images: getfsstat: {e}");
            return;
        }
    };
    let pairs: Vec<(String, String)> = table.iter().map(|(on, from, _)| (on.clone(), from.clone())).collect();
    let list = release_list(&ours, keep, &pairs, running);
    let mut logged = RELEASE_LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    logged.retain(|(mp, _)| list.contains(mp));
    for mp in list {
        let r = release_tree(Path::new(&mp), &table).map_err(|e| e.to_string());
        let last = logged.iter().position(|(m, _)| *m == mp).map(|i| logged.remove(i).1);
        if let Err(e) = r {
            if last.as_deref() != Some(e.as_str()) {
                log!("{mp}: release: {e}");
            }
            logged.push((mp, e));
        }
    }
}
