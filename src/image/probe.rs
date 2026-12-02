//! A game image read without mounting it, through the MaxPack engine's reader (ps5/image.c over vendor/maxpack
//! src/core/mp_source.h, linked by ps5/build.sh), of the four kinds MaxPack plays, each checked by Rust first: an
//! `.exfat` by its boot sector (maxpack_logic::images::boot_check), an `.ffpkg` by its first bytes and its UFS2
//! superblock (`ufs2_head_check`, `ufs2_check`), and an `.ffpfs` or an `.ffpfsc` by its PFS header (`pfs_check`). The
//! engine must then read it as that kind (`kind_matches`), and an `.ffpfsc` as a container of one exFAT, UFS2 or PFS
//! image (`pfsc_inside`). Then its file list (for a container, that of the image inside), the game folder in it
//! (`game_of`), that folder's param.json and how it is packed. Each result is kept pass by pass while the file's size
//! and mtime stay (maxpack_logic::images::ProbeMemo): a refusal of the engine only once the next pass gives it again,
//! and never an I/O error, which is tried again next pass. The receive's check of an image that arrived (`read_game`)
//! reads it the same way, now, and keeps nothing.
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use maxpack_logic::images::{
    boot_check, game_of, has_sums, kind_matches, packing_of, param_path, pfs_check, pfsc_inside, ufs2_check, ufs2_head_check,
    without_path, ImageFs, ProbeMemo, Probed, MAX_PARAM_BYTES, PFS_HEAD_BYTES, UFS2_SBLOCK, UFS2_SB_BYTES,
};
use maxpack_logic::receive::NoGame;

use crate::p5z::err_text;
use crate::scan::Packing;

/// `maxpack_image` (ps5/image.c: the engine's `mp_source`), opaque.
#[repr(C)]
struct MaxpackImage {
    _private: [u8; 0],
}

extern "C" {
    // NULL with the engine's reason in err (NUL-terminated, cut to errlen).
    fn maxpack_image_open(path: *const c_char, err: *mut c_char, errlen: usize) -> *mut MaxpackImage;
    // What the engine reads it as ("exfat", "ufs2", "pfs", "pfsc", "fpkg", "folder"): a static string.
    fn maxpack_image_kind(im: *const MaxpackImage) -> *const c_char;
    // For a "pfsc", the kind of the image inside it ("exfat", "ufs2" or "pfs"); "" for any other: a static string.
    fn maxpack_image_inner(im: *const MaxpackImage) -> *const c_char;
    // How many PFS containers wrap the image whose files these are: 0 for an image that is not a container.
    fn maxpack_image_levels(im: *const MaxpackImage) -> c_int;
    fn maxpack_image_count(im: *const MaxpackImage) -> usize;
    // File i's UTF-8 path relative to the image root (strcmp order), alive as long as the handle, and its size in
    // *size; NULL when i is out of range.
    fn maxpack_image_entry(im: *const MaxpackImage, i: usize, size: *mut u64) -> *const c_char;
    // The first len bytes of file i: 0, or -1 with the reason in err.
    fn maxpack_image_read(im: *mut MaxpackImage, i: usize, buf: *mut c_void, len: usize, err: *mut c_char, errlen: usize)
        -> c_int;
    fn maxpack_image_close(im: *mut MaxpackImage);
}

const ERR_LEN: usize = 512;

/// The engine's handle, closed on drop. A raw pointer: neither Send nor Sync.
struct Handle(*mut MaxpackImage);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle maxpack_image_open returned, closed once.
        unsafe { maxpack_image_close(self.0) }
    }
}

/// What the probe of an image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`) learns of the game in it.
#[derive(Clone, Debug)]
pub struct Probe {
    /// The game folder (maxpack_logic::images::game_of): "" for the image root.
    pub game: String,
    /// Its sce_sys/param.json, at most MAX_PARAM_BYTES.
    pub param: Vec<u8>,
    /// How the game folder's files are packed (maxpack_logic::images::packing_of).
    pub packing: Packing,
    /// The image root has maxpack.sums (maxpack_logic::images::has_sums): MaxPack made it, and the engine's quick and
    /// full verify can check it (src/verify.rs).
    pub sums: bool,
    /// For an `.ffpfsc`, the kind of the image inside its container (maxpack_logic::images::pfsc_inside), which
    /// crate::image::ensure mounts on the container; None for the other kinds.
    pub inside: Option<ImageFs>,
}

