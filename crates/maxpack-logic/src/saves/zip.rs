//! A `.mpsave` is a plain zip: every entry stored (method 0), so any unzip opens it and nothing needs a compressor
//! on the console. Written in one pass: an entry's size and CRC follow its data in a data descriptor (flag bit 3).
//! Every local header and data descriptor is Zip64 (8-byte sizes) so an entry may pass 4 GiB without knowing it
//! up front; the central directory and its end use Zip64 only when a size, an offset or the count needs it.
use std::io::{self, Read, Seek, SeekFrom, Write};

/// CRC-32 (IEEE, zip's), going on from `prev` (0 to begin). Table driven: a save may be hundreds of MB.
pub fn crc32(prev: u32, data: &[u8]) -> u32 {
    let mut c = !prev;
    for &b in data {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// A path inside a save, made safe as a zip entry name: `/`-separated components, none empty, `.` or `..`, no NUL
/// or backslash, 1 to 255 bytes each and 1024 in all. `None` for anything else (the entry is skipped, not renamed).
pub fn clean_path(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 1024 || raw.contains('\0') || raw.contains('\\') {
        return None;
    }
    for c in raw.split('/') {
        if c.is_empty() || c == "." || c == ".." || c.len() > 255 {
            return None;
        }
    }
    Some(raw.to_string())
}

/// The MS-DOS time and date of a Unix time (UTC), as zip stores them; before 1980 is 1980-01-01.
pub fn dos_time(unix: i64) -> (u16, u16) {
    let (y, mo, d, h, mi, s) = super::civil(unix.max(315_532_800));
    let time = (h << 11) | (mi << 5) | (s / 2);
    let date = ((y - 1980) << 9) | (mo << 5) | d;
    (time as u16, date as u16)
}

struct Entry {
    name: String,
    crc: u32,
    size: u64,
    offset: u64,
    time: u16,
    date: u16,
    mode: u32,
}

/// A stored zip written to `w` in one pass: `start_file`, `write_data`..., `finish_file`, then `finish`.
pub struct ZipWriter<W: Write> {
    w: W,
    pos: u64,
    done: Vec<Entry>,
    cur: Option<Entry>,
    /// From this a size or offset goes to Zip64 (u32::MAX, itself the marker; lower only in tests).
    size_limit: u64,
    /// From this the count goes to Zip64 (u16::MAX, itself the marker; lower only in tests).
    count_limit: usize,
}

const LOCAL: u32 = 0x0403_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
const END: u32 = 0x0605_4b50;
/// Bit 3 (sizes in a data descriptor) and bit 11 (names in UTF-8).
const FLAGS: u16 = 0x0808;
/// 4.5: Zip64.
const VERSION: u16 = 45;

impl<W: Write> ZipWriter<W> {
    pub fn new(w: W) -> Self {
        Self::with_limits(w, u64::from(u32::MAX), usize::from(u16::MAX))
    }

    /// With lower Zip64 thresholds, so tests reach the Zip64 paths without writing 4 GiB.
    pub fn with_limits(w: W, size_limit: u64, count_limit: usize) -> Self {
        ZipWriter { w, pos: 0, done: Vec::new(), cur: None, size_limit, count_limit }
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    /// Begins an entry (`path` as `clean_path` gives it; a finished entry first if one is open).
    pub fn start_file(&mut self, path: &str, mtime_unix: i64, mode: u32) -> io::Result<()> {
        if self.cur.is_some() {
            self.finish_file()?;
        }
        let name = clean_path(path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("bad zip path {path:?}")))?;
        let (time, date) = dos_time(mtime_unix);
        let mut h = Vec::with_capacity(30 + name.len() + 20);
        h.extend_from_slice(&LOCAL.to_le_bytes());
        h.extend_from_slice(&VERSION.to_le_bytes());
        h.extend_from_slice(&FLAGS.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes()); // stored
        h.extend_from_slice(&time.to_le_bytes());
        h.extend_from_slice(&date.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes()); // crc: in the descriptor
        h.extend_from_slice(&u32::MAX.to_le_bytes()); // sizes: in the Zip64 extra and the descriptor
        h.extend_from_slice(&u32::MAX.to_le_bytes());
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&20u16.to_le_bytes());
        h.extend_from_slice(name.as_bytes());
        h.extend_from_slice(&1u16.to_le_bytes()); // Zip64 extra: both sizes, 0 until the descriptor
        h.extend_from_slice(&16u16.to_le_bytes());
        h.extend_from_slice(&[0u8; 16]);
        let offset = self.pos;
        self.put(&h)?;
        self.cur = Some(Entry { name, crc: 0, size: 0, offset, time, date, mode });
        Ok(())
    }

    pub fn write_data(&mut self, data: &[u8]) -> io::Result<()> {
        let e = self.cur.as_mut().ok_or_else(|| io::Error::other("write_data with no entry open"))?;
        e.crc = crc32(e.crc, data);
        e.size += data.len() as u64;
        self.put(data)
    }

    pub fn finish_file(&mut self) -> io::Result<()> {
        let Some(e) = self.cur.take() else { return Ok(()) };
        let mut d = Vec::with_capacity(24);
        d.extend_from_slice(&DESCRIPTOR.to_le_bytes());
        d.extend_from_slice(&e.crc.to_le_bytes());
        d.extend_from_slice(&e.size.to_le_bytes());
        d.extend_from_slice(&e.size.to_le_bytes());
        self.put(&d)?;
        self.done.push(e);
        Ok(())
    }

    /// Writes the central directory and its end; gives the writer back.
    pub fn finish(mut self) -> io::Result<W> {
        self.finish_file()?;
        let cd_start = self.pos;
        let entries = std::mem::take(&mut self.done);
        for e in &entries {
            let big_size = e.size >= self.size_limit;
            let big_off = e.offset >= self.size_limit;
            let mut extra = Vec::new();
            if big_size || big_off {
                let mut body = Vec::new();
                if big_size {
                    body.extend_from_slice(&e.size.to_le_bytes());
                    body.extend_from_slice(&e.size.to_le_bytes());
                }
                if big_off {
                    body.extend_from_slice(&e.offset.to_le_bytes());
                }
                extra.extend_from_slice(&1u16.to_le_bytes());
                extra.extend_from_slice(&(body.len() as u16).to_le_bytes());
                extra.extend_from_slice(&body);
            }
            let size32 = if big_size { u32::MAX } else { e.size as u32 };
            let off32 = if big_off { u32::MAX } else { e.offset as u32 };
            let mut c = Vec::with_capacity(46 + e.name.len() + extra.len());
            c.extend_from_slice(&CENTRAL.to_le_bytes());
            c.extend_from_slice(&((3u16 << 8) | VERSION).to_le_bytes()); // made by Unix: mode in the external attributes
            c.extend_from_slice(&VERSION.to_le_bytes());
            c.extend_from_slice(&FLAGS.to_le_bytes());
            c.extend_from_slice(&0u16.to_le_bytes());
            c.extend_from_slice(&e.time.to_le_bytes());
            c.extend_from_slice(&e.date.to_le_bytes());
            c.extend_from_slice(&e.crc.to_le_bytes());
            c.extend_from_slice(&size32.to_le_bytes());
            c.extend_from_slice(&size32.to_le_bytes());
            c.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            c.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            c.extend_from_slice(&0u16.to_le_bytes()); // comment
            c.extend_from_slice(&0u16.to_le_bytes()); // disk
            c.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
            // A regular file's type bits with its permissions (unzip and 7-Zip read them on Unix).
            let mode = if e.mode & 0o170_000 == 0 { e.mode | 0o100_000 } else { e.mode };
            c.extend_from_slice(&((mode & 0o177_777) << 16).to_le_bytes());
            c.extend_from_slice(&off32.to_le_bytes());
            c.extend_from_slice(e.name.as_bytes());
            c.extend_from_slice(&extra);
            self.put(&c)?;
        }
        let cd_size = self.pos - cd_start;
        let count = entries.len();
        let zip64 = count >= self.count_limit || cd_size >= self.size_limit || cd_start >= self.size_limit;
        if zip64 {
            let end64 = self.pos;
            let mut z = Vec::with_capacity(56 + 20);
            z.extend_from_slice(&END64.to_le_bytes());
            z.extend_from_slice(&44u64.to_le_bytes());
            z.extend_from_slice(&((3u16 << 8) | VERSION).to_le_bytes());
            z.extend_from_slice(&VERSION.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&(count as u64).to_le_bytes());
            z.extend_from_slice(&(count as u64).to_le_bytes());
            z.extend_from_slice(&cd_size.to_le_bytes());
            z.extend_from_slice(&cd_start.to_le_bytes());
            z.extend_from_slice(&LOCATOR64.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&end64.to_le_bytes());
            z.extend_from_slice(&1u32.to_le_bytes());
            self.put(&z)?;
        }
        let count16 = if count >= self.count_limit { u16::MAX } else { count as u16 };
        let size32 = if cd_size >= self.size_limit { u32::MAX } else { cd_size as u32 };
        let off32 = if cd_start >= self.size_limit { u32::MAX } else { cd_start as u32 };
        let mut e = Vec::with_capacity(22);
        e.extend_from_slice(&END.to_le_bytes());
        e.extend_from_slice(&0u16.to_le_bytes());
        e.extend_from_slice(&0u16.to_le_bytes());
        e.extend_from_slice(&count16.to_le_bytes());
        e.extend_from_slice(&count16.to_le_bytes());
        e.extend_from_slice(&size32.to_le_bytes());
        e.extend_from_slice(&off32.to_le_bytes());
        e.extend_from_slice(&0u16.to_le_bytes());
        self.put(&e)?;
        self.w.flush()?;
        Ok(self.w)
    }
}


/// An entry of a stored zip, as `read_index` finds it: where its data starts and how long it is.
#[derive(Debug, Clone, PartialEq)]
pub struct ZipEntry {
    pub name: String,
    pub data_offset: u64,
    pub size: u64,
    pub crc: u32,
}

/// Most entries a `.mpsave` may have when read back.
const MAX_ENTRIES: u64 = 100_000;

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]))
}

