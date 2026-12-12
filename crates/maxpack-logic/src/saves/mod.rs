//! Save backups (src/saves.rs, DESIGN.md "Saves"): the names of a `.mpsave`, its manifest, a save's param.sfo
//! fields, and the list of a user's saves from savedata.db's rows and the images on disk.
pub mod zip;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A `.mpsave`'s kind: the image as it is (restores only to this console and user), or the files inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Encrypted,
    Decrypted,
}

impl Kind {
    /// The last letter of the file name: `x` (exact) or `o` (open).
    pub fn letter(self) -> char {
        match self {
            Kind::Encrypted => 'x',
            Kind::Decrypted => 'o',
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Encrypted => "encrypted",
            Kind::Decrypted => "decrypted",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "encrypted" => Some(Kind::Encrypted),
            "decrypted" => Some(Kind::Decrypted),
            _ => None,
        }
    }
}

/// (year, month, day, hour, minute, second) of a Unix time, UTC (days from civil, H. Hinnant).
pub fn civil(unix: i64) -> (u32, u32, u32, u32, u32, u32) {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as u32, m as u32, d as u32, (secs / 3600) as u32, (secs % 3600 / 60) as u32, (secs % 60) as u32)
}

/// ISO 8601 UTC, to the second: `2025-12-07T09:33:20Z`.
pub fn iso(unix: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(unix);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// `<TITLEID>_<dir>_<uid>_<YYYYMMDD-hhmmss>_<x|o>.mpsave`: the title id, never the game's name.
pub fn backup_name(title_id: &str, dir: &str, uid: u32, unix: i64, kind: Kind) -> String {
    let (y, mo, d, h, mi, s) = civil(unix);
    format!("{title_id}_{dir}_{uid:08x}_{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}_{}.mpsave", kind.letter())
}

/// What a backup is written as until it is whole.
pub fn part_name(final_name: &str) -> String {
    format!("{final_name}.part")
}

/// A finished backup's file name, safe to serve: 1 to 200 bytes of `[A-Za-z0-9_.-]`, no leading dot, no `..`,
/// ending in `.mpsave`.
pub fn is_backup_name(name: &str) -> bool {
    (8..=200).contains(&name.len())
        && name.ends_with(".mpsave")
        && !name.starts_with('.')
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// A title id: four capitals and five digits (`PPSA01325`, `CUSA00001`).
pub fn valid_title_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 9 && b[..4].iter().all(u8::is_ascii_uppercase) && b[4..].iter().all(u8::is_ascii_digit)
}

/// A save's directory name: 1 to 32 of `[A-Za-z0-9_-]`.
pub fn valid_dir(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// A PS4 title (`CUSA`): its saves are listed, backed up later (another key and image layout).
/// A PS4 save's sealed key file beside its image: `<dir>.bin` (the image is `sdimg_<dir>`).
pub fn key_name(dir: &str) -> String {
    format!("{dir}.bin")
}

pub fn is_ps4(title_id: &str) -> bool {
    title_id.starts_with("CUSA")
}

/// One row of savedata.db's `savedata` table, as `ps5/saves.c` gives it (columns as read on 13.60).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DbRow {
    pub title_id: String,
    pub dir_name: String,
    pub main_title: String,
    pub sub_title: String,
    pub detail: String,
    pub is_broken: i64,
    pub fake_broken: i64,
    pub blocks: i64,
    pub size_kib: i64,
    pub mtime: String,
    pub account_id: i64,
    pub user_id: i64,
    pub game_title_id: String,
    pub system_blocks: i64,
}

/// An image file found in a user's `savedata_prospero/<title>/`: the name after `sdimg_`, its size and mtime.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub title_id: String,
    pub dir: String,
    pub size: u64,
    pub mtime: i64,
}

/// One save of a user, as the page lists it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SaveEntry {
    pub title_id: String,
    pub dir: String,
    pub main_title: String,
    pub sub_title: String,
    /// The image's size (None: no image on disk).
    pub size: Option<u64>,
    pub mtime: Option<i64>,
    /// savedata.db marks it broken (`is_broken` or `fake_broken`).
    pub broken: bool,
    /// An image with no row in savedata.db.
    pub orphan: bool,
    /// The system's own spare copy (`sdimg_sce_bu_<dir>`) is there.
    pub has_bu: bool,
    /// The row's account id, 16 hex digits.
    pub account_id: Option<String>,
    pub ps4: bool,
}