pub enum ProbeError {
    /// The file could not be read now (a USB drive waking up), or the engine refused it for the first time (a read
    /// error looks the same): tried again next pass.
    Io(Error),
    /// Not an image MaxPack plays, and the same for as long as the file stays as it is: `code` is "not_exfat",
    /// "not_ufs2", "not_pfs", "not_pfsc", "unreadable" or "no_game", and `why` says it in English.
    Refused { code: &'static str, why: String },
}

/// The probes of the scan's passes.
static MEMO: OnceLock<Mutex<ProbeMemo<PathBuf, Probe>>> = OnceLock::new();

fn memo() -> MutexGuard<'static, ProbeMemo<PathBuf, Probe>> {
    MEMO.get_or_init(|| Mutex::new(ProbeMemo::new())).lock().unwrap_or_else(|e| e.into_inner())
}

/// The probe of the image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`) at `image`, whose size and mtime (Unix seconds)
/// the scan has just read: the kept one while they stay, else a new read.
pub fn probe(image: &Path, size: u64, mtime: i64) -> Result<Probe, ProbeError> {
    let key = image.to_path_buf();
    if let Some(kept) = memo().get(&key, size, mtime) {
        return verdict(kept);
    }
    // Read without the lock held.
    let probed = read(image).map_err(ProbeError::Io)?;
    verdict(memo().put(key, size, mtime, probed))
}

/// The end of a scan pass for the probes (ProbeMemo::end_pass): an image the pass did not probe (its drive unplugged,
/// still being written, excluded) is read again when it is back.
pub fn end_probe_pass() {
    memo().end_pass();
}

/// The title id of the game in the image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`) at `image`, read now and never from
/// the memo (the receive's check of what arrived, Ruling R10): its boot sector, UFS2 superblock or PFS header, the
/// engine's reader (for an `.ffpfsc`, a container of an image MaxPack plays), the game folder by the rule the scan
/// plays it by (`game_of`, one folder down too) and a param.json with a valid title id. Err says what does not match
/// (the probe's refusal, or the param.json's), gives the engine's refusal, which the scan does not believe at once
/// either (a read error inside the engine looks the same: maxpack_logic::receive::believed), or says it could not be
/// read now (Rust's I/O error).
pub fn read_game(image: &Path) -> Result<String, NoGame> {
    match read(image) {
        Ok(Probed::Game(p)) => crate::scan::parse_param(&p.param).map(|(tid, _, _)| tid).map_err(|e| NoGame::NotAGame(e.to_string())),
        Ok(Probed::Refused(_, why)) => Err(NoGame::NotAGame(why)),
        Ok(Probed::Engine(_, why)) => Err(NoGame::Engine(why)),
        Err(e) => Err(NoGame::Unreadable(e.to_string())),
    }
}

fn verdict(probed: Probed<Probe>) -> Result<Probe, ProbeError> {
    match probed {
        Probed::Game(p) => Ok(p),
        Probed::Refused(code, why) => Err(ProbeError::Refused { code, why }),
        // A first refusal of the engine, as a .p5z's first "damaged".
        Probed::Engine(_, why) => Err(ProbeError::Io(Error::other(format!("cannot be read now, tried again next pass: {why}")))),
    }
}

