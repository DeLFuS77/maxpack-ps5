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
}
