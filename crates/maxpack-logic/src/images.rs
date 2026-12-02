use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// Where MaxPack mounts the images it plays; never a scan root or a source (roots.rs).
pub const MOUNT_BASE: &str = "/mnt/maxpack";
/// Where MaxPack mounts the container of an `.ffpfsc` (the image inside it goes on its `mount_point`), inside
/// MOUNT_BASE; never a mount point of `mount_of`.
pub const PFSC_BASE: &str = "/mnt/maxpack/pfsc";
/// The longest stem kept in a mount name: with the base and the hash the mount point stays under
/// the 88 bytes of a statfs `f_mntonname`.
pub const STEM_MAX: usize = 27;
/// The most bytes read from a `param.json` inside an image.
pub const MAX_PARAM_BYTES: u64 = 4 << 20;
/// The largest FAT (bytes) MaxPack lets the engine load for an image.
pub const MAX_FAT_BYTES: u64 = 256 << 20;

/// The file is an exFAT image by its name (`.exfat`, any case); not a receive in progress.
pub fn is_exfat_name(file_name: &str) -> bool {
    smp_image_kind(file_name) == Some("exfat")
}

/// The filesystem of an image MaxPack plays, decided by the file's extension as ShadowMountPlus does
/// (`sm_mount_defs.h`): `.exfat` is exFAT, `.ffpkg` is UFS2, `.ffpfs` is PFS and `.ffpfsc` a PFS container holding
/// one image (`pfsc_inside`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageFs {
    Exfat,
    Ufs2,
    Pfs,
    Pfsc,
}

impl ImageFs {
    /// The kind of a file name (any case); None for every other name.
    pub fn of_name(file_name: &str) -> Option<ImageFs> {
        match smp_image_kind(file_name)? {
            "exfat" => Some(ImageFs::Exfat),
            "ffpkg" => Some(ImageFs::Ufs2),
            "ffpfs" => Some(ImageFs::Pfs),
            "ffpfsc" => Some(ImageFs::Pfsc),
            _ => None,
        }
    }

    /// The kind an image is read as: that of its name, or of the name it will take when it is a file being received
    /// (`<name>.maxpack-recv`, crate::receive::PARTIAL_SUFFIX), whose arrival check reads it before the rename.
    pub fn of_read_name(file_name: &str) -> Option<ImageFs> {
        ImageFs::of_name(file_name.strip_suffix(crate::receive::PARTIAL_SUFFIX).unwrap_or(file_name))
    }

    /// The extension, as `smp_image_kind` names the kind.
    pub fn ext(self) -> &'static str {
        match self {
            ImageFs::Exfat => "exfat",
            ImageFs::Ufs2 => "ffpkg",
            ImageFs::Pfs => "ffpfs",
            ImageFs::Pfsc => "ffpfsc",
        }
    }

    /// What the engine's `mp_source_kind_name` says of such an image.
    pub fn engine_kind(self) -> &'static str {
        match self {
            ImageFs::Exfat => "exfat",
            ImageFs::Ufs2 => "ufs2",
            ImageFs::Pfs => "pfs",
            ImageFs::Pfsc => "pfsc",
        }
    }

    /// The `fstype` the image is mounted with (an `.ffpfsc`'s container is a PFS too).
    pub fn fstype(self) -> &'static str {
        match self {
            ImageFs::Exfat => "exfatfs",
            ImageFs::Ufs2 => "ufs",
            ImageFs::Pfs | ImageFs::Pfsc => "pfs",
        }
    }

    /// The refusal code of a file that is not an image of this kind.
    pub fn not_code(self) -> &'static str {
        match self {
            ImageFs::Exfat => "not_exfat",
            ImageFs::Ufs2 => "not_ufs2",
            ImageFs::Pfs => "not_pfs",
            ImageFs::Pfsc => "not_pfsc",
        }
    }
}

/// The file is an image MaxPack plays by its name (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`, any case).
pub fn is_played_image_name(file_name: &str) -> bool {
    ImageFs::of_name(file_name).is_some()
}

/// Where FreeBSD's `SBLOCK_UFS2` puts the superblock: what `newfs`, `makefs` and `mkufs2.sh` write.
pub const UFS2_SBLOCK: u64 = 65536;
/// The bytes of the superblock read for `ufs2_check`: through `fs_magic`.
pub const UFS2_SB_BYTES: usize = 1376;

/// Checks the superblock read at `UFS2_SBLOCK` before the engine opens an `.ffpkg`: UFS2's `fs_magic`, a
/// `fs_sblockloc` that says it is there, and a block size a UFS2 image uses. Returns `fs_bsize`.
pub fn ufs2_check(sb: &[u8]) -> Result<u32, String> {
    if sb.len() < UFS2_SB_BYTES {
        return Err("not a UFS2 image (shorter than its superblock)".to_string());
    }
    let magic = u32::from_le_bytes([sb[1372], sb[1373], sb[1374], sb[1375]]);
    match magic {
        0x1954_0119 => {}
        0x0001_1954 => return Err("a UFS1 image: MaxPack plays UFS2 only".to_string()),
        _ => return Err("not a UFS2 image".to_string()),
    }
    let loc = i64::from_le_bytes(sb[1000..1008].try_into().expect("8 bytes"));
    if loc != UFS2_SBLOCK as i64 {
        return Err(format!("not a UFS2 image (its superblock says it is at {loc})"));
    }
    let bsize = u32::from_le_bytes([sb[48], sb[49], sb[50], sb[51]]);
    if !bsize.is_power_of_two() || !(4096..=65536).contains(&bsize) {
        return Err(format!("its block size {bsize} is not one a UFS2 image uses"));
    }
    Ok(bsize)
}

