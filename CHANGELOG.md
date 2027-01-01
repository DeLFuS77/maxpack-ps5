# Changelog

What changed in each version of MaxPack for the console. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the versions are those of `Cargo.toml`.

## 1.7.4 - 2027-01-01

Safer receives from the PC: a receive ends as done only for the file that PC sent, and never after a flush to the disk that failed.

### Fixed

- **A receive from the PC ends as done only for the PC's very file**: a flush of what arrived that fails before the check now pauses the receive as a write error (the PC sends it again) instead of checking and naming a file that may not be on the disk. When two sends of the same name and size share the receive, a finish with another SHA-256 than the one being checked is refused (`sha_mismatch`), and the status says which SHA-256 it checks, so the PC no longer takes the other send's check as its own. `exists` now says the size of the file there (and an image's SHA-256), and something that is not a file where the receive writes has its own code (`not_a_file`). Not tried on a console yet.

## 1.7.3 - 2026-12-31

MaxPack's icon in ps5-payload-manager. The payload itself is the same as 1.7.2.

### Fixed

- **MaxPack's icon in ps5-payload-manager** ([#3](https://github.com/DeLFuS77/maxpack-ps5/issues/3)): the manager showed its generic icon for MaxPack. `payloads.json` now names an icon catalog, `ps5/icons.json` on main, with MaxPack's icon (`ps5/icon.svg`), so the store card and the Launch Payload list show it. The manager refreshes its icon cache within seven days, or at once with Settings › Repository Cache › Clear Cache. Thanks to iManu900809, who asked for it.

## 1.7.2 - 2026-12-31

MaxPack for the console waits while the console is in rest mode, and goes on after the wake. Not tried on a console yet.

### Fixed

- **Rest mode**: MaxPack for the console no longer reads or writes the drives while the console is in rest mode, which can make the console crash (found by Kraken Mount, whose watch of the system state is ported). From rest mode until 10 s after the wake, the receive from the PC, the copies, the verifies, the cache builds, the save jobs, the `.pkg` install queue, the value finder and the downloads wait at their next step, and go on by themselves afterwards; the log lines are kept in memory and written after the wake. The page says on each job's line that it is paused because the console is in rest mode. Not tried on a console yet.

## 1.7.1 - 2026-12-27

A .pkg that does not fit is refused before the install starts, and two installer errors are told in words. Not tried on a console yet.

### Fixed

- **Installing a `.pkg` without room** is now told before the console's installer is called: MaxPack for the console asks for the package's size, a fifth more and 2 GB free on one of the drives the console installs to, and says how much the roomiest one has.
- **Installer errors** `0x80B21104` (not enough free space) and `0x80B21121` (the PS5 needs a network connection) are now told in words; any other shows as `code 0x…`.
- **README**: firmware 14.00 and 14.10 are named too. MaxPack for the console is built for 14.00 to 14.42 and tested on 13.60 only.

## 1.7.0 - 2026-12-26

The `.pkg` install queue: MaxPack for the PC 1.8.0 sends the packages and this version installs them in order. Tried on a console (firmware 13.60) with one base game, which installed and started, and with a DLC whose game was not installed, which was refused. Not tried yet: a full run of game, update and DLC together, and an update on its own.

### Added

- **Install packages from the PC.** The PC sends `.pkg` files to `<drive>/homebrew/pkg-install/` (checked by their whole-file SHA-256; the scan does not list that folder) and asks the console, with `POST /api/receive/install`, to install them one after another in the order given, with the system's own installer (`sceAppInstUtilInstallByPackage`, found by its NID; a call that is not found is an error the PC shows, never a guess). The scan waits while it runs, nothing is cancelled once started (cancelling a local update can delete the game under it), and a game that is running refuses it. An update or additional content whose game is not installed (nor installed earlier in the same run) is refused before the installer is called, saying so. Tried on a console with a base game only; updates and additional content are not tried.

## 1.6.2 - 2026-12-26

### Changed

- Built with the payload SDK's support for firmware 14.23, 14.40 and 14.42 (the SDK built from source at its commit dfcd88c with clang-18, as its releases are, since no release has them yet). Tested on 13.60 only; not tried on 14.xx yet.

## 1.6.1 - 2026-12-26

### Fixed

- MaxPack for the console starts on firmware 14.20 and 14.22 (payload SDK v0.50). Thanks to ZigZagBoi1.

## 1.6.0 - 2026-12-20

Everything in the pre-release 1.6.0-beta.1 below, plus cheats, a value finder and a signed self-update. Not tried on a console yet: opening and sealing another console's backup, and the signed self-update.

### Added

- **Cheats.** A Cheats tab switches the GoldHEN/etaHEN `.json` and `.shn` cheats that fit the running game; nothing is written unless every patch finds the bytes it expects. **Download cheats** fetches the game's files from the etaHEN, GoldHEN and HEN Cheats Collection repositories, and any cheat file can be downloaded as `.shn` or `.json` for other cheat tools.
- **Value finder.** In the Cheats tab: type a number the game shows, change it in the game and narrow the places down step by step, then set, freeze or save one as a cheat. It also finds a number kept in one byte, and pointer chains for a number that moves at every load.
- **Open another console's backup**: `POST /api/saves/open` mounts the save image of an exact backup that MaxPack for the PC brought from a console with no jailbreak and writes an open backup of its files, for the editor and the cheats of MaxPack for the PC. No save of this console is touched; when the firmware cannot mount the image, the job says so.
- **Seal a changed copy back**: `POST /api/saves/seal` puts the files of an open backup changed on the PC back into the save image it was opened from, as a new exact backup for MaxPack for the PC to send to that console.
- **Check for updates, go back, and update with no internet.** Settings > System > Updates shows the running version and a Check for updates button. The version an update replaces is kept, and **Go back to the previous version** puts it back. A console with no internet takes the three files of a release (`maxpack.elf`, `SHA256SUMS`, `SHA256SUMS.minisig`) from a computer that opens its page, or from MaxPack for the PC (Console > Update MaxPack for the console), and checks them as it checks a download.

### Changed

- **Updates are taken only when signed by MaxPack's author.** A release is offered and installed only once its `SHA256SUMS` carries the author's minisign signature (`SHA256SUMS.minisig`, the same release keys as the PC's) naming that very version; `maxpack.elf` must then match the signed SHA-256. Releases up to 1.6.0-beta.1 carry no signature, so this version is offered none of them.
- **An update is saved before it starts.** The checked ELF replaces the home-screen tile's copy and the file the payload manager started, keeping the previous version beside each, so a payload manager no longer brings back the old version at the next start.

### Fixed

- A save whose name has a dot inside (`GriffinSave.6`) is listed and backed up as a save.

## 1.6.0-beta.1 - 2026-12-09

A pre-release: parts of it have not been tried on a console yet, so it is a beta. Tried on a PS5 on firmware 13.60 with kstuff-ng 1.04: the saves of a game restored into the same game of another region, which loaded them; a save sent to a second PS5 with no jailbreak; the names, regions and icons of the games in the list of saves. Not tried yet: a backup made under another title id, and this version's start after playing a game installed from a `.pkg` (the fix was tried on the build before it was joined with the rest).

### Added

- **Saves.** MaxPack lists the saves of each user (PS5 and PS4 games), makes backups of them (an exact one, which only its own save takes back, and one for another user), restores them (it keeps what it writes over as an automatic backup, so a restore can be undone), and takes uploads and gives downloads to MaxPack for the PC, which has the page for all of it.
- **A save into the same game of another region.** A backup for another user may be restored into a save of another title id of the same console family, when asked on purpose (`other_game`): the same game has another title id in each region. Tried on firmware 13.60: the saves of PPSA07642 restored into PPSA03396, which loaded them. A PS5 save can also be backed up under another title id (`/api/saves/convert`), for a console that has that game; this one has not been tried on a console yet.
- **Transfer to another console.** The keys of a Data Transfer session, for MaxPack for the PC to pose as a PS5 and send a save to a console with no jailbreak. Tried from a PS5 on 13.60 to a second PS5: the save arrived and the game loaded it.
- **The games' names, regions and icons in the list of saves**: the name and the region (from its content id) of each installed game, and the icon the system keeps of a save, for a game that is no longer installed.

### Fixed

- **Starting MaxPack after playing a game installed from a `.pkg` no longer hangs the console.** On firmware 13.60 with kstuff-ng 1.04, opening MaxPack from the payload manager after closing such a game (The Last of Us Part I) froze the console before MaxPack started. The ELF is now half the size (it no longer carries a second copy of itself for the home-screen tile; it finds its own file in the payload manager's folder instead), and that size loads fine after the same game. A MaxPack sent from a PC keeps the tile's previous copy until one is started from a payload folder or updated from the page.
- The lines that say how far a start got, and the kernel log of the Debug setting, are written to the drive at once, so they survive a console that hangs or restarts right after.

## 1.5.0 - 2026-12-07

Tried on a console (firmware 13.60): the new page, a `.p5z` moved from an M.2 drive to the internal SSD, and a `.pkg` that MaxPack had registered, installed over it from Package Installer onto an M.2 drive: MaxPack stepped aside and took back its mount, and the installed game started. Not tried on a console yet: installing several games from the queue, Cancel, a copy that keeps its original or goes to a USB drive, and an install that starts while MaxPack is still preparing the same game.

### Added

- **Install several games at once, and watch them install.** Press games in the list to pick them, each with its place in the queue; Install sends them all, and they install one after the other. While they install, a layer over the screen shows the game's cover large, the share in big figures with a thick bar, the speed and the time left, and the covers of the games still to come. Circle closes it and "Full view" opens it again. **Cancel** stops the game at work and deletes what it copied, the × on a cover takes that game out of the queue, and **Cancel all** stops them all.
- **Copy a .p5z to another drive without installing it.** When every game picked in Install is a `.p5z`, "Copy the .p5z" copies the same file to that drive's `homebrew` folder, checks it with the quick verify, and only then gives it its name; the game plays from there. With "Delete the original" (on by default) it is a move: the original goes once the copy checks out, and its cache moves with it, so nothing is extracted again. The copies queue and show in the same layer as the installs, with Cancel and the × on each cover; they never run beside an install.

### Changed

- **A new layout for the page on the console.** The header shows the version, whether the page reaches MaxPack, and the language (moved there from Settings). **L1/R1 switch between Library, Install and Settings** on the PS5 (and PageUp/PageDown on a keyboard), and a bar along the bottom shows the controller's keys. Settings has a side menu of sections (Overview, System, Library, Paths, From the PC, Log) that **L2/R2** step through, with the settings grouped in cards, switches in place of tick boxes, and one Save bar that says when there is a change not saved yet. Overview shows each drive's free space with a bar. Install shows where to install and the Install button beside the list of games, always in sight. The phone layout and Arabic (right to left) follow it. The settings and what they do have not changed.
- **A new icon** for the tile, the notifications and the page: a package pressed flat by two arrows, on MaxPack's blue to violet light. Its drawing is `ps5/icon.svg`.
- **Every screen fits the TV, with any number of drives.** Install no longer runs below the screen: the install at work is one line across the top; the games to install, the games installed with MaxPack and the unfinished installs are one list at a time on the left (L2/R2 or their chips), and only that list scrolls, inside its card; the destinations go two a row, each with a bar of how full it is, beside the Install button. Settings' Overview puts the drives two a row, and the Log fills the screen. The library's drive pills show the free space only (the size is in the tooltip) and Unmount is an icon, so four drives fit one row.
- **A faster page on the PS5.** Moving the cursor over the games and scrolling cost the console's browser about three times less work: there the card in focus grows without fades and without its halo, the light behind the page changes without a fade, nothing comes in one after the other, and the sheet and the dialogs lie on a plain dark veil instead of a blur. The covers are kept small in the browser after their first load, so the page decodes a 15 KB picture per game instead of the console's 420 KB one.
- **A lighter page for the PS5's browser.** A poll that finds nothing new no longer rewrites the page, only the language in use is kept in memory, the covers load as they come near the screen and fade in, and the page asks less often while it is not on screen. New motion, all of it on the GPU: the cards come in one after the other, the open section's marker slides, and the keycaps answer a press.

### Fixed

- **A `.pkg` the console installs while MaxPack runs is left to the console.** MaxPack plays a `.pkg` from the root of a USB drive, where the console's Package Installer (Debug Settings › Game) also looks. When the console installed one while MaxPack was preparing the same game, both registered it, and MaxPack kept its own mount of the game at `/system_ex/app/<TITLE_ID>`. MaxPack now looks for an installed copy again right before it mounts or registers a game, and once one shows it takes back what it did for that game since it started: its mount, and the files it staged for it while they are still the ones it wrote. Another tool's mount or files stay. An install that starts during the registration call itself (about 20 seconds) can still cross it, so closing MaxPack while the console installs a package is still the safest way.

## 1.4.1 - 2026-12-05

Tested on a console (firmware 13.60) with a game installed from a `.p5z`: it now starts.

### Fixed

- **A game installed from a `.p5z`, or a game folder with no execute permission, now starts.** The install wrote `eboot.bin` and the modules with mode 0644, and the console refused to start them ("The game or app cannot be started"). Each scan now adds the execute bits to every file of a folder game that lacks them, so games already installed start too, as do folders sent by FTP with 0644.


## 1.4.0 - 2026-12-05

The first stable version since 1.1.0, with the same code as 1.4.0-beta.1: everything in the pre-releases 1.2.0-beta.2 to 1.4.0-beta.1 below. The self-update and `payloads.json` now offer it. The `.exfat`, `.ffpkg`, `.ffpfs` and `.ffpfsc` support has passed its tests on the PC and in CI, and has not been tried on a console yet.

## 1.4.0-beta.1 - 2026-12-02

A pre-release, not tried on a console yet: the `.ffpfs` and `.ffpfsc` support below has passed its tests on the PC, and its pass through the console checklist (section 17) is still to do.

### Added

- **Play `.ffpfs` and `.ffpfsc` images.** MaxPack plays the `.ffpfs` (PFS) and `.ffpfsc` (PFS container) images of any tool: MaxPack for the PC's `Convert > To .ffpfs` and `To .ffpfsc`, and MkPFS's, for example. Each one is read first, without mounting it (its PFS header, then the engine's reader, so a renamed `.pkg`, `.exfat` or `.ffpkg`, or a signed or encrypted PFS image, is never mounted), and then mounted read-only with ShadowMountPlus's PFS profiles and played as a folder. An `.ffpfsc` is mounted in two steps, its container on `/mnt/maxpack/pfsc/<name>` and then the exFAT, UFS2 or PFS image inside it, and released the other way round. An `.ffpfsc` MaxPack does not play (a container inside a container, or one that does not hold one image) is listed under "Images MaxPack does not play" with why, and never mounted. The games have FFPFS and FFPFSC badges and chips. The log lines say `(pfs, read-only, lvd type 5 sector <S> unit <0x10000|S>)`, and for an `.ffpfsc` `(pfs container, read-only, lvd type 9 sector 4096 unit 0x1000)` then `(<fstype> inside the container, read-only, ...)`.
- **Receive `.ffpfs` and `.ffpfsc` images from the PC.** `maxpack send` takes them as it takes an `.exfat`: the same receive protocol v4 (at least 1 MiB, and a finish that carries the SHA-256 of the whole file), the same check of the whole file and of the game inside (of an `.ffpfsc`, also of what its container holds). A console before this version answers `bad_name`.
- **Verify `.ffpfs` and `.ffpfsc` images on the console.** The game's sheet has **Verify quickly** and **Verify fully** as an `.exfat`'s does, without mounting the image, through the engine's PFS reader.
- **`/api/state` names the new kinds:** a game's `kind` is `"ffpfs"` or `"ffpfsc"`, and the `images` list has the codes `not_pfs` (an `.ffpfs` that is not a PFS image MaxPack plays) and `not_pfsc` (an `.ffpfsc` that is not a container MaxPack plays, with why).

### Changed

- **The engine is `motor-consola-8`** (MaxPack 1.5.0 for the PC), with its `.ffpfs` and `.ffpfsc` reader and verify.
- **The verify refusal text names images:** `not_p5z` says `only a .p5z or an image (.exfat, .ffpkg, .ffpfs, .ffpfsc) is verified on the console`. The code is the same.
- **The receive's `bad_sha256` text** says `an image's finish carries {"sha256":"<64 lowercase hex>"}, the SHA-256 of the whole file`. The code is the same.
- **Copy report** says `PFS image` for an `.ffpfs` game and `PFS container image` for an `.ffpfsc` one, and its fakelib line follows the folder inside, as an `.exfat`'s does.
- **The page's list of images** no longer says the other kinds are played with ShadowMountPlus: every image kind is played by MaxPack, and the list shows only the ones it does not play, with why, and the ones still being copied.

## 1.3.0-beta.1 - 2026-12-02

A pre-release, not tried on a console yet: the `.ffpkg` support below has passed its tests on the PC, and its pass through the
console checklist (section 16) is still to do.

### Added

- **Play `.ffpkg` images.** MaxPack plays the `.ffpkg` (UFS2) images of any tool: its own `Convert > To .ffpkg` and
  ShadowMountPlus's `mkufs2.sh`, for example. Each one is read first, without mounting it (its UFS2 superblock, then the
  engine's UFS2 reader, so a renamed `.pkg` or `.exfat` is never mounted), and then mounted read-only with
  ShadowMountPlus's UFS2 profile, as an `.exfat` is, and played as a folder. The game has an FFPKG badge and chip.
  The log line says `(ufs, read-only, lvd type <5|7> sector <S> unit <0x10000|S>)`. `.ffpfs` and `.ffpfsc` are still
  only listed.
- **Receive `.ffpkg` images from the PC.** `maxpack send` takes an `.ffpkg` as it takes an `.exfat`: the same receive
  protocol v4 (at least 1 MiB, and a finish that carries the SHA-256 of the whole file), the same check of the whole
  file and of the game inside.
- **Verify `.ffpkg` images on the console.** The game's sheet has **Verify quickly** and **Verify fully** as an
  `.exfat`'s does, without mounting the image, through the engine's UFS2 reader.
- **`/api/state` names the new kind:** a game's `kind` is `"ffpkg"`, and the `images` list has the code `not_ufs2` for
  an `.ffpkg` that is not a UFS2 image (a renamed `.pkg`, a UFS1 image, one cut short).

### Changed

- **The engine is `motor-consola-7`** (MaxPack 1.4.0 for the PC), with its `.ffpkg` reader and verify.
- **The verify refusal texts name images:** `not_p5z` says `only a .p5z, an .exfat or an .ffpkg is verified on the
  console`, and the skipped-originals line of a full verify names the image's extension. The detail text of
  `not_verifiable` changed too, for an `.exfat` as well: "this image cannot be verified: ...". The code is the same.
- **Copy report** says `UFS2 image` for an `.ffpkg` game, and its fakelib line follows the folder inside, as an
  `.exfat`'s does.

## 1.2.0-beta.2 - 2026-12-01

A pre-release: the `.exfat` support below has passed its tests on the PC and in CI, and has not been
tried on a console yet. The self-update offers a pre-release its final version.

### Added

- **Play `.exfat` images.** MaxPack plays the `.exfat` images of its own `maxpack pack --exfat`, Dump Forge,
  ps5upload, Alembic and ShadowMountPlus users, from the internal SSD, the M.2 drive and USB drives.
- **Read first, then mounted.** Each image is read without mounting it first (its boot sector, then its
  `param.json`), so a file that is not an exFAT image, is cut short or holds no game is never mounted. A good one
  is mounted read-only on `/mnt/maxpack/<name>` and played as a folder, with its own card, an EXFAT badge and chip,
  and the image's path and mount in its sheet.
- **Mounts are kept.** A mount left by another copy of MaxPack is reused, and one nothing uses any more is
  released on a later scan, never when MaxPack quits. An image rewritten at the same path (an FTP re-upload) is
  released while it is written, unless its game is running, and mounted again once complete. An image whose
  drive was unplugged and plugged back, or came back from rest mode, is mounted again too, as long as the console
  gives the drive a new device id (a reused mount is stamped with it; a replug that keeps the same id is not told apart).
- **Delete, sizes and Eject act on the file.** **Eject** releases the drive's images first.
- **An image another tool still has mounted is left alone.** ShadowMount+ or Kraken Mount keep it: MaxPack never
  attaches or releases it. The game says which tool has it, Delete refuses it and so does Eject of its drive, until
  the console restarts.
- **The `images` list says why an `.exfat` is not played** (not an exFAT image, unreadable, no game, unusable
  `param.json`, or the mount failed).
- **`/api/state` gets new keys:** `image` and `held_by` on every game, `kind` `"exfat"` and the image's `size` for
  an image game, and `code` and `detail` on the `images` list. `.pkg`, `.p5z` and folder games behave as before.
- **Receive `.exfat` images from the PC.** `maxpack send` takes an `.exfat` too (receive protocol v4: names ending
  in `.exfat`, at least 1 MiB, and a finish that carries the SHA-256 of the whole file; without it the console
  answers 400 `bad_sha256`). The console reads the file back, hashes it on the CPU's SHA instructions and checks
  the hash against the PC's, then reads the game inside as the scan does. A copy that checks out is renamed and
  shows up in the library; a mismatch, a file of another length or an image that is no game stays as
  `<name>.maxpack-recv` and says which (`receive.failed_check` in `/api/state`), and the next send of it starts from
  0. A file that could not be read back now is not put aside: the next send resumes. The SHA-256 the PC sent is
  remembered with the file.
- **Verify `.exfat` images on the console.** An `.exfat` game's sheet has the same **Verify quickly** and **Verify
  fully**, without mounting the image. An image sent from the PC is checked whole against the SHA-256 it was sent
  with (also for **Verify fully**, when it has no `maxpack.sums`); one made by MaxPack is checked file by file
  against its `maxpack.sums`, and **Verify fully** also unpacks the dump's files (the originals a `.p5z` would
  replace are not kept in an image and are skipped). An image with neither, such as another tool's image copied by
  FTP, answers 409 `not_verifiable`. The result is kept like a `.p5z`'s, with the SHA-256 (`exfat_sha256`) surviving
  later verifies, and the log says how fast it read.

### Changed

- **The engine is `motor-consola-6`** (MaxPack 1.3.0 for the PC), with SHA-256 on the console's SHA instructions,
  so a verify or the check of a receive reads at the disk's speed, and its lz4 sources come along.
- **The verify and receive texts name `.exfat` beside `.p5z`** (the refusals, the banner, the eject and install
  refusals, the page's About).

## 1.1.0 - 2026-11-27

### Added

- **Verify a `.p5z` on the console.** A `.p5z` game's sheet has **Verify quickly**, which reads the file at the
  speed of the drive and checks each volume and loose file against the SHA-256 it was written with, and
  **Verify fully**, which also unpacks every file and checks it, as `maxpack verify` does on the PC. The sheet
  keeps the result with its date: every file matches, or what is damaged and that it can be repaired on the PC
  with its repair data or copied again. **Copy report** says it too, without naming a file of the game. It
  waits while a game runs, an install runs or a game arrives from the PC.
- **Receive games from the PC.** With Settings > **Receive games from the PC** on, MaxPack for the PC sends a
  `.p5z` straight to a drive of the console (`maxpack send`), with the six-digit pairing code that only the
  console's own screen shows. A send cut short goes on where it was, also after a restart. The console checks
  what arrived with the quick verify: a `.p5z` that checks out shows up in the library, one that does not
  stays aside with what is wrong. A banner follows it on every screen, with **Stop** (keeps what arrived) and
  **Delete what arrived** (asks first); a send nobody finishes pauses after 10 minutes, and Settings lists the
  files sends left behind. Off by default, and only the console's own browser turns it on; wrong codes lock
  the sender out for a minute. MaxPack for the PC can delete what a send left without starting another, also
  on a full drive, and a refusal for space says how much of that game is already there. A send cancelled on
  the PC pauses on the console at once (one the PC could not end is let go after a minute without data when
  the PC deletes it), and a file name that differs only in case is the same file, as on exFAT. If what arrived
  cannot be deleted, the banner says why and where it stays.

### Fixed

- **"Back to the recommended setting"** says what it sets, under the button ("Sets Fakelib to "Off"."), so a
  game you set by hand before 1.0.2 shows what the list would change. With "Add the bundled emulators" off
  it no longer says it sets the PlayGo stub, which is then never added.
- A `.p5z` made by a newer MaxPack for the PC (a later index version) is listed, and announced, as made by a
  newer MaxPack for the PC, to be played once MaxPack for the console is updated, instead of "Damaged or
  incomplete"; Install no longer calls it damaged either.
- Install marks a `.p5z` that grew on the PC as not installable as soon as it is listed (play it from the
  `.p5z`, or make a compact copy on the PC), and Install refuses it at once, instead of only when its job
  starts. It tells from the file's index alone, so the list stays quick with many large `.p5z` files.
- A game whose `fakelib/` refresh turns into a rebuild (an ampr-emu-ng too old for a `.p5z` that grew)
  shows "Building", not "Checking".
- When an older ampr-emu-ng stops several `.p5z` games that grew at once, the console shows one notice with
  their count instead of one per game.
- A new list of recommended settings that arrives while a game's `fakelib/` is being made no longer leaves
  that `fakelib/` made with the old Fakelib mode but recorded as made with the new one; the next pass now
  makes it again with the new list.
- A download over its size limit (the recommended settings, the self-update's look, ampr-emu-ng) is not
  tried twice more, 20 s apart; the recommended settings log it as refused, not failed.
- A downloaded list of recommended settings that is not newer than the one in `maxpack.elf` (after a MaxPack
  update) is deleted, instead of a log line saying so at every start.
- A list of recommended settings that is refused quotes at most 40 characters of the key or value at fault
  in the log, so a malformed file cannot fill it.
- Settings > About and the README's credits name ProsperoPkgTool (pearlxcore), whose port the installer's
  engine carries since 1.0.2.
- The README said that a value of the recommended settings this version does not know is refused; it is
  ignored for that game, and only a file that does not check out is refused.
- **The page after another `maxpack.elf`.** The console's browser keeps the page, and after a different
  `maxpack.elf` was sent it showed the last page it had seen until MaxPack was opened again. From this version
  on, the new payload's page replaces it as soon as the browser has fetched it, also when the payload comes
  back while the page is open.

## 1.0.2 - 2026-11-26

### Added

- **Recommended settings per game.** MaxPack carries a list of the settings some games need to start, so
  they work the first time: a game known to need it gets its **Fakelib** mode (or its PlayGo stub) by
  itself, and its sheet says "Recommended setting" beside the value. The first entries are the two games
  tested on the console that needed it: one only reaches its menu with Fakelib **Off** (firmware 13.60 and
  later), the other stays on a black screen for minutes before it starts.
- **A notice for a game that is slow to start**: its sheet shows it, and the console shows it as a
  notification, in its language, when the game starts.
- **What you choose wins.** Changing Fakelib or the PlayGo stub in a game's sheet makes that game's
  settings yours (`manual_settings` in `config.toml`); **Back to the recommended setting** undoes it. A game
  you had set by hand in 1.0.1 keeps your setting.
- **The list stays current.** It comes inside `maxpack.elf`, and once per start, after "Check secure
  connections" has passed, MaxPack downloads the latest one from this repository: only data, checked
  whole before it is used, and used only when it is newer. Nothing about your games is sent. Settings >
  "Download updated recommended settings" (on by default) turns it off. The list names no game: each one
  is a code made from its title id (`tools/recommended_key.js`).
- "Copy report" says `(recommended)` after the Fakelib mode or the PlayGo stub that the list sets.
- **A `.p5z` that grew on the PC plays.** MaxPack for the PC can add a DLC to a `.p5z` already made
  (`maxpack add`), or turn it into a newer version of the game by compressing only what changed
  (`maxpack update`), by appending to the file. Such a `.p5z` shows up and plays like any other, from the
  drive it is on, with every volume it has, the old ones too.
- MaxPack carries ampr-emu-ng
  [v0.5.1-maxpack.2](https://github.com/DeLFuS77/ampr-emu-ng/releases/tag/v0.5.1-maxpack.2), whose p5z
  mode reads those files. Its launch notice says v0.5.1, upstream's version, as every MaxPack build of it
  does: Settings shows which build.

### Changed

- **Never half-way.** A `.p5z` that grew needs that ampr-emu-ng. When `/data/maxpack/ampr/` holds an older
  one (put there by hand), MaxPack does not start the game: its sheet says why and what to do (restart MaxPack to put back its own, deleting one you
  put there by hand, or make a compact copy on the PC with `maxpack compact`), and a notice names it once.
  A `.p5z` that never grew plays as before, with any.
- **The ampr-emu-ng update never installs an older release.** At start or with "Update ampr-emu-ng now", a
  release older than the ampr-emu-ng MaxPack carries, or than the one in use, is not installed, and Settings
  says why: a `.p5z` that grew would no longer start with it.
- **Install** says that a `.p5z` that grew cannot be installed: play it from the `.p5z`, or make a compact
  copy on the PC and install that.
- The installer is the MaxPack engine as it is now on the PC (it was the one of before the PC's 1.0.0):
  its messages under an error are in English. `THIRD_PARTY_NOTICES` lists ProsperoPkgTool (MIT), whose
  port the engine now carries.

## 1.0.1 - 2026-11-24

### Security

- **The ampr-emu-ng update is checked like MaxPack's own self-update.** Every game loads the
  `libSceAmpr.sprx` it installs, but it only checked the file's size and that it is a module. Now the
  update (at start with "Auto-update ampr-emu-ng", and Settings > "Update ampr-emu-ng now") also downloads
  the release's `SHA256SUMS` and installs `libSceAmpr.sprx` only when its SHA-256 is the one listed for
  it. A missing, malformed or different `SHA256SUMS` installs nothing: the log says why and a notice
  says it was not installed.
- **It waits for "Check secure connections".** As the self-update, the ampr-emu-ng update downloads
  nothing until that check has passed once on the console; Settings says so under ampr-emu-ng, and
  "Update ampr-emu-ng now" answers with the self-update's message.

### Changed

- The [compatibility list](docs/compatibility.md) row in "Copy report" carries no game name, title id
  or game version, since the list names no game: it follows the list's new columns (Original → `.p5z`,
  Format, Volumes, Drive, Firmware, Loader/mounter, Fakelib mode, Result, Date, Notes), in English.

### Fixed

- The bug report form: its "Other mounters running at the same time" list offered "None", an option
  name GitHub's issue forms reserve; it is now "Nothing else".

## 1.0.0 - 2026-11-24

The first public release of MaxPack for the console. It is based on
[Kraken Mount](https://github.com/quer3q/kraken-mount) 0.3.1 by quer3q, keeps its history and its
licence, and replaces the earlier test builds (0.1.x and 0.2.x).

### Fakelib per game

- **Fakelib** per game, in the game's sheet: **Full** (the default), **Emulators only** (none of the libraries the
  dump or the backport ships in `fakelib/`, only the bundled emulators the game needs and ampr-emu-ng) or **Off**
  (only ampr-emu-ng, and only for a `.pkg`, a `.p5z` or a packed folder, which cannot run without it; on an unpacked
  folder MaxPack then mounts nothing at launch, as with "MaxPack libraries at launch" off). For a game
  that shows a black screen or stalls while checking add-ons, with no files to delete over FTP. Stored in
  `config.toml` as `fakelib_emulators` and `fakelib_off`; `POST /api/fakelib/<TID>`; only that game's `fakelib/` is
  recomposed, and existing caches are not refreshed by the update.

### Mounting, like Kraken Mount

- Finds games on the internal SSD, the M.2 drive and USB drives, registers them on the home screen and
  mounts them when they start: debug FPKG (`.pkg`) and game folders, unpacked or packed with zstd or
  LZ4.
- A cache per game, ampr-emu-ng, the DLC and PlayGo emulators, backports, moved games, removing the
  ones that are gone, ejecting a USB drive, the notifications and the settings, as in Kraken Mount.
- Games that start an `*.elf` on exit, the page coming back by itself after rest mode, the icon on
  FW 12+, unexpected closes with their report, and the console fonts inside the game.

### Playing from the `.p5z`

- A MaxPack `.p5z` in a scan root shows up as one more game, without installing it: only its loose
  files are extracted to the internal SSD, and the volumes are read from the `.p5z` itself.
- Damaged files and games that do not fit are reported with a clear message instead of failing
  silently.
- It runs with our own build of ampr-emu-ng (`v0.5.1-maxpack.1`), the only one that knows this mode.

### The installer

- The Install tab installs `.p5z` files, game folders and ShadowMountPlus images, with a space check,
  resume, verify, replace with confirmation and uninstall.
- "Installer only" mode while ShadowMountPlus or Kraken Mount is running, and adoption of the games
  they registered, without duplicates. Nothing is written in their data folders.

### The page

- Play from a game's sheet (from a phone too), search, a drive filter, hiding games from the library,
  "Rebuild cache" disabled until it ends, "Excluded paths", and "MaxPack libraries at launch" per game.
- "Copy report" gives a text for an issue with the firmware, the last unexpected close and a row for
  the [compatibility list](docs/compatibility.md).
- The interface and the notices come in the console's language.
- Protections: it never registers or mounts a title installed on the console, never scans system or
  data folders, and port 8095 answers only the page opened at the console's IP (or `localhost`).

### Self-update

- At start MaxPack looks at the latest release of this repository and the page offers it; **Update**
  downloads `maxpack.elf`, checks it against the release's `SHA256SUMS` and hands the port over to the
  new copy.
- Nothing is downloaded or installed until Settings > "Check secure connections" has passed once on the
  console: it must refuse an untrusted root, a wrong host and an expired certificate, and still reach
  badssl.com and GitHub.
- Each release carries a `payloads.json` catalog for
  [ps5-payload-manager](https://github.com/itsPLK/ps5-payload-manager).

### Credits

[quer3q](https://github.com/quer3q) (Kraken Mount, ampr-emu-ng, ps5-dump-forge),
[drakmor](https://github.com/drakmor) (ShadowMountPlus, dlc_emu, pgo_stub) and the
[ps5-payload-sdk](https://github.com/ps5-payload-dev/sdk) authors. See the README and
`THIRD_PARTY_NOTICES`.

### Legal

MaxPack is for backups of games you own. It includes no games, firmware, keys or other copyrighted
content, does not help to obtain them and does not bypass encryption, keys or DRM; piracy is not
supported. It is provided "as is", without warranty, under the GPL-3.0-or-later: use it at your own
risk. The authors are not responsible for data loss, lost saves, damage to the console or storage,
bans or any other problem. MaxPack is not affiliated with or endorsed by Sony Interactive
Entertainment. Full text: [Legal and disclaimer](README.md#legal-and-disclaimer).
