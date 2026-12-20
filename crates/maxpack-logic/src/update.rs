//! Self-update of the payload (src/update.rs): the latest release of DeLFuS77/maxpack-ps5 on
//! GitHub, looked at once per start or when the page asks, and, when the page asks, its
//! `maxpack.elf`, taken only once its author's signature is checked. The release's `SHA256SUMS` must
//! be signed (`SHA256SUMS.minisig`, minisign, Ed25519 over its BLAKE2b-512) by one of the two release
//! keys built in, with the trusted comment `MaxPack for the console X.Y.Z` naming the release's own
//! version; only then is the ELF downloaded, and its SHA-256 must be the one the signed list gives.
//! The PC (or the page, from a file) may push the same three files instead: checked the same way.
//! Here: which release is offered and with which assets, what a failed look means, the signature
//! and checksum checks, and the state that keeps scan passes and a second update off while one runs.
//! Nothing here touches the network.

/// The repository whose releases are looked at.
pub const REPO: &str = "DeLFuS77/maxpack-ps5";
/// GitHub's latest published release (not a draft, not a pre-release). 404 while there is none,
/// and while the repository is private (the request carries no token).
pub const LATEST_URL: &str = "https://api.github.com/repos/DeLFuS77/maxpack-ps5/releases/latest";
/// The release assets: the payload, and the checksums the release job writes (`sha256sum`).
pub const ELF_ASSET: &str = "maxpack.elf";
pub const SUMS_ASSET: &str = "SHA256SUMS";
/// The author's signature of SHA256SUMS (`minisign -S`, prehashed).
pub const SIG_ASSET: &str = "SHA256SUMS.minisig";
/// What the signature's trusted comment says before the version: `MaxPack for the console 1.7.0`.
/// The PC's releases sign `MaxPack 1.7.0`, so a PC list is never taken here.
pub const SIGNED_PREFIX: &str = "MaxPack for the console ";
/// The public keys the releases are signed with (minisign, the second line of minisign.pub): the
/// author's main key and a spare one kept apart, which signs if the first is lost. The same keys sign
/// the PC's releases.
pub const RELEASE_KEYS: [&str; 2] = [
    "RWTyAEn0BgMwZEHfYfKbB2GIONHfe8HIu2rAcGUFe2fss7QzuqAIx0JO",
    "RWSwZ/WBGJKQcKPQwd4YxKTuNHbKzkUcqCgpbTKm5MYhUqhdxbbv6UZj",
];
/// Read limits: the API answer, SHA256SUMS and the ELF.
pub const LATEST_MAX: usize = 1 << 20;
pub const SUMS_MAX: usize = 64 << 10;
pub const SIG_MAX: usize = 4 << 10;
pub const ELF_MAX: usize = 32 << 20;
/// The most a push (`split_push`) may carry: the three files.
pub const PUSH_MAX: usize = ELF_MAX + SUMS_MAX + SIG_MAX;
/// The start-up look: at most this many tries, this far apart, and only after no answer or a server
/// error (`look_failed`).
pub const LOOK_TRIES: u32 = 3;
pub const LOOK_DELAY_SECS: u64 = 20;
/// After the ELF went to elfldr: no scan pass and no second update for this long, so the new copy
/// finds no build to wait for. It runs out by itself, so a new copy that never starts only delays
/// the scan.
pub const HOLD_MS: u64 = 90_000;

/// A release asset: its download URL and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub url: String,
    pub size: usize,
}

/// A newer release the page offers: its tag and the three assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub version: String,
    pub elf: Asset,
    pub sums: Asset,
    pub sig: Asset,
}

/// What the latest release is to the running copy.
#[derive(Debug, PartialEq, Eq)]
pub enum Latest {
    /// Newer, with the three assets: offered (the signature is checked once downloaded).
    Newer(Offer),
    /// The running version or older (its tag): nothing offered.
    NotNewer(String),
    /// Not offered, and why (for the log): no ELF, SHA256SUMS or signature, an asset elsewhere, a tag that is
    /// not `vX.Y.Z`, a draft or a pre-release, an answer that does not parse.
    Unusable(String),
}

/// `vX.Y.Z` or `X.Y.Z`, numbers only: a pre-release name (`-beta.1`) is never offered.
fn plain_version(v: &str) -> Option<(u32, u32, u32)> {
    let v = v.strip_prefix('v').unwrap_or(v);
    // Digits only: u32's parse would also take "+1".
    let mut it = v.split('.').map(|p| if p.bytes().all(|b| b.is_ascii_digit()) { p.parse::<u32>().ok() } else { None });
    let r = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(r)
}

/// The running version: `X.Y.Z`, or a pre-release of it (`X.Y.Z-beta.1`, true), which comes before
/// `X.Y.Z`.
fn running_version(v: &str) -> Option<((u32, u32, u32), bool)> {
    match v.split_once('-') {
        None => plain_version(v).map(|n| (n, false)),
        Some((n, pre)) if !pre.is_empty() && pre.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') => {
            plain_version(n).map(|n| (n, true))
        }
        Some(_) => None,
    }
}

/// Whether release `new` (X.Y.Z) is newer than the running `cur`: a pre-release running is offered
/// its own final version too.
fn is_newer(new: (u32, u32, u32), (cur, pre): ((u32, u32, u32), bool)) -> bool {
    new > cur || (new == cur && pre)
}

/// The asset `name` of release `tag` of `repo`: exactly one, at that repository's download URL for
/// that tag, not empty and within `max`. Also the ampr-emu-ng update's (`crate::ampr`).
pub(crate) fn pick(assets: &[serde_json::Value], repo: &str, tag: &str, name: &str, max: usize) -> Result<Asset, String> {
    let mut found = assets.iter().filter(|a| a["name"].as_str() == Some(name));
    let (Some(a), None) = (found.next(), found.next()) else {
        return Err(format!("{tag}: not one {name} asset"));
    };
    let url = a["browser_download_url"].as_str().unwrap_or("");
    let want = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
    if url != want {
        return Err(format!("{tag}: {name} is at {url:?}, not {want}"));
    }
    match a["size"].as_u64().and_then(|n| usize::try_from(n).ok()) {
        Some(size) if size > 0 && size <= max => Ok(Asset { url: want, size }),
        n => Err(format!("{tag}: {name} size {n:?} is not 1..={max} bytes")),
    }
}