/// The package magics the engine tests at offset 0 before any UFS2 superblock (`mp_image_probe`: "FIH", "CNT",
/// "LIH").
pub const PKG_MAGICS: [&[u8; 4]; 3] = [b"FIH", b"CNT", b"LIH"];

/// Refuses an `.ffpkg` that starts as a PS5/PS4 package, so the engine never opens (and decrypts) a crafted file whose
/// UFS2 superblock at 64 KiB would pass `ufs2_check`. `head` is the first bytes of the file.
pub fn ufs2_head_check(head: &[u8]) -> Result<(), String> {
    if head.len() >= 4 && PKG_MAGICS.iter().any(|m| head[..4] == m[..]) {
        return Err("not a UFS2 image (it starts as a package)".to_string());
    }
    Ok(())
}

/// The bytes of a PFS image's header read for `pfs_check`: through its block size.
pub const PFS_HEAD_BYTES: usize = 0x28;
/// The magic of a PFS image's header (u64 at 8).
pub const PFS_MAGIC: u64 = 20_130_315;

/// Checks the first PFS_HEAD_BYTES of an `.ffpfs` or `.ffpfsc` before the engine opens it: version 1 or 2 (u64 at 0),
/// the PFS magic (u64 at 8), a mode (u16 at 0x1C) neither signed (0x1) nor encrypted (0x4), and a block size (u32 at
/// 0x20) a PFS image uses. A package, an exFAT or a UFS2 image fails the version or the magic. Returns the block size.
pub fn pfs_check(head: &[u8]) -> Result<u32, String> {
    if head.len() < PFS_HEAD_BYTES {
        return Err("not a PFS image (shorter than its header)".to_string());
    }
    let version = u64::from_le_bytes(head[0..8].try_into().expect("8 bytes"));
    let magic = u64::from_le_bytes(head[8..16].try_into().expect("8 bytes"));
    if !matches!(version, 1 | 2) || magic != PFS_MAGIC {
        return Err("not a PFS image".to_string());
    }
    let mode = u16::from_le_bytes([head[0x1C], head[0x1D]]);
    if mode & 0x5 != 0 {
        return Err("a signed or encrypted PFS image: MaxPack plays unsigned ones".to_string());
    }
    let bsize = u32::from_le_bytes([head[0x20], head[0x21], head[0x22], head[0x23]]);
    if !bsize.is_power_of_two() || !(4096..=1 << 20).contains(&bsize) {
        return Err(format!("its block size {bsize} is not one a PFS image uses"));
    }
    Ok(bsize)
}

/// Whether the engine reads the file as the kind its extension names (`mp_source_kind_name`); else the refusal text.
pub fn kind_matches(fs: ImageFs, engine_kind: &str) -> Result<(), String> {
    if engine_kind == fs.engine_kind() {
        return Ok(());
    }
    Err(match fs {
        ImageFs::Exfat => format!("not an exFAT image (the engine reads it as {engine_kind})"),
        ImageFs::Ufs2 => format!("not a UFS2 image (the engine reads it as {engine_kind})"),
        ImageFs::Pfs => format!("not a PFS image (the engine reads it as {engine_kind})"),
        ImageFs::Pfsc => format!("not a container MaxPack plays (the engine reads it as {engine_kind})"),
    })
}

/// The image inside an `.ffpfsc` the engine reads as a container (`kind_matches` first): `levels` is its
/// `mp_source_levels` (1 or more for a container) and `inner_kind` its `mp_source_inner_name`. MaxPack plays one level,
/// holding an exFAT, UFS2 or PFS image; else the refusal text.
pub fn pfsc_inside(levels: i32, inner_kind: &str) -> Result<ImageFs, String> {
    if levels > 1 {
        return Err("a container inside a container: MaxPack plays one level".to_string());
    }
    [ImageFs::Exfat, ImageFs::Ufs2, ImageFs::Pfs]
        .into_iter()
        .find(|fs| fs.engine_kind() == inner_kind)
        .ok_or_else(|| format!("the file inside is not an image MaxPack plays ({inner_kind})"))
}

/// 32-bit FNV-1a, the hash ShadowMountPlus (`sm_fnv1a32`) and Kraken Mount put in a mount name.
pub fn fnv1a32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// The mount name of an image: its file name without the extension, cut to ASCII letters, digits,
/// `-` and `_` (at most STEM_MAX of them), then `_` and the hash of the whole image path.
pub fn mount_name(image: &str) -> String {
    let file = image.rsplit('/').next().unwrap_or(image);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let kept: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(STEM_MAX).collect();
    format!("{kept}_{:08x}", fnv1a32(image.as_bytes()))
}

/// The folder an image is mounted on.
pub fn mount_point(image: &str) -> String {
    format!("{MOUNT_BASE}/{}", mount_name(image))
}

/// The folder an `.ffpfsc`'s container is mounted on (its inner image goes on `mount_point`).
pub fn outer_mount_point(image: &str) -> String {
    format!("{PFSC_BASE}/{}", mount_name(image))
}

/// The `<base>/<name>` that `path` is or lies inside; None for the base itself and any other path.
fn child_of(base: &str, path: &str) -> Option<String> {
    let rest = path.strip_prefix(base)?.strip_prefix('/')?;
    let name = rest.split('/').next().filter(|n| !n.is_empty())?;
    Some(format!("{base}/{name}"))
}

/// The `MOUNT_BASE/<name>` that `path` is or lies inside; None for the base itself, for PFSC_BASE and what lies in it
/// (the containers, `outer_of`), and for any other path.
pub fn mount_of(path: &str) -> Option<String> {
    child_of(MOUNT_BASE, path).filter(|mp| mp != PFSC_BASE)
}

