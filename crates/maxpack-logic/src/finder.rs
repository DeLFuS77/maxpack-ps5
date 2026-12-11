//! The value finder of the Cheats tab (DESIGN.md "Value finder"): look for a number in a running game's memory,
//! narrow the places down step by step while the number changes in the game, then set or freeze the one left.
//! This is the part without the console: what matches, what a step keeps, how a place is stored, and the cheat
//! file a stable place is saved as. src/finder.rs reads the game (ps5/cheats.c).

/// How a number is stored in memory. All three are looked for at once, so nobody has to pick one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 32-bit signed integer, at an address that is a multiple of 4.
    I32,
    /// 16-bit signed integer, at a multiple of 2.
    I16,
    /// 32-bit float, at a multiple of 4.
    F32,
    /// 8-bit unsigned integer, at any address: searched only when asked (`byte_scan`), as most bytes of memory are
    /// small numbers.
    U8,
}

/// The kinds a search looks for at once.
pub const KINDS: [Kind; 3] = [Kind::I32, Kind::I16, Kind::F32];
/// Every kind a place, a list record or a cheat can be.
pub const ALL_KINDS: [Kind; 4] = [Kind::I32, Kind::I16, Kind::F32, Kind::U8];

impl Kind {
    pub fn size(self) -> usize {
        match self {
            Kind::I32 | Kind::F32 => 4,
            Kind::I16 => 2,
            Kind::U8 => 1,
        }
    }

    pub fn code(self) -> u8 {
        match self {
            Kind::I32 => 0,
            Kind::I16 => 1,
            Kind::F32 => 2,
            Kind::U8 => 3,
        }
    }

    pub fn from_code(c: u8) -> Option<Kind> {
        ALL_KINDS.into_iter().find(|k| k.code() == c)
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::I32 => "i32",
            Kind::I16 => "i16",
            Kind::F32 => "f32",
            Kind::U8 => "u8",
        }
    }

    /// The number held by `b` (its first `size()` bytes, little-endian). None if too short, or a float that is not
    /// finite.
    pub fn value(self, b: &[u8]) -> Option<f64> {
        let v = match self {
            Kind::I32 => i32::from_le_bytes(b.get(..4)?.try_into().ok()?) as f64,
            Kind::I16 => i16::from_le_bytes(b.get(..2)?.try_into().ok()?) as f64,
            Kind::F32 => f32::from_le_bytes(b.get(..4)?.try_into().ok()?) as f64,
            Kind::U8 => *b.first()? as f64,
        };
        v.is_finite().then_some(v)
    }

    /// The bytes of `v` in this kind. None if `v` does not fit exactly (out of range, or a fraction in an integer).
    pub fn encode(self, v: f64) -> Option<Vec<u8>> {
        if !v.is_finite() {
            return None;
        }
        match self {
            Kind::I32 if v.fract() == 0.0 && v >= i32::MIN as f64 && v <= i32::MAX as f64 => {
                Some((v as i32).to_le_bytes().to_vec())
            }
            Kind::I16 if v.fract() == 0.0 && v >= i16::MIN as f64 && v <= i16::MAX as f64 => {
                Some((v as i16).to_le_bytes().to_vec())
            }
            Kind::F32 if (v as f32) as f64 == v => Some((v as f32).to_le_bytes().to_vec()),
            Kind::U8 if v.fract() == 0.0 && (0.0..=255.0).contains(&v) => Some(vec![v as u8]),
            _ => None,
        }
    }
}

/// A place that still matches: its address in the game, how the number is stored, and the bytes it held at the last
/// step (`size()` of them; the rest zero).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub addr: u64,
    pub kind: Kind,
    pub last: [u8; 4],
}

impl Hit {
    pub fn new(addr: u64, kind: Kind, bytes: &[u8]) -> Hit {
        let mut last = [0u8; 4];
        last[..kind.size()].copy_from_slice(&bytes[..kind.size()]);
        Hit { addr, kind, last }
    }

    pub fn value(&self) -> Option<f64> {
        self.kind.value(&self.last)
    }
}

/// A hit on disk: address (8 bytes LE), kind (1), 3 zero bytes, last (4).
pub const RECORD: usize = 16;

pub fn to_record(h: &Hit) -> [u8; RECORD] {
    let mut r = [0u8; RECORD];
    r[..8].copy_from_slice(&h.addr.to_le_bytes());
    r[8] = h.kind.code();
    r[12..].copy_from_slice(&h.last);
    r
}