fn read_at<R: Read + Seek>(r: &mut R, at: u64, len: usize) -> Result<Vec<u8>, String> {
    let mut b = vec![0u8; len];
    r.seek(SeekFrom::Start(at)).map_err(|e| format!("seek: {e}"))?;
    r.read_exact(&mut b).map_err(|e| format!("read at {at}: {e}"))?;
    Ok(b)
}

/// The entries of a stored zip of `file_len` bytes (a `.mpsave`, or any zip that stores without compressing):
/// the end (Zip64 when there), the central directory and each local header. Refuses a compressed entry, a name
/// `clean_path` refuses, data past the end of the file, sizes that disagree, more than 100 000 entries.
pub fn read_index<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<Vec<ZipEntry>, String> {
    if file_len < 22 {
        return Err("not a zip: too short".into());
    }
    let tail_len = file_len.min(22 + 65_535) as usize;
    let tail_at = file_len - tail_len as u64;
    let tail = read_at(r, tail_at, tail_len)?;
    let end = (0..=tail_len - 22).rev().find(|&i| le32(&tail, i) == END).ok_or("not a zip: no end record")?;
    let mut count = u64::from(le16(&tail, end + 10));
    let mut cd_size = u64::from(le32(&tail, end + 12));
    let mut cd_off = u64::from(le32(&tail, end + 16));
    if end >= 20 && le32(&tail, end - 20) == LOCATOR64 {
        let e64 = le64(&tail, end - 20 + 8);
        if e64 > file_len.saturating_sub(56) {
            return Err("bad Zip64 locator".into());
        }
        let z = read_at(r, e64, 56)?;
        if le32(&z, 0) != END64 {
            return Err("bad Zip64 end record".into());
        }
        count = le64(&z, 32);
        cd_size = le64(&z, 40);
        cd_off = le64(&z, 48);
    }
    if count > MAX_ENTRIES {
        return Err(format!("too many entries ({count})"));
    }
    if cd_off.checked_add(cd_size).is_none_or(|e| e > file_len) || cd_size > 64 << 20 {
        return Err("the central directory is outside the file".into());
    }
    let cd = read_at(r, cd_off, cd_size as usize)?;
    let mut out = Vec::with_capacity(count as usize);
    let mut p = 0usize;
    for _ in 0..count {
        if p + 46 > cd.len() || le32(&cd, p) != CENTRAL {
            return Err("bad central directory entry".into());
        }
        if le16(&cd, p + 10) != 0 {
            return Err("a compressed entry (a .mpsave stores only)".into());
        }
        let crc = le32(&cd, p + 16);
        let mut comp = u64::from(le32(&cd, p + 20));
        let mut size = u64::from(le32(&cd, p + 24));
        let (nlen, xlen, clen) = (usize::from(le16(&cd, p + 28)), usize::from(le16(&cd, p + 30)), usize::from(le16(&cd, p + 32)));
        let mut off = u64::from(le32(&cd, p + 42));
        let next = p + 46 + nlen + xlen + clen;
        if next > cd.len() {
            return Err("bad central directory entry".into());
        }
        let raw = std::str::from_utf8(&cd[p + 46..p + 46 + nlen]).map_err(|_| "an entry name is not UTF-8".to_string())?;
        let name = clean_path(raw).ok_or_else(|| format!("unsafe entry name {raw:?}"))?;
        let mut x = p + 46 + nlen;
        while x + 4 <= p + 46 + nlen + xlen {
            let (id, len) = (le16(&cd, x), usize::from(le16(&cd, x + 2)));
            if x + 4 + len > p + 46 + nlen + xlen {
                return Err("bad extra field".into());
            }
            if id == 1 {
                let mut q = x + 4;
                let end_x = x + 4 + len;
                for v in [&mut size, &mut comp, &mut off] {
                    if *v == u64::from(u32::MAX) {
                        if q + 8 > end_x {
                            return Err("bad Zip64 extra field".into());
                        }
                        *v = le64(&cd, q);
                        q += 8;
                    }
                }
            }
            x += 4 + len;
        }
        if comp != size {
            return Err(format!("{name}: stored sizes differ"));
        }
        if off > file_len.saturating_sub(30) {
            return Err(format!("{name}: its header is outside the file"));
        }
        let l = read_at(r, off, 30)?;
        if le32(&l, 0) != LOCAL {
            return Err(format!("{name}: bad local header"));
        }
        let data_offset = off + 30 + u64::from(le16(&l, 26)) + u64::from(le16(&l, 28));
        if data_offset.checked_add(size).is_none_or(|e| e > file_len) {
            return Err(format!("{name}: its data is outside the file"));
        }
        out.push(ZipEntry { name, data_offset, size, crc });
        p = next;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16at(b: &[u8], o: usize) -> u16 {
        u16::from_le_bytes([b[o], b[o + 1]])
    }
    fn u32at(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
    }
    fn u64at(b: &[u8], o: usize) -> u64 {
        u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
    }

    /// A minimal reader for the tests: the end (Zip64 if there), the central directory, each local entry's data;
    /// checks signatures, names and CRCs. Gives (name, data, mode).
    fn read_zip(z: &[u8]) -> (Vec<(String, Vec<u8>, u32)>, bool) {
        let end = z.len() - 22;
        assert_eq!(u32at(z, end), END);
        let mut count = u64::from(u16at(z, end + 10));
        let mut cd = u64::from(u32at(z, end + 16));
        let mut zip64 = false;
        if end >= 20 && u32at(z, end - 20) == LOCATOR64 {
            zip64 = true;
            let e64 = u64at(z, end - 20 + 8) as usize;
            assert_eq!(u32at(z, e64), END64);
            count = u64at(z, e64 + 32);
            cd = u64at(z, e64 + 48);
        }
        let mut out = Vec::new();
        let mut p = cd as usize;
        for _ in 0..count {
            assert_eq!(u32at(z, p), CENTRAL);
            let crc = u32at(z, p + 16);
            let mut size = u64::from(u32at(z, p + 24));
            let nlen = usize::from(u16at(z, p + 28));
            let xlen = usize::from(u16at(z, p + 30));
            let clen = usize::from(u16at(z, p + 32));
            let mode = u32at(z, p + 38) >> 16;
            let mut off = u64::from(u32at(z, p + 42));
            let name = String::from_utf8(z[p + 46..p + 46 + nlen].to_vec()).unwrap();
            let mut x = p + 46 + nlen;
            let xend = x + xlen;
            while x < xend {
                let (id, len) = (u16at(z, x), usize::from(u16at(z, x + 2)));
                if id == 1 {
                    let mut q = x + 4;
                    if size == u64::from(u32::MAX) {
                        size = u64at(z, q);
                        q += 16;
                    }
                    if off == u64::from(u32::MAX) {
                        off = u64at(z, q);
                    }
                }
                x += 4 + len;
            }
            let l = off as usize;
            assert_eq!(u32at(z, l), LOCAL, "local header of {name}");
            let data_at = l + 30 + usize::from(u16at(z, l + 26)) + usize::from(u16at(z, l + 28));
            let data = z[data_at..data_at + size as usize].to_vec();
            assert_eq!(crc32(0, &data), crc, "crc of {name}");
            let d = data_at + size as usize;
            assert_eq!(u32at(z, d), DESCRIPTOR);
            assert_eq!(u64at(z, d + 8), size);
            out.push((name, data, mode));
            p += 46 + nlen + xlen + clen;
        }
        (out, zip64)
    }

    fn index(z: &[u8]) -> Result<Vec<ZipEntry>, String> {
        read_index(&mut std::io::Cursor::new(z), z.len() as u64)
    }

    fn three(limits: Option<(u64, usize)>) -> Vec<u8> {
        let mut z = match limits {
            Some((s, c)) => ZipWriter::with_limits(Vec::new(), s, c),
            None => ZipWriter::new(Vec::new()),
        };
        for (i, n) in ["a.bin", "dir/b.bin", "manifest.json"].iter().enumerate() {
            z.start_file(n, 0, 0o644).unwrap();
            z.write_data(&vec![i as u8 + 1; 150 + i]).unwrap();
        }
        z.finish().unwrap()
    }

    #[test]
    fn read_index_roundtrip() {
        for limits in [None, Some((100, 2))] {
            let z = three(limits);
            let e = index(&z).unwrap();
            assert_eq!(e.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["a.bin", "dir/b.bin", "manifest.json"]);
            for (i, x) in e.iter().enumerate() {
                let data = &z[x.data_offset as usize..(x.data_offset + x.size) as usize];
                assert_eq!(data, vec![i as u8 + 1; 150 + i].as_slice(), "{limits:?} {}", x.name);
                assert_eq!(crc32(0, data), x.crc);
            }
        }
    }

    #[test]
    fn read_index_zip64() {
        let z = three(Some((100, 2)));
        assert!(read_zip(&z).1, "the writer went to Zip64");
        assert_eq!(index(&z).unwrap().len(), 3);
    }

    /// The last copy of a name is the central directory's.
    fn patch_last(z: &mut [u8], from: &[u8], to: &[u8]) {
        let at = z.windows(from.len()).rposition(|w| w == from).unwrap();
        z[at..at + to.len()].copy_from_slice(to);
    }

    #[test]
    fn read_index_rejects_bad_paths() {
        let mut z = three(None);
        patch_last(&mut z, b"dir/b.bin", b"../xb.bin");
        assert!(index(&z).unwrap_err().contains("unsafe"));
    }

    #[test]
    fn read_index_checks_bounds() {
        let z = three(None);
        assert!(index(&z[..z.len() - 5]).is_err(), "truncated");
        assert!(index(&z[..10]).is_err(), "far too short");
        // The central directory's sizes of the first entry made huge.
        let mut big = z.clone();
        let cd = big.windows(4).position(|w| w == CENTRAL.to_le_bytes()).unwrap();
        big[cd + 20..cd + 28].copy_from_slice(&[0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0x7f]);
        assert!(index(&big).unwrap_err().contains("outside"));
    }

    #[test]
    fn crc_vectors() {
        assert_eq!(crc32(0, b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xcbf4_3926);
        assert_eq!(crc32(0, b"hello"), crate::p5z::crc32(0, b"hello"));
    }

    #[test]
    fn zip_two_files_roundtrip() {
        let big: Vec<u8> = (0..70_000u32).map(|i| (i % 256) as u8).collect();
        let mut z = ZipWriter::new(Vec::new());
        z.start_file("manifest.json", 1_765_100_000, 0o644).unwrap();
        z.write_data(b"{\"a\":1}").unwrap();
        z.start_file("files/x/y.bin", 1_765_100_000, 0o775).unwrap();
        for part in big.chunks(4096) {
            z.write_data(part).unwrap();
        }
        let bytes = z.finish().unwrap();
        let (entries, zip64) = read_zip(&bytes);
        assert!(!zip64);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], ("manifest.json".to_string(), b"{\"a\":1}".to_vec(), 0o100_644));
        assert_eq!(entries[1].0, "files/x/y.bin");
        assert_eq!(entries[1].1, big);
        assert_eq!(entries[1].2, 0o100_775);
    }

    /// Over the thresholds (lowered here), sizes, offsets and the count go to Zip64 and still read back.
    #[test]
    fn zip_zip64_when_large() {
        let mut z = ZipWriter::with_limits(Vec::new(), 100, 2);
        for i in 0..3 {
            z.start_file(&format!("f{i}"), 0, 0o644).unwrap();
            z.write_data(&vec![i as u8; 150]).unwrap();
        }
        let bytes = z.finish().unwrap();
        let (entries, zip64) = read_zip(&bytes);
        assert!(zip64);
        assert_eq!(entries.len(), 3);
        for (i, (name, data, _)) in entries.iter().enumerate() {
            assert_eq!(name, &format!("f{i}"));
            assert_eq!(data, &vec![i as u8; 150]);
        }
    }

    /// A value equal to a limit (0xFFFFFFFF, 0xFFFF in real use) is already a Zip64 marker: it goes to Zip64 too.
    #[test]
    fn zip_limit_is_inclusive() {
        // One entry with a count limit of one: only an inclusive check moves the end to Zip64 (sizes stay far below).
        let mut z = ZipWriter::with_limits(Vec::new(), 1 << 40, 1);
        z.start_file("f", 0, 0o644).unwrap();
        z.write_data(&[7u8; 150]).unwrap();
        let (entries, zip64) = read_zip(&z.finish().unwrap());
        assert!(zip64);
        assert_eq!(entries[0].1, vec![7u8; 150]);
    }

    #[test]
    fn zip_path_sanitized() {
        for bad in ["../a", "/a", "a//b", "a\0b", "a/./b", "a\\b", ""] {
            assert_eq!(clean_path(bad), None, "{bad:?}");
        }
        assert_eq!(clean_path("sce_sys/param.sfo").as_deref(), Some("sce_sys/param.sfo"));
        let mut z = ZipWriter::new(Vec::new());
        assert!(z.start_file("../x", 0, 0o644).is_err());
    }

    #[test]
    fn dos_time_of_a_known_date() {
        // 2025-12-07 09:33:20 UTC
        let (t, d) = dos_time(1_765_100_000);
        assert_eq!(t, (9 << 11) | (33 << 5) | 10);
        assert_eq!(d, (45 << 9) | (12 << 5) | 7);
        assert_eq!(dos_time(0), (0, (1 << 5) | 1));
    }
}
