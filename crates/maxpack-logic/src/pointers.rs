//! Pointer chains (DESIGN.md "Value finder"): a place in the game's heap moves every time the game starts or loads,
//! but the game reaches it from its own image through a few pointers. A chain is that path: a pointer stored at a
//! fixed offset of the image (`eboot.bin`), then offsets added at each step, ending at the place.
//!
//! The scan goes backwards one level at a time over the game's writable memory: level 1 is every aligned pointer that
//! lands at most `max_off` bytes before the place; level 2 every pointer that lands before a level-1 pointer, and so on.
//! Chains are the paths from a pointer inside the image down to the place. Each later load of the game keeps only the
//! chains that still reach a place holding the value the user sees.

use serde_json::{json, Value};

/// A pointer found at `from` whose value is at most `max_off` before `to` (a place, or a pointer of the level below).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    pub from: u64,
    pub to: u64,
    /// `to` minus the pointer's value.
    pub off: u64,
}

/// The pointers in `buf` (memory at `base`, 8-byte aligned) that land within `max_off` bytes before one of `targets`
/// (sorted, no duplicates): one link per (pointer, target) pair, at most `cap` links in `out` (false when cut short).
pub fn scan_chunk(buf: &[u8], base: u64, targets: &[u64], max_off: u64, out: &mut Vec<Link>, cap: usize) -> bool {
    if targets.is_empty() {
        return true;
    }
    let (lo, hi) = (targets[0].saturating_sub(max_off), targets[targets.len() - 1]);
    let skip = ((8 - (base % 8)) % 8) as usize;
    let mut i = skip;
    while i + 8 <= buf.len() {
        let v = u64::from_le_bytes(buf[i..i + 8].try_into().unwrap_or_default());
        if v >= lo && v <= hi {
            // The targets at or after v and within max_off of it.
            let mut k = targets.partition_point(|&t| t < v);
            while k < targets.len() && targets[k] - v <= max_off {
                if out.len() >= cap {
                    return false;
                }
                out.push(Link { from: base + i as u64, to: targets[k], off: targets[k] - v });
                k += 1;
            }
        }
        i += 8;
    }
    true
}

/// The targets of the next level: the `from` of every link, sorted, once each.
pub fn next_targets(links: &[Link]) -> Vec<u64> {
    let mut t: Vec<u64> = links.iter().map(|l| l.from).collect();
    t.sort_unstable();
    t.dedup();
    t
}

/// A path from the game's image to a place: the pointer at `image base + base_off`, then `offsets` (the last one is
/// added to the last pointer read to give the place).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Chain {
    pub base_off: u64,
    pub offsets: Vec<u64>,
}

/// The chains to `place` from the levels of a scan (`levels[0]` the links to the place, `levels[1]` the links to
/// level-0 pointers, …) that start inside the image `[image_base, image_base + image_len)`; at most `cap`, shortest
/// first, then by offsets. A pointer inside the image ends a chain there (a longer path through it adds nothing).
pub fn chains(levels: &[Vec<Link>], place: u64, image_base: u64, image_len: u64, cap: usize) -> Vec<Chain> {
    let in_image = |a: u64| a >= image_base && a - image_base < image_len;
    let mut out = Vec::new();
    // Paths as (pointer address, offsets from it to the place), grown one level at a time.
    let mut paths: Vec<(u64, Vec<u64>)> = vec![(place, Vec::new())];
    for level in levels {
        let mut grown = Vec::new();
        for (at, offs) in &paths {
            let lo = level.partition_point(|l| l.to < *at);
            for l in level[lo..].iter().take_while(|l| l.to == *at) {
                let mut o = Vec::with_capacity(offs.len() + 1);
                o.push(l.off);
                o.extend_from_slice(offs);
                if in_image(l.from) {
                    out.push(Chain { base_off: l.from - image_base, offsets: o });
                } else {
                    grown.push((l.from, o));
                }
            }
        }
        // Keep the walk bounded: the paths that go on are cut like the result.
        grown.truncate(cap.saturating_mul(64));
        paths = grown;
        if paths.is_empty() {
            break;
        }
    }
    out.sort_by(|a, b| a.offsets.len().cmp(&b.offsets.len()).then_with(|| a.cmp(b)));
    out.dedup();
    out.truncate(cap);
    out
}

