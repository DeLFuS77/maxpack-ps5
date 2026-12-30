//! Self-update (maxpack_logic::update): the latest release of DeLFuS77/maxpack-ps5, looked at once
//! per start and when the page asks (POST /api/self_update/check), and, when the page asks (POST
//! /api/self_update), its signed SHA256SUMS checked (the author's release keys, the release's own
//! version), then its maxpack.elf downloaded and checked against that list, saved, and sent to
//! elfldr. The new copy then takes the web port (web::take_port asks this copy to quit, which waits
//! for a running scan pass). Saved means: the tile's copy (SELF_COPY) and the file this build was
//! started from in a payload loader's folder are replaced (temp file, fsync, rename), each keeping
//! the version it held as `<name>.old`, which "go back" (POST /api/self_update/back) puts back. A
//! console with no internet gets the same three files pushed (PUT /api/self_update/file, from the PC
//! or the page) and checks them itself the same way. While the repository has no published release
//! the look gets a 404: one log line, nothing offered, no retry. Nothing is downloaded until the
//! secure-connection self-test (src/tls.rs) has passed on this console: the page says so instead of
//! offering Update.

use maxpack_logic::self_copy::{old_of, replace_keeping_old};
use maxpack_logic::update::{self as logic, Fail, Latest, LookFailed, Offer, Updater, RELEASE_KEYS};
use std::io::Write;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const ELFLDR: ([u8; 4], u16) = ([127, 0, 0, 1], 9021);
const RUNNING: &str = env!("CARGO_PKG_VERSION");

/// The offer found at start and the update in flight.
static UPDATER: Mutex<Updater> = Mutex::new(Updater::new());

fn updater() -> MutexGuard<'static, Updater> {
    UPDATER.lock().unwrap_or_else(|e| e.into_inner())
}

/// An update runs or its ELF was sent less than HOLD_MS ago: the scan loop starts no pass.
pub fn holding() -> bool {
    updater().holding(crate::sys::uptime_ms())
}

/// `{version, size, tls_passed}` of the newer release found (/api/state `update`), None when there is
/// none. `tls_passed` false: the page asks for the secure-connection check first.
pub fn available() -> Option<serde_json::Value> {
    let offer = updater().offer().map(|o| (o.version.clone(), o.elf.size));
    offer.map(|(version, size)| serde_json::json!({"version": version, "size": size, "tls_passed": crate::tls::passed()}))
}