/// The system keeps a spare copy of each image as `sce_bu_<dir>`.
const BU: &str = "sce_bu_";

/// A user's saves: every row and every image (spare copies folded into their save), sorted by title and dir.
pub fn merge(rows: &[DbRow], images: &[Image]) -> Vec<SaveEntry> {
    let mut out: Vec<SaveEntry> = Vec::new();
    let find = |out: &Vec<SaveEntry>, t: &str, d: &str| out.iter().position(|e| e.title_id == t && e.dir == d);
    for r in rows {
        if find(&out, &r.title_id, &r.dir_name).is_some() {
            continue;
        }
        out.push(SaveEntry {
            title_id: r.title_id.clone(),
            dir: r.dir_name.clone(),
            main_title: r.main_title.clone(),
            sub_title: r.sub_title.clone(),
            size: None,
            mtime: None,
            broken: r.is_broken != 0 || r.fake_broken != 0,
            orphan: false,
            has_bu: false,
            account_id: Some(format!("{:016X}", r.account_id as u64)),
            ps4: is_ps4(&r.title_id),
        });
    }
    let (spares, mains): (Vec<&Image>, Vec<&Image>) = images.iter().partition(|i| i.dir.starts_with(BU));
    for i in mains {
        match find(&out, &i.title_id, &i.dir) {
            Some(k) => {
                out[k].size = Some(i.size);
                out[k].mtime = Some(i.mtime);
            }
            None => out.push(SaveEntry {
                title_id: i.title_id.clone(),
                dir: i.dir.clone(),
                main_title: String::new(),
                sub_title: String::new(),
                size: Some(i.size),
                mtime: Some(i.mtime),
                broken: false,
                orphan: true,
                has_bu: false,
                account_id: None,
                ps4: is_ps4(&i.title_id),
            }),
        }
    }
    for s in spares {
        if let Some(k) = find(&out, &s.title_id, &s.dir[BU.len()..]) {
            out[k].has_bu = true;
        }
    }
    out.sort_by(|a, b| (&a.title_id, &a.dir).cmp(&(&b.title_id, &b.dir)));
    out
}

/// One file in a backup: where it is in the zip, and what it was.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FileMeta {
    pub path: String,
    pub size: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub sha256: String,
}

/// What `manifest.json` says about a backup (written as the zip's last entry, once every file's hash is known).
#[derive(Debug, Clone)]
pub struct Manifest {
    pub kind: Kind,
    pub title_id: String,
    pub dir_name: String,
    pub uid: u32,
    pub account_id: Option<i64>,
    pub db_row: Option<DbRow>,
    pub fw: String,
    /// An anonymous id of the console (a hash), never a serial number.
    pub console: String,
    pub created: i64,
    pub maxpack: String,
    pub files: Vec<FileMeta>,
    /// Paths inside the save left out (not a safe zip name, or unreadable), with why.
    pub skipped: Vec<String>,
}

pub fn manifest_json(m: &Manifest) -> Value {
    json!({
        "format": 1,
        "kind": m.kind.as_str(),
        "title_id": m.title_id,
        "dir_name": m.dir_name,
        "uid": format!("{:08x}", m.uid),
        "account_id": m.account_id.map(|a| format!("{:016X}", a as u64)),
        "db_row": m.db_row,
        "fw": m.fw,
        "console": m.console,
        "created": iso(m.created),
        "maxpack": m.maxpack,
        "files": m.files,
        "skipped": m.skipped,
    })
}

/// A param.sfo value by its format: 0x0204 text, 0x0404 a 32-bit integer, 0x0004 raw bytes.
#[derive(Debug, Clone, PartialEq)]
pub enum SfoValue {
    Text(String),
    Int(u32),
    Bytes(Vec<u8>),
}