/// What a releases/latest answer (`body`) offers to the running version (`running`, Cargo.toml's).
pub fn latest(body: &[u8], running: &str) -> Latest {
    let j: serde_json::Value = match serde_json::from_slice(body) {
        Ok(j) => j,
        Err(e) => return Latest::Unusable(format!("bad JSON: {e}")),
    };
    let Some(tag) = j["tag_name"].as_str() else { return Latest::Unusable("no tag_name".into()) };
    if j["draft"].as_bool() != Some(false) || j["prerelease"].as_bool() != Some(false) {
        return Latest::Unusable(format!("{tag}: a draft or a pre-release"));
    }
    let (Some(new), Some((cur, pre))) = (plain_version(tag), running_version(running)) else {
        return Latest::Unusable(format!("{tag} or the running {running} is not X.Y.Z"));
    };
    if !is_newer(new, (cur, pre)) {
        return Latest::NotNewer(tag.to_string());
    }
    let assets = j["assets"].as_array().map_or(&[][..], |a| a.as_slice());
    let picked = (|| {
        let elf = pick(assets, REPO, tag, ELF_ASSET, ELF_MAX)?;
        let sums = pick(assets, REPO, tag, SUMS_ASSET, SUMS_MAX)?;
        let sig = pick(assets, REPO, tag, SIG_ASSET, SIG_MAX)?;
        Ok::<_, String>(Offer { version: tag.to_string(), elf, sums, sig })
    })();
    match picked {
        Ok(o) => Latest::Newer(o),
        Err(why) => Latest::Unusable(why),
    }
}

/// The version (`X.Y.Z`) that `sig`, a `.minisig` of `sums`, names, once it is checked: made by one of
/// `keys` (base64 minisign public keys; one that does not parse is skipped), prehashed (the legacy form
/// is refused), both signatures valid, and the trusted comment exactly SIGNED_PREFIX and a final
/// version. Err says why not; nothing in `sums` is trusted then.
pub fn signed_version(sums: &[u8], sig: &[u8], keys: &[&str]) -> Result<String, String> {
    use minisign_verify::{Error, PublicKey, Signature};
    if sig.len() > SIG_MAX {
        return Err(format!("{SIG_ASSET} is over {SIG_MAX} bytes"));
    }
    let text = std::str::from_utf8(sig).map_err(|_| format!("{SIG_ASSET} is not text"))?;
    let sig = Signature::decode(text).map_err(|e| format!("{SIG_ASSET} is not a minisign signature: {e}"))?;
    let mut checked = false;
    for key in keys.iter().filter_map(|k| PublicKey::from_base64(k).ok()) {
        match key.verify(sums, &sig, false) {
            Ok(()) => {
                checked = true;
                break;
            }
            Err(Error::UnexpectedKeyId) => continue,
            Err(Error::UnexpectedAlgorithm) => return Err(format!("{SIG_ASSET} is a legacy signature (not prehashed)")),
            Err(e) => return Err(format!("{SIG_ASSET} does not match {SUMS_ASSET}: {e}")),
        }
    }
    if !checked {
        return Err(format!("{SIG_ASSET} is signed with a key that is not a release key"));
    }
    let comment = sig.trusted_comment();
    let version = comment.strip_prefix(SIGNED_PREFIX).filter(|v| plain_version(v).is_some() && !v.starts_with('v'));
    version.map(str::to_string).ok_or_else(|| format!("the signed list is of {comment:?}, not {SIGNED_PREFIX}X.Y.Z"))
}

/// `sums` is release `tag`'s (`v1.0.1` or `1.0.1`) signed list: `signed_version` names that version.
pub fn check_list(sums: &[u8], sig: &[u8], tag: &str, keys: &[&str]) -> Result<(), String> {
    let signed = signed_version(sums, sig, keys)?;
    let want = tag.strip_prefix('v').unwrap_or(tag);
    if signed != want {
        return Err(format!("the signed list is of {SIGNED_PREFIX}{signed}, not of release {tag}"));
    }
    Ok(())
}

/// A pushed update (the PC's, or a file the page sends): the release tag (`v1.0.1`) it installs, once
/// `sums` is signed as a release's list (`signed_version`), that version is newer than `running`, and
/// `elf` is the maxpack.elf the list gives. The same checks as a download; the PC is not trusted.
pub fn check_pushed(elf: &[u8], sums: &[u8], sig: &[u8], running: &str, keys: &[&str]) -> Result<String, Fail> {
    let version = signed_version(sums, sig, keys).map_err(Fail::Signature)?;
    let tag = format!("v{version}");
    match (plain_version(&version), running_version(running)) {
        (Some(new), Some(cur)) if is_newer(new, cur) => {}
        _ => return Err(Fail::NotNewer(tag)),
    }
    if elf.is_empty() || elf.len() > ELF_MAX {
        return Err(Fail::Verify(format!("{} bytes, not 1..={ELF_MAX}", elf.len())));
    }
    verify_asset(elf, ELF_ASSET, elf.len(), sums).map_err(Fail::Verify)?;
    Ok(tag)
}

/// A push's body: SHA256SUMS, then SHA256SUMS.minisig, then maxpack.elf, their first two lengths in the
/// query (`sums=<n>&sig=<m>`). Err: a length missing, not a number, zero, over its limit or past the body.
pub fn split_push<'a>(query: &str, body: &'a [u8]) -> Result<(&'a [u8], &'a [u8], &'a [u8]), String> {
    let num = |name: &str, max: usize| {
        let v = query.split('&').find_map(|kv| kv.strip_prefix(name).and_then(|r| r.strip_prefix('=')));
        match v.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())).and_then(|v| v.parse::<usize>().ok()) {
            Some(n) if (1..=max).contains(&n) => Ok(n),
            _ => Err(format!("{name}: expected 1..={max}")),
        }
    };
    let (n, m) = (num("sums", SUMS_MAX)?, num("sig", SIG_MAX)?);
    if n + m >= body.len() {
        return Err(format!("{} bytes do not hold {n} + {m} and an ELF", body.len()));
    }
    let (sums, rest) = body.split_at(n);
    let (sig, elf) = rest.split_at(m);
    Ok((sums, sig, elf))
}