pub fn from_record(r: &[u8]) -> Option<Hit> {
    let r: &[u8; RECORD] = r.get(..RECORD)?.try_into().ok()?;
    let kind = Kind::from_code(r[8])?;
    Some(Hit { addr: u64::from_le_bytes(r[..8].try_into().ok()?), kind, last: r[12..].try_into().ok()? })
}

/// Every place in `buf` (the game's bytes from address `base`) that holds `target`, in any kind, appended to `out` in
/// address order (for one address: I32, I16, F32). `base` must be a multiple of 4.
pub fn first_scan(buf: &[u8], base: u64, target: f64, out: &mut Vec<Hit>) {
    let wanted: Vec<(Kind, Vec<u8>)> = KINDS.iter().filter_map(|&k| k.encode(target).map(|b| (k, b))).collect();
    let mut off = 0;
    while off + 2 <= buf.len() {
        for (k, b) in &wanted {
            if (off % k.size()) == 0 && buf[off..].starts_with(b) {
                out.push(Hit::new(base + off as u64, *k, &buf[off..]));
            }
        }
        off += 2;
    }
}

/// The offsets in `buf` of every byte equal to `target`, appended to `out`: the first step of a search for a small
/// number (one byte). Kept as offsets in their part of memory, 4 bytes each, as there can be tens of millions.
pub fn byte_scan(buf: &[u8], target: u8, out: &mut Vec<u32>) {
    out.extend(buf.iter().enumerate().filter(|(_, &b)| b == target).map(|(i, _)| i as u32));
}

/// The step after `byte_scan`: of the bytes at `offsets` (each held `old`), those that fit `step` in `new` (the same
/// part of memory now, from address `base`), as places of kind U8.
pub fn keep_bytes(step: Step, old: u8, new: &[u8], base: u64, offsets: &[u32], out: &mut Vec<Hit>) {
    for &o in offsets {
        if let Some(b) = new.get(o as usize..o as usize + 1) {
            if keep(step, Kind::U8, &[old], b) {
                out.push(Hit::new(base + o as u64, Kind::U8, b));
            }
        }
    }
}

/// A group of `byte_scan` offsets on disk: the address of their part of memory (8 bytes LE) and how many offsets
/// follow (4 bytes LE), then the offsets (4 bytes LE each).
pub const GROUP: usize = 12;

pub fn group_header(base: u64, n: u32) -> [u8; GROUP] {
    let mut h = [0u8; GROUP];
    h[..8].copy_from_slice(&base.to_le_bytes());
    h[8..].copy_from_slice(&n.to_le_bytes());
    h
}

pub fn parse_group_header(h: &[u8]) -> Option<(u64, u32)> {
    Some((u64::from_le_bytes(h.get(..8)?.try_into().ok()?), u32::from_le_bytes(h.get(8..12)?.try_into().ok()?)))
}

/// What the user says happened to the number since the last step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    /// It is now this number.
    Is(f64),
    /// It went down (any amount).
    Down,
    /// It went up.
    Up,
    /// It did not change.
    Same,
    /// It changed, up or down.
    Changed,
}

/// Whether a place that held `old` and holds `new` now still fits after `step`.
pub fn keep(step: Step, kind: Kind, old: &[u8], new: &[u8]) -> bool {
    let (Some(o), Some(n)) = (kind.value(old), kind.value(new)) else { return false };
    match step {
        Step::Is(v) => kind.encode(v).is_some_and(|b| new.starts_with(&b)),
        Step::Down => n < o,
        Step::Up => n > o,
        Step::Same => n == o,
        Step::Changed => n != o,
    }
}

/// The first list when the starting number is not known: every place whose bytes in `old` (a snapshot taken at the
/// start) and `new` (the same addresses now, from `base`) fit `step`, in every kind. `base` must be a multiple of 4.
pub fn compare_snapshot(old: &[u8], new: &[u8], base: u64, step: Step, out: &mut Vec<Hit>) {
    let len = old.len().min(new.len());
    let mut off = 0;
    while off + 2 <= len {
        // Most memory does not move between two steps: skip an unchanged word fast unless "did not change" is asked.
        let same = old[off..off + 2] == new[off..off + 2];
        if !(same && step != Step::Same && off % 4 != 0) {
            for k in KINDS {
                if off % k.size() == 0 && off + k.size() <= len && keep(step, k, &old[off..], &new[off..]) {
                    out.push(Hit::new(base + off as u64, k, &new[off..]));
                }
            }
        }
        off += 2;
    }
}