/// The fields of a param.sfo (`\0PSF`); None when it is not one or an offset falls outside it. At most 256.
pub fn sfo_fields(b: &[u8]) -> Option<Vec<(String, SfoValue)>> {
    let u16at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let u32at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    if b.get(..4)? != b"\0PSF" {
        return None;
    }
    let keys = u32at(8)? as usize;
    let data = u32at(12)? as usize;
    let count = u32at(16)? as usize;
    if count > 256 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let e = 20 + i * 16;
        let koff = usize::from(u16at(e)?);
        let fmt = u16at(e + 2)?;
        let len = u32at(e + 4)? as usize;
        let doff = u32at(e + 12)? as usize;
        let kstart = keys.checked_add(koff)?;
        let kbytes = b.get(kstart..)?;
        let key = std::str::from_utf8(&kbytes[..kbytes.iter().position(|&c| c == 0)?]).ok()?.to_string();
        let vstart = data.checked_add(doff)?;
        let v = b.get(vstart..vstart.checked_add(len)?)?;
        let val = match fmt {
            0x0204 => SfoValue::Text(String::from_utf8_lossy(v.split(|&c| c == 0).next().unwrap_or(&[])).into_owned()),
            0x0404 if len == 4 => SfoValue::Int(u32::from_le_bytes([v[0], v[1], v[2], v[3]])),
            _ => SfoValue::Bytes(v.to_vec()),
        };
        out.push((key, val));
    }
    Some(out)
}

/// The account id a param.sfo carries (`ACCOUNT_ID`, 8 bytes little-endian).
pub fn sfo_account_id(fields: &[(String, SfoValue)]) -> Option<u64> {
    fields.iter().find_map(|(k, v)| match v {
        SfoValue::Bytes(b) if k == "ACCOUNT_ID" && b.len() == 8 => Some(u64::from_le_bytes(b[..8].try_into().ok()?)),
        _ => None,
    })
}

/// What a restore needs from a backup's `manifest.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadManifest {
    pub kind: Kind,
    pub title_id: String,
    pub dir_name: String,
    pub uid: u32,
    pub console: String,
    /// The account the save is of (`account_id`, 16 hex digits), when the manifest has it.
    pub account_id: Option<i64>,
    /// (path in the zip, size, mode, sha256).
    pub files: Vec<(String, u64, u32, String)>,
    /// What the backup left out (a restore of an open backup that left files out is refused).
    pub skipped: Vec<String>,
}

/// Reads a `manifest.json` of format 1.
pub fn parse_manifest(bytes: &[u8]) -> Result<ReadManifest, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| format!("manifest.json: {e}"))?;
    if v["format"].as_u64() != Some(1) {
        return Err("manifest.json: not format 1".into());
    }
    let s = |k: &str| v[k].as_str().map(str::to_string).ok_or_else(|| format!("manifest.json: no {k}"));
    let kind = Kind::parse(&s("kind")?).ok_or("manifest.json: bad kind")?;
    let (title_id, dir_name) = (s("title_id")?, s("dir_name")?);
    if !valid_title_id(&title_id) || !valid_dir(&dir_name) {
        return Err("manifest.json: bad title_id or dir_name".into());
    }
    let uid_s = s("uid")?;
    let uid = u32::from_str_radix(&uid_s, 16).ok().filter(|_| uid_s.len() == 8).ok_or("manifest.json: bad uid")?;
    let console = v["console"].as_str().unwrap_or("").to_string();
    let account_id = v["account_id"].as_str().filter(|a| a.len() == 16).and_then(|a| u64::from_str_radix(a, 16).ok()).map(|a| a as i64);
    let mut files = Vec::new();
    for f in v["files"].as_array().ok_or("manifest.json: no files")? {
        let path = f["path"].as_str().and_then(zip::clean_path).ok_or("manifest.json: a bad file path")?;
        let size = f["size"].as_u64().ok_or("manifest.json: a file without size")?;
        let mode = f["mode"].as_u64().unwrap_or(0o644) as u32;
        let sha = f["sha256"].as_str().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("manifest.json: a file without sha256")?.to_ascii_lowercase();
        files.push((path, size, mode, sha));
    }
    let skipped = v["skipped"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap_or("?").to_string()).collect()).unwrap_or_default();
    Ok(ReadManifest { kind, title_id, dir_name, uid, console, account_id, files, skipped })
}

/// Why a backup does not go back to the slot asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum RestoreRefusal {
    /// An exact backup asked into another user's or save's slot (an image only goes back to its own slot).
    OtherSlot,
    /// An exact backup made on another console (its key is that console's).
    OtherConsole,
    /// A backup of another game.
    OtherGame,
}

