//! Live cheats (DESIGN.md "Live cheats"): the GoldHEN/etaHEN `.json` cheat files, which file fits a game and
//! version, and the checked writes of one cheat. A cheat is a list of byte patches at offsets from the base
//! of the game's `eboot.bin` (or absolute addresses); switching it on writes each patch's `on` bytes, off
//! writes `off` back. Nothing is written unless every patch first reads exactly the bytes it expects.

use serde_json::Value;

/// One byte patch of a cheat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub offset: u64,
    pub on: Vec<u8>,
    pub off: Vec<u8>,
    /// What must be there before switching on: the file's `expected`, else `off`.
    pub expected: Vec<u8>,
    /// `offset` is an address, not an offset from the base.
    pub absolute: bool,
}

/// One cheat (a "mod" in the file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mod {
    pub name: String,
    /// The file's `hint`, else its `description`, else empty.
    pub hint: String,
    pub patches: Vec<Patch>,
}

/// A parsed cheat file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheatFile {
    pub name: String,
    pub id: String,
    pub version: String,
    /// The module the offsets are from (`eboot.bin` when the file says nothing).
    pub process: String,
    pub credits: Vec<String>,
    pub mods: Vec<Mod>,
}

/// Hex bytes as the files write them: spaces and dashes ignored, either case, optional `0x`.
pub fn hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let t = s.trim();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    let digits: Vec<u8> = t.bytes().filter(|b| !matches!(b, b' ' | b'-' | b'\t')).collect();
    if digits.len() % 2 != 0 {
        return Err(format!("odd number of hex digits in {s:?}"));
    }
    let val = |b: u8| (b as char).to_digit(16).map(|d| d as u8).ok_or_else(|| format!("not hex: {s:?}"));
    digits.chunks(2).map(|p| -> Result<u8, String> { Ok(val(p[0])? << 4 | val(p[1])?) }).collect()
}

fn offset_of(v: &Value) -> Result<u64, String> {
    match v {
        Value::String(s) => {
            let t = s.trim();
            let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
            u64::from_str_radix(t, 16).map_err(|_| format!("bad offset {s:?}"))
        }
        Value::Number(n) => n.as_u64().ok_or_else(|| format!("bad offset {n}")),
        _ => Err("missing offset".into()),
    }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().trim().to_string()
}

fn patch_of(v: &Value) -> Result<Patch, String> {
    let bytes = |k: &str| hex_bytes(v.get(k).and_then(Value::as_str).unwrap_or_default());
    let offset = offset_of(v.get("offset").unwrap_or(&Value::Null))?;
    let (on, off) = (bytes("on")?, bytes("off")?);
    let expected = match v.get("expected").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => hex_bytes(s)?,
        _ => off.clone(),
    };
    if on.is_empty() {
        return Err(format!("empty on bytes at offset {offset:#x}"));
    }
    if off.len() != on.len() || expected.len() != on.len() {
        return Err(format!("on, off and expected differ in length at offset {offset:#x}"));
    }
    let absolute = match v.get("absolute") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    };
    Ok(Patch { offset, on, off, expected, absolute })
}

/// A GoldHEN/etaHEN `.json` cheat file. Every patch must have `on`, `off` (and `expected`, if given) of one length.
pub fn parse_json(src: &str) -> Result<CheatFile, String> {
    let v: Value = serde_json::from_str(src.trim_start_matches('\u{feff}')).map_err(|e| format!("not JSON: {e}"))?;
    let credits = match v.get("credits") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    };
    let mut mods = Vec::new();
    for m in v.get("mods").and_then(Value::as_array).ok_or("no mods")? {
        let mut patches = Vec::new();
        for p in m.get("memory").and_then(Value::as_array).ok_or("a mod without memory")? {
            patches.push(patch_of(p)?);
        }
        if patches.is_empty() {
            return Err(format!("mod {:?} has no patches", text(m, "name")));
        }
        let hint = match text(m, "hint") {
            h if h.is_empty() => text(m, "description"),
            h => h,
        };
        mods.push(Mod { name: text(m, "name"), hint, patches });
    }
    let process = match text(&v, "process") {
        p if p.is_empty() => "eboot.bin".to_string(),
        p => p,
    };
    Ok(CheatFile { name: text(&v, "name"), id: text(&v, "id"), version: text(&v, "version"), process, credits, mods })
}

/// A PS5 content version in its full form: `1.26`, `1.026` and `01.026.000` are all `01.026.000`. A PS4 `XX.YY`
/// (two parts of two digits) is kept as it is. Anything else is returned trimmed.
pub fn norm_version(v: &str) -> String {
    let v = v.trim();
    let parts: Vec<&str> = v.split('.').collect();
    if parts.is_empty() || parts.len() > 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return v.to_string();
    }
    if parts.len() == 2 && parts.iter().all(|p| p.len() == 2) {
        return v.to_string();
    }
    let n = |i: usize| parts.get(i).and_then(|p| p.parse::<u32>().ok()).unwrap_or(0);
    // "1.26" means minor 26, written 026: the parts are numbers, not decimal fractions.
    format!("{:02}.{:03}.{:03}", n(0), n(1), n(2))
}

