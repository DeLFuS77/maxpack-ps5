//! Installing the `.pkg` the PC sent (src/pkginstall.rs, ps5/pkginstall.c; DESIGN.md "Install packages from the PC"): the request,
//! what each answer of the system's installer means, and which packages go after one that did not. The calls were
//! read from ShadowMountPlus's public source as facts of the system's interface and have not been tried on a console.
use crate::receive::{kind_of, valid_name, RecvKind};
use serde_json::Value;

/// The folder of `<drive>/homebrew/` where the packages received wait to be installed.
pub const FOLDER: &str = "pkg-install";
/// The most packages one request installs.
pub const MAX_ITEMS: usize = 200;

/// One package of a request: its file name in the folder, and the title it belongs to ("" when the PC does not say).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub title: String,
}

/// `POST /api/receive/install`: `{"drive":"internal","packages":[{"name":"01-game.pkg","title":"PPSA01234"},...]}`, in the
/// order they are installed in (a plain name is taken as `{"name"}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Req {
    pub drive: String,
    pub items: Vec<Item>,
}

pub fn parse_req(body: &[u8]) -> Result<Req, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("expected {{\"drive\",\"packages\"}}: {e}"))?;
    let drive = v.get("drive").and_then(Value::as_str).unwrap_or("internal").to_string();
    if crate::receive::drive_mount(&drive).is_none() {
        return Err("no such drive".into());
    }
    let list = v.get("packages").and_then(Value::as_array).ok_or("expected a list of packages")?;
    if list.is_empty() || list.len() > MAX_ITEMS {
        return Err(format!("between 1 and {MAX_ITEMS} packages"));
    }
    let mut items: Vec<Item> = Vec::new();
    for p in list {
        let (name, title) = match p {
            Value::String(n) => (n.as_str(), ""),
            Value::Object(_) => (p.get("name").and_then(Value::as_str).unwrap_or(""), p.get("title").and_then(Value::as_str).unwrap_or("")),
            _ => return Err("a package is a name or {\"name\",\"title\"}".into()),
        };
        if !valid_name(name) || kind_of(name) != Some(RecvKind::Pkg) {
            return Err(format!("{name:?} is not a plain .pkg name"));
        }
        if title.len() > 16 || !title.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Err(format!("{title:?} is not a title id"));
        }
        if items.iter().any(|i| i.name.eq_ignore_ascii_case(name)) {
            return Err(format!("{name:?} is listed twice"));
        }
        items.push(Item { name: name.into(), title: title.into() });
    }
    Ok(Req { drive, items })
}

/// What the installer says of one package now (`mp_pkg_status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// 0 a game, 1 additional content, 2 an update.
    pub kind: i32,
    pub state: String,
    pub done: u64,
    pub total: u64,
    /// The installer's own percent of the local copy, as it says it (for a local install it may stay 0).
    pub copy: i32,
    pub copy_only: bool,
    pub code: i32,
}