/// The `PFSC_BASE/<name>` (a container's mount point) that `path` is or lies inside; None for the base itself and any
/// other path.
pub fn outer_of(path: &str) -> Option<String> {
    child_of(PFSC_BASE, path)
}

/// Checks an image's first sector before the engine opens it: the exFAT signature at byte 3, and
/// a FAT small enough to load. Returns the ClusterCount (u32 LE at byte 92).
pub fn boot_check(sector0: &[u8]) -> Result<u32, String> {
    if sector0.len() < 512 || &sector0[3..11] != b"EXFAT   " {
        return Err("not an exFAT image".to_string());
    }
    let count = u32::from_le_bytes([sector0[92], sector0[93], sector0[94], sector0[95]]);
    if (u64::from(count) + 2) * 4 > MAX_FAT_BYTES {
        return Err(format!("its FAT is too large to read: {count} clusters"));
    }
    Ok(count)
}

/// The game folder of an image, from its file list (paths relative to the image root): "" when the
/// root holds `eboot.bin` and `sce_sys/param.json`, else the first folder directly in the root
/// (sorted, not starting with `.`) that holds both. Names are compared exactly.
pub fn game_of(files: &[String]) -> Option<String> {
    let has = |dir: &str| {
        let p = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let (e, j) = (format!("{p}eboot.bin"), format!("{p}sce_sys/param.json"));
        files.iter().any(|f| *f == e) && files.iter().any(|f| *f == j)
    };
    if has("") {
        return Some(String::new());
    }
    let mut dirs: Vec<&str> = files.iter().filter_map(|f| f.split_once('/').map(|(d, _)| d)).filter(|d| !d.is_empty() && !d.starts_with('.')).collect();
    dirs.sort_unstable();
    dirs.dedup();
    dirs.into_iter().find(|d| has(d)).map(str::to_string)
}

/// The file at the root of an `.exfat` MaxPack made that lists the SHA-256 of each file stored in it and of each
/// original of the dump (the engine's MP_EXFAT_SUMS). Another tool's image has none.
pub const SUMS_FILE: &str = "maxpack.sums";

/// The image root holds exactly SUMS_FILE (from its file list, as `game_of` takes it): the engine's quick and full
/// verify can check it then (Ruling R14).
pub fn has_sums(files: &[String]) -> bool {
    files.iter().any(|f| f == SUMS_FILE)
}

/// The path of a game's `param.json` inside the image.
pub fn param_path(game: &str) -> String {
    if game.is_empty() {
        "sce_sys/param.json".to_string()
    } else {
        format!("{game}/sce_sys/param.json")
    }
}

/// How the game folder's files are packed: `ampr_zstd.index` is "zstd", `ampr_assets.index` "lz4",
/// otherwise "plain". Only the game folder is looked at.
pub fn packing_of(files: &[String], game: &str) -> &'static str {
    let at = |n: &str| {
        let p = if game.is_empty() { n.to_string() } else { format!("{game}/{n}") };
        files.iter().any(|f| *f == p)
    };
    if at("ampr_zstd.index") {
        "zstd"
    } else if at("ampr_assets.index") {
        "lz4"
    } else {
        "plain"
    }
}

/// The engine's reason without its leading `"<image>: "`, since the scan names the image already; `msg` itself
/// when it does not start so, or when nothing would be left.
pub fn without_path<'a>(msg: &'a str, image: &str) -> &'a str {
    msg.strip_prefix(image).filter(|_| !image.is_empty()).and_then(|r| r.strip_prefix(": ")).filter(|r| !r.is_empty()).unwrap_or(msg)
}

