//! Mounted `.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc` images (an `.ffpfsc` as two mounts: its container, then the image
//! inside it): the mount record, when a mount is reused, released or detached, the LVD profile of an image and the
//! mounts other tools hold. Pure rules, tested on the PC; the payload does the real mounting on top of them. The bases
//! of other tools' mounts are read, never written.
use crate::images::{bracket_title_id, fnv1a32, mount_of, mount_point, outer_mount_point, outer_of, ImageFs, MOUNT_BASE};
use crate::mounter::display_name;
use crate::titles::valid_tid;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// Where the records of our mounts live, one file per mount name.
pub const STATE_DIR: &str = "/data/maxpack/image-mounts";
/// Where the records of our `.ffpfsc` containers' mounts live (images::outer_mount_point), one file per mount name;
/// the image inside has its record in STATE_DIR as any image's.
pub const STATE_DIR_PFSC: &str = "/data/maxpack/image-mounts/pfsc";
/// LVD flags of a read-only single-image attach: SMP BASE | SINGLE_SAVE_PROFILE | RO_VARIANT.
pub const LVD_FLAGS_SINGLE_RO: u16 = 0x1c;
pub const LVD_TYPE_SINGLE: u16 = 0;
pub const LVD_TYPE_SAVE_DATA: u16 = 5;
/// The legacy UFS attach of an image outside `/data` and `/user` (ShadowMountPlus's DOWNLOAD_DATA type).
pub const LVD_TYPE_DOWNLOAD_DATA: u16 = 7;
/// LVD flags of that attach: `LVD_FLAGS_SINGLE_RO` | DOWNLOAD_DATA_PROFILE (0x02).
pub const LVD_FLAGS_DD_RO: u16 = 0x1e;
/// The sector of a UFS2 attach unless the backing filesystem's block size is smaller.
pub const UFS_SECTOR: u32 = 4096;
/// The nmount flag a legacy UFS mount adds to `MNT_RDONLY`.
pub const MNT_NOATIME: i32 = 0x1000_0000;
pub const SECONDARY_UNIT: u32 = 0x10000;
/// The LVD type of an `.ffpfsc`'s container, and of a PFS image inside it (ShadowMountPlus's nested PFS selectors,
/// `sm_image.c`).
pub const LVD_TYPE_PFSC_OUTER: u16 = 9;
pub const LVD_TYPE_PFSC_INNER: u16 = 8;
/// The sector of a PFS attach: always for a container and a PFS inside it; for an `.ffpfs`, unless the backing
/// filesystem's block size is smaller.
pub const PFS_SECTOR: u32 = 4096;
/// The `ekpfs` nmount option of an unencrypted PFS image: 64 zeros.
const EKPFS_ZEROS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const APP_DIR: &str = "/system_ex/app/";
const ABOVE: &str = "<above>:";

/// The record of a mount: `<unit>\n<image path>`.
pub fn record_text(unit: i32, image: &str) -> String {
    format!("{unit}\n{image}")
}

/// Reads a record back (one trailing `\n` is accepted): a decimal unit in 0..=i32::MAX, a line
/// break and an absolute image path with no line break or NUL.
pub fn parse_record(text: &str) -> Option<(i32, String)> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let (unit, image) = text.split_once('\n')?;
    if unit.is_empty() || !unit.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let unit: i32 = unit.parse().ok()?;
    if !image.starts_with('/') || image.contains(['\n', '\0']) {
        return None;
    }
    Some((unit, image.to_string()))
}

/// Whether `image`'s record reads back as this very path: an absolute path with no line break or NUL. An image
/// whose record would not is never mounted (its mount could never be found again).
pub fn recordable(image: &str) -> bool {
    parse_record(&record_text(0, image)).is_some_and(|(_, i)| i == image)
}

/// The unit of a `/dev/lvd<digits>` source.
pub fn unit_of(from: &str) -> Option<i32> {
    let digits = from.strip_prefix("/dev/lvd")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// What is at our mount point: nothing, a live mount (its `f_mntfromname`) or one whose drive is
/// gone (statfs fails).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Live {
    Absent,
    Mounted(String),
    Dead,
}

/// What statfs said at one of our mount points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Statfs {
    /// It answered: the mount holding the path (`f_mntonname`, `f_mntfromname`).
    Answer { on: String, from: String },
    /// ENOENT: the folder is missing.
    Missing,
    /// Any other error.
    Failed,
}

