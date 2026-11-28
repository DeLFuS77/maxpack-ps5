//! An `.exfat` read without mounting it, through the MaxPack engine's exFAT reader (ps5/image.c over vendor/maxpack
//! src/core/mp_source.h, linked by ps5/build.sh): its boot sector checked first (maxpack_logic::images::boot_check),
//! then its file list, the game folder in it (`game_of`), that folder's param.json and how it is packed. Each result
//! is kept for as long as the file's size and mtime stay, refusals included; an I/O error is tried again next pass.
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fs::File;
use std::io::{Error, ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use maxpack_logic::images::{boot_check, game_of, packing_of, param_path, MAX_PARAM_BYTES};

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

/// What the probe of an `.exfat` learns of the game in it.
#[derive(Clone, Debug)]
pub struct Probe {
    /// The game folder (maxpack_logic::images::game_of): "" for the image root.
    pub game: String,
    /// Its sce_sys/param.json, at most MAX_PARAM_BYTES.
    pub param: Vec<u8>,
    /// How the game folder's files are packed (maxpack_logic::images::packing_of).
    pub packing: Packing,
}

pub enum ProbeError {
    /// The file could not be read now (a USB drive waking up): tried again next pass.
    Io(Error),
    /// Not an image MaxPack plays, and the same for as long as the file stays as it is: `code` is "not_exfat",
    /// "unreadable" or "no_game", and `why` says it in English.
    Refused { code: &'static str, why: String },
}

type Memo = HashMap<(PathBuf, u64, i64), Result<Probe, (&'static str, String)>>;
/// Results and refusals by (path, size, mtime), never an `Io` error; one per path.
static MEMO: OnceLock<Mutex<Memo>> = OnceLock::new();

/// The probe of the `.exfat` at `image`, whose size and mtime (Unix seconds) the scan has just read: the kept one
/// while they stay, else a new read, which replaces any older one of the same path. An `Io` error is not kept.
pub fn probe(image: &Path, size: u64, mtime: i64) -> Result<Probe, ProbeError> {
    let lock = || MEMO.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    let key = (image.to_path_buf(), size, mtime);
    if let Some(kept) = lock().get(&key) {
        return kept.clone().map_err(|(code, why)| ProbeError::Refused { code, why });
    }
    // Read without the lock held.
    let result = read(image);
    let mut memo = lock();
    memo.retain(|(path, _, _), _| path.as_path() != image);
    match &result {
        Ok(p) => {
            memo.insert(key, Ok(p.clone()));
        }
        Err(ProbeError::Refused { code, why }) => {
            memo.insert(key, Err((code, why.clone())));
        }
        Err(ProbeError::Io(_)) => {}
    }
    result
}

fn refused(code: &'static str, why: impl Into<String>) -> ProbeError {
    ProbeError::Refused { code, why: why.into() }
}

fn err_text(buf: &[c_char]) -> String {
    // SAFETY: c_char and u8 have the same size; the shim NUL-terminates within errlen.
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len()) };
    // Lossy: the engine's reasons may hold any UTF-8 (a path inside the image), and one cut at errlen inside a
    // character keeps the rest.
    let msg = CStr::from_bytes_until_nul(bytes).map(|s| String::from_utf8_lossy(s.to_bytes()).into_owned()).unwrap_or_default();
    if msg.is_empty() { "no reason given".to_string() } else { msg }
}

/// One probe of `image`. Rust reads the boot sector before the engine opens anything, so a renamed package is never
/// decrypted and a huge FAT never loaded; the engine must then read it as an exFAT image too.
fn read(image: &Path) -> Result<Probe, ProbeError> {
    let mut sector = [0u8; 512];
    File::open(image).and_then(|mut f| f.read_exact(&mut sector)).map_err(|e| match e.kind() {
        ErrorKind::UnexpectedEof => refused("not_exfat", "not an exFAT image (shorter than one sector)"),
        _ => ProbeError::Io(e),
    })?;
    boot_check(&sector).map_err(|why| refused("not_exfat", why))?;
    let c = CString::new(image.as_os_str().as_bytes())
        .map_err(|_| ProbeError::Io(Error::new(ErrorKind::InvalidInput, "NUL in path")))?;
    let mut err = [0 as c_char; ERR_LEN];
    // SAFETY: a NUL-terminated path and an err buffer of err.len() bytes, both outliving the call.
    let ptr = unsafe { maxpack_image_open(c.as_ptr(), err.as_mut_ptr(), err.len()) };
    if ptr.is_null() {
        return Err(refused("unreadable", err_text(&err)));
    }
    let handle = Handle(ptr);
    // SAFETY: an open handle; the name is a static NUL-terminated string.
    let kind = unsafe { CStr::from_ptr(maxpack_image_kind(handle.0)) }.to_string_lossy().into_owned();
    if kind != "exfat" {
        return Err(refused("not_exfat", format!("not an exFAT image (the engine reads it as {kind})")));
    }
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
    let no_game = || refused("no_game", "no game folder (eboot.bin + sce_sys/param.json) in the image");
    let game = game_of(&files).ok_or_else(no_game)?;
    let path = param_path(&game);
    let i = files.iter().position(|f| *f == path).ok_or_else(no_game)?;
    let size = sizes[i];
    if size > MAX_PARAM_BYTES {
        return Err(refused("unreadable", format!("{path}: {size} bytes")));
    }
    let mut param = vec![0u8; size as usize];
    let mut err = [0 as c_char; ERR_LEN];
    // SAFETY: an open handle, file i of it, a buffer of exactly its size and an err buffer, all outliving the call.
    let rc = unsafe { maxpack_image_read(handle.0, i, param.as_mut_ptr().cast(), param.len(), err.as_mut_ptr(), err.len()) };
    if rc != 0 {
        return Err(refused("unreadable", err_text(&err)));
    }
    let packing = match packing_of(&files, &game) {
        "zstd" => Packing::Zstd,
        "lz4" => Packing::Lz4,
        _ => Packing::Plain,
    };
    Ok(Probe { game, param, packing })
}