/// The page (4 KiB) of an address: hits are read page by page, one read for every hit on it.
pub fn page(addr: u64) -> u64 {
    addr & !0xfff
}

/// A place inside the game's main module image (from `base`, `len` bytes) is at the same offset every time the game
/// runs, so it can be saved as a cheat; a place outside it (allocated while playing) is not. The offset, or None.
pub fn stable_offset(addr: u64, base: u64, len: u64) -> Option<u64> {
    (addr >= base && addr - base < len).then(|| addr - base)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// How far the main module's image reaches from its load address: the end of its last loadable segment (the
/// largest `p_vaddr + p_memsz` of a PT_LOAD), read from the game's own ELF (a 64-bit little-endian one). None if the
/// bytes are not such an ELF.
pub fn image_len(elf: &[u8]) -> Option<u64> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(elf.get(o..o + 2)?.try_into().ok()?));
    let u32_at = |o: usize| Some(u32::from_le_bytes(elf.get(o..o + 4)?.try_into().ok()?));
    let u64_at = |o: usize| Some(u64::from_le_bytes(elf.get(o..o + 8)?.try_into().ok()?));
    if elf.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let (phoff, phentsize, phnum) = (u64_at(0x20)? as usize, u16_at(0x36)? as usize, u16_at(0x38)? as usize);
    if phentsize < 0x38 {
        return None;
    }
    let mut end = None;
    for i in 0..phnum {
        let ph = phoff.checked_add(i.checked_mul(phentsize)?)?;
        if u32_at(ph)? == 1 {
            let e = u64_at(ph + 0x10)?.checked_add(u64_at(ph + 0x28)?)?;
            end = Some(end.map_or(e, |x: u64| x.max(e)));
        }
    }
    end
}

/// One cheat of a cheat file (the GoldHEN/etaHEN `.json` that crate::cheats reads) for one place: when switched on it
/// writes `on` over `off` at `offset` from the module's base. `name` is what the user called it.
fn cheat_mod(name: &str, offset: u64, on: &[u8], off: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "type": "checkbox",
        "memory": [{ "offset": format!("{offset:X}"), "on": hex(on), "off": hex(off) }]
    })
}