/// `Live` at our mount point `mp`. A statfs error is a dead mount only while the mount table (`on`, `from`) still
/// lists `mp` itself: mounted this boot, its drive gone. A missing folder, statfs reporting another filesystem (the
/// parent's), or a statfs error at a path the table does not list, is nothing mounted; so a record from before a
/// reboot never gets its unit detached.
pub fn live_of(mp: &str, statfs: &Statfs, table: &[(String, String)]) -> Live {
    match statfs {
        Statfs::Answer { on, from } if on == mp => Live::Mounted(from.clone()),
        Statfs::Answer { .. } | Statfs::Missing => Live::Absent,
        Statfs::Failed if table.iter().any(|(on, _)| on == mp) => Live::Dead,
        Statfs::Failed => Live::Absent,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountAction {
    Reuse,
    Mount,
    ReleaseOther,
    ReleaseDead,
    /// Our live mount of this image, but the file is not the one this run mounted or first reused (rewritten at the
    /// same path): its titles unmounted, released and mounted again.
    ReleaseChanged,
}

/// A live mount is reused only when it is the recorded unit holding this very image; anything
/// else at our mount point is released first.
pub fn decide(live: &Live, record: Option<&(i32, String)>, image: &str) -> MountAction {
    match live {
        Live::Dead => MountAction::ReleaseDead,
        Live::Absent => MountAction::Mount,
        Live::Mounted(from) => match record {
            Some((unit, img)) if unit_of(from) == Some(*unit) && img == image => MountAction::Reuse,
            _ => MountAction::ReleaseOther,
        },
    }
}

/// An image file as one look at it found it: the device of the filesystem holding it (`st_dev`), its size and its
/// mtime. Compared for equality only: the console's clock may be years off. A drive mounted again (unplugged and
/// plugged back, or after rest mode) gets another device, so the same file there is another stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub dev: u64,
    pub size: u64,
    pub mtime: i64,
}

/// `decide`, knowing the image's stamp when this run mounted it or first reused it (`seen`) and now: a reuse whose
/// file is no longer that one is `ReleaseChanged`: rewritten at the same path (an FTP re-upload), or on its drive
/// mounted again, where our mount may still answer statfs but reads through the drive's old mount. A mount first seen
/// in this run (an earlier copy's) cannot tell, and is reused.
pub fn decide_seen(live: &Live, record: Option<&(i32, String)>, image: &str, seen: Option<FileStamp>, now: FileStamp)
    -> MountAction {
    match decide(live, record, image) {
        MountAction::Reuse if seen.is_some_and(|s| s != now) => MountAction::ReleaseChanged,
        action => action,
    }
}

/// The unit to detach after unmounting. A live mount's own unit wins; with nothing mounted the
/// record is from before a reboot and its number may be another device's now; a dead mount was
/// attached this boot, so its recorded unit is ours.
pub fn unit_to_detach(live: &Live, record: Option<i32>) -> Option<i32> {
    match live {
        Live::Mounted(from) => unit_of(from),
        Live::Absent => None,
        Live::Dead => record,
    }
}

/// The unit releasing `mp` detaches: `unit_to_detach`, with a dead mount's recorded unit only when the mount table's
/// row at `mp` names that same unit (proof the record is this mount's).
pub fn unit_to_release(mp: &str, live: &Live, record: Option<i32>, table: &[(String, String)]) -> Option<i32> {
    let record = match live {
        Live::Dead => record.filter(|u| table.iter().any(|(on, from)| on == mp && unit_of(from) == Some(*u))),
        Live::Mounted(_) | Live::Absent => record,
    };
    unit_to_detach(live, record)
}

/// Whether `unit` still backs a mount of `table` (read after the unmount): it is not detached then.
pub fn backs_a_mount(unit: i32, table: &[(String, String)]) -> bool {
    table.iter().any(|(_, from)| unit_of(from) == Some(unit))
}

/// The mount failures of the scan's passes, by image path. One is believed when the next pass fails again for the
/// same file (`FileStamp` equal; the messages may differ, a unit number in them); a believed one is not tried again
/// while the file stays as it is, or until its mount point is cleared (`forget_if`). A path a pass did not try is
/// forgotten at its end, so an image whose drive was unplugged is tried again when it is back; so is one whose drive
/// was mounted again between two passes (another device).
pub struct MountFailures<P> {
    /// (stamp, why) of each believed failure.
    believed: HashMap<P, (FileStamp, String)>,
    /// The failures not believed yet, of this pass and of the last one.
    pending: HashMap<P, FileStamp>,
    last: HashMap<P, FileStamp>,
    /// The paths tried this pass.
    seen: HashSet<P>,
}

impl<P: Eq + Hash + Clone> MountFailures<P> {
    pub fn new() -> Self {
        MountFailures { believed: HashMap::new(), pending: HashMap::new(), last: HashMap::new(), seen: HashSet::new() }
    }

    /// The believed failure of `path` while its stamp stays: it is not tried again then. Either way the path counts as
    /// tried this pass.
    pub fn believed(&mut self, path: &P, stamp: FileStamp) -> Option<String> {
        self.seen.insert(path.clone());
        match self.believed.get(path) {
            Some((s, why)) if *s == stamp => Some(why.clone()),
            Some(_) => {
                self.believed.remove(path);
                None
            }
            None => None,
        }
    }

    /// A failure of this pass: true when it is believed now (the last pass failed for the same stamp).
    pub fn failed(&mut self, path: P, stamp: FileStamp, why: String) -> bool {
        self.seen.insert(path.clone());
        if self.last.get(&path) == Some(&stamp) {
            self.pending.remove(&path);
            self.believed.insert(path, (stamp, why));
            return true;
        }
        self.pending.insert(path, stamp);
        false
    }

    /// A mount point was cleared (released): the believed failures of the images `on_it` says it belongs to are tried
    /// again, and believed again only after two more passes in a row. A failure not believed yet keeps its count.
    pub fn forget_if(&mut self, on_it: impl Fn(&P) -> bool) {
        self.believed.retain(|p, _| !on_it(p));
    }

    /// A mount that worked: the path's failures are forgotten.
    pub fn mounted(&mut self, path: &P) {
        self.seen.insert(path.clone());
        self.believed.remove(path);
        self.pending.remove(path);
    }

    /// Ends a scan pass: the paths it did not try are forgotten, and so are the last pass's failures; this pass's are
    /// believed if the next pass fails again.
    pub fn end_pass(&mut self) {
        let seen = std::mem::take(&mut self.seen);
        self.believed.retain(|p, _| seen.contains(p));
        self.last = std::mem::take(&mut self.pending);
    }
}

impl<P: Eq + Hash + Clone> Default for MountFailures<P> {
    fn default() -> Self {
        Self::new()
    }
}

/// Lines a pass may meet again each time (a busy release, a mount at our mount point that is not ours or dead, the
/// mount table not readable): one per key, logged only when its text changes.
#[derive(Default)]
pub struct Repeats {
    last: Vec<(String, String)>,
}

impl Repeats {
    pub const fn new() -> Self {
        Repeats { last: Vec::new() }
    }

    /// Whether `line` is new for `key` (log it then); it becomes the key's last line.
    pub fn changed(&mut self, key: &str, line: &str) -> bool {
        match self.last.iter_mut().find(|(k, _)| k == key) {
            Some((_, last)) if last == line => false,
            Some((_, last)) => {
                *last = line.to_string();
                true
            }
            None => {
                self.last.push((key.to_string(), line.to_string()));
                true
            }
        }
    }

    /// What `key` stood for is over: its next line is logged again.
    pub fn reset(&mut self, key: &str) {
        self.last.retain(|(k, _)| k != key);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LvdProfile {
    pub sector: u32,
    pub secondary: u32,
    pub image_type: u16,
    pub flags: u16,
    /// Whether the nmount adds `MNT_NOATIME` to `MNT_RDONLY` (the legacy UFS profile).
    pub noatime: bool,
}

fn under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// The LVD attach profile of an exFAT image: sector 512 or the backing filesystem's block size
/// when that is 1..=511; secondary unit 0x10000 unless the sector does not divide it; type 5
/// under `/data` or `/user`, else 0.
pub fn exfat_profile(image: &str, backing_bsize: u64) -> LvdProfile {
    let sector = if (1..512).contains(&backing_bsize) { backing_bsize as u32 } else { 512 };
    let secondary = if SECONDARY_UNIT % sector == 0 { SECONDARY_UNIT } else { sector };
    let save = under(image, "/data") || under(image, "/user");
    LvdProfile {
        sector,
        secondary,
        image_type: if save { LVD_TYPE_SAVE_DATA } else { LVD_TYPE_SINGLE },
        flags: LVD_FLAGS_SINGLE_RO,
        noatime: false,
    }
}

/// The LVD attach profile of a UFS2 image, as ShadowMountPlus's `sm_mount_defs.h` has it: sector 4096 or the backing
/// filesystem's block size when that is 1..=4095; under `/data` or `/user` type 5, flags 0x1c, secondary unit 0x10000
/// (the sector itself when it does not divide it); elsewhere (a USB or M.2 drive) the legacy type 7, flags 0x1e,
/// secondary unit = the sector and `MNT_NOATIME`.
pub fn ufs2_profile(image: &str, backing_bsize: u64) -> LvdProfile {
    let sector = if (1..u64::from(UFS_SECTOR)).contains(&backing_bsize) { backing_bsize as u32 } else { UFS_SECTOR };
    if under(image, "/data") || under(image, "/user") {
        let secondary = if SECONDARY_UNIT % sector == 0 { SECONDARY_UNIT } else { sector };
        LvdProfile { sector, secondary, image_type: LVD_TYPE_SAVE_DATA, flags: LVD_FLAGS_SINGLE_RO, noatime: false }
    } else {
        LvdProfile { sector, secondary: sector, image_type: LVD_TYPE_DOWNLOAD_DATA, flags: LVD_FLAGS_DD_RO, noatime: true }
    }
}

/// The LVD attach profile of a PFS image (`.ffpfs`), as ShadowMountPlus's `sm_mount_defs.h` and `sm_image.c` have it:
/// sector 4096 or the backing filesystem's block size when that is 1..=4095; type 5 and flags 0x1c everywhere; under
/// `/data` or `/user` secondary unit 0x10000 (the sector itself when it does not divide it), elsewhere the sector.
pub fn pfs_profile(image: &str, backing_bsize: u64) -> LvdProfile {
    let sector = if (1..u64::from(PFS_SECTOR)).contains(&backing_bsize) { backing_bsize as u32 } else { PFS_SECTOR };
    let secondary = if (under(image, "/data") || under(image, "/user")) && SECONDARY_UNIT % sector == 0 {
        SECONDARY_UNIT
    } else {
        sector
    };
    LvdProfile { sector, secondary, image_type: LVD_TYPE_SAVE_DATA, flags: LVD_FLAGS_SINGLE_RO, noatime: false }
}

/// The LVD attach profile of an `.ffpfsc`'s container, wherever it lies: sector and unit 4096, type 9, flags 0x1c.
pub fn pfsc_outer_profile() -> LvdProfile {
    LvdProfile {
        sector: PFS_SECTOR,
        secondary: PFS_SECTOR,
        image_type: LVD_TYPE_PFSC_OUTER,
        flags: LVD_FLAGS_SINGLE_RO,
        noatime: false,
    }
}

/// The LVD attach profile of the image inside an `.ffpfsc` (`inner`, images::pfsc_inside), at `inner_path` in the
/// container's mount: a PFS image sector and unit 4096, type 8, flags 0x1c; an exFAT or UFS2 image its own profile of
/// that path, the legacy one since it lies under `/mnt`. A container never holds a container (pfsc_inside); asked for
/// one, it gives a PFS image's.
pub fn pfsc_inner_profile(inner: ImageFs, inner_path: &str, backing_bsize: u64) -> LvdProfile {
    match inner {
        ImageFs::Exfat => exfat_profile(inner_path, backing_bsize),
        ImageFs::Ufs2 => ufs2_profile(inner_path, backing_bsize),
        ImageFs::Pfs | ImageFs::Pfsc => LvdProfile { image_type: LVD_TYPE_PFSC_INNER, ..pfsc_outer_profile() },
    }
}

/// The LVD attach profile of an image of kind `fs` (of an `.ffpfsc`, its container's).
pub fn profile(fs: ImageFs, image: &str, backing_bsize: u64) -> LvdProfile {
    match fs {
        ImageFs::Exfat => exfat_profile(image, backing_bsize),
        ImageFs::Ufs2 => ufs2_profile(image, backing_bsize),
        ImageFs::Pfs => pfs_profile(image, backing_bsize),
        ImageFs::Pfsc => pfsc_outer_profile(),
    }
}

/// The nmount options of each filesystem after `from` and `fspath`: `(name, value)`, a flag having none. A PFS image's
/// are ShadowMountPlus's (`sm_image.c`), the same for an `.ffpfs`, an `.ffpfsc`'s container and a PFS image inside it.
pub fn fs_options(fs: ImageFs) -> &'static [(&'static str, Option<&'static str>)] {
    match fs {
        ImageFs::Pfs | ImageFs::Pfsc => &[
            ("fstype", Some("pfs")),
            ("sigverify", Some("0")),
            ("mkeymode", Some("AC")),
            ("budgetid", Some("game")),
            ("playgo", Some("0")),
            ("disc", Some("0")),
            ("ekpfs", Some(EKPFS_ZEROS)),
            ("async", None),
            ("noatime", None),
            ("automounted", None),
        ],
        ImageFs::Exfat => &[
            ("fstype", Some("exfatfs")),
            ("budgetid", Some("game")),
            ("large", Some("yes")),
            ("timezone", Some("static")),
            ("async", None),
            ("noatime", None),
            ("ignoreacl", None),
            ("automounted", None),
        ],
        ImageFs::Ufs2 => &[("fstype", Some("ufs")), ("budgetid", Some("game")), ("async", None), ("noatime", None), ("automounted", None)],
    }
}

/// The title ids registered on a mount: every `/system_ex/app/<TID>` whose source is `mp` or lies
/// inside it (a leading `<above>:` is ignored). Sorted, once each.
pub fn titles_on(mp: &str, table: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = table
        .iter()
        .filter_map(|(on, from)| {
            let tid = on.strip_prefix(APP_DIR)?;
            let from = from.strip_prefix(ABOVE).unwrap_or(from);
            let inside = from == mp || under(from, mp);
            (valid_tid(tid) && inside).then(|| tid.to_string())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The mount points of ours to release: not kept, and with no running title on them. Sorted.
pub fn release_list(
    ours: &[(String, String)],
    keep: &HashSet<String>,
    table: &[(String, String)],
    running: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = ours
        .iter()
        .filter(|(mp, _)| !keep.contains(mp) && !titles_on(mp, table).iter().any(|t| running.contains(t)))
        .map(|(mp, _)| mp.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The `.ffpfsc` containers to release once their inner mounts are: those of `outers` (container mount point, image
/// path, from STATE_DIR_PFSC) whose image has no inner mount in `inners` (mount point, image path, from STATE_DIR) at
/// its `mount_point`. A container is released only after the image inside it, so one whose inner is still mounted
/// (busy, kept, a running title on it) stays; one left without it (the payload stopped in between) goes. Sorted.
pub fn orphan_containers(outers: &[(String, String)], inners: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = outers
        .iter()
        .filter(|(_, img)| !inners.iter().any(|(mp, i)| i == img && *mp == mount_point(img)))
        .map(|(mp, _)| mp.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The folder holding the record of our mount point `mp`: STATE_DIR for an image's (images::mount_of), STATE_DIR_PFSC
/// for an `.ffpfsc` container's (images::outer_of); None for any other path, which is never one of ours to release.
pub fn record_dir(mp: &str) -> Option<&'static str> {
    if mount_of(mp).as_deref() == Some(mp) {
        Some(STATE_DIR)
    } else if outer_of(mp).as_deref() == Some(mp) {
        Some(STATE_DIR_PFSC)
    } else {
        None
    }
}

/// The container under our image mount point `mp` whose record names `image`: the `outer_mount_point` of an
/// `.ffpfsc`, released after `mp`. None for every other image, and for a path that is no image mount point of ours.
pub fn container_of(mp: &str, image: &str) -> Option<String> {
    let name = image.rsplit('/').next().unwrap_or(image);
    (mount_of(mp).as_deref() == Some(mp) && ImageFs::of_name(name) == Some(ImageFs::Pfsc))
        .then(|| outer_mount_point(image))
}

/// Whether the container of the `.ffpfsc` `image` may be released now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerRelease {
    /// Yes: this mount point (`outer_mount_point`).
    Release(String),
    /// Something is still at the image's `mount_point` (live or dead, recorded or not): the container stays for a
    /// later pass. Never left to the kernel refusing the unmount.
    InnerMounted,
    /// The pass keeps the image's mount (`keep`, mount points): its container stays.
    Kept,
}

/// Whether the container of `image` is released, `inner` being what is at its `mount_point` and `keep` the mount
/// points the pass keeps (empty when the release is asked for, not found by a pass).
pub fn container_release(image: &str, inner: &Live, keep: &HashSet<String>) -> ContainerRelease {
    if keep.contains(&mount_point(image)) {
        ContainerRelease::Kept
    } else if *inner != Live::Absent {
        ContainerRelease::InnerMounted
    } else {
        ContainerRelease::Release(outer_mount_point(image))
    }
}

/// The image in a mounted container, from its root's entries (name, whether it is a regular file): exactly one
/// regular file, else why not. `<n>` counts every entry, and a lone entry that is no regular file counts as none.
pub fn container_file<N: Clone>(entries: &[(N, bool)]) -> Result<N, String> {
    match entries {
        [(name, true)] => Ok(name.clone()),
        [_] => Err("the container holds 0 files".to_string()),
        _ => Err(format!("the container holds {} files", entries.len())),
    }
}

/// Which of our mounts a `mounted_line` is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountLayer {
    /// An image file mounted directly (every kind but an `.ffpfsc`).
    Image,
    /// An `.ffpfsc`'s container, on `outer_mount_point`.
    Container,
    /// The image inside an `.ffpfsc`'s container, on `mount_point`.
    Inside,
}

/// The log line of a mount of `image` (`dev` on `mp`, a filesystem of kind `fs` attached with `p`).
pub fn mounted_line(image: &str, dev: &str, mp: &str, fs: ImageFs, layer: MountLayer, p: &LvdProfile) -> String {
    let what = match layer {
        MountLayer::Image => fs.fstype().to_string(),
        MountLayer::Container => format!("{} container", fs.fstype()),
        MountLayer::Inside => format!("{} inside the container", fs.fstype()),
    };
    format!("{image}: mounted {dev} on {mp} ({what}, read-only, lvd type {} sector {} unit {:#x})",
        p.image_type, p.sector, p.secondary)
}

/// Where other tools mount images, and who they are.
fn foreign_bases() -> [(&'static str, &'static str); 3] {
    let shadow = display_name("shadowmountplus.elf");
    let kraken = display_name("kraken-mount.elf");
    [("/mnt/shadowmnt", shadow), ("/mnt/shadowmnt/pfsc", shadow), ("/mnt/krakenmount", kraken)]
}

/// The tool holding `image` mounted: a device mount directly in another tool's base whose name
/// ends in `_<fnv1a32 of the image path>`. Our own base never counts.
pub fn foreign_mount(image: &str, table: &[(String, String)]) -> Option<&'static str> {
    debug_assert!(!foreign_bases().iter().any(|(b, _)| *b == MOUNT_BASE));
    let suffix = format!("_{:08x}", fnv1a32(image.as_bytes()));
    table.iter().find_map(|(on, from)| {
        if !(from.starts_with("/dev/lvd") || from.starts_with("/dev/md")) {
            return None;
        }
        let (dir, name) = on.rsplit_once('/')?;
        let (_, tool) = foreign_bases().into_iter().find(|(b, _)| *b == dir)?;
        name.ends_with(&suffix).then_some(tool)
    })
}

/// The first image on `drive` that another tool holds, with the tool.
pub fn foreign_on_drive<'a>(drive: &str, images: &'a [String], table: &[(String, String)]) -> Option<(&'a str, &'static str)> {
    images.iter().filter(|i| under(i, drive)).find_map(|i| foreign_mount(i, table).map(|t| (i.as_str(), t)))
}

/// The tool a delete of `image` must leave alone: the one the last scan found holding it (`scanned`), else one whose
/// mount the table shows now (made since that scan).
pub fn holder(scanned: Option<&'static str>, image: &str, table: &[(String, String)]) -> Option<&'static str> {
    scanned.or_else(|| foreign_mount(image, table))
}

/// The error and the log line of a game whose image `tool` has mounted.
pub fn held_line(tid: &str, image: &str, tool: &str) -> String {
    format!("{tid} ({image}): {tool} has this image mounted; MaxPack leaves another tool's mounts alone (restart the \
        console to play it here)")
}

/// /api/delete's refusal (409) of an image `tool` has mounted.
pub fn delete_refusal(tool: &str) -> String {
    format!("{tool} has this image mounted; MaxPack does not touch another tool's mounts: restart the console, then \
        delete it")
}

/// Whether another tool holds an image the scan never opens (an excluded one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// That tool has it mounted.
    Held(&'static str),
    /// The mount table could not be read: one may have.
    Unknown,
}

/// The `Hold` of `image` from the mount table (None: it could not be read); None when no other tool has it mounted.
pub fn hold(image: &str, table: Option<&[(String, String)]>) -> Option<Hold> {
    match table {
        Some(table) => foreign_mount(image, table).map(Hold::Held),
        None => Some(Hold::Unknown),
    }
}

/// The titles MaxPack may know an image by without opening it: its file name's `[TID]`, and the title of every cache
/// built from a game folder in its mount point (`cached`: (stamp source, title id)). Sorted, once each.
pub fn image_titles(image: &str, cached: &[(String, String)]) -> Vec<String> {
    let mp = mount_point(image);
    let name = image.rsplit('/').next().unwrap_or(image);
    let in_mount = cached.iter().filter(|(source, tid)| (*source == mp || under(source, &mp)) && valid_tid(tid));
    let mut out: Vec<String> =
        bracket_title_id(name).map(str::to_string).into_iter().chain(in_mount.map(|(_, tid)| tid.clone())).collect();
    out.sort();
    out.dedup();
    out
}

/// The titles a pass leaves to another tool (`left_alone`).
#[derive(Debug, PartialEq, Eq)]
pub struct LeftAlone {
    /// Never purged nor auto-removed: the titles of the excluded images another tool holds or may hold.
    pub spare: Vec<String>,
    /// Launched through that tool's registration: MaxPack overlays nothing on them.
    pub foreign: Vec<String>,
}

/// The titles a pass leaves to another tool. `held`: the title ids of the held games (in the library, so already
/// kept from purge and auto-remove; always foreign, since the held image holds the title). `excluded`: each excluded
/// image another tool holds or may hold, with its `image_titles`. `ours`: the titles a copy of ours holds (the
/// library's other games, the sources still being copied), whose launch stays ours even when an excluded image another
/// tool holds names them too. Sorted, once each.
pub fn left_alone(held: &[&str], excluded: &[(Hold, &[String])], ours: &[&str]) -> LeftAlone {
    let mut spare: Vec<String> = excluded.iter().flat_map(|(_, titles)| titles.iter().cloned()).collect();
    let held_excluded =
        excluded.iter().filter(|(h, _)| matches!(h, Hold::Held(_))).flat_map(|(_, titles)| titles.iter());
    let mut foreign: Vec<String> = held.iter().map(|t| t.to_string())
        .chain(held_excluded.filter(|t| !ours.contains(&t.as_str())).cloned())
        .collect();
    for v in [&mut spare, &mut foreign] {
        v.sort();
        v.dedup();
    }
    LeftAlone { spare, foreign }
}

/// /api/eject's refusal (409) of a drive holding an image (`name`, its file name) that `tool` has mounted.
pub fn eject_refusal(name: &str, tool: &str) -> String {
    format!("{name} is mounted by {tool}; MaxPack does not release another tool's mounts: restart the console, then \
        eject the drive")
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: &str = "/mnt/usb0/homebrew/Copper Vale [PPSA01234].exfat";

    fn t(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test] fn hash_of_the_fixture() { assert_eq!(format!("{:08x}", fnv1a32(IMG.as_bytes())), "566e046e"); }
    #[test] fn record_format() {
        let text = record_text(3, IMG);
        assert_eq!(text, format!("3\n{IMG}"));
        assert_eq!(parse_record(&text), Some((3, IMG.to_string())));
        assert_eq!(parse_record(&format!("{text}\n")), Some((3, IMG.to_string())));
        for bad in ["", "3", "3\n", "-1\n/a.exfat", "+3\n/a.exfat", " 3\n/a.exfat", "x\n/a.exfat", "3\nrel.exfat",
                    "3\n/a\nb.exfat", "3\n/a\0b.exfat", "99999999999\n/a.exfat"] { assert_eq!(parse_record(bad), None, "{bad:?}"); }
    }
    #[test] fn units() {
        assert_eq!((unit_of("/dev/lvd7"), unit_of("/dev/lvd12")), (Some(7), Some(12)));
        for f in ["/dev/lvd", "/dev/lvdx", "/dev/lvd7p1", "/dev/md3", "/mnt/usb0/a", ""] { assert_eq!(unit_of(f), None, "{f}"); }
    }
    #[test] fn mount_decisions() {
        let (rec, m) = ((7, IMG.to_string()), |f: &str| Live::Mounted(f.into()));
        assert_eq!(decide(&m("/dev/lvd7"), Some(&rec), IMG), MountAction::Reuse);
        assert_eq!(decide(&m("/dev/lvd8"), Some(&rec), IMG), MountAction::ReleaseOther);
        assert_eq!(decide(&m("/dev/lvd7"), Some(&(7, "/mnt/usb0/other.exfat".into())), IMG), MountAction::ReleaseOther);
        assert_eq!(decide(&m("/dev/lvd7"), None, IMG), MountAction::ReleaseOther);
        assert_eq!(decide(&m("/dev/md2"), Some(&rec), IMG), MountAction::ReleaseOther);
        assert_eq!((decide(&Live::Absent, Some(&rec), IMG), decide(&Live::Absent, None, IMG)), (MountAction::Mount, MountAction::Mount));
        assert_eq!(decide(&Live::Dead, Some(&rec), IMG), MountAction::ReleaseDead);
    }
    #[test] fn detach_units() {
        assert_eq!(unit_to_detach(&Live::Mounted("/dev/lvd7".into()), Some(3)), Some(7)); // the live mount's unit wins
        assert_eq!(unit_to_detach(&Live::Absent, Some(3)), None);                          // a record from before a reboot
        assert_eq!(unit_to_detach(&Live::Dead, Some(3)), Some(3));                         // the drive went: attached this boot
        assert_eq!(unit_to_detach(&Live::Dead, None), None);
        assert_eq!(unit_to_detach(&Live::Mounted("/dev/md1".into()), Some(3)), None);
    }
    #[test] fn profiles() {
        let p = exfat_profile;
        assert_eq!(p("/data/homebrew/a.exfat", 32768), LvdProfile { sector: 512, secondary: 0x10000, image_type: 5, flags: 0x1c, noatime: false });
        assert_eq!(p("/mnt/usb0/homebrew/a.exfat", 65536), LvdProfile { sector: 512, secondary: 0x10000, image_type: 0, flags: 0x1c, noatime: false });
        assert_eq!([p("/user/data/a.exfat", 0), p("/mnt/ext1/a.exfat", 0), p("/database/a.exfat", 0)].map(|x| x.image_type), [5, 0, 0]);
        assert_eq!([p("/data/a.exfat", 0), p("/data/a.exfat", 256), p("/data/a.exfat", 384)].map(|x| (x.sector, x.secondary)),
                   [(512, 0x10000), (256, 0x10000), (384, 384)]);
    }
    #[test] fn titles_on_mount() {
        let mp = "/mnt/maxpack/CopperValePPSA01234_566e046e";
        let table = t(&[("/system_ex/app/PPSA01234", mp), ("/system_ex/app/TEST00001", &format!("<above>:{mp}/sub")),
            ("/system_ex/app/TEST00002", &format!("{mp}x")), ("/system_ex/app/NPXS20001", mp), (mp, "/dev/lvd3")]);
        assert_eq!(titles_on(mp, &table), ["PPSA01234", "TEST00001"]);
    }
    #[test] fn what_is_released() {
        let (a, b, c) = ("/mnt/maxpack/A_00000001", "/mnt/maxpack/B_00000002", "/mnt/maxpack/C_00000003");
        let ours = t(&[(a, "/data/homebrew/A.exfat"), (b, "/mnt/usb0/B.exfat"), (c, "/mnt/usb0/C.exfat")]);
        let table = t(&[("/system_ex/app/TEST00001", b)]);
        let keep: HashSet<String> = [a.to_string()].into();
        assert_eq!(release_list(&ours, &keep, &table, &["TEST00001".into()]), [c]);   // a running title's mount stays
        assert_eq!(release_list(&ours, &keep, &table, &[]), [b, c]);
        assert!(release_list(&ours, &[a, b, c].map(String::from).into(), &table, &[]).is_empty());
    }
    #[test] fn foreign_mounts() {
        let one = |on: String, from: &str| foreign_mount(IMG, &[(on, from.to_string())]);
        let h = "566e046e";
        assert_eq!(one(format!("/mnt/shadowmnt/Copper Vale [PPSA01234]_{h}"), "/dev/lvd2"), Some("ShadowMount+"));
        assert_eq!(one(format!("/mnt/shadowmnt/pfsc/x_{h}"), "/dev/lvd2"), Some("ShadowMount+"));
        assert_eq!(one(format!("/mnt/shadowmnt/x_{h}"), "/dev/md0"), Some("ShadowMount+"));
        assert_eq!(one(format!("/mnt/krakenmount/CopperValePPSA01234_{h}"), "/dev/lvd4"), Some("Kraken Mount"));
        assert_eq!(one(format!("/mnt/maxpack/CopperValePPSA01234_{h}"), "/dev/lvd4"), None);  // ours
        assert_eq!(one("/mnt/shadowmnt/x_5f0697f7".into(), "/dev/lvd2"), None);              // another image
        assert_eq!(one(format!("/mnt/shadowmnt/x_{h}"), "/mnt/usb0/x"), None);               // not a device
        assert_eq!(one(format!("/mnt/shadowmnt/a/x_{h}"), "/dev/lvd2"), None);               // not directly in a base
        assert_eq!(one(format!("/mnt/shadowmnt/x_{h}x"), "/dev/lvd2"), None);
    }
    #[test] fn recordable_paths() {
        for ok in [IMG, "/data/homebrew/\u{65e5}\u{672c}.exfat", "/mnt/usb0/a b [x].EXFAT"] { assert!(recordable(ok), "{ok}"); }
        // A line break would cut the record, and a trailing one is dropped on reading: never read back as it is.
        for bad in ["/mnt/usb0/a\nb.exfat", "/mnt/usb0/a.exfat\n", "/mnt/usb0/a\0b.exfat", "rel.exfat", ""] {
            assert!(!recordable(bad), "{bad:?}");
        }
    }
    #[test] fn live_from_statfs_and_the_table() {
        let mp = "/mnt/maxpack/CopperValePPSA01234_566e046e";
        let ans = |on: &str, from: &str| Statfs::Answer { on: on.into(), from: from.into() };
        let listed = t(&[(mp, "/dev/lvd3")]);
        assert_eq!(live_of(mp, &ans(mp, "/dev/lvd3"), &[]), Live::Mounted("/dev/lvd3".into()));
        // statfs reports the parent's filesystem, or the folder is missing: nothing is mounted, the table aside.
        assert_eq!(live_of(mp, &ans("/mnt", "/dev/md0"), &listed), Live::Absent);
        assert_eq!(live_of(mp, &Statfs::Missing, &listed), Live::Absent);
        // A statfs error is a dead mount only while the table lists the mount point itself.
        assert_eq!(live_of(mp, &Statfs::Failed, &listed), Live::Dead);
        assert_eq!(live_of(mp, &Statfs::Failed, &[]), Live::Absent);
        let (x, sub) = (format!("{mp}x"), format!("{mp}/sub"));
        let near = t(&[(&x, "/dev/lvd3"), (&sub, "/dev/lvd3"), ("/mnt/maxpack", "/dev/lvd3")]);
        assert_eq!(live_of(mp, &Statfs::Failed, &near), Live::Absent);
    }
    #[test] fn units_released() {
        let mp = "/mnt/maxpack/CopperValePPSA01234_566e046e";
        let m = |f: &str| Live::Mounted(f.into());
        assert_eq!(unit_to_release(mp, &m("/dev/lvd7"), Some(3), &[]), Some(7));
        assert_eq!(unit_to_release(mp, &m("/dev/md1"), Some(3), &[]), None);
        assert_eq!(unit_to_release(mp, &Live::Absent, Some(3), &t(&[(mp, "/dev/lvd3")])), None);  // a record from before a reboot
        // A dead mount's recorded unit only when the table's row at the mount point names that same unit.
        assert_eq!(unit_to_release(mp, &Live::Dead, Some(3), &t(&[(mp, "/dev/lvd3")])), Some(3));
        assert_eq!(unit_to_release(mp, &Live::Dead, Some(3), &t(&[(mp, "/dev/lvd4")])), None);
        assert_eq!(unit_to_release(mp, &Live::Dead, Some(3), &t(&[("/mnt/shadowmnt/x_566e046e", "/dev/lvd3")])), None);
        assert_eq!(unit_to_release(mp, &Live::Dead, Some(3), &t(&[(mp, "/mnt/usb0/x")])), None);
        assert_eq!(unit_to_release(mp, &Live::Dead, None, &t(&[(mp, "/dev/lvd3")])), None);
        assert_eq!(unit_to_release(mp, &Live::Dead, Some(3), &[]), None);
    }
    #[test] fn units_still_in_use() {
        let table = t(&[("/mnt/shadowmnt/x_566e046e", "/dev/lvd3"), ("/mnt/usb0", "/dev/da0s1"),
            ("/system_ex/app/PPSA01234", "/mnt/x")]);
        assert!(backs_a_mount(3, &table));
        for unit in [0, 4, 31] { assert!(!backs_a_mount(unit, &table), "{unit}"); }
        assert!(!backs_a_mount(3, &[]));
    }
    /// An image file on the drive of device 1.
    fn st(size: u64, mtime: i64) -> FileStamp {
        FileStamp { dev: 1, size, mtime }
    }
    #[test] fn reuse_of_a_changed_image() {
        let (rec, live) = ((7, IMG.to_string()), Live::Mounted("/dev/lvd7".into()));
        let d = |seen, now| decide_seen(&live, Some(&rec), IMG, seen, now);
        // First seen in this run (an earlier copy's mount): reused; the same size and mtime since: reused.
        assert_eq!(d(None, st(100, 5)), MountAction::Reuse);
        assert_eq!(d(Some(st(100, 5)), st(100, 5)), MountAction::Reuse);
        // Another size or mtime, either way (only equality counts: the console clock may be years off).
        for (size, mtime) in [(101, 5), (100, 6), (100, 4), (0, 5)] {
            assert_eq!(d(Some(st(100, 5)), st(size, mtime)), MountAction::ReleaseChanged, "{size} {mtime}");
        }
        // Only a reuse is affected.
        assert_eq!(decide_seen(&Live::Absent, Some(&rec), IMG, Some(st(1, 1)), st(2, 2)), MountAction::Mount);
        assert_eq!(decide_seen(&Live::Dead, Some(&rec), IMG, Some(st(1, 1)), st(2, 2)), MountAction::ReleaseDead);
        let other = Live::Mounted("/dev/lvd8".into());
        assert_eq!(decide_seen(&other, Some(&rec), IMG, Some(st(1, 1)), st(1, 1)), MountAction::ReleaseOther);
    }
    #[test] fn a_drive_mounted_again() {
        // The same file (size and mtime) on its drive mounted again since (unplugged and plugged back, or rest mode):
        // another device. Our mount still answers statfs, but it reads through the old one: made again.
        let (rec, live) = ((7, IMG.to_string()), Live::Mounted("/dev/lvd7".into()));
        let was = FileStamp { dev: 0x5c00_0001, size: 100, mtime: 5 };
        let back = FileStamp { dev: 0x5c00_0002, ..was };
        assert_eq!(decide_seen(&live, Some(&rec), IMG, Some(was), back), MountAction::ReleaseChanged);
        assert_eq!(decide_seen(&live, Some(&rec), IMG, Some(back), back), MountAction::Reuse);
        // A mount failure believed on the old drive is tried again on the drive mounted again, even when no pass saw
        // the drive gone, and believed again only after two passes in a row there.
        let mut m: MountFailures<&str> = MountFailures::new();
        m.failed(IMG, was, "x".into());
        m.end_pass();
        assert!(m.failed(IMG, was, "x".into()));
        m.end_pass();
        assert!(m.believed(&IMG, was).is_some());
        assert_eq!(m.believed(&IMG, back), None);
        assert!(!m.failed(IMG, back, "x".into()));
        m.end_pass();
        assert!(m.failed(IMG, back, "x".into()));
        // A failure not believed yet does not count for the drive mounted again either.
        let mut m: MountFailures<&str> = MountFailures::new();
        m.failed(IMG, was, "x".into());
        m.end_pass();
        assert!(!m.failed(IMG, back, "x".into()));
    }
    #[test] fn mount_failures_believed_on_the_next_pass() {
        let (a, b) = ("/mnt/usb0/a.exfat", "/data/homebrew/b.exfat");
        let mut m: MountFailures<&str> = MountFailures::new();
        assert_eq!(m.believed(&a, st(10, 5)), None);
        assert!(!m.failed(a, st(10, 5), "lvd attach: Operation not permitted".into()));
        m.end_pass();
        // The next pass fails again for the same file, with another message (a unit number in it): believed.
        assert_eq!(m.believed(&a, st(10, 5)), None);
        assert!(m.failed(a, st(10, 5), "nmount exfatfs /dev/lvd4 -> x: Invalid argument".into()));
        m.end_pass();
        assert_eq!(m.believed(&a, st(10, 5)).as_deref(), Some("nmount exfatfs /dev/lvd4 -> x: Invalid argument"));
        m.end_pass();
        assert!(m.believed(&a, st(10, 5)).is_some());
        // The file changed: tried again, and the old belief is gone.
        assert_eq!(m.believed(&a, st(11, 5)), None);
        assert_eq!(m.believed(&a, st(10, 5)), None);
        // Another size or mtime in the next pass, or a pass in between that did not fail, is a first failure again.
        for (size, mtime) in [(11, 5), (10, 6)] {
            let mut m: MountFailures<&str> = MountFailures::new();
            m.failed(a, st(10, 5), "x".into());
            m.end_pass();
            assert!(!m.failed(a, st(size, mtime), "x".into()), "{size} {mtime}");
        }
        let mut m: MountFailures<&str> = MountFailures::new();
        m.failed(a, st(10, 5), "x".into());
        m.end_pass();
        assert_eq!(m.believed(&a, st(10, 5)), None);   // tried, not failed (MaxPack did not mount then)
        m.end_pass();
        assert!(!m.failed(a, st(10, 5), "x".into()));
        // A mount that works forgets the failures.
        let mut m: MountFailures<&str> = MountFailures::new();
        m.failed(a, st(10, 5), "x".into());
        m.mounted(&a);
        m.end_pass();
        assert!(!m.failed(a, st(10, 5), "x".into()));
        // A path a pass did not try is forgotten (a drive unplugged and back is tried again).
        let mut m: MountFailures<&str> = MountFailures::new();
        m.failed(a, st(10, 5), "x".into());
        m.failed(b, st(20, 5), "y".into());
        m.end_pass();
        m.failed(a, st(10, 5), "x".into());
        m.failed(b, st(20, 5), "y".into());
        m.end_pass();
        assert!(m.believed(&b, st(20, 5)).is_some());
        m.end_pass();
        assert_eq!(m.believed(&a, st(10, 5)), None);
        assert!(m.believed(&b, st(20, 5)).is_some());
    }
    #[test] fn mount_failures_forgotten_when_the_mount_point_is_cleared() {
        let (a, b) = ("/mnt/usb0/a.exfat", "/mnt/usb1/b.exfat");
        let on_a = |p: &&str| *p == a;
        // A believed failure is tried again once its mount point is cleared, and needs two passes in a row again;
        // another image's belief stays.
        let mut m: MountFailures<&str> = MountFailures::new();
        m.failed(a, st(10, 5), "x".into());
        m.failed(b, st(20, 5), "y".into());
        m.end_pass();
        assert!(m.failed(a, st(10, 5), "x".into()));
        assert!(m.failed(b, st(20, 5), "y".into()));
        m.end_pass();
        m.forget_if(on_a);
        assert_eq!(m.believed(&a, st(10, 5)), None);
        assert!(m.believed(&b, st(20, 5)).is_some());
        assert!(!m.failed(a, st(10, 5), "x".into()));
        m.end_pass();
        assert!(m.failed(a, st(10, 5), "x".into()));
        // A failure not believed yet keeps its count: the attach path's own release (after a disagreement) clears the
        // mount point between the two failures it believes.
        let mut m: MountFailures<&str> = MountFailures::new();
        m.failed(a, st(10, 5), "x".into());
        m.forget_if(on_a);
        m.end_pass();
        m.forget_if(on_a);
        assert!(m.failed(a, st(10, 5), "x".into()));
    }
    #[test] fn repeated_lines() {
        let mut r = Repeats::new();
        assert!(r.changed("release /mnt/maxpack/A_00000001", "busy"));
        assert!(!r.changed("release /mnt/maxpack/A_00000001", "busy"));
        assert!(r.changed("release /mnt/maxpack/B_00000002", "busy"));
        assert!(r.changed("release /mnt/maxpack/A_00000001", "gone"));
        assert!(r.changed("release /mnt/maxpack/A_00000001", "busy"));
        r.reset("release /mnt/maxpack/A_00000001");
        assert!(r.changed("release /mnt/maxpack/A_00000001", "busy"));
        assert!(!r.changed("release /mnt/maxpack/B_00000002", "busy"));
    }
    #[test] fn foreign_by_drive() {
        let imgs = ["/mnt/usb0/homebrew/a.exfat".to_string(), IMG.replace("usb0", "usb1")];   // the second's fnv1a32: 5f0697f7
        let table = t(&[("/mnt/shadowmnt/x_5f0697f7", "/dev/lvd2")]);
        assert_eq!(foreign_on_drive("/mnt/usb0", &imgs, &table), None);
        assert_eq!(foreign_on_drive("/mnt/usb1", &imgs, &table), Some((imgs[1].as_str(), "ShadowMount+")));
        assert_eq!(foreign_on_drive("/mnt/usb", &imgs, &table), None);
    }
    #[test] fn held_texts() {
        assert_eq!(held_line("PPSA01234", IMG, "ShadowMount+"), format!("PPSA01234 ({IMG}): ShadowMount+ has this \
            image mounted; MaxPack leaves another tool's mounts alone (restart the console to play it here)"));
        assert_eq!(delete_refusal("Kraken Mount"), "Kraken Mount has this image mounted; MaxPack does not touch \
            another tool's mounts: restart the console, then delete it");
        assert_eq!(eject_refusal("Copper Vale [PPSA01234].exfat", "ShadowMount+"), "Copper Vale [PPSA01234].exfat \
            is mounted by ShadowMount+; MaxPack does not release another tool's mounts: restart the console, then \
            eject the drive");
    }
    #[test] fn holder_at_delete() {
        let (ours, theirs) = (t(&[("/mnt/maxpack/CopperValePPSA01234_566e046e", "/dev/lvd4")]),
            t(&[("/mnt/krakenmount/CopperValePPSA01234_566e046e", "/dev/lvd5")]));
        // The last scan's holder stands, whatever the table says now.
        assert_eq!(holder(Some("ShadowMount+"), IMG, &[]), Some("ShadowMount+"));
        assert_eq!(holder(Some("ShadowMount+"), IMG, &theirs), Some("ShadowMount+"));
        // A mount another tool made since the scan counts too; our own never does.
        assert_eq!(holder(None, IMG, &theirs), Some("Kraken Mount"));
        assert_eq!(holder(None, IMG, &ours), None);
        assert_eq!(holder(None, "/mnt/usb0/homebrew/a.exfat", &theirs), None);
    }
    #[test] fn hold_of_an_excluded_image() {
        let theirs = t(&[("/mnt/krakenmount/CopperValePPSA01234_566e046e", "/dev/lvd5")]);
        let ours = t(&[("/mnt/maxpack/CopperValePPSA01234_566e046e", "/dev/lvd4")]);
        assert_eq!(hold(IMG, Some(&theirs)), Some(Hold::Held("Kraken Mount")));
        assert_eq!((hold(IMG, Some(&ours)), hold(IMG, Some(&[]))), (None, None));
        // Without the mount table, another tool may have it mounted.
        assert_eq!(hold(IMG, None), Some(Hold::Unknown));
    }
    #[test] fn titles_of_an_image_never_opened() {
        let mp = "/mnt/maxpack/CopperValePPSA01234_566e046e";
        let cached = t(&[(&format!("{mp}/game"), "TEST00001"), (mp, "TEST00002"), (&format!("{mp}x/game"), "TEST00003"),
            ("/mnt/usb0/homebrew/Copper Vale", "TEST00002"), (&format!("{mp}/sub"), "NPXS20001")]);
        // Its file name's [TID] and the caches built from a game folder in its mount point, sorted, once each.
        assert_eq!(image_titles(IMG, &cached), ["PPSA01234", "TEST00001", "TEST00002"]);
        assert_eq!(image_titles("/mnt/usb0/homebrew/b [TEST00003].exfat", &[]), ["TEST00003"]);
        assert!(image_titles("/mnt/usb0/homebrew/a.exfat", &cached).is_empty());
    }
    #[test] fn titles_left_to_another_tool() {
        let (held, unknown) = (vec!["PPSA01234".to_string()], vec!["TEST00002".to_string()]);
        let excluded = [(Hold::Held("ShadowMount+"), held.as_slice()), (Hold::Unknown, unknown.as_slice())];
        // Never purged or auto-removed: every excluded image's titles, held or perhaps held.
        let left = left_alone(&["TEST00001"], &excluded, &[]);
        assert_eq!(left.spare, ["PPSA01234", "TEST00002"]);
        // No overlay of ours: the held games' titles and the held excluded images', not one that may be held.
        assert_eq!(left.foreign, ["PPSA01234", "TEST00001"]);
        // A copy of ours holding the title (a game MaxPack plays, or one still being copied): its launch is ours.
        let left = left_alone(&[], &excluded, &["PPSA01234"]);
        assert_eq!(left.spare, ["PPSA01234", "TEST00002"]);
        assert!(left.foreign.is_empty());
        // A held game's title is the library's: a copy still being copied that lost it to the held image changes
        // nothing.
        assert_eq!(left_alone(&["TEST00001"], &[], &["TEST00001"]).foreign, ["TEST00001"]);
        let left = left_alone(&[], &[], &[]);
        assert!(left.spare.is_empty() && left.foreign.is_empty());
    }
    #[test] fn ufs2_profiles() {
        let p = ufs2_profile;
        assert_eq!(p("/data/homebrew/a.ffpkg", 32768), LvdProfile { sector: 4096, secondary: 0x10000, image_type: 5, flags: 0x1c, noatime: false });
        assert_eq!(p("/user/a.ffpkg", 0), LvdProfile { sector: 4096, secondary: 0x10000, image_type: 5, flags: 0x1c, noatime: false });
        assert_eq!(p("/mnt/usb0/homebrew/a.ffpkg", 65536), LvdProfile { sector: 4096, secondary: 4096, image_type: 7, flags: 0x1e, noatime: true });
        assert_eq!([p("/mnt/ext1/a.ffpkg", 0), p("/database/a.ffpkg", 0), p("/datax/a.ffpkg", 0)].map(|x| x.image_type), [7, 7, 7]);
        assert_eq!([p("/data/a.ffpkg", 512), p("/data/a.ffpkg", 3000), p("/mnt/usb0/a.ffpkg", 512)].map(|x| (x.sector, x.secondary)),
                   [(512, 0x10000), (3000, 3000), (512, 512)]);
        assert_eq!(profile(ImageFs::Exfat, "/data/a.exfat", 0), exfat_profile("/data/a.exfat", 0));
        assert_eq!(profile(ImageFs::Ufs2, "/data/a.ffpkg", 0), p("/data/a.ffpkg", 0));
        assert!(!exfat_profile("/mnt/usb0/a.exfat", 0).noatime);
    }
    #[test] fn nmount_options() {
        assert_eq!(fs_options(ImageFs::Ufs2), &[("fstype", Some("ufs")), ("budgetid", Some("game")), ("async", None), ("noatime", None), ("automounted", None)]);
        assert_eq!(fs_options(ImageFs::Exfat), &[("fstype", Some("exfatfs")), ("budgetid", Some("game")), ("large", Some("yes")),
            ("timezone", Some("static")), ("async", None), ("noatime", None), ("ignoreacl", None), ("automounted", None)]);
    }
    #[test] fn foreign_ffpkg_mount() {
        let img = "/mnt/usb0/homebrew/Copper Vale [PPSA01234].ffpkg";
        let theirs = format!("/mnt/shadowmnt/CopperValePPSA01234_{:08x}", fnv1a32(img.as_bytes()));
        assert_eq!(foreign_mount(img, &[(theirs.clone(), "/dev/lvd2".into())]), Some("ShadowMount+"));
        assert_eq!(foreign_mount(&img.replace(".ffpkg", ".exfat"), &[(theirs, "/dev/lvd2".into())]), None);
    }
    #[test] fn foreign_ffpfsc_mount() {
        let img = "/data/homebrew/Copper Vale [PPSA01234].ffpfsc";
        let theirs = format!("/mnt/shadowmnt/pfsc/CopperValePPSA01234_{:08x}", fnv1a32(img.as_bytes()));
        assert_eq!(foreign_mount(img, &[(theirs, "/dev/lvd3".into())]), Some("ShadowMount+"));
        // Our own container's mount is never another tool's.
        assert_eq!(foreign_mount(img, &[(crate::images::outer_mount_point(img), "/dev/lvd3".into())]), None);
    }
    #[test] fn pfs_profiles() {
        assert_eq!(pfs_profile("/data/homebrew/a.ffpfs", 32768), LvdProfile { sector: 4096, secondary: 0x10000, image_type: 5, flags: 0x1c, noatime: false });
        assert_eq!(pfs_profile("/mnt/usb0/homebrew/a.ffpfs", 65536), LvdProfile { sector: 4096, secondary: 4096, image_type: 5, flags: 0x1c, noatime: false });
        assert_eq!([pfs_profile("/data/a.ffpfs", 512), pfs_profile("/mnt/usb0/a.ffpfs", 512)].map(|p| (p.sector, p.secondary)), [(512, 0x10000), (512, 512)]);
        assert_eq!(pfsc_outer_profile(), LvdProfile { sector: 4096, secondary: 4096, image_type: 9, flags: 0x1c, noatime: false });
        let inner = "/mnt/maxpack/pfsc/CopperValePPSA01234_0badf00d/PPSA01234.ffpfs";
        assert_eq!(pfsc_inner_profile(ImageFs::Pfs, inner, 65536), LvdProfile { sector: 4096, secondary: 4096, image_type: 8, flags: 0x1c, noatime: false });
        assert_eq!(pfsc_inner_profile(ImageFs::Exfat, inner, 65536), exfat_profile(inner, 65536));   // type 0, 512, 0x10000
        assert_eq!(pfsc_inner_profile(ImageFs::Ufs2, inner, 65536), ufs2_profile(inner, 65536));     // type 7, 0x1e, noatime
        assert_eq!(profile(ImageFs::Pfsc, "/data/a.ffpfsc", 0), pfsc_outer_profile());
        // The rest of the .ffpfs rules: type 5 everywhere, the backing block size below 4096, a unit it does not divide.
        assert_eq!([pfs_profile("/user/a.ffpfs", 0), pfs_profile("/mnt/ext1/a.ffpfs", 0), pfs_profile("/datax/a.ffpfs", 0)]
            .map(|p| (p.image_type, p.secondary)), [(5, 0x10000), (5, 4096), (5, 4096)]);
        assert_eq!([pfs_profile("/data/a.ffpfs", 3000), pfs_profile("/data/a.ffpfs", 4096)].map(|p| (p.sector, p.secondary)), [(3000, 3000), (4096, 0x10000)]);
        assert_eq!(profile(ImageFs::Pfs, "/data/a.ffpfs", 512), pfs_profile("/data/a.ffpfs", 512));
        assert_eq!(pfsc_outer_profile().sector, PFS_SECTOR);
        assert_eq!((pfsc_outer_profile().image_type, pfsc_inner_profile(ImageFs::Pfs, inner, 0).image_type), (LVD_TYPE_PFSC_OUTER, LVD_TYPE_PFSC_INNER));
    }
    #[test] fn pfs_nmount_options() {
        let z = "0".repeat(64);
        assert_eq!(fs_options(ImageFs::Pfs), &[("fstype", Some("pfs")), ("sigverify", Some("0")), ("mkeymode", Some("AC")),
            ("budgetid", Some("game")), ("playgo", Some("0")), ("disc", Some("0")), ("ekpfs", Some(z.as_str())),
            ("async", None), ("noatime", None), ("automounted", None)]);
        assert_eq!(fs_options(ImageFs::Pfsc), fs_options(ImageFs::Pfs));
    }
    #[test] fn pfsc_release_order() {   // release_list over inner mounts; the containers follow from orphan_containers
        use crate::images::outer_mount_point;
        let img = "/data/homebrew/Copper Vale [PPSA01234].ffpfsc";
        let outers = vec![(outer_mount_point(img), img.to_string())];
        assert_eq!(orphan_containers(&outers, &[(mount_point(img), img.to_string())]), Vec::<String>::new());
        assert_eq!(orphan_containers(&outers, &[]), vec![outer_mount_point(img)]);
        // Another image's inner mount, or an inner record of this image at another mount point, does not hold it.
        let other = "/mnt/usb0/homebrew/b.ffpfsc";
        assert_eq!(orphan_containers(&outers, &[(mount_point(other), other.to_string())]), vec![outer_mount_point(img)]);
        assert_eq!(orphan_containers(&outers, &[(mount_point(other), img.to_string())]), vec![outer_mount_point(img)]);
        // Sorted, once each.
        let both = vec![(outer_mount_point(other), other.to_string()), (outer_mount_point(img), img.to_string()),
            (outer_mount_point(img), img.to_string())];
        let mut want = vec![outer_mount_point(img), outer_mount_point(other)];
        want.sort();
        assert_eq!(orphan_containers(&both, &[]), want);
        assert_eq!(STATE_DIR_PFSC, format!("{STATE_DIR}/pfsc"));
    }
    #[test] fn record_dirs() {
        use crate::images::outer_mount_point;
        let img = "/data/homebrew/Copper Vale [PPSA01234].ffpfsc";
        assert_eq!(record_dir(&mount_point(img)), Some(STATE_DIR));
        assert_eq!(record_dir(&outer_mount_point(img)), Some(STATE_DIR_PFSC));
        // Only the mount points themselves: not the bases, not what lies inside one, not another tool's.
        for p in [MOUNT_BASE, "/mnt/maxpack/pfsc", "/mnt/maxpack/pfsc/", &format!("{}/x", mount_point(img)),
                  &format!("{}/x", outer_mount_point(img)), "/mnt/shadowmnt/pfsc/x_00000001", "/mnt/maxpackx/a", ""] {
            assert_eq!(record_dir(p), None, "{p}");
        }
    }
    #[test] fn container_of_an_inner_mount() {
        use crate::images::outer_mount_point;
        let img = "/mnt/usb0/homebrew/Copper Vale [PPSA01234].ffpfsc";
        assert_eq!(container_of(&mount_point(img), img), Some(outer_mount_point(img)));
        assert_eq!(container_of(&mount_point(img), &img.replace(".ffpfsc", ".FFPFSC")), Some(outer_mount_point(&img.replace(".ffpfsc", ".FFPFSC"))));
        // Other kinds have no container; a container has none either.
        for other in [IMG, "/mnt/usb0/a.ffpkg", "/mnt/usb0/a.ffpfs"] { assert_eq!(container_of(&mount_point(other), other), None, "{other}"); }
        assert_eq!(container_of(&outer_mount_point(img), img), None);
        assert_eq!(container_of("/mnt/usb0", img), None);
    }
    #[test] fn when_a_container_goes() {
        use crate::images::outer_mount_point;
        let img = "/mnt/usb0/homebrew/Copper Vale [PPSA01234].ffpfsc";
        let none = HashSet::new();
        assert_eq!(container_release(img, &Live::Absent, &none), ContainerRelease::Release(outer_mount_point(img)));
        // Anything still at the inner mount point, live or dead, with or without its record: the container stays.
        for live in [Live::Mounted("/dev/lvd4".into()), Live::Mounted("/dev/md1".into()), Live::Dead] {
            assert_eq!(container_release(img, &live, &none), ContainerRelease::InnerMounted, "{live:?}");
        }
        // A kept image's container stays, whatever is at its inner mount point.
        let keep: HashSet<String> = [mount_point(img)].into();
        assert_eq!(container_release(img, &Live::Absent, &keep), ContainerRelease::Kept);
        assert_eq!(container_release(img, &Live::Dead, &keep), ContainerRelease::Kept);
        // Another image kept does not keep it.
        let other: HashSet<String> = [mount_point("/mnt/usb0/b.ffpfsc")].into();
        assert_eq!(container_release(img, &Live::Absent, &other), ContainerRelease::Release(outer_mount_point(img)));
    }
    #[test] fn the_file_in_a_container() {
        let f = |n: &str, file: bool| (n.to_string(), file);
        assert_eq!(container_file(&[f("PPSA01234.ffpfs", true)]), Ok("PPSA01234.ffpfs".to_string()));
        assert_eq!(container_file::<String>(&[]), Err("the container holds 0 files".to_string()));
        assert_eq!(container_file(&[f("a", true), f("b", true)]), Err("the container holds 2 files".to_string()));
        assert_eq!(container_file(&[f("a", true), f("d", false)]), Err("the container holds 2 files".to_string()));
        // A lone folder (or link) is no file.
        assert_eq!(container_file(&[f("d", false)]), Err("the container holds 0 files".to_string()));
    }
    #[test] fn mounted_lines() {
        use crate::images::outer_mount_point;
        let img = "/data/homebrew/Copper Vale [PPSA01234].ffpfsc";
        let (omp, mp) = (outer_mount_point(img), mount_point(img));
        assert_eq!(mounted_line(img, "/dev/lvd3", &omp, ImageFs::Pfsc, MountLayer::Container, &pfsc_outer_profile()),
            format!("{img}: mounted /dev/lvd3 on {omp} (pfs container, read-only, lvd type 9 sector 4096 unit 0x1000)"));
        let inner = format!("{omp}/PPSA01234.ffpfs");
        assert_eq!(mounted_line(img, "/dev/lvd4", &mp, ImageFs::Pfs, MountLayer::Inside, &pfsc_inner_profile(ImageFs::Pfs, &inner, 0)),
            format!("{img}: mounted /dev/lvd4 on {mp} (pfs inside the container, read-only, lvd type 8 sector 4096 unit 0x1000)"));
        assert_eq!(mounted_line(img, "/dev/lvd4", &mp, ImageFs::Exfat, MountLayer::Inside, &pfsc_inner_profile(ImageFs::Exfat, &inner, 0)),
            format!("{img}: mounted /dev/lvd4 on {mp} (exfatfs inside the container, read-only, lvd type 0 sector 512 unit 0x10000)"));
        // Every other image: BASE's line.
        let mp = mount_point(IMG);
        assert_eq!(mounted_line(IMG, "/dev/lvd2", &mp, ImageFs::Exfat, MountLayer::Image, &exfat_profile(IMG, 0)),
            format!("{IMG}: mounted /dev/lvd2 on {mp} (exfatfs, read-only, lvd type 0 sector 512 unit 0x10000)"));
        assert_eq!(mounted_line("/data/a.ffpfs", "/dev/lvd2", "/mnt/maxpack/a_1", ImageFs::Pfs, MountLayer::Image, &pfs_profile("/data/a.ffpfs", 0)),
            "/data/a.ffpfs: mounted /dev/lvd2 on /mnt/maxpack/a_1 (pfs, read-only, lvd type 5 sector 4096 unit 0x10000)");
    }
}
