//! Copy a `.p5z` as it is to another drive (src/copy.rs; DESIGN.md "Copy a .p5z"): the page's requests, the checks
//! that refuse a start, the names of the copy and of the file it is written to, and the answers. Pure: src/copy.rs
//! reads the files and the drives and does the copy.
use crate::job::Busy;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// What a copy is called until it checks out: `<name>.maxpack-copy` beside where it goes. Never a `.p5z` name, so
/// neither the scan nor the installer's list takes it for a game, and not the receive's `.maxpack-recv`, so it is
/// never listed under what sends left nor resumed by a send from the PC.
pub const PARTIAL_SUFFIX: &str = ".maxpack-copy";
/// Room left free on the drive beyond each copy (the installer's own margin is 256 MiB; a copy writes one file).
pub const MARGIN: u64 = 64 << 20;
/// Most games one request may queue (the page sends what is picked).
pub const MAX_ITEMS: usize = 64;

/// `POST /api/copy/start`'s body: `{"items":[{"path"}], "drive", "delete_source"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartReq {
    pub paths: Vec<String>,
    /// The destination drive's mount (`/data`, `/mnt/usb0`, `/mnt/ext1`...).
    pub drive: String,
    /// Delete each original once its copy checks out (a move).
    pub delete_source: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawItem {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStart {
    items: Vec<RawItem>,
    drive: String,
    #[serde(default)]
    delete_source: bool,
}

/// `POST /api/copy/cancel`'s body: one game by its path (the one at work or one in the queue), or all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelReq {
    One(String),
    All,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCancel {
    path: Option<String>,
    #[serde(default)]
    all: bool,
}

/// Why a request is refused. Every one is answered as `{"ok":false,"code","detail"}`, with the path it is about,
/// or the room needed and free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    BadJson,
    /// Another job of the engine runs or is queued: a copy never runs beside one.
    Busy(Busy),
    /// Not a drive whose homebrew the library scans.
    BadDrive,
    /// Not a `.p5z` name.
    NotP5z(String),
    /// Not a regular file of a drive (`/data`, `/mnt/usb<n>`, `/mnt/ext<n>`) reached without a link.
    BadPath(String),
    /// Already on the destination drive: it plays where it is.
    SameDrive(String),
    /// Its name is taken on the destination drive, or the game is being copied or queued already.
    Exists(String),
    NoSpace { need: u64, avail: u64 },
    TooMany,
    /// A cancel of a game that is not being copied.
    NotFound,
}

impl Refusal {
    pub fn status(&self) -> u16 {
        match self {
            Refusal::BadJson | Refusal::NotP5z(_) | Refusal::BadPath(_) | Refusal::BadDrive | Refusal::TooMany => 400,
            Refusal::NotFound => 404,
            Refusal::Busy(_) | Refusal::SameDrive(_) | Refusal::Exists(_) | Refusal::NoSpace { .. } => 409,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Refusal::BadJson => "bad_json",
            Refusal::Busy(b) => b.code(),
            Refusal::BadDrive => "bad_drive",
            Refusal::NotP5z(_) => "not_p5z",
            Refusal::BadPath(_) => "bad_path",
            Refusal::SameDrive(_) => "same_drive",
            Refusal::Exists(_) => "exists",
            Refusal::NoSpace { .. } => "no_space",
            Refusal::TooMany => "too_many",
            Refusal::NotFound => "not_found",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Refusal::BadJson => "the body is not {\"items\":[{\"path\"}],\"drive\",\"delete_source\"}".into(),
            Refusal::Busy(b) => b.detail().into(),
            Refusal::BadDrive => "not a drive whose homebrew the library scans".into(),
            Refusal::NotP5z(_) => "only a .p5z is copied as it is".into(),
            Refusal::BadPath(_) => "not a file on one of the console's drives".into(),
            Refusal::SameDrive(_) => "it is already on that drive".into(),
            Refusal::Exists(_) => "that drive already has a file of that name, or it is being copied".into(),
            Refusal::NoSpace { need, avail } => format!("{need} bytes needed, {avail} free"),
            Refusal::TooMany => format!("at most {MAX_ITEMS} games at once"),
            Refusal::NotFound => "that .p5z is not being copied".into(),
        }
    }

