//! Live cheats (DESIGN.md "Live cheats"): the cheat files (`.json`, `.shn`) in /data/maxpack/cheats for the game
//! running now, read and switched on or off in the game's memory (ps5/cheats.c), and fetched for it from the two
//! GPL cheat collections when the user asks. The checks are maxpack_logic::cheats: nothing is
//! written unless every patch of the cheat holds exactly the bytes it expects, and every write is read back.
use maxpack_logic::cheats::{self as logic, CheatFile, Mod, Verdict};
use serde_json::{json, Value};
use std::ffi::{c_char, c_int, CString};
use std::fs;
use std::path::{Path, PathBuf};

extern "C" {
    fn mp_proc_read(pid: c_int, addr: u64, buf: *mut u8, len: usize) -> c_int;
    fn mp_proc_write(pid: c_int, addr: u64, buf: *const u8, len: usize) -> c_int;
    fn mp_proc_read_mdbg(pid: c_int, addr: u64, buf: *mut u8, len: usize) -> c_int;
    fn mp_proc_module_base(pid: c_int, name: *const c_char, out: *mut c_char, cap: usize) -> u64;
}

/// The user's cheat files (`<TID>_<version>[_<process>].json` or `.shn`).
pub(crate) const DIR: &str = "/data/maxpack/cheats";
/// A cheat file larger than this is refused. ponytail: the upload is a whole request, so web::MAX_REQUEST (16 KiB)
/// limits it first; larger files come from the collections (`fetch`) or go in by FTP until the PC app sends them.
const MAX_FILE: usize = 4 << 20;
/// The collections `fetch` reads, in this order (the first one's file wins when two have it): GitHub repository,
/// its branch, the folder that holds the index files, and the name shown. The first two are GPL-3.0; the third states
/// no licence (THIRD_PARTY_NOTICES). None is shipped; only `.json` and `.shn` data is taken, when the user asks.
const SOURCES: [(&str, &str, &str, &str); 3] = [
    ("etaHEN/PS5_Cheats", "main", "", "etaHEN"),
    ("GoldHEN/GoldHEN_Cheat_Repository", "main", "", "GoldHEN"),
    ("TeeKay87/HEN-Cheats-Collection", "master", "cheats/", "HEN Cheats Collection"),
];
const INDEXES: [&str; 2] = ["json", "shn"];
/// An index larger than this is refused (they are under 100 KB today).
const MAX_INDEX: usize = 2 << 20;

