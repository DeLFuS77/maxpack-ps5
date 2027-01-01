# MaxPack design

A Rust PS5 ELF payload (`src/`). It finds games on the internal SSD and on USB/extended drives,
keeps a per-game cache on the internal SSD, registers each game on the home screen and, at
launch, overlays the game's fakelib on the sandbox's system libs (the shared ampr-emu-ng dir's files are copied
into that fakelib when the cache is built; the dir itself is never mounted).
The ampr-emu-ng runtime is NOT built here: our own build of it (DeLFuS77/ampr-emu-ng: quer3q's v0.5.1, with its pkg mode, plus our p5z mode,
which also plays a `.p5z` that grew; now the release `v0.5.1-maxpack.2`, whose release, commit and CI run are in
`vendor/ampr-emu-ng/SOURCE`) is bundled from `vendor/ampr-emu-ng/` (`VERSION`, which ends in
`-maxpack.N`; `SHA256SUMS` copied from that release, checked by `ps5/build.sh`) and installed into `/data/maxpack/ampr/` at start.
Two third-party emulators are bundled the same way (released files, `VERSION` and `SHA256SUMS` from
their GitHub releases, checked by `ps5/build.sh`; GPL-3.0, `THIRD_PARTY_NOTICES`): drakmor's dlc_emu
(`vendor/dlc_emu/`: `libSceAppContent.sprx`, `libSceNpEntitlementAccess.sprx`, `libSceGameUpdate.sprx`)
and pgo_stub (`vendor/pgo_stub/`: `libScePlayGo.sprx`). They are embedded in the payload and written
only into a cache's `fakelib/`, never into `/data/maxpack/ampr/`.
`crates/kraken-mount-pkg` reads debug FPKGs (the reader plus its Kraken block decoder, module `decoder`).

## Supported sources (nothing else)
- **FPKG**: a dump-forge debug `.pkg` file directly in a scan root.
  Sparse layout extents (holes: a kind-0x40 boundary up to the next boundary) are read as zeros.
- **Folder**: a directory directly in a scan root with `eboot.bin` and `sce_sys/param.json`.
  Packing: `ampr_zstd.index` present = zstd, else `ampr_assets.index` = lz4, else plain.