/// The file name `<TID>_<version>[_<process>].json` (any case) is for this game and version.
pub fn file_matches(file_name: &str, tid: &str, version: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".json") else { return false };
    let mut it = stem.splitn(3, '_');
    let (Some(t), Some(v)) = (it.next(), it.next()) else { return false };
    t.eq_ignore_ascii_case(tid) && norm_version(v) == norm_version(version)
}

/// Where a patch goes for the module base `base`.
pub fn addr(p: &Patch, base: u64) -> u64 {
    if p.absolute {
        p.offset
    } else {
        base.wrapping_add(p.offset)
    }
}

/// One write of a planned switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub addr: u64,
    pub bytes: Vec<u8>,
}

/// What switching a cheat on or off would do, from the bytes now at its patches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// These writes, in order.
    Ready(Vec<Write>),
    /// Already in the asked state: nothing to write.
    Already,
    /// Patch `index` holds `found`, not `wanted`: nothing is written (another version, or the game changed it).
    Mismatch { index: usize, found: Vec<u8>, wanted: Vec<u8> },
}

fn on_bytes(p: &Patch) -> &Vec<u8> {
    &p.on
}
fn off_bytes(p: &Patch) -> &Vec<u8> {
    &p.off
}
fn expected_bytes(p: &Patch) -> &Vec<u8> {
    &p.expected
}

/// Every patch holds what `pick` says.
fn holds(m: &Mod, current: &[Vec<u8>], pick: fn(&Patch) -> &Vec<u8>) -> bool {
    current.len() == m.patches.len() && m.patches.iter().zip(current).all(|(p, c)| pick(p) == c)
}

/// The state of a cheat from the bytes at its patches: Some(true) on, Some(false) off, None neither.
pub fn state(m: &Mod, current: &[Vec<u8>]) -> Option<bool> {
    if holds(m, current, on_bytes) {
        Some(true)
    } else if holds(m, current, expected_bytes) {
        Some(false)
    } else {
        None
    }
}