/// What a failed look at LATEST_URL means; `status` is the HTTP status, None when no answer came.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum LookFailed {
    /// 404: no published release (none yet, or the repository is private). One log line, no retry.
    NoRelease,
    /// No answer, or a server error: tried again, LOOK_TRIES in all.
    TryAgain,
    /// Any other answer (a 403 rate limit, say): logged, not tried again before the next start.
    GiveUp,
}

pub fn look_failed(status: Option<u16>) -> LookFailed {
    match status {
        Some(404) => LookFailed::NoRelease,
        None | Some(500..=599) => LookFailed::TryAgain,
        Some(_) => LookFailed::GiveUp,
    }
}

/// ELF or SELF (the signed form elfldr and the PS5 loader also take).
pub fn is_module(b: &[u8]) -> bool {
    b.starts_with(&[0x7f, 0x45, 0x4c, 0x46]) || b.starts_with(&[0x4f, 0x15, 0x3d, 0x1d])
}

/// 64 hex digits, either case.
fn parse_hex(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 || !b.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(b.chunks_exact(2)) {
        *o = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// The SHA-256 that `sums` (a SHA256SUMS file: `<64 hex>  <name>` or `<64 hex> *<name>` lines)
/// lists for `name`. Err: not text, no line for `name`, or more than one.
pub fn listed_sha256(sums: &[u8], name: &str) -> Result<[u8; 32], String> {
    let text = std::str::from_utf8(sums).map_err(|_| format!("{SUMS_ASSET} is not text"))?;
    let mut found = None;
    for line in text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        // sha256sum's line: the hash, a space, ' ' (text) or '*' (binary), the name.
        let (Some(hash), Some(rest)) = (line.get(..64), line.get(64..)) else { continue };
        let listed = rest.strip_prefix("  ").or_else(|| rest.strip_prefix(" *"));
        if listed != Some(name) {
            continue;
        }
        let Some(h) = parse_hex(hash) else { continue };
        if found.replace(h).is_some() {
            return Err(format!("{SUMS_ASSET} lists {name} more than once"));
        }
    }
    found.ok_or_else(|| format!("{SUMS_ASSET} lists no {name}"))
}

/// The downloaded ELF is the offered one: the asset's size, an ELF or SELF, and the SHA-256 that the
/// release's SHA256SUMS (`sums`) lists for maxpack.elf. Err says what differs; nothing is sent then.
pub fn verify(elf: &[u8], offer: &Offer, sums: &[u8]) -> Result<(), String> {
    verify_asset(elf, ELF_ASSET, offer.elf.size, sums)
}

/// `data`, downloaded as the release asset `name` of `size` bytes, is that asset: its size, an ELF or
/// SELF, and the SHA-256 that the release's SHA256SUMS (`sums`) lists for `name`. Err says what
/// differs. Also the ampr-emu-ng update's (`crate::ampr::verify`).
pub(crate) fn verify_asset(data: &[u8], name: &str, size: usize, sums: &[u8]) -> Result<(), String> {
    if data.len() != size {
        return Err(format!("{} bytes, the release's {name} has {size}", data.len()));
    }
    if !is_module(data) {
        return Err(format!("not an ELF or SELF (magic {:02x?})", &data[..data.len().min(4)]));
    }
    let want = listed_sha256(sums, name)?;
    let got = crate::sha256::digest(data);
    if got != want {
        let (got, want) = (crate::sha256::hex(&got), crate::sha256::hex(&want));
        return Err(format!("SHA-256 {got} is not the {want} that {SUMS_ASSET} lists for {name}"));
    }
    Ok(())
}

/// Why an update did not reach elfldr: the HTTP status and code the page gets, and the detail.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Fail {
    /// The version asked for is not the one offered (none was, or another one).
    NotOffered,
    /// The secure-connection self-test has not passed on this console (`crate::tls`): nothing
    /// downloaded is run until it shows the console refuses bad certificates.
    TlsUnchecked,
    /// A game runs: the new copy's take-over would be refused (its overlay stays mounted).
    GameRunning,
    /// An update runs, or its ELF was just sent (HOLD_MS).
    UpdateRunning,
    /// A scan pass (a build) runs: the new copy would have to wait for it longer than it waits.
    ScanRunning,
    /// The installer copies a game: quitting would pause it.
    InstallRunning,
    /// elfldr does not answer on 127.0.0.1:9021.
    NoElfldr(String),
    /// A download failed (SHA256SUMS or the ELF).
    Download(String),
    /// The ELF is not the release's: size, magic or SHA-256.
    Verify(String),
    /// Sending it to elfldr failed (the verified file is saved: the tile starts it).
    Send(String),
    /// SHA256SUMS is not signed by a release key, or the signature names another version.
    Signature(String),
    /// A pushed update that is not newer than the running copy (its tag).
    NotNewer(String),
    /// Going back: no previous version is kept.
    NoPrevious,
}

impl Fail {
    pub fn status(&self) -> u16 {
        match self {
            Fail::NotOffered => 400,
            Fail::TlsUnchecked => 409,
            Fail::GameRunning | Fail::UpdateRunning | Fail::ScanRunning | Fail::InstallRunning => 409,
            Fail::NoElfldr(_) => 503,
            Fail::Download(_) | Fail::Verify(_) | Fail::Send(_) | Fail::Signature(_) => 502,
            Fail::NotNewer(_) => 409,
            Fail::NoPrevious => 404,
        }
    }

