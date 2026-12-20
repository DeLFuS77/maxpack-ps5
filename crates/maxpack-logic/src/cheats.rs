//! Live cheats (DESIGN.md "Live cheats"): the GoldHEN/etaHEN `.json` and `.shn` cheat files, which file fits a
//! game and version (and which files of a cheat collection's index do), and the checked writes of one cheat. A cheat is a list of byte patches at offsets from the base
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
    /// A chain cheat of MaxPack's own (`crate::pointers`): no patches, a value written through a pointer chain.
    pub pointer: Option<crate::pointers::PointerCheat>,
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

fn offset_str(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    u64::from_str_radix(t, 16).map_err(|_| format!("bad offset {s:?}"))
}

fn offset_of(v: &Value) -> Result<u64, String> {
    match v {
        Value::String(s) => offset_str(s),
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
        if m.get("pointer").is_some() {
            let p = crate::pointers::parse_chain_mod(m).ok_or_else(|| format!("mod {:?}: a bad pointer chain", text(m, "name")))?;
            mods.push(Mod { name: text(m, "name"), hint: text(m, "hint"), patches: Vec::new(), pointer: Some(p) });
            continue;
        }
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
        mods.push(Mod { name: text(m, "name"), hint, patches, pointer: None });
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

/// The title id and version a cheat file's name `<TID>_<version>[_<more>].json` (or `.shn`) carries, lower case.
fn name_parts(file_name: &str) -> Option<(String, String)> {
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".json").or_else(|| lower.strip_suffix(".shn"))?;
    let mut it = stem.splitn(3, '_');
    Some((it.next()?.to_string(), it.next()?.to_string()))
}

/// The file name `<TID>_<version>[_<process>].json` or `.shn` (any case) is for this game and version.
pub fn file_matches(file_name: &str, tid: &str, version: &str) -> bool {
    name_parts(file_name).is_some_and(|(t, v)| t.eq_ignore_ascii_case(tid) && norm_version(&v) == norm_version(version))
}

/// A cheat file name MaxPack keeps or fetches: `.json` or `.shn`, letters, digits, `_`, `.`, `-` only, no leading
/// dot, at most 128 bytes. Nothing in it can leave the cheats folder.
pub fn safe_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.len() <= 128
        && (lower.ends_with(".json") || lower.ends_with(".shn"))
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// A cheat file of either kind, by its name's extension.
pub fn parse_file(file_name: &str, bytes: &[u8]) -> Result<CheatFile, String> {
    if file_name.to_ascii_lowercase().ends_with(".shn") {
        return parse_shn(bytes);
    }
    parse_json(std::str::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string())?)
}

/// The text of a `.shn`: UTF-16 when it starts with a byte-order mark, else UTF-8 (files that declare utf-16 in
/// their XML header are often plain ASCII).
fn shn_text(bytes: &[u8]) -> Result<String, String> {
    let utf16 = |be: bool| {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
            .collect();
        String::from_utf16(&units).map_err(|_| "bad UTF-16 text".to_string())
    };
    match bytes {
        [0xFF, 0xFE, ..] => utf16(false),
        [0xFE, 0xFF, ..] => utf16(true),
        _ => std::str::from_utf8(bytes)
            .map(|s| s.trim_start_matches('\u{feff}').to_string())
            .map_err(|_| "not UTF-8 or UTF-16 text".to_string()),
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Each element `<name ...>inner</name>` (or `<name .../>`, inner empty) in `s`, as (start tag, inner text). Enough
/// for the Trainer XML of `.shn` files: no CDATA, no comments with tags in them, no `>` inside attribute values.
fn elements<'a>(s: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = s[at..].find(&open) {
        let start = at + i;
        let after = start + open.len();
        if !s[after..].chars().next().is_some_and(|c| c.is_whitespace() || c == '>' || c == '/') {
            at = after;
            continue;
        }
        let Some(gt) = s[after..].find('>') else { break };
        let tag = &s[start..after + gt];
        let body = after + gt + 1;
        if tag.ends_with('/') {
            out.push((tag, ""));
            at = body;
            continue;
        }
        let Some(j) = s[body..].find(&close) else { break };
        out.push((tag, &s[body..body + j]));
        at = body + j + close.len();
    }
    out
}