/// The cheat file of the places the user saved for this game: `existing` (that file's text, if any) with one more
/// cheat, or a new file with just it. Err if `existing` is not such a file (it is never overwritten then).
#[allow(clippy::too_many_arguments)]
pub fn cheat_json(existing: Option<&str>, game: &str, tid: &str, version: &str, process: &str, name: &str, offset: u64, on: &[u8], off: &[u8]) -> Result<String, String> {
    let mut file = match existing {
        Some(t) => serde_json::from_str::<serde_json::Value>(t).map_err(|e| e.to_string())?,
        None => serde_json::json!({
            "name": game,
            "id": tid,
            "version": version,
            "process": process,
            "credits": ["Found with MaxPack's value finder"],
            "mods": []
        }),
    };
    file["mods"].as_array_mut().ok_or("no mods list")?.push(cheat_mod(name, offset, on, off));
    serde_json::to_string_pretty(&file).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_numbers_in_one_byte() {
        assert_eq!(Kind::U8.encode(6.0), Some(vec![6]));
        assert_eq!(Kind::U8.encode(255.0), Some(vec![255]));
        assert_eq!(Kind::U8.encode(256.0), None);
        assert_eq!(Kind::U8.encode(-1.0), None);
        assert_eq!(Kind::U8.encode(2.5), None);
        assert_eq!(Kind::U8.value(&[7, 1, 2]), Some(7.0));
        assert_eq!(Kind::from_code(Kind::U8.code()), Some(Kind::U8));
        let h = Hit::new(0x1003, Kind::U8, &[9, 8]);
        assert_eq!(from_record(&to_record(&h)), Some(h));
        // A normal search does not look for single bytes.
        let mut out = Vec::new();
        first_scan(&[6, 6, 6, 6], 0x1000, 6.0, &mut out);
        assert!(out.iter().all(|h| h.kind != Kind::U8));
    }

    #[test]
    fn byte_search_then_a_step() {
        let mut offs = Vec::new();
        byte_scan(&[6, 0, 6, 6, 1, 6], 6, &mut offs);
        assert_eq!(offs, vec![0, 2, 3, 5]);
        // A shot: the byte at 3 went from 6 to 5, the one at 5 to 7, the rest stayed.
        let now = [6, 0, 6, 5, 1, 7];
        let mut out = Vec::new();
        keep_bytes(Step::Is(5.0), 6, &now, 0x2000, &offs, &mut out);
        assert_eq!(out, vec![Hit::new(0x2003, Kind::U8, &[5])]);
        out.clear();
        keep_bytes(Step::Down, 6, &now, 0x2000, &offs, &mut out);
        assert_eq!(out.len(), 1);
        out.clear();
        keep_bytes(Step::Changed, 6, &now, 0x2000, &offs, &mut out);
        assert_eq!(out.iter().map(|h| h.addr).collect::<Vec<_>>(), vec![0x2003, 0x2005]);
        // An offset past the part read now is dropped, not a panic.
        out.clear();
        keep_bytes(Step::Same, 6, &now[..2], 0x2000, &offs, &mut out);
        assert_eq!(out, vec![Hit::new(0x2000, Kind::U8, &[6])]);
        assert_eq!(parse_group_header(&group_header(0xdead_0000, 42)), Some((0xdead_0000, 42)));
    }

    #[test]
    fn encodes_only_what_fits() {
        assert_eq!(Kind::I32.encode(6.0), Some(vec![6, 0, 0, 0]));
        assert_eq!(Kind::I16.encode(-1.0), Some(vec![0xff, 0xff]));
        assert_eq!(Kind::F32.encode(6.0), Some(6f32.to_le_bytes().to_vec()));
        assert_eq!(Kind::I32.encode(6.5), None);
        assert_eq!(Kind::I16.encode(40000.0), None);
        assert_eq!(Kind::F32.encode(0.1), None); // 0.1 is not exactly a float
        assert_eq!(Kind::F32.encode(0.5), Some(0.5f32.to_le_bytes().to_vec()));
        assert_eq!(Kind::I32.encode(f64::NAN), None);
    }

    #[test]
    fn values_read_back() {
        assert_eq!(Kind::I32.value(&[6, 0, 0, 0]), Some(6.0));
        assert_eq!(Kind::I16.value(&[0xfe, 0xff, 9, 9]), Some(-2.0));
        assert_eq!(Kind::F32.value(&f32::NAN.to_le_bytes()), None);
        assert_eq!(Kind::I32.value(&[1, 2]), None);
    }

    #[test]
    fn first_scan_finds_every_kind_aligned() {
        let mut buf = vec![0u8; 32];
        buf[4..8].copy_from_slice(&6i32.to_le_bytes()); // i32 6 at 4, and i16 6 at 4
        buf[10..12].copy_from_slice(&6i16.to_le_bytes()); // i16 6 at 10 (not 4-aligned: no i32)
        buf[16..20].copy_from_slice(&6f32.to_le_bytes()); // f32 6 at 16
        buf[21..25].copy_from_slice(&6i32.to_le_bytes()); // misaligned: nothing
        let mut out = Vec::new();
        first_scan(&buf, 0x1000, 6.0, &mut out);
        let got: Vec<(u64, Kind)> = out.iter().map(|h| (h.addr, h.kind)).collect();
        assert_eq!(got, vec![(0x1004, Kind::I32), (0x1004, Kind::I16), (0x100a, Kind::I16), (0x1010, Kind::F32)]);
        assert_eq!(out[0].value(), Some(6.0));
    }

    #[test]
    fn steps_keep_the_right_places() {
        let six = 6i32.to_le_bytes();
        let five = 5i32.to_le_bytes();
        assert!(keep(Step::Is(5.0), Kind::I32, &six, &five));
        assert!(!keep(Step::Is(4.0), Kind::I32, &six, &five));
        assert!(keep(Step::Down, Kind::I32, &six, &five));
        assert!(!keep(Step::Up, Kind::I32, &six, &five));
        assert!(keep(Step::Changed, Kind::I32, &six, &five));
        assert!(!keep(Step::Same, Kind::I32, &six, &five));
        assert!(keep(Step::Same, Kind::I32, &six, &six));
        // A float health bar: 100.0 → 87.5 went down.
        assert!(keep(Step::Down, Kind::F32, &100f32.to_le_bytes(), &87.5f32.to_le_bytes()));
        // Not a number any more: dropped.
        assert!(!keep(Step::Changed, Kind::F32, &1f32.to_le_bytes(), &f32::NAN.to_le_bytes()));
    }

    #[test]
    fn snapshot_compare_finds_what_went_down() {
        let mut old = vec![0u8; 16];
        let mut new = old.clone();
        old[8..12].copy_from_slice(&100f32.to_le_bytes());
        new[8..12].copy_from_slice(&75f32.to_le_bytes());
        let mut out = Vec::new();
        compare_snapshot(&old, &new, 0x2000, Step::Down, &mut out);
        assert!(out.iter().any(|h| h.addr == 0x2008 && h.kind == Kind::F32 && h.value() == Some(75.0)));
        // Unchanged zeros are not "down".
        assert!(out.iter().all(|h| h.addr >= 0x2008 && h.addr < 0x200c));
        let mut same = Vec::new();
        compare_snapshot(&old, &new, 0x2000, Step::Same, &mut same);
        assert!(same.iter().any(|h| h.addr == 0x2000 && h.kind == Kind::I32));
        assert!(!same.iter().any(|h| h.addr == 0x2008 && h.kind == Kind::F32));
    }

    #[test]
    fn records_round_trip() {
        let h = Hit::new(0x1234_5678_9abc, Kind::I16, &[7, 0]);
        let r = to_record(&h);
        assert_eq!(from_record(&r), Some(h));
        assert_eq!(from_record(&r[..10]), None);
        let mut bad = r;
        bad[8] = 9;
        assert_eq!(from_record(&bad), None);
    }

    #[test]
    fn stable_only_inside_the_image() {
        assert_eq!(stable_offset(0x40_1000, 0x40_0000, 0x10_0000), Some(0x1000));
        assert_eq!(stable_offset(0x50_0000, 0x40_0000, 0x10_0000), None);
        assert_eq!(stable_offset(0x3f_ffff, 0x40_0000, 0x10_0000), None);
        assert_eq!(page(0x1234_5fff), 0x1234_5000);
    }

    #[test]
    fn cheat_file_reads_back_and_grows() {
        let j = cheat_json(None, "The Last of Us", "PPSA07642", "02.002.000", "eboot.bin", "Pistol bullets", 0x2ab1c40, &[99, 0], &[6, 0]).unwrap();
        let f = crate::cheats::parse_file("PPSA07642_02.002.000_mine.json", j.as_bytes()).unwrap();
        assert_eq!(f.mods.len(), 1);
        assert_eq!(f.mods[0].patches[0].on, vec![99, 0]);
        assert_eq!(f.mods[0].patches[0].off, vec![6, 0]);
        let j2 = cheat_json(Some(&j), "x", "x", "x", "x", "Health", 0x10, &[0, 0, 200, 66], &[0, 0, 72, 66]).unwrap();
        let f2 = crate::cheats::parse_file("PPSA07642_02.002.000_mine.json", j2.as_bytes()).unwrap();
        assert_eq!(f2.mods.len(), 2);
        assert_eq!(f2.mods[1].name, "Health");
        assert!(cheat_json(Some("not json"), "", "", "", "", "", 0, &[1], &[0]).is_err());
    }

    fn elf_with(loads: &[(u32, u64, u64)]) -> Vec<u8> {
        let mut e = vec![0u8; 0x40 + loads.len() * 0x38];
        e[..6].copy_from_slice(b"\x7fELF\x02\x01");
        e[0x20..0x28].copy_from_slice(&0x40u64.to_le_bytes());
        e[0x36..0x38].copy_from_slice(&0x38u16.to_le_bytes());
        e[0x38..0x3a].copy_from_slice(&(loads.len() as u16).to_le_bytes());
        for (i, (t, va, mem)) in loads.iter().enumerate() {
            let ph = 0x40 + i * 0x38;
            e[ph..ph + 4].copy_from_slice(&t.to_le_bytes());
            e[ph + 0x10..ph + 0x18].copy_from_slice(&va.to_le_bytes());
            e[ph + 0x28..ph + 0x30].copy_from_slice(&mem.to_le_bytes());
        }
        e
    }

    #[test]
    fn image_reaches_the_last_load() {
        assert_eq!(image_len(&elf_with(&[(1, 0, 0x2cefddc), (1, 0x2cf0000, 0x1000_000), (2, 0x9000_0000, 8)])), Some(0x3cf0000));
        assert_eq!(image_len(&elf_with(&[(2, 0, 8)])), None);
        assert_eq!(image_len(b"\x7fELF\x01\x01"), None);
        let mut cut = elf_with(&[(1, 0, 16)]);
        cut.truncate(0x50);
        assert_eq!(image_len(&cut), None);
    }
}