impl RestoreRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            RestoreRefusal::OtherSlot => "other_slot",
            RestoreRefusal::OtherConsole => "other_console",
            RestoreRefusal::OtherGame => "other_game",
        }
    }
}

/// Whether a backup may go into the target slot (`uid`, `title_id`, `dir`). Always the same game. An exact backup
/// only to its own slot, on the console that made it. An open one to any save of that game of any user: its files go
/// into the target slot's own image, which keeps its `param.sfo` (account and user) and `keystone`, so the save
/// becomes the target user's. That is how a save is moved to another user or account.
pub fn check_restore(m: &ReadManifest, uid: u32, title_id: &str, dir: &str, this_console: &str) -> Result<(), RestoreRefusal> {
    if m.title_id != title_id {
        return Err(RestoreRefusal::OtherGame);
    }
    if m.kind == Kind::Encrypted {
        if m.uid != uid || m.dir_name != dir {
            return Err(RestoreRefusal::OtherSlot);
        }
        if m.console.is_empty() || m.console != this_console {
            return Err(RestoreRefusal::OtherConsole);
        }
    }
    Ok(())
}

/// The backup goes into another user's or another save's slot than the one it was made from, or comes from another
/// console (whose users and accounts are others even with the same uid).
pub fn is_transfer(m: &ReadManifest, uid: u32, dir: &str, this_console: &str) -> bool {
    m.uid != uid || m.dir_name != dir || m.console != this_console
}

/// A backup's file name says what is inside: `<title_id>_<dir>_<uid>_<date>_<x|o>.mpsave` as its manifest has them
/// (the page finds a backup's save by its name).
pub fn name_matches(name: &str, m: &ReadManifest) -> bool {
    let kind = if m.kind == Kind::Encrypted { "_x.mpsave" } else { "_o.mpsave" };
    let head = format!("{}_{}_{:08x}_", m.title_id, m.dir_name, m.uid);
    name.len() == head.len() + "20120116-220000".len() + kind.len()
        && name.starts_with(&head)
        && name.ends_with(kind)
        && name[head.len()..name.len() - kind.len()].bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() })
}

/// The most a piece of an upload from the PC may carry.
pub const UPLOAD_PIECE: u64 = 64 << 20;