impl Sample {
    /// Every byte the installer was told about is done (a local install's `done` and `total` end equal).
    pub fn all_bytes(&self) -> bool {
        self.total > 0 && self.done >= self.total
    }
    /// The local copy is whole by what the installer says: its flag or its percent, or every byte done.
    pub fn copied(&self) -> bool {
        self.copy_only || self.copy >= 100 || self.all_bytes()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to say yet: the installer has not listed it (it says "none" for a while at the start).
    Waiting,
    Working,
    Done,
    Failed(String),
}

/// How long a task may stay unlisted at the start before it counts as one that never began.
pub const NONE_MS: u64 = 60_000;
/// Polls in a row (one a second) in which every byte is done and nothing else changes, after which the install counts as
/// over even if the installer never says "completed" (seen on a console: a game installed and playable, every byte done,
/// the status staying as it was for minutes). It is a weaker ending than "completed": the package is kept.
pub const SETTLED_POLLS: u32 = 15;

/// What a sample means. `seen`: this package has been listed as working before; `waited_ms`: since it was accepted.
/// An update's task may vanish ("none") once it ends, so after it was seen it counts as done (the caller checks the
/// package is on the console); a game's or a DLC's not. An error code fails it; the installer's task is never cancelled
/// from here (cancelling a local update can delete the game under it).
pub fn judge(s: &Sample, seen: bool, waited_ms: u64) -> Verdict {
    judge_settled(s, seen, waited_ms, 0)
}

/// `judge` with `settled`: the polls in a row with every byte done and nothing changed (SETTLED_POLLS ends it).
pub fn judge_settled(s: &Sample, seen: bool, waited_ms: u64, settled: u32) -> Verdict {
    if s.code != 0 || s.state == "error" {
        return Verdict::Failed(format!("the installer's error: {}", installer_code(s.code as u32)));
    }
    match s.kind {
        1 => match s.state.as_str() {
            "installed" => Verdict::Done,
            _ if waited_ms > 2 * NONE_MS => Verdict::Failed("the DLC never showed as installed".into()),
            _ => Verdict::Waiting,
        },
        _ => match s.state.as_str() {
            "completed" if s.copied() => Verdict::Done,
            "playable" if s.copied() && s.all_bytes() => Verdict::Done,
            _ if s.kind == 0 && s.all_bytes() && settled >= SETTLED_POLLS && !matches!(s.state.as_str(), "none" | "") => Verdict::Done,
            "none" | "" if seen && s.kind == 2 => Verdict::Done,
            "none" | "" if waited_ms > NONE_MS => Verdict::Failed("the installer never listed it".into()),
            "none" | "" => Verdict::Waiting,
            _ => Verdict::Working,
        },
    }
}

/// Whether the package at `index` is skipped because an earlier one of its title did not go (the PC says the title; without it
/// nothing is skipped by this rule). `failed` are the titles of the packages that failed.
pub fn skipped(item: &Item, failed: &[String]) -> bool {
    !item.title.is_empty() && failed.iter().any(|t| *t == item.title)
}

/// What a package is, from its headers (as the PC's `pkginfo` reads them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgKind {
    Game,
    Dlc,
    Update,
}

/// The kind of a `.pkg` and the title ID its content ID says ("" when there is none to read), from its first bytes: an `FIH`
/// package has a CNT header (where its header says) with the content type, an `LIH` one (an update) has an inner CNT header
/// at 0x30. None when it is neither.
pub fn peek<R: std::io::Read + std::io::Seek>(r: &mut R, len: u64) -> Option<(PkgKind, String)> {
    use std::io::SeekFrom;
    let mut h = [0u8; 0x60];
    r.seek(SeekFrom::Start(0)).ok()?;
    r.read_exact(&mut h).ok()?;
    let le64 = |b: &[u8]| u64::from_le_bytes(b[..8].try_into().unwrap());
    let mut cnt = |off: u64| -> Option<[u8; 0x80]> {
        if off.checked_add(0x80)? > len {
            return None;
        }
        let mut c = [0u8; 0x80];
        r.seek(SeekFrom::Start(off)).ok()?;
        r.read_exact(&mut c).ok()?;
        (&c[..4] == b"\x7FCNT").then_some(c)
    };
    let title_of = |c: &[u8; 0x80]| -> String {
        let t = &c[0x40 + 7..0x40 + 16];
        if t.iter().enumerate().all(|(i, x)| if i < 4 { x.is_ascii_uppercase() } else { x.is_ascii_digit() }) {
            String::from_utf8_lossy(t).into_owned()
        } else {
            String::new()
        }
    };
    if &h[..4] == b"\x7FLIH" {
        let title = cnt(le64(&h[0x30..])).map(|c| title_of(&c)).unwrap_or_default();
        return Some((PkgKind::Update, title));
    }
    if &h[..4] == b"\x7FFIH" {
        let c = cnt(le64(&h[0x58..]))?;
        let kind = match u32::from_be_bytes(c[0x74..0x78].try_into().unwrap()) {
            0x20 => PkgKind::Game,
            0x21 => PkgKind::Dlc,
            _ => return None,
        };
        return Some((kind, title_of(&c)));
    }
    None
}

