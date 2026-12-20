# Publishing

What is left in this repository before and at the first release. The three repositories are
public: DeLFuS77/ampr-emu-ng, DeLFuS77/maxpack (the PC tool and the engine) and this one, and each
one's README and Corresponding Source links point at the others.

## Before the first release

- **ampr-emu-ng is settled.** Since 1.0.2, `vendor/ampr-emu-ng/libSceAmpr.sprx` is byte-identical to the
  `libSceAmpr.sprx` of the public release `v0.5.1-maxpack.2` of DeLFuS77/ampr-emu-ng (CI run 45771752511,
  tag on `007c97f`): same SHA-256. Up to 1.0.1 it was the one of `v0.5.1-maxpack.1` (CI run 45435074348,
  tag on `73b2973`). Change the vendored binary only together with `SHA256SUMS`, `VERSION` and `SOURCE`
  (DESIGN.md, Vendored components).
- **The secure-connection check passes on a console before `v1.0.0` is tagged.** With a build of the
  commit to be tagged, Settings > "Check secure connections" (docs/console-tests.md, 8.1) must end with
  "Passed": the console refuses an untrusted root, a wrong host and an expired certificate, and reaches
  badssl.com and api.github.com, with the checks `src/net.rs` sets. If it says a forged certificate was
  accepted, fix `src/net.rs` before any release. If a refusal shows a code that `maxpack_logic::tls` does
  not take as a TLS refusal (its line says "failed before the certificate check"), find out what that code
  means and add it there only if it is a certificate refusal.
- **`vendor/maxpack/COMMIT`** is reachable in DeLFuS77/maxpack through a tag: keep it, and merge there
  without squashing or rebasing. Up to 1.0.1 it was `e8de15a` (tag `motor-consola-3`); in 1.0.2 it was
  `5463d75`, the engine of MaxPack 1.0.7 for the PC (tag `motor-consola-4`); in 1.1.0 it was `a896b41` (the
  quick verify; tag `motor-consola-5`); for 1.2.0 it was `8357af6`, the engine of MaxPack 1.3.0 for the PC with its
  `.exfat` images (tag `motor-consola-6`); for 1.3.0 it was `83d9864`, the engine of MaxPack 1.4.0 for the PC with its
  `.ffpkg` images (tag `motor-consola-7`); for 1.4.0 it is `25c3efa`, the engine of MaxPack 1.5.0 for the PC with its
  `.ffpfs` and `.ffpfsc` images (tag `motor-consola-8`, named in `vendor/maxpack/COMMIT.tag`), copied with its zstd,
  zlib and lz4 sources. For the next engine sync, tag its commit `motor-consola-9`, push that tag alone, and run
  `tools/sync_maxpack.sh` so that `COMMIT.tag` names it.
- **Tags.** This repository keeps the upstream project's tags locally (`v0.0.1-beta` to `v0.3.2`).
  Never `git push --tags`: it would publish them, and every `v*` tag starts the release job. Push
  only the release tag, `v` plus `Cargo.toml`'s version (`v1.0.0`); the release job refuses any
  other.
- **ampr-emu-ng auto-update** (`ampr_auto_update`) is off by default "until MaxPack is published"
  (`src/config.rs` default and help text, the page's `amprAutoUpdateHint` texts, README). Turning it on
  by default is a decision of its own, and it needs a published (not draft, not pre-release)
  ampr-emu-ng release with a `libSceAmpr.sprx` and a `SHA256SUMS` asset, since it reads
  `releases/latest` and, since 1.0.1, installs nothing that `SHA256SUMS` does not list (and nothing
  before the console passed "Check secure connections").

## The release

0. Once, before the first release: turn on immutable releases in this repository (Settings >
   General, Releases: enable release immutability), and in DeLFuS77/ampr-emu-ng. A published release
   can then no longer have its assets replaced or its tag moved: the self-update trusts the
   `SHA256SUMS` next to `maxpack.elf`, and `payloads.json` points at those assets. Drafts stay
   editable until they are published.
1. Push the tag `v1.0.0`. CI builds the payload and the release job creates a **draft** release with
   `maxpack.elf`, `SHA256SUMS` and `payloads.json`.
2. **Sign `SHA256SUMS`** on your own computer, with the release key (the same one that signs the PC's releases,
   kept as its key ID and Ed25519 seed), with the PC repository's `tools/releasesign` in its console mode. From the
   `gui` folder of DeLFuS77/maxpack, with `gh` signed in, giving the folder of this repository where the tag was made:

   ```
   go run ./tools/releasesign -console -dir C:\path\to\maxpack-ps5 1.0.0
   ```

   It checks that the tag here and on GitHub point to the same commit, downloads the draft and checks each file
   against `SHA256SUMS` (`payloads.json`, which the list does not name, must name the SHA-256 of the listed
   `maxpack.elf`), checks the attestation of `maxpack.elf` by this repository's `.github/workflows/build.yml`, asks
   for the private key (never shown, written nor kept), signs as minisign does (`ED`, prehashed) with the trusted
   comment exactly `MaxPack for the console 1.0.0`, checks the signature with the release keys, and uploads
   `SHA256SUMS.minisig` to the draft (`-publish` also publishes it). Anyone can check it with either public key:
   `minisign -Vm SHA256SUMS -P <key>` prints `Trusted comment: MaxPack for the console 1.0.0`.

   The signature is in the draft then. The console takes a release only when that signature is
   one of the two release keys' (`maxpack_logic::update::RELEASE_KEYS`) and its comment names that release's version;
   a release without it is offered to no console that checks signatures (every version after 1.6.0-beta.1; older consoles, which check only `SHA256SUMS`, still
   take it). Do this before publishing: with immutable releases (step 0) a published release takes no new asset. CI
   never sees the private key.
3. Publish the draft by hand, as a normal release (not a pre-release): GitHub's `releases/latest`,
   which the self-update and ps5-payload-manager read, skips drafts and pre-releases.
4. Check `https://github.com/DeLFuS77/maxpack-ps5/releases/latest/download/payloads.json` downloads
   and names this release's `maxpack.elf` and its SHA-256.

## The self-update

Nothing to change. While the repository has no published release, the look at start
gets a 404: the log has one line (`update: no published release of DeLFuS77/maxpack-ps5 ...`) and the
page offers nothing. Once `v1.0.0` is published, a 1.0.0 console logs `update: the latest release is
v1.0.0, running 1.0.0: nothing to offer`; the next release is the first one the page offers. On each
console it is offered only after Settings > "Check secure connections" has passed there once; until then the
notice asks for that check instead of showing Update. After 1.6.0-beta.1, a release is offered only with a valid
`SHA256SUMS.minisig` (step 2 above); a console with no internet takes the same three files from Settings > System >
Updates > "Update from files", or pushed by the PC, and checks them the same way.