/// Sort a level's links by `to` (then `from`), as `chains` expects.
pub fn sort_level(links: &mut [Link]) {
    links.sort_unstable_by(|a, b| a.to.cmp(&b.to).then(a.from.cmp(&b.from)));
}

/// The place `chain` reaches now, reading pointers with `read` (None when a read fails or a pointer is null).
pub fn resolve(chain: &Chain, image_base: u64, mut read: impl FnMut(u64) -> Option<u64>) -> Option<u64> {
    let (last, inner) = chain.offsets.split_last()?;
    let mut p = read(image_base.checked_add(chain.base_off)?)?;
    for off in inner {
        if p == 0 {
            return None;
        }
        p = read(p.checked_add(*off)?)?;
    }
    if p == 0 {
        return None;
    }
    p.checked_add(*last)
}

/// The chains that still reach a place for which `holds` is true (the value the user sees now), resolving each with
/// `read`; the order is kept.
pub fn keep(chains: &[Chain], image_base: u64, mut read: impl FnMut(u64) -> Option<u64>, mut holds: impl FnMut(u64) -> bool) -> Vec<Chain> {
    chains.iter().filter(|c| resolve(c, image_base, &mut read).is_some_and(&mut holds)).cloned().collect()
}

/// A chain cheat read from a cheat file: write `value` (`kind`) where `chain` leads.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerCheat {
    pub chain: Chain,
    pub kind: String,
    pub value: f64,
}

// The value is a finite number read from JSON: equality is well defined for it.
impl Eq for PointerCheat {}

/// A chain cheat as a mod of MaxPack's own cheat file (other tools cannot read it): while it is on, MaxPack writes
/// `value` (`kind`: "i32", "i16", "f32" or "u8") at the place the chain reaches, every few tenths of a second.
pub fn chain_mod(name: &str, chain: &Chain, kind: &str, value: f64) -> Value {
    json!({
        "name": name,
        "type": "pointer",
        "pointer": {
            "offset": format!("{:X}", chain.base_off),
            "offsets": chain.offsets.iter().map(|o| format!("{o:X}")).collect::<Vec<_>>(),
            "kind": kind,
            "value": value
        }
    })
}

