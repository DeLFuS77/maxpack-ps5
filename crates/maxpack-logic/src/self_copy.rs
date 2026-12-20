//! The tile's self copy (`/data/maxpack/maxpack.elf`) without embedding a second ELF in the pushed one.
//!
//! The pushed ELF used to carry a whole copy of itself (stage 1 inside stage 2, 9.5 MB). After a fake-PKG game
//! was closed (The Last of Us Part I, kstuff-ng 1.04, 13.60), elfldr hung the console loading that 9.5 MB ELF
//! while the 4.8 MB one and small payloads loaded fine. So the ELF is built once and finds its own file instead:
//! every build carries a marker with a build id, and a file that holds the same marker is this build.

/// What every build carries: this prefix, the build id, then a NUL.
pub const MARKER_PREFIX: &[u8] = b"MAXPACK-BUILD-ID ";
/// No file bigger than this is read while looking for this build's ELF.
pub const ELF_MAX: u64 = 32 << 20;

/// The marker bytes for build `id`.
pub fn marker(id: &str) -> Vec<u8> {
    let mut m = MARKER_PREFIX.to_vec();
    m.extend_from_slice(id.as_bytes());
    m.push(0);
    m
}

/// Whether `hay` contains `needle` (empty needle: false).
pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Whether a directory entry may be this build's ELF: a `.elf` name, not empty, and not too big to read.
pub fn candidate(name: &str, size: u64) -> bool {
    name.to_ascii_lowercase().ends_with(".elf") && size > 0 && size <= ELF_MAX
}

/// What to do with the self copy given this build's ELF (if found) and the bytes at the self copy's path.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Write the found ELF there.
    Write,
    /// The self copy already holds it.
    Same,
    /// This build's ELF was not found (sent over the network): the self copy stays as it is.
    NotFound,
}

pub fn plan(found: Option<&[u8]>, current: Option<&[u8]>) -> Plan {
    match found {
        None => Plan::NotFound,
        Some(f) if current == Some(f) => Plan::Same,
        Some(_) => Plan::Write,
    }
}

/// `<path>.old`: where `replace_keeping_old` keeps the previous version. No loader lists it (not a `.elf`
/// name).
pub fn old_of(path: &std::path::Path) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".old");
    s.into()
}

/// Puts `new` at `path` (temp file, fsync, rename: whole at every moment), first keeping what was there as
/// `old_of(path)` when it differs (written the same way). Err: `path` is as it was. The self-update saves
/// with it, and going back swaps the two the same way.
pub fn replace_keeping_old(path: &std::path::Path, new: &[u8]) -> std::io::Result<()> {
    fn write(p: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
        let mut t = p.as_os_str().to_owned();
        t.push(".tmp");
        let t = std::path::PathBuf::from(t);
        let r = std::fs::File::create(&t)
            .and_then(|mut f| std::io::Write::write_all(&mut f, data).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::rename(&t, p));
        if r.is_err() {
            let _ = std::fs::remove_file(&t);
        }
        r
    }
    match std::fs::read(path) {
        Ok(cur) if cur != new => write(&old_of(path), &cur)?,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    write(path, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_has_prefix_id_and_nul() {
        assert_eq!(marker("abc"), b"MAXPACK-BUILD-ID abc\0".to_vec());
    }

    #[test]
    fn finds_only_the_same_build() {
        let elf = [b"\x7fELF....".as_slice(), &marker("20261209-1a2b"), b"....rest"].concat();
        assert!(contains(&elf, &marker("20261209-1a2b")));
        assert!(!contains(&elf, &marker("20261209-1a2c")));
        // A longer id that starts the same is another build: the NUL ends the id.
        assert!(!contains(&elf, &marker("20261209-1a2")));
        assert!(!contains(&elf, b""));
        assert!(!contains(b"short", &marker("x")));
    }

    #[test]
    fn candidates() {
        assert!(candidate("maxpack.elf", 4_785_640));
        assert!(candidate("MaxPack.ELF", 1));
        assert!(!candidate("maxpack.elf", 0));
        assert!(!candidate("maxpack.elf", ELF_MAX + 1));
        assert!(!candidate("maxpack.elf.tmp", 10));
        assert!(!candidate("payloads.json", 10));
    }

    #[test]
    fn plans() {
        assert_eq!(plan(None, Some(b"old")), Plan::NotFound);
        assert_eq!(plan(None, None), Plan::NotFound);
        assert_eq!(plan(Some(b"new"), Some(b"new")), Plan::Same);
        assert_eq!(plan(Some(b"new"), Some(b"old")), Plan::Write);
        assert_eq!(plan(Some(b"new"), None), Plan::Write);
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("maxpack-selfcopy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_replace_keeps_the_previous_version_and_going_back_swaps_them() {
        let d = dir("swap");
        let p = d.join("maxpack.elf");
        // Nothing there yet: written, nothing kept.
        replace_keeping_old(&p, b"v1").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"v1");
        assert!(!old_of(&p).exists());
        // The update: v1 is kept.
        replace_keeping_old(&p, b"v2").unwrap();
        assert_eq!((std::fs::read(&p).unwrap(), std::fs::read(old_of(&p)).unwrap()), (b"v2".to_vec(), b"v1".to_vec()));
        // The same bytes again: the kept version is not lost.
        replace_keeping_old(&p, b"v2").unwrap();
        assert_eq!(std::fs::read(old_of(&p)).unwrap(), b"v1");
        // Going back puts the kept one in place, and keeps the newer one.
        let old = std::fs::read(old_of(&p)).unwrap();
        replace_keeping_old(&p, &old).unwrap();
        assert_eq!((std::fs::read(&p).unwrap(), std::fs::read(old_of(&p)).unwrap()), (b"v1".to_vec(), b"v2".to_vec()));
        // No temp file is left behind.
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(old_of(&p).file_name().unwrap(), "maxpack.elf.old");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_replace_that_cannot_write_leaves_the_file_as_it_was() {
        let d = dir("fail");
        // The kept copy cannot be written (a directory is in its way): the file stays as it was.
        let p = d.join("maxpack.elf");
        std::fs::write(&p, b"v1").unwrap();
        std::fs::create_dir(d.join("maxpack.elf.old.tmp")).unwrap();
        assert!(replace_keeping_old(&p, b"v2").is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"v1");
        // A folder that does not exist.
        assert!(replace_keeping_old(&d.join("none").join("maxpack.elf"), b"v2").is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