/// Plans switching `m` on (`on`) or off. `current[i]` is what patch i's address holds now (its `on` length).
pub fn plan(m: &Mod, base: u64, on: bool, current: &[Vec<u8>]) -> Verdict {
    let mismatch = |index: usize, wanted: &Vec<u8>| Verdict::Mismatch {
        index,
        found: current.get(index).cloned().unwrap_or_default(),
        wanted: wanted.clone(),
    };
    let (target, before): (fn(&Patch) -> &Vec<u8>, fn(&Patch) -> &Vec<u8>) =
        if on { (on_bytes, expected_bytes) } else { (off_bytes, on_bytes) };
    if holds(m, current, target) {
        return Verdict::Already;
    }
    for (i, p) in m.patches.iter().enumerate() {
        if current.get(i) != Some(before(p)) {
            return mismatch(i, before(p));
        }
    }
    Verdict::Ready(m.patches.iter().map(|p| Write { addr: addr(p, base), bytes: target(p).clone() }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "name": "Example Game", "id": "PPSA00001", "version": "02.002.000", "process": "eboot.bin",
      "credits": ["someone", "someone else"],
      "mods": [
        { "name": "Two patches", "type": "checkbox", "hint": "first hint", "description": "ignored",
          "memory": [
            { "offset": "23A2C0D", "on": "9090", "off": "FFC9", "expected": "FFC9", "absolute": false },
            { "offset": "0x10", "on": "01 02", "off": "03-04" } ] },
        { "name": "Flag", "description": "only a description",
          "memory": [ { "offset": "4D06F68", "on": "01", "off": "00", "expected": "00" } ] }
      ] }"#;

    #[test]
    fn parses_sample() {
        let f = parse_json(SAMPLE).unwrap();
        assert_eq!((f.id.as_str(), f.version.as_str(), f.process.as_str()), ("PPSA00001", "02.002.000", "eboot.bin"));
        assert_eq!(f.credits.len(), 2);
        assert_eq!(f.mods.len(), 2);
        let p = &f.mods[0].patches[0];
        assert_eq!(p.offset, 0x23A2C0D);
        assert_eq!(p.on, vec![0x90, 0x90]);
        assert_eq!(p.expected, p.off);
        assert_eq!(f.mods[0].hint, "first hint");
        assert_eq!(f.mods[1].hint, "only a description");
    }

    #[test]
    fn expected_defaults_to_off() {
        let f = parse_json(SAMPLE).unwrap();
        let p = &f.mods[0].patches[1];
        assert_eq!((p.offset, p.on.clone(), p.off.clone(), p.expected.clone()), (0x10, vec![1, 2], vec![3, 4], vec![3, 4]));
        assert!(!p.absolute);
    }

    #[test]
    fn rejects_len_mismatch() {
        let bad = r#"{"mods":[{"name":"x","memory":[{"offset":"1","on":"9090","off":"FF"}]}]}"#;
        assert!(parse_json(bad).is_err());
        let bad = r#"{"mods":[{"name":"x","memory":[{"offset":"1","on":"90","off":"FF","expected":"FFFF"}]}]}"#;
        assert!(parse_json(bad).is_err());
        let bad = r#"{"mods":[{"name":"x","memory":[{"offset":"1","on":"","off":""}]}]}"#;
        assert!(parse_json(bad).is_err());
    }

    #[test]
    fn hex_spaces_and_dashes() {
        assert_eq!(hex_bytes("90 90-ff").unwrap(), vec![0x90, 0x90, 0xff]);
        assert_eq!(hex_bytes("0xAbCd").unwrap(), vec![0xab, 0xcd]);
    }

    #[test]
    fn hex_odd_refused() {
        assert!(hex_bytes("909").is_err());
        assert!(hex_bytes("zz").is_err());
    }

    #[test]
    fn norm_versions() {
        assert_eq!(norm_version("1.26"), "01.026.000");
        assert_eq!(norm_version("1.026.000"), "01.026.000");
        assert_eq!(norm_version("02.002.000"), "02.002.000");
        assert_eq!(norm_version("01.05"), "01.05");
        assert_eq!(norm_version(" x1 "), "x1");
    }

    #[test]
    fn matches_names() {
        assert!(file_matches("PPSA07642_02.002.000.json", "PPSA07642", "02.002.000"));
        assert!(file_matches("ppsa07642_2.2.json", "PPSA07642", "02.002.000"));
        assert!(file_matches("PPSA07642_02.002.000_eboot.bin.json", "PPSA07642", "02.002.000"));
        assert!(!file_matches("PPSA07642_01.000.000.json", "PPSA07642", "02.002.000"));
        assert!(!file_matches("PPSA07643_02.002.000.json", "PPSA07642", "02.002.000"));
        assert!(!file_matches("PPSA07642_02.002.000.shn", "PPSA07642", "02.002.000"));
    }

    fn two() -> Mod {
        parse_json(SAMPLE).unwrap().mods.remove(0)
    }

    #[test]
    fn plan_on_ready() {
        let m = two();
        let v = plan(&m, 0x1000, true, &[vec![0xFF, 0xC9], vec![3, 4]]);
        assert_eq!(
            v,
            Verdict::Ready(vec![Write { addr: 0x1000 + 0x23A2C0D, bytes: vec![0x90, 0x90] }, Write { addr: 0x1010, bytes: vec![1, 2] }])
        );
        assert_eq!(state(&m, &[vec![0xFF, 0xC9], vec![3, 4]]), Some(false));
    }

    #[test]
    fn plan_on_already() {
        let m = two();
        assert_eq!(plan(&m, 0, true, &[vec![0x90, 0x90], vec![1, 2]]), Verdict::Already);
        assert_eq!(state(&m, &[vec![0x90, 0x90], vec![1, 2]]), Some(true));
    }

    #[test]
    fn plan_on_mismatch_reports_first() {
        let m = two();
        let v = plan(&m, 0, true, &[vec![0xFF, 0xC9], vec![9, 9]]);
        assert_eq!(v, Verdict::Mismatch { index: 1, found: vec![9, 9], wanted: vec![3, 4] });
        assert_eq!(state(&m, &[vec![0xFF, 0xC9], vec![9, 9]]), None);
        // A read that came back short (or not at all) is a mismatch, never a write.
        assert!(matches!(plan(&m, 0, true, &[vec![0xFF, 0xC9]]), Verdict::Mismatch { index: 1, .. }));
    }

    #[test]
    fn plan_off_ready() {
        let m = two();
        let v = plan(&m, 0x1000, false, &[vec![0x90, 0x90], vec![1, 2]]);
        assert_eq!(
            v,
            Verdict::Ready(vec![Write { addr: 0x1000 + 0x23A2C0D, bytes: vec![0xFF, 0xC9] }, Write { addr: 0x1010, bytes: vec![3, 4] }])
        );
        assert_eq!(plan(&m, 0x1000, false, &[vec![0xFF, 0xC9], vec![3, 4]]), Verdict::Already);
    }

    #[test]
    fn plan_absolute_ignores_base() {
        let src = r#"{"mods":[{"name":"x","memory":[{"offset":"8000","on":"01","off":"00","absolute":true}]}]}"#;
        let m = parse_json(src).unwrap().mods.remove(0);
        assert_eq!(plan(&m, 0x1000, true, &[vec![0]]), Verdict::Ready(vec![Write { addr: 0x8000, bytes: vec![1] }]));
    }
}