/// A chain cheat read back. None when `m` is not one, or is malformed.
pub fn parse_chain_mod(m: &Value) -> Option<PointerCheat> {
    let p = m.get("pointer")?;
    let hex = |v: &Value| v.as_str().and_then(|s| u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok());
    let base_off = hex(p.get("offset")?)?;
    let offsets: Option<Vec<u64>> = p.get("offsets")?.as_array()?.iter().map(hex).collect();
    let offsets = offsets.filter(|o| !o.is_empty() && o.len() <= 8)?;
    let kind = p.get("kind")?.as_str().filter(|k| matches!(*k, "i32" | "i16" | "f32" | "u8"))?.to_string();
    let value = p.get("value")?.as_f64().filter(|v| v.is_finite())?;
    Some(PointerCheat { chain: Chain { base_off, offsets }, kind, value })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Memory as qwords at addresses.
    fn mem(pairs: &[(u64, u64)]) -> HashMap<u64, u64> {
        pairs.iter().copied().collect()
    }

    fn bytes_at(base: u64, len: usize, m: &HashMap<u64, u64>) -> Vec<u8> {
        let mut b = vec![0u8; len];
        for (&a, &v) in m {
            if a >= base && a + 8 <= base + len as u64 {
                let i = (a - base) as usize;
                b[i..i + 8].copy_from_slice(&v.to_le_bytes());
            }
        }
        b
    }

    #[test]
    fn scan_finds_pointers_just_before_targets() {
        let m = mem(&[(0x1000, 0x5000), (0x1008, 0x4ff0), (0x1010, 0x5008), (0x1018, 0x4000)]);
        let buf = bytes_at(0x1000, 0x20, &m);
        let mut out = Vec::new();
        assert!(scan_chunk(&buf, 0x1000, &[0x5000], 0x100, &mut out, 10));
        assert_eq!(out, vec![Link { from: 0x1000, to: 0x5000, off: 0 }, Link { from: 0x1008, to: 0x5000, off: 0x10 }]);
        // The cap cuts it short.
        let mut few = Vec::new();
        assert!(!scan_chunk(&buf, 0x1000, &[0x5000], 0x100, &mut few, 1));
        assert_eq!(few.len(), 1);
        // A buffer that does not start 8-aligned is read from its first aligned qword.
        let mut odd = Vec::new();
        scan_chunk(&buf[4..], 0x1004, &[0x5000], 0x100, &mut odd, 10);
        assert_eq!(odd, vec![Link { from: 0x1008, to: 0x5000, off: 0x10 }]);
    }

    /// image at 0x400000 (pointer at +0x100 to an object at 0x7000), the object holds at +0x48 a pointer to a
    /// second object at 0x9000, whose +0x2c4 is the place.
    fn world(obj1: u64, obj2: u64) -> HashMap<u64, u64> {
        mem(&[(0x400100, obj1), (obj1 + 0x48, obj2), (obj2 + 0x2c0, 0x0000_0006_0000_0000)])
    }

    fn scan_world(m: &HashMap<u64, u64>, place: u64) -> Vec<Vec<Link>> {
        let regions = [(0x400000u64, 0x1000usize), (0x7000, 0x1000), (0x9000, 0x1000), (0xA000, 0x1000)];
        let mut levels = Vec::new();
        let mut targets = vec![place];
        for _ in 0..4 {
            let mut links = Vec::new();
            for (b, l) in regions {
                scan_chunk(&bytes_at(b, l, m), b, &targets, 0x400, &mut links, 1000);
            }
            sort_level(&mut links);
            targets = next_targets(&links);
            levels.push(links);
        }
        levels
    }

    #[test]
    fn finds_the_chain_from_the_image() {
        let m = world(0x7000, 0x9000);
        let levels = scan_world(&m, 0x92c4);
        let found = chains(&levels, 0x92c4, 0x400000, 0x1000, 10);
        assert!(found.contains(&Chain { base_off: 0x100, offsets: vec![0x48, 0x2c4] }), "{found:?}");
        let read = |a: u64| m.get(&a).copied();
        assert_eq!(resolve(&Chain { base_off: 0x100, offsets: vec![0x48, 0x2c4] }, 0x400000, read), Some(0x92c4));
    }

    #[test]
    fn keep_drops_chains_that_no_longer_reach_the_value() {
        let good = Chain { base_off: 0x100, offsets: vec![0x48, 0x2c4] };
        let bad = Chain { base_off: 0x100, offsets: vec![0x50, 0x2c4] };
        // The game loaded again: both objects moved; the place now holds 12.
        let mut m = world(0xA000, 0x7800);
        m.insert(0x7800 + 0x2c0, 12u64 << 32);
        let read = |a: u64| m.get(&a).copied();
        let value_at = |p: u64| {
            let q = p & !7;
            m.get(&q).map(|v| (v >> ((p - q) * 8)) as u32)
        };
        let kept = keep(&[good.clone(), bad], 0x400000, read, |p| value_at(p) == Some(12));
        assert_eq!(kept, vec![good]);
    }

    #[test]
    fn resolve_refuses_null_and_unreadable() {
        let c = Chain { base_off: 0x100, offsets: vec![0x48, 0x2c4] };
        assert_eq!(resolve(&c, 0x400000, |_| None), None);
        assert_eq!(resolve(&c, 0x400000, |_| Some(0)), None);
        assert_eq!(resolve(&Chain { base_off: 0, offsets: vec![] }, 0x400000, |_| Some(1)), None);
    }

    #[test]
    fn chain_mod_round_trips() {
        let c = Chain { base_off: 0x3a1f28, offsets: vec![0x48, 0x10, 0x2c4] };
        let m = chain_mod("Infinite ammo", &c, "i32", 9.0);
        assert_eq!(m["pointer"]["offsets"][2], "2C4");
        assert_eq!(parse_chain_mod(&m), Some(PointerCheat { chain: c, kind: "i32".to_string(), value: 9.0 }));
        assert_eq!(parse_chain_mod(&json!({"name": "x", "memory": []})), None);
        assert_eq!(parse_chain_mod(&json!({"pointer": {"offset": "1", "offsets": [], "kind": "i32", "value": 1}})), None);
        assert_eq!(parse_chain_mod(&json!({"pointer": {"offset": "1", "offsets": ["8"], "kind": "u64", "value": 1}})), None);
        let one = Chain { base_off: 1, offsets: vec![8] };
        assert_eq!(parse_chain_mod(&chain_mod("Small", &one, "u8", 9.0)), Some(PointerCheat { chain: one, kind: "u8".to_string(), value: 9.0 }));
    }
}