pub(crate) fn refuse(status: u16, code: &str, detail: impl Into<String>) -> (u16, Value) {
    (status, json!({"ok": false, "code": code, "detail": detail.into()}))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// The game running now: title id, its content version, its pid.
pub(crate) struct Game {
    pub(crate) tid: String,
    pub(crate) version: String,
    pub(crate) pid: libc::pid_t,
}

/// The content version of `tid`: the installed copy's appmeta, else the copy MaxPack registered.
fn version_of(tid: &str) -> String {
    let places = [format!("/system_data/priv/appmeta/{tid}/param.json"), format!("/system_ex/app/{tid}/sce_sys/param.json")];
    for p in places {
        if let Some(v) = fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            if let Some(s) = v["contentVersion"].as_str().filter(|s| !s.is_empty()) {
                return s.to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn running_game() -> Result<Game, (u16, Value)> {
    let tids = crate::launch::games_running().map_err(|e| refuse(500, "proc_walk", e.to_string()))?;
    let Some(tid) = tids.into_iter().next() else {
        return Err(refuse(409, "no_game", "no game is running"));
    };
    let pid = crate::launch::find_title_pid(&tid).ok_or_else(|| refuse(409, "no_game", format!("{tid} has no process")))?;
    Ok(Game { version: version_of(&tid), tid, pid })
}

/// The base of the cheat file's module (`process`, usually eboot.bin) in the game, and what was tried.
pub(crate) fn base_of(pid: libc::pid_t, process: &str) -> (u64, Value) {
    let name = CString::new(process).unwrap_or_else(|_| CString::new("eboot.bin").unwrap());
    let mut out = vec![0u8; 512];
    // SAFETY: `out` is writable for its length; the C side writes a NUL-terminated string within it.
    let base = unsafe { mp_proc_module_base(pid, name.as_ptr(), out.as_mut_ptr() as *mut c_char, out.len()) };
    let len = out.iter().position(|&b| b == 0).unwrap_or(0);
    let note = serde_json::from_slice(&out[..len]).unwrap_or(Value::Null);
    (base, note)
}

fn read(pid: libc::pid_t, addr: u64, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` is writable for `len` bytes.
    (unsafe { mp_proc_read(pid, addr, buf.as_mut_ptr(), len) } == 0).then_some(buf)
}

fn read_mdbg(pid: libc::pid_t, addr: u64, len: usize) -> Result<Vec<u8>, i32> {
    let mut buf = vec![0u8; len];
    // SAFETY: as `read`.
    match unsafe { mp_proc_read_mdbg(pid, addr, buf.as_mut_ptr(), len) } {
        0 => Ok(buf),
        rc => Err(rc),
    }
}

/// What each patch of `m` holds now (an empty Vec where it could not be read: never equal to any patch).
fn current(pid: libc::pid_t, m: &Mod, base: u64) -> Vec<Vec<u8>> {
    m.patches.iter().map(|p| read(pid, logic::addr(p, base), p.on.len()).unwrap_or_default()).collect()
}

fn load(name: &str) -> Result<CheatFile, (u16, Value)> {
    if !logic::safe_file_name(name) {
        return Err(refuse(400, "bad_name", "expected file=<name>.json or .shn"));
    }
    let bytes = fs::read(Path::new(DIR).join(name)).map_err(|e| refuse(404, "no_file", e.to_string()))?;
    logic::parse_file(name, &bytes).map_err(|e| refuse(422, "bad_file", e))
}

/// The cheat files there are, by name.
fn files() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(DIR)
        .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| logic::safe_file_name(n)).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// GET /api/cheats: the game running now (or null) and every cheat file, with the cheats of the files that fit it
/// and each cheat's state read from the game (true on, false off, null neither: another version or changed).
pub fn list() -> (u16, Value) {
    let game = running_game().ok();
    let mut out = Vec::new();
    for name in files() {
        let fits = game.as_ref().is_some_and(|g| logic::file_matches(&name, &g.tid, &g.version));
        let mut v = json!({"file": name, "matches": fits});
        match fs::read(Path::new(DIR).join(&name)).map_err(|e| e.to_string()).and_then(|b| logic::parse_file(&name, &b)) {
            Err(e) => v["error"] = json!(e),
            Ok(f) => {
                v["name"] = json!(f.name);
                v["credits"] = json!(f.credits);
                if let (true, Some(g)) = (fits, game.as_ref()) {
                    let (base, _) = base_of(g.pid, &f.process);
                    v["mods"] = f
                        .mods
                        .iter()
                        .map(|m| {
                            let on = if m.pointer.is_some() {
                                Some(crate::finder::chain_is_on(&name, &m.name, g.pid))
                            } else {
                                (base != 0).then(|| logic::state(m, &current(g.pid, m, base))).flatten()
                            };
                            json!({"name": m.name, "hint": m.hint, "on": on})
                        })
                        .collect();
                }
            }
        }
        out.push(v);
    }
    let g = game.map(|g| json!({"title_id": g.tid, "version": g.version, "pid": g.pid}));
    (200, json!({"ok": true, "game": g, "dir": DIR, "files": out}))
}

/// GET /api/cheats/probe?file=: reads only. The module base (and how it was found), and for every patch of every
/// cheat its address, the bytes there by the page walk and by mdbg, and whether they are the expected ones.
pub fn probe(query: &str) -> (u16, Value) {
    let name = maxpack_logic::receive::query_param(query, "file").unwrap_or("").to_string();
    let f = match load(&name) {
        Ok(f) => f,
        Err(r) => return r,
    };
    let g = match running_game() {
        Ok(g) => g,
        Err(r) => return r,
    };
    let (base, note) = base_of(g.pid, &f.process);
    let mods: Vec<Value> = f
        .mods
        .iter()
        .map(|m| {
            let patches: Vec<Value> = m
                .patches
                .iter()
                .map(|p| {
                    let a = logic::addr(p, base);
                    let walk = read(g.pid, a, p.on.len());
                    let mdbg = match read_mdbg(g.pid, a, p.on.len()) {
                        Ok(b) => json!(hex(&b)),
                        Err(rc) => json!({"rc": rc}),
                    };
                    json!({
                        "offset": format!("{:#x}", p.offset), "addr": format!("{a:#x}"),
                        "walk": walk.as_deref().map(hex),
                        "mdbg": mdbg,
                        "expected": hex(&p.expected), "on": hex(&p.on),
                        "is_expected": walk.as_deref() == Some(&p.expected[..]), "is_on": walk.as_deref() == Some(&p.on[..]),
                    })
                })
                .collect();
            json!({"name": m.name, "patches": patches})
        })
        .collect();
    log!("[cheats] probe {name}: {} {} pid {} base {base:#x}", g.tid, g.version, g.pid);
    (
        200,
        json!({"ok": true, "title_id": g.tid, "version": g.version, "pid": g.pid,
               "file_matches": logic::file_matches(&name, &g.tid, &g.version),
               "base": format!("{base:#x}"), "base_note": note, "mods": mods}),
    )
}

/// POST /api/cheats/toggle `{"file", "mod" (its name or index), "on": bool}`: the checked writes, then each one read
/// back. Refused when the file is not for the game and version running now.
pub fn toggle(body: &[u8]) -> (u16, Value) {
    let Ok(req) = serde_json::from_slice::<Value>(body) else {
        return refuse(400, "bad_request", "expected JSON {file, mod, on}");
    };
    let (Some(name), Some(on)) = (req["file"].as_str(), req["on"].as_bool()) else {
        return refuse(400, "bad_request", "expected JSON {file, mod, on}");
    };
    let f = match load(name) {
        Ok(f) => f,
        Err(r) => return r,
    };
    let g = match running_game() {
        Ok(g) => g,
        Err(r) => return r,
    };
    if !logic::file_matches(name, &g.tid, &g.version) {
        return refuse(409, "other_game", format!("{name} is not for {} {}", g.tid, g.version));
    }
    let m = match &req["mod"] {
        Value::Number(n) => n.as_u64().and_then(|i| f.mods.get(i as usize)),
        Value::String(s) => f.mods.iter().find(|m| &m.name == s),
        _ => None,
    };
    let Some(m) = m else {
        return refuse(404, "no_mod", "no such cheat in the file");
    };
    let (base, _) = base_of(g.pid, &f.process);
    if base == 0 {
        return refuse(500, "no_base", format!("{} not found in the game", f.process));
    }
    if let Some(p) = &m.pointer {
        return match crate::finder::chain_switch(name, &m.name, g.pid, base, p, on) {
            Ok(()) => {
                log!("[cheats] {} {} {:?} (chain) {}", g.tid, g.version, m.name, if on { "on" } else { "off" });
                (200, json!({"ok": true, "done": "written", "on": on}))
            }
            Err(r) => r,
        };
    }
    let writes = match logic::plan(m, base, on, &current(g.pid, m, base)) {
        Verdict::Already => return (200, json!({"ok": true, "done": "already", "on": on})),
        Verdict::Mismatch { index, found, wanted } => {
            log!("[cheats] {} {:?} not switched: patch {index} holds {} not {}", g.tid, m.name, hex(&found), hex(&wanted));
            return refuse(409, "mismatch", format!("patch {index} holds {} not {}", hex(&found), hex(&wanted)));
        }
        Verdict::Ready(w) => w,
    };
    let mut back = Vec::new();
    for w in &writes {
        // SAFETY: `w.bytes` is readable for its length.
        let rc = unsafe { mp_proc_write(g.pid, w.addr, w.bytes.as_ptr(), w.bytes.len()) };
        let got = read(g.pid, w.addr, w.bytes.len());
        let ok = rc == 0 && got.as_deref() == Some(&w.bytes[..]);
        back.push(json!({"addr": format!("{:#x}", w.addr), "rc": rc, "read_back": got.as_deref().map(hex), "ok": ok}));
        if !ok {
            log!("[cheats] {} {:?}: write at {:#x} failed (rc {rc})", g.tid, m.name, w.addr);
            return (500, json!({"ok": false, "code": "write_failed", "writes": back}));
        }
    }
    log!("[cheats] {} {} {:?} {}", g.tid, g.version, m.name, if on { "on" } else { "off" });
    (200, json!({"ok": true, "done": "written", "on": on, "writes": back}))
}

/// Writes `body` as cheat file `name` (through a `.part` file and a rename, so a half-written file is never read).
pub(crate) fn keep(name: &str, body: &[u8]) -> std::io::Result<()> {
    let dir = PathBuf::from(DIR);
    let tmp = dir.join(format!(".{name}.part"));
    let done = fs::create_dir_all(&dir).and_then(|_| fs::write(&tmp, body)).and_then(|_| fs::rename(&tmp, dir.join(name)));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// POST /api/cheats/upload?name=<file>.json (or .shn) with the file as the body: kept in /data/maxpack/cheats when it
/// parses.
pub fn upload(query: &str, body: &[u8]) -> (u16, Value) {
    let name = maxpack_logic::receive::query_param(query, "name").unwrap_or("");
    if !logic::safe_file_name(name) {
        return refuse(400, "bad_name", "expected name=<file>.json or .shn");
    }
    if body.len() > MAX_FILE {
        return refuse(413, "too_large", "the file is too large");
    }
    let f = match logic::parse_file(name, body) {
        Ok(f) => f,
        Err(e) => return refuse(422, "bad_file", e),
    };
    if let Err(e) = keep(name, body) {
        return refuse(500, "write", e.to_string());
    }
    log!("[cheats] kept {name}: {} cheats", f.mods.len());
    (200, json!({"ok": true, "file": name, "name": f.name, "mods": f.mods.len()}))
}

/// POST /api/cheats/fetch: the cheat files the collections (SOURCES) have for the game running now and its version,
/// downloaded into /data/maxpack/cheats. A file already there is left as it is (the user's own copy wins); a file
/// that does not parse is not kept. The reply lists what was kept, what was there already, what failed, and, when
/// nothing fits this version, the versions the collections have for the game.
pub fn fetch() -> (u16, Value) {
    let g = match running_game() {
        Ok(g) => g,
        Err(r) => return r,
    };
    let have = files();
    let (mut saved, mut existing, mut failed, mut others, mut reached) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), 0);
    let mut seen: Vec<String> = Vec::new();
    // the bytes of this game's files kept so far: a collection that has another's file under another name adds nothing
    let mut bodies: Vec<Vec<u8>> =
        have.iter().filter(|h| logic::file_matches(h, &g.tid, &g.version)).filter_map(|h| fs::read(Path::new(DIR).join(h)).ok()).collect();
    for (repo, branch, dir, label) in SOURCES {
        for kind in INDEXES {
            let base = format!("https://raw.githubusercontent.com/{repo}/{branch}/{dir}");
            let base = base.trim_end_matches('/');
            let index = match crate::net::https_get(&format!("{base}/{kind}.txt"), MAX_INDEX) {
                Ok(b) => {
                    reached += 1;
                    String::from_utf8_lossy(&b).into_owned()
                }
                Err(e) => {
                    log!("[cheats] fetch {label} {kind}.txt: {e}");
                    failed.push(json!({"source": label, "file": format!("{kind}.txt"), "detail": e.to_string()}));
                    continue;
                }
            };
            let (fits, other) = logic::index_for(&index, &g.tid, &g.version);
            others.extend(other);
            for e in fits {
                let key = e.file.to_ascii_lowercase();
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                if have.iter().any(|h| h.eq_ignore_ascii_case(&e.file)) {
                    existing.push(json!(e.file));
                    continue;
                }
                let body = match crate::net::https_get(&format!("{base}/{kind}/{}", e.file), MAX_FILE) {
                    // the same file under another name is there already: said so, or the page would say "nothing"
                    Ok(b) if bodies.contains(&b) => {
                        existing.push(json!(e.file));
                        continue;
                    }
                    other => other,
                };
                let got = body
                    .map_err(|err| err.to_string())
                    .and_then(|b| logic::parse_file(&e.file, &b).map(|f| (b, f)))
                    .and_then(|(b, f)| keep(&e.file, &b).map(|_| (b, f)).map_err(|err| err.to_string()));
                match got {
                    Ok((b, f)) => {
                        bodies.push(b);
                        log!("[cheats] fetched {} from {label}: {} cheats", e.file, f.mods.len());
                        saved.push(json!({"file": e.file, "source": label, "name": f.name, "mods": f.mods.len()}));
                    }
                    Err(err) => {
                        log!("[cheats] fetch {} from {label}: {err}", e.file);
                        failed.push(json!({"source": label, "file": e.file, "detail": err}));
                    }
                }
            }
        }
    }
    if reached == 0 {
        return (502, json!({"ok": false, "code": "offline", "detail": "the cheat collections could not be reached", "failed": failed}));
    }
    others.sort();
    others.dedup();
    log!("[cheats] fetch {} {}: {} kept, {} there already, {} failed", g.tid, g.version, saved.len(), existing.len(), failed.len());
    (
        200,
        json!({"ok": true, "title_id": g.tid, "version": g.version, "saved": saved, "existing": existing,
               "failed": failed, "other_versions": others}),
    )
}

/// POST /api/cheats/delete `{"file"}`.
/// GET /api/cheats/export?file=<name>&as=json|shn: cheat file `name` written in the other tools' format, as a
/// download (the copy is kept in /data/maxpack/finder/export.<as> while it is sent). `.mc4` is not written: it is
/// encrypted with a key MaxPack does not carry.
pub fn export(query: &str) -> Result<(PathBuf, u64, String), (u16, Value)> {
    let q = |k| maxpack_logic::receive::query_param(query, k).unwrap_or_default();
    let (name, ext) = (q("file"), q("as"));
    if !logic::safe_file_name(name) || !(ext == "json" || ext == "shn") {
        return Err(refuse(400, "bad_name", "expected ?file=<cheat file>&as=json|shn"));
    }
    let bytes = fs::read(Path::new(DIR).join(name)).map_err(|e| refuse(404, "no_file", e.to_string()))?;
    let f = logic::parse_file(name, &bytes).map_err(|e| refuse(422, "unreadable", e))?;
    let text = if ext == "shn" { logic::to_shn(&f) } else { logic::to_json(&f) };
    let out = PathBuf::from(format!("/data/maxpack/finder/export.{ext}"));
    let _ = fs::create_dir_all("/data/maxpack/finder");
    fs::write(&out, text.as_bytes()).map_err(|e| refuse(500, "write_failed", e.to_string()))?;
    Ok((out, text.len() as u64, logic::export_name(name, ext)))
}

pub fn delete(body: &[u8]) -> (u16, Value) {
    let name = serde_json::from_slice::<Value>(body).ok().and_then(|v| v["file"].as_str().map(str::to_string)).unwrap_or_default();
    if !logic::safe_file_name(&name) {
        return refuse(400, "bad_name", "expected JSON {file}");
    }
    match fs::remove_file(Path::new(DIR).join(&name)) {
        Ok(()) => (200, json!({"ok": true})),
        Err(e) => refuse(404, "no_file", e.to_string()),
    }
}