    pub fn json(&self) -> Value {
        let mut v = json!({"ok": false, "code": self.code(), "detail": self.detail()});
        match self {
            Refusal::NotP5z(p) | Refusal::BadPath(p) | Refusal::SameDrive(p) | Refusal::Exists(p) => v["path"] = json!(p),
            Refusal::NoSpace { need, avail } => {
                v["need"] = json!(need);
                v["avail"] = json!(avail);
            }
            _ => {}
        }
        v
    }
}

pub fn parse_start(body: &[u8]) -> Result<StartReq, Refusal> {
    let raw: RawStart = serde_json::from_slice(body).map_err(|_| Refusal::BadJson)?;
    if raw.items.is_empty() {
        return Err(Refusal::BadJson);
    }
    if raw.items.len() > MAX_ITEMS {
        return Err(Refusal::TooMany);
    }
    Ok(StartReq { paths: raw.items.into_iter().map(|i| i.path).collect(), drive: raw.drive, delete_source: raw.delete_source })
}

pub fn parse_cancel(body: &[u8]) -> Result<CancelReq, Refusal> {
    let raw: RawCancel = serde_json::from_slice(body).map_err(|_| Refusal::BadJson)?;
    match (raw.path, raw.all) {
        (None, true) => Ok(CancelReq::All),
        (Some(p), false) => Ok(CancelReq::One(p)),
        _ => Err(Refusal::BadJson),
    }
}

/// A path whose text is where it lives: absolute, with no `.`, `..` or empty part (read from the text: Path
/// drops a `.` part).
fn plain(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|rest| !rest.is_empty() && rest.split('/').all(|s| !s.is_empty() && s != "." && s != ".."))
}

/// A drive's mount: `/data`, `/mnt/usb<n>` or `/mnt/ext<n>`.
pub fn drive_of(path: &str) -> Option<&str> {
    if path.starts_with("/data/") {
        return Some("/data");
    }
    let rest = path.strip_prefix("/mnt/")?;
    let name = rest.split('/').next()?;
    let digits = name.strip_prefix("usb").or_else(|| name.strip_prefix("ext"))?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && rest.len() > name.len() + 1)
        .then(|| &path[..5 + name.len()])
}

/// Whether a source may be read for a copy: a plain path on one of the console's drives, below its mount.
pub fn source_ok(path: &str) -> bool {
    plain(path) && drive_of(path).is_some()
}

/// Where the copy of `src` goes on the drive mounted at `mount`: `<mount>/homebrew/<file name>`.
pub fn dest_of(mount: &str, src: &str) -> Option<PathBuf> {
    let name = Path::new(src).file_name()?;
    Some(Path::new(mount.trim_end_matches('/')).join("homebrew").join(name))
}

/// The file the copy is written to until it checks out: `<dest>.maxpack-copy`.
pub fn partial_of(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(PARTIAL_SUFFIX);
    PathBuf::from(s)
}

/// What src/copy.rs found of a requested file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFacts {
    pub path: String,
    /// A regular file, reached without a link from its drive's mount.
    pub file: bool,
    pub size: u64,
    /// The game's title id and name, from the library's last scan when it lists the file (else the file's stem).
    pub title_id: String,
    pub name: String,
}

/// One game to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub path: String,
    pub dest: PathBuf,
    pub title_id: String,
    pub name: String,
    pub size: u64,
    /// The destination drive's mount.
    pub drive: String,
    pub delete_source: bool,
}

/// The destination: a drive whose homebrew the library scans, and its free bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveFacts {
    pub mount: String,
    pub free: u64,
}