/// Why an update or additional content cannot go in now, or None when it can: its game (`title`) has to be installed first,
/// by this run or before. A game, or a title that is not known, is not held up by this.
pub fn base_missing(kind: PkgKind, title: &str, installed: bool) -> Option<String> {
    if kind == PkgKind::Game || title.is_empty() || installed {
        return None;
    }
    let what = if kind == PkgKind::Update { "update" } else { "additional content" };
    Some(format!("this {what} is for {title}, which is not installed: install its game first"))
}

/// The free space the PS5's installer asks for before it takes a package of `size` bytes: the size, a fifth of it again and
/// 2 GB (as other PS5 install tools report from refusals with 0x80B21104; not measured here).
pub fn room_needed(size: u64) -> u64 {
    size.saturating_add(size / 5).saturating_add(2_000_000_000)
}

/// Why a package of `size` bytes cannot be installed for want of room, or None when it may go. `free` is the free space of
/// each drive the console installs to: which one it uses is its own setting, not readable from here, so it is refused only
/// when none has the room. The console counts less than the file system does, so it can still refuse one that passes.
pub fn no_room(size: u64, free: &[u64]) -> Option<String> {
    let need = room_needed(size);
    let most = free.iter().copied().max()?;
    let gb = |b: u64| format!("{:.1} GB", b as f64 / 1e9);
    (most < need).then(|| {
        format!("not enough free space to install: the PS5 asks for {} free (the package, a fifth more and 2 GB), and no drive \
            it installs to has more than {}", gb(need), gb(most))
    })
}