/// What a probe of an image gave, as `ProbeMemo` takes and keeps it; `(code, why)` for a refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probed<T> {
    /// The game in the image.
    Game(T),
    /// Refused by a check of what was read whole (the boot sector, the engine's kind, its file list, the size of
    /// the param.json): believed at once.
    Refused(&'static str, String),
    /// Refused by the engine's open or read, which a read error looks the same as (a USB drive reset or pulled
    /// meanwhile, the engine out of memory). From `ProbeMemo::put`: not believed yet, tried again next pass.
    Engine(&'static str, String),
}

/// The scan's probes of images, pass by pass: a result or a refusal per path, kept while its size and mtime stay.
/// An engine refusal is believed only when the next pass gives the same one for the same size and mtime, as a
/// .p5z's `Damaged` (p5z::refusal); an I/O error is never given to it. A path a pass did not look up is forgotten
/// at the end of that pass, so an image whose drive was unplugged is probed again when it is back.
pub struct ProbeMemo<P, T> {
    kept: HashMap<P, (u64, i64, Probed<T>)>,
    /// The engine refusals not believed yet, of this pass and of the last one: (size, mtime, code, why).
    pending: HashMap<P, (u64, i64, &'static str, String)>,
    last: HashMap<P, (u64, i64, &'static str, String)>,
    /// The paths looked up this pass.
    seen: HashSet<P>,
}

impl<P: Eq + Hash + Clone, T: Clone> ProbeMemo<P, T> {
    pub fn new() -> Self {
        ProbeMemo { kept: HashMap::new(), pending: HashMap::new(), last: HashMap::new(), seen: HashSet::new() }
    }

    /// The kept probe of `path` while its size and mtime stay (never `Engine`); None when it must be probed, and
    /// `put` then takes the result. Either way the path counts as looked up this pass.
    pub fn get(&mut self, path: &P, size: u64, mtime: i64) -> Option<Probed<T>> {
        self.seen.insert(path.clone());
        match self.kept.get(path) {
            Some((s, m, p)) if *s == size && *m == mtime => Some(p.clone()),
            Some(_) => {
                self.kept.remove(path);
                None
            }
            None => None,
        }
    }

    /// Takes a new probe of `path` and says what the scan makes of it. `Game` and `Refused` come back as they are,
    /// and are kept. An `Engine` refusal comes back `Refused`, and is kept, when the last pass gave the same one for
    /// the same size and mtime; otherwise it comes back `Engine`: not believed yet, tried again next pass.
    pub fn put(&mut self, path: P, size: u64, mtime: i64, probed: Probed<T>) -> Probed<T> {
        self.seen.insert(path.clone());
        let settled = match probed {
            Probed::Engine(code, why) => {
                let again = self.last.get(&path).is_some_and(|(s, m, c, w)| *s == size && *m == mtime && *c == code && *w == why);
                if !again {
                    self.kept.remove(&path);
                    self.pending.insert(path, (size, mtime, code, why.clone()));
                    return Probed::Engine(code, why);
                }
                Probed::Refused(code, why)
            }
            p => p,
        };
        self.kept.insert(path, (size, mtime, settled.clone()));
        settled
    }

    /// Ends a scan pass: the paths it did not look up are forgotten, and so are the last pass's engine refusals; this
    /// pass's are believed if the next pass gives them again.
    pub fn end_pass(&mut self) {
        let seen = std::mem::take(&mut self.seen);
        self.kept.retain(|p, _| seen.contains(p));
        self.last = std::mem::take(&mut self.pending);
    }
}

/// ShadowMountPlus image kind by file extension (case-insensitive). MaxPack mounts and plays all four (ImageFs).
pub fn smp_image_kind(file_name: &str) -> Option<&'static str> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    match ext.to_ascii_lowercase().as_str() {
        "ffpkg" => Some("ffpkg"),
        "exfat" => Some("exfat"),
        "ffpfs" => Some("ffpfs"),
        "ffpfsc" => Some("ffpfsc"),
        _ => None,
    }
}

/// The title id written between brackets in an image's file name (`Juego [PPSA01234].ffpkg`): the
/// first `[...]` that holds a game title id. None when there is none.
pub fn bracket_title_id(file_name: &str) -> Option<&str> {
    file_name.split('[').skip(1).filter_map(|r| r.split_once(']').map(|(id, _)| id)).find(|id| is_title_id(id))
}

/// The image file `file_name` names game title `tid` in any of its `[...]`: ShadowMountPlus may
/// serve that title from it, so auto-remove leaves the title alone.
pub fn image_has_title(file_name: &str, tid: &str) -> bool {
    is_title_id(tid) && file_name.split('[').skip(1).filter_map(|r| r.split_once(']')).any(|(id, _)| id == tid)
}

/// Whether the images a pass met keep title `tid` from auto-remove: one of `listed` (file name, title id) names it in
/// any `[...]` of its file name (ShadowMountPlus may serve it from there), or has it as its title id (an `.exfat`'s
/// param.json's once read, else its file name's: one whose mount failed keeps its tile), or it is in `excluded`, the
/// titles MaxPack may know the excluded `.exfat` files by (image_mount::image_titles): an excluded image's tile stays.
pub fn images_keep_title(tid: &str, listed: &[(&str, Option<&str>)], excluded: &[String]) -> bool {
    is_title_id(tid)
        && (listed.iter().any(|(name, title)| *title == Some(tid) || image_has_title(name, tid))
            || excluded.iter().any(|t| t == tid))
}

/// A game title id: 4 capitals and 5 digits, not a system app (NPXS); the payload's scan::valid_tid.
pub(crate) fn is_title_id(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 9 && b[..4].iter().all(u8::is_ascii_uppercase) && b[4..].iter().all(u8::is_ascii_digit)
        && !t.starts_with("NPXS")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_carries_its_bracketed_title() {
        assert!(image_has_title("Juego [PPSA01234].exfat", "PPSA01234"));
        // Any bracket counts, not only the first title id.
        assert!(image_has_title("[PPSA00001] Juego [PPSA01234].ffpkg", "PPSA01234"));
        assert!(!image_has_title("Juego [PPSA01234].exfat", "PPSA01235"));
        assert!(!image_has_title("Juego.exfat", "PPSA01234"));
        assert!(!image_has_title("Juego [ppsa01234].exfat", "PPSA01234"));
        assert!(!image_has_title("Juego [].exfat", ""));
    }

    #[test]
    fn images_that_keep_a_title_from_auto_remove() {
        let keeps = |tid, listed: &[(&str, Option<&str>)], excluded: &[&str]| {
            let excluded: Vec<String> = excluded.iter().map(|t| t.to_string()).collect();
            images_keep_title(tid, listed, &excluded)
        };
        // A listed .exfat whose param.json was read (its mount failed): its title, with no [TID] in its name.
        assert!(keeps("PPSA01234", &[("Copper Vale.exfat", Some("PPSA01234"))], &[]));
        assert!(!keeps("TEST00001", &[("Copper Vale.exfat", Some("PPSA01234"))], &[]));
        // Any [TID] of any image's name, as before (ShadowMountPlus may serve it from there).
        assert!(keeps("TEST00002", &[("[TEST00001] x [TEST00002].ffpkg", Some("TEST00001"))], &[]));
        assert!(keeps("PPSA01234", &[("x [PPSA01234].exfat", None)], &[]));
        // One whose title is not known keeps nothing.
        assert!(!keeps("PPSA01234", &[("Copper Vale.exfat", None)], &[]));
        // An excluded .exfat: the titles MaxPack may know it by.
        assert!(keeps("TEST00003", &[], &["TEST00001", "TEST00003"]));
        assert!(!keeps("TEST00002", &[], &["TEST00001", "TEST00003"]));
        // Never a system app or a bad id.
        assert!(!keeps("NPXS20001", &[("a.exfat", Some("NPXS20001"))], &["NPXS20001"]));
        assert!(!keeps("", &[("a.exfat", Some(""))], &[""]));
        assert!(!keeps("PPSA01234", &[], &[]));
    }

    #[test]
    fn bracket_title_id_from_name() {
        assert_eq!(bracket_title_id("Copper Vale [PPSA01234].ffpkg"), Some("PPSA01234"));
        assert_eq!(bracket_title_id("[CUSA00001][v1.00] x.exfat"), Some("CUSA00001"));
        assert_eq!(bracket_title_id("x [v1.00] [PPSA01234].ffpfs"), Some("PPSA01234"));
        for name in [
            "PPSA01234.exfat", "[ppsa01234].exfat", "[NPXS20001].exfat", "[PPSA0123].exfat",
            "[PPSA012345].exfat", "[PPSA01234.exfat", "x.ffpfsc", "[ PPSA01234 ].exfat",
        ] {
            assert_eq!(bracket_title_id(name), None, "{name}");
        }
    }

    #[test]
    fn smp_image_kind_by_extension() {
        assert_eq!(smp_image_kind("Juego.FFPKG"), Some("ffpkg"));
        assert_eq!(smp_image_kind("x.exfat"), Some("exfat"));
        assert_eq!(smp_image_kind("x.ffpfs"), Some("ffpfs"));
        assert_eq!(smp_image_kind("x.ffpfsc"), Some("ffpfsc"));
        assert_eq!(smp_image_kind("a.b.exfat"), Some("exfat"));
        assert_eq!(smp_image_kind("x.pkg"), None);
        assert_eq!(smp_image_kind("x.p5z"), None);
        assert_eq!(smp_image_kind("ffpkg"), None);
        assert_eq!(smp_image_kind(".ffpkg.txt"), None);
    }

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn sums_at_the_root() {
        assert!(has_sums(&v(&["eboot.bin", "maxpack.sums", "sce_sys/param.json"])));
        for files in [v(&["A/maxpack.sums", "A/eboot.bin"]), v(&["MAXPACK.SUMS"]), v(&["maxpack.sums.bak"]), v(&[])] { assert!(!has_sums(&files), "{files:?}"); }
    }

    #[test]
    fn exfat_names() {
        for n in ["Copper Vale [PPSA01234].exfat", "A.EXFAT", "a.b.exfat"] { assert!(is_exfat_name(n), "{n}"); }
        for n in [".exfat", "exfat", "x.ffpkg", "x.p5z", "x.exfat.maxpack-recv", "x.exfat.part"] { assert!(!is_exfat_name(n), "{n}"); }
    }

    #[test]
    fn mount_names() {
        assert_eq!((fnv1a32(b""), fnv1a32(b"a")), (0x811c9dc5, 0xe40c292c));
        assert_eq!(mount_point("/data/homebrew/Copper Vale [PPSA01234].exfat"), "/mnt/maxpack/CopperValePPSA01234_7eb01562");
        assert_eq!(mount_name("/mnt/usb0/homebrew/The Copper Vale Collection - Definitive Edition.exfat"), "TheCopperValeCollection-Def_86c35a0d");
        assert_eq!(mount_name("/data/homebrew/\u{65e5}\u{672c}.exfat"), "_9eb98c23");
        assert_eq!(mount_name("/mnt/usb0/A.EXFAT"), "A_a0bcfac8");
        assert_eq!(mount_name("/mnt/usb0/homebrew/Copper Vale [PPSA01234].exfat"), "CopperValePPSA01234_566e046e");
        assert_eq!(mount_name("/mnt/usb1/homebrew/Copper Vale [PPSA01234].exfat"), "CopperValePPSA01234_5f0697f7");
        // statfs f_mntonname is 88 bytes with its NUL
        assert!(mount_point(&format!("/mnt/usb0/{}.exfat", "x".repeat(300))).len() < 88);
    }

    #[test]
    fn mount_of_paths() {
        let mp = "/mnt/maxpack/CopperValePPSA01234_7eb01562";
        assert_eq!(mount_of(&format!("{mp}/sce_sys/param.json")).as_deref(), Some(mp));
        assert_eq!(mount_of(mp).as_deref(), Some(mp));
        for p in ["/mnt/maxpack", "/mnt/maxpack/", "/mnt/maxpackx/a", "/data/homebrew/a", "mnt/maxpack/a"] { assert_eq!(mount_of(p), None, "{p}"); }
    }

    #[test]
    fn boot_sector() {
        let s = |sig: &[u8], n: u32| { let mut b = vec![0u8; 512]; b[3..11].copy_from_slice(sig); b[92..96].copy_from_slice(&n.to_le_bytes()); b };
        assert_eq!(boot_check(&s(b"EXFAT   ", 1048)), Ok(1048));
        assert_eq!(boot_check(&s(b"EXFAT   ", 67_108_862)), Ok(67_108_862));
        assert!(boot_check(&s(b"EXFAT   ", 67_108_863)).unwrap_err().contains("too large"));
        assert!(boot_check(&s(b"NTFS    ", 1048)).unwrap_err().contains("not an exFAT image"));
        assert!(boot_check(&s(b"EXFAT   ", 1048)[..511]).unwrap_err().contains("not an exFAT image"));
    }

    #[test]
    fn game_rule() {
        assert_eq!(game_of(&v(&["eboot.bin", "sce_sys/param.json", "maxpack.sums", "B/eboot.bin", "B/sce_sys/param.json"])), Some(String::new()));
        assert_eq!(game_of(&v(&["B/eboot.bin", "B/sce_sys/param.json", "A/eboot.bin", "A/sce_sys/param.json"])), Some("A".into()));
        assert_eq!(game_of(&v(&["A/eboot.bin", "B/eboot.bin", "B/sce_sys/param.json"])), Some("B".into()));
        assert_eq!(game_of(&v(&["eboot.bin", "A/eboot.bin", "A/sce_sys/param.json"])), Some("A".into()));
        assert_eq!(game_of(&v(&["A/B/eboot.bin", "A/B/sce_sys/param.json", ".x/eboot.bin", ".x/sce_sys/param.json"])), None);
        assert_eq!(game_of(&v(&["EBOOT.BIN", "sce_sys/param.json"])), None);
        assert_eq!((param_path(""), param_path("A")), ("sce_sys/param.json".into(), "A/sce_sys/param.json".into()));
    }

    #[test]
    fn engine_reason_without_the_image() {
        let img = "/mnt/usb0/homebrew/Copper Vale [PPSA01234].exfat";
        assert_eq!(without_path(&format!("{img}: invalid exFAT header (bad signature)"), img), "invalid exFAT header (bad signature)");
        assert_eq!(without_path(&format!("{img}: truncated exFAT image (FAT)"), img), "truncated exFAT image (FAT)");
        // Only a leading "<image>: ": other reasons, and the image named further on, stay whole.
        for msg in [
            "read error: Input/output error".to_string(), "out of memory".to_string(),
            format!("cannot open {img}: Device not configured"), format!("{img}x: invalid exFAT header"),
            format!("{img}: "), format!("{img}:x"),
        ] {
            assert_eq!(without_path(&msg, img), msg, "{msg}");
        }
        assert_eq!(without_path(": x", ""), ": x");
    }

    #[test]
    fn probe_memo_keeps_by_size_and_mtime() {
        let mut m: ProbeMemo<&str, u8> = ProbeMemo::new();
        let (a, b) = ("/mnt/usb0/a.exfat", "/data/homebrew/b.exfat");
        assert_eq!(m.get(&a, 10, 5), None);
        assert_eq!(m.put(a, 10, 5, Probed::Game(1)), Probed::Game(1));
        assert_eq!(m.get(&a, 10, 5), Some(Probed::Game(1)));
        // A refusal of a check that read the file fine is believed at once.
        assert_eq!(m.get(&b, 3, 5), None);
        assert_eq!(m.put(b, 3, 5, Probed::Refused("not_exfat", "not an exFAT image".into())), Probed::Refused("not_exfat", "not an exFAT image".into()));
        assert_eq!(m.get(&b, 3, 5), Some(Probed::Refused("not_exfat", "not an exFAT image".into())));
        // Another size or mtime is probed again, and the older result is dropped.
        assert_eq!(m.get(&a, 10, 6), None);
        assert_eq!(m.get(&a, 10, 5), None);
        assert_eq!(m.get(&b, 4, 5), None);
        assert_eq!(m.get(&b, 3, 5), None);
    }

    #[test]
    fn probe_memo_believes_an_engine_refusal_seen_twice() {
        let a = "/mnt/usb0/a.exfat";
        let eng = |why: &str| Probed::<u8>::Engine("unreadable", why.to_string());
        let believed = |why: &str| Probed::<u8>::Refused("unreadable", why.to_string());
        // The first one is tried again next pass and not kept meanwhile; the same one in the next pass is believed.
        let mut m: ProbeMemo<&str, u8> = ProbeMemo::new();
        assert_eq!(m.put(a, 10, 5, eng("read error: Input/output error")), eng("read error: Input/output error"));
        assert_eq!(m.get(&a, 10, 5), None);
        m.end_pass();
        assert_eq!(m.get(&a, 10, 5), None);
        assert_eq!(m.put(a, 10, 5, eng("read error: Input/output error")), believed("read error: Input/output error"));
        m.end_pass();
        assert_eq!(m.get(&a, 10, 5), Some(believed("read error: Input/output error")));
        // Another reason, size or mtime in the next pass is not the same refusal.
        for (size, mtime, why) in [(10, 5, "out of memory"), (11, 5, "crc"), (10, 6, "crc")] {
            let mut m: ProbeMemo<&str, u8> = ProbeMemo::new();
            m.put(a, 10, 5, eng("crc"));
            m.end_pass();
            assert_eq!(m.put(a, size, mtime, eng(why)), eng(why), "{size} {mtime} {why}");
        }
        // Only the very next pass counts.
        let mut m: ProbeMemo<&str, u8> = ProbeMemo::new();
        m.put(a, 10, 5, eng("crc"));
        m.end_pass();
        m.end_pass();
        assert_eq!(m.put(a, 10, 5, eng("crc")), eng("crc"));
        // A game read after a first refusal is kept as any game.
        let mut m: ProbeMemo<&str, u8> = ProbeMemo::new();
        m.put(a, 10, 5, eng("crc"));
        m.end_pass();
        assert_eq!(m.put(a, 10, 5, Probed::Game(7)), Probed::Game(7));
        m.end_pass();
        assert_eq!(m.get(&a, 10, 5), Some(Probed::Game(7)));
    }

    #[test]
    fn probe_memo_forgets_paths_a_pass_did_not_look_up() {
        let (a, b) = ("/mnt/usb0/a.exfat", "/data/homebrew/b.exfat");
        let mut m: ProbeMemo<&str, u8> = ProbeMemo::new();
        m.put(a, 10, 5, Probed::Refused("unreadable", "x".into()));
        m.put(b, 20, 5, Probed::Game(2));
        m.end_pass();
        // The drive of `a` is unplugged for one pass; `b` is looked up (a kept result counts).
        assert_eq!(m.get(&b, 20, 5), Some(Probed::Game(2)));
        m.end_pass();
        // Plugged back, `a` is probed again.
        assert_eq!(m.get(&a, 10, 5), None);
        assert_eq!(m.get(&b, 20, 5), Some(Probed::Game(2)));
        // A path looked up and probed in the same pass is kept too.
        let mut m: ProbeMemo<&str, u8> = ProbeMemo::new();
        assert_eq!(m.get(&a, 10, 5), None);
        m.put(a, 10, 5, Probed::Game(1));
        m.end_pass();
        assert_eq!(m.get(&a, 10, 5), Some(Probed::Game(1)));
    }

    #[test]
    fn packing_rule() {
        assert_eq!(packing_of(&v(&["eboot.bin", "ampr_zstd.index"]), ""), "zstd");
        assert_eq!(packing_of(&v(&["A/eboot.bin", "A/ampr_assets.index"]), "A"), "lz4");
        assert_eq!(packing_of(&v(&["ampr_zstd.index", "A/eboot.bin"]), "A"), "plain");
        assert_eq!(packing_of(&v(&["eboot.bin"]), ""), "plain");
    }
    #[test] fn played_image_kinds() {
        for (n, fs) in [("Copper Vale [PPSA01234].ffpkg", ImageFs::Ufs2), ("A.FFPKG", ImageFs::Ufs2), ("a.b.exfat", ImageFs::Exfat)] {
            assert_eq!(ImageFs::of_name(n), Some(fs), "{n}"); assert!(is_played_image_name(n)); }
        for n in [".ffpkg", "ffpkg", "x.ffpkg.maxpack-recv", "x.p5z", "x.pkg"] { assert_eq!(ImageFs::of_name(n), None, "{n}"); }
        // Played since the PFS kinds (pfs_kinds).
        assert_eq!(["x.ffpfs", "x.ffpfsc"].map(ImageFs::of_name), [Some(ImageFs::Pfs), Some(ImageFs::Pfsc)]);
        assert_eq!([ImageFs::Exfat, ImageFs::Ufs2].map(|f| (f.ext(), f.engine_kind(), f.fstype(), f.not_code())),
                   [("exfat", "exfat", "exfatfs", "not_exfat"), ("ffpkg", "ufs2", "ufs", "not_ufs2")]);
        assert_ne!(mount_point("/data/homebrew/Copper Vale [PPSA01234].exfat"), mount_point("/data/homebrew/Copper Vale [PPSA01234].ffpkg"));
        assert!(mount_point(&format!("/mnt/usb0/{}.ffpkg", "x".repeat(300))).len() < 88);
        assert!(is_exfat_name("a.exfat") && !is_exfat_name("a.ffpkg"));   // unchanged
    }
    #[test] fn image_read_kind() {
        for (n, fs) in [("a.exfat", ImageFs::Exfat), ("a.FFPKG", ImageFs::Ufs2), ("a.exfat.maxpack-recv", ImageFs::Exfat),
                        ("Copper Vale [PPSA01234].ffpkg.maxpack-recv", ImageFs::Ufs2), ("a.ffpfs.maxpack-recv", ImageFs::Pfs),
                        ("a.FFPFSC.maxpack-recv", ImageFs::Pfsc)] {
            assert_eq!(ImageFs::of_read_name(n), Some(fs), "{n}"); }
        for n in ["a.p5z.maxpack-recv", ".exfat.maxpack-recv", "a.maxpack-recv",
                  "a.exfat.maxpack-recv.maxpack-recv", "a.pkg"] {
            assert_eq!(ImageFs::of_read_name(n), None, "{n}"); }
    }
    #[test] fn ufs2_superblock_check() {
        let sb = |magic: u32, loc: i64, bsize: u32| { let mut b = vec![0u8; UFS2_SB_BYTES];
            b[1372..1376].copy_from_slice(&magic.to_le_bytes()); b[1000..1008].copy_from_slice(&loc.to_le_bytes());
            b[48..52].copy_from_slice(&bsize.to_le_bytes()); b };
        assert_eq!(ufs2_check(&sb(0x1954_0119, 65536, 65536)), Ok(65536));
        assert_eq!(ufs2_check(&sb(0x1954_0119, 65536, 4096)), Ok(4096));
        assert_eq!(ufs2_check(&sb(0x0001_1954, 65536, 65536)).unwrap_err(), "a UFS1 image: MaxPack plays UFS2 only");
        assert_eq!(ufs2_check(&sb(0, 65536, 65536)).unwrap_err(), "not a UFS2 image");
        assert_eq!(ufs2_check(&sb(0x1954_0119, 8192, 65536)).unwrap_err(), "not a UFS2 image (its superblock says it is at 8192)");
        for b in [0, 2048, 3000, 131072] { assert!(ufs2_check(&sb(0x1954_0119, 65536, b)).is_err(), "{b}"); }
        assert_eq!(ufs2_check(&sb(0x1954_0119, 65536, 65536)[..1375]).unwrap_err(), "not a UFS2 image (shorter than its superblock)");
    }
    #[test] fn ufs2_head_is_not_a_package() {
        for magic in [b"FIH", b"CNT", b"LIH"] {
            let mut h = magic.to_vec(); h.extend_from_slice(&[0u8; 12]);
            assert_eq!(ufs2_head_check(&h).unwrap_err(), "not a UFS2 image (it starts as a package)");
        }
        assert_eq!(ufs2_head_check(&[0u8; 16]), Ok(()));
        assert_eq!(ufs2_head_check(b"CN"), Ok(()));
        assert_eq!(ufs2_head_check(b""), Ok(()));
    }
    #[test] fn engine_kind_must_match() {
        assert_eq!(kind_matches(ImageFs::Ufs2, "ufs2"), Ok(()));
        assert_eq!(kind_matches(ImageFs::Ufs2, "exfat").unwrap_err(), "not a UFS2 image (the engine reads it as exfat)");
        assert_eq!(kind_matches(ImageFs::Exfat, "ufs2").unwrap_err(), "not an exFAT image (the engine reads it as ufs2)");
        assert!(kind_matches(ImageFs::Ufs2, "pfsc").is_err());
    }
    #[test] fn pfs_kinds() {
        for (n, fs) in [("Copper Vale [PPSA01234].ffpfs", ImageFs::Pfs), ("A.FFPFSC", ImageFs::Pfsc)] {
            assert_eq!(ImageFs::of_name(n), Some(fs), "{n}"); assert!(is_played_image_name(n)); }
        for n in [".ffpfs", "x.ffpfs.maxpack-recv", "x.pfs"] { assert_eq!(ImageFs::of_name(n), None, "{n}"); }
        assert_eq!([ImageFs::Pfs, ImageFs::Pfsc].map(|f| (f.ext(), f.engine_kind(), f.fstype(), f.not_code())),
                   [("ffpfs", "pfs", "pfs", "not_pfs"), ("ffpfsc", "pfsc", "pfs", "not_pfsc")]);
        let img = "/data/homebrew/Copper Vale [PPSA01234].ffpfsc";
        assert!(outer_mount_point(img).starts_with("/mnt/maxpack/pfsc/CopperValePPSA01234_"));
        assert!(outer_mount_point(&format!("/mnt/usb0/{}.ffpfsc", "x".repeat(300))).len() < 88);
        assert_eq!(mount_of(&format!("{}/x", outer_mount_point(img))), None);
    }
    #[test] fn pfs_header_check() {
        let h = |ver: u64, magic: u64, mode: u16, bs: u32| { let mut b = vec![0u8; PFS_HEAD_BYTES];
            b[0..8].copy_from_slice(&ver.to_le_bytes()); b[8..16].copy_from_slice(&magic.to_le_bytes());
            b[0x1C..0x1E].copy_from_slice(&mode.to_le_bytes()); b[0x20..0x24].copy_from_slice(&bs.to_le_bytes()); b };
        assert_eq!(pfs_check(&h(2, 20130315, 0x8, 65536)), Ok(65536));
        assert_eq!(pfs_check(&h(1, 20130315, 0x0, 4096)), Ok(4096));
        assert_eq!(pfs_check(&h(2, 20130315, 0x9, 65536)).unwrap_err(), "a signed or encrypted PFS image: MaxPack plays unsigned ones");
        assert!(pfs_check(&h(2, 20130315, 0xC, 65536)).is_err());
        for (v, m) in [(3, 20130315), (2, 0)] { assert_eq!(pfs_check(&h(v, m, 8, 65536)).unwrap_err(), "not a PFS image"); }
        for b in [0, 2048, 3000, 2 << 20] { assert!(pfs_check(&h(2, 20130315, 8, b)).is_err(), "{b}"); }
        assert_eq!(pfs_check(&h(2, 20130315, 8, 65536)[..0x27]).unwrap_err(), "not a PFS image (shorter than its header)");
        let mut pkg = vec![0u8; PFS_HEAD_BYTES]; pkg[..4].copy_from_slice(b"\x7FFIH"); assert!(pfs_check(&pkg).is_err());
        // The exact texts of the other refusals, and the edges of the block sizes.
        assert_eq!(pfs_check(&h(2, 20130315, 0x4, 65536)).unwrap_err(), "a signed or encrypted PFS image: MaxPack plays unsigned ones");
        assert_eq!(pfs_check(&h(2, 20130315, 8, 3000)).unwrap_err(), "its block size 3000 is not one a PFS image uses");
        assert_eq!(pfs_check(&h(2, 20130315, 8, 1 << 20)), Ok(1 << 20));
    }
    #[test] fn kinds_and_insides() {
        assert_eq!(kind_matches(ImageFs::Pfs, "pfs"), Ok(()));
        assert_eq!(kind_matches(ImageFs::Pfs, "pfsc").unwrap_err(), "not a PFS image (the engine reads it as pfsc)");
        assert_eq!([("exfat", ImageFs::Exfat), ("ufs2", ImageFs::Ufs2), ("pfs", ImageFs::Pfs)].map(|(k, _)| pfsc_inside(1, k)),
                   [Ok(ImageFs::Exfat), Ok(ImageFs::Ufs2), Ok(ImageFs::Pfs)]);
        assert_eq!(pfsc_inside(2, "exfat").unwrap_err(), "a container inside a container: MaxPack plays one level");
        assert_eq!(pfsc_inside(1, "fpkg").unwrap_err(), "the file inside is not an image MaxPack plays (fpkg)");
        assert_eq!(kind_matches(ImageFs::Pfsc, "pfs").unwrap_err(), "not a container MaxPack plays (the engine reads it as pfs)");
        assert_eq!(kind_matches(ImageFs::Pfsc, "pfsc"), Ok(()));
        assert!(pfsc_inside(1, "pfsc").is_err());
    }
    #[test] fn outer_mount_paths() {
        let mp = outer_mount_point("/data/homebrew/Copper Vale [PPSA01234].ffpfsc");
        assert_eq!(outer_of(&format!("{mp}/PPSA01234.exfat")).as_deref(), Some(mp.as_str()));
        assert_eq!(outer_of(&mp).as_deref(), Some(mp.as_str()));
        for p in ["/mnt/maxpack/pfsc", "/mnt/maxpack/pfsc/", "/mnt/maxpack/pfscx/a", "/mnt/maxpack/A_00000001"] { assert_eq!(outer_of(p), None, "{p}"); }
        for p in ["/mnt/maxpack/pfsc", "/mnt/maxpack/pfsc/"] { assert_eq!(mount_of(p), None, "{p}"); }
        assert_eq!(mount_of("/mnt/maxpack/pfscx/a").as_deref(), Some("/mnt/maxpack/pfscx"));
    }
}