/// The checks of a start, for every game in the order asked: a `.p5z` name; a plain path on a drive; a regular
/// file; not on the destination drive; not being copied or queued (its path, or its destination name), nor asked
/// twice; its destination name free (`exists`); then all of them together fit, each with MARGIN, besides `reserved`
/// (what the copies already queued to that drive, and the rest of the one at work there, will still write). The first
/// that fails refuses the whole request: nothing is queued. A `.maxpack-copy` left there by a copy cut short is no
/// refusal: the copy deletes it before it writes (src/copy.rs), and the one being written is in `taken`.
pub fn check_start(req: &StartReq, sources: &[SourceFacts], drive: Option<&DriveFacts>, taken: &[(String, PathBuf)],
                   reserved: u64, exists: impl Fn(&Path) -> bool) -> Result<Vec<Item>, Refusal> {
    let drive = drive.filter(|d| d.mount == req.drive).ok_or(Refusal::BadDrive)?;
    let mut items: Vec<Item> = Vec::new();
    for path in &req.paths {
        let name = Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !crate::p5z::is_p5z_name(name) {
            return Err(Refusal::NotP5z(path.clone()));
        }
        let facts = sources.iter().find(|s| &s.path == path).filter(|s| s.file && source_ok(path));
        let Some(facts) = facts else { return Err(Refusal::BadPath(path.clone())) };
        if drive_of(path) == Some(drive.mount.as_str()) {
            return Err(Refusal::SameDrive(path.clone()));
        }
        let dest = dest_of(&drive.mount, path).ok_or_else(|| Refusal::BadPath(path.clone()))?;
        let busy = taken.iter().chain(items.iter().map(|i| (i.path.clone(), i.dest.clone())).collect::<Vec<_>>().iter())
            .any(|(p, d)| p == path || d == &dest);
        if busy || exists(&dest) {
            return Err(Refusal::Exists(path.clone()));
        }
        items.push(Item { path: path.clone(), dest, title_id: facts.title_id.clone(), name: facts.name.clone(), size: facts.size,
                          drive: drive.mount.clone(), delete_source: req.delete_source });
    }
    let need = items.iter().map(|i| i.size.saturating_add(MARGIN)).fold(reserved, u64::saturating_add);
    if need > drive.free {
        return Err(Refusal::NoSpace { need, avail: drive.free });
    }
    Ok(items)
}

/// A game in the answers of `/api/state` `copy`.
pub fn item_json(i: &Item) -> Value {
    json!({"path": i.path, "title_id": i.title_id, "name": i.name, "drive": i.drive})
}

/// How a copy ended, for `/api/state` `copy.last`: `done` (`deleted`: the original went), `cancelled` or `failed`
/// (with the reason, in English).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Done { deleted: bool, note: Option<String> },
    Cancelled,
    Failed(String),
}