    /// The page shows its own text for each code (ui.html `updFail_<code>`).
    pub fn code(&self) -> &'static str {
        match self {
            Fail::NotOffered => "not_offered",
            Fail::TlsUnchecked => "tls_unchecked",
            Fail::GameRunning => "game_running",
            Fail::UpdateRunning => "update_running",
            Fail::ScanRunning => "scan_running",
            Fail::InstallRunning => "install_running",
            Fail::NoElfldr(_) => "no_elfldr",
            Fail::Download(_) => "download",
            Fail::Verify(_) => "checksum",
            Fail::Send(_) => "send",
            Fail::Signature(_) => "signature",
            Fail::NotNewer(_) => "not_newer",
            Fail::NoPrevious => "no_previous",
        }
    }

    /// English, for the log and the page's details.
    pub fn detail(&self) -> String {
        match self {
            Fail::NotOffered => "not the newer release found at start".into(),
            Fail::TlsUnchecked => "the secure-connection check (Settings) has not passed on this console".into(),
            Fail::GameRunning => "a game is running: close it first".into(),
            Fail::UpdateRunning => "an update is already running".into(),
            Fail::ScanRunning => "a scan or build is in progress; try again in a moment".into(),
            Fail::InstallRunning => "the installer is copying a game; try again when it ends".into(),
            Fail::NoElfldr(e) => format!("elfldr does not answer: {e}"),
            Fail::Download(e) => format!("download failed: {e}"),
            Fail::Verify(e) => format!("not the released {ELF_ASSET}, not sent: {e}"),
            Fail::Send(e) => format!("sending it to elfldr failed (it is saved; MaxPack's icon starts it): {e}"),
            Fail::Signature(e) => format!("not signed by the author, nothing installed: {e}"),
            Fail::NotNewer(v) => format!("{v} is not newer than the running copy"),
            Fail::NoPrevious => "no previous version is kept".into(),
        }
    }
}

/// What every update that downloads code to run (this payload, and the ampr-emu-ng every game loads,
/// `crate::ampr::gate`) waits for: the secure-connection self-test passed on this console
/// (`crate::tls::passed`). Asked before anything is downloaded.
pub fn tls_gate(tls_passed: bool) -> Result<(), Fail> {
    if tls_passed {
        Ok(())
    } else {
        Err(Fail::TlsUnchecked)
    }
}

/// The offer found at start and the update in flight, kept behind one lock (src/update.rs).
#[derive(Debug, Default)]
pub struct Updater {
    offer: Option<Offer>,
    updating: bool,
    /// uptime ms until which scan passes and updates stay off after a send (0: none).
    hold_until: u64,
}

impl Updater {
    pub const fn new() -> Updater {
        Updater { offer: None, updating: false, hold_until: 0 }
    }

    pub fn set_offer(&mut self, offer: Option<Offer>) {
        self.offer = offer;
    }

    pub fn offer(&self) -> Option<&Offer> {
        self.offer.as_ref()
    }

    /// An update runs or its ELF was sent less than HOLD_MS ago: no scan pass starts.
    pub fn holding(&self, now_ms: u64) -> bool {
        self.updating || self.hold_until > now_ms
    }

    /// Starts the update to `version`: the offer it installs, or why not. `tls_passed`: the
    /// secure-connection self-test passed on this console (`crate::tls::passed`); `game_running`: a
    /// game runs now.
    pub fn begin(&mut self, version: &str, tls_passed: bool, game_running: bool, now_ms: u64) -> Result<Offer, Fail> {
        let offer = self.offer.as_ref().filter(|o| o.version == version).ok_or(Fail::NotOffered)?.clone();
        tls_gate(tls_passed)?;
        self.begin_local(game_running, now_ms)?;
        Ok(offer)
    }

    /// Starts an update that downloads nothing (a push, or going back to the previous version): no
    /// game running and no other update.
    pub fn begin_local(&mut self, game_running: bool, now_ms: u64) -> Result<(), Fail> {
        if game_running {
            return Err(Fail::GameRunning);
        }
        if self.holding(now_ms) {
            return Err(Fail::UpdateRunning);
        }
        self.updating = true;
        Ok(())
    }