/// One probe of `image`, of the kind its file name says (maxpack_logic::images::ImageFs::of_read_name); Err only for an
/// I/O error of Rust's own read. Rust reads the boot sector (`.exfat`), the UFS2 superblock (`.ffpkg`) or the PFS
/// header (`.ffpfs`, `.ffpfsc`) before the engine opens anything, so a renamed package is never decrypted and a huge FAT
/// never loaded; the engine must then read it as an image of that kind too, and an `.ffpfsc` as a container of an
/// image MaxPack plays (`inside`). The engine's reasons come without their leading "<image>: ".
fn read(image: &Path) -> Result<Probed<Probe>, Error> {
    let file_name = image.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    // By the name it is played under: the receive's check reads `<name>.maxpack-recv`. Never None from the scan or the
    // receive, which read only the names ImageFs knows.
    let Some(fs) = ImageFs::of_read_name(&file_name) else {
        let why = "not an image MaxPack plays (named neither .exfat, .ffpkg, .ffpfs nor .ffpfsc)";
        return Ok(Probed::Refused("not_exfat", why.into()));
    };
    match fs {
        ImageFs::Exfat => {
            let mut sector = [0u8; 512];
            match File::open(image).and_then(|mut f| f.read_exact(&mut sector)) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
                    return Ok(Probed::Refused("not_exfat", "not an exFAT image (shorter than one sector)".into()));
                }
                Err(e) => return Err(e),
            }
            if let Err(why) = boot_check(&sector) {
                return Ok(Probed::Refused("not_exfat", why));
            }
        }
        ImageFs::Ufs2 => {
            // The engine tests a package's magic at offset 0 before a superblock: a crafted file must not reach it.
            let mut head = [0u8; 4];
            match File::open(image).and_then(|mut f| f.read_exact(&mut head)) {
                Ok(()) => {
                    if let Err(why) = ufs2_head_check(&head) {
                        return Ok(Probed::Refused("not_ufs2", why));
                    }
                }
                // Shorter than 4 bytes: the superblock read below says so.
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => {}
                Err(e) => return Err(e),
            }
            let mut sb = vec![0u8; UFS2_SB_BYTES];
            let read_sb = File::open(image)
                .and_then(|mut f| f.seek(SeekFrom::Start(UFS2_SBLOCK)).and_then(|_| f.read_exact(&mut sb)));
            match read_sb {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
                    return Ok(Probed::Refused("not_ufs2", "not a UFS2 image (shorter than its superblock)".into()));
                }
                Err(e) => return Err(e),
            }
            if let Err(why) = ufs2_check(&sb) {
                return Ok(Probed::Refused("not_ufs2", why));
            }
        }
        // A container is a PFS image too: its header is checked the same way, what it holds once the engine reads it.
        ImageFs::Pfs | ImageFs::Pfsc => {
            let mut head = [0u8; PFS_HEAD_BYTES];
            match File::open(image).and_then(|mut f| f.read_exact(&mut head)) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
                    return Ok(Probed::Refused(fs.not_code(), "not a PFS image (shorter than its header)".into()));
                }
                Err(e) => return Err(e),
            }
            if let Err(why) = pfs_check(&head) {
                return Ok(Probed::Refused(fs.not_code(), why));
            }
        }
    }
    let c = CString::new(image.as_os_str().as_bytes()).map_err(|_| Error::new(ErrorKind::InvalidInput, "NUL in path"))?;
    let name = image.to_string_lossy();
    let engine = |err: &[c_char]| Probed::Engine("unreadable", without_path(&err_text(err), &name).to_string());
    let mut err = [0 as c_char; ERR_LEN];
    // SAFETY: a NUL-terminated path and an err buffer of err.len() bytes, both outliving the call.
    let ptr = unsafe { maxpack_image_open(c.as_ptr(), err.as_mut_ptr(), err.len()) };
    if ptr.is_null() {
        return Ok(engine(&err));
    }
    let handle = Handle(ptr);
    // SAFETY: an open handle; the name is a static NUL-terminated string.
    let kind = unsafe { CStr::from_ptr(maxpack_image_kind(handle.0)) }.to_string_lossy().into_owned();
    if let Err(why) = kind_matches(fs, &kind) {
        return Ok(Probed::Refused(fs.not_code(), why));
    }
    let inside = if fs == ImageFs::Pfsc {
        // SAFETY: an open handle; the inner kind is a static NUL-terminated string.
        let (levels, inner) = unsafe { (maxpack_image_levels(handle.0), CStr::from_ptr(maxpack_image_inner(handle.0))) };
        match pfsc_inside(levels, &inner.to_string_lossy()) {
            Ok(inside) => Some(inside),
            Err(why) => return Ok(Probed::Refused(fs.not_code(), why)),
        }
    } else {
        None
    };
    // SAFETY: an open handle.
    let count = unsafe { maxpack_image_count(handle.0) };
    let (mut files, mut sizes) = (Vec::with_capacity(count), Vec::with_capacity(count));
    for i in 0..count {
        let mut size = 0u64;
        // SAFETY: an open handle and a u64 for the size, outliving the call.
        let p = unsafe { maxpack_image_entry(handle.0, i, &mut size) };
        if p.is_null() {
            // Never below count; stopping keeps each file at the engine's index.
            break;
        }
        // SAFETY: a NUL-terminated path the open handle keeps, copied here.
        files.push(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned());
        sizes.push(size);
    }
    let no_game = || Probed::Refused("no_game", "no game folder (eboot.bin + sce_sys/param.json) in the image".into());
    let Some(game) = game_of(&files) else { return Ok(no_game()) };
    let path = param_path(&game);
    let Some(i) = files.iter().position(|f| *f == path) else { return Ok(no_game()) };
    let size = sizes[i];
    if size > MAX_PARAM_BYTES {
        return Ok(Probed::Refused("unreadable", format!("{path}: {size} bytes")));
    }
    let mut param = vec![0u8; size as usize];
    let mut err = [0 as c_char; ERR_LEN];
    // SAFETY: an open handle, file i of it, a buffer of exactly its size and an err buffer, all outliving the call.
    let rc = unsafe { maxpack_image_read(handle.0, i, param.as_mut_ptr().cast(), param.len(), err.as_mut_ptr(), err.len()) };
    if rc != 0 {
        return Ok(engine(&err));
    }
    let packing = match packing_of(&files, &game) {
        "zstd" => Packing::Zstd,
        "lz4" => Packing::Lz4,
        _ => Packing::Plain,
    };
    Ok(Probed::Game(Probe { game, param, packing, sums: has_sums(&files), inside }))
}