pub fn last_json(seq: u64, i: &Item, end: &End) -> Value {
    let mut v = item_json(i);
    v["seq"] = json!(seq);
    match end {
        End::Done { deleted, note } => {
            v["code"] = json!("done");
            v["deleted"] = json!(deleted);
            if let Some(n) = note {
                v["detail"] = json!(n);
            }
        }
        End::Cancelled => v["code"] = json!("cancelled"),
        End::Failed(why) => {
            v["code"] = json!("failed");
            v["detail"] = json!(why);
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(path: &str, size: u64) -> SourceFacts {
        SourceFacts { path: path.into(), file: true, size, title_id: "PPSA01234".into(), name: "Game".into() }
    }
    fn req(paths: &[&str], drive: &str) -> StartReq {
        StartReq { paths: paths.iter().map(|p| p.to_string()).collect(), drive: drive.into(), delete_source: true }
    }
    const GB: u64 = 1 << 30;

    #[test]
    fn parses_start_and_cancel() {
        let r = parse_start(br#"{"items":[{"path":"/mnt/usb0/a.p5z"}],"drive":"/data","delete_source":true}"#).unwrap();
        assert_eq!(r, StartReq { paths: vec!["/mnt/usb0/a.p5z".into()], drive: "/data".into(), delete_source: true });
        assert!(!parse_start(br#"{"items":[{"path":"/mnt/usb0/a.p5z"}],"drive":"/data"}"#).unwrap().delete_source);
        for bad in [&br#"{"items":[],"drive":"/data"}"#[..], br#"{"drive":"/data"}"#, br#"{"items":[{"path":1}],"drive":"/data"}"#,
                    br#"{"items":[{"path":"a","x":1}],"drive":"/data"}"#, b"nope"] {
            assert_eq!(parse_start(bad), Err(Refusal::BadJson), "{}", String::from_utf8_lossy(bad));
        }
        let many = format!(r#"{{"items":[{}],"drive":"/data"}}"#, vec![r#"{"path":"/data/a.p5z"}"#; MAX_ITEMS + 1].join(","));
        assert_eq!(parse_start(many.as_bytes()), Err(Refusal::TooMany));
        assert_eq!(parse_cancel(br#"{"path":"/data/a.p5z"}"#), Ok(CancelReq::One("/data/a.p5z".into())));
        assert_eq!(parse_cancel(br#"{"all":true}"#), Ok(CancelReq::All));
        for bad in [&br#"{}"#[..], br#"{"all":false}"#, br#"{"path":"/a","all":true}"#] {
            assert_eq!(parse_cancel(bad), Err(Refusal::BadJson));
        }
    }

    #[test]
    fn drives_and_names() {
        assert_eq!(drive_of("/data/homebrew/a.p5z"), Some("/data"));
        assert_eq!(drive_of("/mnt/usb0/a.p5z"), Some("/mnt/usb0"));
        assert_eq!(drive_of("/mnt/ext1/homebrew/a.p5z"), Some("/mnt/ext1"));
        for p in ["/mnt/usb0", "/mnt/usb/a.p5z", "/mnt/usbx/a.p5z", "/mnt/sandbox/a.p5z", "/user/a.p5z", "data/a.p5z"] {
            assert_eq!(drive_of(p), None, "{p}");
        }
        for p in ["/mnt/usb0/../data/a.p5z", "/data/./a.p5z", "/data//a.p5z", "/data/homebrew/"] {
            assert!(!source_ok(p), "{p}");
        }
        assert!(source_ok("/mnt/usb0/homebrew/Game Name.p5z"));
        let dest = dest_of("/data", "/mnt/usb0/Game Name.p5z").unwrap();
        assert_eq!(dest, PathBuf::from("/data/homebrew/Game Name.p5z"));
        assert_eq!(partial_of(&dest), PathBuf::from("/data/homebrew/Game Name.p5z.maxpack-copy"));
        // The partial is never a .p5z, nor a receive's partial.
        assert!(!crate::p5z::is_p5z_name("Game Name.p5z.maxpack-copy"));
        assert!(!PARTIAL_SUFFIX.ends_with(".maxpack-recv"));
    }

    #[test]
    fn a_start_checks_every_game_then_the_room() {
        let drive = DriveFacts { mount: "/data".into(), free: 100 * GB };
        let none = |_: &Path| false;
        let ok = check_start(&req(&["/mnt/usb0/a.p5z", "/mnt/ext1/homebrew/b.p5z"], "/data"),
                             &[src("/mnt/usb0/a.p5z", 20 * GB), src("/mnt/ext1/homebrew/b.p5z", 30 * GB)], Some(&drive), &[], 0, none).unwrap();
        assert_eq!(ok.iter().map(|i| i.dest.clone()).collect::<Vec<_>>(),
                   [PathBuf::from("/data/homebrew/a.p5z"), PathBuf::from("/data/homebrew/b.p5z")]);
        assert!(ok.iter().all(|i| i.delete_source && i.drive == "/data"));
        // The drive asked for is not the one the console scans.
        assert_eq!(check_start(&req(&["/mnt/usb0/a.p5z"], "/mnt/usb1"), &[src("/mnt/usb0/a.p5z", GB)], Some(&drive), &[], 0, none),
                   Err(Refusal::BadDrive));
        assert_eq!(check_start(&req(&["/mnt/usb0/a.p5z"], "/data"), &[src("/mnt/usb0/a.p5z", GB)], None, &[], 0, none), Err(Refusal::BadDrive));
        // Each refusal names its game; the first one refuses the request.
        let r = |paths: &[&str], sources: &[SourceFacts]| check_start(&req(paths, "/data"), sources, Some(&drive), &[], 0, none);
        assert_eq!(r(&["/mnt/usb0/a.pkg"], &[src("/mnt/usb0/a.pkg", GB)]), Err(Refusal::NotP5z("/mnt/usb0/a.pkg".into())));
        assert_eq!(r(&["/mnt/usb0/a.p5z"], &[]), Err(Refusal::BadPath("/mnt/usb0/a.p5z".into())));
        let mut link = src("/mnt/usb0/a.p5z", GB);
        link.file = false;
        assert_eq!(r(&["/mnt/usb0/a.p5z"], &[link]), Err(Refusal::BadPath("/mnt/usb0/a.p5z".into())));
        assert_eq!(r(&["/user/a.p5z"], &[src("/user/a.p5z", GB)]), Err(Refusal::BadPath("/user/a.p5z".into())));
        assert_eq!(r(&["/data/homebrew/a.p5z"], &[src("/data/homebrew/a.p5z", GB)]), Err(Refusal::SameDrive("/data/homebrew/a.p5z".into())));
        // The same game asked twice, or two games of one name.
        assert_eq!(r(&["/mnt/usb0/a.p5z", "/mnt/usb0/a.p5z"], &[src("/mnt/usb0/a.p5z", GB)]), Err(Refusal::Exists("/mnt/usb0/a.p5z".into())));
        assert_eq!(r(&["/mnt/usb0/a.p5z", "/mnt/usb1/a.p5z"], &[src("/mnt/usb0/a.p5z", GB), src("/mnt/usb1/a.p5z", GB)]),
                   Err(Refusal::Exists("/mnt/usb1/a.p5z".into())));
        // Its name taken there (the file, or a copy of it under way), or the game being copied already.
        let taken = |p: &Path| p == Path::new("/data/homebrew/a.p5z");
        assert_eq!(check_start(&req(&["/mnt/usb0/a.p5z"], "/data"), &[src("/mnt/usb0/a.p5z", GB)], Some(&drive), &[], 0, taken),
                   Err(Refusal::Exists("/mnt/usb0/a.p5z".into())));
        // A partial a copy cut short left is no refusal (the copy deletes it first).
        let partial = |p: &Path| p == Path::new("/data/homebrew/a.p5z.maxpack-copy");
        assert!(check_start(&req(&["/mnt/usb0/a.p5z"], "/data"), &[src("/mnt/usb0/a.p5z", GB)], Some(&drive), &[], 0, partial).is_ok());
        let queued = [("/mnt/usb0/a.p5z".to_string(), PathBuf::from("/mnt/ext1/homebrew/a.p5z"))];
        assert_eq!(check_start(&req(&["/mnt/usb0/a.p5z"], "/data"), &[src("/mnt/usb0/a.p5z", GB)], Some(&drive), &queued, 0, none),
                   Err(Refusal::Exists("/mnt/usb0/a.p5z".into())));
        // What is already promised to that drive counts.
        assert_eq!(check_start(&req(&["/mnt/usb0/a.p5z"], "/data"), &[src("/mnt/usb0/a.p5z", 40 * GB)], Some(&drive), &[], 60 * GB, none),
                   Err(Refusal::NoSpace { need: 100 * GB + MARGIN, avail: 100 * GB }));
        // All of them together, each with the margin.
        let tight = DriveFacts { mount: "/data".into(), free: 2 * GB + 2 * MARGIN - 1 };
        assert_eq!(check_start(&req(&["/mnt/usb0/a.p5z", "/mnt/usb0/b.p5z"], "/data"), &[src("/mnt/usb0/a.p5z", GB), src("/mnt/usb0/b.p5z", GB)],
                               Some(&tight), &[], 0, none),
                   Err(Refusal::NoSpace { need: 2 * GB + 2 * MARGIN, avail: 2 * GB + 2 * MARGIN - 1 }));
    }

    #[test]
    fn answers() {
        assert_eq!(Refusal::Busy(Busy::Install).json()["code"], "install_running");
        assert_eq!(Refusal::Busy(Busy::Install).status(), 409);
        let v = Refusal::NoSpace { need: 5, avail: 3 }.json();
        assert_eq!((v["code"].as_str(), v["need"].as_u64(), v["avail"].as_u64(), v["ok"].as_bool()), (Some("no_space"), Some(5), Some(3), Some(false)));
        assert_eq!(Refusal::SameDrive("/data/a.p5z".into()).json()["path"], "/data/a.p5z");
        let i = Item { path: "/mnt/usb0/a.p5z".into(), dest: "/data/homebrew/a.p5z".into(), title_id: "PPSA01234".into(), name: "A".into(),
                       size: 1, drive: "/data".into(), delete_source: false };
        let done = last_json(3, &i, &End::Done { deleted: true, note: None });
        assert_eq!((done["seq"].as_u64(), done["code"].as_str(), done["deleted"].as_bool()), (Some(3), Some("done"), Some(true)));
        assert_eq!(last_json(4, &i, &End::Failed("damaged".into()))["detail"], "damaged");
        assert_eq!(last_json(5, &i, &End::Cancelled)["code"], "cancelled");
    }
}