/// A code of the console's installer in words, for the codes whose meaning other PS5 install tools have
/// reported; any other is told as it is.
pub fn installer_code(code: u32) -> String {
    let what = match code {
        0x80B2_1104 => "not enough free space on the drive the PS5 installs to (it counts less than the file system shows)",
        0x80B2_1121 => "the PS5 needs a network connection to install it",
        _ => return format!("code {code:#010x}"),
    };
    format!("{what} (code {code:#010x})")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(kind: i32, state: &str, done: u64, total: u64, copy: i32, code: i32) -> Sample {
        Sample { kind, state: state.into(), done, total, copy, copy_only: false, code }
    }

    #[test]
    fn the_request() {
        let r = parse_req(br#"{"drive":"usb0","packages":[{"name":"01-a.pkg","title":"PPSA01234"},"02-b.PKG"]}"#).unwrap();
        assert_eq!((r.drive.as_str(), r.items.len(), r.items[0].title.as_str(), r.items[1].title.as_str()), ("usb0", 2, "PPSA01234", ""));
        assert_eq!(parse_req(br#"{"packages":["a.pkg"]}"#).unwrap().drive, "internal");
        for bad in [&br#"{"packages":[]}"#[..], br#"{"packages":["a.p5z"]}"#, br#"{"packages":["../a.pkg"]}"#, br#"{"drive":"x","packages":["a.pkg"]}"#,
            br#"{"packages":["a.pkg","A.PKG"]}"#, br#"{"packages":[{"name":"a.pkg","title":"P P"}]}"#, br#"{"packages":[1]}"#, b"nope", br#"{}"#] {
            assert!(parse_req(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn a_game_is_done_when_it_is_copied_and_completed() {
        assert_eq!(judge(&s(0, "none", 0, 0, 0, 0), false, 1000), Verdict::Waiting);
        assert!(matches!(judge(&s(0, "none", 0, 0, 0, 0), false, NONE_MS + 1), Verdict::Failed(_)));
        assert_eq!(judge(&s(0, "downloading", 10, 100, 5, 0), false, 1000), Verdict::Working);
        // completed, but not every byte is done and the copy is not whole yet
        assert_eq!(judge(&s(0, "completed", 50, 100, 50, 0), true, 1000), Verdict::Working);
    }

    #[test]
    fn done_and_failed() {
        assert_eq!(judge(&s(0, "completed", 100, 100, 100, 0), true, 1000), Verdict::Done);
        assert_eq!(judge(&s(0, "playable", 100, 100, 100, 0), true, 1000), Verdict::Done);
        assert_eq!(judge(&s(0, "playable", 50, 100, 0, 0), true, 1000), Verdict::Working);
        assert_eq!(judge(&s(0, "none", 0, 0, 0, 0), true, 1000), Verdict::Waiting);
        // an update's task goes once it ends
        assert_eq!(judge(&s(2, "none", 0, 0, 0, 0), true, 1000), Verdict::Done);
        assert_eq!(judge(&s(2, "none", 0, 0, 0, 0), false, 1000), Verdict::Waiting);
        assert_eq!(judge(&s(1, "pending", 0, 0, 0, 0), false, 1000), Verdict::Waiting);
        assert_eq!(judge(&s(1, "installed", 0, 0, 0, 0), false, 1000), Verdict::Done);
        assert!(matches!(judge(&s(1, "pending", 0, 0, 0, 0), false, 2 * NONE_MS + 1), Verdict::Failed(_)));
        assert!(matches!(judge(&s(0, "downloading", 1, 100, 0, 0x80990001u32 as i32), true, 1), Verdict::Failed(m) if m.contains("0x80990001")));
        assert!(matches!(judge(&s(0, "error", 1, 100, 0, 0), true, 1), Verdict::Failed(_)));
    }

    // What a console did (PPSA25907, FW 13.60): every byte done, the installer's own copy percent left at 0.
    #[test]
    fn a_local_install_whose_copy_percent_stays_zero() {
        assert_eq!(judge(&s(0, "completed", 7190478848, 7190478848, 0, 0), true, 1000), Verdict::Done);
        assert_eq!(judge(&s(0, "playable", 7190478848, 7190478848, 0, 0), true, 1000), Verdict::Done);
        let mut copy_only = s(0, "completed", 0, 0, 0, 0);
        copy_only.copy_only = true;
        assert_eq!(judge(&copy_only, true, 1000), Verdict::Done);
        // a state this code does not know, every byte done: it counts only once it has stayed so SETTLED_POLLS polls
        let unknown = s(0, "installing", 100, 100, 0, 0);
        assert_eq!(judge_settled(&unknown, true, 1000, SETTLED_POLLS - 1), Verdict::Working);
        assert_eq!(judge_settled(&unknown, true, 1000, SETTLED_POLLS), Verdict::Done);
        // never while bytes are missing, never for an error, never for an update or DLC by this rule
        assert_eq!(judge_settled(&s(0, "installing", 99, 100, 0, 0), true, 1000, 99), Verdict::Working);
        assert!(matches!(judge_settled(&s(0, "installing", 100, 100, 0, 5), true, 1000, 99), Verdict::Failed(_)));
        assert_eq!(judge_settled(&s(2, "installing", 100, 100, 0, 0), true, 1000, 99), Verdict::Working);
    }

    #[test]
    fn what_follows_a_failure() {
        let a = Item { name: "a.pkg".into(), title: "PPSA00001".into() };
        let none = Item { name: "n.pkg".into(), title: String::new() };
        let failed = vec!["PPSA00001".to_string()];
        assert!(skipped(&a, &failed));
        assert!(!skipped(&none, &failed));
        assert!(!skipped(&Item { name: "b.pkg".into(), title: "PPSA00002".into() }, &failed));
    }

    fn pkg(magic: &[u8], cnt_off_at: usize, ctype: u32, cid: &[u8; 36]) -> Vec<u8> {
        let mut v = vec![0u8; 0x400];
        v[..4].copy_from_slice(magic);
        v[cnt_off_at..cnt_off_at + 8].copy_from_slice(&0x200u64.to_le_bytes());
        v[0x200..0x204].copy_from_slice(b"\x7FCNT");
        v[0x240..0x264].copy_from_slice(cid);
        v[0x274..0x278].copy_from_slice(&ctype.to_be_bytes());
        v
    }

    #[test]
    fn what_a_package_is() {
        let id = b"UB2134-PPSA34579_00-0622032276386943";
        let pk = |v: Vec<u8>| peek(&mut std::io::Cursor::new(&v), v.len() as u64);
        assert_eq!(pk(pkg(b"\x7FFIH", 0x58, 0x20, id)), Some((PkgKind::Game, "PPSA34579".into())));
        assert_eq!(pk(pkg(b"\x7FFIH", 0x58, 0x21, id)), Some((PkgKind::Dlc, "PPSA34579".into())));
        assert_eq!(pk(pkg(b"\x7FFIH", 0x58, 0x1A, id)), None);
        // an update names its game through the inner CNT header its LIH header points to
        assert_eq!(pk(pkg(b"\x7FLIH", 0x30, 0, id)), Some((PkgKind::Update, "PPSA34579".into())));
        // one whose inner header cannot be read is still an update, with no title
        let mut v = pkg(b"\x7FLIH", 0x30, 0, id);
        v[0x30..0x38].copy_from_slice(&0xFFFF_FFFFu64.to_le_bytes());
        assert_eq!(pk(v), Some((PkgKind::Update, String::new())));
        assert_eq!(pk(vec![0u8; 0x400]), None);
    }

    #[test]
    fn an_update_or_dlc_needs_its_game() {
        assert!(base_missing(PkgKind::Update, "PPSA34579", false).unwrap().contains("PPSA34579"));
        assert!(base_missing(PkgKind::Dlc, "PPSA34579", false).unwrap().contains("additional content"));
        assert_eq!(base_missing(PkgKind::Update, "PPSA34579", true), None);
        assert_eq!(base_missing(PkgKind::Game, "PPSA34579", false), None);
        assert_eq!(base_missing(PkgKind::Update, "", false), None);
    }

    #[test]
    fn a_package_that_cannot_fit_is_refused_before_the_installer() {
        // What the PS5 asks for: the package, a fifth more and 2 GB.
        assert_eq!(room_needed(10_000_000_000), 14_000_000_000);
        assert_eq!(no_room(10_000_000_000, &[14_000_000_000]), None);
        // One drive with room is enough: which one the console installs to is its own setting.
        assert_eq!(no_room(10_000_000_000, &[1_000_000_000, 20_000_000_000]), None);
        let why = no_room(216_000_000_000, &[30_800_000_000, 12_000_000_000]).unwrap();
        assert_eq!(why, "not enough free space to install: the PS5 asks for 261.2 GB free (the package, a fifth more and 2 GB), \
            and no drive it installs to has more than 30.8 GB");
        // What a status line holds in the PC's engine (255 bytes).
        assert!(no_room(u64::MAX / 2, &[u64::MAX / 4]).unwrap().len() < 256);
        // No drive could be read: the installer decides.
        assert_eq!(no_room(10_000_000_000, &[]), None);
    }

    #[test]
    fn the_installers_codes_are_told_in_words() {
        assert_eq!(installer_code(0x80B21104), "not enough free space on the drive the PS5 installs to (it counts less than the file system shows) (code 0x80b21104)");
        assert_eq!(installer_code(0x80B21121), "the PS5 needs a network connection to install it (code 0x80b21121)");
        assert_eq!(installer_code(0x80990001), "code 0x80990001");
        match judge(&s(0, "error", 0, 10, 0, 0x80B21104u32 as i32), true, 1000) {
            Verdict::Failed(why) => assert_eq!(why, "the installer's error: not enough free space on the drive the PS5 installs to (it counts less than the file system shows) (code 0x80b21104)"),
            v => panic!("{v:?}"),
        }
    }
}