/// The unescaped, trimmed inner text of the first `<name>` in `s`, or empty.
fn inner(s: &str, name: &str) -> String {
    elements(s, name).first().map(|(_, t)| unescape(t.trim())).unwrap_or_default()
}

/// The unescaped value of attribute `name` in start tag `tag`, or empty.
fn attr(tag: &str, name: &str) -> String {
    let mut from = 0;
    while let Some(i) = tag[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        if !tag[..at].chars().last().is_some_and(char::is_whitespace) {
            continue;
        }
        let Some(rest) = tag[from..].trim_start().strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
        if let Some(end) = rest[1..].find(q) {
            return unescape(&rest[1..1 + end]);
        }
    }
    String::new()
}

/// A `.shn` cheat file (the Trainer XML of PS4 Cheater): `<Trainer Game Moder Cusa Version Process>` with
/// `<Cheat Text Description>` elements of `<Cheatline>` patches (`Offset` hex, `ValueOn`/`ValueOff` with dashes,
/// optional `Absolute`). A line with an empty value is skipped, as etaHEN does, and so is a cheat left without lines;
/// `Section` is not used (etaHEN rebases every line on the module base too).
pub fn parse_shn(bytes: &[u8]) -> Result<CheatFile, String> {
    let text = shn_text(bytes)?;
    let Some(&(trainer, body)) = elements(&text, "Trainer").first() else {
        return Err("no Trainer element".into());
    };
    let mut mods = Vec::new();
    for (tag, inside) in elements(body, "Cheat") {
        let mut patches = Vec::new();
        for (_, line) in elements(inside, "Cheatline") {
            let (on, off) = (hex_bytes(&inner(line, "ValueOn"))?, hex_bytes(&inner(line, "ValueOff"))?);
            if on.is_empty() || off.is_empty() {
                continue;
            }
            let offset = offset_str(&inner(line, "Offset"))?;
            if on.len() != off.len() {
                return Err(format!("ValueOn and ValueOff differ in length at offset {offset:#x}"));
            }
            let a = inner(line, "Absolute");
            let absolute = a.eq_ignore_ascii_case("true") || a == "1";
            patches.push(Patch { offset, on, expected: off.clone(), off, absolute });
        }
        if !patches.is_empty() {
            mods.push(Mod { name: attr(tag, "Text"), hint: attr(tag, "Description"), patches, pointer: None });
        }
    }
    if mods.is_empty() {
        return Err("no cheats with patches".into());
    }
    let process = match attr(trainer, "Process") {
        p if p.is_empty() => "eboot.bin".to_string(),
        p => p,
    };
    let moder = attr(trainer, "Moder");
    Ok(CheatFile {
        name: attr(trainer, "Game"),
        id: attr(trainer, "Cusa"),
        version: attr(trainer, "Version"),
        process,
        credits: if moder.is_empty() { Vec::new() } else { vec![moder] },
        mods,
    })
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn dashed(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join("-")
}

fn spaced(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

/// A cheat file as a `.shn` (the Trainer XML `parse_shn` reads), UTF-8. What `.shn` cannot hold is left out: an
/// `expected` other than `off`, every credit but the first (`Moder`), and MaxPack's own chain cheats.
pub fn to_shn(f: &CheatFile) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    out += &format!(
        "<Trainer Game=\"{}\" Moder=\"{}\" Cusa=\"{}\" Version=\"{}\" Process=\"{}\">\n",
        escape(&f.name),
        escape(f.credits.first().map(String::as_str).unwrap_or_default()),
        escape(&f.id),
        escape(&f.version),
        escape(&f.process)
    );
    for m in f.mods.iter().filter(|m| m.pointer.is_none()) {
        out += &format!("  <Cheat Text=\"{}\" Description=\"{}\">\n", escape(&m.name), escape(&m.hint));
        for p in &m.patches {
            out += &format!(
                "    <Cheatline>\n      <Offset>{:X}</Offset>\n      <Section>0</Section>\n      <ValueOn>{}</ValueOn>\n      <ValueOff>{}</ValueOff>\n",
                p.offset,
                dashed(&p.on),
                dashed(&p.off)
            );
            if p.absolute {
                out += "      <Absolute>true</Absolute>\n";
            }
            out += "    </Cheatline>\n";
        }
        out += "  </Cheat>\n";
    }
    out += "</Trainer>\n";
    out
}

/// A cheat file as a GoldHEN/etaHEN `.json` (what `parse_json` reads): one checkbox mod per cheat.
pub fn to_json(f: &CheatFile) -> String {
    let mods: Vec<Value> = f
        .mods
        .iter()
        .map(|m| {
            if let Some(p) = &m.pointer {
                let mut v = crate::pointers::chain_mod(&m.name, &p.chain, &p.kind, p.value);
                if !m.hint.is_empty() {
                    v["hint"] = Value::String(m.hint.clone());
                }
                return v;
            }
            let memory: Vec<Value> = m
                .patches
                .iter()
                .map(|p| {
                    let mut v = serde_json::json!({"offset": format!("{:X}", p.offset), "on": spaced(&p.on), "off": spaced(&p.off)});
                    if p.expected != p.off {
                        v["expected"] = Value::String(spaced(&p.expected));
                    }
                    if p.absolute {
                        v["absolute"] = Value::Bool(true);
                    }
                    v
                })
                .collect();
            let mut v = serde_json::json!({"name": m.name, "type": "checkbox", "memory": memory});
            if !m.hint.is_empty() {
                v["hint"] = Value::String(m.hint.clone());
            }
            v
        })
        .collect();
    let v = serde_json::json!({"name": f.name, "id": f.id, "version": f.version, "process": f.process, "credits": f.credits, "mods": mods});
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

/// The download name of cheat file `name` written as `ext` (`json` or `shn`): its stem with the new extension.
pub fn export_name(name: &str, ext: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let stem = if lower.ends_with(".json") { &name[..name.len() - 5] } else if lower.ends_with(".shn") { &name[..name.len() - 4] } else { name };
    format!("{stem}.{ext}")
}

/// A file a cheat collection's index (`json.txt`, `shn.txt`: lines `<file>=<game name>`) lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub file: String,
    pub game: String,
}

/// The files of a collection index for `tid` and `version`, and the other versions it has for `tid` (normalised,
/// sorted, once each). Only names `safe_file_name` accepts: never `.mc4`, never a path.
pub fn index_for(index: &str, tid: &str, version: &str) -> (Vec<IndexEntry>, Vec<String>) {
    let (mut fits, mut others) = (Vec::new(), Vec::new());
    for line in index.lines() {
        let Some((file, game)) = line.trim().split_once('=') else { continue };
        let file = file.trim();
        let Some((t, v)) = name_parts(file).filter(|_| safe_file_name(file)) else { continue };
        if !t.eq_ignore_ascii_case(tid) {
            continue;
        }
        if norm_version(&v) == norm_version(version) {
            fits.push(IndexEntry { file: file.to_string(), game: game.trim().to_string() });
        } else {
            others.push(norm_version(&v));
        }
    }
    others.sort();
    others.dedup();
    (fits, others)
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
        assert!(file_matches("PPSA07642_02.002.000.shn", "PPSA07642", "02.002.000"));
        assert!(file_matches("CUSA00031_01.00_2.shn", "CUSA00031", "01.00"));
        assert!(!file_matches("PPSA07642_02.002.000.mc4", "PPSA07642", "02.002.000"));
    }

    const SHN: &str = r#"<?xml version="1.0" encoding="utf-16"?>
<Trainer xmlns:xsd="http://www.w3.org/2001/XMLSchema" Game="Example &amp; Co" Moder="someone" Cusa="CUSA00001" Version="01.04" Process="eboot.bin">
  <Genres Name="Action" />
  <Items />
  <Cheat Text="Infinite HP" Description="keeps &quot;HP&quot; full">
    <Cheatline>
      <Offset>43858AA</Offset>
      <Section>0</Section>
      <ValueOn>C5-FA-11</ValueOn>
      <ValueOff>C5-FA-51</ValueOff>
    </Cheatline>
    <Cheatline>
      <Offset>10</Offset>
      <Section>0</Section>
      <ValueOn>90</ValueOn>
      <ValueOff>74</ValueOff>
      <Absolute>true</Absolute>
    </Cheatline>
  </Cheat>
  <Cheat Text="Empty" Description="">
    <Cheatline><Offset>20</Offset><Section>0</Section><ValueOn></ValueOn><ValueOff></ValueOff></Cheatline>
  </Cheat>
</Trainer>"#;

    #[test]
    fn parses_shn() {
        let f = parse_shn(SHN.as_bytes()).unwrap();
        assert_eq!((f.name.as_str(), f.id.as_str(), f.version.as_str(), f.process.as_str()), ("Example & Co", "CUSA00001", "01.04", "eboot.bin"));
        assert_eq!(f.credits, vec!["someone".to_string()]);
        assert_eq!(f.mods.len(), 1, "a cheat whose lines are all empty is skipped");
        let m = &f.mods[0];
        assert_eq!((m.name.as_str(), m.hint.as_str()), ("Infinite HP", "keeps \"HP\" full"));
        assert_eq!(m.patches[0], Patch { offset: 0x43858AA, on: vec![0xC5, 0xFA, 0x11], off: vec![0xC5, 0xFA, 0x51], expected: vec![0xC5, 0xFA, 0x51], absolute: false });
        assert!(m.patches[1].absolute);
    }

    #[test]
    fn parses_shn_utf16() {
        for be in [false, true] {
            let mut b = if be { vec![0xFE, 0xFF] } else { vec![0xFF, 0xFE] };
            for u in SHN.encode_utf16() {
                b.extend_from_slice(&if be { u.to_be_bytes() } else { u.to_le_bytes() });
            }
            assert_eq!(parse_shn(&b).unwrap(), parse_shn(SHN.as_bytes()).unwrap());
        }
    }

    #[test]
    fn shn_refused() {
        assert!(parse_shn(b"<NotATrainer/>").is_err());
        assert!(parse_shn(b"<Trainer Game=\"x\"></Trainer>").is_err(), "no cheats");
        let odd = b"<Trainer><Cheat Text=\"x\"><Cheatline><Offset>1</Offset><ValueOn>90-90</ValueOn><ValueOff>74</ValueOff></Cheatline></Cheat></Trainer>";
        assert!(parse_shn(odd).is_err(), "on and off of different lengths");
    }

    #[test]
    fn parse_file_by_extension() {
        assert_eq!(parse_file("A_1.shn", SHN.as_bytes()).unwrap().mods.len(), 1);
        assert_eq!(parse_file("A_1.json", SAMPLE.as_bytes()).unwrap().mods.len(), 2);
        assert!(parse_file("A_1.json", SHN.as_bytes()).is_err());
    }

    #[test]
    fn safe_names() {
        assert!(safe_file_name("PPSA07642_02.002.000.json"));
        assert!(safe_file_name("CUSA00031_01.00_2.shn"));
        assert!(!safe_file_name("../x.json"));
        assert!(!safe_file_name("a/b.json"));
        assert!(!safe_file_name(".hidden.json"));
        assert!(!safe_file_name("CUSA00002_01.00.mc4"));
        assert!(!safe_file_name(&format!("{}.json", "a".repeat(124))));
    }

    #[test]
    fn index_picks_game_and_version() {
        let idx = "PPSA07642_02.002.000.json=The Game\r\nPPSA07642_1.0.json=The Game\nPPSA07642_02.002.000.mc4=The Game\n\
                   PPSA07643_02.002.000.json=Other\n../PPSA07642_02.002.000.json=bad\nnot a line\nppsa07642_2.2_eboot.bin.shn=x\n";
        let (fits, others) = index_for(idx, "PPSA07642", "02.002.000");
        let names: Vec<&str> = fits.iter().map(|e| e.file.as_str()).collect();
        assert_eq!(names, vec!["PPSA07642_02.002.000.json", "ppsa07642_2.2_eboot.bin.shn"]);
        assert_eq!(fits[0].game, "The Game");
        assert_eq!(others, vec!["01.000.000".to_string()]);
        // a collection that names a file with a mark after the version
        let (fits, others) = index_for("PPSA07642_02.002.000_aaaedc4c.json=A\nPPSA07642_01.003.000_0f0f0f0f.json=A\n", "PPSA07642", "2.2");
        assert_eq!(fits.len(), 1);
        assert_eq!(fits[0].file, "PPSA07642_02.002.000_aaaedc4c.json");
        assert_eq!(others, vec!["01.003.000".to_string()]);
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
    #[test]
    fn shn_and_json_round_trip() {
        let f = parse_shn(SHN.as_bytes()).unwrap();
        assert_eq!(parse_shn(to_shn(&f).as_bytes()).unwrap(), f);
        assert_eq!(parse_json(&to_json(&f)).unwrap(), f);
        let mut g = f.clone();
        g.name = "A <b> & \"c\" 'd'".into();
        g.mods[0].patches[0].expected = vec![0, 0, 0];
        assert_eq!(parse_json(&to_json(&g)).unwrap(), g, "json keeps expected");
        let back = parse_shn(to_shn(&g).as_bytes()).unwrap();
        assert_eq!(back.name, g.name);
        assert_eq!(back.mods[0].patches[0].expected, g.mods[0].patches[0].off, "shn has no expected");
    }

    #[test]
    fn export_names() {
        assert_eq!(export_name("PPSA07642_02.002.000_finder.json", "shn"), "PPSA07642_02.002.000_finder.shn");
        assert_eq!(export_name("CUSA00031_01.00_2.SHN", "json"), "CUSA00031_01.00_2.json");
    }

    #[test]
    fn chain_cheats_read_and_export() {
        let src = r#"{"name":"G","id":"PPSA07642","version":"02.002.000","process":"eboot.bin","credits":["x"],"mods":[
            {"name":"Patch","type":"checkbox","memory":[{"offset":"10","on":"90","off":"74"}]},
            {"name":"Ammo","type":"pointer","pointer":{"offset":"3A1F28","offsets":["48","2C4"],"kind":"i32","value":9}}]}"#;
        let f = parse_json(src).unwrap();
        let p = f.mods[1].pointer.as_ref().unwrap();
        assert_eq!((p.chain.base_off, p.chain.offsets.clone(), p.kind.as_str(), p.value), (0x3a1f28, vec![0x48, 0x2c4], "i32", 9.0));
        assert!(f.mods[1].patches.is_empty());
        assert_eq!(parse_json(&to_json(&f)).unwrap(), f, "json keeps chain cheats");
        let shn = parse_shn(to_shn(&f).as_bytes()).unwrap();
        assert_eq!(shn.mods.len(), 1, "shn leaves chain cheats out");
        let bad = src.replace("\"offsets\":[\"48\",\"2C4\"]", "\"offsets\":[]");
        assert!(parse_json(&bad).is_err());
    }

}