    /// The update ended; `sent`: its ELF went to elfldr (then HOLD_MS of hold).
    pub fn end(&mut self, sent: bool, now_ms: u64) {
        self.updating = false;
        if sent {
            self.hold_until = now_ms.saturating_add(HOLD_MS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha256;
    use serde_json::json;

    const ELF: &[u8] = b"\x7fELF\x02\x01\x01\x09 a tiny stand-in for maxpack.elf";

    fn asset(tag: &str, name: &str, size: usize) -> serde_json::Value {
        json!({"name": name, "size": size,
            "browser_download_url": format!("https://github.com/DeLFuS77/maxpack-ps5/releases/download/{tag}/{name}")})
    }

    fn release(tag: &str, assets: Vec<serde_json::Value>) -> Vec<u8> {
        json!({"tag_name": tag, "draft": false, "prerelease": false, "assets": assets}).to_string().into_bytes()
    }

    fn both(tag: &str) -> Vec<u8> {
        release(tag, vec![
            asset(tag, "maxpack.elf", 3_456_789),
            asset(tag, "SHA256SUMS", 78),
            asset(tag, "SHA256SUMS.minisig", 330),
            asset(tag, "payloads.json", 600),
        ])
    }

    fn offer() -> Offer {
        let dl = "https://github.com/DeLFuS77/maxpack-ps5/releases/download/v1.0.1/";
        Offer {
            version: "v1.0.1".into(),
            elf: Asset { url: format!("{dl}maxpack.elf"), size: ELF.len() },
            sums: Asset { url: format!("{dl}SHA256SUMS"), size: 78 },
            sig: Asset { url: format!("{dl}SHA256SUMS.minisig"), size: 330 },
        }
    }

    fn sums_for(data: &[u8]) -> Vec<u8> {
        format!("{}  maxpack.elf\n", sha256::hex(&sha256::digest(data))).into_bytes()
    }

    #[test]
    fn a_newer_release_with_both_assets_is_offered() {
        let dl = "https://github.com/DeLFuS77/maxpack-ps5/releases/download/v1.0.1/";
        assert_eq!(latest(&both("v1.0.1"), "1.0.0"), Latest::Newer(Offer {
            version: "v1.0.1".into(),
            elf: Asset { url: format!("{dl}maxpack.elf"), size: 3_456_789 },
            sums: Asset { url: format!("{dl}SHA256SUMS"), size: 78 },
            sig: Asset { url: format!("{dl}SHA256SUMS.minisig"), size: 330 },
        }));
        assert!(matches!(latest(&both("v2.0.0"), "1.9.9"), Latest::Newer(o) if o.version == "v2.0.0"));
        // Numbers, not text: 1.10.0 is newer than 1.9.0.
        assert!(matches!(latest(&both("v1.10.0"), "1.9.0"), Latest::Newer(_)));
    }

    #[test]
    fn the_same_or_an_older_release_is_not_offered() {
        assert_eq!(latest(&both("v1.0.0"), "1.0.0"), Latest::NotNewer("v1.0.0".into()));
        assert_eq!(latest(&both("v0.9.9"), "1.0.0"), Latest::NotNewer("v0.9.9".into()));
    }

    #[test]
    fn a_release_that_cannot_be_checked_or_is_elsewhere_is_not_offered() {
        let unusable = |body: Vec<u8>| matches!(latest(&body, "1.0.0"), Latest::Unusable(why) if !why.is_empty());
        // No SHA256SUMS: the ELF could not be checked.
        assert!(unusable(release("v1.0.1", vec![asset("v1.0.1", "maxpack.elf", 100)])));
        assert!(unusable(release("v1.0.1", vec![asset("v1.0.1", "SHA256SUMS", 78)])));
        // No signature: an unsigned list (every release up to 1.6.0) is never offered.
        assert!(unusable(release("v1.0.1", vec![asset("v1.0.1", "maxpack.elf", 100), asset("v1.0.1", "SHA256SUMS", 78)])));
        assert!(unusable(release("v1.0.1", vec![
            asset("v1.0.1", "maxpack.elf", 100),
            asset("v1.0.1", "SHA256SUMS", 78),
            asset("v1.0.1", "SHA256SUMS.minisig", SIG_MAX + 1),
        ])));
        // An asset whose URL is not this repository's download of this tag.
        let mut moved = asset("v1.0.1", "maxpack.elf", 100);
        moved["browser_download_url"] = json!("https://example.com/maxpack.elf");
        assert!(unusable(release("v1.0.1", vec![moved, asset("v1.0.1", "SHA256SUMS", 78)])));
        assert!(unusable(release("v1.0.1", vec![asset("v1.0.0", "maxpack.elf", 100), asset("v1.0.1", "SHA256SUMS", 78)])));
        // Empty, or over the read limits.
        assert!(unusable(release("v1.0.1", vec![asset("v1.0.1", "maxpack.elf", 0), asset("v1.0.1", "SHA256SUMS", 78)])));
        assert!(unusable(release("v1.0.1", vec![asset("v1.0.1", "maxpack.elf", ELF_MAX + 1), asset("v1.0.1", "SHA256SUMS", 78)])));
        assert!(unusable(release("v1.0.1", vec![asset("v1.0.1", "maxpack.elf", 100), asset("v1.0.1", "SHA256SUMS", SUMS_MAX + 1)])));
        // Not vX.Y.Z (a pre-release name), a draft or a pre-release, or not the answer expected.
        assert!(unusable(both("v1.1.0-beta.1")));
        assert!(unusable(both("latest")));
        let mut draft: serde_json::Value = serde_json::from_slice(&both("v1.0.1")).unwrap();
        draft["prerelease"] = json!(true);
        assert!(unusable(draft.to_string().into_bytes()));
        draft["prerelease"] = json!(false);
        draft["draft"] = json!(true);
        assert!(unusable(draft.to_string().into_bytes()));
        assert!(unusable(b"not json".to_vec()));
        assert!(unusable(br#"{"message":"Not Found"}"#.to_vec()));
        // A running version that is not X.Y.Z offers nothing either.
        assert!(matches!(latest(&both("v1.0.1"), "dev"), Latest::Unusable(_)));
    }

    #[test]
    fn a_pre_release_running_is_offered_its_final_version_and_never_an_older_one() {
        assert!(matches!(latest(&both("v1.2.0"), "1.2.0-beta.1"), Latest::Newer(o) if o.version == "v1.2.0"));
        assert!(matches!(latest(&both("v1.2.1"), "1.2.0-beta.2"), Latest::Newer(_)));
        assert_eq!(latest(&both("v1.1.0"), "1.2.0-beta.1"), Latest::NotNewer("v1.1.0".into()));
        // A release tag is still X.Y.Z only, and a running name that is not a version offers nothing.
        assert!(matches!(latest(&both("v1.2.0-beta.2"), "1.2.0-beta.1"), Latest::Unusable(_)));
        assert!(matches!(latest(&both("v1.2.0"), "1.2.0-"), Latest::Unusable(_)));
    }

    #[test]
    fn a_failed_look_is_tried_again_only_without_an_answer_or_on_a_server_error() {
        assert_eq!(look_failed(Some(404)), LookFailed::NoRelease);
        assert_eq!(look_failed(None), LookFailed::TryAgain);
        assert_eq!(look_failed(Some(500)), LookFailed::TryAgain);
        assert_eq!(look_failed(Some(503)), LookFailed::TryAgain);
        assert_eq!(look_failed(Some(403)), LookFailed::GiveUp);
        assert_eq!(look_failed(Some(401)), LookFailed::GiveUp);
        assert_eq!(look_failed(Some(301)), LookFailed::GiveUp);
    }

    #[test]
    fn modules_are_elf_or_self() {
        assert!(is_module(ELF));
        assert!(is_module(&[0x4f, 0x15, 0x3d, 0x1d, 0]));
        assert!(!is_module(b"<!DOCTYPE html>"));
        assert!(!is_module(b"\x7fEL"));
    }

    #[test]
    fn sha256sums_lines() {
        let a = "ab".repeat(32);
        let b = "CD".repeat(32);
        let want_a = [0xab; 32];
        assert_eq!(listed_sha256(format!("{a}  maxpack.elf\n").as_bytes(), "maxpack.elf"), Ok(want_a));
        // Binary-mode marker, CRLF, other files around it, upper-case hex.
        let text = format!("{b}  payloads.json\r\n{a} *maxpack.elf\r\n\r\n");
        assert_eq!(listed_sha256(text.as_bytes(), "maxpack.elf"), Ok(want_a));
        assert_eq!(listed_sha256(format!("{b}  maxpack.elf").as_bytes(), "maxpack.elf"), Ok([0xcd; 32]));
        // Not listed; listed twice; a name that only starts or ends the same; a short or bad hash; not text.
        for bad in [
            format!("{a}  payloads.json\n"),
            format!("{a}  maxpack.elf\n{b}  maxpack.elf\n"),
            format!("{a}  maxpack.elf.sig\n{a}  old-maxpack.elf\n"),
            format!("{}  maxpack.elf\n", &a[..62]),
            format!("{}zz  maxpack.elf\n", &a[..62]),
            format!("{a} maxpack.elf\n"),
            String::new(),
        ] {
            assert!(listed_sha256(bad.as_bytes(), "maxpack.elf").is_err(), "{bad:?}");
        }
        assert!(listed_sha256(b"\xff\xfe", "maxpack.elf").is_err());
    }

    #[test]
    fn only_the_released_elf_passes() {
        let o = offer();
        assert_eq!(verify(ELF, &o, &sums_for(ELF)), Ok(()));
        // One byte changed: same size and magic, another SHA-256.
        let mut changed = ELF.to_vec();
        *changed.last_mut().unwrap() ^= 1;
        assert!(verify(&changed, &o, &sums_for(ELF)).unwrap_err().contains("SHA-256"));
        // Cut short, or longer than the asset.
        assert!(verify(&ELF[..ELF.len() - 1], &o, &sums_for(ELF)).is_err());
        // An HTML error page of the same size.
        let html = vec![b'<'; ELF.len()];
        assert!(verify(&html, &o, &sums_for(&html)).is_err());
        // SHA256SUMS without maxpack.elf.
        assert!(verify(ELF, &o, b"").is_err());
    }

    #[test]
    fn fail_codes() {
        let all = [
            (Fail::NotOffered, 400, "not_offered"),
            (Fail::TlsUnchecked, 409, "tls_unchecked"),
            (Fail::GameRunning, 409, "game_running"),
            (Fail::UpdateRunning, 409, "update_running"),
            (Fail::ScanRunning, 409, "scan_running"),
            (Fail::InstallRunning, 409, "install_running"),
            (Fail::NoElfldr("refused".into()), 503, "no_elfldr"),
            (Fail::Download("HTTP status 404".into()), 502, "download"),
            (Fail::Verify("SHA-256".into()), 502, "checksum"),
            (Fail::Send("broken pipe".into()), 502, "send"),
            (Fail::Signature("signed with another key".into()), 502, "signature"),
            (Fail::NotNewer("v1.0.0".into()), 409, "not_newer"),
            (Fail::NoPrevious, 404, "no_previous"),
        ];
        for (f, status, code) in all {
            assert_eq!((f.status(), f.code()), (status, code), "{f:?}");
            assert!(!f.detail().is_empty(), "{f:?}");
        }
        assert!(Fail::Download("HTTP status 404".into()).detail().contains("HTTP status 404"));
    }

    #[test]
    fn one_update_at_a_time_and_no_pass_meanwhile() {
        let mut u = Updater::new();
        // Nothing offered (no release, or the start-up look has not answered yet).
        assert_eq!(u.begin("v1.0.1", true, false, 1000), Err(Fail::NotOffered));
        u.set_offer(Some(offer()));
        assert_eq!(u.offer(), Some(&offer()));
        assert_eq!(u.begin("v1.0.2", true, false, 1000), Err(Fail::NotOffered));
        assert_eq!(u.begin("v1.0.1", true, true, 1000), Err(Fail::GameRunning));
        // The secure-connection self-test has not passed: nothing is downloaded, nothing held.
        assert_eq!(u.begin("v1.0.1", false, false, 1000), Err(Fail::TlsUnchecked));
        assert_eq!(u.begin("v1.0.1", false, true, 1000), Err(Fail::TlsUnchecked));
        assert!(!u.holding(1000));
        // A version that is not the offer is not_offered first, checked or not.
        assert_eq!(u.begin("v1.0.2", false, false, 1000), Err(Fail::NotOffered));
        assert!(!u.holding(1000));
        assert_eq!(u.begin("v1.0.1", true, false, 1000), Ok(offer()));
        // While it downloads: no pass, no second update.
        assert!(u.holding(1000));
        assert_eq!(u.begin("v1.0.1", true, false, 1001), Err(Fail::UpdateRunning));
        // Failed: free again at once.
        u.end(false, 2000);
        assert!(!u.holding(2000));
        assert_eq!(u.begin("v1.0.1", true, false, 3000), Ok(offer()));
        // Sent: held for HOLD_MS, then free (a new copy that never started only delayed the scan).
        u.end(true, 4000);
        assert!(u.holding(4000 + HOLD_MS - 1));
        assert_eq!(u.begin("v1.0.1", true, false, 4000 + HOLD_MS - 1), Err(Fail::UpdateRunning));
        assert!(!u.holding(4000 + HOLD_MS));
        assert_eq!(u.begin("v1.0.1", true, false, 4000 + HOLD_MS), Ok(offer()));
    }

    // Signatures made by an independent signer (Go's crypto/ed25519 and the PC's BLAKE2b, as `minisign -S`
    // writes them) with throwaway keys whose seeds are 32 bytes of 0x01 (A), 0x41 (B) and 0x81 (C).
    const KEY_A: &str = "RWQBAgMEBQYHCIqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";
    const KEY_B: &str = "RWRBQkNERUZHSNuZX+JRadFByrm7upK6oB+fLh7OffTLKsBRkPN/zB+d";
    const KEY_C: &str = "RWSBgoOEhYaHiJPbny7g9+OelC+1lEEZC/ILnEPPzIoFGhUkmc85K3o3";
    const SUMS: &str = "041090824e718959e8a27a8e9dc12db2dbc8f77fcf6d738521edf73b8a1a8532  maxpack.elf\n";
    const SIG_A: &str = "untrusted comment: signature from minisign secret key\nRUQBAgMEBQYHCBmeou5nsCSeDGDSqgGbRRCS0xbBLpoEYWFOfbuFXM8wKb8D1LUFR/mHt3jgqJmbngYOdBxenVQ7ycb/oXcpSAk=\ntrusted comment: MaxPack for the console 1.0.1\nXyBZx0ipWCxhcZr+EZYdOUWsrDwfwAEx5S5LOyqGbIbM9/swKcypljiFp+KPOmKBRrSAw+WHrrYL2fo2r9KzCA==\n";
    const SIG_B: &str = "untrusted comment: signature from minisign secret key\nRURBQkNERUZHSLKt4Mb27eo98qlJTceYSYwOG4fMYuHvfbw2t5ocbHwpq1BOgJss3mhDFPzJiFlb7YpeTqcuCWMZ88KZkLKKSQg=\ntrusted comment: MaxPack for the console 1.0.1\nb/KuLPKw+CT3Dn2D+3PT+Sp1UYykZXNpbbDJzoy5tDdkdCHcrwl3h+DxyzI4RrIflNkKSfEuodD6azKAS17YBQ==\n";
    const SIG_C: &str = "untrusted comment: signature from minisign secret key\nRUSBgoOEhYaHiPAU+YRez4XlD6JB6MIMDEo3UmIMqrdH1nVAY02AhzeqWo942LrlYG1fy+CMeErrDUWU2Ldoih0auRhZjP4kuwg=\ntrusted comment: MaxPack for the console 1.0.1\nrbsrS97k/Ib9o4XD4oP0PrmojLNCDPOfXcbgwRovOYX7R4DlUGRIVJyTJoxQxgVg8OMy9Sz2s6zv7i7Z8o50CA==\n";
    const SIG_A_OLDVER: &str = "untrusted comment: signature from minisign secret key\nRUQBAgMEBQYHCBmeou5nsCSeDGDSqgGbRRCS0xbBLpoEYWFOfbuFXM8wKb8D1LUFR/mHt3jgqJmbngYOdBxenVQ7ycb/oXcpSAk=\ntrusted comment: MaxPack for the console 1.0.0\nTDUnI6Kp3qvVRk/InV4ubCrCJBcZFTZIhOJGfBKacfsBcX66jsq0Bc4GKgCG+5U2Y5qYYBGwZmpmnEdOhiayCg==\n";
    const SIG_A_PC: &str = "untrusted comment: signature from minisign secret key\nRUQBAgMEBQYHCBmeou5nsCSeDGDSqgGbRRCS0xbBLpoEYWFOfbuFXM8wKb8D1LUFR/mHt3jgqJmbngYOdBxenVQ7ycb/oXcpSAk=\ntrusted comment: MaxPack 1.0.1\nPaZS0DSBYTpQfQX7J9jKAPTNK0Bw9Fq55YVJI2VVwzNuAzonEhec9++YneGdBqlqqV6dvnmhLGPMjpqA2ZvfDQ==\n";
    const SIG_A_LEGACY: &str = "untrusted comment: signature from minisign secret key\nRWQBAgMEBQYHCK1sKkPJcYvfU+V4f7zNYqUZSGrHYa9i23nmNKXHkypqHUCeB5RxIzwSsG0PsDk0xOXtr3ydkppPNW3mWx8Z4g8=\ntrusted comment: MaxPack for the console 1.0.1\n9fuyy7tdxSpOL5L/Yenadtnfn2AqSc23NRPzyHcr1NMRWlb5jfECEiYWYWkeSmpGR5SFHn3lLLsZpM1qCeSWCQ==\n";
    const SIG_A_BETA: &str = "untrusted comment: signature from minisign secret key\nRUQBAgMEBQYHCBmeou5nsCSeDGDSqgGbRRCS0xbBLpoEYWFOfbuFXM8wKb8D1LUFR/mHt3jgqJmbngYOdBxenVQ7ycb/oXcpSAk=\ntrusted comment: MaxPack for the console 1.0.1-beta.1\nOzbch7ixh8UqA9Wg01SG+QGcSIzGA7BC/y6aN6GztFOLNgOtRmhskpCDgdvzBuafISJPhdB03gn+lApmMiPrCQ==\n";

    #[test]
    fn the_stand_in_sums_list_its_elf() {
        assert_eq!(SUMS.as_bytes(), sums_for(ELF).as_slice());
    }

    #[test]
    fn a_list_signed_by_either_release_key_names_its_version() {
        let keys = [KEY_A, KEY_B];
        assert_eq!(signed_version(SUMS.as_bytes(), SIG_A.as_bytes(), &keys), Ok("1.0.1".into()));
        // The spare key signs too.
        assert_eq!(signed_version(SUMS.as_bytes(), SIG_B.as_bytes(), &keys), Ok("1.0.1".into()));
        assert_eq!(signed_version(SUMS.as_bytes(), SIG_B.as_bytes(), &[KEY_B]), Ok("1.0.1".into()));
        // CRLF, as a download through Windows may turn it.
        assert_eq!(signed_version(SUMS.as_bytes(), SIG_A.replace('\n', "\r\n").as_bytes(), &keys), Ok("1.0.1".into()));
        assert_eq!(check_list(SUMS.as_bytes(), SIG_A.as_bytes(), "v1.0.1", &keys), Ok(()));
    }

    #[test]
    fn a_list_not_signed_by_a_release_key_is_refused() {
        let keys = [KEY_A, KEY_B];
        let refused = |sums: &[u8], sig: &str| signed_version(sums, sig.as_bytes(), &keys).is_err();
        // Another key.
        assert!(refused(SUMS.as_bytes(), SIG_C));
        assert!(signed_version(SUMS.as_bytes(), SIG_A.as_bytes(), &[KEY_C]).is_err());
        // No keys at all: nothing is ever taken.
        assert!(signed_version(SUMS.as_bytes(), SIG_A.as_bytes(), &[]).is_err());
        // The list changed by one byte (another SHA-256).
        let mut sums = SUMS.as_bytes().to_vec();
        sums[0] = b'1';
        assert!(refused(&sums, SIG_A));
        // The trusted comment changed after signing (the global signature no longer matches).
        assert!(refused(SUMS.as_bytes(), &SIG_A.replace("console 1.0.1", "console 9.0.1")));
        // Legacy signatures (no BLAKE2b prehash) are not taken: the release tool signs prehashed.
        assert!(refused(SUMS.as_bytes(), SIG_A_LEGACY));
        // A PC release's comment, a pre-release's, and what is not a signature.
        assert!(refused(SUMS.as_bytes(), SIG_A_PC));
        assert!(refused(SUMS.as_bytes(), SIG_A_BETA));
        assert!(refused(SUMS.as_bytes(), ""));
        assert!(refused(SUMS.as_bytes(), "not a signature\n"));
        assert!(signed_version(SUMS.as_bytes(), b"\xff\xfe", &keys).is_err());
        // A key that is not a key is skipped, not taken.
        assert_eq!(signed_version(SUMS.as_bytes(), SIG_A.as_bytes(), &["nonsense", KEY_A]), Ok("1.0.1".into()));
        assert!(signed_version(SUMS.as_bytes(), SIG_A.as_bytes(), &["nonsense"]).is_err());
    }

    #[test]
    fn a_signed_list_of_another_version_is_refused() {
        let keys = [KEY_A, KEY_B];
        // An older release's signed list put under a newer tag.
        assert!(check_list(SUMS.as_bytes(), SIG_A_OLDVER.as_bytes(), "v1.0.1", &keys).unwrap_err().contains("1.0.0"));
        assert!(check_list(SUMS.as_bytes(), SIG_A.as_bytes(), "v1.0.2", &keys).is_err());
        assert!(check_list(SUMS.as_bytes(), SIG_A.as_bytes(), "1.0.1", &keys).is_ok());
    }

    #[test]
    fn the_release_keys_are_the_authors_two() {
        assert_eq!(RELEASE_KEYS.len(), 2);
        for k in RELEASE_KEYS {
            assert!(minisign_verify::PublicKey::from_base64(k).is_ok(), "{k}");
        }
        // Neither throwaway test key is one of them.
        assert!(!RELEASE_KEYS.contains(&KEY_A) && !RELEASE_KEYS.contains(&KEY_B));
    }

    #[test]
    fn the_built_in_keys_check_the_authors_real_signature() {
        // MaxPack for the PC 1.6.0's signed list, as its release publishes it (signed with the main release key, the
        // trusted comment "MaxPack 1.6.0"). The built-in keys check both its signatures; only its comment, a PC
        // release's, is refused here.
        let sums = include_bytes!("testdata/pc-1.6.0-SHA256SUMS");
        let sig = include_bytes!("testdata/pc-1.6.0-SHA256SUMS.minisig");
        let why = signed_version(sums, sig, &RELEASE_KEYS).unwrap_err();
        assert!(why.contains("\"MaxPack 1.6.0\""), "{why}");
        // Only the main key made it: the spare key alone does not take it.
        assert!(signed_version(sums, sig, &RELEASE_KEYS[1..]).unwrap_err().contains("not a release key"));
        // One byte of the list changed: the signature no longer matches.
        let mut changed = sums.to_vec();
        changed[0] ^= 1;
        assert!(signed_version(&changed, sig, &RELEASE_KEYS).unwrap_err().contains("does not match"));
    }

    #[test]
    fn a_pushed_update_is_checked_as_a_downloaded_one() {
        let keys = [KEY_A, KEY_B];
        let sums = SUMS.as_bytes();
        assert_eq!(check_pushed(ELF, sums, SIG_A.as_bytes(), "1.0.0", &keys), Ok("v1.0.1".into()));
        // A pre-release running is given its final version.
        assert_eq!(check_pushed(ELF, sums, SIG_A.as_bytes(), "1.0.1-beta.2", &keys), Ok("v1.0.1".into()));
        // The same version or an older one: not newer.
        assert_eq!(check_pushed(ELF, sums, SIG_A.as_bytes(), "1.0.1", &keys), Err(Fail::NotNewer("v1.0.1".into())));
        assert_eq!(check_pushed(ELF, sums, SIG_A.as_bytes(), "1.2.0", &keys), Err(Fail::NotNewer("v1.0.1".into())));
        // Not signed by a release key.
        assert!(matches!(check_pushed(ELF, sums, SIG_C.as_bytes(), "1.0.0", &keys), Err(Fail::Signature(_))));
        assert!(matches!(check_pushed(ELF, sums, b"", "1.0.0", &keys), Err(Fail::Signature(_))));
        // Signed, but the ELF is not the one listed: one byte changed, cut short, or empty.
        let mut changed = ELF.to_vec();
        *changed.last_mut().unwrap() ^= 1;
        assert!(matches!(check_pushed(&changed, sums, SIG_A.as_bytes(), "1.0.0", &keys), Err(Fail::Verify(_))));
        assert!(matches!(check_pushed(&ELF[..10], sums, SIG_A.as_bytes(), "1.0.0", &keys), Err(Fail::Verify(_))));
        assert!(matches!(check_pushed(b"", sums, SIG_A.as_bytes(), "1.0.0", &keys), Err(Fail::Verify(_))));
    }

    #[test]
    fn a_push_waits_for_no_game_and_no_other_update() {
        let mut u = Updater::new();
        assert_eq!(u.begin_local(true, 1000), Err(Fail::GameRunning));
        assert!(!u.holding(1000));
        assert_eq!(u.begin_local(false, 1000), Ok(()));
        assert!(u.holding(1000));
        assert_eq!(u.begin_local(false, 1001), Err(Fail::UpdateRunning));
        assert_eq!(u.begin("v1.0.1", true, false, 1001), Err(Fail::NotOffered));
        u.set_offer(Some(offer()));
        assert_eq!(u.begin("v1.0.1", true, false, 1001), Err(Fail::UpdateRunning));
        u.end(true, 2000);
        assert_eq!(u.begin_local(false, 2000 + HOLD_MS - 1), Err(Fail::UpdateRunning));
        assert_eq!(u.begin_local(false, 2000 + HOLD_MS), Ok(()));
    }

    #[test]
    fn a_push_body_is_split_by_its_lengths() {
        let body = [SUMS.as_bytes(), SIG_A.as_bytes(), ELF].concat();
        let q = format!("sums={}&sig={}", SUMS.len(), SIG_A.len());
        assert_eq!(split_push(&q, &body), Ok((SUMS.as_bytes(), SIG_A.as_bytes(), ELF)));
        for bad in ["", "sums=1", "sig=1", "sums=x&sig=1", "sums=999999&sig=1", "sums=0&sig=1", &format!("sums={}&sig={}", SUMS.len(), body.len())] {
            assert!(split_push(bad, &body).is_err(), "{bad:?}");
        }
        // Over the limits.
        assert!(split_push(&format!("sums={}&sig=1", SUMS_MAX + 1), &body).is_err());
        assert!(split_push(&format!("sums=1&sig={}", SIG_MAX + 1), &body).is_err());
        assert!(PUSH_MAX >= ELF_MAX + SUMS_MAX + SIG_MAX);
    }
}