/// The version before the last update is kept (`<SELF_COPY>.old`): the page offers to go back.
pub fn previous_kept() -> bool {
    std::fs::metadata(old_of(Path::new(crate::SELF_COPY))).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// How a look at the latest release ended.
enum Look {
    Newer(String),
    Latest(String),
    NoRelease,
    Unusable(String),
    Failed(String),
}

/// One look at the latest release: `tries` at most, LOOK_DELAY_SECS apart, and only after no answer or a
/// server error (the console may not be online yet; not an answer over LATEST_MAX, which stays over it).
/// A newer release becomes the offer only once its signed list checks out (`signed`); one log line says how
/// it ended.
fn look(tries: u32) -> Look {
    let url = logic::LATEST_URL;
    let mut n = 0;
    let body = loop {
        n += 1;
        match crate::net::https_get(url, logic::LATEST_MAX) {
            Ok(b) => break b,
            Err(e) => match logic::look_failed(crate::net::status_of(&e)) {
                LookFailed::NoRelease => {
                    log!("update: no published release of {} (HTTP 404: none yet, or the repository is private); nothing offered", logic::REPO);
                    return Look::NoRelease;
                }
                LookFailed::TryAgain if n < tries && !crate::net::too_large(&e) => {
                    std::thread::sleep(Duration::from_secs(logic::LOOK_DELAY_SECS));
                }
                _ => {
                    log!("update: {e} (try {n} of {tries}); nothing offered");
                    return Look::Failed(e.to_string());
                }
            },
        }
    };
    match logic::latest(&body, RUNNING) {
        Latest::Newer(o) => match signed(&o) {
            Ok(_) => {
                log!("update: {} is available and signed (running {RUNNING})", o.version);
                let v = o.version.clone();
                updater().set_offer(Some(o));
                Look::Newer(v)
            }
            Err(f) => {
                log!("update: {} is not offered ({}): {}", o.version, f.code(), f.detail());
                if matches!(f, Fail::Download(_)) { Look::Failed(f.detail()) } else { Look::Unusable(f.detail()) }
            }
        },
        Latest::NotNewer(tag) => {
            log!("update: the latest release is {tag}, running {RUNNING}: nothing to offer");
            Look::Latest(tag)
        }
        Latest::Unusable(why) => {
            log!("update: the latest release is not offered: {why}");
            Look::Unusable(why)
        }
    }
}

/// The start-up look, in its own thread: once per start, LOOK_TRIES at most.
pub fn spawn_check() {
    std::thread::spawn(|| {
        look(logic::LOOK_TRIES);
    });
}

/// POST /api/self_update/check: one look now, one try (the person waits for it). `{result, update}`:
/// result `newer`, `latest` (with `tag`), `none` (no published release, or the latest is not offered:
/// unsigned, say) or `offline` (GitHub did not answer as expected); update as /api/state's.
pub fn check_now() -> serde_json::Value {
    let (result, tag) = match look(1) {
        Look::Newer(v) => ("newer", Some(v)),
        Look::Latest(v) => ("latest", Some(v)),
        Look::NoRelease | Look::Unusable(_) => ("none", None),
        Look::Failed(_) => ("offline", None),
    };
    serde_json::json!({"result": result, "tag": tag, "update": available()})
}

/// Downloads release `version` (it must be the one offered), checks its signature and its ELF, saves it
/// and sends it to elfldr. `paused`: a game runs (the new copy's take-over would be refused), asked before
/// and again after the download; `pass_idle`: no scan pass holds State::work, asked once the update is
/// under way (a later pass then waits on `holding`); `installer_idle`: the installer copies nothing
/// (quitting would pause it), asked before and again after the download. Refused (TlsUnchecked) until
/// the secure-connection self-test has passed on this console.
pub fn install(version: &str, paused: &dyn Fn() -> bool, pass_idle: &dyn Fn() -> bool, installer_idle: &dyn Fn() -> bool)
    -> Result<(), Fail> {
    let (tls, game) = (crate::tls::passed(), paused());
    let offer = match updater().begin(version, tls, game, crate::sys::uptime_ms()) {
        Ok(o) => o,
        Err(f) => {
            log!("update: {version} refused ({}): {}", f.code(), f.detail());
            return Err(f);
        }
    };
    let r = idle(pass_idle, installer_idle).and_then(|()| download_and_send(&offer, paused, installer_idle));
    updater().end(r.is_ok(), crate::sys::uptime_ms());
    match &r {
        Ok(()) => log!("update: {} ({} bytes) is signed, matches its SHA256SUMS, is saved and went to elfldr; the new copy takes over", offer.version, offer.elf.size),
        Err(f) => log!("update: {} not installed ({}): {}", offer.version, f.code(), f.detail()),
    }
    r
}

fn idle(pass_idle: &dyn Fn() -> bool, installer_idle: &dyn Fn() -> bool) -> Result<(), Fail> {
    if !pass_idle() {
        Err(Fail::ScanRunning)
    } else if !installer_idle() {
        Err(Fail::InstallRunning)
    } else {
        Ok(())
    }
}

/// The release's SHA256SUMS, downloaded with its signature and checked (the release keys, the release's own
/// version): before a release is offered, and again before its ELF is downloaded.
fn signed(o: &Offer) -> Result<Vec<u8>, Fail> {
    // ponytail: one try each: the person waits for the answer in the page and can press Update again.
    let sums = crate::net::https_get(&o.sums.url, logic::SUMS_MAX).map_err(|e| Fail::Download(e.to_string()))?;
    let sig = crate::net::https_get(&o.sig.url, logic::SIG_MAX).map_err(|e| Fail::Download(e.to_string()))?;
    logic::check_list(&sums, &sig, &o.version, &RELEASE_KEYS).map_err(Fail::Signature)?;
    Ok(sums)
}

fn download_and_send(o: &Offer, paused: &dyn Fn() -> bool, installer_idle: &dyn Fn() -> bool) -> Result<(), Fail> {
    probe_elfldr()?;
    // The signature first: nothing else is downloaded for a list the release keys did not sign.
    let sums = signed(o)?;
    let elf = crate::net::https_get(&o.elf.url, logic::ELF_MAX).map_err(|e| Fail::Download(e.to_string()))?;
    logic::verify(&elf, o, &sums).map_err(Fail::Verify)?;
    // Asked again: the download takes a while, and a game or an install may have started meanwhile.
    if paused() {
        return Err(Fail::GameRunning);
    }
    if !installer_idle() {
        return Err(Fail::InstallRunning);
    }
    save(&elf, "update");
    send(&elf)
}

/// PUT /api/self_update/file: an update pushed with its signed list (the PC's, or files the page picked),
/// checked as a download is (maxpack_logic::update::check_pushed), saved and sent to elfldr. Ok: the
/// release tag it installed. The same waits as `install`, but no secure-connection check: nothing is
/// downloaded.
pub fn install_pushed(elf: &[u8], sums: &[u8], sig: &[u8], paused: &dyn Fn() -> bool, pass_idle: &dyn Fn() -> bool,
    installer_idle: &dyn Fn() -> bool) -> Result<String, Fail> {
    if let Err(f) = updater().begin_local(paused(), crate::sys::uptime_ms()) {
        log!("update: pushed file refused ({}): {}", f.code(), f.detail());
        return Err(f);
    }
    let r = idle(pass_idle, installer_idle)
        .and_then(|()| logic::check_pushed(elf, sums, sig, RUNNING, &RELEASE_KEYS))
        .and_then(|tag| {
            probe_elfldr()?;
            save(elf, "pushed update");
            send(elf).map(|()| tag)
        });
    updater().end(r.is_ok(), crate::sys::uptime_ms());
    match &r {
        Ok(tag) => log!("update: pushed {tag} ({} bytes) is signed, matches its SHA256SUMS, is saved and went to elfldr", elf.len()),
        Err(f) => log!("update: pushed file not installed ({}): {}", f.code(), f.detail()),
    }
    r
}

/// POST /api/self_update/back: the version kept before the last update (`<SELF_COPY>.old`) goes back in
/// place (the current one becomes the `.old`, so going back can be undone the same way) and to elfldr.
pub fn go_back(paused: &dyn Fn() -> bool, pass_idle: &dyn Fn() -> bool, installer_idle: &dyn Fn() -> bool) -> Result<(), Fail> {
    if let Err(f) = updater().begin_local(paused(), crate::sys::uptime_ms()) {
        log!("update: going back refused ({}): {}", f.code(), f.detail());
        return Err(f);
    }
    let r = idle(pass_idle, installer_idle).and_then(|()| {
        let old = std::fs::read(old_of(Path::new(crate::SELF_COPY))).map_err(|_| Fail::NoPrevious)?;
        if !logic::is_module(&old) {
            return Err(Fail::NoPrevious);
        }
        probe_elfldr()?;
        save(&old, "going back");
        send(&old)
    });
    updater().end(r.is_ok(), crate::sys::uptime_ms());
    match &r {
        Ok(()) => log!("update: went back to the previous version"),
        Err(f) => log!("update: going back failed ({}): {}", f.code(), f.detail()),
    }
    r
}

/// Saves a checked ELF where it is started from: the tile's copy and, when this build was started from a
/// payload loader's folder, that file too (so the loader starts the new version, and the old build does not
/// put itself back as the tile's copy at the next start). Each keeps its previous version. A failure is
/// logged: the ELF still goes to elfldr.
fn save(elf: &[u8], what: &str) {
    crate::rest::wait_awake();
    let mut paths = vec![PathBuf::from(crate::SELF_COPY)];
    paths.extend(crate::own_elf().filter(|p| p.as_path() != Path::new(crate::SELF_COPY)));
    for p in paths {
        match replace_keeping_old(&p, elf) {
            Ok(()) => log!("update: {what}: saved {} ({} bytes), the previous one kept as {}", p.display(), elf.len(), old_of(&p).display()),
            Err(e) => log!("update: {what}: save {}: {e}", p.display()),
        }
    }
}

fn elfldr_addr() -> SocketAddr {
    SocketAddr::from(ELFLDR)
}

fn connect() -> Result<TcpStream, Fail> {
    let addr = elfldr_addr();
    TcpStream::connect_timeout(&addr, Duration::from_secs(1)).map_err(|e| Fail::NoElfldr(format!("{addr}: {e}")))
}

/// elfldr answers: checked before anything is downloaded or saved; the probe connection is closed at once.
fn probe_elfldr() -> Result<(), Fail> {
    connect().map(drop)
}

fn send(elf: &[u8]) -> Result<(), Fail> {
    let mut s = connect()?;
    // A stalled elfldr must not hold this request (and the update) for good.
    let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
    s.write_all(elf)
        .and_then(|()| s.shutdown(Shutdown::Write))
        .map_err(|e| Fail::Send(format!("{} bytes to {}: {e}", elf.len(), elfldr_addr())))
}