- **.p5z**: a MaxPack game file (`maxpack pack --p5z`) directly in a scan root, or one level below like the other
  sources (`scan::candidates`): `Kind::P5z`, played without installing it. The engine (`mp_play_*`, `src/p5z.rs`)
  validates it and describes it (title id, name, version, loose files, volumes); the scan takes the title from that
  description. The game itself stays inside the `.p5z`: only its loose files go to the cache (see Cache). A `.p5z`
  the engine refuses (cut short, damaged, more than 256 volumes) is not a game: it is listed apart
  (`ScanResult::unplayable`, `/api/state.unplayable`, one toast per path and run). A "damaged" verdict is believed
  only the second time (`maxpack_logic::p5z::refusal`): a read error during the open (a USB drive that resets, the
  engine out of memory) looks the same, so the first one for a (path, size, mtime) is a scan error that is tried
  again next pass (`cannot be read now, tried again next pass: <reason>`; not memoized, not listed, no toast), and
  only the same verdict in the next pass for the same size and mtime is memoized, listed and toasted. More than 256
  volumes comes from a description that read fine: believed at once. A `.p5z` whose index is of a version above 2
  (made by a newer MaxPack for the PC) is never called damaged: the engine refuses it as "invalid .p5z: index" before
  it says why, so on a refusal `src/p5z.rs` (`index_version`) reads the version itself (the footer and its CRC, the CRC of the
  whole compressed index, the index's first 12 bytes through zstd's streaming decompression, linked with the engine);
  a version above the ones read here is `maxpack_logic::p5z::Unplayable::Newer` (code `newer`, as is one the engine's
  own description gives), believed at once, listed and toasted as made by a newer MaxPack for the PC, to be played
  once MaxPack for the console is updated. Meanwhile it holds its title (Flow, Stability),
  and the engine's open in a build follows the same rule (Cache). A `.p5z` still being copied is skipped like a
  pkg (`stability_wait_seconds`).
  A `.p5z` that grew on the PC (`maxpack add --dlc`, `maxpack update`: index version 2, appended to, never rewritten)
  is a game like any other: the engine's description adds `"index_version":2,"grown":N` (absent for one that never
  grew; `maxpack_logic::p5z::PlayInfo::grew`; a version other than 1 or 2, or a count that does not go with it, is
  damaged) and still lists every volume, 0..n-1, the old ones too, with no chunk left in them or with room no chunk
  uses. It plays only with an ampr-emu-ng that knows such a file (`maxpack_logic::p5z::GROWN_NG`,
  `v0.5.1-maxpack.2`; Cache: `ng_gate`). While a journal (`<name>.p5z.maxpack-append`) says an append on the PC was
  cut short, the engine reads the file as it was before it (or as it grew, when that append had ended before its
  journal went); the console never cuts it nor deletes the journal (recovery is the PC's).
- **Image** (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`): a game image, exFAT, UFS2, PFS, or a PFS container holding
  one exFAT, UFS2 or PFS image (MaxPack for the PC's `maxpack pack --exfat`, `Convert > To .ffpkg`, `To .ffpfs` and
  `To .ffpfsc`, Dump Forge, ps5upload, Alembic, `mkufs2.sh`, MkPFS, or one a ShadowMountPlus user has) in a scan root,
  or one level below it. MaxPack reads it without mounting it, attaches it and mounts it read-only on
  `/mnt/maxpack/<name>` (an `.ffpfsc` in two steps: its container, then the image inside it), and plays the game in it
  as a folder; the game is never copied, and an image that is not of its extension's filesystem, is cut short or holds
  no game is listed with why. See Images. `.ffpkg` is new in 1.3.0, `.ffpfs` and `.ffpfsc` in 1.4.0; none of the three
  has been tried on a console yet.
- Any drive. The cache is always on the internal SSD.

## Paths
| Path | What |
|---|---|
| `/data/maxpack/config.toml` | settings (created on first start: the defaults, plus the scan roots the other mounters had; see Settings) |
| `/data/maxpack/caches/<TID>/` | per-game cache |
| `/mnt/maxpack/<name>` | where an image is mounted, read-only (`<stem>_<hash>`, see Images): an `.exfat`, `.ffpkg` or `.ffpfs`, or the image inside an `.ffpfsc`; never a scan root |
| `/data/maxpack/image-mounts/<name>` | the record of that mount: `<unit>\n<image path>` |
| `/mnt/maxpack/pfsc/<name>` | where an `.ffpfsc`'s container is mounted, read-only (the `<name>` of its image's mount, see Images) |
| `/data/maxpack/image-mounts/pfsc/<name>` | the record of that container's mount, of the same form |
| `/data/maxpack/ampr.bundled` | `<version> <len> <crc32>` of the `libSceAmpr.sprx` we last wrote, bundled or downloaded (v0.4.0 builds wrote `<len> <crc32>`: ours, version unknown; outside `ampr/`, whose files all go into fakelib) |
| `/data/maxpack/ampr/` | ampr-emu-ng files (`libSceAmpr.sprx`, ...), copied on top of every game's `fakelib/` in its cache (chmod 0777 at start; a `libkernel.sprx` there is never copied and logs a warning) |
| `/data/maxpack/maxpack.log` | log (setting `log`); each line starts with the UTC time and the milliseconds since boot (`2026-11-19 20:51:03Z [10643021] `); starts over past 1 MiB, no kept copy |
| `/data/maxpack/maxpack.elf` | self copy the tile starts (Dump Forge style, below) |
| `/data/maxpack/crashes.json` | the last crash of each title (see Crash report); not in a cache, which a pkg or .p5z game sees as `/app0` |
| `/data/maxpack/recommended.json` | the last downloaded list of recommended settings whose `version` was higher than the one in use (see Recommended settings); written tmp + rename |

## Drives and scan roots (`src/storage.rs`)
Drives: `/data` (label "Internal") always, plus each of `/mnt/usb0..7` ("USB n+1") and
`/mnt/ext0..1` ("Extended n") that is a mount point (statfs `f_mntonname == path`).
Default scan roots: SMP `SM_DEFAULT_SCAN_PATHS_INITIALIZER` order, only for drives present
(`/data/homebrew`, `/data/etaHEN/games`, ext `homebrew`/`etaHEN/games`, usb `homebrew`, usb `etaHEN/games`,
usb roots, ext roots). `scanpath=` lines in config replace them.
A dir named `backports` in a scan root is never a game.
Never a root and never a source (`maxpack_logic::roots::never_root` / `never_source`; `.`, `..` and `//` resolved as
text): `/` (as a root), `/system*`, `/user` (but `/user/data` goes by the `/data` rules), `/mnt/sandbox`,
`/mnt/extN/user`, `/mnt/extN/ps5/user`, `/data/maxpack`, `/data/krakenmount` and `/data/shadowmount`. Applied to
the roots imported at the first start, to `POST /api/settings`, to the roots of each pass (`main::usable_roots`,
for a hand-edited `config.toml`; each one logged once) and to every candidate source (`scan::scan`).
Depth (`scan::candidates`, SMP scan_depth=2): a root's entries are scanned, and also the entries of each subfolder that is
not a game folder, not `backports` (any case: exFAT), not a dot entry and not itself a scan root (one level only, dot
entries and `backports` skipped). A drive root (`/mnt/<x>`) is never descended: its `homebrew` and `etaHEN/games` are
roots of their own. Every root's own entries come first, in root order, then all nested ones; a nested source never
beats a title already held (`claim`), so an old copy in a subfolder cannot take over. A path already listed in this
pass is not listed again.
Title name (`scan::parse_param`, as Dump Forge's gameTitle): the `localizedParameters` `titleName` in the
console language (`i18n::title_tag`: `SCE_SYSTEM_PARAM_LANG_*` -> its param.json tag, all 31 languages,
en-US when unreadable), else the same language in another region (es-419 -> es-ES), else the default
language's, else en-US, else any, else the title id; blank names skipped. Read at each parse, so a language
change shows on the next scan (an unbuilt pkg's memoized read keeps its first language until it changes).
It is display only: UI, sort order, toasts, logs.
Eject (`POST /api/eject`): `/mnt/usb0..7` and `/mnt/ext0` are ejectable (`/mnt/ext1` is the M.2 slot,
SMP `sm_usb_mount_path`). The request goes to the system automounter over IPMI to `SceAutoMounterIpc`
in `ps5/usb.c` (`km_usb_eject`, a port of SMP `sm_usb.c`), which checks the mount still has the
source and fsid seen at request time; the payload never unmounts the drive itself.

## Settings (`src/config.rs`, file `/data/maxpack/config.toml`)
A flat TOML subset: `key = value` with strings, `true`/`false`, integers and arrays of strings; `#` comments.
| Key | Default | Meaning |
|---|---|---|
| `scanpath` | (defaults above) | array of paths; replaces the default scan roots. First start only (no `config.toml`): the roots added by hand in the other mounters are imported, read only: `scanpath` of `/data/krakenmount/config.toml` (the last line wins), `[scan] path` of `/data/shadowmount/config.ini`, and the parent folder of each `/data/shadowmount/manual.lst` entry (`maxpack_logic::roots`). With any, `scanpath` lists every default root first, for every drive whether present or not, then theirs; with none there is no `scanpath` line. A root that may never be one (Drives and scan roots: the system, Sony's user data, MaxPack's and the other mounters' data folders) is never imported nor scanned, and the web UI cannot save it |
| `exclude` | [] | array of absolute paths the scan never opens (`maxpack_logic::exclude`: no control character; `//`, `.` and `..` resolved as text, trailing `/` trimmed, duplicates dropped): a source at an entry or under it (whole path components, `scan::excluded`) is skipped by the scan before duplicate detection, never listed or descended into (an excluded root is not even listed): not in games, duplicates, errors or unstable, never built or registered. A title still registered stays on the home screen (as ShadowMountPlus removing a manual source) with its built cache, whose overlay its launch still gets, and auto-remove leaves it too, since its source is still there; but it stays playable only until a reboot (or, for a source on USB, a replug): `register::mount` redoes the `/system_ex/app/<TID>` nullfs only for scanned titles, so after that its tile has no `/app0`. A purge (Settings) deletes its cache and unmounts its `/system_ex/app/<TID>`, since only the scanned titles are kept; for a pkg or `.p5z` that cache is its `/app0`, so the tile no longer starts. Take a game off the home screen before excluding it (Delete, or the installer's Uninstall), or take the path off `exclude` to have it back. An excluded `.exfat` is never opened, and its mount of ours is released like any unused one (its tile stays but does not start until the image is back in); when another tool has it mounted, or may have (the mount table cannot be read), purge and auto-remove leave the titles it may name alone, and its launch gets no overlay of ours (Images). Edited in the settings form ("Excluded paths"); a source excluded while a pass runs is skipped before its build or register. Ported from the upstream project's 0.3.2 |
| `inject_ampr` | true | copy `/data/maxpack/ampr/*` on top of a folder game's fakelib; pkg games always get it (pkg mode exists only in ampr-emu-ng) (a change only refreshes `fakelib/`) |
| `add_emulators` | true | add the bundled DLC (dlc_emu) and PlayGo (pgo_stub) emulators to a game's fakelib when it needs them and ships none (a change only refreshes `fakelib/`) |
| `playgo_off` | [] | array of title ids (`playgo_off = ["PPSA10001"]`) that get no bundled PlayGo stub: pgo_stub is neither added nor upgraded, a `libScePlayGo.sprx` the game or backport ships stays as shipped; the dlc_emu set is unaffected. Per game from the UI (`POST /api/playgo/<TID>`); a change only refreshes `fakelib/` |
| `hidden` | [] | array of title ids the page's library does not show unless its "show hidden" switch is on (a per-browser choice). Page only: a hidden game is still built, registered, mounted and on the home screen, and `/api/state` still lists it (`hidden: true`). Per game from the game sheet (`POST /api/hidden/<TID>`); the settings form keeps the list |
| `overlay_off` | [] | array of title ids whose cache gets an empty `fakelib/`, so the launch watcher mounts nothing in their sandbox: no overlay (not the game's or backport's fakelib, not ampr-emu-ng, not the emulators), no `/data`, USB, fonts or writable `/app0` either; the title runs as registered (for a game that must not get MaxPack's libraries, such as a Playden title shell). Plain folder games only (`maxpack_logic::overlay`): a pkg is read through ampr-emu-ng's pkg mode, a `.p5z` only through our ampr-emu-ng's p5z mode, and a zstd or LZ4 folder's packs only through ampr-emu-ng, all of which come in that overlay; so the web refuses it for them (409) and a listed title whose library copy is one of those (packed since, or a pkg or `.p5z` copy took over) keeps its fakelib. Per game from the game sheet (`POST /api/overlay/<TID>`); the settings form keeps the list; a change only refreshes `fakelib/`. Ported from the upstream project's 0.3.2, with the `.p5z` and packed folder refusals ours |
| `fakelib_emulators` | [] | array of title ids whose fakelib mode is `emulators`: their cache's `fakelib/` gets nothing from the game's or the backport's lib dir, only the bundled emulators they need (`add_emulators`, `playgo_off` as usual) and ampr-emu-ng (see Cache). For a game that shows a black screen with the libraries its dump or backport ships. Per game from the game sheet (`POST /api/fakelib/<TID>`); the settings form keeps the list; a change only refreshes `fakelib/` |
| `fakelib_off` | [] | array of title ids whose fakelib mode is `off`: their `fakelib/` gets only ampr-emu-ng, and that only for a pkg, a `.p5z` or a zstd or LZ4 folder (a plain folder gets an empty `fakelib/`, so MaxPack mounts nothing at its launch, as with `overlay_off`: no overlay, no `/data`, USB, fonts or writable `/app0` in its sandbox). For a game that still stalls with the emulators. A title is in one of the two lists at most (`maxpack_logic::fakelib::set_mode`); one listed in both by hand is `off` and the next save drops it from `fakelib_emulators` (`fakelib::exclusive`, logged). In neither: `full`, the composition as it always was. Like `fakelib_emulators` otherwise |
| `manual_settings` | [] | array of title ids whose Fakelib mode and PlayGo stub the user chose on the game sheet: the recommended settings do not apply to them (see Recommended settings). A title in `fakelib_emulators`, `fakelib_off` or `playgo_off` counts as chosen too, so a console upgraded from 1.0.1 keeps every choice it had. Added by `POST /api/fakelib/<TID>` and `POST /api/playgo/<TID>`, cleared with the three others by `POST /api/recommended/<TID>`; the settings form keeps the list |
| `ampr_auto_update` | false | once per start, download a newer ampr-emu-ng release from GitHub, installed only when it matches the release's `SHA256SUMS` and once the secure-connection self-test has passed (a hand-placed `libSceAmpr.sprx` is kept; see Auto-update in Flow) |
| `recommended_update` | true | once per start, download the list of recommended settings from this repository once the secure-connection self-test has passed (see Recommended settings); off: the copy in use stays (the bundled one, or the last download) |
| `backports` | true | apply `<scan root>/backports/<TID>*` (the game's own root, the other roots, then `/data/homebrew`: `maxpack_logic::exclude::backport_dirs`; an excluded `backports` folder is never opened and an excluded backport never used) |
| `scan_interval_seconds` | 10 | scan loop period (1..3600) |
| `stability_wait_seconds` | 10 | skip a source changed less than this many seconds ago (still being copied) (0..3600, 0 = off) |
| `low_space_gb` | 20 | warn when `/data` free space is below this |
| `auto_remove_missing` | true | remove a title from the home screen when its source stays missing for `auto_remove_delay_seconds` (the cache stays; see Flow) |
| `auto_remove_delay_seconds` | 300 | how long a source must stay missing before `auto_remove_missing` removes its title (1..86400) |
| `notify` | true | system toasts |
| `receive_from_pc` | false | Settings > "Receive games from the PC" (Receive from the PC, below): off, every `/api/receive/*` route answers 403 `receive_off`. Set only by `POST /api/pairing` (`POST /api/settings` refuses the key and keeps the file's value); turned on only from the console's own browser |
| `receive_code` | "" | the six-digit pairing code the PC sends (`X-MaxPack-Code`): made by the console when the switch is first turned on and by "New code" (`POST /api/pairing/new`), evenly over the million codes from `/dev/urandom`; never typed in the file (one that is not six digits is logged and left empty). Never in `GET /api/settings`, never logged, never served by `/file/data/...`: `/api/state` `pairing.code` gives it only to the page open on the console itself |
| `log` | true | write `/data/maxpack/maxpack.log` (stdout always gets the lines) |
| `debug` | false | klog capture to `/data/maxpack/klog.txt` and the `/file/data/...` route |

Invalid values are logged and replaced by the default; a string item of an array (`scanpath`, `exclude`, `playgo_off`, `hidden`, `overlay_off`, `fakelib_emulators`, `fakelib_off`, `manual_settings`) that is not
a valid value is logged and skipped, the other items stay (an array that does not parse, such as one with a number in it,
is ignored as a whole). The web UI edits the same file.

## Cache (`src/cache.rs`)
`/data/maxpack/caches/<TID>/`, stamp file `.done` written last.
- Folder: `fakelib/` only. `/app0` is the game folder itself.
- .p5z (`build_p5z`): like a pkg, the cache IS `/app0`, but only the loose files of the `.p5z` are extracted (format
  roles 0, 2 and 3; never the volumes (1), the runtime (4) or the originals (5)), 0777. `maxpack_logic::p5z::loose_dest`
  skips an unsafe path, a nested lib dir and any path whose first component, in any case and at any depth (`.done/x`
  too), is a name MaxPack keeps in a cache (counted in one log line); a file straight inside `fakelib/` or `fakelib2/`
  goes to the game's lib dir of the fakelib composition. Those names (`.done`, `.built`, `.ampr`, `kraken.image`,
  `kraken`, `kraken_zero.dat`, `maxpack.image`, `p5z`, `fakelib`, `fakelib2`) have one source, `maxpack_logic::cache`
  (`RESERVED`, which every name there is in by construction), where `cache.rs`, `ampr_index.rs` and `launch.rs` take
  them from; a test checks each of them is refused. The same rule keeps a backport's files off them. The volumes stay in the
  `.p5z`: ampr-emu-ng reads them through `maxpack.image`, and the `.p5z` ships its own `ampr_zstd.index` and
  `ampr_emu.index` among the loose files, so MaxPack writes no index. The cache also has `fakelib/`, `p5z/` (an empty
  mount point, see Launch) and `maxpack.image`: UTF-8, `\n` lines, no `\r`: `maxpack-image 1`, then `p5z/<file name>`
  (the `.p5z` relative to `/app0`), then `<id> <offset> <length>` per volume (ids 0..n-1 in order, n from 1 to 256;
  `maxpack_logic::p5z::image_text`). The file name is the directory's, in UTF-8 (MaxPack's PC app names a `.p5z`
  `<Title> [<TITLE_ID>].p5z` with every character of the title: ™, ’, accents, Japanese), and ampr-emu-ng opens the
  `.p5z` with those same bytes. It must not be empty, `.` or `..`, nor hold a byte below 0x20, 0x7F, `/` or `\` (the
  contract, ampr-emu-ng's `docs/p5z-mode.md`; both sides test the same golden text, `"maxpack-image 1\np5z/Starfall’s
  Odyssey™ 2 [PPSA01234].p5z\n0 1234 5678\n"`): a name that is not UTF-8 or breaks those rules, or a volume list
  outside the contract, fails the build with that reason. Space (`maxpack_logic::p5z::space_short`): before
  extracting anything, the loose files plus `SPACE_MARGIN` (256 MiB, the installer's `space_margin`) must fit in the
  free space of `/data`, else the build stops with `cache::NoSpace { missing }` (`cache::missing_bytes`). `main.rs` does
  not memoize it (no `failed` entry) and tries again every pass, so the game builds by itself once the space is there:
  the game shows status `error` with `error_code` `no_space` and `missing_bytes`, and one toast (`i18n::no_space`) and
  one log line per run say how much is missing. Meanwhile the loose bytes measured are kept for that (path, size,
  mtime) (`maxpack_logic::p5z::NeedMemo`): a retry measures only the free space, and the `.p5z` (maybe on USB) is
  opened and validated again only once it fits; any other size or mtime drops the memo.
  The engine's open in a build or a fakelib refresh follows the scan's rule (`cache::open_p5z`,
  `maxpack_logic::p5z::BuildRefusals`): a read error, or a first "damaged" verdict for a (path, size, mtime), stops it
  with `cache::TryAgain` (`cannot be read now, tried again next pass: <reason>`), which `main.rs` does not memoize either
  (no `failed` entry, no toast, status `error`; logged when its message changes); only the same verdict at the next try
  for the same size and mtime (a read error or a good open in between starts over), or more than 256 volumes, fails the
  build as usual, memoized until the inputs change. The extracted `sce_sys/param.json` must carry the title id the
  `.p5z`'s description gave, else the build fails. The stamp's `kind` is `p5z` and `.done` carries `p5z_id` (FNV-1a 64
  of the size as 8 bytes little-endian, the 64-byte header and the 32-byte footer, `p5z::id`; the identity `is_move`
  compares; a golden value is tested, so a change of it, which would make no cache relink when its `.p5z` moves, fails).
  A `.p5z` that grew (`PlayInfo::grew`) is built only while the ampr-emu-ng it gets on top of its `fakelib/`, the
  `libSceAmpr.sprx` of `/data/maxpack/ampr/` (always, whatever the game or backport ships), plays it
  (`cache::ng_gate`, `maxpack_logic::p5z::ng_plays`: `v0.5.1-maxpack.2` or later). Its version is the one MaxPack
  knows (`main::ampr_version_of`, `maxpack_logic::ampr::known_version`): the bundled `VERSION` for the bundled
  bytes, the version `ampr.bundled` records for exactly those bytes (len and crc32: a downloaded release); a file
  put there by hand, bytes the mark does not describe, a v0.4.0 mark, none or a read error is unknown, and unknown
  never plays a grown `.p5z`. That file is not always the bundled one: a hand-placed file is kept, and an update
  could put another there (it never installs an older release: Flow, Auto-update). Otherwise the build stops right
  after the engine's open, before anything is extracted, with a `cache::OldNg` (`this .p5z grew (index version 2) and
  needs ampr-emu-ng v0.5.1-maxpack.2 or later; the ampr-emu-ng in use is <v> (...): not started with it`): a failed
  build, so the cache has no game files and neither Play nor the tile can start the game half-way (an older
  ampr-emu-ng refuses the grown index at the game's start and serves none of its packed files). `main.rs` shows status
  `error` with `error_code` `old_ng`, toasts `i18n::old_ng` once and memoizes it (the games a pass stops so are toasted
  together after its last game: one `i18n::old_ng_many` with their count when more than one); `inputs_key` holds the ampr dir's
  state (`cache::ampr_state`) and the mark's text (`main::ampr_mark`), so another `libSceAmpr.sprx`, or a mark
  written after it, tries the build again (a restart too: the bundled copy replaces an older one of ours at start).
  The check before extraction only spares the work: the one that counts is `compose_fakelib`'s, on the copy that
  `fakelib/` got, which is what the game loads, made after the state `check` compares was read. A file swapped in
  the ampr dir during a long build is therefore either the refused copy (an OldNg, nothing recorded) or one that
  differs from the record (the next pass refreshes and checks it). A fakelib refresh of a built cache of a grown
  `.p5z` (the ampr dir changed) whose copy is refused does not keep that `fakelib/`: it removes `.done` and rebuilds,
  which clears the cache and stops the same way (so a rebuild that fails before clearing, an I/O error, leaves no
  cache that says it is built); the game's status goes from "checking" to "building" then (its `rebuilding` callback). Whenever the copy is refused, in a build or a refresh, the cache's `eboot.bin` goes
  first (`cache::keep_off`), so neither the tile nor Play can start the game with that copy even if the cache then
  cannot be cleared; when it cannot be removed either, `/system_ex/app/<TID>` is unmounted (`register::unmount_title`),
  so the tile has no `/app0` until a build registers the game again. A `.p5z` cache without `eboot.bin`, like one
  without `maxpack.image`, is stale. Only a `.p5z` that grew gets there. A `.p5z` that
  never grew is not looked at (an older ampr-emu-ng plays it as before). A grown `.p5z`'s `maxpack.image` has a line
  for every volume, as the description lists them: a volume with no chunk, or with room no chunk uses, keeps its
  region (ampr-emu-ng checks each chunk against its own record).
- FPKG: it IS `/app0`: `sce_sys/**` (with the files only the pkg container holds: `save_data.png`,
  `pic0`/`pic1`, `snd0.at9`, `trophy00.ucp`, `nptitle.dat`, `npbind.dat`, which save data and
  trophies read from `/app0/sce_sys`), `eboot.bin`, every `*.prx`/`*.sprx`, every `*.elf` outside `decrypted/`
  (SceSysCore loads an exit-spawned ELF, which may sit in a subfolder, from disk, never through ng), and a root-level `dlc_emu.ini` / `playgo_stub.dat` (the emulators
  open `/app0/<name>`; an older cache lacks them loose, ng still serves them from the pkg) extracted (0777),
  `fakelib/`, `kraken/` (mount point for the pkg's folder, see Launch), `kraken.image` (one line, no
  newline: `kraken/<pkg file name>`, relative to `/app0`, the file ng opens; missing means stale), `ampr_emu.index` +
  `ampr_assets.index` (`src/ampr_index.rs`; every non-extracted file packed, fakelib and
  backport files loose). Backport files (except its fakelib) are copied loose over pkg files.
  A file with sparse holes stays packed: each hole block is a RAW chunk of pack 1,
  `kraken_zero.dat` (an AMPRDAT3 volume in the cache: one 64 KiB header page + 256 KiB zeros,
  written only when a hole is packed; ng's pkg mode opens packs 1 and up as AMPRDAT3 volumes,
  `ampr-sys` `rt/pack/pkg.rs` `build_pack_path_pkg`). Any file `ampr_index::packable` refuses is
  extracted loose instead: holes that do not start and end on its 256 KiB block grid (logged per
  file with the title id and path), or a short compressed block that decodes past the file's end
  (ps5-dump-forge packs several small files into one block), or data starting inside such a shared
  block (`Pkg::blocks` refuses it; `read_at` decodes it); one line per title: count and bytes.
  The dir itself is never deleted: `/system_ex/app/<TID>` is a nullfs of it.
- `/app0` is writable, so a game may write into its cache (pkg) or its dump folder (folder, also on
  USB). `.built` (written before `.done`) lists what the build created; a rebuild removes only those
  paths (a dir only once empty), so files the game wrote stay. A failed build removes what it wrote and leaves a `.built`
  that lists only what it could not remove (normally empty) and no `.done`, so the next build (for a `.p5z` short of
  space, the next pass) never deletes files the game wrote into its cache.
  A cache without `.built` (older build) is emptied. Only Purge deletes the game's files.
- `fakelib/` composition: base = backport `fakelib/` (all files) if present, else the game's
  `fakelib/` (all files but `libSceSaveData.native.sprx`, which breaks saves; the old `game_fakelib`
  setting is gone and ignored in `config.toml`); `libkernel.sprx` always dropped. A backport's lib dir
  keeps `libSceSaveData.native.sprx` (a backport is deliberate). `fakelib2/` (SMP) wins
  over `fakelib/` and is used as-is (it keeps `libSceSaveData.native.sprx` too); it is never indexed or copied as game files. All files 0777.
  Then, with `add_emulators`, each bundled emulator the game needs is added when `fakelib/` has no file of
  that name (case-insensitive). A file of that name that is a known older release (dlc_emu 0.1a or 0.2, pgo_stub 0.4
  or 0.5, matched by size and crc32, both builds of each) is replaced by the bundled one, whether or not the game
  needs it, logged `<TID>: fakelib: upgraded <name> (<project> <version>)`; any other copy (custom, the bundled
  release, a log build) is kept, so the game's or backport's own copy wins and nothing is downgraded: the dlc_emu set
  (its 3 files, each only if missing) when `dlc_emu.ini` (exact name, as dlc_emu opens it) is at the folder game's root, the backport's root or
  the pkg's root; `libScePlayGo.sprx` when `eboot.bin` (the backport's if it has one, else the game's; pkg:
  the extracted copy) contains the string `libScePlayGo` (an import; an encrypted eboot or an import only in
  another prx is missed). Each add logs `<TID>: fakelib: added <name> (<project> <version>)`.
  The dlc_emu set is all-or-nothing: when any of its 3 files is a copy that is neither a known older release nor the bundled file, none of the 3
  is added or upgraded (no mixed set), logged `<TID>: fakelib: kept the game's dlc_emu files (not a known release)`; pgo_stub goes per file.
  A title in `playgo_off` skips pgo_stub entirely (no add, no upgrade, the eboot is not searched), logged
  `<TID>: fakelib: PlayGo stub off (playgo_off or the recommended settings)`; `fakelib/` starts from scratch, so a stub added earlier is gone.
  Here and below, `playgo_off` and the fakelib mode are the effective ones (`recommended::effective`): the user's
  choice, else the recommended settings' (see Recommended settings). A composition reads them once
  (`cache::effective`) for what it composes and for the `.ampr` it writes, so a list put in use meanwhile is never
  recorded as composed: the next `check` sees it and refreshes again.
  A plain folder title in `overlay_off` (`cache::overlay_off`) stops right after `fakelib/` is emptied (no base, no
  emulators, no ampr), logged `<TID>: fakelib: overlay off (overlay_off)`; `.ampr` is written with `"overlay_off": true`
  and the earlier "playgo" memo kept. Launch then mounts nothing (empty `fakelib/`).
  The fakelib mode (`fakelib_emulators`, `fakelib_off`; `cache::fakelib_mode`) decides which of these steps run
  (`maxpack_logic::fakelib::sources`, from the mode, the kind and packing, `add_emulators`, `inject_ampr` and
  `playgo_off`): `full` (a title in neither list) runs them all, as this list says. `emulators` skips the base (nothing from the
  backport's or the game's lib dir; the backport's other files are copied or overlaid as always), runs the emulators step
  (same rules; `playgo_off` still applies) and gets ampr-emu-ng as `full` does, and also without `inject_ampr` for a zstd
  or LZ4 folder, whose own `libSceAmpr.sprx` read its packs and is no longer there. `off` skips the base and the
  emulators and gets ampr-emu-ng only for a game that cannot run without it (`fakelib::needs_ng`: a pkg, a `.p5z`, a
  zstd or LZ4 folder), whatever `inject_ampr` says; a plain folder gets an empty `fakelib/` (launch then mounts
  nothing, as for `overlay_off`: no overlay, no `/data`, USB, fonts or writable `/app0` in the sandbox). Each composition in a mode other than `full` logs one line:
  `<TID>: fakelib: mode emulators (the game's and backport's fakelib not used)`, `<TID>: fakelib: mode off (only
  ampr-emu-ng)` or `<TID>: fakelib: mode off (empty)`, with `, recommended setting` after it when the list itself
  sets the mode (`Effective::fakelib_recommended`). `overlay_off` comes first: such a title stops at the empty
  `fakelib/` whatever its mode.
  Then, with `inject_ampr` and always for a pkg game (the package's own `libSceAmpr.sprx` cannot read the
  `.pkg` named in `kraken.image`) or a .p5z game (a game's own ng has no p5z mode, so `keep_game_ng` does not apply:
  ours is always on top), every file of `/data/maxpack/ampr/` (not `libkernel.sprx`) is copied on top,
  so ours wins over the game's own `libSceAmpr.sprx`, except a game's or backport's ampr-emu-ng strictly newer than
  ours (the `ampr-emu-ng X.Y.Z` identity in both files; ours without one counts as older), which is kept and logged
  `<TID>: fakelib: kept the game's ampr-emu-ng <v> (newer than <v>)` (no ng downgrade, also over a hand-placed copy). `.ampr` records what fakelib was composed from: `{"ampr": {name: [size, mtime]} or null,
  "emus": null without `add_emulators` or in the fakelib mode `off`, else the dlc_emu and pgo_stub versions, whether a `dlc_emu.ini` is on
  disk (folder or backport root), the eboot's [size, mtime] and "playgo_off" (the title is in `playgo_off`), "playgo": [eboot size, mtime secs, imports PlayGo]}`
  (a pkg's own `dlc_emu.ini` is not in it, a pkg change rebuilds through the stamp). "playgo" memoizes the PlayGo
  import search: `eboot.bin` is read again only when its (size, mtime) differs (a read error is not memoized), and
  `check` never compares it. An older `.ampr` without `emus` differs, so every cache refreshes `fakelib/` once; that
  one-time refresh also drops a `libSceSaveData.native.sprx` an older build copied (no separate check for such files).
  `"overlay_off": true` is in `.ampr` only for a title `cache::overlay_off` takes (an older `.ampr` stays fresh).
  `"fakelib_mode": "emulators"|"off"` is in `.ampr` only for a mode other than `full` (`fakelib::record`); a `.ampr`
  without it (every cache built before the setting, and every `full` one) reads as `full` (`fakelib::recorded`), so the
  upgrade refreshes no cache. A new list of recommended settings that changes a game's effective mode or PlayGo stub
  makes the recorded state differ in the same way, so that game's `fakelib/` is recomposed at the next pass.
  When "ampr", "emus" or "overlay_off" differ, or the recorded fakelib mode does (the ampr dir, `inject_ampr`, the emulator inputs, `overlay_off` or the mode changed), or `.done` still has a
  `game_fakelib` other than `full` (a cache built before the setting was removed), `check` says `Fakelib` and only `fakelib/` is
  recomposed (`refresh_fakelib`, which then rewrites `.done` with its own mtime and its inputs record), no extraction or re-registration. `fakelib/` is not in the AMPR index.
- A folder game's cache is only `fakelib/`, `.ampr`, `.built`, `.done`: nothing of the game is copied.
- Fresh when `.done` exists, its JSON stamp equals the expected one
  (`{"v":4,"kind","source","size","backport","fakelib"}`; extra keys of an older stamp are ignored), and every input
  has the size and mtime `.done` recorded (`"inputs": [{"path","size","mtime_ns"}]`, taken before the build reads
  them, so a change during the build differs), with none added or removed (`maxpack_logic::fresh::changed`). Equality
  only, never against the clock or `.done`'s mtime: a jailbroken console is often offline with its clock years
  behind (2012 on a real one), and a source written on a PC has a "future" mtime that must not rebuild every pass.
  Inputs: FPKG = the .pkg, backport dir (recursive);
  folder = `eboot.bin`, `sce_sys/param.json`, its lib dir and files (not the folder itself: the game
  writes there); .p5z = the file and the backport, and `maxpack.image` and `eboot.bin` must exist. Otherwise rebuilt: a different `.p5z` of the same
  title (another version: another size, header or footer) rebuilds the cache. A pkg's `.done` also carries `pkg_id` (FNV-1a 64 of the size,
  the first 64 KiB, the 4 KiB CNT header and the last 64 KiB), a folder's `folder_id` (FNV-1a 64 of
  each input file's path relative to the folder and size, plus the bytes of every input but
  `eboot.bin`: `param.json` and the lib dir's files); neither is
  compared by the freshness check.
- `"v"` is the cache layout. Another value is Stale (`cache layout v1 -> v2`), checked before Moved,
  so every older cache rebuilds once, moved or not. v2: the container-only `sce_sys` files and the
  extraction of every file the index cannot map. v3: `*.elf` outside `decrypted/`. v4: the recorded inputs.
- `scan::cached_param` trusts a cache's `sce_sys/param.json` (the `.pkg` or `.p5z` is not opened) when that
  cache's `.done` recorded the file at its path with its current size and mtime (`fresh::recorded_of`).
- Moved (`Fresh::Moved(old source)`, `relink`): the stamp differs only in "source" (and "fakelib"
  when it is the folder's own lib dir under the moved path), the old source path is gone, and the
  files are the same: pkg = `pkg_id` equal (the moved .pkg has another path and may have another mtime), its other
  inputs (the backport) as `.done` recorded them; folder = `folder_id` equal (mtimes not compared: a copy-then-delete
  move relinks too); .p5z = `p5z_id` equal, its other inputs as recorded. A copy while the old one
  still exists is a duplicate, never a move. Relink (`.done` mtime now and the inputs recorded as they are now, the
  moved source at its new path): pkg = new stamp, `kraken.image` rewritten when
  the file name changed, extracted files and indexes kept (ng checks the pkg's
  size only); folder = new stamp; .p5z = new stamp and `maxpack.image` rewritten (the `.p5z` is opened for its
  volumes), the extracted files kept: nothing is extracted again, and the log says `moved ... relinking`. Anything else is Stale (a cache stamped before `pkg_id`/`folder_id`
  existed rebuilds once when its game moves).
- Access (`fix_access`, once per run per title from `main.rs`; never fails): games and system
  services (save data, trophies) read the game's files with another uid than the payload. It only
  adds bits, chmods only when some are missing, lstats and never follows symlinks, skips entries
  that are neither file nor dir: the cache dir recursively (dirs 0777, `/app0` is writable; files
  +0444); pkg = the .pkg +0444 and its folder +0555 (the `/app0/kraken` nullfs: ng falls back to
  LZ4 mode when it cannot open the .pkg), a .p5z the same with its folder (the `/app0/p5z` nullfs); folder = the game folder recursively (dirs +0555, files
  +0444). chmod failures (exFAT USB, read-only) are counted: one log line per title with the title
  id, modes fixed, failures and the first failed path and error (none when nothing changed).
- Purge (settings): delete caches of titles not in the library (`register::unmount_title` first;
  a dir whose unmount fails is skipped and logged), empty and rebuild the rest. It stops before the
  next title once MaxPack must stop mounting (another mounter started, or kstuff went away) and goes on at the next pass
  that mounts.

## Images (`src/image.rs`, `src/image/probe.rs`, `ps5/image.c`, `maxpack_logic::images` and `image_mount`)
An `.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc` image in a scan root (directly in it or one level below, as the other
sources) is a game source of its own. It is never put in a cache: MaxPack attaches it, mounts it read-only on its own folder and plays the game inside
as a plain folder (`Kind::Folder`, `Source.image` = the file, `Source.path` = the game folder in the mount). The
mounting is ported by hand from Kraken Mount v0.4.2 (THIRD_PARTY_NOTICES); the UFS2 profile is ShadowMountPlus's
(`sm_mount_defs.h`), as Kraken Mount ports it, and the PFS and nested-PFS profiles are ShadowMountPlus 1.7's
(`sm_mount_defs.h`, `sm_image.c`: their constants and option lists only, no code taken). Nothing about `.ffpkg`,
`.ffpfs` or `.ffpfsc` has been tried on a console yet (console checklist, sections 16 and 17). Nothing about `.pkg`,
`.p5z` or folders changes.

**The kind** (`images::ImageFs`, as ShadowMountPlus decides it): the extension, in any case, says the filesystem:
`.exfat` is exFAT, `.ffpkg` is UFS2, `.ffpfs` is PFS and `.ffpfsc` a PFS container. The engine must then read the file
as that kind (`mp_source_kind_name` says `"exfat"`, `"ufs2"`, `"pfs"` or `"pfsc"`; `images::kind_matches`); otherwise
the image is refused with its kind's code (`not_exfat`, `not_ufs2`, `not_pfs`, `not_pfsc`) and the text `not an exFAT
image (the engine reads it as <kind>)`, `not a UFS2 image (...)`, `not a PFS image (...)` or `not a container MaxPack
plays (the engine reads it as <kind>)`. An `.ffpfsc` must also hold, one level deep, one exFAT, UFS2 or PFS image
(`mp_source_levels` 1 and `mp_source_inner_name` `exfat`, `ufs2` or `pfs`; `images::pfsc_inside`): a container inside
a container is `not_pfsc` with `a container inside a container: MaxPack plays one level`, anything else inside `the
file inside is not an image MaxPack plays (<kind>)`. With this engine a container whose file is no image is read as a
plain `pfs`, so that one is refused by the kind check instead. The exFAT and UFS2 profiles:

| | `.exfat` | `.ffpkg` |
|---|---|---|
| Pre-check in Rust | the boot sector (below) | the UFS2 superblock (below) |
| `nmount` `fstype` | `exfatfs` | `ufs` |
| nmount options | the ten below, and `MNT_RDONLY` | `fstype`, `from`, `fspath`, `budgetid=game`, `async`, `noatime`, `automounted`; `MNT_RDONLY`, and `MNT_NOATIME` away from `/data` and `/user` |
| Under `/data` or `/user` | LVD type 5, flags 0x1c, unit 0x10000 | LVD type 5, flags 0x1c, unit 0x10000 |
| Anywhere else (USB, M.2 slot) | LVD type 0, flags 0x1c, unit 0x10000 | LVD type 7, flags 0x1e, unit = the sector |
| Sector | 512, or the backing filesystem's `f_bsize` (else `f_iosize`) when 1..511 | 4096, or the same when 1..4095 |

The PFS profiles (`image_mount::pfs_profile`, `pfsc_outer_profile`, `pfsc_inner_profile`, from ShadowMountPlus 1.7's
`sm_mount_defs.h` and `sm_image.c`):

| image | LVD type | sector | unit | flags | nmount flags | where |
|---|---|---|---|---|---|---|
| `.ffpfs` under `/data` or `/user` | 5 | 4096, or the backing fs's `f_bsize` (else `f_iosize`) when 1…4095 | 0x10000 (the sector when it does not divide it) | 0x1c | `MNT_RDONLY` | `/mnt/maxpack/<name>` |
| `.ffpfs` elsewhere | 5 | as above | the sector | 0x1c | `MNT_RDONLY` | `/mnt/maxpack/<name>` |
| `.ffpfsc` outer | 9 | 4096 | 4096 | 0x1c | `MNT_RDONLY` | `/mnt/maxpack/pfsc/<name>` |
| its inner PFS | 8 | 4096 | 4096 | 0x1c | `MNT_RDONLY` | `/mnt/maxpack/<name>` |
| its inner exFAT / UFS2 | `exfat_profile` / `ufs2_profile` of the inner path (legacy: type 0 / 7) | 512 / 4096 (or the backing fs's block size, as in the first table) | 0x10000 / the sector | 0x1c / 0x1e | `MNT_RDONLY` (UFS2: and `MNT_NOATIME`) | `/mnt/maxpack/<name>` |

The PFS nmount options after `from` and `fspath` (`image_mount::fs_options`), the same for an `.ffpfs`, an `.ffpfsc`'s
container and a PFS image inside it: `fstype=pfs`, `sigverify=0`, `mkeymode=AC`, `budgetid=game`, `playgo=0`,
`disc=0`, `ekpfs=` 64 zeros, `async`, `noatime`, `automounted` (no `errmsg`, no `force`), with `MNT_RDONLY`. The attach
is `LVD_IOC_ATTACH_V0` with one file layer and `NO_BITMAP`, as for an `.exfat`; ShadowMountPlus's optional
`PFS_GDDR5_CACHE_IOCTL` is not used. `<name>` is `mount_name` of the image path: the `.ffpfsc` file's for both of its
mounts.

**The probe** (`src/image/probe.rs`, `ps5/image.c`). The scan reads an image before it attaches anything.
- Rust reads the first 512 bytes of an `.exfat`: `EXFAT   ` at byte 3 and a FAT of at most 256 MiB,
  `(ClusterCount + 2) * 4` (`images::boot_check`). So a renamed `.pkg` is never decrypted and a huge FAT is never
  loaded.
- **The UFS2 pre-check** (`images::ufs2_check`). Of an `.ffpkg` Rust reads 1376 bytes at offset 65536 (FreeBSD's
  `SBLOCK_UFS2`, where `newfs`, `makefs` and `mkufs2.sh` write the superblock) and requires `fs_magic` (u32 at 1372)
  `0x19540119`, `fs_sblockloc` (i64 at 1000) 65536 and `fs_bsize` (u32 at 48) a power of two from 4096 to 65536, the
  engine's own bound. UFS1's magic `0x00011954` says `a UFS1 image: MaxPack plays UFS2 only`; a file too short, or any
  other superblock, is `not_ufs2` with its text. This happens before the engine opens the file, so a renamed `.pkg`
  or `.exfat` is never decrypted or read as an image and never attached. The engine's other superblock places (0,
  8192, 262144) are not offered for play: no UFS2 tool writes them.
- **The PFS pre-check** (`images::pfs_check`). Of an `.ffpfs` or an `.ffpfsc` Rust reads the first 0x28 bytes and
  requires version 1 or 2 (u64 at 0), the magic 20130315 (u64 at 8), a mode (u16 at 0x1C) without 0x1 (signed) or 0x4
  (encrypted), and a block size (u32 at 0x20) that is a power of two from 4096 to 1048576. A package (`\x7FFIH`), an
  exFAT boot sector and a UFS2 image (zeros at 0) fail the version or the magic (`not a PFS image`), a file shorter
  than 0x28 bytes is `not a PFS image (shorter than its header)`, and a signed or encrypted one `a signed or encrypted
  PFS image: MaxPack plays unsigned ones`: each with its extension's code (`not_pfs`, `not_pfsc`), before the engine
  opens the file, so it is never decrypted, read as an image or attached.
- Then the engine's own reader (`mp_source_open`, through the thin C shim `ps5/image.c`, which uses only `mp_source.h`'s
  public calls, so Rust never mirrors `mp_err` or `mp_entry`) lists the files (an `.ffpkg` through its UFS2 reader, an
  `.ffpfs` through its PFS reader, an `.ffpfsc` through its container reader: the files of the image inside); its kind
  must be the extension's (`kind_matches`), and an `.ffpfsc`'s inside one MaxPack plays (`pfsc_inside`, from the shim's
  `maxpack_image_levels` and `maxpack_image_inner`), which the scan hands to the mount. The game
  folder is the image root when it holds `eboot.bin` and `sce_sys/param.json`, else the first folder in the root
  (sorted, not starting with `.`) that holds both (`images::game_of`); its `param.json` is read (at most 4 MiB) and
  parsed by `parse_param`; the packing comes from the file list (`images::packing_of`: `ampr_zstd.index`, else
  `ampr_assets.index`, else plain), so it is known without a mount.
- The probe is memoized by (path, size, mtime), results and refusals (`images::ProbeMemo`). An I/O error (not an
  `InvalidData`) is tried again next pass and never memoized. An engine refusal is believed as a `.p5z`'s "damaged" is:
  only when the next pass gives it again for the same path, size and mtime; the first one is "cannot be read now, tried
  again next pass". A pass forgets the images it did not probe (`end_probe_pass`), so one whose drive was unplugged is
  read again when it is back. An image still being copied (`stability_wait_seconds`, or a name with a `.maxpack-recv`
  suffix) is neither read nor attached; it is listed with its file name's `[TID]`, if any, and no code.
- Refusals, as `code` of the `images` entry: `not_exfat` (for an `.exfat`), `not_ufs2` (for an `.ffpkg`), `not_pfs` (for
  an `.ffpfs`) or `not_pfsc` (for an `.ffpfsc`, also for what its container holds), `unreadable`, `no_game`, `bad_param`
  (the game's param.json) and `mount_failed` (below).

**The profile and the mount.** Kraken's exFAT row (`image_mount::exfat_profile`; the `.ffpkg` column of the table above is `image_mount::ufs2_profile`, and the PFS rows are the second table's):
- LVD attach through `/dev/lvdctl` with `LVD_IOC_ATTACH_V0` only (no MD backend); sector 512, or the backing
  filesystem's `f_bsize` (else `f_iosize`) when that is between 1 and 511; secondary unit 0x10000, or the sector when
  0x10000 is not a multiple of it; flags 0x1c; image type 5 under `/data` or `/user`, else 0 (internal M.2 included:
  Kraken Mount 0.4.2's rule, which it has tested).
- `nmount` of `exfatfs` from `/dev/lvdN` with Kraken's ten options (`from`, `fspath`, `fstype`, `budgetid=game`,
  `large=yes`, `timezone=static`, `async`, `noatime`, `ignoreacl`, `automounted`) and `MNT_RDONLY`. After the attach it
  waits up to 10 s for the node to appear. Every failure after the attach detaches that unit again, once nothing is
  mounted at the mount point.
- The mount point is `/mnt/maxpack/<stem>_<fnv1a32(image path):08x>` (`images::mount_point`): the stem is the file name
  without its extension, only ASCII letters, digits, `-` and `_` kept, cut to 27 (it may be empty), so the name stays
  under the 88 bytes of a statfs `f_mntonname`; the hash is ShadowMountPlus's and Kraken Mount's, which is how other
  tools' mounts are recognised. An image whose path is not UTF-8, or has a line break in it (its record could not be
  read back), is not mounted: `mount_failed` with the reason.
- The record `/data/maxpack/image-mounts/<mount name>` holds `<unit>\n<image path>` (one trailing `\n` is accepted on
  reading). It is written last; without it no later pass could prove the unit is ours.
- `/mnt/maxpack` is never a scan root or a source (`roots::Forbidden::ImageMounts`), so our mounts are never scanned
  as folder games.
- The log line is `<image>: mounted /dev/lvd<N> on /mnt/maxpack/<name> (exfatfs, read-only, lvd type <5|0> sector <S>
  unit 0x10000)`; of an `.ffpkg`, `(ufs, read-only, lvd type <5|7> sector <S> unit <0x10000|S>)`; of an `.ffpfs`,
  `(pfs, read-only, lvd type 5 sector <S> unit <0x10000|S>)` (`image_mount::mounted_line`). The same game as an
  `.exfat` and an `.ffpkg` (MaxPack for the PC makes both, and an `.ffpfs` and an `.ffpfsc` too) has two mount points,
  since the hash is of the path, and one copy wins the title as any two copies do (`dups::wins`): the other is a
  duplicate, never attached.

**An `.ffpfsc`: two mounts** (`image::ensure` with the kind the probe read inside it; Ruling R4). Its container is
attached with `pfsc_outer_profile` and mounted on `images::outer_mount_point(img)` =
`/mnt/maxpack/pfsc/<mount_name(img)>`, its record (`<unit>\n<image path>`, as any image's) in
`/data/maxpack/image-mounts/pfsc/<mount_name(img)>` (`image_mount::STATE_DIR_PFSC`). Then the one file in the
container's root is attached with `pfsc_inner_profile` and mounted on the image's `mount_point(img)`, its record in
`/data/maxpack/image-mounts/` as any image's. The log has two lines: `<img>: mounted /dev/lvdN on
/mnt/maxpack/pfsc/<name> (pfs container, read-only, lvd type 9 sector 4096 unit 0x1000)`, then `<img>: mounted
/dev/lvdM on /mnt/maxpack/<name> (<fstype> inside the container, read-only, lvd type <T> sector <S> unit <U>)`. Each
mount has the reuse and release rules below (`settle`), and the image inside is always released before its container.
- **What the container holds** (`image_mount::container_file`): its mounted root must hold exactly one entry, a regular
  file, and that file is attached. Anything else refuses it with `the container holds <n> files`, `<n>` counting every
  entry of the root, except that a lone entry that is not a regular file (a folder, a link) counts as 0. The container
  is released again then, mounted by this call or reused; the failure counts toward a belief (`MountFailures`) only
  when this call mounted it.
- **Not now, or a failure inside** (pre-flight F4): when `may_attach` turns false after this call mounted the
  container, or the attach of the image inside fails, the container is released again before `ensure` returns, so
  nothing stays attached while another mounter runs and no container is left serving nothing.
- **The release order** (`image_mount::container_release`). A container is released only when nothing is at its
  image's mount point (no live or dead mount, recorded or not) and the pass does not keep that image (the keep set
  holds the image's `mount_point`); else it stays for a later pass (`InnerMounted`, `Kept`), never left to the kernel
  refusing the unmount. `release_tree` of an image's mount point releases the titles on it, the mount, then, when its
  record names an `.ffpfsc` (`image_mount::container_of`), the container through that check; `release_tree` of a
  container's own mount point goes through the same check by the image its record names. `mounts()` lists only the
  records of `STATE_DIR` (regular files), so a container is in `outer_mounts()` alone; `mount_of` gives None under
  `/mnt/maxpack/pfsc`, and `image_mount::record_dir` says which state folder keeps a mount point's record.
- **A container left without its image** (`image_mount::orphan_containers`): each pass, after `release_unused` has
  released the unused image mounts, every recorded container whose image has no inner mount recorded at its
  `mount_point` (released just now, or by a copy of the payload stopped between the two releases) is released through
  `container_release`, which still keeps one the pass keeps or whose image's mount point is not clear.
- **Delete** releases the image's mount and then its container (`image::release_image`), the container even when the
  record of the image inside is gone, before the file is removed. **Eject** releases our image mounts on the drive,
  then the containers of the `.ffpfsc` images on it; one whose image inside is still mounted is busy and refuses the
  eject.

**When it is attached.** Only while `state.mounts() && !state.paused()` (the scan's `may_mount`), asked right before each
attach; `ensure` returns `Ok(None)` for "not now", and the image keeps its place as an image to try again
(`ScanResult::retry_images`, also in `unstable`: its title, entry and registration are held and its mount kept, as for
a source being copied). Reusing a live mount of ours needs no such check. The copy that loses its title
(`dups::wins`, ranked as a folder; asked before the attach) is never attached: it is a `duplicate`, with `path` = the
image file.

**Reuse, release and the keep set** (`image_mount::decide_seen`, `unit_to_release`, `release_list`).
- What is at the mount point comes from `statfs` and the mount table (`image_mount::live_of`): absent, mounted from some
  device, or dead (it is in the table but `statfs` fails: its drive was unplugged). A mount is reused only when its
  source is `/dev/lvd<the recorded unit>` and the recorded image is this one. The log says `reusing /dev/lvdN on
  /mnt/maxpack/<name>` once per run, for a mount left by an earlier copy of the payload (a restart without a reboot);
  a mount this run made is not logged again.
- The stamp of each of our mounts' image (`image_mount::FileStamp`: the device of the filesystem holding it, `st_dev`,
  its size and its mtime) is remembered in this run, compared for equality only (the console's clock is wrong, so no
  ordering). An image rewritten at the same path (an FTP re-upload) no longer matches its mount: the mount is released
  and made again once the file is complete. While it is written its mount is released (it would serve old or torn
  content) unless a running title is on it. The console itself does not change the image's date. A drive mounted again
  between two passes (unplugged and plugged back, or after rest mode) gives the image another device: our mount reads
  through the drive's old mount, and may still answer `statfs` while every read of the game fails, so it is released
  and made again the same way.
- Anything else at our mount point (not our unit, another image) is released first, a dead mount with its recorded unit.
- Each pass, after the scan, every mount of ours not in the keep set is released, with the titles on it
  (`release_unused`, `release_tree`: `register::unmount_title` of each `/system_ex/app/<TID>` from the mount, then the
  mount, then its unit). The keep set is the mount points of the library's image games (not held) and of the images
  tried again next pass. So the mount of an image that is gone, moved, excluded, being written, a duplicate or no longer
  a game is released; a running title's mount stays; a busy one is tried again next pass (logged once per change). Never
  `MNT_FORCE`. Nothing is released when the payload quits: the mounts outlive it, and the next copy reuses them.
- A unit is detached only when the live mount is ours, or the mount is dead and the mount table also names the recorded
  unit (attached this boot); a record with nothing mounted at its point (from before a reboot) never detaches the unit
  it names, since that number may be another device's now; a unit that still backs another mount is never detached.
- A mount failure is counted only when the attach path fails (`MountFailures`): it is believed after two passes for the
  same path and stamp, and the image is then not tried again until the file changes, its mount point is cleared, its
  drive goes away and comes back (a pass forgets what it did not try, and a drive mounted again gives another device),
  or the payload restarts. A busy release never counts. A believed failure is listed as `mount_failed` with its reason.

**Other tools' mounts** (`image_mount::foreign_mount`, `hold`; an `.ffpkg` or `.ffpfs` ShadowMountPlus left mounted is held like an `.exfat`,
and so is an `.ffpfsc` whose container it left on `/mnt/shadowmnt/pfsc/<stem>_<hash>`). A live mount counts as another tool's when it comes from
`/dev/lvd*` or `/dev/md*`, sits directly in one of those tools' mount folders (ShadowMountPlus's, with its `pfsc` subfolder, and Kraken Mount's; `maxpack_logic::image_mount::foreign_bases`), and its
name ends in `_<fnv1a32(image path):08x>`. That image is *held* (`Source.held_by` = `ShadowMount+` or `Kraken Mount`):
it stays a game entry with `status "error"` and `error_code "image_held"`, and it is never attached, built, registered or
released. Its title is dropped from the overlay set (`state.titles`), so the launch watcher puts no fakelib of ours on a
launch made through the other tool, and it is not counted as MaxPack's (`web::uninstalled`); a held title gets no
MaxPack overlay. The log line is `<TID> (<image>): <tool> has this image mounted; MaxPack leaves another tool's mounts
alone (restart the console to play it here)`, once per image per run. An excluded `.exfat` is never opened, but another
tool may hold it: purge and auto-remove keep the titles it may name (its file name's `[TID]` and the caches built from
its mount) off their lists (`left_alone`; also when the mount table cannot be read). A held image outside the scan
roots is not recognised.

**Delete and eject** act on the file. The page sends `g.image || g.path` and the server compares it with
`Source::origin()`. Delete unmounts the title, releases the image's mount and an `.ffpfsc`'s
container (`release_image`) and removes the file; a busy
mount answers 409 and the file stays; a held image answers 409 before any release. Eject refuses a drive when an image
the last scan listed on it (a game, a duplicate or a listed image) is held, and releases our image mounts on the drive
(then the containers of `.ffpfsc` images on it) before the system's eject. The installer's uninstall names the image file too (`origin()`), and its mount is released on
the next pass.

**Deliberate shortcuts** (Kraken Mount's "ponytail" list, as it applies to `.exfat`):
- One level of container: an `.ffpfsc` inside an `.ffpfsc`, or a container holding anything but one exFAT, UFS2 or PFS
  image, is listed (`not_pfsc`) and never mounted. A signed or encrypted PFS image is not played.
- No size check of the image inside an `.ffpfsc` before the engine reads it (pre-flight F5, a known limit): the PFS
  pre-check covers the container's header only, and the engine loads an inner exFAT's whole FAT, so the 256 MiB FAT
  bound of an `.exfat` (`boot_check`) does not apply inside a container, and an engine failure there is read again on
  the next pass until it is believed. A crafted or huge `.ffpfsc` of another tool can cost the payload that memory on
  each read; the engine is not changed for it in this version.
- A container whose record is gone cannot name its image's mount point: `release_tree` releases it as a plain mount.
- One game per image (the first folder holding `eboot.bin` and `sce_sys/param.json`), at most one level deep.
- `LVD_IOC_ATTACH_V0` and the single-image profile only (every kind; an `.ffpfsc` is two such attaches), no MD backend,
  no writable mount.
- A mount name keeps only ASCII; two images whose names differ elsewhere differ by the hash.
- A unit whose mount went without its detach (a failed detach, the payload killed in between) stays attached until a
  reboot: its number alone cannot tell.
- Shutting down or rebinding the port can end the process in the middle of a mount.
- An image inside an excluded folder or root is never seen, so purge may act on its title.
- The engine's installer still hands an installed image (`.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`) to ShadowMountPlus
  (`smp_pending`), and probes an `.ffpkg`, an `.ffpfs` and an `.ffpfsc` by its `[TID]` name as it does an `.exfat`, so
  such an image, of any of the four kinds, may show as held by ShadowMount+ until that hand-off is decided.

## Flow (`src/main.rs`)
Start: `umask(0)` first, so every dir/file the payload creates is 0777/0666 (as SMP, which mkdirs
0777) whatever elfldr passes; then create dirs, load config, take port 8095 (asks an older copy to quit), install the bundled
`libSceAmpr.sprx` when `ampr/libSceAmpr.sprx` is missing or matches `ampr.bundled` (an older bundled
copy; a file put there by hand is kept; see Auto-update below), ampr chmod, the self copy and the self-update look
(Self-update below) on their own threads, web thread, klog thread when `debug`, then wait
(2 s poll, one toast, `waiting` in `/api/state` for the UI banner) until kstuff answers its KEKCALL_CHECK probe (`sys::kstuff_loaded`,
SMP `sm_kstuff_is_loaded`), then the mounter thread and the launch watcher thread.
The installer (`src/installer.rs`) starts on its own thread right after the port is taken, whatever the
mounter state (see Installer below). The home-screen tile registers once, after that wait, and never
while another mounter runs (`main::register_tile_when_mounting`: on FW 12+ the tile goes in with
InstallAll, which installs whatever is staged in `/user/app`, the other mounter's titles too); it is
registered once that mounter stops, and meanwhile the page opens at `http://<console IP>:8095`.
Another mounter: kstuff, then one walk of the process list for a `shadowmountplus.elf` or `kraken-mount.elf` process, is looked at every
2 s (`watch_mounter`, which wakes the loop on a change) and at each loop turn, through `maxpack_logic::mounter::Debounced` into
`State::mounter`: a mounter found counts at once; it counts as gone only after two clean looks at least 2 s apart, and a walk of the
process list cut short (`launch::running_names` error: sysctl failed, a bad record) still counts a mounter seen before it
(`maxpack_logic::mounter::walk_look`); only an empty failed walk is an Error, which changes nothing. While it is not Ready: no scan,
build, register, purge or auto-remove (both also stop before their next title), `/api/delete` and `/api/eject` answer 409, a pass in progress stops before its next title (a title built meanwhile is neither registered
nor mounted), the launch watcher mounts no new overlay (a launch first seen then never gets one; overlays already up still go on
exit as always), one toast per change, `waiting` = `"other:<process>"`; the web UI stays up (`State::installer_only`). Back to Ready:
every title is checked again (`registered` and `failed` cleared), so titles the other mounter remounted are adopted again. Loop every `scan_interval_seconds` or on
wake: reload config (under the settings lock, which the web's setting changes hold too, so a pass never puts an older
copy over a newer one), scan (sources in `exclude` skipped, see Settings; a source excluded while the pass runs is
skipped before its build or register), then for each game: freshness check, build if stale or forced,
register (once per run, and after every rebuild), status `ready`. Right before the register (or the
mount-only path below), once per run per title, `cache::fix_access` opens up the cache and the
source for the game and the system services (it only adds missing bits); a relinked moved game
gets it right after `cache::relink`. A game whose cache is fresh and
which is already registered (`register::is_registered`) is not re-registered: only `register::mount`
redoes the missing app0 nullfs (gone after a reboot); for such a pkg the scan reads title id/name from
the cache's `sce_sys/param.json` and never opens the .pkg. A fresh title registered by this run still
gets `register::mount` every scan (a no-op when app0 is mounted there; redoes it after a USB replug);
a title that leaves the scan is forgotten, so it goes through the full path when it is back.
A moved game (`Fresh::Moved`, not forced): a folder's `/system_ex/app/<TID>` stack is redone on the
new folder first (`register::remount`, backport unionfs included, never MNT_FORCE), then
`cache::relink`; logged with the title id and both paths, toast `i18n::moved`; then the usual
fresh path. A failed relink or remount falls back to a rebuild.
Stability (`stability_wait_seconds`, SMP sm_stability.c): a source whose youngest max(mtime, ctime) is
under the wait is still being copied (a pkg: the file; a folder: the folder, `sce_sys/`,
`sce_sys/param.json` and `eboot.bin` only) and is skipped this pass (`ScanResult::unstable`, logged once until stable): not gone, so its entry,
registration and cache stay, and a new one shows up once it is stable. A Purge waits until no
source is being copied (purge empties kept caches, and an unstable one would not rebuild that pass). A clock in the future counts as stable.
An unstable source reserves its title id for duplicate detection (a pkg: the title id of an earlier cache of that path; a
folder: its `param.json`, else that cache), so a copy in flight that would win keeps the other copy out (an unstable loser reserves nothing).
A `.p5z` the scan tries again next pass (it cannot be opened now, or a first "damaged" verdict) reserves the title id of
an earlier cache of that path the same way: another `.p5z` of that title cannot take it, and rebuild its cache, for that one pass.
Auto-remove (`auto_remove_missing`, SMP auto_remove_missing_games): after each full scan pass (timers
start only after the first one, so a drive mounted late is not missing; not while paused), a built cache
(`.done`) whose stamp source is gone (ENOENT/ENOTDIR only) starts a timer in memory (a restart starts over).
Excluded, timer reset: a title this scan lists (moved, or still being copied), a running one, one an image of this
scan names as `[TID]` (ShadowMountPlus may serve it from there), the title of an image of this scan that MaxPack does
not play (its `param.json`'s once read, so one whose mount failed keeps its tile), the titles of an excluded image
(`image_mount::image_titles`: its file name's `[TID]` and the caches built from its mount, whose source, our mount, is
released; `maxpack_logic::images::images_keep_title`), one with DLC in `/user/addcont/<TID>` (a stat error there
protects too). Missing for `auto_remove_delay_seconds`: unregister
as `/api/delete` (each title rechecks that no game runs; unmount without force, a busy mount retried next pass;
uninstall, then `register::forget` so a returning source registers in full: `is_registered` reads app.db as bytes); the cache stays for a
return; a failed uninstall is logged once and not retried until the source returns or a restart.
A title with an installed copy (`/user/app/<TID>/app.pkg` or `/mnt/ext{0,1}/user/app/<TID>`; a stat error other than
ENOENT/ENOTDIR counts as one; `register::installed_copy`, the rule in `maxpack_logic::sony`) or no staged
`/user/app/<TID>/sce_sys/param.json` is never removed (`register::is_ours`, rechecked every pass, logged once per run).
Installed games: a source whose title id has such an installed copy is never registered or mounted, and its launch
gets no overlay (`main::process`, checked every pass before anything else; status `error` with `installed_copy`, logged
once until the install goes; also left out of `titles`). A dumped folder of a retail game that is also installed stays as
it is, and so does the installed game.
An install that starts while MaxPack has the title (the console's Package Installer on a `.pkg` MaxPack also plays from
the root of a USB drive): `build_and_register` looks again right before it mounts or stages anything (a build can take
minutes), and `install_staged` right before sceAppInstUtilAppInstallAll, which registers every folder of `/user/app`
with a `sce_sys`: a title that now shows an installed copy leaves the batch (`maxpack_logic::sony::split_staged`).
Whenever a title steps aside (`main::step_aside`) for a copy that is surely there (`Look::Present`, or staged by that
very pass), MaxPack takes back what this run did for it, as `register` records it (`register::Made`): the files it
staged in `/user/app/<TID>` (`maxpack_logic::sony::staged_paths`: `sce_sys` and `icon0.png`), each only while it is
still the one staged (device, inode, length, mtime) and only in a real folder, not a link (`register::unstage`); and its
mounts at `/system_ex/app/<TID>`: that very nullfs or backport overlay this run made there (by the fsid statfs gave it
right after the mount; a nullfs found in place and used is not recorded), or a nullfs of a cache folder
(`maxpack_logic::sony::ours_at_system_ex`), top first, never forced, retried every pass while busy
(`register::release_ours`). Another tool's mount of the same game folder (another fsid), the system's mount of the
installed game, the app.db rows and the appmeta stay as they are; a staged file is recorded after a failed copy only
when written since the copy began, and the record drops what `unmount_title`, `release_ours` and `forget` took away.
Not covered: an install that starts during the sceAppInstUtilAppInstallAll call itself (about 20 s); the `sce_sys` of a
title registered by an earlier run, which stays unless the installer clears it (it asks to overwrite that registration
first); a folder game's nullfs or overlay mounted by an earlier run (only a cache nullfs is known without the record); a
title whose copy only a drive answering badly shows, when this pass did not stage it (it steps aside without undoing);
and a mount the system makes at `/system_ex/app/<TID>` between `release_ours`'s statfs and its unmount by path.
Auto-update (ampr-emu-ng, `main::ampr_update`, `maxpack_logic::ampr`): every game loads the
`libSceAmpr.sprx` it installs, so it is checked as the self-update checks `maxpack.elf` (Self-update, below:
the same `SHA256SUMS` parsing, checksum check and gate). At start, when `ampr_auto_update` is on (whatever
`inject_ampr` says: pkg games always use the ampr dir), a background thread first asks the secure-connection
self-test's record: until it has passed on this console (`update::tls_gate`, `ampr::gate`) nothing is asked
or downloaded, and one line is logged (`ampr: update: nothing installed (tls_unchecked): ...`). Then it asks
`https://api.github.com/repos/DeLFuS77/ampr-emu-ng/releases/latest` (stable releases only: betas are
pre-releases, and a draft or pre-release answer is refused). The release must have exactly one
`libSceAmpr.sprx` at `https://github.com/DeLFuS77/ampr-emu-ng/releases/download/<tag>/libSceAmpr.sprx`
(1 byte to 16 MiB; `libSceAmpr-debug.sprx` is never taken), else it is logged and nothing is installed.
When its `tag_name` is newer than the installed version, it needs the release's `SHA256SUMS` asset too
(exactly one, at the same download URL, up to 64 KiB): without it nothing is downloaded. It downloads
`SHA256SUMS`, then `libSceAmpr.sprx`, and installs it only when its size is the asset's, it starts with the
ELF or SELF magic and its SHA-256 is the one `SHA256SUMS` lists for `libSceAmpr.sprx` (that exact name, 64 hex
digits, listed once: `update::listed_sha256`). A missing, malformed or mismatching `SHA256SUMS` (or another
size or magic) installs nothing, is logged with why (`ampr: update: nothing installed (checksum): ...`) and
toasted (`i18n::ampr_refused`). A checked file is written to a temp file in `/data/maxpack`, chmod 0777,
renamed to `/data/maxpack/ampr/libSceAmpr.sprx`, recorded in `ampr.bundled` as `<tag> <len> <crc32>` and
toasted (`i18n::ampr_updated`). A copy we wrote (bundled or downloaded) is ours: the bundled copy replaces
ours only when the bundled version is newer; a hand-placed file is kept by both, and ownership is checked
again after the download. Network errors are logged and retried up to 3 times 20 s apart (not a body over its size
limit, `net::too_large`, which stays over it), then nothing
until the next start. An install wakes the scan loop (fakelib refresh); one update runs at a time.
Never a downgrade, at start or forced (`maxpack_logic::ampr::not_older`): a release older than the bundled
`VERSION` or than the version in use (`known_version`), or whose tag is not a version, is refused before anything
is downloaded or moved aside (`older`, 409: an older ampr-emu-ng stops every `.p5z` that grew, Cache), logged
`ampr: update: nothing installed (older): ...`.
Settings has "Update ampr-emu-ng now" (`POST /api/ampr/update`): forced, one attempt, installs the latest
stable release whatever is installed, with the same gate and checks; a hand-placed file is first moved to
`/data/maxpack/libSceAmpr.sprx.hand` (one backup, outside `ampr/`); a release older than the bundled one or the one in
use is refused there too (`older`, the page's `amprFail_older`). Until the secure-connection self-test
has passed, Settings says under the ampr-emu-ng row that its updates stay off (`amprNeedsTls`), and the
button's refusal shows the self-update's text (`updFail_tls_unchecked`). HTTPS goes through the console's
sceHttp/sceSsl with 4 built-in root CAs (from SMP).
Running game: while `launch::watch` reports a live session (`running`), the loop does no
scan/build/register/purge (a game starting mid-scan stops the scan before the next title);
rescan/rebuild/purge requests stay queued and run after the game exits (2 s poll).
Toasts: `sceNotificationSend` system toast (dump-forge/SMP JSON, icon `/user/data/maxpack/notify-icon.png`),
the old `sceKernelSendNotificationRequest` only as fallback. Toast texts (`src/i18n.rs`) follow the console language
(`sceSystemServiceParamGetInt` lang, read per toast; dump-forge's 11: en ru zh de es fr ja pt it ko ar), English when it
cannot be read; "MaxPack", title names and paths stay as they are. A failed game is retried
only when its inputs change (`main::inputs_key`: the stamp, the input mtimes, the ampr dir's files (`cache::ampr_state`) and `ampr.bundled`, its effective `playgo_off`,
`cache::overlay_off` and `cache::fakelib_mode`) or a rebuild is forced (not a `.p5z` build short of space, `cache::NoSpace`, or whose
`.p5z` the engine could not open just now, `cache::TryAgain`: both are tried again every pass, their tries not logged).
Duplicate title ids: a folder beats a pkg, which beats a .p5z
(`maxpack_logic::dups::claim`; ranks `RANK_FOLDER` < `RANK_PKG` < `RANK_P5Z`), then the first scan root wins; the others
show `duplicate`. A `.p5z` installed with the Install tab is thus superseded by its folder and shows as a duplicate; the
cache, whose stamp now differs in its kind, is rebuilt as the folder's, which removes the loose files the `.p5z` had
extracted (they are in its `.built`) and frees their space. When that folder is uninstalled, the `.p5z` is the game again. Low `/data` space (checked before the games, before and after each
build, after the scan): toast once per run and a UI banner.

## Register (`src/register.rs`)
SMP port: copy `sce_sys` to `/user/app/<TID>/sce_sys` + `icon0.png`, appmeta, trophy data,
nullfs `app0 -> /system_ex/app/<TID>` (app0 = cache dir for FPKG, game folder for Folder),
for a Folder with a backport a unionfs of the backport dir on top (SMP
`mount_backport_overlay`), then `sceAppInstUtilAppInstallTitleDir`. Where it does not resolve
(FW 12+) the title is only staged: InstallAll registers every folder under `/user/app`, so the scan
pass calls it once after its last game for every title staged in it (SMP install queue). Not
when the pass stopped for a game start: nothing registers while a game runs, and the titles staged
so far are not registered yet, so the pass after the game exits stages them again and installs them. Logged `<TIDs>: <dlsym error>; sceAppInstUtilAppInstallAll:
<rc> (<ms> ms)`; a failure marks each of those titles failed. A batch of more than one title
gets one toast (`<n> games registered` / `<n> games failed`) instead of one per title.
The tile (`MXPK00001`) is staged the same way on FW 12+ (`tile_staged`): the pass calls InstallAll
for it even with no game staged (not while a game runs), and `tile.ok` gets its hash once that succeeds
(a failed call leaves it `pending`, retried at the next start). The staged tile is taken before the call, so a tile the
tile thread stages while InstallAll runs waits for the next pass instead of being marked registered by a call that
never saw it (ported from the upstream project's 0.3.2). The tile registers again whenever
`tile.ok` lacks its param.json hash, a tile file changed, or app.db's `tbl_contentinfo` has no `MXPK00001`
row (`SELECT COUNT(*)`; an unreadable app.db trusts `tile.ok`).
Every staged copy (sce_sys, `icon0.png`, appmeta, trophy files) is set to 0666 after writing: a
copy keeps the source's mode, and a 0600 file from a game folder would stay unreadable for the
trophy and save services. A copied file named `param.json` gets SMP `copy_param_json_rewrite`: the
first `upgradable` becomes `standard` (`applicationDrmType`), logged `<TID>: param.json patched:
<dst>`; only the staged copies, never the game's own `sce_sys`. Trophy files
(`/system_data/priv/appmeta/<TID>/{trophy2,uds}/npbind.dat`, `param.json`) already there are not
overwritten (SMP), but get +0444 when a read bit is missing.
`/system_ex` is read-only unless etaHEN, SMP or kstuff-lite remounted it (elfldr does not): when
`mkdir -p /system_ex/app/<TID>` fails with EROFS, register remounts it once like SMP `remount_system_ex`
(`nmount` MNT_UPDATE of `/dev/ssd0.system_ex`) and retries. An existing title dir (EEXIST) needs no remount.
Title sound (`set_snd0info`, SMP `update_snd0info`): when `/user/appmeta/<TID>/snd0.at9` exists,
`UPDATE tbl_contentinfo SET snd0info = '/user/appmeta/<TID>/snd0.at9' WHERE titleId = <TID>` (rows
already pointing there are skipped) in `/system_data/priv/mms/app.db`, through `ps5/appdb.c` and the
SQLite 3.46.1 amalgamation (opened read-write, never created, busy timeout 3 s, one mutex for both
threads). Run 200 ms after a successful install call, once per run for a title already registered
(backfills older registrations), and after each game exit (the system rewrites the path); each runs on its own thread
(`spawn_snd0info`, the post-install one after the 200 ms), so a busy app.db (up to 3 s) holds neither the scan nor the watcher. Logged
`<TID>: snd0info set (<n> row(s))` only when a row changed; a failure is logged, never fatal.

## Launch (`src/launch.rs`)
As before (SMP sm_fakelib port): unionfs of `caches/<TID>/fakelib` (when non-empty) over the sandbox's
`<x>/common/lib` (the game's libs with ampr already copied on top, see Cache); one layer, no
mount of the ampr dir. Also nullfs of `/data` at `<sandbox>/data`, plus a nullfs of every mounted
`/mnt/usbN` / `/mnt/extN` at `<sandbox>/mnt/usbN` (pkg and packs on USB), and a read-only nullfs of
`/preinst/common/font` at `<sandbox>/preinst/common/font` when it exists (the console's fonts, which homebrew such as
ProsperoEden draws CJK, Arabic and Thai text with; SMP `mount_sandbox_fonts`, ported from the upstream project's 0.3.2).
Then, once the system's
`<sandbox>/app0` is mounted: when it is read-only, a read-write nullfs of `/system_ex/app/<TID>` (the
registered stack, backport unionfs included) over it; for a pkg game, a nullfs of the pkg's folder
(from the `.done` stamp's "source") at `<sandbox>/app0/kraken`; ng opens the .pkg named in `/app0/kraken.image`.
A single-file nullfs of the .pkg is refused by the kernel (ENOTDIR), hence the folder mount.
A .p5z game gets the same at `<sandbox>/app0/p5z`: `cache::mount_source` takes the folder below `/app0` from the stamp's
`kind` (`kraken` or `p5z`) and the file from its "source"; the `.p5z`'s folder is mounted read-only, so the game cannot
write beside it, and ampr-emu-ng finds the file through `/app0/maxpack.image` as `p5z/<file name>`.
All removed on exit, newest first: the nullfs mounts at once (left in the sandbox they hang ShellCore's
teardown and the console powers off), the overlay once ShellCore takes it down with common/lib (checked
every 250 ms), at most 3 s later (`EXIT_GRACE_MS`), or when the sandbox dir goes. An exec of the same title
in the same sandbox meanwhile (an exit-spawned ELF; a new overlay would fail with EBUSY)
cancels that and mounts the nullfs mounts again (~10 ms after the exec: the forked child gets its title id
only at the exec, so they cannot go back earlier). When the exec fallback cannot mount the overlay, they are
still mounted. A later copy of the payload (the previous one quit or crashed mid-game) adopts, in each sandbox where
our overlay is on `common/lib`, that overlay and our nullfs mounts there, in the order they were made so they go newest
first at the exit (`maxpack_logic::sandbox::ours`): `/data` and the drives (each from that very path), the fonts, the
writable `/app0` (a nullfs from `/system_ex/app/<TID>` that is not read-only, on top of a read-only mount of that
`/app0`: the system's, which is the only one `mount_app0` covers), then `/app0/kraken` or `/app0/p5z` (from the folder
of the stamp's source). Not adopted: a sandbox with our nullfs mounts and no overlay of ours (the exec fallback after a
failed overlay mounts them anyway), since ShadowMountPlus and the upstream project make the same mounts from the same
sources and nothing in the mount table tells them apart; its teardown can still hang if the payload died in that game.
When a session's cleanup ends, `register::spawn_snd0info(<TID>, 0)` (own thread).
No overlay when neither layer applies, and with an empty `fakelib/` (an `overlay_off` title, or a plain folder in the
fakelib mode `off`) no sandbox mount at all.

## Crash report (`src/crash.rs`, `maxpack_logic::crash`)
When an app crashes, the console writes `/user/devlog/system/sce_coredumps.0/<TID>_<n>/` with
`prosperocore-<n>-0x<pid>-<process>.prosperodmp` inside, and deletes the folder seconds later. No thread or watch of
its own: the launch watcher's NOTE_EXIT for a game it mounted (an exit-spawned ELF included) logs the exit status
from the event's data (a wait(2) status) on the `exit pid=...` line (`exited with N`, `killed by signal N`), then,
once the sandbox's nullfs mounts are gone (they must go first, see Launch), reads that folder once for `<TID>_*`
folders holding a dump with that pid. Only for a launch with our overlay on its `common/lib` at exit (the session's
`layers`, which only the cleanup's unmount takes, after this; an adopted session or an exit-spawned ELF in the same
sandbox has them too): a launch another mounter ran (even a unionfs of its own there), one with an empty `fakelib/`
(`overlay_off`), or one whose overlay failed to mount gets the exit line only, since the page would blame our dump, ng
or PlayGo stub. If no dump is there yet, it looks once more when that session's cleanup ends (0.4 to 3 s later, or when a
stale session is replaced, after its unmount), and logs
`pid=... killed by signal N; no crash dump in ...` when a killed game left none. A match logs `<TID>: crashed
(<process>, <status>), dump found at exit|<ms> ms after exit; the console's crash dump: <folder path>` and is kept as
the title's last crash in `/data/maxpack/crashes.json` (`{"<TID>": {at, process, folder, status}}`, keys sorted,
temp file + rename; a file that does not parse, or a key that is not a title id, reads as no crash), so it survives a
payload restart or a reboot. `at` is the console's clock, which may be years behind. `/api/state` shows it per game
and the report (`GET /api/report/<TID>`) names it. Ported from the upstream project's crash report (after its
0.3.1), with our paths.

## Module interfaces (contract between modules; keep these names)
```rust
// config.rs
pub const CONFIG_PATH: &str = "/data/maxpack/config.toml";
#[derive(Clone, PartialEq, Debug)]
pub struct Settings { pub scan_paths: Vec<String>, pub exclude: Vec<String>, pub inject_ampr: bool, pub add_emulators: bool,
  pub playgo_off: Vec<String>, pub hidden: Vec<String>, pub overlay_off: Vec<String>,
  pub fakelib_emulators: Vec<String>, pub fakelib_off: Vec<String>, pub manual_settings: Vec<String>,
  pub ampr_auto_update: bool, pub recommended_update: bool, pub backports: bool, pub scan_interval_secs: u64, pub stability_wait_secs: u64, pub low_space_gb: u64,
  pub auto_remove_missing: bool, pub auto_remove_delay_secs: u64, pub notify: bool, pub log: bool, pub debug: bool }
impl Default for Settings
pub fn load() -> Settings;                       // creates the file with defaults when missing
pub fn save(s: &Settings) -> std::io::Result<()>;
pub fn to_json(s: &Settings) -> serde_json::Value;          // keys = config keys, scanpath = array
pub fn from_json(v: &serde_json::Value) -> Result<Settings, String>;

// storage.rs
pub struct Drive { pub mount: String, pub label: String, pub kind: &'static str /* internal|usb|ext */,
  pub total: u64, pub free: u64 }
pub fn drives() -> Vec<Drive>;
pub fn drive_of(path: &std::path::Path) -> String;          // mount of the drive holding path ("/data", "/mnt/usb0")
pub fn default_scan_roots() -> Vec<String>;
pub fn mounted_aliases() -> Vec<String>;                    // mounted /mnt/usbN and /mnt/extN
pub fn ejectable(mount: &str) -> bool;                      // /mnt/usb0..7, /mnt/ext0

// scan.rs
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Packing { Plain, Zstd, Lz4 }
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Kind { Pkg, Folder(Packing), P5z }
pub fn kind_names(kind: Kind) -> (&'static str, Option<&'static str>); // /api/state kind and packing, maxpack_logic's names; an image game stays "folder" here (/api/state and the report say "exfat", "ffpkg", "ffpfs" or "ffpfsc")
#[derive(Clone, Debug)]
pub struct Source { pub path: std::path::PathBuf, pub kind: Kind, pub title_id: String, pub title_name: String,
  pub version: String, /* param.json contentVersion, or empty */
  pub drive: String, pub size: u64 /* pkg, .p5z or image file size; folder: 0 */, pub backport: Option<std::path::PathBuf>,
  pub image: Option<std::path::PathBuf> /* the image file (.exfat, .ffpkg, .ffpfs or .ffpfsc) that holds the game folder `path` (mounted under /mnt/maxpack); for a duplicate or a held image, `path` is this file too */,
  pub held_by: Option<&'static str> /* "ShadowMount+" | "Kraken Mount": that tool has the image mounted; never built, registered or mounted here */ }
impl Source { pub fn origin(&self) -> &std::path::Path; }  // what lies in the scan root: `image`, else `path` (the exclude check, delete and uninstall go by it)
pub struct ScanResult { pub games: Vec<Source>, pub duplicates: Vec<Source>, pub errors: Vec<(std::path::PathBuf, String)>,
  pub unstable: Vec<(std::path::PathBuf, Option<String> /* title id when known */)>, // still being copied: skipped, not gone
  pub images: Vec<Image>,                                                  // each image MaxPack does not play (any of the four kinds), with why, and each one still being copied
  pub retry_images: Vec<std::path::PathBuf>,                               // image files tried again next pass as they are (also in `unstable`): their mount is kept
  pub excluded_held: Vec<(std::path::PathBuf, maxpack_logic::image_mount::Hold, Vec<String>)>, // excluded images another tool has mounted, or may have, with the titles it may name
  pub excluded_titles: Vec<String>,                                         // the titles every excluded image may name (image_titles): kept from auto-remove
  pub unplayable: Vec<(std::path::PathBuf, maxpack_logic::p5z::Unplayable)> } // .p5z files the engine refuses: not games
pub fn scan(roots: &[String], exclude: &[String], backports: bool, stability_wait: u64, may_mount: &dyn Fn() -> bool) -> ScanResult;  // memoizes pkg param reads, believed .p5z verdicts and image probes by (path, size, mtime); `may_mount` is asked right before each image attach
pub struct Image { pub path: std::path::PathBuf, pub kind: &'static str /* "ffpkg"|"exfat"|"ffpfs"|"ffpfsc" */, pub title_id: Option<String>,
  pub code: Option<&'static str> /* "not_exfat"|"not_ufs2"|"not_pfs"|"not_pfsc"|"unreadable"|"no_game"|"bad_param"|"mount_failed": only on an image MaxPack does not play */, pub detail: Option<String> /* the English reason */ }
pub fn excluded(path: &std::path::Path, exclude: &[String]) -> bool; // path is an exclude entry or under one (whole components); backports too
pub fn still_written(paths: &[std::path::PathBuf], wait: u64) -> Option<u64>; // age in s of the youngest max(mtime, ctime) under wait; None = stable
pub fn parse_param(json: &[u8]) -> std::io::Result<(String, String, String)>; // (title_id, title_name, version); name: see below
pub fn valid_tid(t: &str) -> bool;

// image.rs (src/image/probe.rs reads without mounting; the pure rules are maxpack_logic::images and image_mount)
pub fn probe(image: &Path, size: u64, mtime: i64) -> Result<Probe /* {game, param, packing} */, ProbeError /* Io (tried again) | Refused {code, why} */>;
pub fn end_probe_pass();                                  // the images this pass did not probe are read again when back
pub fn end_mount_pass();                                  // the mounts this pass did not try forget their failures
pub fn ensure(image: &Path, game: &str, may_attach: &dyn Fn() -> bool) -> io::Result<Option<PathBuf>>; // the game folder in our mount (reused, or attached and mounted); Ok(None) = not now
pub fn release(mp: &Path) -> io::Result<()>;              // unmount (never forced), detach the unit the rules allow, forget the record
pub fn release_tree(mp: &Path, table: &[(String, String, u64)]) -> io::Result<()>; // the titles on it first, then release; mp must be ours
pub fn mounts() -> Vec<(PathBuf, PathBuf)>;               // our mounts by their records: (mount point, image)
pub fn release_unused(keep: &HashSet<String>, running: &[String]); // after the scan: every mount of ours not kept and not under a running title

// receive.rs (v4: the pure rules are maxpack_logic::receive)
pub enum RecvKind { P5z, Exfat, Ffpkg, Ffpfs, Ffpfsc } // kind_of(name): by the extension, any ASCII case; min_size(kind): 96, or 1 MiB for an image
pub fn parse_finish(body: &[u8], kind: RecvKind) -> Result<Option<String>, Refusal>;  // the finish body's sha256; Refusal::BadSha256 (400 bad_sha256)
pub fn sha_verdict(name: &str, size: u64, expected: &str, found: &str) -> Result<VerifyProgress, (VerifyProgress, String)>;
pub fn exfat_arrival(name: &str, size: u64, f: &ExfatFound) -> Arrival;   // HashAgain | ReadGame | ChecksOut | Failed {verify, error, failed_check, from_zero, unread, log} | Stopped
// verify.rs (maxpack_logic::verify and src/verify.rs)
pub enum Check { Sha256, Quick, Full }                   // what a verify runs; Check::name() is /api/state verify.phase
pub enum What { NotFound, Other, P5z, Exfat { sent_sha: bool, sums: bool } }
pub fn gate(f: &Facts, kind: Kind) -> Result<Check, Refusal>;   // Refusal::NotVerifiable (409 not_verifiable)
pub struct Record { /* kind, size, mtime, at, ok, counts, bad, */ pub sha256: Option<String> }   // serde default, skipped when None
pub fn sha_record(sent: &str, ok: bool, name: &str, size: u64, mtime: i64, at: u64) -> Record;   // kind SHA_KIND = "exfat_sha256"
pub fn sent_sha<'a>(s: &'a Store, path: &str, size: u64, mtime: i64) -> Option<&'a str>;       // while the file is the one it was sent as
// src/verify.rs: engine_sha256(path, size, progress, cancel, ctx) -> Result<Hashed, String> (ps5/verify.c maxpack_sha256_file); sha_how() -> &'static str
// src/image.rs: read_game(image: &Path) -> Result<String /* title id */, NoGame>   // read now, never memoized: the receive's check of an image (of an .ffpfsc, also what its container holds)
//   Probe gains `sums: bool` (the image root has exactly maxpack.sums: images::has_sums)
// ps5/verify.c shims: maxpack_verify_quick_<exfat|ffpkg|ffpfs|ffpfsc>, maxpack_verify_full_<exfat|ffpkg|ffpfs|ffpfsc>, maxpack_sha256_file, maxpack_sha256_accel (the .p5z ones are unchanged)

// cache.rs
pub const CACHES: &str = "/data/maxpack/caches";
pub const AMPR_DIR: &str = "/data/maxpack/ampr";
pub fn dir(tid: &str) -> std::path::PathBuf;
pub fn peek_pkg(pkg: &std::path::Path) -> std::io::Result<(String, String, String)>; // title_id, name, version (via scan::parse_param)
pub fn pkg_file(pkg: &std::path::Path, name: &str) -> std::io::Result<Vec<u8>>; // one file, e.g. "sce_sys/icon0.png"
pub enum Fresh { Fresh, Missing, Stale(String), Fakelib(String), Moved(std::path::PathBuf /* old source */) }
pub fn relink(src: &Source, s: &Settings, from: &std::path::Path) -> std::io::Result<()>; // Moved: no rebuild
pub fn pkg_id(pkg: &std::path::Path) -> std::io::Result<String>;   // sampled identity, see Cache
pub fn refresh_fakelib(src: &Source, s: &Settings, rebuilding: impl FnOnce()) -> std::io::Result<()>; // Fakelib: fakelib/ only (rebuilding: it turned into a rebuild)
pub fn overlay_off(src: &Source, s: &Settings) -> bool;                 // listed in overlay_off and a plain folder: empty fakelib/
pub fn fakelib_mode(src: &Source, s: &Settings) -> maxpack_logic::fakelib::Mode; // effective: recommended::effective
pub fn playgo_off(src: &Source, s: &Settings) -> bool;                  // effective: recommended::effective
pub fn check(src: &Source, s: &Settings) -> Fresh;
pub struct NoSpace { pub missing: u64 /* margin included */ }       // a .p5z build stopped at its space check (inside an io::Error)
pub fn missing_bytes(e: &std::io::Error) -> Option<u64>;           // Some(missing) when e is a NoSpace
pub struct TryAgain(String);                                        // a .p5z build or refresh stopped at the engine's open, tried again next pass (inside an io::Error)
pub fn try_again(e: &std::io::Error) -> bool;                      // e is a TryAgain
pub struct OldNg(String);                                           // a grown .p5z's build stopped: the ampr dir's ampr-emu-ng does not play it (inside an io::Error)
pub fn old_ng(e: &std::io::Error) -> bool;                         // e is an OldNg
pub fn ampr_state(src: &Source, s: &Settings) -> serde_json::Value; // {name: [size, mtime]} of the ampr dir's files fakelib/ gets, or null (main::inputs_key too)
pub use maxpack_logic::cache::{DONE, PKG_MOUNT_DIR, P5Z_MOUNT_DIR}; // the cache dir's names are maxpack_logic::cache's
pub fn mount_source(tid: &str) -> Option<(&'static str, String)>;  // pkg or .p5z: (folder below /app0: "kraken" | "p5z", the file)
pub fn build(src: &Source, s: &Settings) -> std::io::Result<()>;   // always rebuilds
pub fn app0(src: &Source) -> std::path::PathBuf;                    // pkg, .p5z: dir(tid); folder: src.path
pub fn sce_sys(src: &Source) -> std::path::PathBuf;                 // where sce_sys lives for this source
pub fn built_at(tid: &str) -> Option<u64>;                          // .done mtime, unix secs
pub fn size(tid: &str) -> u64;                                      // bytes, recursive
pub fn du(path: &std::path::Path) -> u64;                           // file bytes, recursive; no symlink traversal
pub fn total_size() -> u64;
pub fn purge(keep: &[String]) -> std::io::Result<()>;               // delete caches/<TID> not in keep; empty the kept ones
pub fn fix_access(src: &Source);                                    // add missing read/exec bits, see Cache "Access"

// register.rs
pub fn register(title_id: &str, app0: &std::path::Path, sce_sys: &std::path::Path, backport: Option<&std::path::Path>) -> std::io::Result<()>;
pub fn register_tile(port: u16);
pub fn tile_staged() -> bool;                             // FW 12+: the tile waits for the pass's install_all
pub fn is_registered(title_id: &str) -> bool;
pub fn registered(tids: &[&str]) -> Vec<bool>;            // is_registered for many, in tids order; app.db read again only when its (len, mtime) or tids change (all false when unreadable)
pub fn set_snd0info(title_id: &str);                      // app.db snd0info -> /user/appmeta/<TID>/snd0.at9; logs, never fails
pub fn spawn_snd0info(title_id: &str, delay_ms: u64);    // set_snd0info on its own thread after delay_ms
pub fn mount(title_id: &str, app0: &std::path::Path, backport: Option<&std::path::Path>) -> std::io::Result<()>;
pub fn remount(title_id: &str, app0: &std::path::Path, backport: Option<&std::path::Path>) -> std::io::Result<()>; // moved folder: whole stack
pub fn unmount_title(tid: &str) -> std::io::Result<()>;   // every layer at /system_ex/app/<TID>, never MNT_FORCE
pub fn uninstall(tid: &str) -> std::io::Result<()>;       // sceAppInstUtilAppUnInstall
pub fn forget(tid: &str);                                 // after an auto-remove: drop the staged sce_sys/param.json so is_registered is false
pub fn installed_copy(title_id: &str) -> Option<std::path::PathBuf>; // the path that shows the title id installed on the console
pub fn look(p: &str) -> maxpack_logic::sony::Look;        // lstat for maxpack_logic::sony: only ENOENT/ENOTDIR is absent
pub fn release_ours(title_id: &str) -> std::io::Result<()>;  // installed copy: this run's mounts at /system_ex/app/<TID> (and a cache nullfs) only
pub fn unstage(title_id: &str);                           // installed copy: this run's staged sce_sys and icon0.png out of /user/app/<TID>, if unchanged
pub fn is_ours(title_id: &str) -> Result<(), std::path::PathBuf>; // Err(path) = an installed copy, or no staged param.json: never auto-remove

// main.rs (shared version compare, used by cache.rs for ampr-emu-ng identities)
pub(crate) fn parse_version(v: &str) -> Option<(u32, u32, u32, u32)>; // "X.Y.Z" or "X.Y.Z-maxpack.N", leading "v" allowed: (X, Y, Z, N), N = 0 without the suffix
pub(crate) fn newer(a: Option<&str>, b: Option<&str>) -> bool;   // a strictly newer than b; an unknown version is older than any
pub(crate) fn ampr_version_of(path: &std::path::Path) -> Option<String>; // a libSceAmpr.sprx (ampr dir's or a fakelib copy): bundled VERSION or ampr.bundled's; None = unknown
pub(crate) fn ampr_mark() -> Option<String>;                     // ampr.bundled's text (inputs_key)

// installer.rs (the MaxPack engine through ps5/installer.c and mp_api_call; Answer = {status, ctype, body})
pub fn start(state: Arc<State>, runtime: &'static [u8], runtime_version: &'static str); // own thread; 503 until up
pub fn call(method: &str, path: &str, host: &str, ctype: &str, body: &[u8], loopback: bool) -> Answer; // one at a time
pub fn stop();                                            // before exit: pause, wait for the queue (3 s at most)

// launch.rs (titles: overlay these; running: title ids with a live session, kept by the watcher)
pub fn watch(titles: Arc<Mutex<HashSet<String>>>, running: Arc<Mutex<HashSet<String>>>);

// crash.rs (the pure part, file format and matching, is maxpack_logic::crash)
pub fn load() -> HashMap<String, maxpack_logic::crash::Crash>;           // crashes.json
pub fn check(tid: &str, pid: libc::pid_t, status: &str, when: &str) -> bool; // dump found: logged and recorded

// sys.rs (the page's Play and the report's firmware)
pub fn launch_app(title_id: &str) -> Result<(), String>; // sceLncUtilLaunchApp, then sceSystemServiceLaunchApp
pub fn firmware() -> Option<String>;                     // "13.60" from the SDK's kernel_get_fw_version

// net.rs (blocking GET over sceHttp/sceSsl, 4 pinned root CAs; Err on non-200, sce error or > max bytes)
pub fn https_get(url: &str, max: usize) -> std::io::Result<Vec<u8>>;
pub fn status_of(e: &std::io::Error) -> Option<u16>;    // the HTTP status of a non-200 answer
pub fn too_large(e: &std::io::Error) -> bool;          // a body over max: never tried again
```

## Recommended settings (`src/recommended.rs`, `maxpack_logic::recommended`)
A list of per-game settings that a game needs to start: its Fakelib mode, its PlayGo stub, and a notice. Out of
scope: every other setting (`overlay_off`, backports, scans). The console never sends anything about its games.

- **Files.** `data/recommended.json` in the repository, bundled in the ELF (`include_bytes!`; its parse is a test,
  `bundled_list_parses`), and the last downloaded copy, `/data/maxpack/recommended.json`. At start `recommended::init`
  takes the cached copy when it parses and its `version` is higher than the bundled one's, else the bundled list:
  `recommended: v<version> (<n> titles, bundled|downloaded)`. Before that line, `recommended: cached copy ignored:
  <reason>` when the copy cannot be read or does not parse (the file stays), or `recommended: removed
  /data/maxpack/recommended.json: v<x> is not newer than the bundled v<y>` when it parses but is not newer (a
  MaxPack update bundles a newer list): that file is of no use any more and is deleted, so the line comes once
  (when the delete fails: `recommended: cached copy ignored: v<x> is not newer than the bundled v<y> (remove:
  <error>)`, and the file stays).
- **Format.** `{"format": 1, "version": <positive integer, higher for each change>, "titles": {"<key>": {entry}}}`.
  An entry may have `fakelib` (`full`, `emulators` or `off`), `playgo` (`false`: no bundled PlayGo stub, as
  `playgo_off`), `notice` (`long_first_boot`), and `fw_min` / `fw_max` (`"NN.NN"`, inclusive bounds on the console's
  firmware, compared as its BCD version; on a console whose firmware cannot be read an entry with a bound never applies).
- **Key.** The list names no game: a title is keyed by the lowercase hex of the first 16 bytes of the SHA-256 of
  `maxpack-recommended-v1:` and its title id (`key("PPSA01234")` is `17c2e30975e7e93c42a3ccaa639d8e5b`).
  `node tools/recommended_key.js <TITLE_ID>` prints it. It does not hide a title from someone who tries the few
  possible ids; it keeps the file from being read at a glance.
- **Limits and checks.** At most 262144 bytes and 4096 titles. A wrong structure refuses the whole file: not JSON
  (or nested past serde_json's depth limit), over a limit, `format` other than 1, `version` not a positive integer,
  no `titles` object, a key that is not 32 lowercase hex digits, an entry that is not an object, a known field of
  the wrong JSON type, a malformed `fw_min` / `fw_max`. An unknown value of a known field (a newer Fakelib mode or
  notice) or an unknown field is ignored for that entry, so a newer list stays readable by an older MaxPack.
- **Precedence** (`maxpack_logic::recommended::effective`, asked by `cache::fakelib_mode`, `cache::playgo_off`,
  `main::inputs_key`, `/api/state` and the report). A title in any of `manual_settings`, `fakelib_emulators`,
  `fakelib_off` or `playgo_off` is the user's: its mode and stub come from those lists (`settings_source` "user").
  Otherwise an entry with `fakelib` or `playgo` gives them (a missing one is Full / with the stub; "recommended";
  `fakelib_recommended` / `playgo_recommended` say which of the two the entry itself sets, and only those get the
  sheet's tag and the report's `(recommended)`).
  Otherwise Full with the stub ("default"). The notice is the entry's in every case. A hand change on the sheet adds
  the title to `manual_settings`; when its settings were the list's, the list's values are written into the lists
  first, so the one the user did not touch stays as shown (`hand_choice`). `POST /api/recommended/<TID>` takes it
  out of all four lists. Values copied so stay the user's even if a later list drops the game's entry: the sheet's
  way back needs an entry (`recommended` not null, Library page), so they are then changed on the sheet like any
  other choice of the user's.
- **Refresh** (`recommended::spawn_refresh`, once per start). Skipped with `recommended: refresh off` without
  `recommended_update`. Skipped with `recommended: refresh skipped until the next start: the secure connection check
  has not passed` when the self-test has not passed by the time MaxPack starts (`tls::passed`, asked once): a check
  that passes later in the same run does not start it; the next start does. Otherwise
  `GET https://raw.githubusercontent.com/DeLFuS77/maxpack-ps5/main/data/recommended.json` (a redirect is followed,
  as for every request of `net.rs`, which turns on sceHttp's auto-redirect, and whatever answers is parsed as
  strictly; 262144 bytes at most;
  tried again as the self-update's look, `maxpack_logic::update::look_failed`, after no answer or a server error;
  a body over that size is not tried again, `net::too_large`),
  checked with `parse`, and only when its `version` is higher than the list in use: saved to
  `/data/maxpack/recommended.json` (tmp + rename), put in use, `recommended: downloaded v<version> (<n> titles)`, and
  the scan loop woken, which recomposes the `fakelib/` of every game whose effective mode or stub changed (Cache).
  Else `recommended: kept v<version> (download is not newer)`, `recommended: download refused: <reason>` or
  `recommended: download failed: <error>` (`... download refused: GET <url>: body over 262144 bytes` for one too
  large); the list in use stays.
- **Notice at launch** (`recommended::on_launch`, from the launch watcher: every new sandbox of one of our titles,
  and an exec the sandbox watch missed). With `notify`, the notice as a notification in the console's language
  (`i18n::notice_long_first_boot`), sent from its own thread; logged `<TID>: notice long_first_boot`, or
  `... not shown (notify off)`. The page shows it in the game's sheet too.

## Web API (`src/web.rs`, port 8095, served to `src/ui.html`)
Rest mode can close the listening socket: on an accept error the server binds port 8095 again every second.
If a newer copy took the port meanwhile, this copy quits (not while a game runs).

Every request passes `maxpack_logic::http::check` before its route, or gets 403 (`/api/inst/*`: the engine's
JSON `{ok:false, code:"forbidden", detail}`; the rest: plain text in Spanish and English; logged at most once a
minute):
- Host must be an IPv4 literal, a bracketed IPv6 literal or `localhost`, with an optional port (the engine's
  `host_ok`, a little stricter). A DNS name never passes, so a page that rebinds its name to the console (DNS
  rebinding) reads and changes nothing, and the page opened by a name gets 403 on everything.
- Every method other than GET and HEAD (the page's state changes are POSTs) must come from the page itself:
  `Sec-Fetch-Site: cross-site` is refused, and an `Origin`, when sent, must be `http://` (or `https://`) plus
  this very Host (`null` is refused). No Origin passes: browsers send one on every cross-origin POST, so only
  something that is not another site's page (curl, `web::take_port`'s loopback quit) sends none. Chosen over
  requiring `application/json` on every POST: the page's text bodies (`delete`, `eject`, `playgo`, `fakelib`, `quit`), the
  loopback quit of a newer copy and older copies' quit requests keep working unchanged.
- `GET /` ui.html (`__VERSION__` filled in); `GET /app-icon.png` the app icon (`ps5/icon0.png`);
  `GET /maxpack.appcache` the AppCache manifest (version + page hash). These three are `no-cache`,
  the rest `no-store`.
- `GET /api/state`:
  `{version, update:{version, size, tls_passed}|null (a newer release found at start, see Self-update), tls_check:{passed?, at?, version?, running} (the secure-connection self-test), busy, paused, resting (rest mode, until 10 s after the wake: see Rest mode), waiting:"kstuff"|"other:<process>"|null, running:[TID], images:[{path, kind:"ffpkg"|"exfat"|"ffpfs"|"ffpfsc", title_id?, code?, detail?}] (images found where a source could be that are not games: each image MaxPack does not play, and each one still being copied; `title_id` from the image's own param.json when it was read, else from a `[TITLE_ID]` in the file name, absent otherwise; `code` only on an image MaxPack does not play: `not_exfat`, `not_ufs2`, `not_pfs`, `not_pfsc`, `unreadable`, `no_game`, `bad_param` or `mount_failed`, with `detail`, the English reason; an image still being copied has neither), games:[{title_id, title_name, version, path, kind:"pkg"|"folder"|"p5z"|"exfat"|"ffpkg"|"ffpfs"|"ffpfsc" (an image game's is its extension), packing:"plain"|"zstd"|"lz4"|null (the game folder's, for an image),
  image (the image file that holds the game, else null; `path` is then its game folder in `/mnt/maxpack/<name>`, or the image file itself for a held or duplicate image, which is never mounted here), held_by (`"ShadowMount+"`|`"Kraken Mount"` when that tool has the image mounted, with status "error" and error_code `image_held`; else null),
  drive, size (an image game's: the image's bytes), status:"pending"|"checking"|"building"|"ready"|"error"|"duplicate", error, installed_copy (the path that
  shows this title id installed on the console, with status "error": MaxPack leaves it alone; else null), error_code ("image_held" for an image another tool has mounted, "no_space" for a .p5z that does not fit, "old_ng" for a .p5z that grew and an ampr-emu-ng that does not play it (Cache), with status "error"; else null), missing_bytes (bytes short, margin included, with `no_space`; else null), cache_size, cache_built, backport,
  playgo: bool|null (the memoized "eboot imports PlayGo", null when unknown or `add_emulators` is off), playgo_off: bool (false while `add_emulators` is off),
  hidden: bool (in the `hidden` setting: the page lists it only with "show hidden" on),
  crash: {at, process, status}|null (the last crash, from crashes.json, see Crash report),
  rebuild_queued: bool (a rebuild asked for, not started yet: the title is in `forced`; the page keeps Rebuild disabled through it and while the game is pending, checking or building),
  registered: bool (`register::registered`: the staged `param.json` files and the title id in app.db; app.db is read and scanned again only when its length or mtime, or the titles asked, changed: `maxpack_logic::presence::DbMemo`),
  mounted: bool (`/system_ex/app/<TID>` is a mount point, one mount table per request), source_present: bool (the source path exists),
  overlay_off: bool (listed in `overlay_off` and a plain folder game, as `cache::overlay_off`),
  overlay_off_listed: bool (listed in `overlay_off`, whatever this copy is: true with `overlay_off` false is a stale entry),
  fakelib_mode: "full"|"emulators"|"off" (the title's effective fakelib mode, `recommended::effective`; `playgo_off` is the effective one too),
  settings_source: "default"|"user"|"recommended" (where the two come from), recommended: {fakelib: mode|null,
  playgo_off: bool|null}|null (what the list says of the two for this title on this firmware; null when it says nothing
  of them), notice: "long_first_boot"|null (the list's notice for the title)}],
  add_emulators: bool (Settings > "Add the bundled emulators": off, no PlayGo stub is added, so the sheet's reset line never names it),
  unplayable:[{path, code:"damaged"|"too_many_volumes"|"newer", detail}] (the `.p5z` files of the last scan that cannot be played: `detail` is the engine's reason, the volume count, or the index version of one made by a newer MaxPack for the PC; the page lists them under ".p5z files that cannot be played", never as games, and a `newer` one as made by a newer MaxPack for the PC, never as damaged),
  drives:[{mount, label, kind, total, free, ejectable}], cache:{path, size, free, low_space, ampr_present}, log:[last 100 lines of the last 64 KiB]}`
- `GET /api/settings` -> settings JSON; `POST /api/settings` (JSON body) -> save, apply, rescan; a body
  without `playgo_off`, `hidden`, `overlay_off`, `fakelib_emulators`, `fakelib_off`, `manual_settings` or `exclude` keeps that current list
  from the file (the settings form sends `exclude` only); then a title in both fakelib lists is kept in `fakelib_off`
  only (`fakelib::exclusive`, logged); 409 when `overlay_off` names a library game that needs the overlay (a pkg, a `.p5z` or a
  packed folder, `maxpack_logic::overlay::needed`, the reason as text). A `scanpath` entry that
  may never be a root (`maxpack_logic::roots::never_root`) is 400 JSON `{code:"forbidden_root", path, detail}`
  and nothing is saved; the page says it in its language.
- `POST /api/playgo/<TID>`, body exactly `on` or `off` -> removes the title from / adds it to `playgo_off`,
  and adds it to `manual_settings` (`maxpack_logic::recommended::hand_choice`: when its settings were the recommended
  ones, their Fakelib mode is written into the lists first, so it stays as shown),
  saves, applies, rescans, logs `<TID>: PlayGo stub on|off`, 204; 404 for an invalid or absent library
  title, 400 for any other body.
- `POST /api/hidden/<TID>`, body exactly `on` or `off` -> adds the title to / removes it from `hidden`
  (`maxpack_logic::titles::set_listed`: never twice, the others keep their order), saves, logs `<TID>: hidden in
  the library|shown in the library`, 204; no rescan (nothing but the page changes). 404 for an invalid title id or,
  with `on`, one not in the library (`off` also takes a title that is not there now, so a stale entry can go); 400
  for any other body. A `POST /api/settings` without `hidden` keeps the list, as for `playgo_off`.
- `POST /api/overlay/<TID>`, body exactly `on` or `off` -> removes the title from / adds it to `overlay_off`
  (`set_listed`), saves, applies, rescans (a fakelib refresh), logs `<TID>: overlay on|off`, 204; 404 for an invalid
  or absent library title, 400 for any other body, 409 for `off` on a game that needs the overlay (logged
  `<TID>: overlay off refused: <path> (<reason>)`).
- `POST /api/fakelib/<TID>`, body exactly `full`, `emulators` or `off` (`maxpack_logic::fakelib::body`) -> puts the
  title in `fakelib_emulators` or `fakelib_off` and out of the other, or out of both for `full`
  (`fakelib::set_mode`), and adds it to `manual_settings` (`hand_choice`, as for PlayGo: a recommended PlayGo setting
  stays as shown), saves, applies, rescans (a fakelib refresh before the next launch; while a game runs the
  pass waits for its exit, as for PlayGo), logs `<TID>: fakelib mode <mode>`, 204; 404 for an invalid or absent
  library title, 400 for any other body.
- `POST /api/recommended/<TID>`, body exactly `reset` -> "Back to the recommended setting": takes the title out of
  `manual_settings`, `fakelib_emulators`, `fakelib_off` and `playgo_off` (`maxpack_logic::recommended::reset`), saves,
  applies, rescans (a fakelib refresh when that changes its mode or stub), logs `<TID>: back to the recommended
  settings (fakelib mode <mode>, PlayGo stub on|off, <source>)`, 204; 404 for an invalid or absent library title,
  400 for any other body.
- `POST /api/launch/<TID>` -> starts the title for the foreground user as its home-screen tile does
  (`sys::launch_app`: `sceLncUtilLaunchApp` through its NID in libSceSystemService, taken when it returns >= 0 or
  0x80940005; else `sceSystemServiceLaunchApp`), 204 once a launch is taken; the launch watcher then sees the game
  as for any launch. Refused by `maxpack_logic::play::gate`, in this order: 404 for an invalid or absent library
  title, 409 `a game is running`, 409 while MaxPack does not mount (another mounter or no kstuff: what the home screen
  would start is not MaxPack's), 409 `the game is not ready` (any status but `ready`); 502 + error text when both
  calls fail. Logged `<TID>: launch from the web UI` and each call's return code. Like every POST it passes the
  Origin and Host checks above: another site's page cannot start a game.
- `GET /api/report/<TID>` -> plain text for an issue (`maxpack_logic::report::text`): MaxPack's version, the
  firmware (`sys::firmware`, else "unknown: please fill in"), who mounts (`waiting`), the game (name, title id,
  version, source path, kind, drive, status and error, hidden, and "MaxPack overlay: off" for an `overlay_off` game), the backport,
  the fakelib mode when not `full` (`Fakelib mode: emulators only (...)`, `Fakelib mode: off (only ampr-emu-ng)` or
  `(empty: nothing at launch)` for a plain folder), ampr-emu-ng (`/api/ampr` kind and
  version), the PlayGo stub (on, off, or not added), the last crash, a ready row for `docs/compatibility.md`
  (`compat_row`, in the list's column order: Original → `.p5z`, Format (`kind_text`), Volumes, Drive (`drive_text`:
  `/data` internal SSD, `/mnt/ext1` M.2 SSD, `/mnt/usbN` and `/mnt/ext0` "USB SSD or HDD?"), Firmware, Loader/mounter
  (`MaxPack <version>`), Fakelib mode (Full, Emulators only, Off, or none for an `overlay_off` game), Result, Date, Notes;
  no game name, title id or game version, since the list names no game; the sizes, a `.p5z`'s volumes, the result and
  the date are left as `?`, the date because the console's clock is often wrong; a `|` escaped and a control character
  a space), and the last 40 lines of the log tail (64 KiB) that contain the title id; 404 for an invalid or absent library
  title. The game sheet's "Copy report" copies it.
- `GET /api/ampr` -> `{kind: "bundled"|"downloaded"|"hand"|"missing"|"error", version, updating}` of
  `ampr/libSceAmpr.sprx`; `POST /api/ampr/update` -> forced update (Flow, Auto-update), answered when done:
  200 + result text, else `{code, detail}` (`maxpack_logic::ampr::Fail`): 409 `tls_unchecked` until the
  secure-connection self-test has passed (the self-update's code and page text), 409 `update_running`, 502
  `download`, `release` or `checksum` (`SHA256SUMS` missing, malformed or not matching: nothing installed;
  the page's `amprFail_checksum`), 409 `older` (the latest release is older than the bundled ampr-emu-ng or the
  one in use: nothing installed; `amprFail_older`), 500 `install`. The page shows its own text for `tls_unchecked`,
  `update_running`, `download`, `checksum` and `older`, the detail for the rest.
- `POST /api/rescan`, `POST /api/rebuild/<TID>`, `POST /api/rebuild-all`, `POST /api/purge` -> 204.
- `GET /api/sizes/<TID>` -> `{game: u64, dlc: u64, save: u64|null, cache: u64}` in bytes,
  measured on request; 404 for an invalid or absent library title. Game is the pkg file or folder,
  DLC is summed across `/user/addcont` and both extended drives' `user/addcont` and `ps5/user/addcont`,
  save is summed across eight-hex-digit `/user/home/<id>/<family>/<TID>` directories, where family
  is `savedata_prospero` for a `PPSA` title id and `savedata` otherwise.
  Missing directories count as zero; unreadable `/user/home` gives `save: null`.
- `POST /api/delete/<TID>`, body: the source path the UI showed (the game's `path`; an image game's, the image file: the server compares it with `Source::origin()`) -> 204 on success,
  404 for an invalid or absent library title, 409 while the scan loop is in a pass (it holds
  `State::work` for scan, purge, build and register; delete only try-locks it), when the body is not
  the current library source, while a game runs, while MaxPack does not mount (another mounter runs,
  or no kstuff: what is at `/system_ex/app/<TID>` may be that mounter's), this title builds, the source path is unsafe,
  its title mount cannot be unmounted, an image game's mount is busy (the file stays), or its image is mounted by another tool (the scan found it held, or the mount table shows it now: `<tool> has this image mounted; MaxPack does not touch another tool's mounts: restart the console, then delete it`, before anything is released or removed); 500 on source or cache deletion failure, or when an image game's mount table cannot be read. It validates the
  source is inside a scan root with no symlink from the root down (links above the root are not checked), and is a .pkg or .p5z file or game
  directory (an image game: the image file), then unmounts `/system_ex/app/<TID>` without force and deletes the source (an image game: after releasing the image's mount and, for an `.ffpfsc`, then its container, `image::release_image`). If that
  fails, the cache and tile stay and the next pass remounts the title (a folder partly removed stays so).
  Then it uninstalls the home-screen entry (failure logged), removes the title from the launch set
  and its game row, wakes the scan loop, deletes the cache, and logs and optionally notifies.
- `POST /api/eject`, body: the drive's mount path (`/mnt/usb0`) -> 204 once the path is no longer a
  mount point; 400 when not ejectable, 404 when not mounted, 409 while the scan loop is in a pass
  (try-lock of `State::work`, held to the end so no pass builds, registers or remounts meanwhile),
  while a game runs, while MaxPack does not mount (as delete), when another partition of the same disk (`/dev/daN` followed by the end, `p` or
  `s`) is mounted, when a title mount from the drive cannot be unmounted (error text), or when the
  drive changed (`km_usb_eject` ENOENT/ESTALE); 502 with errno and native status in hex when the
  request fails, or when the mount is still there after 5 s (polled every 100 ms). Before the request it
  unmounts, without force, every `/system_ex/app/<TID>` whose source (minus `<above>:`) is the drive
  or under it, then releases our image mounts of images on the drive (`image::release_tree`; a busy one refuses, 409 `<file name>: <error>`); other mounts are left to the system (as SMP). Before any of that, a drive holding an image the last scan listed (a game, a duplicate or a listed one) that another tool has mounted answers 409 `<file name> is mounted by <tool>; MaxPack does not release another tool's mounts: restart the console, then eject the drive`. Then it wakes the scan loop: the next
  pass forgets the gone drive's games, or after a failure remounts the titles. Every outcome is
  logged as `eject <path>: ...`.
- `GET /icon/<TID>` icon0.png, `GET /pic/<TID>` pic0.png (or pic1.png): from the source's sce_sys, fallback
  `/user/appmeta/<TID>/`, then (pkg) from the .pkg itself via `cache::pkg_file`; 404 when none. Keyed by title id; the UI must re-request when the title id appears.
- `GET /file/data/...` only with `debug=1`. `POST /api/quit`: loopback with an empty body (a newer copy
  taking over) or body `shutdown` from any host (the UI's Shut down, toast "MaxPack stopped"); 409 while a game runs.
  A newer copy's quit is also 409 while a scan pass runs (try-lock of `State::work`, then held until the exit so no
  pass starts): quitting mid-build would leave a cache without `.built`, which the next start empties.
  `web::take_port` asks again on each of its 20 tries (5 s) and reads each answer: when the last one was that 409
  (`maxpack_logic::http::QUIT_BUILDING`) the new copy's toast says MaxPack is finishing a build and to try again in a
  moment (`i18n::finishing_build`), otherwise "port 8095 busy" (`i18n::port_busy`).
  Before exiting, the installer is stopped in order (`installer::stop`); the same when another copy took the port.
- `POST /api/self_update`, body `{"version":"<tag>"}` -> see Self-update: 200 `{}` once the checked ELF went to
  elfldr, else `{code, detail}` (`maxpack_logic::update::Fail`): 400 `not_offered`, 409 `game_running`,
  `update_running`, `scan_running` or `install_running`, 503 `no_elfldr`, 502 `download`, `signature`, `checksum` or
  `send` (the checked ELF is saved then: the tile starts it); 400 text for a body without a string `version`. Behind
  the same Host and Origin checks as every POST. 409 `tls_unchecked` until the secure-connection self-test has passed
  on this console (Self-update, below).
- `POST /api/self_update/check` -> one look at the latest release now, one try: 200 `{result:"newer"|"latest"|"none"|
  "offline", tag?, update}` (`update` as in `/api/state`; `none`: no published release, or the latest is not offered).
- `POST /api/self_update/back` -> the version kept before the last update goes back in place and to elfldr: 200 `{}`,
  else `{code, detail}`: 404 `no_previous`, 409 `game_running`, `update_running`, `scan_running` or `install_running`,
  503 `no_elfldr`, 502 `send`.
- `PUT /api/self_update/file?sums=<n>&sig=<m>`, body `SHA256SUMS`, `SHA256SUMS.minisig` and `maxpack.elf` one after
  the other (`maxpack_logic::update::split_push`, at most `PUSH_MAX`): an update pushed to a console with no internet,
  by the PC or from files the page picked. Checked as a download is (`update::check_pushed`), then saved and sent: 200
  `{version}`, else `{code, detail}`: 502 `signature` or `checksum`, 409 `not_newer` and the waits of `/back`; 411
  without a Content-Length, 413 over `PUSH_MAX`, 400 text for a body its lengths do not split. No secure-connection
  check: nothing is downloaded.
- `POST /api/selftest/tls` -> the secure-connection self-test (`src/tls.rs`, `maxpack_logic::tls`), answered when it
  ends (up to about a minute): 200 `{verdict:"passed"|"broken"|"inconclusive", passed, verify_option:"set"|"0x...",
  probes:[{url, expect:"refused"|"connects", check:"ok"|"accepted"|"unproven", status?, code?, ssl_detail?, error?}]}`;
  409 text while another run is under way. Behind the same Host and Origin checks as every POST.
- `POST /api/verify/<TID>`, body exactly `quick` or `full` -> 204 and the verify runs (Verify on the console, below); else
  `{code, detail}` (`maxpack_logic::verify::Refusal`): 400 `bad_request`, 404 `not_found` (not a library title), 409
  `not_p5z` (any other kind than a `.p5z` or an image; its detail is `only a .p5z or an image (.exfat, .ffpkg, .ffpfs, .ffpfsc) is verified on the console`), `not_verifiable` (an image with neither a SHA-256 sent from
  the PC nor `maxpack.sums`, before any job starts), `install_running`, `verify_running`, `receive_running` or `game_running`.
  `POST /api/verify/cancel` -> 204,
  409 when none runs. `/api/state` `verify`: `{state:"running"|"done"|"failed"|"cancelled", cancelling, title_id, path
  (the image file for an image), kind, phase:"quick"|"full"|"sha256", done, total, mbps, elapsed_ms, error}` of this
  run, or null; each `.p5z` or image game has `verified`:
  `{kind, at, ok, files_ok, files_bad, bad:[{what, name}]}` (`kind` is `"exfat_sha256"` for a whole-file check) while its
  file is the one verified, else null.
- `/api/receive/*`: the PC's routes (Receive from the PC, below), each behind the switch, the pairing code and its lockout,
  answered in JSON (`{error, detail}` on a refusal; the Host and Origin checks above answer 403 `{error:"forbidden"}`).
  Receive v4 (1.2.0): `start` takes `*.p5z`, `*.exfat`, `*.ffpkg`, `*.ffpfs` and `*.ffpfsc` names (the last two from 1.4.0) (400 `bad_size` under 96 bytes for a `.p5z`, under 1048576
  for an image); `finish` takes the body `{"sha256":"<64 lowercase hex>"}`, required for an image (else 400
  `bad_sha256`) and optional for a `.p5z`. A failed image has `status` `failed` with `verify` = `{bytes, total, nbad:1,
  bad:[{path:<name>, why:"sha256", expected, found}]}` and `error` "the whole file's SHA-256 is not the one the PC sent
  (expected ..., found ...)", or, for an image that is no game, `nbad` 0 and `error` "it is not a game image MaxPack can
  play: <why>". `/api/state` `receive` gains `failed_check` (`"sha256"`, `"image"` or null).
  `POST /api/pairing`, body exactly `on` or `off` -> 204 (`on` only from loopback, else 403 `{code:"console_only"}`;
  409 text for `off` while a receive is under way); `POST /api/pairing/new` -> 204 (only from loopback, as `on`);
  `POST /api/pairing/stop` -> the receive under way paused, its file kept; `POST /api/pairing/cancel` -> the receive of
  this run (paused or failed too) cancelled as the PC's cancel does; `POST /api/pairing/left`, body a path of
  `receive_left` -> 204 once deleted, 404 otherwise. `/api/state` `receive`: `{seq, state:"receiving"|"verifying"|
  "done"|"failed"|"cancelled"|"paused", reason (when paused: "idle"|"write_error"|"stopped"), name, drive, path, dest,
  size, have, from, mbps, cancelling, verify:{bytes, total,
  nbad, bad:[{what, name, why}]}|null, error, elapsed_ms}` of this run (never its token), or null; `receive_left`:
  `[{path, name, size}]`; `pairing`: `{on, code, here}`, `code` only for a request from loopback (the console's own
  browser), else null.
- `/api/inst/<x>`: the installer's own API as `/api/<x>` (`maxpack_logic::inst::installer_path`): GET `state`,
  `icon?p5z=`; POST `scan`, `probe`, `install`, `pause`, `verify`, `uninstall`, `discard` (JSON bodies, see the
  engine's `src/web/mp_api.h`); anything else 404. Method, Host, Content-Type and body go as sent, `loopback`
  from the TCP peer; the engine checks Host (an IP or localhost) and, on POST, `application/json`, and its
  answer goes back as it is (an application error is 200 `{ok:false, code, detail}`). 503
  `{ok:false, code:"starting"|"no_installer", detail}` until it is up or when it could not start.
  As the mounter, around it (`maxpack_logic::inst`): while a game runs (`State::paused`), an `uninstall`, and an
  `install` whose `replace` is not empty, are 409 `{ok:false, code:"game_running"}` (the engine deletes folders
  with no such check). An `uninstall` the installer accepts is followed through its `/api/state` every 500 ms
  (`UninstallWatch`, up to 1 h); once the game is uninstalled the scan loop is woken and `web::uninstalled` ends it
  as `/api/delete` does: unmount without force, `register::uninstall` and `forget`, out of `titles` and the
  library, cache deleted. Only while MaxPack mounts (in "installer only" mode the other mounter owns the home
  entries), only for a title in `titles` whose library copy (when the uninstall was asked for) is gone, never a
  title id installed on the console, and after a running game exits; anything else is logged and left to
  auto-remove.
  Never gated on the mounter state: that is the "installer only" mode. An `install`, `verify` or `uninstall` is 409
  `{ok:false, code:"console_busy"}` while a console job runs (Console jobs, below).
- Not ported from the upstream project's 0.3.2: its ShadowMountPlus-shaped `POST /api/v1/*` routes (for Playden).
  They would pass the checks above (Playden is a native app on the console: libcurl to `127.0.0.1`, no Origin), but
  Playden calls ShadowMountPlus only, at `127.0.0.1:10101`, and the upstream project serves them on its own port,
  which MaxPack never takes; on 8095 nothing would call them. Its self-update and the release's `payloads.json` are
  ported (Self-update, below), with a checksum check the upstream project does not make, and the secure-connection
  self-test it waits for.

## Self-update (`src/update.rs`, `maxpack_logic::update`)
- At start (`update::spawn_check`, its own thread) MaxPack asks GitHub for the latest published release of
  DeLFuS77/maxpack-ps5 (`https://api.github.com/repos/DeLFuS77/maxpack-ps5/releases/latest`, no token, through
  `net::https_get`). A 404 means none is published, or the repository is private: one log line
  (`update: no published release ...`), nothing offered, no retry. No answer, or a 5xx, is tried again 20 s later,
  3 tries in all; any other status (a 403 rate limit), or an answer over its size limit (`net::too_large`), is logged
  once. Only one log line says how the look ended.
- A release is offered (`maxpack_logic::update::latest`) when its tag is `vX.Y.Z` (no pre-release suffix), newer
  than `Cargo.toml`'s version by numbers, not a draft or a pre-release, and it has exactly one `maxpack.elf`, one
  `SHA256SUMS` and one `SHA256SUMS.minisig` asset, each at
  `https://github.com/DeLFuS77/maxpack-ps5/releases/download/<tag>/<name>` and within the read limits (32 MiB, 64 KiB,
  4 KiB). Anything else is logged and not offered (every release up to 1.6.0-beta.1 has no signature, so a console that
  checks signatures is offered none of them). The offer is `update` in `/api/state`. The page's "Check for updates"
  (`POST /api/self_update/check`) looks again, once.
- The author's signature (`maxpack_logic::update::signed_version`, the `minisign-verify` crate: Ed25519 and BLAKE2b,
  no dependencies). `SHA256SUMS.minisig` must be a minisign signature of `SHA256SUMS`, prehashed (the legacy form is
  refused), made with one of `RELEASE_KEYS` (the author's main release key and a spare one, the same that sign the
  PC's releases; a key ID that is neither is refused), both its signatures valid, and its trusted comment exactly
  `MaxPack for the console X.Y.Z` with the release's own version (`check_list`): a signed list of an older release
  under a newer tag, or a PC release's (`MaxPack X.Y.Z`), is refused. The signature is checked before a release is
  offered (the look downloads the list and its signature) and again before the ELF is downloaded. The release job
  cannot sign: the author signs `SHA256SUMS` on the author's own computer and adds the signature to the draft before
  publishing it (docs/publishing.md). A test checks the built-in keys against the PC's real 1.6.0 signature
  (`testdata/`).
- `POST /api/self_update` (`update::install`): refused when the version is not the offer, while a game runs, while
  another update runs or one was sent less than 90 s ago, while a scan pass holds `State::work`, or while the
  installer runs a job (`installer::idle`: quitting would pause it), or until the secure-connection self-test has
  passed (below). Otherwise it probes elfldr
  (`127.0.0.1:9021`), downloads `SHA256SUMS` and `SHA256SUMS.minisig`, checks the signature (above), then downloads
  `maxpack.elf` (one try each), and takes the ELF only when its size is the asset's, it starts with the ELF (or SELF)
  magic and its SHA-256 (`maxpack_logic::sha256`, FIPS 180-4, tested on the host) is the one the signed `SHA256SUMS`
  lists for `maxpack.elf` (`update::verify`). A game or an install started during the download refuses it. The checked
  ELF is then saved (`update::save`): the tile's copy (`/data/maxpack/maxpack.elf`) and, when this build was started
  from a payload loader's folder (`own_elf`, found at start by its build mark), that file too, so the loader starts the
  new version and the old build does not put itself back as the tile's copy. Each is replaced with
  `maxpack_logic::self_copy::replace_keeping_old` (temp file, fsync, rename), keeping what it held as `<name>.old`,
  which no loader lists. Only then does the ELF go to elfldr; a failed send leaves the checked ELF saved. Every outcome
  is logged.
- Going back (`POST /api/self_update/back`, `update::go_back`): `/data/maxpack/maxpack.elf.old` (an ELF or SELF) is
  saved the same way, so the two swap and going back can itself be undone, and sent to elfldr. `/api/state`
  `update_previous` says whether one is kept; the page's Go back shows only then.
- A pushed update (`PUT /api/self_update/file`, `update::install_pushed`), for a console with no internet: the PC (or
  the page, from three files picked on a computer) sends the release's three files; the console checks the signature
  and the ELF exactly as for a download (`maxpack_logic::update::check_pushed`; the version is the one the signature
  names, which must be newer than the running one), then saves and sends it. The PC is not trusted.
- The secure-connection self-test (`src/tls.rs`, `maxpack_logic::tls`). `SHA256SUMS` comes over the same HTTPS
  channel as the ELF, so the checksum stops a network attacker only if the console checks certificates.
  `net::https_get` loads 4 root CAs and sets `SERVER_VERIFY | CN_CHECK | NOT_AFTER_CHECK | KNOWN_CA_CHECK` on every
  template with `sceHttpsEnableOption` (a failure is logged once and reported, not fatal); `NOT_BEFORE_CHECK` is left
  to the firmware, since the console's clock may be behind. Whether the console applies them is shown by Settings >
  "Check secure connections" (`POST /api/selftest/tls`): a HEAD with 8 s timeouts to five sites, one after the
  other. `untrusted-root.badssl.com`, `wrong.host.badssl.com` and `expired.badssl.com` must be refused by the TLS
  layer (SCE_HTTPS_ERROR_CERT or _HANDSHAKE, SCE_HTTP_ERROR_SSL, or a certificate bit in sceHttpsGetSslError's
  detail; a DNS error or a timeout proves nothing); `badssl.com` (the same `*.badssl.com` certificate as wrong.host,
  under ISRG Root X1, so its refusal is the host check) and `api.github.com` must connect. Any bad site accepted is
  `broken`; everything as expected is `passed`; anything else is `inconclusive`. `passed` and `broken` are kept in
  `/data/maxpack/tls_check.json` (`{passed, at, version}`); `inconclusive` leaves it as it was. Until the last
  conclusive run passed, `update.tls_passed` is false in `/api/state`, the notice asks for the check (its button runs
  it) instead of offering Update, and `update::install` refuses with `tls_unchecked` before anything is downloaded
  (`update::tls_gate`; the ampr-emu-ng update, which installs code every game loads, waits for the same gate).
  `/api/state` `tls_check` is `{passed, at, version}` of that record (empty without one) and `running`.
- While an update runs, and for 90 s after its ELF was sent (`HOLD_MS`), the scan loop starts no pass
  (`update::holding`), so the new copy finds none to wait for. The new copy takes the port as any newer copy
  (`web::take_port`, above) and saves its own self copy; the hold runs out by itself if it never starts.
- The page shows the offer above the library ("There is a new version: MaxPack <version>", Update and Later; Later
  hides it until the page reloads). Settings > System > Updates shows the running version, Check for updates, Go back
  (when a previous version is kept) and Update from files. While it runs the notice says the ELF is downloaded and its
  signature checked; the saved copy is not
  started from the console's browser meanwhile; once `/api/state` answers with another version the page reloads,
  and after 2 minutes without that it says the new version did not start. Each error code has its own text.
- Releases carry `payloads.json` for ps5-payload-manager (`ps5/make-payloads-json.sh`, run by the release job and
  tried by the payload job on every push): one payload, `maxpack.elf` of that release with its SHA-256. The address
  to add to the manager is `https://github.com/DeLFuS77/maxpack-ps5/releases/latest/download/payloads.json`. The
  release job refuses a tag that is not `v` plus `Cargo.toml`'s version, so the tag the page compares is the
  version the ELF reports. Its `icons_url` points at `ps5/icons.json` on main (raw.githubusercontent.com), the
  manager's icon catalog: `ps5/icon.svg` as a base64 SVG data URI under the key `maxpack`, which the payload names
  as `icon_key`. `ps5/make-icons-json.sh` writes it and the payload job checks it matches `icon.svg` (`--check`).

## Self copy and start on open (as Dump Forge)
`ps5/build.sh` builds once, with env `MAXPACK_BUILD_ID` (UTC time and 4 random bytes). The ELF keeps a marker
(`MAXPACK-BUILD-ID <id>` and a NUL, `maxpack_logic::self_copy`); at start it looks in the loaders' folders
(`/data/pldmgr/payloads/local/*/`, `.../repo/*/`, `/data/etaHEN/payloads/`, `/data/payloads/`) for a `.elf` of at most
32 MiB holding the same marker, and copies it to `/data/maxpack/maxpack.elf` when the bytes differ (temp + fsync +
rename; the last started build wins). An ELF sent over the network is not found there: the copy stays as it was,
and the self-update writes the downloaded ELF there itself. Until 1.5.0 the build ran twice and the pushed ELF
embedded the first (9.5 MB in all); on 13.60 with kstuff-ng 1.04, after a fake-PKG game was closed (The Last of Us
Part I), loading that ELF hung the console every time, before MaxPack's first line, while the 4.8 MB ELF and small
payloads loaded fine. The tile opens the AppCache'd page; on the console's own browser
(127.0.0.1:8095) a failed `/api/state` makes it ask elfldr once per page load:
`GET http://127.0.0.1:9021/data/maxpack/maxpack.elf?args=serve&pipe=0&n=<nonce>`, then it keeps polling.
- Requests are capped at 16 KiB: head too large 431, head + Content-Length too large (or overflowing) 413,
  non-numeric Content-Length 400.

## Installer (`src/installer.rs`, `ps5/installer.c`, `vendor/maxpack`)
The phase-2 installer is the MaxPack engine in C: `vendor/maxpack` is a copy of its sources at one commit
(`vendor/maxpack/COMMIT`, written by `tools/sync_maxpack.sh <maxpack checkout> <commit>`, and the tag that keeps it
there in `vendor/maxpack/COMMIT.tag`; now 25c3efa (`motor-consola-8`), the engine of MaxPack 1.5.0 for the PC with its
`.ffpfs` and `.ffpfsc` images (PFS and PFS container); before it `motor-consola-7`, 83d9864, the engine of MaxPack 1.4.0 with the
`.ffpkg` images (UFS2), `motor-consola-6`, 8357af6, the engine with the `.exfat` images, `motor-consola-5`, a896b41, the engine with the quick verify (`mp_p5z_verify_quick`),
`motor-consola-4`, 5463d75, the engine of MaxPack 1.0.7 for the PC, and `motor-consola-3`, e8de15a), with the zstd,
zlib and lz4 its submodules pin. Since then the engine reads a `.p5z` that grew (Supported sources), and its installer refuses
one (`grown_p5z`: its packs are laid out as only ampr-emu-ng's p5z mode reads them; play it from the `.p5z`, or make a
compact copy on the PC with `maxpack compact`, which is index version 1 again). Verify compares an installed `.p5z`'s
loose files only with the `.p5z` it was installed from (still there, the same `archive_id`, index version 1): once
that `.p5z` grew on the PC, Verify checks only the folder's packs, as when the `.p5z` is gone, and an install that
works is not called damaged. The page shows the counts either way (the engine's detail says "without the .p5z to
compare the loose files", which the page does not show). `ps5/build.sh` builds it with the SDK's `prospero-cmake -DMAXPACK_PS5=ON` into static
libraries (`target/ps5/engine`) that `ps5/linker.sh` links, and checks in lld's link map that `mp_api_call` and
`mp_inst_install` are in `maxpack.elf` (`maxpack.elf.txt`), and `mp_verify_p5z` and `mp_p5z_verify_quick`, which
`ps5/verify.c` calls for the console's own verify. `ps5/installer.c` sets it up as the engine's
`src/ps5/main_ps5.c` does: `mp_inst_env_default` (`/data`, `/mnt/usb0..7`, `/mnt/ext0..1`), the ShadowMountPlus
client with `smp_fakelib_mode` from `/data/maxpack/config.json` (installs register in ShadowMountPlus as in
phase 2), the runtime = `BUNDLED_AMPR` (the bundled `libSceAmpr.sprx`, embedded once; mtime from build.sh),
toasts through `sys::notify` when `notify` is on. Its data stays in `/data/maxpack/` (`state/`, `installed/`,
`tmp/`, `config.json`). It has no server: web.rs forwards `/api/inst/*` (one request at a time, as the engine's
own server). Quitting pauses a running install (POST `/api/pause`, again for each queued job that starts) and
waits up to 3 s for the queue (`mp_api_wait_idle`); a paused install is listed as unfinished at the next start,
where Install resumes it.
The page's **Install** tab is phase 2's page (the engine's `web/index.html`, gone since its commit f8e931a) in this UI's style: the job with
progress, speed and time left (Pause), unfinished installs (Resume, Discard), what can be installed (icon,
saving or "copied as is", Search again, a path added by hand through `probe`), the destination drives with
their free space, Install (a replace asks first, listing the copies it deletes), and what MaxPack installed
(Verify, Uninstall). The free-space check before a copy (the only copy the page offers; it moves nothing):
each destination drive says whether the chosen game fits, as the engine's plan counts it (`install_size` plus
the engine's 256 MiB `space_margin` against the drive's free space, plus what an unfinished install of that title
already copied there), "Does not fit: N more needed" when not, and Install then says so without asking the engine;
the engine checks again when it plans the install (`no_space`). It polls `/api/inst/state` every second while open; the engine's error codes are shown in
the UI's words (`grown_p5z` among them), its `detail` (the engine's, in English) under them. The engine's probe says
nothing of a `.p5z`'s index, so web.rs marks the state's `found` items and a probe's answer with what the console's
own reader knows (`maxpack_logic::inst::mark_grown`; `src/p5z.rs` `grew`: the index version from `index_version`, the
footer, one CRC pass over the compressed index and its first 12 bytes, no `ampr_zstd.index` and no volume headers;
`maxpack_logic::p5z::LookMemo` keeps it by path while the file's size and mtime stay, and a look that read nothing
only for 30 s): one at index version 2 gets `"grown": true`, its row says at once that it plays from the `.p5z` and
is not installed, and Install refuses it without asking the engine (which would refuse it with `grown_p5z` only when
the job starts). A probe or an install the engine refuses as `bad_p5z` whose index `src/p5z.rs` (`index_version`) reads as made
by a newer MaxPack for the PC answers `newer_p5z` instead (`inst::newer_refusal`), never "damaged". The file looked at is
the request's `path` (probe) or `p5z` (install) only when that key is given once (`inst::request_p5z`, a derived parse that
refuses a repeated field): the engine reads the first copy of a repeated key, so the console never reads a file the
engine did not check. Its texts are in all 11 languages, like the rest of the page. While `waiting` is `other:<process>` the banner says MaxPack only installs and that the page
opens at `http://<console IP>:8095`. `state.images` is listed under the library grid ("Images MaxPack does not play": each image with why). `tools/mock_ui.js` (Node, development only) serves the page with fixed data (every answer with a
`Content-Length`, as the payload's, so the PC's `maxpack send` itself can run against it), behind the same
Host and Origin checks as the payload (with a hidden game, a recorded crash, Play, Hide, the report, a queued
rebuild, a plain folder game with its overlay off, a pkg game in the fakelib mode Off, the Excluded paths, an install that does not fit on the internal SSD,
a `.p5z` that grew with an ampr-emu-ng too old for it (`old_ng`), `--last grown` for the installer's `grown_p5z`, a
`.p5z` that grew in Install's list (marked) and a path added by hand that is refused as `newer_p5z`, a `.p5z` made by
a newer MaxPack for the PC in the library's unplayable list, a
`.p5z` verified OK and one found damaged with a verify that runs and refuses as the payload does, the receive's routes
answered as the payload's (nothing written; the pairing code, turning receiving on and a new code only to a page opened
at localhost; a receive that pauses, Stop and Delete; one file a send left) with `--receive demo|failed|paused` for a
receive that runs by itself or one paused, and, with `--update`, a newer release on offer whose Update ends as the switch `--update-fail` says; "Update
ampr-emu-ng now" answers `tls_unchecked` until `--tls passed`, then installs, or with `--ampr-fail checksum`
refuses, or with `--ampr-fail older` refuses an older release).

## Console jobs (`src/jobs.rs`, `maxpack_logic::job`)
The console runs jobs of the MaxPack engine of its own: the game sheet's verify (Verify on the console), the
receive from the PC (Receive from the PC) and the copies of a `.p5z` to another drive (Copy a .p5z), besides the
installer's (install, verify, uninstall). The engine's progress
hook and cancel flag are one per process, so one job of the engine runs at a time: a console job does not start while
the installer runs or queues one (`installer::idle`) or another console job runs (409 `install_running`,
`verify_running`, `receive_running`, `copy_running`, `saves_running`; the receive's start says `busy`), and the installer's `install`,
`verify` and `uninstall` are 409 `console_busy` while one runs. The copies count from the first one queued to the last
one's end; a start while they run adds to them. `jobs::gate` is held while a console job checks and sets itself up
and while web.rs forwards such an installer request (`hold_off`), so neither slips in beside the other. A receive
counts from its start to the end of its verify, also while it waits for the PC, but 10 minutes with nothing from the PC
pause it (Receive from the PC), and the banner's Stop pauses it at once, its file kept. Any game
running blocks a verify: MaxPack's launches (`running`) and every process's app info title id
(`launch::games_running`, as `launch::title_runs` reads one; not MaxPack's tile, not a system app; a walk that fails
counts as a game). Quitting (`POST /api/quit`, another copy taking the port) cancels a verify and stops a receive's
verify keeping its file, and stops the copies deleting what was written; a receive's PUT ends with the process and its
bytes stay. Delete and eject wait for a copy from or to that file or drive (409), and for a verify
of that file or drive (409), and eject for a receive writing on that drive. A save backup (Saves) is a console job
too, from its start to its end; quitting stops it (its `.part` deleted, its mount taken down), and eject waits for one
writing on that drive (409).

## Rest mode (`src/rest.rs`, `maxpack_logic::rest`)
A payload that goes on writing to `/data` or a drive while the console is in rest mode can make the console panic (the
kernel suspends its disk threads; Kraken Mount v0.6.5 found and fixed it, its commits b80f7053 and 8bd63b3d, and the
watch is ported from its `src/shutdown.rs`). A thread opens the event flag `SceSystemStateMgrInfo`
(`sceKernelOpenEventFlag`) and polls it every 100 ms (`sceKernelPollEventFlag`); the state is its low 16 bits.
`maxpack_logic::rest::Watch` turns the states into events: `SUSPEND_ON_GOING` (300) or `MAIN_ON_STANDBY` (500) begins
rest mode, `WORKING` (1000) starts a 10 s grace, and rest mode ends when the grace is over (asleep again within it, the
grace starts over at the next wake). `SHUTDOWN_ON_GOING` (100) only writes the held log lines. If the flag cannot be
opened, that is logged once and nothing else changes.
From the start of rest mode to the end of the grace `rest::resting()` is true, and:
- the engine is paused (`mp_pause_set`): an install, uninstall or verify of the installer and the full verify end the
  piece they have and take no other;
- the scan loop starts no pass, and a pass under way stops before its next title (a cache build waits at its next
  piece or file);
- the receive from the PC writes no piece (a PUT waits before it; after the wake a connection that went meanwhile ends
  the PUT as any cut does, what was written stays and the PC goes on from `have`), and its check waits before its next
  piece; the idle pause applies as always;
- the copies of a `.p5z`, the save jobs (backup, restore, seal, the PC's upload), the value finder and the quick verify
  and SHA-256 checks wait before their next piece (a cancel ends the wait);
- the `.pkg` install queue starts no package and asks the installer nothing; its time limits start again after the
  wake (the system's own install of the package under way is its own);
- every download (`net::https_get`: the self-update, ampr-emu-ng, the recommended settings, cheat files) waits before
  it starts and before it gives what it got to be written; the self-update's save, `verified.json`, the klog capture
  and the snd0info write to app.db wait too;
- `maxpack.log` lines are kept in memory with their own time stamps (20000 at most, the oldest dropped and counted) and
  written at the first line after rest mode, at a console shutdown or when the payload panics; stdout gets each at once.
Everything goes on by itself after the grace. `/api/state` `resting` lets the page add "paused: rest mode" to the line
of each job under way (the receive banner, the verify, the install strip and layer, the copies, the save job, the
update, the value finder). Nothing is unmounted or released in rest mode.

## Saves (`src/saves.rs`, `ps5/saves.c`, `maxpack_logic::saves`)
Backups of the console users' PS5 saves, as `.mpsave` files. The user's savedata is only ever read: an image is copied
to `/data/maxpack/saves/.work/` and only that copy is mounted (ps5/saves.c: the sealed key at 0x800 unwrapped by
`/dev/pfsmgr` ioctl 0xC0845302, `sceFsMountSaveData` with the "system" budget, after n0llptr's GPL save mounter; no
authid change needed on 13.60). savedata.db (`/system_data/savedata_prospero/<uid>/db/user/savedata.db`, which the
system keeps open) is read from a copy (with its `-wal` and `-shm`), opened read-only (`mp_saves_db_rows`). The list's
copies go to `.work/list/` and a backup's to `.work/job/` (emptied by a guard on every way out), so a list never waits
for a backup.
- **The games' names** (`games` in the list, by title id: `{"name", "region"}`, each when known): a save's own titles
  are the save's ("Saved data"), not its game's, so the list also says what the console shows for an installed game:
  the name of `/user/appmeta/<TITLEID>/param.json` (a PS5 game) or of its `param.sfo` (`TITLE`, a PS4 one), and the
  region its content id begins with (`EP` Europe, `UP` America, `JP`, `HP` Asia, `KP` Korea:
  `maxpack_logic::saves::content_region`; a title id does not say it). Read at most every 30 s. A game that is not
  installed has no entry.
- **A save's icon** (`GET /api/saves/icon?uid=&title_id=&dir=`): the PNG the system keeps of a save beside its images
  (`savedata_prospero_meta/user/<TITLEID>/<dir>_icon0.png`, `savedata_meta` for a PS4 save), behind the same gate as
  the list: what the lists show for a game that is no longer installed, which has no icon of its own. 404 for none.
- **The list** (`GET /api/saves`): the users are the `/user/home/<8 hex>` dirs; each user's saves are savedata.db's rows
  merged with the images `savedata_prospero/<TITLEID>/sdimg_<dir>` (`maxpack_logic::saves::merge`): a row with no
  image is listed with no size (a broken slot, `is_broken`/`fake_broken` → `broken`), an image with no row is `orphan`,
  the system's spare copy `sdimg_sce_bu_<dir>` is that save's `has_bu`. PS4 saves (`CUSA`) on the PS5 are listed too,
  with `ps4`: their images are `savedata/<TITLEID>/sdimg_<dir>` with the sealed key beside them as `<dir>.bin`
  (`key_name`; mounted with `mp_saves_mount_key`, the key read from that file instead of 0x800 of the image), their
  rows in `/system_data/savedata/<uid>/db/user/savedata.db` (the same table), their icons in `savedata_meta/`. Everything
  below works for them as for PS5 saves: an exact backup also carries `image/<dir>.bin` (one without it never restores),
  and restoring one with a key other than the slot's makes the new image `.sdimg_<dir>.maxpack-ready`, then puts the
  key in (from `.<dir>.bin.maxpack-new`), then the image; cut short, `saves::init` puts a ready image in place when no
  new key is left beside it (the key went in) and deletes both when one is (nothing changed); the old key goes back if
  the image cannot take its place. With the same key only the image changes. An open one keeps the slot's own key. The
  two savedata.db are read each on its own (one that cannot be read leaves the other's rows).
  A PS4 image does not mount with the payload's own credentials on 13.60 (0x80020020, also with the image beside the
  slot): `mp_saves_mount_key` tries it again with authid 0x4800000000000010 and every capability (as n0llptr's mounter)
  and puts them back right after; a PS5 one never needs it. The unwrap of either key by `/dev/pfsmgr` leaves the
  buffer as it was (the key passed is zeros) and the mount works all the same. `GET /api/saves/probe?uid&title_id&dir`
  shows those codes for copies of a save (in `.work/probe/` and beside the slot as `.*.maxpack-probe`, deleted at
  once and by `saves::init`); it never mounts or changes the slot.
  Also `backups` (each drive's finished `.mpsave`, newest first), `drives`, and the
  `job`/`last` of `/api/state` `saves`.
- **A backup** (`POST /api/saves/backup {"uid","title_id","dir","kind","drive"}`): `kind` `encrypted` (the image as it
  is: it restores only to this console and user) or `decrypted` (the files inside: for another user or console, or an
  editor). `drive` `internal` (`/data/maxpack/saves/`) or a USB/extended drive's id (`usb0`.., `ext0`..:
  `<mount>/maxpack-saves/`). Refused: 400 `bad_request`, `no_drive`; 404 `no_such_save` (no image, or a PS4 save's key);
  507 `no_space` (/data must keep the image copy plus 256 MiB free, plus the backup when it goes there; another drive
  the backup's size plus 16 MiB); 409 `game_running` (that title runs, or the process list cannot be read), a busy
  job's code (Console jobs). A backup fails when the image changed while it was copied (size or mtime: its game saved
  meanwhile), and an open one when the mounted save cannot be read or gives no file; a savedata.db that cannot be read
  only leaves `db_row` null. One thread writes it: the image copied to `.work/image` (`copy_image`), for
  `decrypted` mounted at `/mnt/pfs/maxpack_saves` (`mount`; always taken down, also on an error or a cancel), then the
  zip (`pack`) to `<name>.part`, synced and renamed (a failed rename deletes the `.part`). `/api/state` `saves` gives the
  console's own page `job` `{title_id, dir, kind, drive, stage, done, total}` and `last`, the end `{end:
  done|cancelled|failed, name, size, skipped, detail, seq, ...}` (`seq` starts again with the payload); the network gets
  only `{busy}`, the rest being in `/api/saves`.
- **The file**: a stored zip (`maxpack_logic::saves::zip`, every entry method 0 with a Zip64 data descriptor; the
  central directory Zip64 only when needed), named `<TITLEID>_<dir>_<uid>_<YYYYMMDD-hhmmss>_<x|o>.mpsave` (UTC; `x`
  encrypted, `o` decrypted; never the game's name). Entries: `image/sdimg_<dir>` (encrypted) or `files/<path>` (each
  regular file inside the save, no link followed; a path that is not a safe zip name is left out and listed in
  `skipped`), `meta/<dir>.sfo`, `meta/<dir>_icon0.png` and their `sce_bu_` twins when the system has them, and last
  `manifest.json`: `format` 1, `kind`, `title_id`, `dir_name`, `uid`, `account_id` (16 hex digits, from the row),
  `db_row`, `fw`, `console` (16 random bytes made once in `/data/maxpack/console-id`, never a serial), `created`,
  `maxpack`, `files` `[{path, size, mode, uid, gid, sha256}]`, `skipped`, and `converted_from` (null but in a
  converted backup, below).
- **Download** (`GET /api/saves/file?drive=&name=`): a finished backup's name only (`is_backup_name`), streamed with
  `Content-Length` and `Content-Disposition` (`Reply.file`), for MaxPack on the PC (it sends the pairing code). The page
  has no download link: the console's browser keeps no files and a PC's browser cannot send the code.
- **Restore** (`POST /api/saves/restore {"drive","name","uid","title_id","dir"}`; `drive` may also be `auto`;
  `uid`, `title_id`, `dir` are the target slot the page chose; `check_restore` on the manifest, not the file name):
  the same game (409 `other_game`) unless the request says `"other_game": true` (a region change, below); an exact
  backup only to its own slot (409 `other_slot`), never a converted one (409 `converted`); an open one to
  any save of that game of any user. The target is never a `sce_bu_` spare and must exist (404 `no_slot`: play and
  save once with that user; no slot or savedata.db row is ever made). **Moving a save to another user or account
  (re-signing)** is this: an open backup's files go into the target slot's own image, whose `sce_sys/param.sfo`
  (`ACCOUNT_ID`, the user in `PARAMS`, the texts) and `keystone` stay, so the save is the target user's. A game that
  keeps the account inside its own files too may still refuse it, and the system's list shows the target's old texts
  (they are in its `param.sfo`). An open backup whose files outside `sce_sys/` are bigger than the target's image is
  507 `too_big`, before anything is written. `transfer` is also true for a backup from another console. An open backup that left files out (`skipped`) is 409 `incomplete_backup`; one with no file of the save
  422 `bad_backup`. The backup is opened and checked once, and the job reads only through that open file. An exact one only on the console that made it (409 `other_console`, by `console`); an open one from any
  console. Refused too: 422 `bad_backup` (the zip index, `manifest.json` and its CRC, every listed file there with its
  size: `read_index`, `parse_manifest`), 409 `game_running` (any game: one may use another title's saves) or
  `save_in_use` (getmntinfo shows the slot's image as a mount's source; unknown counts as in use), a busy job, 507
  `no_space` (/data needs three times the image plus 256 MiB; unknown free space refuses). `console` is
  `/data/maxpack/console-id`, made once and read back; when it cannot be kept it is empty, and an exact backup with
  an empty one never restores.
  The job (`kind` `restore`): an exact backup of the slot as it is goes first to `/data/maxpack/saves/auto/` (listed as
  the drive `auto`, never deleted by MaxPack; if it fails nothing is restored); then the new image is built in
  `.work/job/new`: an exact backup's image (CRC and SHA-256 checked), or for an open one a copy of the slot's own image
  mounted, every file and then every emptied folder outside `sce_sys/` removed, the backup's `files/` written in (but
  `sce_sys/keystone` and `sce_sys/param.sfo`, which stay the slot's; each checked; owned like the slot's
  `sce_sys/param.sfo`, a mode of 0 as 0644), then mounted again, read back and unmounted (an unmount that fails stops
  the restore). It is copied beside the
  slot as `.sdimg_<dir>.maxpack-new` (synced, read back against the new image's SHA-256, the slot's mode and owner),
  and, if the game is still closed, the image
  not mounted and unchanged since its automatic backup, renamed over `sdimg_<dir>` and the folder synced; on any
  failure the `.maxpack-new` goes and the slot is as it was. savedata.db, `savedata_prospero_meta` and the system's
  spare `sdimg_sce_bu_<dir>` are never touched. At start `saves::init` deletes a `.sdimg_*.maxpack-new` a restore cut
  short left (the only name ever deleted in a user's savedata). `last` adds `auto`, the automatic backup's name, the
  target `uid`, and `transfer` (the backup came from another user's or save's slot: `is_transfer`).
- **Open another console's backup** (`POST /api/saves/open {"drive","name"}`): an exact backup on a drive, one that
  MaxPack on the PC brought from a retail console over Data Transfer and uploaded, is opened here: its image (CRC and
  SHA-256 checked) goes to `.work/job/<title>/sdimg_<dir>`, is mounted as a backup's is, and its files are written as
  an open backup beside it (`<TITLEID>_<dir>_<uid>_<date>_o.mpsave`, the uid, the account and the `console` of the
  exact one; no `db_row`, no `meta/`). No slot of this console is read or changed, so no game needs to be closed.
  The job is a backup's (`kind` `decrypted`, the stages `copy_image`, `mount`, `pack`); `last` names the open backup.
  Refused: 400 `bad_request`, `no_drive`; 404 `not_found`; 422 `bad_backup` (also a PS4 save's backup without its
  key); 409 `not_exact` (an open backup), a busy job's code; 507 `no_space`. Whether this firmware mounts an image
  another console sealed is not known until tried: a mount that fails ends the job `failed` with the mount's code.
  Not yet tried on a console.
- **Seal a changed copy back** (`POST /api/saves/seal {"drive","name","with"}`): the way back of the above. `name`
  is the exact backup of another console and `with` an open backup of the same save (same `title_id` and `dir_name`)
  whose files the editor or a cheat changed on the PC. A copy of `name`'s image is built as a restore builds a slot's
  new image (`build_image`, the image standing where the slot's would): mounted, every file outside `sce_sys/`
  replaced by `with`'s, `sce_sys/keystone` and `sce_sys/param.sfo` left the image's own, read back from a fresh mount.
  It is written as a new exact backup beside them, with `name`'s uid, account and `console`, for MaxPack on the PC to
  send to that console. No slot of this console is read or changed. The job is a backup's (`kind` `encrypted`);
  `last` names the new backup. Refused: 400 `bad_request`, `no_drive`; 404 `not_found`; 422 `bad_backup`; 409
  `not_exact`, `other_game`, `incomplete_backup`, a busy job's code; 507 `no_space` (three times the image). Not yet
  tried on a console: it rests on this firmware mounting, and writing into, an image another console sealed.
- **Another region's game (a change of title id)**: the same game sold in another region has another title id
  (`PPSA`/`CUSA` and five digits), and its saves are another game's to the system. Nothing in a save's seal depends
  on the title id (the sealed key is the console's and the account's); the id is in the save's `sce_sys/param.sfo`
  (`TITLE_ID`, and twice inside `PARAMS`, at 0x2C and 0x3C: Apollo Save Tool's `title_id_1`/`title_id_2`), in the
  folder the image is in and in its savedata.db row. A game may still refuse a save of another region when it keeps
  the region inside its own files. Two ways, neither of which makes a slot or writes savedata.db:
  - **Into a save of the other game on this console** (PS5 and PS4): a restore with `"other_game": true` takes an
    open backup into a save of another title of the same console family (`check_restore`). The target's own image
    keeps its `param.sfo` (its title id), its `keystone` (the game's own), its folder and its row, so the files become
    that game's save; everything else is the restore above (the automatic backup first, the slot must exist: play
    the other game and save once). Without the flag it is `other_game` as ever, so nothing changes game by mistake.
  - **A converted backup, for another console** (`POST /api/saves/convert {"uid","title_id","dir","new_title_id",
    "drive"}`; PS5 saves only): an exact backup whose image says the new title id, for a console that has the other
    region's game but this one does not. It is the backup job with one more step: the work copy of the image
    (never the slot) is mounted, its `sce_sys/param.sfo` rewritten in place (`maxpack_logic::saves::sfo_set_title_id`:
    the three ids found through the index, the same size, no other byte; refused for a file that is not as a console
    writes it: a `TITLE_ID` that is no title id, one named twice, or one whose room runs into another field), written
    only as a plain file inside the image (no link followed), unmounted, mounted again and read back.
    The file's name, the manifest's `title_id` and `db_row` say the new id, `converted_from` the old one, and the
    system's own `meta/*.sfo` (which says the old id) is left out. Refused (400): `same_game`, `other_platform` (PS5
    to PS4 or back, or an id that is not `PPSA`), `ps4`, `bad_request`. `last` adds `as_title_id`. MaxPack on the PC sends it to the other console
    under the new title (its transfer names the folder and the row by the manifest's title, and sends together
    only the backups converted from the same game, never with that title's own saves). It never restores
    here (`converted`): its image has the old game's `keystone`, and whether the other region's game takes that is
    not known (not tried on a console yet).
- **Upload** (MaxPack on the PC, a backup of its own or someone else's): `PUT /api/saves/upload?name=<n>&offset=<o>`
  streams its body (at most `UPLOAD_PIECE`, 64 MiB; `web.rs::streams`, as `/api/receive/data`) into
  `/data/maxpack/saves/<n>.part` at `offset`, which is 0 (start again) or the size so far (409 `bad_offset`,
  `upload_check`); `Expect: 100-continue` is answered only once the piece is taken. `POST /api/saves/upload/finish
  {"name","size"}` takes it only at that size and whole (`check_whole`: the zip index, the manifest, every listed file
  with its CRC and SHA-256) and with a name that says what is inside (`name_matches`: the title id, save, user and x/o
  of its manifest), then renames it to `<n>`; one that is not is deleted (422 `bad_backup`). One upload at a time (409
  `upload_running`); it starts (offset 0) only with no other job at work, and while it sends pieces (up to 60 s after
  the last) `saves::active` keeps other jobs from starting; never over a backup of that name (409 `exists`); /data
  keeps 256 MiB free besides the piece (507). Both
  behind the pairing code. A `.part` left is never listed and `saves::init` deletes it.
- **The Saves tab** (`src/ui.html`, between Install and Settings; L2/R2 step the user): the user and the drive, the
  saves by title id with Backup (exact) and Copy for another user (open) (not for one with no image), the backups made, the job
  bar with Cancel, and a banner with the end of the last backup.
- **Access**: the console's own browser, or the network behind the receive's switch, pairing code and lockout
  (`receive::gate`); `/api/state` never carries the list.
- **At start** (`saves::init`): a mount left at `/mnt/pfs/maxpack_saves` is taken down, `.work/` and every drive's
  `*.mpsave.part` deleted.

## Live cheats (`src/cheats.rs`, `ps5/cheats.c`, `maxpack_logic::cheats`)
GoldHEN/etaHEN `.json` and `.shn` cheat files switched on and off in the running game's memory, as etaHEN's cheat menu
does on older firmware. The files are in `/data/maxpack/cheats/` (`<TID>_<version>[_<process>].json` or `.shn`;
`maxpack_logic::cheats::safe_file_name`): the user's own, or fetched for the game when the user asks (below); nothing
is bundled. A file fits the game running now when its title id and its version (`maxpack_logic::cheats::norm_version`:
`1.26` = `01.026.000`) are the game's; the game's version is `contentVersion` of
`/system_data/priv/appmeta/<TID>/param.json`, else of `/system_ex/app/<TID>/sce_sys/param.json`.
- **Formats** (`maxpack_logic::cheats`): `.json` with `expected` (else `off`), `absolute`, `hint` (else
  `description`); `.shn` is the Trainer XML of PS4 Cheater (`<Cheat Text Description>` of `<Cheatline>` with `Offset`,
  `ValueOn`/`ValueOff`, optional `Absolute`; UTF-16 with a byte-order mark or UTF-8), whose `Section` is not used and
  whose lines with an empty value are skipped, as etaHEN does. `.mc4` (encrypted) is not read.
- **Export** (`GET /api/cheats/export?file=&as=json|shn`, `maxpack_logic::cheats::{to_json, to_shn}`): any cheat
  file, the value finder's included, downloaded in the other format for other cheat tools. `.shn` cannot hold an
  `expected` other than `off` nor more than one credit; those are left out. `.mc4` is not written: it is encrypted
  with a key MaxPack does not carry.
- **Small numbers** (`src/finder.rs`, `maxpack_logic::finder::{byte_scan, keep_bytes}`): a search looks for 32- and
  16-bit integers and floats at once; a number some games keep in one byte (and only copy into those kinds for the
  screen) is found by asking for it on its own (`POST /api/cheats/finder/start {value, small: true}`, 0 to 255). Its
  first step keeps only the offsets of the matching bytes, per part of memory (4 bytes each, at most 300 million, in
  /data/maxpack/finder/bytes.bin); the next step turns them into a usual list of `u8` places. The page offers it
  ("search another way") once a list is down to the places shown, or to none.
- **Value finder and pointer chains** (`src/finder.rs`, `maxpack_logic::{finder, pointers}`): a number found in the
  game's heap moves at every load. `POST /api/cheats/finder/chains {addr}` looks, one pass over the game's writable
  memory per level (at most 4), for 8-byte pointers landing at most 4 KiB before the place, then before those, and
  keeps the paths that start inside the game's image (`eboot.bin`): at most 5000 chains, shortest first, kept in
  /data/maxpack/finder/chains.json for the title and version. After the game loads again,
  `POST .../chains/check {value}` keeps those that still lead to that number; `POST .../chains/save {name, value}`
  writes the first one left as a cheat of MaxPack's own (`"type": "pointer"`, `"pointer": {offset, offsets, kind,
  value}`) in `<TID>_<version>_finder.json` and drops the chains (so does `POST .../chains/forget`, and starting the
  search again). The page shows the look as its own step (`"chaining"` in the finder state), then the count and a
  number to check, then, after one check, the name and number to save. Switched on from the Cheats tab, such a cheat is followed and written
  every 100 ms while the game runs (a chain leading nowhere for a moment, a load screen, is tried again); it is not
  exported to `.shn`, and other tools do not read it.
- **Memory** (`ps5/cheats.c`): the game is never attached or stopped. An address is turned into a physical one by
  walking the game's page tables (after the SDK's `kernel_proc_getpaddr`) and copied through the kernel's direct map,
  so page protection plays no part. Not `kernel_proc_copyin`: it tries mdbg first, whose writes report success without
  writing on 8.40 and later. The base of a patch's offset is the map base of the file's `process` (`eboot.bin`) by
  `kernel_dynlib_handle` + `kernel_dynlib_mapbase_addr`; `absolute` patches use the offset as the address.
- **The lock**: `mp_kernel_lock` (ps5/cheats.c) is held around every kernel memory call of cheats.c and around the
  credential swaps of ps5/saves.c (the SDK's kernel R/W is not thread-safe, and mdbg swaps the payload's authid).
- **Switching** (`maxpack_logic::cheats::plan`): every patch of the cheat is read first; on needs each to hold its
  `expected` bytes (else `off`), off needs each to hold `on`; all already in the asked state = `already`; anything else
  = `mismatch` and nothing is written. Each write is read back. Nothing is remembered: a game's restart starts clean.
- **API** (behind the receive's switch, pairing code and lockout, like the saves; open to the console's own browser):
  `GET /api/cheats` → `{game: {title_id, version, pid}|null, dir, files: [{file, matches, name, credits, error?,
  mods?: [{name, hint, on: bool|null}]}]}` (mods only for the files that fit the running game; `on` null = neither
  state: another version or changed by the game). `GET /api/cheats/probe?file=` (reads only) → the base and how it was
  found, and per patch its address, the bytes by the page walk and by mdbg, `is_expected`, `is_on`.
  `POST /api/cheats/toggle {"file", "mod": name|index, "on": bool}` → `{ok, done: "already"|"written", writes}`, or
  409 `other_game`/`mismatch`/`no_game`. `POST /api/cheats/upload?name=<file>.json|.shn` (the file as the body; it
  must parse; web's 16 KiB request limit applies) and `POST /api/cheats/delete {"file"}`.
- **Fetch** (`POST /api/cheats/fetch`): for the game running now only, reads the indexes `json.txt` and `shn.txt`
  (lines `<file>=<game>`) of etaHEN/PS5_Cheats, then GoldHEN/GoldHEN_Cheat_Repository (both GPL-3.0, branch main), then
  TeeKay87/HEN-Cheats-Collection (no licence stated, branch master, under `cheats/`; its names carry a mark after the
  version), over `net::https_get` from raw.githubusercontent.com, takes the entries `maxpack_logic::cheats::index_for` picks (this
  title id and version, safe names, `.json`/`.shn` only) from `json/` and `shn/`, and keeps each one that parses. A
  file already there is left alone (the user's copy wins), and an earlier collection's file wins over a later one's:
  by name, and by content too (a file whose bytes equal one already kept for this game is not kept again, and is listed in `existing`).
  → `{ok, title_id, version, saved: [{file, source, name, mods}], existing: [file], failed: [{source, file, detail}],
  other_versions: [version]}`; 502 `offline` when no index could be read.
- **Page** (Cheats tab): the game running, Download cheats and Refresh, a card per file that fits with a switch per
  cheat (a cheat whose bytes fit neither state shows "Does not fit" and cannot be switched), the other files below;
  Delete asks first. The credit line names the collections.

## Copy a .p5z (`src/copy.rs`, `maxpack_logic::copy`)
Install's "Copy the .p5z", offered when every game picked is a `.p5z` (Install already copies a folder or an image as
it is): the same file on another drive's homebrew, played from there; with "Delete the original" (on by default in
that mode) a move. `POST /api/copy/start {"items":[{"path"}], "drive", "delete_source"}` checks the whole request
(`copy::check_start`, in order for each game: a `.p5z` name; a plain path on a drive, `/data`, `/mnt/usb<n>` or
`/mnt/ext<n>`, reached without a link; a regular file; not on the destination drive (`same_drive`: it plays where it is);
not being copied or queued, by its path or its destination name, nor asked twice; `<drive>/homebrew/<name>` and its
partial not there (`exists`); then all of them together fit, each with 64 MiB (`no_space` with `need` and `avail`)) and
refuses it whole (`{"ok":false,"code","detail","path"?}`) or queues all of it (`{"ok":true,"queued"}`). The destination
is a drive whose homebrew the library scans (receive's `usable_drives`); a start is refused while another job of the
engine runs or is queued (`install_running`...), under `jobs::gate`. A thread copies the queue one game after the
other: read and written 8 MiB at a time to `<drive>/homebrew/<name>.maxpack-copy` (never a `.p5z` name, so neither the
scan nor the installer's list takes it for a game, and not the receive's `.maxpack-recv`), its length checked and
flushed; then the engine's quick verify of the copy against its own index (`engine_quick`, as a received `.p5z`);
then renamed onto nothing to `<name>` and the folder flushed, and its quick verify recorded for the sheet, as a receive
does. With `delete_source`, the original goes then, only a plain file, while its game does not run and nothing verifies
or receives it; its cache stays, and the scan relinks it to the copy (`Fresh::Moved`, `moved ... relinking`: nothing
is extracted again). Kept, the original stays the game when it comes first in scan order (`/data/homebrew` before the
extended drives before the USB drives) and the copy is a duplicate; else the other way round. `POST /api/copy/cancel
{"path"}` stops the one at work (what it wrote is deleted) or takes one out of the queue, `{"all":true}` both; 404
`not_found` when there is no such copy. `/api/state` `copy`: `{job: {path, title_id, name, drive, stage:
"copiando"|"comprobando", done, total}|null, queue: [{path, title_id, name, drive}], last: {seq, path, title_id, name,
drive, code: "done"|"cancelled"|"failed", deleted, detail}|null}` (the title from the library's last scan, else the
file name). A copy that fails or is cancelled deletes what it wrote; quitting drops the queue and stops the one at work
the same way; a `.maxpack-copy` a crash left goes at the next start. Eject refuses a drive a copy reads or writes. A
copy that ends says so (`i18n::copied`, `i18n::copy_failed`) when notifications are on. On Install the copy at work
shows in the strip and the layer as an install does ("Copying ... as it is", "Checking the copy of ..."), with its
queue's covers, Cancel, the ×s and Cancel all, from `/api/state` (exactly: no list kept by the page). At a game's turn
its drive must still be mounted with room (unplugged meanwhile, its mount could be another drive's); a second request
to a drive counts what the copies already queued there, and the rest of the one at work, will still write. A cancel
that comes before the rename leaves nothing; one after it keeps the original. The original goes only when the copy's
folder was flushed after the rename and the file at its path is still the one read (device, inode, length, mtime),
and the scan is woken once more after the stability wait, since the rename makes the copy look just changed. Until
that pass (the wait and a few seconds) the copy is a source still being copied: its title has no game in the library
and starting it fails, but nothing is unregistered (auto-remove waits `auto_remove_delay_secs`, 300 s by default) and
the cache stays; then `Fresh::Moved` relinks it. Kept, an
original that the copy now comes before in scan order makes the copy the game and its cache is built again.
`/api/state` `copy.drives` lists the drives a copy may go to; the page offers only those in that mode.

## Verify on the console (`src/verify.rs`, `ps5/verify.c`, `maxpack_logic::verify`)
A library `.p5z`'s or image game's (`.exfat`, `.ffpkg`, `.ffpfs`, `.ffpfsc`) sheet has "Verify quickly" and "Verify fully" (`POST /api/verify/<TID>`, body `quick`
or `full`). The gate (`verify::gate`, with `What`, `Facts` and `Check`, in this order): a library title (404), a `.p5z`
or an image (409 `not_p5z` for any other kind), an image that can be verified (409 `not_verifiable`), no other job
of the engine, no game running. The job runs on its own thread, its progress, MB/s (`job::Rate`, over 10 s) and Cancel on
the sheet. An image is never mounted for a verify: the engine reads the file as it is, and a verify and a receive
exclude each other. **Which check runs** (`verify::Check`, `/api/state` `verify.phase`: `"sha256"`, `"quick"`, `"full"`):
- a `.p5z`: as below (quick, or full);
- an image, Verify quickly: `sha256` when the PC sent a SHA-256 with it, else `quick` (each stored file against
  `maxpack.sums`);
- an image, Verify fully: `full` when it has `maxpack.sums`, else `sha256` when a SHA-256 was sent: there is no
  list of originals to check then, and the whole file is all there is;
- an image with neither (another tool's image copied by FTP, such as one `mkufs2.sh` or MkPFS made): 409 `not_verifiable`,
  before any job starts, and the page says so ("This .exfat cannot be verified ...", with its own extension).
Whether an image has `maxpack.sums` comes from the probe memo (`Probe.sums`, `images::has_sums`: its root has exactly
`maxpack.sums`); an image the probe cannot answer for counts as having it, and the engine's `not_maxpack` answer then runs the
whole-file check against the SHA-256 sent when there is one (`verify::on_not_maxpack`), else ends the job as failed. The three checks:
- **Quick**: the engine's `mp_p5z_verify_quick` (`maxpack verify --quick` on the PC), called through
  `maxpack_verify_quick` in `ps5/verify.c`, which hands Rust its report as JSON with the paths and the engine's message
  hex-encoded, so any bytes in them survive (`verify::parse_quick`). It checks the header, the footer, the index CRC,
  each volume's SHA-256 over `[64, end)` and its 64-byte header, and each file stored in the `.p5z`, reading at the speed
  of the disk without decompressing the packs, and names what fails (the first 64: a volume or a file, how: `sha256`,
  `header`, `data`, `read`). It honours a matching append journal as `mp_play_open` and never touches the file. It uses
  no global of the engine (its own progress and cancel callbacks).
- **Full**: the quick one first. A copy it finds damaged stops there, recorded as the quick verify that named what is
  wrong; only one that passes goes on to the engine's own verify, `mp_verify_p5z` (what `maxpack verify` runs: every
  packed file unpacked and checked against its SHA-256), with 5 threads (as the test compression found the payload
  gets), through `maxpack_verify_full` with the engine's progress hook and cancel flag (set only while it runs, cleared
  under the job's lock after it). It counts files; its failures go to the engine's stderr only, so the sheet gives
  their number. `/api/state` `verify.phase` says which runs.
- **Images, quick and full.** An `.exfat` through its own shims in `ps5/verify.c`: `maxpack_verify_quick_exfat`
  (`mp_exfat_verify_quick`: the image's layout, then each file `maxpack.sums` lists against its SHA-256, read without
  mounting it) and `maxpack_verify_full_exfat` (`mp_verify_exfat`: the stored files, then each packed original of the
  dump decoded from the image's packs). `maxpack_verify_quick` and `maxpack_verify_full` keep their signatures and
  their engine calls, and nothing dispatches by content, so a `.p5z` that is really an exFAT image is never verified as
  an image. An `.ffpkg` has its own two, `maxpack_verify_quick_ffpkg` (`mp_ffpkg_verify_quick`) and
  `maxpack_verify_full_ffpkg` (`mp_verify_ffpkg`), which read it through the engine's UFS2 reader, never mounted; an
  `.ffpfs` and an `.ffpfsc` theirs, `maxpack_verify_quick_ffpfs` and `maxpack_verify_quick_ffpfsc`
  (`mp_ffpfs_verify_quick`, `mp_ffpfsc_verify_quick`) and `maxpack_verify_full_ffpfs` and `maxpack_verify_full_ffpfsc`
  (`mp_verify_ffpfs`, `mp_verify_ffpfsc`), through the engine's PFS reader (of an `.ffpfsc`, the image inside its
  container), never mounted. Full
  runs the quick check first, as for a `.p5z`. The replaced originals an image does not keep (only a
  `.p5z` keeps them: the engine's `files_skipped`) are counted and logged, not shown on the page.
- **`sha256`.** The whole file read with the engine's SHA-256 (`engine_sha256`, `maxpack_sha256_file`, 4 MiB pieces
  through the file's own 4 MiB stream buffer, whatever the libc, with progress and cancel), compared with the SHA-256
  the PC sent. The log says `<TID>: SHA-256 of <image>: OK|damaged in <S> s (<N> MB, <how>)`; the full one `<TID>: full
  verify of <image>: OK|damaged in <S> s: <a> files OK, <b> failed, <k> skipped (not in the .<extension>: only a .p5z keeps
  them) (<N> MB checked)`.
The result is kept in `/data/maxpack/verified.json` (`verify::Store`, by path, at most 500, the oldest go): kind, date by
the console's clock, ok, the counts (the quick one counts volumes and files) and what failed by name; it shows on the
sheet while the file has the size and mtime it had when the verify started (a changed copy is a new copy to verify). The
sheet says "Verified on <date>: all N files match", or "Damaged (...): B of N do not match", what fails, and to repair it
on the PC with its repair data (PAR2) or copy it again. "Copy report" has `Verified on the console: <kind>, OK|damaged on
<date> ...` (`verify::report_line`): counts, and only volume names, which are the packs' own (`ampr_zstd-NNN.pak`), never
a file of the game. A `.p5z` received from the PC is recorded as verified quickly when it arrives.
An image (any of the four kinds) is recorded by the whole-file check as kind `exfat_sha256` (the name stays: it is persisted) (the sheet says "Verified on <date>: the whole file
matches the SHA-256 it was sent with", or "Damaged (...): the whole file does not match ...", and the report line
`exfat_sha256, OK on <date> (the whole file)`), at its arrival and by each such verify. The SHA-256 that was sent is
`Record.sha256` (serde default, omitted when None: 1.1.0's file reads): it stays with the file while its size and mtime
are what they were, `verify::put` carrying it to a new record of the same size and mtime that has none (so a quick or
full verify by `maxpack.sums`, a mount and a restart of the payload keep it), and `verify::sent_sha` finds it. A damaged
result keeps the SHA-256 that was sent, not the one found; a file copied again (another size or mtime) is a new file
that no longer has it and falls back to `maxpack.sums`. It is not shown in `/api/state`. `/api/state` `games[].verified`
is set for an image game too (looked up by the image file).

## Transfer to another console (`src/transfer.rs`, `ps5/transfer.c`, `maxpack_logic::transfer`)
A save (one backed up or edited here, cheats and all) can be sent to a retail PS5 without a jailbreak, over the retail
console's own "Data Transfer" feature (Settings > System > System Software > Data Transfer). The MaxPack PC app poses
as the source console and sends the saves; this jailbroken console only helps over the network, so no save ever leaves
without passing through the owner's own hardware. The protocol was learned from earthonion's GarlicTransfer
(garlic-worker, GPL-3.0): MaxPack's code is its own, written from the interoperability facts (ports, buffer layouts,
ioctl numbers), with no code copied. Nothing is linked from it, so it is not in `THIRD_PARTY_NOTICES`; it is credited
here and in the source.

It is built in stages. **Stage 1 (here): the session keys.** Each TCP channel of Data Transfer opens with a 64-byte
exchange (16 random bytes per side) and is keyed with a pair the console's `/dev/ncdt` device derives; a PC cannot
derive it alone. `POST /api/transfer/derive?in=<64 hex>` (the two 16-byte handshake values, client then server) runs
`ioctl 0xC04C4E03` on `/dev/ncdt` (`mp_transfer_derive`) with the credentials of `SceShellCore` (the process Sony's own
Data Transfer runs as: `mp_transfer_shellcore_pid` finds it with `sysctl KERN_PROC`, and its authid, caps and attrs are
borrowed and put back right after). The 40-byte result (key1 16, key2 16, nonce1 4, nonce2 4) comes back as hex, with a
diagnosis (the pid, the device fd, the ioctl's result and errno, the status word). `GET /api/transfer/shellcore` returns
just the pid. Both share `saves_route`'s gate (the console's own browser, or the PC behind the receive switch, pairing
code and lockout): a save is personal and never open to the network. Later stages add exporting a save to the portable
transfer format and the PC side that poses as the source console.

## Receive from the PC (`src/receive.rs`, `maxpack_logic::receive`)
MaxPack on the PC sends a `.p5z` or an image (`.exfat`, `.ffpkg`, `.ffpfs`, `.ffpfsc`) with `maxpack send <game.p5z|game.exfat|game.ffpkg|game.ffpfs|game.ffpfsc> <ps5-ip> --code <6 digits> [--drive <id>]`.
The routes are on the page's server (port 8095), as the shared contract of both sides says (v4 since 1.2.0, which
adds the image names (`.ffpkg` too, from 1.3.0, and `.ffpfs` and `.ffpfsc` from 1.4.0, with no change of the contract; a console before 1.4.0 answers `bad_name` for those two), the finish body and the arrival check of an image; a `.p5z` goes as in v3.1):
- **The switch and the code.** Settings > "Receive games from the PC" (`receive_from_pc`, off by default) and the pairing
  code (`receive_code`: six digits made when the switch is first turned on, `receive::code_from` evenly over the million
  codes from `/dev/urandom`). `POST /api/pairing` turns the switch on and off at once; "New code", `POST
  /api/pairing/new`, replaces the code and the old one stops working. Turning it on and a new code come only from the
  console's own browser (`receive::pairing_allowed`: a request from loopback; elsewhere 403 `{code:"console_only"}`), so
  no device on the network can undo "off by default" or break a send; turning it off comes from anywhere, and is refused
  while a receive is under way (Stop it first). It holds the jobs gate across its check and save, and a start looks at
  the switch again under that gate, so the two cannot race. The page shows the code only on the console's own screen:
  `/api/state` `pairing.code` goes only to a request from loopback (the tile opens the page at 127.0.0.1), since anyone
  on the network can read the page and the code is what keeps them from writing to the drives; elsewhere the row says
  where to see it, and the switch is greyed while off. The code is never logged nor served by `/file/data/...`.
- **The gate** of every `/api/receive/*` route (`receive::gate`), after the page's Host and Origin checks: off, 403
  `receive_off`; no `X-MaxPack-Code` or not the code, 401 `bad_code` (compared in constant time; a missing header is not
  counted); 5 wrong codes in a row from one address (an IPv4 address, or an IPv6 /64), 429 `locked` for 60 s, and so do
  every address 20 wrong codes from all addresses within a minute, or more than 256 addresses guessing within 30 minutes
  (`receive::Lockout`); while locked the code is not even compared. A request whose query names the token of the receive
  under way passes the lock of every address with the right code (its own address's lock still holds), so a stranger's
  flood cannot stall a send. A lockout is logged once when it starts (`receive::LockEvent`: the address, or how many
  wrong codes from how many addresses); single wrong codes are not logged.
- `GET /api/receive/drives` -> `{"drives":[{"id","free","total","fs"}]}`: `internal` (`/data`), `usb0`..`usb7` and
  `ext0`..`ext1` (`/mnt/<id>`) when mounted and their `homebrew` is listed by the scan (`receive::scanned`: a scan root, or
  one level under a root that is not a drive's own root; not excluded) and is a folder or not there yet, never a link.
- `POST /api/receive/start`, `{"name","size","drive"}` -> 200 `{"id","have"}` (`receive::start_gate`, in this order):
  400 `bad_request`; 400 `bad_name` (`receive::valid_name`: 1 to 200 bytes ending in `.p5z`, `.exfat`, `.ffpkg`, `.ffpfs` or `.ffpfsc`, in any ASCII case
  (`receive::kind_of`, `RecvKind`), no `/`, `\`, `..`, control
  or Unicode format character (bidi overrides and isolates, zero-width characters, the soft hyphen, tags), none of
  `"*:<>?|`, no leading dot; no limit on the stem, since other tools' images may be sent too); 400 `bad_size` (under 96
  bytes for a `.p5z`, under 1 MiB, 1048576 bytes, for an image: `receive::min_size`); 404 `no_drive`; 400 `fat32` (`fs` `msdosfs` and the like,
  or a drive where a write failed with EFBIG in this run, and a size of 4 GiB or more); 409 `exists` (anything at
  `<homebrew>/<name>`; `receive::exists_json` adds `size`, the bytes of the file there when it is a file, and `sha256`,
  the SHA-256 an image was sent with while it is that file (`verify::sent_sha`), so a PC whose receive was at its finish
  when the payload started again takes it as its own only when they match); 409 `not_a_file` (something that is not a
  file at `<name>.maxpack-recv`); the receive under way of the same name,
  drive and size goes on (its token, its `have`), any other under way is 409 `busy`, as is a job of the engine; 507
  `no_space` with `need` (what is still to come plus 256 MiB, less the free space; `missing` too, the same, as before
  the contract's v3) and `have` (the bytes of a `<name>.maxpack-recv` of that name on the drive, 0 if none, so the PC
  can offer to delete it with `discard`). The start looks at the drive under the jobs gate, which a discard holds too. A new receive makes `homebrew` if
  missing and opens `<homebrew>/<name>.maxpack-recv` (created, `O_NOFOLLOW`). The same file paused in this run (same
  name, drive and size) goes on with its own token (`Start::Unpause`), after the same checks of the drive, the other
  jobs and the space: exactly where it was when it paused idle or stopped (every PUT was flushed), from the file as below
  when it paused on a failed write or its file changed. For a file left on the disk (a restart, an earlier run), `have`
  is its length less 64 MiB (`receive::resume_have`: a power cut during a PUT may have left a length whose tail never
  reached the disk), when it is no longer than the size and did not fail its verify in this run; else 0, and the file
  is truncated. The token is 16 random bytes in hex. A start that sets the file's length (an unpause, a new receive:
  `receive::start_needs_writer`) holds the writer lock first, waiting up to 10 s for a PUT still writing (one stuck in a
  write when its receive paused), else 409 `busy`; going on with the receive under way does not wait.
- `PUT /api/receive/data?id=<token>&offset=<n>`: web.rs hands its head to `receive::put` without reading the body (the
  16 KiB request limit does not apply), which streams it (up to 64 MiB, else 413 `too_large`; no Content-Length 411
  `length_required`) in 1 MiB pieces written with `pwrite` at the offset, and `fdatasync`s before answering 200
  `{"have"}`. `offset` must be `have` (409 `offset` with `have`); past the size 400 `past_size`; a paused receive 409
  `{"error":"paused","reason","have"}`; one that ended 409 `state`; a token this run does not know 404 `unknown_id`. Each piece is written and
  counted only while the receive is receiving in the generation the PUT was checked in (every pause bumps it,
  `receive::put_goes_on`): a PUT that a pause overtakes stops before its next piece and answers 409 `paused` (also when
  the pause came after its last piece), so nothing of before a pause lands after the resume. One PUT writes at a time: another waits up to 10 s (a PUT
  whose connection is going ends within the 5 s read timeout). A body cut short keeps what arrived (`have` grows piece by
  piece): the PC asks again from its last answer, gets 409 `offset` with the real `have`, and goes on. `Expect:
  100-continue` is answered once the request passes. A refused body is read and dropped first, so the PC reads the answer
  rather than a reset, only up to 4 MiB, never for the gate's refusals or a body too large (`receive::drain_len`: closing
  at once costs a stranger nothing; the PC can send `Expect: 100-continue`), and never with the writer lock held. A
  write that fails pauses the receive (below): a full drive answers 507 `no_space` with what is really missing (`need`)
  and `have`, EFBIG 400
  `fat32` (and the drive counts as FAT32 for the rest of the run), anything else 500 `write` (the drive went, an I/O
  error: the PC does not retry it).
- `GET /api/receive/status?id=` -> `{"have","size","state":"receiving|verifying|done|failed|cancelled|paused","verify":{bytes,
  total, nbad, bad:[...]}|null,"error","sha256"}` (`sha256`: that of the image finish it verifies or verified, null for
  a `.p5z` or before a finish), and `"reason":"idle|write_error|stopped"` when paused; each item of `bad` is as the PC's `maxpack verify --quick --json` gives it:
  `{"volume":N}` for a volume or `{"path":"..."}` for a file, with `why` (`sha256`, `header`, `data`, `read`), `expected`
  and, when something whole could be hashed, `found`. It answers for a receive that ended too, until another starts or
  the payload restarts.
- `POST /api/receive/finish?id=` (only with every byte: else 409 `incomplete` with `have`) -> 202 and the status: the file
  is `fsync`ed (through a handle open for writing, `O_NOFOLLOW`), then it is checked (state `verifying`, its progress in
  `verify`). A failed `fsync` pauses it as a write error (as a PUT's does): never verified or named when it may not be on the disk. A finish on a receive that verifies
  or verified one already (two sends of the same name and size share the receive under way) is 409 `sha_mismatch` when
  its SHA-256 is another, else 409 `state` with the `sha256` it verifies (`receive::finish_refused`), so the PC takes
  that verify as its own only when it is. A `.p5z` goes through the engine's
  quick verify. All of it matches: renamed to `<name>` (only onto nothing; the folder `fsync`ed: when that fails for a
  reason other than the drive not flushing folders at all, EINVAL, ENOTSUP or EOPNOTSUPP, it is renamed back and paused
  as a write error, so the PC sends it again and it is checked again), `done`, recorded as
  verified quickly, and the scan loop is woken, so the library lists it on that pass. Damaged or unreadable: `failed`,
  the file stays `.maxpack-recv` and `verify.bad` and `error` say what failed; a start of that name begins again from 0.
  - **The body (v4).** `{"sha256":"<64 lowercase hex>"}`, the SHA-256 of the whole file the PC sent
    (`receive::parse_finish`, checked after `finish_check`, so an incomplete receive still answers `incomplete` first).
    An empty body (ASCII white space only), `{}` and `"sha256": null` carry none; other keys are ignored; a body that
    is not a JSON object is 400 `bad_request`; a `sha256` that is not a string of exactly 64 characters from `0-9a-f`
    (uppercase, 63 or 65 digits, a number) is 400 `bad_sha256`. An image without one is 400 `bad_sha256` too, before
    anything is read. A `.p5z` takes none, and one that comes well-formed is logged and not used: the quick verify
    checks a `.p5z` against its own index.
  - **The arrival check of an image** (any of the four kinds) (`receive::exfat_arrival` decides every outcome; `exfat_received` in
    `src/receive.rs` runs it on its own thread), in this order: `fsync`; the file's length (it must be exactly the
    receive's size); the whole file's SHA-256, read back with the engine's SHA (`engine_sha256`, 4 MiB pieces, the
    progress after each and the cancel asked before each, so the banner shows MB/s) and compared with the one the PC
    sent (`receive::sha_verdict`); then the game in it, through `image::read_game`: read now and never memoized, the
    boot sector, UFS2 superblock or PFS header, the file's kind (of an `.ffpfsc`, also what its container holds), `game_of`'s rule (a game one folder down is accepted, as it is played) and a
    `param.json` with a valid title id. Nothing is probed or mounted before the rename.
  - **How it fails.** A SHA-256 that is not the PC's: `failed`, `verify` = `{bytes, total, nbad:1, bad:[{path:<name>,
    why:"sha256", expected, found}]}` and `error` "the whole file's SHA-256 is not the one the PC sent (expected ..., found
    ...)"; `/api/state` `receive.failed_check` is `"sha256"`. Bytes that are the PC's but no game image MaxPack plays:
    `failed`, `nbad` 0, `error` "it is not a game image MaxPack can play: <why>", `failed_check` `"image"`. A file of
    another length than the receive's size is a fault of the transfer: `failed` with its own text, no `failed_check`.
    Each of these leaves the file as `<name>.maxpack-recv` and joins `FAILED`, so the next start of it begins from 0
    (nothing a resume keeps would change the verdict, and a resume over bytes that are not the PC's, such as another
    file's of the same name and size or bytes the disk lost, ends here). A SHA-256 that is not the
    PC's is read back once more first (`Arrival::HashAgain`, `ExfatFound.rehash`): a read-back fault must not cost the
    transfer; only a second one that is not the PC's either fails the receive, and one that is goes on to the game. A
    read that fails now is no verdict: an OS read
    error while hashing, or while reading the game, is tried once more (`EXFAT_READS`), as is the engine's refusal of
    the image, which is believed (and is then "not a game") when it comes back the same, as the scan believes it. One
    that still cannot be read ends as `failed` with `failed_check` null and "it arrived whole but could not be read back
    now: ...; sent again, it goes on from what arrived and is checked again": it is not put aside, so the next send
    resumes and the console only hashes it again. The second such end of the same partial file in this run (`UNREAD`)
    joins `FAILED`, so a lasting read error cannot end every send: the next send starts from 0 and writes again what
    could not be read. A stop (Stop, Delete, a quit) during the check wins over anything found.
  - **The record.** Once it checks out the state is `done`, the file is renamed and the SHA-256 the PC sent is
    remembered in the verify record (`/data/maxpack/verified.json`, kind `exfat_sha256`, `Record.sha256`, below), with
    the file's size and mtime, so a later verify of that file has something to compare with.
  - **The log.** `receive: <name>: checks out (the whole file's SHA-256 is the PC's, <N> MB hashed <how>; a game of <TID>
    inside) in <S> s in all: now <dest>`, `receive: <name>: damaged: <error>; it stays as <partial>`, `receive: <name>: not
    a game image MaxPack can play: <why>; it stays as <partial>` (and `could not be checked now`, `could not be
    verified`); `<how>` is `on the CPU's SHA instructions` or `with the portable SHA-256 code`
    (`verify::sha_how`, the engine's `mp_sha256_accel`).
- `POST /api/receive/cancel?id=`: the file deleted, `cancelled`; a verify under way stops first (up to 3 s); a receive that
  is `done` is 409 `state` (its `.p5z` or image is the library's). A cancel deletes only the file of the receive it was asked for
  (told by its `seq`): a start that comes while it waits for a PUT to end keeps its file. A cancelled receive's `error`
  says only why what arrived is still there (its delete failed; the OS error), null once it is deleted.
- `POST /api/receive/discard`, `{"name","drive"}` (`drive` as in start, `internal` when missing; the contract's v3)
  -> 200 `{"deleted":true,"bytes":N}`, or `{"deleted":false}` when nothing of it is there: what a send left of that file
  deleted without a start, so it works on a full drive (`receive::discard_gate`, in this order): 400 `bad_request`; 400
  `bad_name` (start's rules); 404 `no_drive` (as start's); a receive of that file verifying, 409 `busy`; a receive of
  that file receiving (v3.1): when no data request is in flight (the writer lock is free) and none came for 60 s
  (`receive::DISCARD_QUIET_MS`, above the PC's longest wait between retries, 30 s; each receive keeps the time of its
  last PUT or start), it pauses first (reason `idle`) and goes on as for a paused one, else 409 `busy` with
  `retry_after` (the seconds until those 60 s are up, at least 1). "That file" is the same drive and the same name
  in any ASCII case (`receive::same_file`: exFAT and FAT32 ignore case), and then that receive's own path is the one
  deleted. It deletes `<homebrew>/<name>.maxpack-recv` when a file is there, whatever its size and with no space
  check, and never anything else (something there that is not a file stays); a failed delete is 500 `delete_failed`
  with the OS error in `detail`, and the file and its receive stay. This run's receive of that file that is paused,
  failed or cancelled ends: its token is forgotten (a later status or PUT is 404 `unknown_id`) and the page's banner
  goes; one that is done is the library's `.p5z` and stays. It holds the jobs gate, as a start, so neither looks at the
  file while the other changes it. One log line per discard (`receive: discard of <name> from the PC: deleted <path> (N
  bytes)`, `nothing of it at <path>`, or why it was refused, with "...was paused and ended" when it let go of a quiet
  receive); the code is never logged.
- `POST /api/receive/leave?id=` (v3.1): the PC stopped the send and kept what arrived (its Cancel, its window closed,
  Ctrl+C) and says so, best effort. A receive that is receiving pauses with reason `left` (`receive::leave_pauses`;
  as `idle`); any other is left as it is. 200 `{"have":N}`; 404 `unknown_id` for a token this run does not know. The
  console then no longer shows "receiving" for 10 minutes, and the other jobs and a discard go on at once.
- **Paused** (`State::Paused(PauseReason)`). A receive with no request carrying its token for 10 minutes (reason `idle`,
  `receive::idle`), one whose write or flush failed (`write_error`), and one stopped from the page or by a quit during its
  verify (`stopped`), and one the PC left (`left`, `POST /api/receive/leave`) pause: the file stays and the receive no
  longer holds the other jobs, but it keeps its token while
  the payload runs. Its status answers 200 `paused` with the reason; PUT data and finish answer 409 `paused` with the
  reason and `have`; a start of the same file goes on with that token (exactly where it was after `idle`, `left` or
  `stopped`). The PC goes on by itself after `idle`, `left` and `write_error`, and never after `stopped` (the user
  stopped it on the console). Every "same file" check (start's resume and unpause, discard, the failed-verify list, the
  leftovers) compares the name without regard to ASCII case. A token this run does not know (after a
  restart, or once another receive took its place) is 404 `unknown_id`, and the PC starts again.
- **The page.** A receive shows in a banner over every screen (for a failed image the page tells the two failures
  apart by `receive.failed_check`, which the PC's status does not carry): progress and MB/s, the verify, how it ended. While it is
  under way, "Stop (keep what arrived)" (`POST /api/pairing/stop`) pauses it (a verify under way stops first, the file
  kept); "Delete what arrived" (`POST /api/pairing/cancel`, the receive of this run, paused or failed too) asks first; the
  D-pad reaches Stop or Close first, never Delete. A cancel whose delete failed says so in amber, with the error and
  where the file stays (Settings lists it with Delete). Settings lists the `.maxpack-recv` files sends left on the drives
  (`/api/state` `receive_left`: `[{path, name, size}]`, each drive the PC may send to, read again at most every 10 s, never
  the file of a receive under way, in any ASCII case), each with Delete behind a confirmation (`POST /api/pairing/left`, body
  the path: only a path the list has now, `receive::may_delete_leftover`; it holds the jobs gate, as a start and a discard,
  so a start never resumes a file it deleted meanwhile).
- Nothing else is written: the bytes go only to `<drive>/homebrew/<name>.maxpack-recv` and its rename (an image's
  SHA-256 goes to `verified.json`, which the verify results already use).

## Library page (`src/ui.html`)
The header: the icon with "MaxPack" and the version, the three screens (Library, Install, Settings) between L1 and R1
keycaps, and on the right whether the page reaches MaxPack (amber until the first `/api/state`, then green, or red
while the offline banner shows), the page's language (a per-browser choice, `localStorage` `maxpack.lang`), Stop
and the Kraken Mount credit. L1/R1 step the screens, round: the PS5 browser sends them as Back and Forward, so on a
PS5, which also takes Circle as Back (after an Escape key) and closes the page when there is nothing to go back to,
the page lays out five entries of its own in the history (slots 0 to 4) and keeps itself, with `history.go`, on the
one its state asks for (`tabSeat`): the first while the library shows with nothing over it, so Circle leaves MaxPack
as before; slot 1 while a sheet or a dialog is open over the library; slot 2 on Install and Settings. A step the page
did not make is Circle when an Escape came just before it (the key did its work: close what is open, or go to the
library), the close of what is open when it is a step back with a sheet or a dialog open, and otherwise L1 or R1
(`tabPop`). From the library L1 has nothing to go back to; R1 and Circle work there. The entries are laid out again
when the page loads or is shown again from the browser's cache (a link followed from the page drops those ahead);
keydown 166/167 switch at once and the history step after them only re-seats. In Arabic L1/R1 step by screen side,
as L2/R2 do. PageUp/PageDown do the same on a
keyboard, and on a PC a controller's buttons 4/5 (Gamepad API, standard mapping). Nothing switches while the game
sheet or a dialog is open. On the TV and the PC a key bar along the bottom shows Cross Select, Circle Back, L1/R1
Screens and L2/R2 Filter (Library), List (Install) or Section (Settings); a phone (860 px wide or less) has neither
the bar nor the keycaps. On a PS5 the arrows stay with the browser's cursor, as before.
Settings is a side menu of sections (L2/R2 step through them) and the open section's cards: Overview (each drive
with its share used, two a row, and the cache, then Rescan, Rebuild all and Purge cache on the left; the versions of
MaxPack and ampr-emu-ng and About on the right),
System (notifications, the low space warning, the secure-connection check), Library (the emulators, ampr-emu-ng's
update and status, the recommended settings, backports and auto-remove), Paths (scan and excluded paths, the scan
interval and the stability wait), From the PC (the receive switch, the pairing code, what sends left) and Log
(`log`, `debug` and the log's last lines). The tick boxes are switches. One Save bar under every section saves all of
them (`POST /api/settings` with the same keys as before); its dot turns amber while the form differs from what was
loaded or last saved, and Settings left with such a change keeps it when it opens again instead of loading the file.
What acts at once (the receive switch, New code, the checks and updates) stays as it was. On a phone the menu is a row
that scrolls sideways.
No screen but the library's grid runs past the bottom of a 1920x1080 TV, with four drives or six. Install is as tall
as the window under the header and the notices over the screens, above the key bar (`fitInstall`, measured on each
of its polls since the notices come and go); the running job is one line across the top. On the left one list at a
time, chosen with its chips or L2/R2: the games to install (with Search again and the path box), what MaxPack
installed (Verify, Uninstall) and the unfinished installs (Resume, Discard; its chip, with an amber count, shows only
while there is one). Only the open list scrolls, inside its card. On the right, always in sight: the chosen game,
where to install (two drives a row, each with a bar of its share used when the library knows its size) and Install.
The D-pad (PC): Up/Down walk the controls, Right from a game goes to where to install and Left from the first drive
of a row (or from Install) back to it.
Several games are picked at once: a game pressed in the list joins the picks (its place in the queue on its icon's
corner), pressed again it leaves; a `.p5z` that grew is never picked. Over the destinations the picks show by name
(one) or as a count with their size, the first names and Clear; each drive says whether all of them fit together (each
one's `install_size` plus the 256 MiB margin, as the engine plans them one by one against the space free then), and
Install reads "Install N". Install sends the picks to the engine's queue (`vendor/maxpack/src/web/mp_api.c`: up to 32
jobs, one at a time) one `POST /api/inst/install` after the other, in the order picked: a replace asks for its game and
the others go on; no space or an error stops the rest. The engine's state says only how many jobs wait (`queue`), so
the page keeps what it queued (path, title id, name, destination; `localStorage` `maxpack.instQueue`) to show their
covers: the entries before the current job's are dropped, and of the `queue` waiting the ones it does not know show as
"+N".
While an install runs, a layer over everything (`#iover`, opaque) shows its cover large (the `.p5z`'s icon through
`/api/inst/icon`, else the library's, else the game's colours and initials, as a card), with the cover again behind,
drawn at 2 % and scaled 50 times so the browser's smoothing blurs it without a filter; the share in big figures, a
thick bar with a sheen, the size, speed and time left, and under it the covers of the games queued after it, in order.
It opens when Install is pressed and when Install opens with an install running, unless closed since the queue began;
Circle or "Back to the list" close it, and the strip's "Full view" opens it again. While it is open L2/R2 and the
keyboard's PageUp/PageDown do nothing; on the PS5 L1 arrives as a step back of the history and closes it, as Circle
does; and what is under it is inert there.
Cancel: the engine stops a job (`pause`: it ends as an unfinished install) and deletes an unfinished install
(`discard`), but cannot take a game out of its queue, and a discard waits for the job at work (`run_mu`), holding
every request behind it (web.rs passes them one at a time). So the page stops a cancelled game as soon as it runs and
deletes what it copied once the engine is idle (`instCancelTick`, on each fresh state): Cancel stops the one at work
(shown only while it copies: its last stages do not stop, and a game that ends installed keeps its own note), the ×
on a queued cover takes that game out (it is stopped when its turn comes, before it copies much; an older unfinished
copy of it goes too), and Cancel all stops every install until the queue is empty. What was cancelled is kept per
browser (`maxpack.instCancel`); while some of it is still to do, the page asks the installer every 2 s on any screen,
so a game whose turn comes while the page is open elsewhere is stopped too, and only one whose turn comes with no page
open installs. The engine idle, what was taken out and Cancel all are over; queuing or resuming a game again clears
its cancel. A cancelled game's unfinished install is not offered to resume, and its stop says "cancelled", not
"paused". What the page queued is brought in line with each state: the engine idle, the list is empty; a job of one
of its games drops the entries before it; a game queued again is listed once.
The Log section's box likewise fills what is left of the window (`fitLog`). On a phone the page grows and scrolls as
before.
On the PS5 (`PS`, from the user agent) the page is `html.ps`, which leaves out what its browser redraws slowly:
measured in Edge with the CPU slowed six times and 35 games, moving the cursor over 12 cards cost 2.7 s of main-thread
work, 1.4 s of it style work for the transitions a card in focus starts (it grows, its ring and halo fade in, the old
one's fade out) and the full-screen fade of the light; with `html.ps` it is 0.9 s, 39 ms of it style. There the card
in focus grows and shows its ring at once, without the halo (a 3.6rem blurred shadow); the light changes without a
fade, after 400 ms of no new wish instead of 150; nothing comes in one after the other; and the sheet and the dialogs
lie on a plain dark veil, not a blur of the page. The covers are kept small in every browser: the first time one loads
(icon0.png, 512 px, about 420 KB on a console), the page draws it once 336 px wide into a JPEG (about 15 KB) and keeps
it with its hue in `localStorage` (`maxpack.thumb.<title id>`, with the cache version it came from); from then on
the card shows that, so the browser decodes a small JPEG instead of a big PNG and reads no pixels for the hue. With the
storage full or blocked the big covers show, as before.
Over the grid: the type chips (L2/R2), the drive pills and a search box. A drive pill's body is a filter button:
pressed, the pill turns white and the grid shows only that drive's games (`drive`); pressed again, all; a drive that
goes stops filtering; Unmount stays in the pill, as an icon (its name is its label and tooltip; it pulses while the
drive unmounts). A pill says the drive's free space; its size is in the tooltip. Four pills fit one row on the TV,
more go on to a second. The search box keeps the cards whose name or title id has every word
of the query, case and accents ignored (`/` focuses it, Escape clears it). Hidden games (`hidden`) are left out of the
grid and the chip counts; once one is hidden, a "Show hidden (n)" switch shows beside the search box, and on it lists
them dimmed with "Hidden" on their badge (a per-browser choice, `localStorage` `maxpack.showHidden`). The empty state
says which filter left nothing.
An `.exfat` game (kind `exfat`) has an EXFAT chip, an `.ffpkg` game (kind `ffpkg`) an FFPKG one, an `.ffpfs` game (kind `ffpfs`) an FFPFS one and an `.ffpfsc` game (kind `ffpfsc`) an FFPFSC one (L2/R2 move over it like the others), and the same badge, whatever the packing of
its game folder (held and duplicate images too); the sheet's Type reads `EXFAT (.exfat, ZSTD)` for a packed one, Path
is the image file, and "Mounted at" (the game folder in `/mnt/maxpack`) follows it when the game is mounted; Delete
confirms with the image's path ("The image and its cache will be deleted from the drive: {path}. This cannot be undone."). A ready image game whose image file
is being written again (it is in `images` with no `code`) shows as pending until a pass mounts it again. A held image
(`error_code image_held`) says which tool has it and that restarting the console lets MaxPack play it; its Delete is off.
The images list under the grid is titled "Images MaxPack does not play": each image MaxPack does not play with its reason
(`code`, then the English `detail` on a line of its own), and one still being copied as pending. The game sheet's buttons: Play (`POST /api/launch`: a ready title while no game runs
and MaxPack mounts; after a launch it stays off up to 10 s, until the watcher reports the game), Rebuild cache (off while
`rebuild_queued`, pending, checking or building, and for an image another tool holds), Copy report (the report is fetched when the sheet opens and when
the game's status, crash, hidden, overlay state or fakelib mode changes or it starts or stops running, so a run that left no dump
still has its exit lines, and the copy happens inside the press: `execCommand('copy')` on the
sheet's text box, else the clipboard API; when neither can, the text stays shown and selected), Hide / Show in the
library (`POST /api/hidden`), and Delete set apart. A recorded crash adds "Last crash" to the fields and a hint.
Under the PlayGo switch, every library copy (not a duplicate) has "Fakelib", a select of Full, Emulators only and Off
(`POST /api/fakelib`, `fakelib_mode`; off while the game builds or the change is sent; a failed change shows its error
and the select goes back to the mode in the state), with one hint: if the game shows a black screen or stalls while
checking add-ons, try "Emulators only", then "Off". A plain folder game gets one more line: Off mounts nothing at
its launch (no `/data`, USB, fonts or writable `/app0` in its sandbox). For an `overlay_off` game the select is
greyed (disabled) with a note, since `overlay_off` wins. In Off, the PlayGo switch is greyed with a note that it has
no effect (it keeps its value for when the mode changes). Disabled switches and selects in the sheet take the
buttons' disabled look (opacity 0.5). A select keeps the row's look and the D-pad's list of the sheet's
controls (arrows move between controls; the PS5 browser opens its own picker).
Under it, a plain folder game (kind `folder`, packing `plain`; not a duplicate) has "MaxPack libraries
at launch" (`POST /api/overlay`, `overlay_off`): on by default; off, the sheet notes that the game runs as registered.
A pkg, a `.p5z` or a packed folder does not show it (the payload refuses turning it off for them), except while the
title is still listed in `overlay_off` from an earlier copy (`overlay_off_listed`: packed since, or a pkg or `.p5z` took
over): then the switch shows off with a note that this copy keeps the libraries, so the stale entry can be cleared
(turned on, the row goes). The entry is never dropped by itself: a plain folder copy coming back would use it again.
The recommended settings: while `settings_source` is "recommended", "Recommended setting" shows as a tag beside the
"Fakelib" label when `recommended.fakelib` is set and beside "PlayGo stub" when `recommended.playgo_off` is set (never
beside a value the list leaves at its default); a game with a `notice` shows its text above the sheet's fields; once the user chose
the settings (`settings_source` "user") and the list recommends something for the game (`recommended` not null), "Back
to the recommended setting" (`POST /api/recommended/<TID>`, body `reset`) shows under the Fakelib row, with a line
under it that says what it sets (`resetWhat`: the list's Fakelib mode, Full when it sets none, and the PlayGo stub
when the sheet shows that switch, the mode is not Off and `state.add_emulators` is on), and is in the D-pad's list of the sheet's controls only
while it shows. A hand change draws the settings as the user's until the
next state; the report is fetched again when `settings_source` or the stub changes. Settings has "Excluded paths"
under "Scan paths", one path per line (`exclude`), and "Download updated recommended settings"
(`recommended_update`) under the ampr-emu-ng update.
The sheet's error line says in the page's language why a `.p5z` short of space (`no_space`) or a `.p5z` that grew with
an ampr-emu-ng too old for it (`old_ng`: what to do, restart MaxPack or make a compact copy on the PC) is not built; any
other error shows the payload's English text.
A `.p5z`'s sheet (not a duplicate) has "Verify on the console": "Verify quickly" and "Verify fully" (Verify on the console),
with its bar, phase, MB/s and Cancel while it runs (off while any verify runs or a game runs), and under them the last
result with its date, what fails, and what to do; the report is fetched again when it changes. Settings has "Receive
games from the PC" (a switch that acts at once) and, with it on, the pairing code in large digits with "New code" on the
console's own screen, or a line saying where to see it elsewhere. A receive shows in a banner over every screen
(Receive from the PC), whose Stop, Close and Delete are in the D-pad's row of banner buttons with the update notice's
(Delete last). Under the code, Settings lists the files sends left on the drives, each with Delete.
For the PS5's slow browser the page writes to the DOM only what changed (`setText`, `setHidden`, `setDisabled`,
`setAttr`, `setClass`, `setShare` for a bar; a card is drawn again only when its game's record, whether it runs, its
hue or the language changed), so a poll of an unchanged state writes nothing; it asks every 15 s while the page is
not on screen, and at once when it is again. The covers are decoded off the main thread and fetched near the
screen (`loading=lazy`), and fade in once loaded; one 8x8 canvas reads every icon's hue. Every language table but
English is a function that builds its strings on first use, and the one left behind is let go, so the page holds
two tables, not 11. Only transform and opacity animate (a section's cards and the first cards of the library
come in one after the other, the open section's pill slides, a keycap pressed answers, the connection's and
Save's dots pulse while they wait), with nothing composited for good (the ambient light's layers are made
only while they fade) and nothing with reduced motion.
Every text of the page is in all 11 languages: `tools/check_i18n.js` (run by CI) fails when a language lacks a key, has
an extra one, changes a `{placeholder}` or keeps the English text.

## Layout
| Path | What |
|---|---|
| `src/main.rs` | start-up, scan loop (pauses while a game runs), self copy, the bundled ampr-emu-ng and its updater |
| `src/config.rs` | `/data/maxpack/config.toml` settings |
| `src/storage.rs` | drives and default scan roots |
| `src/scan.rs` | game discovery, backports, duplicates |
| `src/cache.rs` | per-game cache `/data/maxpack/caches/<TID>`, freshness, `.built`, purge |
| `src/ampr_index.rs` | writes `ampr_emu.index` + `ampr_assets.index` for pkg caches |
| `src/register.rs` | home-screen registration, `/system_ex/app/<TID>` mounts, the tile |
| `src/launch.rs` | launch watcher: the fakelib overlay, writable `/app0`, `/app0/kraken` or `/app0/p5z`, the console fonts |
| `src/crash.rs` | a game's crash dump at its exit, the last crash per title in `/data/maxpack/crashes.json` |
| `src/p5z.rs` | the engine's `mp_play_*` (describe a `.p5z`, extract its loose files) |
| `src/image.rs`, `src/image/probe.rs`, `ps5/image.c` | image games (`.exfat`, `.ffpkg`, `.ffpfs`, `.ffpfsc`): the read without mounting (the engine's exFAT, UFS2 and PFS readers), the LVD attach, the read-only mount on `/mnt/maxpack` (an `.ffpfsc`'s container on `/mnt/maxpack/pfsc`), reuse and release |
| `src/web.rs`, `src/ui.html` | HTTP server and the single-file UI |
| `src/installer.rs`, `ps5/installer.c` | the phase-2 installer (MaxPack engine in C) behind `/api/inst/*` |
| `src/jobs.rs` | one job of the engine at a time: the console's verify and receive, the installer's jobs |
| `src/verify.rs`, `ps5/verify.c` | "Verify quickly" and "Verify fully" of a library `.p5z` (the engine's quick and full verify), `verified.json` |
| `src/receive.rs` | the receive of a `.p5z` from the PC (`/api/receive/*`), the pairing switch and code |
| `src/sys.rs` | log, toasts, mount syscalls, kstuff probe |
| `src/net.rs` | HTTPS GET over the console's sceHttp/sceSsl with explicit certificate checks (ampr-emu-ng updater, self-update, recommended settings) and the self-test's HEAD probe |
| `src/tls.rs` | the secure-connection self-test (`POST /api/selftest/tls`) the self-update and the ampr-emu-ng update wait for |
| `src/update.rs` | self-update: the latest release looked at once per start, `POST /api/self_update` |
| `src/recommended.rs`, `data/recommended.json` | the recommended per-game settings: the bundled list, the cached download, the once-per-start refresh, the effective settings, the notice at launch |
| `src/i18n.rs` | toast texts in the console language (the UI's 11 languages) |
| `crates/maxpack-logic` | pure logic tested on the host (`images`, `image_mount`: the rules of the four image kinds) (`cargo test -p maxpack-logic`) |
| `crates/kraken-mount-pkg` | FPKG reader and its Kraken decoder (`decoder` module) |
| `vendor/maxpack` | copy of the MaxPack engine sources (with zstd, zlib and lz4) the payload links |
| `vendor/ampr-emu-ng`, `vendor/dlc_emu`, `vendor/pgo_stub` | the bundled sprx files, each with `VERSION` and `SHA256SUMS` |
| `ps5/` | the icon (`icon.svg`, drawn as `icon0.png`, 512 x 512 RGB: the tile, the notifications and the page), Docker build, linker, C shims (`compat.c` holds PS5 libc adapters, `appdb.c` writes app.db through the SQLite amalgamation the Dockerfile fetches), `make-payloads-json.sh` (the release's catalog for ps5-payload-manager) |
| `tools/` | `check_identity.sh` (CI), `sync_maxpack.sh`, `mock_ui.js` (the page without a console), `recommended_key.js` (a title id's key in `data/recommended.json`) |

## Vendored components
- ampr-emu-ng is its own project (DeLFuS77/ampr-emu-ng) and is not built here. To update the bundled copy, replace
  `vendor/ampr-emu-ng/libSceAmpr.sprx`, `SHA256SUMS` and `VERSION` (ending in `-maxpack.N`) from its build, and
  `SOURCE` (repository, commit, CI run) and the Corresponding Source link in `THIRD_PARTY_NOTICES`. A file put into
  `/data/maxpack/ampr/` by hand overrides it on the console. Changes to ampr-emu-ng itself go to its repository.
  A CI build of a branch there may be bundled before its release, as `v0.5.1-maxpack.2` was while it was tested
  (`VERSION` then holds the name of the coming release); `SOURCE` and `THIRD_PARTY_NOTICES` say so, and the
  release's `libSceAmpr.sprx` and `SHA256SUMS` replace it once it is published. `VERSION` is what
  the console compares (the update of ampr-emu-ng, `ampr.bundled`, `maxpack_logic::p5z::GROWN_NG`):
  `maxpack_logic::version::parse_version` orders by X.Y.Z, then by the `-maxpack.N` revision (none = 0, upstream's
  own build), so a new MaxPack build of the same upstream version takes the next N (the repository's rule,
  `v<upstream version>-maxpack.<n>`), and its crates keep upstream's version, which is what the sprx's identity and
  launch notice say. A test (`p5z::tests::the_bundled_ampr_emu_ng_plays_a_grown_p5z`) fails when the bundled one
  is older than `GROWN_NG`.
- `vendor/dlc_emu/` and `vendor/pgo_stub/` are drakmor's released binaries (DLC and PlayGo emulators, added to a
  fakelib only when missing); to update, replace the sprx files, `SHA256SUMS` and `VERSION` from the new GitHub
  release.
- `vendor/maxpack` is a copy of the MaxPack engine (C, its own repository), not a submodule: the build needs nothing
  but this repository, and the copy pins the exact sources. Refresh it with
  `tools/sync_maxpack.sh <maxpack checkout> <commit>`: it writes `vendor/maxpack/COMMIT`, and `COMMIT.tag` from the
  tag on that commit (tag it first, `motor-consola-N`, so a rebase there cannot orphan it). It is never edited here.
- References, read only: ShadowMountPlus (SMP, the C original of the register, fakelib and backport logic) and
  ps5-dump-forge (toolchain, self copy, tile, toasts, UI patterns).

## Build and check
- Fast check on the host, no Docker: `cargo check --workspace --locked --target x86_64-unknown-freebsd`, with
  0 errors and 0 warnings (CI sets `RUSTFLAGS=-Dwarnings`).
- Payload: `ps5/build.sh` (Docker, one build; the self copy is found by its marker, above) ->
  `target/ps5/maxpack.elf`. A link error like `undefined symbol: X@FBSD_1.0` means the PS5 libc lacks that
  versioned symbol: add an adapter in `ps5/compat.c` (see `statfs`, `getmntinfo`).
- The payload crate builds only for the PS5/FreeBSD target, so it has no `cargo test`. Pure logic goes in
  `crates/maxpack-logic` (`cargo test -p maxpack-logic`, any host), tests first. Logic that cannot move there is
  checked by copying its pure functions into a scratch file, compiled with `rustc` on the host and asserted on a fake
  directory (done for the cache rebuild logic).
- UI script: CI extracts the `<script>` of `src/ui.html` and runs `node --check` on it.
- `tools/check_identity.sh` (CI) fails if the old name or paths come back.
- The page by eye, without a console: `node tools/mock_ui.js` (fixed data; switches at the top of the file).

## Rules for changes
- Naming: "MaxPack" in anything the user sees (UI, toasts, tile); `maxpack` for identifiers and paths. The MaxPack
  paths on the PS5 are fixed (`/data/maxpack/...`, `/user/data/maxpack/...`, tile `MXPK00001`, port 8095, ELF
  `maxpack.elf`): never rename them. What keeps the old name is the ampr-emu-ng contract (`kraken.image`,
  `/app0/kraken/`, `kraken.pkg`, `kraken_zero.dat`, the `ampr-emu-ng X.Y.Z` search) and the internal crate
  `kraken-mount-pkg` (kept so merges from upstream stay easy).
- Version: MaxPack's own, in `Cargo.toml`. 1.0.0 is the first published version (stage 1, mount, and stage 2, play
  from the `.p5z`); 0.1.x and 0.2.x were the stage 1 and stage 2 test builds. A release is tagged `v<version>` (the
  release job checks it against `Cargo.toml`). The upstream project's numbers (0.3.1 is the base) are never taken
  when merging from it.
- This file is the contract. Change it together with the code, and keep the module interface names.
- Mount safety: never `MNT_FORCE` from register or purge; a busy mount means a running game. The scan loop must not
  build, register or purge while a game runs (`running`, from the launch watcher).
- `/app0` is writable. Game-written files in a cache survive Rebuild (`.built`); only Purge deletes them.
- Old-layout caches (`/data/maxpack/<TID>`) are deleted by hand: there is no cleanup code for them.
- Pkg-specific behaviour in ampr-emu-ng goes behind `pkg_mode()`; zstd and LZ4 behaviour stays unchanged. A pkg
  performance change needs an A/B launch of at least two pkg games, with the numbers.
- Licenses: a dependency added or bumped in `Cargo.lock` gets its license text in `THIRD_PARTY_NOTICES`.
- Style: the smallest correct diff, no new dependencies, a `ponytail:` comment on each deliberate shortcut and its
  limits, errors logged with the title id and the path.
- UI: plain JS and CSS in one file that works in the PS5 browser (old WebKit, D-pad, 1920x1080) and on phones, with
  no external requests.

## Install packages from the PC

`src/pkginstall.rs`, `ps5/pkginstall.c`, `crates/maxpack-logic/src/pkginstall.rs`. Tried on a console with a base game only (it installed and started); updates and
additional content are not tried.

- **With room.** Before the installer is called (`no_room`): a fifth more than the package plus 2 GB free on the
  internal or the extended storage, or it fails with how much is asked for. Which drive the console installs to is its
  own setting, not readable here, so only a package that fits on none is refused; the installer's own codes are told in
  words where their meaning has a source (`installer_code`).
- **Over its game.** Before the installer is called, the package's header is read (`peek`: an `FIH` package's CNT content type says
  game or additional content, an `LIH` update's inner CNT header, at 0x30, gives its content ID). An update or additional
  content whose game is neither installed (`register::installed_copy`) nor installed earlier in the same run fails at once with
  "this update is for PPSA..., which is not installed: install its game first", and its later packages of that title are skipped.

- **Receive.** A `.pkg` name is a receive kind (`RecvKind::Pkg`): at least 1 MiB, its finish must carry the SHA-256 (as an
  image's), and it is only hashed (never opened). It is kept as `<drive>/homebrew/pkg-install/<name>`, a folder the scan does not
  list, so it is never mounted as a game while it waits.
- **Install.** `POST /api/receive/install` `{"drive","packages":[{"name","title"}]}` (202, then `GET /api/receive/install` for
  `{"state":"running|done","packages":[{"name","state":"queued|installing|done|failed|skipped","error","done","total","copy"}]}`;
  `POST /api/receive/install/stop` keeps the packages not started from starting). Refused: 409 `busy` (another job or
  an install), 409 `game_running`, 404 `missing` (a package not in the folder), 400 `bad_request`. All behind the pairing code.
- **Calls** (`ps5/pkginstall.c`, each found by its NID): `sceAppInstUtilInstallByPackage(meta, info, playgo)` with the file's path
  as `uri` (`/data/...` as `/user/data/...`), then each second `GetInstallStatus` (a game), `GetPatchInstallStatus` (an update) or
  `GetAddcontInstalledStatus` (DLC); credentials of authid `0x4800000000000006` for the call, put back after. Structure sizes are
  `_Static_assert`ed.
- **Rules.** The scan loop's lock (`State::work`) is held for the whole run. A task is never cancelled. A package that fails
  skips the later ones of its title. A package is done when the installer says `completed` (or `playable` with every byte done) and its copy is whole
  by its flag, its percent or every byte done (on a console the percent stayed 0 for a local install while every byte was done and
  the game was installed); a game whose bytes are all done and nothing else changes for 15 polls also counts, but then its
  package is kept. An update's task may vanish once it ends, which counts after it was seen working. Stuck for 15 minutes is a
  failure. The log gets the installer's status text, bytes, percent, `copy_only` and error code each time they change. A package
  the installer said completed is deleted from `pkg-install/` (the installer made its own copy); one that failed, or whose end was
  only guessed, stays.