/// Whether a piece of an upload is taken: `name` a backup's name, `offset` where the piece goes (0 starts it again,
/// any other the end of what came so far, `have`), and `len` at most UPLOAD_PIECE. Err: (status, code, detail).
pub fn upload_check(name: &str, offset: u64, have: Option<u64>, len: u64) -> Result<(), (u16, &'static str, String)> {
    if !is_backup_name(name) {
        return Err((400, "bad_request", "expected the name of a .mpsave".into()));
    }
    if len > UPLOAD_PIECE {
        return Err((413, "too_large", format!("a piece carries at most {UPLOAD_PIECE} bytes")));
    }
    if offset != 0 && have != Some(offset) {
        return Err((409, "bad_offset", format!("the upload has {} bytes", have.unwrap_or(0))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps4_key_names() {
        assert_eq!(key_name("sce_sdmemory"), "sce_sdmemory.bin");
        assert_eq!(key_name("MANUALSAVE18"), "MANUALSAVE18.bin");
        assert!(is_ps4("CUSA18581") && !is_ps4("PPSA08576"));
    }

    #[test]
    fn name_matches_manifest() {
        let open = parse_manifest(&serde_json::to_vec(&manifest_json(&sample(Kind::Decrypted))).unwrap()).unwrap();
        let exact = parse_manifest(&serde_json::to_vec(&manifest_json(&sample(Kind::Encrypted))).unwrap()).unwrap();
        assert!(name_matches("PPSA01325_sce_sdmemory_1a2b3c4d_20120116-220000_o.mpsave", &open));
        assert!(name_matches("PPSA01325_sce_sdmemory_1a2b3c4d_20120116-220000_x.mpsave", &exact));
        for bad in ["PPSA01325_sce_sdmemory_1a2b3c4d_20120116-220000_x.mpsave", "PPSA01326_sce_sdmemory_1a2b3c4d_20120116-220000_o.mpsave",
            "PPSA01325_sce_sdmemory_1a2b3c4e_20120116-220000_o.mpsave", "PPSA01325_other_1a2b3c4d_20120116-220000_o.mpsave",
            "PPSA01325_sce_sdmemory_1a2b3c4d_2012011x-220000_o.mpsave", "PPSA01325_sce_sdmemory_1a2b3c4d_o.mpsave"] {
            assert!(!name_matches(bad, &open), "{bad}");
        }
    }

    #[test]
    fn upload_offset_checks() {
        let n = "PPSA08576_sce_sdmemory_2a2b2c2d_20120116-220000_o.mpsave";
        assert_eq!(upload_check(n, 0, None, 10), Ok(()));
        assert_eq!(upload_check(n, 0, Some(99), 10), Ok(()));
        assert_eq!(upload_check(n, 10, Some(10), UPLOAD_PIECE), Ok(()));
        assert_eq!(upload_check(n, 10, Some(5), 1).unwrap_err().1, "bad_offset");
        assert_eq!(upload_check(n, 10, None, 1).unwrap_err().1, "bad_offset");
        assert_eq!(upload_check(n, 0, None, UPLOAD_PIECE + 1).unwrap_err().1, "too_large");
        for bad in ["../x.mpsave", "x.mpsave.part", "a/b.mpsave", ""] {
            assert_eq!(upload_check(bad, 0, None, 1).unwrap_err().1, "bad_request", "{bad}");
        }
    }

    fn sample(kind: Kind) -> Manifest {
        Manifest {
            kind,
            title_id: "PPSA01325".into(),
            dir_name: "sce_sdmemory".into(),
            uid: 0x1a2b_3c4d,
            account_id: Some(1),
            db_row: None,
            fw: "13.60".into(),
            console: "c0ffee".into(),
            created: 0,
            maxpack: "1.5.0".into(),
            files: vec![FileMeta { path: "files/memory.dat".into(), size: 5, mode: 0o775, uid: 0, gid: 0, sha256: "ab".repeat(32) }],
            skipped: vec![],
        }
    }

    #[test]
    fn manifest_roundtrip() {
        let bytes = serde_json::to_vec(&manifest_json(&sample(Kind::Decrypted))).unwrap();
        let m = parse_manifest(&bytes).unwrap();
        assert_eq!((m.kind, m.title_id.as_str(), m.dir_name.as_str(), m.uid, m.console.as_str()),
            (Kind::Decrypted, "PPSA01325", "sce_sdmemory", 0x1a2b_3c4d, "c0ffee"));
        assert_eq!(m.files, vec![("files/memory.dat".to_string(), 5, 0o775, "ab".repeat(32))]);
        assert!(parse_manifest(b"{\"format\":2}").is_err());
        let mut bad = manifest_json(&sample(Kind::Decrypted));
        bad["files"][0]["path"] = json!("../x");
        assert!(parse_manifest(&serde_json::to_vec(&bad).unwrap()).is_err());
        // the account a backup names (16 hex digits), for the open backup made of an exact one of another console
        let mut named = manifest_json(&sample(Kind::Encrypted));
        named["account_id"] = json!("0123456789ABCDEF");
        assert_eq!(parse_manifest(&serde_json::to_vec(&named).unwrap()).unwrap().account_id, Some(0x0123_4567_89AB_CDEF));
        named["account_id"] = json!("nope");
        assert_eq!(parse_manifest(&serde_json::to_vec(&named).unwrap()).unwrap().account_id, None);
    }

    #[test]
    fn restore_checks() {
        let open = parse_manifest(&serde_json::to_vec(&manifest_json(&sample(Kind::Decrypted))).unwrap()).unwrap();
        let exact = parse_manifest(&serde_json::to_vec(&manifest_json(&sample(Kind::Encrypted))).unwrap()).unwrap();
        assert_eq!(check_restore(&exact, 0x1a2b_3c4d, "PPSA01325", "sce_sdmemory", "c0ffee"), Ok(()));
        assert_eq!(check_restore(&exact, 0x1a2b_3c4d, "PPSA01325", "sce_sdmemory", "other"), Err(RestoreRefusal::OtherConsole));
        assert_eq!(check_restore(&open, 0x1a2b_3c4d, "PPSA01325", "sce_sdmemory", "other"), Ok(()));
        for (uid, d) in [(1, "sce_sdmemory"), (0x1a2b_3c4d, "x")] {
            assert_eq!(check_restore(&exact, uid, "PPSA01325", d, "c0ffee"), Err(RestoreRefusal::OtherSlot));
        }
    }

    #[test]
    fn restore_checks_targets() {
        let open = parse_manifest(&serde_json::to_vec(&manifest_json(&sample(Kind::Decrypted))).unwrap()).unwrap();
        let exact = parse_manifest(&serde_json::to_vec(&manifest_json(&sample(Kind::Encrypted))).unwrap()).unwrap();
        // An open backup: any user, any save of the same game, any console.
        assert_eq!(check_restore(&open, 0x1000_0001, "PPSA01325", "sce_sdmemory", "c0ffee"), Ok(()));
        assert_eq!(check_restore(&open, 0x1a2b_3c4d, "PPSA01325", "SAVEDATA01", "other"), Ok(()));
        // Never another game, open or exact.
        assert_eq!(check_restore(&open, 0x1a2b_3c4d, "PPSA01326", "sce_sdmemory", "c0ffee"), Err(RestoreRefusal::OtherGame));
        assert_eq!(check_restore(&exact, 0x1a2b_3c4d, "PPSA01326", "sce_sdmemory", "c0ffee"), Err(RestoreRefusal::OtherGame));
        // An exact one never to another user.
        assert_eq!(check_restore(&exact, 0x1000_0001, "PPSA01325", "sce_sdmemory", "c0ffee"), Err(RestoreRefusal::OtherSlot));
        assert_eq!(RestoreRefusal::OtherGame.code(), "other_game");
    }

    #[test]
    fn is_transfer_cases() {
        let open = parse_manifest(&serde_json::to_vec(&manifest_json(&sample(Kind::Decrypted))).unwrap()).unwrap();
        assert!(!is_transfer(&open, 0x1a2b_3c4d, "sce_sdmemory", "c0ffee"));
        assert!(is_transfer(&open, 0x1000_0001, "sce_sdmemory", "c0ffee"));
        assert!(is_transfer(&open, 0x1a2b_3c4d, "SAVEDATA01", "c0ffee"));
        assert!(is_transfer(&open, 0x1a2b_3c4d, "sce_sdmemory", "other"));
    }

    #[test]
    fn name_part_and_final() {
        let n = backup_name("PPSA01325", "sce_sdmemory", 0x1a2b_3c4d, 1_765_100_000, Kind::Decrypted);
        assert_eq!(n, "PPSA01325_sce_sdmemory_1a2b3c4d_20251207-093320_o.mpsave");
        assert!(part_name(&n).ends_with(".mpsave.part"));
        assert!(is_backup_name(&n));
        for bad in [part_name(&n).as_str(), "../x.mpsave", "a/b.mpsave", ".x.mpsave", "a b.mpsave", "x.zip"] {
            assert!(!is_backup_name(bad), "{bad}");
        }
        assert!(backup_name("PPSA01325", "d", 1, 0, Kind::Encrypted).ends_with("_19700101-000000_x.mpsave"));
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(iso(1_765_100_000), "2025-12-07T09:33:20Z");
    }

    fn row(t: &str, d: &str, broken: i64) -> DbRow {
        DbRow { title_id: t.into(), dir_name: d.into(), main_title: "Saved".into(), is_broken: broken, account_id: 0x0123_4567_89AB_CDEF, ..Default::default() }
    }

    fn img(t: &str, d: &str) -> Image {
        Image { title_id: t.into(), dir: d.into(), size: 3_145_728, mtime: 1 }
    }

    #[test]
    fn list_merge_rows_and_files() {
        let rows = [row("PPSA01325", "sce_sdmemory", 0), row("PPSA38500", "SAVEDATA00", 1)];
        let images = [img("PPSA01325", "sce_sdmemory"), img("PPSA01325", "sce_bu_sce_sdmemory"), img("PPSA01325", "ORPHAN1")];
        let l = merge(&rows, &images);
        assert_eq!(l.len(), 3);
        assert_eq!((l[0].dir.as_str(), l[0].orphan, l[0].size), ("ORPHAN1", true, Some(3_145_728)));
        assert_eq!((l[1].dir.as_str(), l[1].has_bu, l[1].broken), ("sce_sdmemory", true, false));
        assert_eq!(l[1].account_id.as_deref(), Some("0123456789ABCDEF"));
        assert_eq!((l[2].dir.as_str(), l[2].broken, l[2].size), ("SAVEDATA00", true, None));
    }

    /// A param.sfo as PS5 saves carry it: key table, data table, 16-byte index entries.
    fn sfo(entries: &[(&str, u16, &[u8])]) -> Vec<u8> {
        let mut keys = Vec::new();
        let mut data = Vec::new();
        let mut index = Vec::new();
        for (k, fmt, v) in entries {
            index.extend_from_slice(&(keys.len() as u16).to_le_bytes());
            index.extend_from_slice(&fmt.to_le_bytes());
            index.extend_from_slice(&(v.len() as u32).to_le_bytes());
            index.extend_from_slice(&(v.len() as u32).to_le_bytes());
            index.extend_from_slice(&(data.len() as u32).to_le_bytes());
            keys.extend_from_slice(k.as_bytes());
            keys.push(0);
            data.extend_from_slice(v);
        }
        let key_off = 20 + index.len();
        let data_off = key_off + keys.len();
        let mut b = b"\0PSF".to_vec();
        b.extend_from_slice(&0x0101u32.to_le_bytes());
        b.extend_from_slice(&(key_off as u32).to_le_bytes());
        b.extend_from_slice(&(data_off as u32).to_le_bytes());
        b.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        b.extend(index);
        b.extend(keys);
        b.extend(data);
        b
    }

    #[test]
    fn sfo_reads_ppr_fields() {
        let b = sfo(&[
            ("ACCOUNT_ID", 0x0004, &[0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01]),
            ("SAVEDATA_DIRECTORY", 0x0204, b"sce_sdmemory\0"),
            ("TITLE_ID", 0x0204, b"PPSA01325\0"),
            ("ATTRIBUTE", 0x0404, &[1, 0, 0, 0]),
        ]);
        let f = sfo_fields(&b).unwrap();
        assert_eq!(sfo_account_id(&f), Some(0x0123_4567_89AB_CDEF));
        assert!(f.contains(&("TITLE_ID".into(), SfoValue::Text("PPSA01325".into()))));
        assert!(f.contains(&("SAVEDATA_DIRECTORY".into(), SfoValue::Text("sce_sdmemory".into()))));
        assert!(f.contains(&("ATTRIBUTE".into(), SfoValue::Int(1))));
        assert_eq!(sfo_fields(&b[..b.len() - 3]), None);
        assert_eq!(sfo_fields(b"nope"), None);
    }

    #[test]
    fn manifest_has_required_keys() {
        let m = Manifest {
            kind: Kind::Encrypted,
            title_id: "PPSA01325".into(),
            dir_name: "sce_sdmemory".into(),
            uid: 0x1a2b_3c4d,
            account_id: Some(0x0123_4567_89AB_CDEF),
            db_row: Some(row("PPSA01325", "sce_sdmemory", 0)),
            fw: "13.60".into(),
            console: "ab".into(),
            created: 1_765_100_000,
            maxpack: "1.5.0".into(),
            files: vec![],
            skipped: vec![],
        };
        let v = manifest_json(&m);
        for k in ["format", "kind", "title_id", "dir_name", "uid", "account_id", "db_row", "files", "created", "maxpack"] {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert_eq!(v["uid"], "1a2b3c4d");
        assert_eq!(v["account_id"], "0123456789ABCDEF");
        assert_eq!(v["kind"], "encrypted");
        assert_eq!(v["created"], "2025-12-07T09:33:20Z");
    }

    #[test]
    fn valid_ids() {
        assert!(valid_title_id("PPSA01325") && valid_title_id("CUSA00001"));
        for bad in ["ppsa01325", "PPSA0132", "PPSA01325/", "PPSA0132X"] {
            assert!(!valid_title_id(bad), "{bad}");
        }
        assert!(valid_dir("sce_sdmemory") && valid_dir("SAVEDATA00") && valid_dir("a-b"));
        let long = "x".repeat(33);
        for bad in ["", "a/b", "..", "a.b", long.as_str()] {
            assert!(!valid_dir(bad), "{bad}");
        }
    }
}
