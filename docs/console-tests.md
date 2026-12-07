# Console tests

A checklist for testing MaxPack on a PS5, like phase 2's P1-P5. It goes in parts; each says what to do
and what should happen. Tick each box as you check it and note the firmware.

Where to look:
- the log, `/data/maxpack/maxpack.log` (also on the page, at the bottom);
- the state, `http://<console-ip>:8095/api/state`: the fields `waiting`, `games` (with
  `kind == "p5z"` for a `.p5z`, and `error_code` and `missing_bytes` if it does not fit; `hidden`,
  `crash` and `rebuild_queued`; `verified` for a `.p5z`), `images` and `unplayable` (the `.p5z` files that cannot
  be played), `verify` (a verify on the console, section 12), `receive` and `pairing` (a game from the PC, 13), and the
  `.exfat` images (section 14: `kind == "exfat"`, `image`, `held_by`, and `code` and `detail` in `images`; section
  15: `receive.failed_check` and, in `verified`, `kind == "exfat_sha256"` for an image checked by its whole file; section
  16: the same for `.ffpkg` images, `kind == "ffpkg"` and the code `not_ufs2`; section 17: for `.ffpfs` and `.ffpfsc`
  images, `kind == "ffpfs"` or `"ffpfsc"` and the codes `not_pfs` and `not_pfsc`);
- a game's report, `http://<console-ip>:8095/api/report/<TITLE_ID>` (section 7);
- the installer's state, `http://<console-ip>:8095/api/inst/state`: `job`, `pending`, `installed`
  and `last`;
- the console's notices.

> Work on copies. First save `/data/krakenmount` and `/data/shadowmount` over FTP: MaxPack must not
> touch them, and this way you can compare.

## 0. Before anything

- [ ] **0.0. Without the phase-2 `maxpack.elf`.**
  - Remove the phase-2 `maxpack.elf` from every autoload list (the loader's, etaHEN's or kstuff's) and
    restart the console. It has the same name and uses the same port 8095, but it does not know how to
    hand the port over to a new copy.
  - Expected: when you send this MaxPack, the notice "MaxPack: port 8095 busy, not started. ..." does
    not appear, and the page opens at `http://<console-ip>:8095`.
  - If that notice appears, the phase-2 one (or another copy) is still running: restart without it and
    start over. Do not go on with it running: whatever you saw on port 8095 would be its.
- [ ] **0.1. The original Kraken Mount works on your firmware with a MaxPack game.**
  - Copy a game packed with `maxpack pack` (a folder with `ampr_zstd.index`) to
    `/data/homebrew/<TITLE_ID>` (or to `homebrew/` on a USB drive).
  - Start only the original Kraken Mount (quer3q's, 0.3.1), with neither ShadowMountPlus nor MaxPack.
  - Expected: the game shows up in the menu, starts, the notice "ampr-emu-ng: v... (zstd) running"
    appears, it loads and saves a game.
  - If this fails, nothing else is worth doing: stop, and note the firmware and Kraken Mount's log.
- [ ] **0.2. Close Kraken Mount** from its page (Stop) before going on.

## B. Base (normal mode)

What Kraken Mount does, with MaxPack alone (neither ShadowMountPlus nor Kraken Mount running). Prepare
one game of each kind of source: an unpacked folder, one packed with zstd, one with LZ4 and an FPKG
(`.pkg`).

- [ ] **B.1. Launch and exit ten times with each kind of source.**
  - With each of the four games: launch it, wait for it to load, exit to the menu, and so ten times.
  - Expected, every time: in the log, `<TID> overlay MOUNTED` at launch and `<TID> cleanup done` on
    exit; the console does not hang or shut down, and the game starts again.
  - Note which game and which time if anything fails.
- [ ] **B.2. On exit, nothing forced.** In B.1's log, look for `(MNT_FORCE)` or `cleanup done after
  MNT_FORCE`.
  - Expected: none appears.
  - If one does: a layer stayed busy and MaxPack removed it by force. Note the game, the kind of
    source, the firmware and the log lines of that `<TID>` from `overlay MOUNTED` to `cleanup done`;
    repeat that game five more times. If the console hangs on exit, stop here and keep `maxpack.log`.
- [ ] **B.3. The ampr-emu-ng notice.**
  - Launch the zstd game.
  - Expected: the notice says "ampr-emu-ng: v0.5.1 (zstd) running", **without** `-beta`; with the LZ4
    one, "(lz4)". In Settings, ampr-emu-ng shows as bundled, version `v0.5.1-maxpack.2` (`v0.5.1-maxpack.1`
    in a 1.0.1 build or older). The notice says v0.5.1 with both: it is upstream's version, which every MaxPack
    build keeps; Settings shows which build it is.
  - This build has no `-beta` (the one on `main`, the stage-1 one, did: `v0.5.0-beta.a52648f`;
    `a52648f` is `ecae2ff` in ampr-emu-ng's public history). If
    `-beta` or another version appears, it is not this branch's: look at
    `/data/maxpack/ampr/libSceAmpr.sprx` and `/data/maxpack/ampr.bundled`, and note it.
- [ ] **B.4. The DLC and PlayGo emulators.**
  - With "Add the bundled DLC (dlc_emu) and PlayGo (pgo_stub) emulators when a game needs them and has
    none" on, launch a game with DLC in `/user/addcont/<TID>` and no emulator of its own. Expected: the
    DLC shows up in the game.
  - A game that uses PlayGo: its sheet shows "PlayGo stub", and the game does not ask to finish the
    download. Turn it off and launch again. Expected: in the log, `<TID>: PlayGo stub off`, and the
    cache is rebuilt without it (`fakelib: PlayGo stub off`).
- [ ] **B.5. Backports.** Put a backport in `<root>/backports/<TID>` of a folder game. Expected: the
  game starts with the backport applied (the backport's version), and in `/api/state` its `backport`
  is that folder.
- [ ] **B.6. A moved game.** Move a folder game from `/data/homebrew` to `homebrew/` on a USB drive.
  Expected: the notice "<game> moved to <path>" (without rebuilding the cache) and the game starts from
  the USB drive.
- [ ] **B.7. Removing the ones that disappear, after 300 s.**
  - With "Remove a game from the home screen when its source is missing" on, take a game's folder out
    of the scanned roots (for example to `/data/aside`; inside a root it would count as moved) or
    unplug the USB drive that holds it.
  - Expected: after 300 s (`auto_remove_delay_seconds`), `<TID>: source <path> missing for N s,
    removed from the home screen`, and the game leaves the menu. Before that it stays in the menu.
  - Put the folder back: the game is registered again on the next pass.
- [ ] **B.8. Eject a USB drive.** In the library, Unmount (the ⏏ icon) on the USB drive's pill. Expected:
  "USB 1 unmounted. You can disconnect it now.", its games leave the library, and they come back when
  you plug it in again.
- [ ] **B.9. The language of the notices.** Change the console's language to English and then to
  another one (for example Spanish), and cause a notice each time (for example "Rebuild cache" on a
  game). Expected: the notice comes in the console's language.
- [ ] **B.10. Settings.**
  - Change the scan interval and press "Save". Expected: "Saved.", and when you reopen Settings it is
    still changed; `/data/maxpack/config.toml` has it.
  - Put `/system_ex/app` (or `/`) in "Scan paths" and press "Save". Expected: "Save failed: MaxPack
    never scans /system_ex/app: ...", and `config.toml` does not change.
  - In Settings, "About" names MaxPack, Kraken Mount (quer3q), ampr-emu-ng, ShadowMountPlus, dlc_emu,
    pgo_stub, ps5-payload-sdk, ps5upload, zstd, zlib, LZ4, GPL-3.0-or-later and "no warranty".
- [ ] **B.11. Start from the MaxPack tile.** Stop MaxPack from its page ("Stop MaxPack") and open the
  MaxPack tile (`MXPK00001`) on the home screen.
  - Expected: the page comes up at once (the saved one), says "Starting MaxPack..." and in a few
    seconds it works: the loader started `/data/maxpack/maxpack.elf`.
  - If it says "maxpack.elf is not saved yet", send the ELF to port 9021 once and repeat.
- [ ] **B.12. A dumped game whose TITLE_ID is installed on the console.**
  - Put in `/data/homebrew/<TITLE_ID>` the dumped folder of a game you also have installed (from the
    store or from a disc, or an FPKG installed from the debug settings).
  - Expected:
    - in the library it shows with "Error", and its sheet says "This title is installed on the console
      (/user/app/<TITLE_ID>/app.pkg): MaxPack does not register or mount this copy...";
    - in the log, once, `<TITLE_ID> (<path>): an installed copy of this title exists (...): MaxPack
      does not register or mount this copy`;
    - the installed game stays as it was: its tile, and launching it starts the installed one, with no
      `overlay MOUNTED` for that `<TITLE_ID>` in the log.
  - Remove the folder when done.
- [ ] **B.12b. A `.pkg` installed from the debug settings while MaxPack runs.**
  - With MaxPack running and a small game's `.pkg` in the root of an exFAT USB drive, wait until MaxPack shows it in
    the library, then install it from Debug Settings › Game › Package Installer (say yes if it asks to overwrite).
  - Expected: within a few seconds the log says, once, `<TITLE_ID> (/mnt/usb0/<name>.pkg): an installed copy of this
    title exists (...)`, then `<TITLE_ID>: an installed copy exists: unmounted /system_ex/app/<TITLE_ID> (nullfs of
    /data/maxpack/caches/<TITLE_ID>)`. When the install ends, the installed game starts from its tile, and the
    library shows the `.pkg` with "This title is installed on the console".
  - Repeat with the install started within a few seconds of starting MaxPack (MaxPack still preparing its games). The
    log may also say `<TITLE_ID>: an installed copy exists: removed the staged /user/app/<TITLE_ID>/sce_sys`, or that
    it was left as it is because it is not the one MaxPack staged. Either way the installed game starts.
  - With a game folder that another loader (ShadowMountPlus, say) has mounted and that is also installed: MaxPack
    leaves that loader's mount alone (no `unmounted` line for it).
- [ ] **B.13. Another website cannot touch MaxPack.** From a PC on the same network:
  - `curl -i -X POST -H "Origin: http://example.com" http://<console-ip>:8095/api/rescan`.
    Expected: `403` and "MaxPack: request refused: it did not come from the MaxPack page."
  - `curl -i -H "Host: ps5.example" http://<console-ip>:8095/api/state`. Expected: `403` and
    "MaxPack: open this page at the console's IP address (http://<PS5 IP>:8095), not by a name."
  - `curl -i -X POST http://<console-ip>:8095/api/rescan` (no `Origin`). Expected: `204`.
  - In the log, `web: refused ...` (one line a minute at most).

## 1. Imported roots (the first time)

- [ ] **1.1. With scan paths of their own in the other mounters.**
  - Prepare:
    - a `scanpath` of its own in `/data/krakenmount/config.toml`, for example `/mnt/usb0/games`;
    - a `path=` line in the `[scan]` section of `/data/shadowmount/config.ini`;
    - a game's folder in `/data/shadowmount/manual.lst`, outside the usual roots.
  - Delete `/data/maxpack/config.toml` (or use a console where MaxPack has not run) and start MaxPack.
  - Expected:
    - in the log, `config: first start: imported N scan root(s) from the other mounters: [...]` with
      those paths (from `manual.lst`, the game's **parent** folder);
    - `config.toml` has `scanpath` with the usual roots first (of every drive, plugged in or not) and
      then the imported ones;
    - the games of those paths show up, and also those in `/data/homebrew` and on the USB drive.
- [ ] **1.2. Without scan paths of their own.**
  - Delete `config.toml` and start MaxPack on a console with no scan paths of their own in the other
    mounters.
  - Expected:
    - `imported 0 scan roots` in the log;
    - `config.toml` with no `scanpath` line (only the commented example);
    - a USB drive plugged in afterwards is scanned.
- [ ] **1.3. Only the first time.** Change the other mounter's `scanpath` and restart MaxPack.
  Expected: `config.toml` does not change.
- [ ] **1.4. A USB drive plugged in later, with imported roots.** With 1.1's `config.toml`, plug in a
  USB drive that was not there at start. Expected: its `homebrew/` and `etaHEN/games` are scanned.
- [ ] **1.5. The others' files that cannot be read or are garbage.** Try each case separately,
  deleting `config.toml` before starting MaxPack:
  - a `/data/shadowmount/config.ini` with random bytes (for example a renamed image);
  - a `/data/krakenmount/config.toml` over 256 KiB;
  - a folder called `/data/shadowmount/manual.lst`.
  - Expected:
    - MaxPack starts in a few seconds, without hanging;
    - the big file gives `config: first start: <path>: N bytes, over 262144; skipped`, and the folder,
      `not a regular file; skipped`;
    - the garbage adds no roots;
    - the games of the usual roots show up all the same.
- [ ] **1.6. A root inside another mounter's data.**
  - Add `"/data/krakenmount/caches"` by hand to the `scanpath` of `/data/maxpack/config.toml`.
  - Expected:
    - once in the log, `scan root /data/krakenmount/caches is inside another mounter's data folder:
      not scanned (MaxPack never writes there)`;
    - no game from that folder shows up in the library.
  - Remove the line when done.
- [ ] **1.7. Nothing written in the others.** When you finish this list, compare `/data/krakenmount`
  and `/data/shadowmount` over FTP with the copy from the start. Expected: the same files, sizes and
  dates.

## 2. Another mounter

- [ ] **2.1. ShadowMountPlus started first.** Start ShadowMountPlus and then MaxPack.
  - Expected:
    - the notice "MaxPack: ShadowMount+ is running; waiting for it to stop";
    - MaxPack's page opens and says so;
    - `waiting` is `"other:shadowmountplus.elf"`;
    - in the log, `shadowmountplus.elf is running: no scan, build, register or new overlay`;
    - MaxPack registers and mounts nothing meanwhile.
- [ ] **2.2. ShadowMountPlus closes.**
  - Expected, 2 to 4 s later (MaxPack has to see it closed twice, 2 s apart):
    - the notice "MaxPack: ShadowMount+ stopped; MaxPack mounts games again";
    - `waiting` is `null`;
    - the games are mounted on the next pass.
- [ ] **2.3. ShadowMountPlus started later.**
  - With MaxPack mounting, start ShadowMountPlus.
  - Expected:
    - within about 2 s, the notice and `waiting` as in 2.1;
    - if it was building, `pass stopped before <TID>` in the log and nothing else is built.
  - Launch a MaxPack game. Expected: `[launch] <TID> other:shadowmountplus.elf: not overlaying this
    launch` and no `overlay MOUNTED`.
- [ ] **2.4. A long build when the other one starts.**
  - Put a new FPKG (with no MaxPack cache yet), wait for the game to show as "Building" and start
    ShadowMountPlus before it ends.
  - Expected:
    - when the build ends, `<TID>: built; not registered while another mounter runs` in the log;
    - the game stays in `pending` in `games`, neither registered nor mounted;
    - when ShadowMountPlus closes, the next pass registers and mounts it, without building it again.
- [ ] **2.5. ShadowMountPlus running for 10 minutes.**
  - With ShadowMountPlus running, leave MaxPack for 10 minutes without touching anything.
  - Expected:
    - `waiting` stays at `"other:shadowmountplus.elf"` the whole time;
    - no "mounts games again" notice;
    - in the log of those 10 minutes, no `nullfs`, `registered`, `overlay MOUNTED` or
      `is gone; mounting again` line.
  - If `process list unreadable` appears, note it: the state stays as it was and it must not mount.
- [ ] **2.6. A MaxPack game running when the other one starts.**
  - Launch a game with MaxPack (in the log, `overlay MOUNTED`), start ShadowMountPlus and exit the
    game.
  - Expected: `overlay UNMOUNTED` and `cleanup done` as always, and the console does not hang.
  - Repeat it ten times.
- [ ] **2.7. The other one closes with a game of its own running.**
  - Launch a game with ShadowMountPlus and, with the game open, close ShadowMountPlus.
  - Expected:
    - if MaxPack already had a cache of that game: `not overlaying this launch` at launch, and MaxPack
      does not touch its mount until you exit the game (`paused` in `/api/state`);
    - if it did not: the title ends in error with `unmount /system_ex/app/<TID>, a nullfs of <path>
      (title running?)`, with nothing forced and not repeated on every pass (see 3.4);
    - exiting the game does not hang the console.
- [ ] **2.8. Kraken Mount started later, both ways.**
  - Start the original Kraken Mount from its menu tile. Close it, and start it again by sending its
    ELF to the loader with `nc <console-ip> 9021 < kraken-mount.elf`.
  - Expected in both cases:
    - the notice "MaxPack: Kraken Mount is running; MaxPack mounts no games until it stops";
    - `waiting` is `"other:kraken-mount.elf"`;
    - the page's banner names `kraken-mount.elf`.
  - If it does not detect it in either, note how you started it and, if you can see it, the name of its
    process.
  - Close it from its page (Stop). Expected: the notice "MaxPack: Kraken Mount stopped; MaxPack mounts
    games again" and MaxPack mounts again.
- [ ] **2.9. With the other one running, MaxPack's page responds.**
  - The library, the settings and the log can be seen.
  - Deleting a game or ejecting a USB drive from MaxPack answers "another mounter is running (...):
    MaxPack touches no game mount until it stops", and nothing is unmounted or deleted.
  - "Rebuild cache", "Rebuild all" and "Purge cache" are queued until the other one closes.
- [ ] **2.10. kstuff stops answering mid-session** (only if you can cause it, for example if your
  kstuff dies after rest mode).
  - Expected:
    - a kstuff notice and `waiting` is `"kstuff"`;
    - nothing new is mounted or built;
    - when kstuff is back, in the log `kstuff: ready; mounting`, and MaxPack goes on.

## 3. Adopting ShadowMountPlus and Kraken Mount games

- [ ] **3.1. ShadowMountPlus games, after a restart.**
  - With several folder games registered by ShadowMountPlus, restart the console and start only
    MaxPack.
  - Expected:
    - each game shows up **only once** in the menu;
    - `/data/maxpack/caches/<TID>` is created (for a folder, only `fakelib`);
    - the game starts with `overlay MOUNTED` in the log.
- [ ] **3.2. ShadowMountPlus games, in the same session.**
  - ShadowMountPlus mounted its games; close it and start MaxPack, without restarting.
  - Expected:
    - a folder game from the same path keeps its mount;
    - one with another source gives `/system_ex/app/<TID> is a nullfs of <its path> (not ours, or
      stale); unmounting it` and MaxPack's is mounted;
    - no duplicates in the menu.
- [ ] **3.3. Kraken Mount games, in the same session.**
  - With FPKG and folder games registered by Kraken Mount, close it and start MaxPack.
  - Expected:
    - an **FPKG**: its nullfs of `/data/krakenmount/caches/<TID>` gives `... is a nullfs of
      /data/krakenmount/caches/<TID> (not ours, or stale); unmounting it`, and the one of
      `/data/maxpack/caches/<TID>` is mounted; it is extracted again the first time;
    - a **folder** game: both mount the same folder, so its mount is **kept** (no "unmounting it");
      MaxPack only creates its `fakelib`;
    - no duplicates in the menu;
    - the games start.
- [ ] **3.4. A mount that cannot be removed.**
  - If another mounter's game is still running when MaxPack adopts it, the title ends in error. The
    reason says `unmount /system_ex/app/<TID>, a nullfs of <path> (title running?)`.
  - Expected:
    - it is never forced;
    - the error is not repeated on every pass;
    - after you exit the game, "Rebuild cache" on the page (or restarting MaxPack) fixes it.
- [ ] **3.5. ShadowMountPlus images.**
  - Put `Game [PPSA01234].exfat` and a dummy `other.ffpkg` (any file that is not a UFS2 image, for example a few
    zero bytes) in `/data/homebrew` and in
    `/mnt/usb0/homebrew/<subfolder>/`. A direct subfolder of the USB root does not count: MaxPack does
    not go below a drive's root.
  - Expected:
    - MaxPack does not mount the dummy `other.ffpkg`: `/api/state` lists it in `images` as
      `{"path", "kind": "ffpkg", "code": "not_ufs2", "detail": ...}`, with its detail (for example
      "not a UFS2 image (shorter than its superblock)") and no `title_id`; a real UFS2 `.ffpkg` is mounted and played
      instead (section 16);
    - `Game [PPSA01234].exfat` is listed in `images` as `{"path", "kind": "exfat", "title_id": "PPSA01234"}` only
      while MaxPack does not play it;
    - a game that ShadowMountPlus mounted from an image stays as it was.
- [ ] **3.6. A game that goes from folder to image is not removed.**
  - With a folder game already mounted by MaxPack, replace the folder with
    `Game [<its TITLE_ID>].exfat` in the same root.
  - Expected: after `auto_remove_delay_seconds` (300 s by default), the game **stays** in the menu.
    `removed from the home screen` does not appear for that title.

## 4. Going back to Kraken Mount and to ShadowMountPlus

- [ ] **4.1. Back to Kraken Mount.** Stop MaxPack from its page ("Stop MaxPack") and start the
  original Kraken Mount. Expected: its games show up and start as before, with its cache and its
  settings intact.
- [ ] **4.2. Back to ShadowMountPlus.** The same with ShadowMountPlus.
- [ ] **4.3. And to MaxPack again.** Expected: it adopts again without duplicates, as in 3.1.

## 5. The installer (Install tab)

Prepare on a USB drive a `.p5z` made with `maxpack pack --p5z` and a `.exfat` image of another game,
both in a folder of their own on the drive, for example `/mnt/usb0/install/`: not in the root nor in
`homebrew/` or `etaHEN/games/`. Since stage 2, a `.p5z` in a folder that is scanned (a USB drive's
root is a scan root by default) is already a game: MaxPack builds its cache and registers it before you
install it, and this section does not test that (section 6 does). MaxPack does not scan below a
drive's root, and the Install tab looks one level further down, so it finds them all the same. At
start the log says `installer: ready in N ms (MaxPack engine 5463d7506c3e37fb4956604a28b705460d1e2b0e,
runtime ampr-emu-ng v0.5.1-maxpack.2 720048 bytes)`; a 1.0.1 build or older says engine `e8de15a...` and
runtime `v0.5.1-maxpack.1 716176 bytes`, and a build from before the repositories were public `e9e0ec4`.

- [ ] **5.1. Install a `.p5z` and a `.exfat` as they are.**
  - In Install both show under "Games to install": the `.p5z` with its icon, what it saves and what it
    will take; the `.exfat` with "copied as is".
  - Install the `.p5z` on the internal storage and, when it ends, the `.exfat` on the USB drive.
  - Expected:
    - progress advances with speed and time left, and at the end "<game> installed.";
    - both show under "Installed with MaxPack" and in `/data/maxpack/installed/<TITLE_ID>.json`;
    - the `.p5z` ends up in `/data/homebrew/<TITLE_ID>` and MaxPack mounts it on its next pass: it
      shows in the menu and starts;
    - the `.exfat` ends up in `homebrew/` on the USB drive and MaxPack does **not** mount it: in
      Install it says "Image: for now it is played with ShadowMountPlus, not mounted by MaxPack." (and
      its "Pending in ShadowMountPlus" if that does not answer), and it shows in the library under
      "ShadowMountPlus images";
    - "Verify" ends in "<game> verified." with `0 damaged`.
- [ ] **5.2. Install with ShadowMountPlus running (installer only).**
  - Start ShadowMountPlus and then MaxPack.
  - Expected:
    - the page's banner says "Another mounter is running (shadowmountplus.elf): MaxPack only installs."
      and that the page is opened in a browser at `http://<PS5-IP>:8095`;
    - MaxPack's tile (`MXPK00001`) is **not** registered: in the log, `tile: not registered while
      another mounter runs`; on FW 12+, `sceAppInstUtilAppInstallAll` is not called;
    - open `http://<PS5-IP>:8095` in the console's browser: Install works;
    - install a folder game with zstd packs: it is registered in ShadowMountPlus with the `fakelib`
      mode notice, as in phase 2, and ShadowMountPlus mounts it;
    - MaxPack mounts nothing meanwhile (`waiting` stays at `"other:shadowmountplus.elf"`).
  - Close ShadowMountPlus. Expected: the tile is registered then (`tile MXPK00001: ...`) and MaxPack
    mounts what was installed.
- [ ] **5.3. Replace.**
  - Copy a folder of the same game by hand to `/data/homebrew/<TITLE_ID>` (or another path the loaders
    scan) and install its `.p5z`.
  - Expected: "Install and replace?" with the path and size of the old copy. "Cancel" touches
    nothing; "Install and replace" installs, verifies and only then deletes the old one. One copy and
    one menu entry are left.
- [ ] **5.4. Resume after removing the USB drive.**
  - Start installing a big game from the USB drive and unplug the drive halfway.
  - Expected: the install fails without hanging MaxPack and shows under "Unfinished installs" with
    what was already copied.
  - Plug the drive in again and press "Resume". Expected: it continues where it stopped (it does not
    start from zero) and finishes as in 5.1.
  - Repeat with "Discard": what was copied is deleted (`/data/maxpack/tmp/<TITLE_ID>` or the drive's
    `maxpack-tmp/`) and it disappears from the list.
- [ ] **5.5. Quit with an install running.**
  - With an install copying, press "Stop" on the page (or send the ELF to the loader again: the new
    copy asks the old one to quit).
  - Expected:
    - in the log, `installer: pausing before quitting` and `installer: paused; ...` in under 3 s; the
      new copy takes port 8095 without `port_busy`;
    - when it starts again, the install shows under "Unfinished installs" and "Resume" finishes it.
- [ ] **5.6. The page from a phone.**
  - Open `http://<PS5-IP>:8095` in the browser of a phone on the same network.
  - Expected: the library, Install and the settings show without scrolling sideways; installing,
    pausing, verifying and uninstalling work just as on the console.
  - Open it with a name instead of the IP (for example your router's name for the console). Expected:
    the whole page is refused with "MaxPack: open this page at the console's IP address ...": only the
    IP (or `localhost`) works. With the IP, and another mounter running, the banner says
    `http://<PS5-IP>:8095`.
- [ ] **5.7. Another mounter starts during an install.**
  - With MaxPack mounting, start installing a big `.p5z` and, halfway through the copy, start
    ShadowMountPlus.
  - Expected:
    - within about 2 s, the installer-only banner and `waiting` = `"other:shadowmountplus.elf"`;
    - the copy **goes on** (the percentage does not stop; nobody pauses it);
    - at the end, "Registering <game> in ShadowMountPlus" and the game is registered in
      ShadowMountPlus, with the `fakelib` mode notice; ShadowMountPlus mounts it;
    - MaxPack mounts nothing of that game meanwhile: in the log, no `nullfs`, `registered` or
      `overlay MOUNTED` line with its TITLE_ID.
  - Close ShadowMountPlus. Expected: MaxPack adopts it as in 3.2, without duplicating it.
- [ ] **5.8. Installer only with Kraken Mount.**
  - Start the original Kraken Mount (as in 2.8) and then MaxPack.
  - Expected:
    - the banner says "Another mounter is running (kraken-mount.elf): MaxPack only installs." with
      `http://<PS5-IP>:8095`, and MaxPack's tile is not registered (as in 5.2);
    - Install works; without ShadowMountPlus, "ShadowMountPlus ... connected" does not show, and an
      installed folder game or `.p5z` does not show "Pending in ShadowMountPlus" (an image does);
    - what was installed in `homebrew/` is picked up by Kraken Mount on its next scan if that root is
      its own (an image is not: only ShadowMountPlus mounts those); MaxPack mounts nothing.
- [ ] **5.9. Quit with a queued job and during an uninstall.** Note what happens: this is how it
  behaves today.
  - Install two games in a row (the second shows "1 more queued") and press "Stop" while the first is
    copying.
    - Expected today: the first is paused and shows under "Unfinished installs" when it starts again.
      The second may start within those 3 s and be left unfinished too (continue it with "Resume"); if
      it never started, it is not kept anywhere and has to be installed again.
  - Uninstall a big game and press "Stop" right away.
    - Expected today: pausing does not stop an uninstall; in the log, `installer: still busy after
      3 s; quitting anyway` and MaxPack quits. When it starts again, the game may still be under
      "Installed with MaxPack" with its folder half deleted: "Uninstall" again finishes it (folder,
      registration and its ShadowMountPlus entry).
- [ ] **5.10. First start without kstuff, and when the tile appears.**
  - With the console freshly on and no kstuff loaded, start MaxPack.
  - Expected:
    - a kstuff notice and, on the page, "Waiting for kstuff: it is not running yet. ..."; Install
      answers (`installer: ready` in the log);
    - no `tile` line yet: the tile waits for kstuff.
  - Load kstuff. Expected: `kstuff: ready; mounting` and then `tile MXPK00001: ...` (registered or
    `up to date`); if another mounter is running at that moment, `tile: not registered while another
    mounter runs`, and the tile arrives when that one closes (5.2).

- [ ] **5.11. Uninstall in normal mode.**
  - With MaxPack mounting (no other mounter), uninstall a game installed with MaxPack that is already
    in the menu (from 5.1).
  - Expected:
    - when it ends, in the log, `<TITLE_ID>: uninstalled by the installer (<folder>): unmounted and
      removed from the home screen`;
    - the game leaves the menu at once, not after 300 s; it leaves the library;
      `/data/maxpack/caches/<TITLE_ID>` is gone;
    - the same with "Remove a game from the home screen when its source is missing" turned off.
- [ ] **5.12. Uninstall or replace with the game open.**
  - Open a MaxPack game. With the game open, in Install press "Uninstall" on an installed game.
  - Expected: "Close the game first.", nothing is deleted, and in the log `installer: /api/uninstall
    refused: a game is running`.
  - The same with "Install and replace" (as in 5.3): "Close the game first." and the old copy stays.
  - Close the game: both work.
- [ ] **5.12b. A long replace with the old copy open.**
  - Start "Install and replace" of a big game and, while it is still copying, open the old copy.
  - Note what happens when the copy ends and when you exit the game. Expected today: the lock is only
    checked when the request arrives and the engine deletes the old copy at the end, so the game's
    files may disappear under it.
  - Note whether the console hangs: that would be a mandatory fix.
- [ ] **5.12c. Uninstall with the game open under ShadowMountPlus (installer only).**
  - With ShadowMountPlus mounting and MaxPack in installer-only mode, open a game installed from an
    engine folder and press "Uninstall" on it.
  - Expected: it is refused with "Close the game first." (in the log `installer: /api/uninstall
    refused: a game is running`) and nothing is deleted. Close the game: now it works.
- [ ] **5.13. Uninstall with another mounter running.**
  - With ShadowMountPlus running (installer only), uninstall a game installed with MaxPack.
  - Expected: the installer removes it from ShadowMountPlus as in phase 2; MaxPack does not touch the
    menu (in the log, `uninstalled by the installer while MaxPack does not mount: its home entry is
    left to the mounter in charge`).

## 6. Playing from the .p5z

A MaxPack `.p5z` (made with `maxpack pack --p5z`) in a scan root is played without installing it:
MaxPack extracts only its loose files to `/data/maxpack/caches/<TITLE_ID>` and reads the volumes from
the `.p5z` itself, mounted read-only at `/app0/p5z` at launch. Use a game of a reasonable size (a few
GB) and, for the space, one whose loose files you know.

MaxPack does not mount while another mounter runs: test **first with ShadowMountPlus closed** (6.11 is
the test with it running).

- [ ] **6.1. The ampr-emu-ng notice.**
  - Copy the `.p5z` to `/data/homebrew` and wait for it to show in the menu; in `/api/state` its
    `kind` is `"p5z"`. Launch it.
  - Expected: the notice says "ampr-emu-ng: v0.5.1 (p5z) running" (no `-beta`); in the log,
    `<TID>: building cache` at the start and `<TID> overlay MOUNTED` at launch; in
    `/data/maxpack/caches/<TID>` there are `maxpack.image`, `p5z/` and `fakelib/`, and the loose
    files, not the volumes. `maxpack.image` is text: `maxpack-image 1`, `p5z/<name>.p5z` and one line
    per volume.
  - If `(zstd)`, `(lz4)` or another mode appears, or none, stop and keep the log.
- [ ] **6.2. A `.p5z` on a USB drive.**
  - Put the `.p5z` in `homebrew/` on a USB drive (or a folder further down) and remove it from
    `/data/homebrew`.
  - Expected: it starts, videos play without stutter, loading and saving a game work, and 10 minutes
    of play without errors. You exit to the menu without a hang; in the log, `cleanup done`.
  - Also expected: `<TID>: building cache` shows only once, not on every pass, even if the console's
    clock is years behind the PC that wrote the USB drive (the cache compares the `.p5z`'s size and
    date with the ones it noted, not with the clock).
- [ ] **6.3. A `.p5z` on the M.2 drive.** The same from `homebrew/` on `/mnt/ext1`. Expected: the same
  as 6.2.
- [ ] **6.4. A `.p5z` on the internal SSD.**
  - Copy it to `/data/homebrew/` (another folder of `/data` does not count: it is a scan root).
  - Expected: the same as 6.2.
- [ ] **6.5. Move it to another drive.**
  - With the cache already built, move the `.p5z` from one drive to another (for example from the USB
    drive to `/data/homebrew`), the same file.
  - Expected: the notice "<game> moved to <path>", and in the log `<TID>: moved <old path> -> <new
    path>; relinking <cache>`, **without** `building cache` or extracting again; the game starts from
    the new drive and its saves and files are still there.
- [ ] **6.6. Replace it with another version.**
  - Replace the `.p5z` with another of the same game (another version, or the same one made again).
  - Expected: in the log, `building cache` again (the cache is rebuilt with the new one's loose
    files), and the game starts with the new version.
- [ ] **6.7. Install it with the Install tab.**
  - In Install, install that `.p5z` on the internal storage.
  - Expected: the folder copy wins, the `.p5z` shows as `duplicate` and the game starts from the
    folder; the cache becomes that of a folder game (only `fakelib/`) and the space of the `.p5z`'s
    loose files is freed: compare `/data`'s free space or `/api/state` (`cache.size`) before and
    after.
  - Uninstall it (Install > Uninstall). Expected: the `.p5z` is the game again and starts.
- [ ] **6.8. A truncated `.p5z`.**
  - Copy a `.p5z` and cut its end off (for example `head -c <half> game.p5z > cut.p5z`), in a scan
    root.
  - Expected:
    - it does not show in the library as a game;
    - on the first pass that sees it, the log says `cannot be read now, tried again next pass: ...` (a
      momentary read failure looks the same) and it does not show in the list yet;
    - on the next pass (about 10 s later, `scan_interval`), with the same reason, it shows under
      ".p5z files that cannot be played", with "Damaged or incomplete"; in `/api/state`, `unplayable`
      lists it with `code` `damaged` and its `detail`;
    - a notice "<file> cannot be played: it is damaged or incomplete", once;
    - the other games stay as they were. Delete the file when done: it disappears from the list.
- [ ] **6.9. No space.**
  - Fill `/data` until it has less than the `.p5z`'s loose files plus 256 MiB, and put the `.p5z`
    (with its cache deleted: "Purge cache").
  - Expected:
    - the game shows with "Error" and its sheet says how much is missing; `/api/state`: `error_code`
      `no_space` and `missing_bytes`;
    - a notice "<game> does not fit on the internal SSD: N GB missing", once;
    - in the log, one `... bytes missing; tried again every pass` line, once per session.
  - Free up space. Expected: without touching anything, on the next pass it is built and the game is
    mounted and starts.
- [ ] **6.10. Exit the game ten times.**
  - Launch the `.p5z` and exit to the menu, ten times.
  - Expected, every time: `overlay MOUNTED` and `cleanup done`, with no `(MNT_FORCE)`, and the console
    does not hang or shut down.
- [ ] **6.11. Another mounter running.**
  - With ShadowMountPlus running, start MaxPack with the `.p5z` in a root.
  - Expected: the "another mounter" notice and `waiting` = `"other:shadowmountplus.elf"`; the `.p5z` is
    neither mounted nor built (no `building cache`, `registered` or `overlay MOUNTED` line of its), and
    the installer keeps working (Install answers).
  - Close ShadowMountPlus. Expected: within 2-4 s MaxPack mounts again and the `.p5z` shows in the
    menu.
- [ ] **6.12. A name with accents, a trademark sign or Japanese.**
  - Rename the `.p5z` the way MaxPack on the PC names it for a title like that, for example
    `Starfall’s Odyssey™ 2 [PPSA01234].p5z` (or `Iron Harbor™ DIRECTOR’S CUT [PPSA00002].p5z`), with the game
    closed.
  - Expected: it is relinked as in 6.5 (`moved ... relinking`, no `building cache`), line 2 of
    `maxpack.image` is `p5z/` and the new name as it is, the notice says "(p5z) running" and the game
    starts. If "ampr-emu-ng: p5z: bad maxpack.image" appears, stop and keep `maxpack.image` and the
    log.
- [ ] **6.13. Speed: the packed folder against the `.p5z`.**
  - Best with a game that, packed, goes over 4 GB: that way its `.p5z` has several volumes (in
    `maxpack.image`, one line per volume, as in 6.1).
  - On the PC, extract the packed folder from that same `.p5z`:
    `maxpack unpack "<game>.p5z" --folder -o "<folder>"`.
  - Both go to the same drive (for example `homebrew/` on the same USB drive), but not at the same
    time: if both are there, the folder wins (as in 6.7).
  - The folder first. When it shows in the menu, time:
    - the first load: from pressing the tile to the game's main menu;
    - loading a save: from choosing the save until you can play.
  - Then take the folder out of the root and put the `.p5z`. When it shows in the menu (in
    `/api/state`, its `kind` is `"p5z"`), time the same, with the same save.
  - Take each measurement three times and note them all, with the drive, the `.p5z`'s size and how
    many volumes it has.
  - Expected: similar times with the folder and with the `.p5z`. If the `.p5z` is clearly slower, note
    the times and keep the log.

## 7. Play, report, hide and what came from Kraken Mount

What came with the `consola-mejoras` branch, with MaxPack alone. Every result worth keeping, also
note it in [`compatibility.md`](compatibility.md) (7.3's report has the row ready).

- [ ] **7.1. Play from the sheet.**
  - Open the page on a phone or a PC (`http://<console-ip>:8095`), open the sheet of a "Ready" game
    and press "Play". Repeat with a folder game, a `.pkg` and a `.p5z`.
  - Expected: the game starts on the console as from its tile; in the log,
    `<TID>: launch from the web UI` and `sceLncUtilLaunchApp: 0x0` (or `0x80940005`, which is also
    fine), and then `overlay MOUNTED` as usual. The sheet says "Starting ... on the console..." and
    "Play" stays off while the game runs.
  - From the PS5's own browser it works too: the console switches to the game.
  - If it does not start: note what the sheet says ("Could not start the game: ...") and the two
    `sceLncUtilLaunchApp` / `sceSystemServiceLaunchApp` lines of the log.
- [ ] **7.2. Play, when it should not.**
  - With a game open, press "Play" on another (or call `POST /api/launch/<TID>` with curl). Expected:
    the button is off; curl gets 409 `a game is running`, and nothing is launched.
  - With a game "Building" or in "Error": the button is off (409 `the game is not ready`).
  - With ShadowMountPlus running: off (409 `MaxPack does not mount now ...`).
  - From another website (a page that does `fetch('http://<ip>:8095/api/launch/<TID>', {method:
    'POST'})`): 403 and `web: refused` in the log; nothing is launched.
- [ ] **7.3. How a game exits, unexpected closes and "Copy report".**
  - Exit a game normally. Expected: the line `[launch] <TID> exit pid=... sandbox=...: exited with N`
    or `: killed by signal N` (the console usually closes the game with a signal), and no "crashed".
  - If a game closes by itself during the tests (or with one you know fails): in the log,
    `<TID>: crashed (eboot.bin, killed by signal 11), dump found at exit` (or `... ms after exit`) and
    the folder `/user/devlog/system/sce_coredumps.0/<TID>_<n>`; in `/data/maxpack/crashes.json`, the
    title with `at`, `process`, `folder` and `status`; on the sheet, the "Last crash" row and the red
    note. It is still there after restarting MaxPack or the console. If there was no dump, the log
    says `no crash dump in ...`.
  - On the sheet, press "Copy report" from the PC or the phone. Expected: "Report copied." and, when
    pasted, the report: MaxPack's version, **the console's firmware** (check it in Settings > System),
    the mounter, the game, source, status, ampr-emu-ng, the PlayGo stub, last crash, the row for
    `compatibility.md` (no game name or title ID in it: format, drive, firmware, MaxPack's version and
    the Fakelib mode, and `?` for the rest) and the last 40 log lines with its `TITLE_ID`.
  - From the PS5's browser: if it cannot copy, the text is shown selected below, to copy by hand.
    Also at `http://<console-ip>:8095/api/report/<TID>`.
  - If the firmware shows as `(unknown: please fill in)`, note it: the console did not give it.
- [ ] **7.4. Hide and show a game.**
  - On a game's sheet, "Hide from the library". Expected: it disappears from the library and the
    counters; next to the search box "Show hidden 1" appears; in `/data/maxpack/config.toml`,
    `hidden = ["<TID>"]`; in the log, `<TID>: hidden in the library`.
  - The game stays on the home screen and starts from its tile (it is still mounted and registered).
  - Press "Show hidden". Expected: it shows dimmed, with "Hidden" on its label; from its sheet,
    "Show in the library" brings it back.
  - Save the Settings with the game hidden and restart MaxPack. Expected: it stays hidden.
- [ ] **7.5. Search and filter by drive.**
  - Type part of a name (lowercase, with no accents) or of a `TITLE_ID` in "Search games". Expected:
    only the matches show; with none, "No games match "...""; Escape clears it.
  - Press a drive's pill (Internal, USB 1). Expected: it turns solid and only that drive's games
    show; another press shows them all. Unmount (⏏) keeps working.
- [ ] **7.6. Rebuild cache, only once.**
  - Press "Rebuild cache" and confirm. Expected: the button stays off while it is queued, while it is
    built and while it is registered, and comes back when the game is "Ready"; in the log, a single
    `rebuild requested`.
- [ ] **7.7. The space before installing.**
  - In Install, pick a game bigger than a drive's free space.
  - Expected: that drive says "Does not fit: ... more needed" in red; if you pick it and press
    "Install", "Not enough space: ... more needed." appears and no copy starts (nothing new in
    `/data/maxpack/tmp/`). On the other drive, if it fits, it installs normally.
- [ ] **7.8. The page after rest mode.**
  - With MaxPack running, put the console in rest mode and wake it (wait a minute in rest mode).
  - Expected: the page answers again within a few seconds without sending the ELF again. If rest mode
    closed the port, in the log `web: accept on port 8095 failed: ...; binding it again` and `web UI
    on port 8095 again`; if it did not close it, nothing. A second copy is not started.
- [ ] **7.9. A game that launches an ELF on exit.**
  - With a `.pkg` (or a `.p5z`) whose game, on exit or from a menu, launches another `*.elf`
    executable (a launcher or a tool inside its folder).
  - Expected: in the cache (`/data/maxpack/caches/<TID>/`) that `*.elf` is there loose (never those in
    a `.pkg`'s `decrypted/`); at launch, `exec pid=... overlay already there` and `/data` and
    `/app0/kraken` (or `/app0/p5z`) are mounted again; the ELF starts and the console does not hang on
    exit.
- [ ] **7.10. The console's fonts inside the game.**
  - Launch any MaxPack game. Expected: in the log, `<TID> sandbox /preinst/common/font MOUNTED:
    /preinst/common/font -> /mnt/sandbox/<TID>_<n>/preinst/common/font` after the `/data` and USB
    lines; on exit, `cleanup done` and the console does not hang.
  - With a homebrew that writes Chinese, Japanese, Arabic or Thai with the system fonts (like
    ProsperoEden): expected, the text shows, with no empty boxes.
  - If MaxPack closes with a game open (a crash) and you load it again: the line `<TID> adopted
    <sandbox>: 1 layer(s), N data mount(s)` counts the fonts too, and exiting the game does not hang.
- [ ] **7.11. Excluded paths.**
  - With a folder game already registered in `/data/homebrew/<folder>`, add that path in Settings >
    "Excluded paths" and save. Expected: in `config.toml`, `exclude = ["/data/homebrew/<folder>"]`; on
    the next pass the game no longer shows in the library (neither as a duplicate nor with an error),
    but it stays on the home screen and starts from its tile; there is no `building cache` for it.
  - Restart the console with the path still excluded. Expected: the tile stays on the home screen,
    but the game no longer starts (MaxPack does not mount `/system_ex/app/<TID>` again for a game it
    does not scan; with a USB drive the same happens when you unplug and plug it in). When you remove
    the path from the excluded ones, the next pass mounts it and it starts again.
  - With the path excluded, press "Purge cache" in Settings. Expected: its cache is deleted and
    `/system_ex/app/<TID>` is unmounted (it is not among the games that are scanned); if it was a
    `.pkg` or a `.p5z`, its tile no longer starts until you remove the path from the excluded ones and
    it is rebuilt.
  - Exclude a folder that has an unreadable subfolder or a damaged `.p5z` inside. Expected: no error
    or notice about what is inside (it is not opened).
  - Type a relative path (`homebrew/x`) and save. Expected: "Save failed" with `exclude: expected an
    absolute path ...`, and nothing changes.
  - Remove the path and save. Expected: the game is back in the library on the next pass.
- [ ] **7.12. A game without MaxPack's libraries.**
  - Open the sheet of an **unpacked** folder game and turn off "MaxPack libraries at launch".
    Expected: in the log, `<TID>: overlay off` and, on the next pass, `<TID>: fakelib: overlay off
    (overlay_off)`; `/data/maxpack/caches/<TID>/fakelib/` is left empty; the sheet says "Runs without
    MaxPack's libraries: ..."; "Copy report" has `MaxPack overlay: off`.
  - Launch the game. Expected: `<TID> empty fakelib, nothing to overlay; not mounting` and no
    `overlay MOUNTED` or `sandbox ... MOUNTED` line for it; the game starts as registered (one that
    needs neither ampr-emu-ng nor the emulators). On exit, the console does not hang.
  - Turn it on again. Expected: `<TID>: overlay on`, `fakelib/` fills up again and at launch
    `overlay MOUNTED` appears as usual.
  - On the sheet of a `.pkg`, a `.p5z` or a zstd or LZ4 folder the switch does not show. With curl,
    `curl -X POST --data off http://<ip>:8095/api/overlay/<TID>` on one of them answers 409 with the
    reason (ampr-emu-ng's pkg or p5z mode, or the packs) and changes nothing.
  - In `/api/state`, each game carries `registered`, `mounted`, `source_present` and `overlay_off`: a
    ready, mounted game shows `registered: true` and `mounted: true`; after unplugging its USB drive,
    `source_present: false` until the pass removes it.
- [ ] **7.13. The fakelib mode of a game.**
  - Take a `.pkg` or `.p5z` game whose dump ships its own `fakelib/` (a backport with one works too). Open its sheet,
    set "Fakelib" to "Off". Expected: in the log, `<TID>: fakelib mode off` and, on the next pass,
    `<TID>: fakelib: mode off (only ampr-emu-ng)` followed by no `fakelib: added` line;
    `/data/maxpack/caches/<TID>/fakelib/` holds only `libSceAmpr.sprx`; `config.toml` has the title id in
    `fakelib_off`; `/api/state` shows
    `"fakelib_mode": "off"`; "Copy report" has `Fakelib mode: off (only ampr-emu-ng)`; if the sheet shows "PlayGo
    stub", it is greyed with a note that it has no effect while Fakelib is Off.
  - Launch it. Expected: `overlay MOUNTED` as usual, and the game reads its files (ampr-emu-ng's line on screen).
    Note whether it gets further than in "Full" (the main menu, past the add-on check).
  - Set it to "Emulators only". Expected: `fakelib: mode emulators (the game's and backport's fakelib not used)`, and
    `fakelib/` holds the bundled emulators the game needs (`fakelib: added ...`) and `libSceAmpr.sprx`, none of the
    dump's own libraries; the title id moved from `fakelib_off` to `fakelib_emulators`.
  - Set it back to "Full". Expected: no `fakelib: mode` line, `fakelib/` as before (the dump's libraries again), the
    title id in neither list. Other games' caches are not refreshed by any of this, nor by the update itself (no
    `refreshing fakelib only` line for them after installing this version).

## 8. The self-update

The secure-connection check and the update notice, with MaxPack alone and the console online. Until
`v1.0.0` is published there is no release to offer: 8.1 and 8.2 are what can be checked before it.

- [ ] **8.1. Check secure connections (it must pass before `v1.0.0` is tagged).**
  - In Settings, press "Check secure connections". Expected, within a minute: "Passed: this console
    refuses forged certificates."; under the row, `untrusted-root.badssl.com`, `wrong.host.badssl.com`
    and `expired.badssl.com` "refused, as expected" with a code (`0x80435060` or similar, maybe with
    `SSL 0x..`), and `badssl.com` and `api.github.com` "connected, as expected (HTTP ...)"; in the log,
    one `tls check:` line per site and `tls check: passed; the self-update is allowed`; in
    `/data/maxpack/tls_check.json`, `"passed":true`.
  - Note the five codes and the line `sceHttpsEnableOption ... failed` if the log has it.
  - If a bad site says "accepted, but it must be refused": the console does not check certificates.
    Stop: report it with the five lines; nothing may be released with the self-update until it is fixed.
  - If a bad site says "failed before the certificate check": note its code. Without internet that is
    expected (the result is "Could not finish" and nothing changes); with internet, the code is one
    `maxpack_logic::tls` does not know yet.
  - Restart MaxPack. Expected: Settings says "Passed on <date>" (the result is kept).
- [ ] **8.2. Nothing is installed before the check passes.**
  - Delete `/data/maxpack/tls_check.json` and restart MaxPack. Expected: Settings says "Not checked
    yet"; `curl -X POST -H 'Content-Type: application/json' --data '{"version":"v9.9.9"}'
    http://<console-ip>:8095/api/self_update` answers 400 `not_offered` (no release offered), and, when a
    newer release is offered, 409 `tls_unchecked` with nothing downloaded (no `update:` download line in
    the log).
  - With a newer release published: the notice says MaxPack checks the console's certificates first and
    its button is "Check secure connections"; once it passes, the notice offers "Update".
- [ ] **8.3. Update (once a release newer than the running one is published).**
  - Press "Update". Expected: the notice says it is downloading and checking against `SHA256SUMS`; in
    the log, `update: v... (N bytes) matches SHA256SUMS and went to elfldr`; the new copy takes port
    8095 and the page reloads with the new version.
  - Start an install in the Install tab and press "Update" while it copies. Expected: "the installer is
    copying a game; try again when it ends.", also when the install starts during the download.

## 9. 1.0.1: the ampr-emu-ng update is checked

With a 1.0.1 build, MaxPack alone and the console online. Since 1.0.1 the ampr-emu-ng update waits for
the secure-connection check and installs `libSceAmpr.sprx` only when it matches the release's
`SHA256SUMS`, as the self-update does. Note what `/data/maxpack/ampr/` holds first: a hand-placed
`libSceAmpr.sprx` is kept by the automatic update and moved to `/data/maxpack/libSceAmpr.sprx.hand`
by "Update ampr-emu-ng now" (it asks first).

> With a build that bundles `v0.5.1-maxpack.2` (section 11) while its release is not published, the latest
> release is the older `v0.5.1-maxpack.1`: "Update ampr-emu-ng now" refuses it ("Update failed: the latest
> release is older than the ampr-emu-ng MaxPack uses now, so nothing was installed: ..."; in the log
> `ampr: update: nothing installed (older): ...`), and 9.2's install does not happen until a newer release
> exists.

- [ ] **9.1. Refused before the secure-connection check.**
  - Delete `/data/maxpack/tls_check.json` and restart MaxPack. Expected: in Settings, under
    ampr-emu-ng, "ampr-emu-ng updates (at start or with this button) stay off until the
    secure-connection check below passes on this console."
  - Press "Update ampr-emu-ng now". Expected: "Update failed: the secure-connection check has not
    passed on this console (Settings > Secure connections).", at once (nothing is downloaded); in the
    log, `ampr: update: nothing installed (tls_unchecked): ...`;
    `/data/maxpack/ampr/libSceAmpr.sprx` and `/data/maxpack/ampr.bundled` unchanged. With curl,
    `curl -X POST http://<console-ip>:8095/api/ampr/update` answers 409 with
    `"code":"tls_unchecked"`.
  - Turn on "Auto-update ampr-emu-ng", save and restart MaxPack. Expected: the same
    `nothing installed (tls_unchecked)` line once at start, and no notice.
- [ ] **9.2. Accepted after it.**
  - Run "Check secure connections" until it says "Passed" (8.1). Expected: the note under ampr-emu-ng
    goes away.
  - Press "Update ampr-emu-ng now". Expected: on the ampr-emu-ng row and in the log,
    `installed ampr-emu-ng v0.5.1-maxpack.1 (716176 bytes, matches SHA256SUMS)` (or the newer release
    with its size), and the notice "ampr-emu-ng v0.5.1-maxpack.1 installed". `v0.5.1-maxpack.1` is
    byte-identical to the bundled copy, so Settings still shows it as bundled.
  - With "Auto-update ampr-emu-ng" on, restart MaxPack. Expected: `ampr: update: latest
    v0.5.1-maxpack.1 skipped (...: installed v0.5.1-maxpack.1 is not older)`.
- [ ] **9.3. A forged `SHA256SUMS` is refused (by the unit tests).**
  - MaxPack takes ampr-emu-ng only from DeLFuS77/ampr-emu-ng's releases on GitHub, with no local file
    or other address it can be pointed at, so a forged, missing or malformed `SHA256SUMS` cannot be
    served to it on the console. Those cases are tested on the PC, and by CI on every push:
    `cargo test -p maxpack-logic ampr` (a good sum, a wrong sum, the debug build's sum on the sprx's
    line, a missing line, a malformed file, a release without `SHA256SUMS`, and the gate closed).
  - The page's side, without a console: `node tools/mock_ui.js --tls passed --ampr-fail checksum`, then
    Settings > "Update ampr-emu-ng now". Expected: "Update failed: the download does not match the
    release's SHA256SUMS: nothing was installed."

## 10. 1.0.2: recommended settings

With a 1.0.2 build on firmware 13.60. The bundled list (`data/recommended.json`, version 2026112501) has two
entries, keyed by a hash of the title id: a game that gets Fakelib **Off** on firmware 13.60 and later (the
"Off game" below), and a game with the notice `long_first_boot` (the "notice game"). To find out whether a
game is in the list, run `node tools/recommended_key.js <TITLE_ID>` on the PC and look for its key in the
file. Keep which games they are in your own notes: this checklist, the issues and the log lines you paste
name no game.

- [ ] **10.1. The list at start.**
  - Restart MaxPack. Expected in the log: `recommended: v2026112501 (2 titles, bundled)`, then
    `recommended: refresh skipped until the next start: the secure connection check has not passed` if 8.1 has
    not passed on this console, or, once it has, `recommended: kept v2026112501 (download is not newer)`
    (`downloaded v<version> (<n> titles)` if a newer list was pushed to `main`).
  - With the check not passed, run "Check secure connections" until it passes. Expected: no `recommended:`
    download line in this run; restart MaxPack: now `kept` (or `downloaded`) as above.
  - Turn off "Download updated recommended settings", save and restart MaxPack. Expected:
    `recommended: refresh off`. Turn it on again.
- [ ] **10.2. A game with a bundled recommendation shows the tag.**
  - First, the Off game must have no setting chosen by hand: it is in none of `fakelib_emulators`,
    `fakelib_off`, `playgo_off` and `manual_settings` in `config.toml`. On a console upgraded from 1.0.1
    where it was set to Off by hand it shows as your choice (no tag): press "Back to the recommended
    setting" in its sheet first (10.4).
  - Expected at the first pass: `<TID>: ...; refreshing fakelib only` and
    `<TID>: fakelib: mode off (only ampr-emu-ng), recommended setting` (no refresh when its `fakelib/` was
    already Off by hand).
  - Open its sheet. Expected: Fakelib shows Off with "Recommended setting" beside it, and no tag beside
    "PlayGo stub" when the sheet shows that switch (the list sets only Fakelib for this game); "Copy report"
    has `Fakelib mode: off (only ampr-emu-ng) (recommended)` and a PlayGo line without `(recommended)`.
  - Start it. Expected: it reaches its menu, as with Off set by hand.
- [ ] **10.3. A hand change wins.**
  - In the Off game's sheet, set Fakelib to Full. Expected: the tags go and "Back to the recommended
    setting" shows, with "Sets Fakelib to "Off"." under it (in the page's language); in the log
    `<TID>: fakelib mode full`, then at the next pass `<TID>: ...; refreshing fakelib only`; in `config.toml`,
    the title in `manual_settings`.
  - Restart MaxPack. Expected: still Full, no tag, the button still there.
- [ ] **10.4. Back to the recommended setting.**
  - Press it. Expected: in the log `<TID>: back to the recommended settings (fakelib mode off, PlayGo stub
    on, recommended)` and, at the next pass, the fakelib refresh with `mode off (only ampr-emu-ng),
    recommended setting`; the tags are back and the button is gone; `config.toml` lists the title in none
    of the four lists.
- [ ] **10.5. The notice at launch.**
  - Open the notice game's sheet. Expected: the notice above its fields, "It can take several minutes to
    start, with a black screen. Wait." in the page's language; no "Recommended setting" tag (the list sets
    neither Fakelib nor PlayGo for it).
  - Start it from the home screen. Expected: at once, a console notification with the same text in the
    console's language; in the log `<TID>: notice long_first_boot`. Wait: the game starts after a few
    minutes. Start it again: the notification shows again. Started with Play from the page: the same.
  - Turn off "System notifications", save, start it again. Expected: no notification, and in the log
    `<TID>: notice long_first_boot not shown (notify off)`. Turn them on again.
- [ ] **10.6. A list that does not check out is never used.**
  - Over FTP (binary mode), put a file with the text `x` as `/data/maxpack/recommended.json` and restart
    MaxPack. Expected: `recommended: cached copy ignored: not JSON: ...`, then
    `recommended: v2026112501 (2 titles, bundled)`, and the Off game still tagged.
  - Replace it with `{"format": 1, "version": 1, "titles": {}}` and restart. Expected:
    `recommended: removed /data/maxpack/recommended.json: v1 is not newer than the bundled v2026112501`, then
    `recommended: v2026112501 (2 titles, bundled)`, and the file is gone (unless that start's refresh downloads a
    list newer than the bundled one, as in 10.1, which writes it again). Restart once more: no `removed` line.
  - A download that is too large, too deep, of the wrong types, with 4097 titles or `"format": 2` cannot be
    served to the console (it takes only the repository's file); those are tested on the PC:
    `cargo test -p maxpack-logic recommended`.

## 11. 1.0.2: a `.p5z` that grew

With a 1.0.2 build, MaxPack alone, a game you already played from its `.p5z` in section 6
(packed with `maxpack pack --p5z`, a few GB, more than one volume if you can) and a MaxPack for the PC
that has `maxpack add` and `maxpack update` (its branch `pc-ampliar`, or the release that brings them). On the PC, `maxpack info <game.p5z>` says how many
times a `.p5z` grew and how much room it does not use. This build carries ampr-emu-ng
`v0.5.1-maxpack.2`, whose launch notice says "v0.5.1" as `v0.5.1-maxpack.1`'s does
(upstream's version): only Settings tells the two apart. Before anything, Settings shows ampr-emu-ng as bundled, `v0.5.1-maxpack.2`; if it says
downloaded or put there by hand, delete `/data/maxpack/ampr/libSceAmpr.sprx` and restart MaxPack.

- [ ] **11.1. A DLC added with `maxpack add`.**
  - On the PC: `maxpack add "<game>.p5z" --dlc "<DLC dump>"` on a copy of that `.p5z` (one with no DLC).
    Copy it to the console in place of the old one (FTP in binary mode, or a USB drive).
  - Expected: `building cache` again (another `.p5z`), and the game shows as ready.
    `/data/maxpack/caches/<TID>/maxpack.image` has one line more per volume the add wrote, after the old
    ones, with the old lines as they were. In the cache, `dlc_emu.ini` and the DLC's folder (`addcont0/`, for
    example).
  - Start it. Expected: "ampr-emu-ng: v0.5.1 (p5z) running", the DLC shows up in the game, 10 minutes of
    play, a save and its load, and `cleanup done` on exit. If "ampr-emu-ng: p5z: ...; packed files not
    served" appears, stop and keep the log, `maxpack.image` and, on the PC, `maxpack info` of the file.
- [ ] **11.2. A new version with `maxpack update`.**
  - On the PC: a `.p5z` of one version of a game and the dump of a newer one (another `contentVersion`),
    then `maxpack update "<game>.p5z" "<newer dump>"`. The files that changed leave room in the old
    volumes, maybe a volume with nothing left in it: that is what this tests.
  - Copy it to the console. Expected: `building cache`; in `/api/state` the game's `version` is the
    new one; `maxpack.image` lists every volume, the old ones too.
  - Start it. Expected: the notice "(p5z) running", the game says it is the new version, the save from the
    old version loads, 10 minutes of play without errors, and `cleanup done`.
  - Grow it once more (a second `maxpack update`, or an add) and test again: the same.
- [ ] **11.3. The installer refuses it.**
  - Put the grown `.p5z` under `/mnt/usb0/install/` (as in section 5) and open Install. Expected: its row says at
    once "This .p5z grew on the PC (a DLC or an update was added to it), so it cannot be installed. ..." in the
    page's language. Pick it and press Install. Expected: the same text in the message, no job starts (the
    installer's state shows none), and nothing is written on the destination drive.
  - Add its path by hand (the path box, Add). Expected: the row it adds says the same.
  - Past the page, with the installer's API (`curl -X POST -H "Content-Type: application/json" --data
    '{"p5z":"<path>","dest":"/data"}' http://<ip>:8095/api/inst/install`): the engine still refuses it when the job
    starts; the Install tab's last result says the same text with the engine's English detail under it, and nothing
    is left on the destination drive.
  - On the PC, `maxpack compact "<game>.p5z" -o "<compact>.p5z"`. Expected: the compact copy installs as in
    5.1 and starts.
  - Grow on the PC the very `.p5z` that compact copy was installed from (`maxpack add` or `maxpack update`
    on that file, in place, so it keeps its `archive_id`), put it back where it was installed from, and press
    Verify on the installed game. Expected: "<game> verified." with `0 damaged` (the installed loose files are
    no longer compared with a `.p5z` that grew; only the folder's packs are checked).
- [ ] **11.4. An older ampr-emu-ng never starts it half-way.**
  - Over FTP (binary mode), put the `libSceAmpr.sprx` of ampr-emu-ng's release `v0.5.1-maxpack.1` in
    `/data/maxpack/ampr/` in place of the bundled one, with no game running. ("Update ampr-emu-ng now" does
    not do it: it refuses a release older than the bundled one, 9.)
  - Expected, at the next pass: in the log `<TID> (...): fakelib refresh: this .p5z grew (index version 2) and
    needs ampr-emu-ng v0.5.1-maxpack.2 or later; ...; rebuilding` (the card says "Building" from then, not
    "Checking"), then the build fails with
    `... not started with it`; the game shows Error and its sheet says "This .p5z grew on the PC ... needs a
    newer ampr-emu-ng ..." in the page's language; `/api/state` has `error_code` `old_ng`; one notice
    "<game> needs a newer ampr-emu-ng: see the game on MaxPack's page"; Play is off.
  - Start its tile from the home screen. Expected: the console refuses to start it (its folder has no game
    files any more); it must never reach the game's own screens.
  - A `.p5z` that never grew (another game, or the compact copy of 11.3) still builds and plays.
  - Delete the file you put there and restart MaxPack. Expected: `ampr: installed bundled ampr-emu-ng
    v0.5.1-maxpack.2`, then `building cache` of the grown game, and it starts.
- [ ] **11.4b. A copy in the middle of a build (optional).**
  - Delete the grown game's cache ("Rebuild cache") so that it builds again, and while the log says
    `building cache` for it (a large `.p5z` on USB gives time), put that `v0.5.1-maxpack.1` file into
    `/data/maxpack/ampr/` over FTP.
  - Expected: the build ends with `... not started with it` (the copy in `fakelib/` is the one checked), or,
    if the file arrived after the copy, the next pass refreshes the fakelib and stops as in 11.4. Never
    "ready" with that file in `/data/maxpack/caches/<TID>/fakelib/`.
- [ ] **11.5. An append cut short on the PC (optional).**
  - On the PC, run `maxpack update` on a copy of a `.p5z` and end the process from the Task Manager
    while it writes: a `<game>.p5z.maxpack-append` file stays next to it. Copy both to the console without
    running MaxPack on the PC first.
  - Expected: the console plays the `.p5z` as it was before that update (the engine reads it through
    that file, and never cuts it), or as it grew if the update had ended before the process was stopped;
    MaxPack on the PC settles it the next time it opens it.
## 12. Verify on the console

With a build of this version, MaxPack alone, and a game you play from its `.p5z` (section 6), on a USB drive,
a few GB and more than one volume if you can. On the PC, make a damaged copy of that `.p5z` for 12.4: copy the
file and, with a hex editor, change one byte somewhere in the middle of it (not in the first or the last MB).
Note for each test the size of the `.p5z`, the time and the MB/s the sheet shows.

- [ ] **12.1. Verify quickly.**
  - Open the game's sheet. Expected: "Verify on the console" with "Verify quickly", "Verify fully" and "Not
    verified on this console yet."
  - Press "Verify quickly". Expected: a bar and "Verifying (volumes and loose files): N %, M MB/s, ..." (about
    the drive's read speed), "Cancel the verify" in place of the buttons; then "Verified quickly on <date>: its
    N volumes and files match." In the log, `<TID>: verify (quick) of <path>` and `<TID>: quick verify of
    <path>: OK in N s: ...`. The date is the console's clock (it may be years behind).
  - Copy report. Expected: a line `Verified on the console: quick, OK on <date> (N volumes and files)`, and no
    file of the game named in it.
  - Stop MaxPack and start it again, and open the sheet. Expected: the same result is still there
    (`/data/maxpack/verified.json`).
- [ ] **12.2. Verify fully.**
  - Press "Verify fully". Expected: first "(volumes and loose files)", then "(unpacking every file)" with its
    own %; much slower. Then "Verified on <date>: all N files match." In the log, the quick line, then
    `<TID>: full verify of <path>: OK in N s: N files OK, 0 failed (M MB checked)`. Note the time of each phase.
  - While it runs, start another game from the home screen (optional). Expected: the verify goes on; note how
    much slower it gets.
- [ ] **12.3. Cancel.**
  - Start "Verify fully" and cancel it during the first phase; again during the second. Expected each time:
    "Cancelling..." then "Verify cancelled." and the earlier result under it; in the log `verify cancelled
    after N s`.
  - Right after, install a game from the Install tab (section 5). Expected: it installs and verifies as
    always (the engine's cancel flag was cleared).
- [ ] **12.4. A damaged copy.**
  - Put the damaged copy in place of the good one (FTP, binary mode) and wait for the library to show it.
    Press "Verify quickly". Expected, in red: "Damaged (verified quickly on <date>): 1 of N volumes and files do
    not match. What fails: ampr_zstd-00N.pak. Repair it on the PC with its repair data (PAR2), or copy it
    again." In the log, `volume ampr_zstd-00N.pak (sha256)`. The report says `quick, damaged on ...; volumes:
    ampr_zstd-00N.pak` and nothing else of the game.
  - Press "Verify fully". Expected: it stops after the first phase with the same result (a damaged copy is not
    unpacked).
  - Put the good copy back. Expected: the sheet says "Not verified on this console yet." (another file).
- [ ] **12.5. What a verify waits for.**
  - With a game started from the home screen (not with MaxPack's Play, which greys the buttons while its game
    runs), press "Verify quickly". Expected: "Close the game first."; the log says which game.
  - With an install running in the Install tab, press it. Expected: "The installer is busy: try again when its
    job ends."
  - While a verify runs: start an install in the Install tab. Expected: "MaxPack is verifying a game file or
    receiving a game from the PC: try again when it ends." Delete the game from its sheet. Expected: refused
    ("the game is being verified"). Unmount the USB drive. Expected: refused, and the log says `eject
    /mnt/usbN: refused: a .p5z or an .exfat on it is being verified`.
  - Open another `.p5z` game's sheet while one verifies. Expected: "Another game file is being verified: <path>." and
    its buttons off.

## 13. Receive from the PC

With a build of this version, MaxPack alone, a PC on the same network with a MaxPack for the PC that has
`maxpack send` (its branch `pc-enviar`, or the release that brings it), the console's IP, and two `.p5z` games: a
small one (a few GB) and a large one (tens of GB), plus the damaged copy of 12.4. Optional: a FAT32 USB drive.
In the commands, `<ip>` is the console's IP and `<code>` the pairing code.

- [ ] **13.1. Off by default.**
  - On the PC: `curl -H "X-MaxPack-Code: 000000" http://<ip>:8095/api/receive/drives`. Expected: 403 and
    `{"error":"receive_off",...}`. `maxpack send` says so too.
- [ ] **13.2. The switch and the code.**
  - On the console (the tile), Settings > "Receive games from the PC": turn it on. Expected: at once, "Pairing
    code" with six digits in large type and "New code".
  - In a browser on the PC, `http://<ip>:8095`, Settings. Expected: the switch is on, and instead of the code
    "For safety, the code shows only on the console's own screen: ...". `http://<ip>:8095/api/state` has
    `"pairing":{"on":true,"code":null,...}`, and `http://<ip>:8095/api/settings` has no code either.
  - Still on the PC: turn the switch off. Expected: it goes off, and stays greyed with "To turn it on, open MaxPack
    in the console's own browser ...". `curl -X POST --data on http://<ip>:8095/api/pairing` and `curl -X POST
    http://<ip>:8095/api/pairing/new` answer 403 `console_only`. Turn it on again from the console: the code is the
    same as before.
  - In `/data/maxpack/config.toml` (FTP): `receive_from_pc = true` and `receive_code`. With `debug` on,
    `http://<ip>:8095/file/data/maxpack/config.toml` answers 404.
- [ ] **13.3. A wrong code.**
  - Run `maxpack send` with a wrong code five times. Expected: a wrong-code answer each time; the sixth answers
    that it is locked for a minute; the log has one line, `receive: <PC address> locked out for 60 s after 5 wrong
    pairing codes in a row` (never a code), and no line per wrong code. After a minute the right code works.
- [ ] **13.4. A send that works.**
  - `maxpack send "<small game>.p5z" <ip> --code <code> --drive usb0`. Expected on the console: a banner on
    every screen, "Receiving <name> from the PC on USB 1: N % (...), M MB/s.", then "Checking <name> as it
    arrived: ...", then "<name> arrived and checks out: the library shows it on its next pass." with Close.
    The PC ends with success. In `/mnt/usb0/homebrew/`: `<name>` and no `.maxpack-recv`. In the log,
    `receive: <name> (...) to ...`, `every byte arrived`, `checks out (...)`. Note the MB/s on both sides.
  - Expected: the game shows up in the library within seconds, its sheet says "Verified quickly on <date>",
    and it plays (section 6).
  - Without `--drive`, and with `--drive internal`: the same, in `/data/homebrew/`.
- [ ] **13.5. A cut, and a restart, in the middle.**
  - Send the large game. Halfway, unplug the PC's network cable (or turn its Wi-Fi off) for 30 s and plug it
    back. Expected: the PC goes on where it was (its retries) and it ends as in 13.4.
  - Send it again to another drive; halfway end the PC's command (Ctrl+C) and run the same command again.
    Expected: it goes on from where it was, not from 0 (the log says `the PC goes on at N`).
  - Once more; halfway stop MaxPack on the console ("Stop MaxPack" in the top bar) and start it from its tile
    (the switch stays on), and run the same command again. Expected: `resuming the file there at N bytes`, N about
    64 MB short of where it stopped (the last 64 MB are sent again), and it ends as in 13.4.
- [ ] **13.6. What a start refuses.**
  - The small game again to the same drive. Expected: the PC says the `.p5z` is already there.
  - A `.p5z` larger than 4 GiB to a FAT32 drive (optional). Expected: refused as FAT32.
  - A `.p5z` larger than a drive's free space. Expected: refused, with how much more is needed (the answer's
    `need`, and `have` 0: nothing of it is there).
  - While an install runs, or a verify of 12 runs. Expected: busy. While a send runs, a second one from
    another PC (or another window) of another game. Expected: busy.
  - While a send runs: the Install tab's Install says "MaxPack is verifying a game file or receiving a game from
    the PC: ..."; "Verify quickly" on a sheet says "A game is arriving from the PC: ..."; unmounting the target
    drive is refused; turning the switch off says "A game is arriving from the PC: stop it first."
- [ ] **13.7. A damaged copy.**
  - Send the damaged copy of 12.4. Expected: "<name> arrived damaged: ampr_zstd-00N.pak do not match. It stays
    as <path>.maxpack-recv: ..." in the banner (in amber), the PC ends with an error naming that volume, and the
    `.maxpack-recv` is there; the library does not list it.
  - Without cancelling, send the good copy with that name. Expected: it starts from 0 (the damaged one is not
    resumed), and it checks out.
  - Send the damaged copy once more (to another drive). In the banner, "Delete what arrived". Expected: it asks
    first, with the path and the size (Cancel keeps it); confirmed, "The receive of <name> was cancelled: ..." and the
    `.maxpack-recv` is gone.
- [ ] **13.8. Stop, Delete, a send the PC leaves, and a new code.**
  - During a send, on the console with the D-pad: from the top bar, Down. Expected: the focus lands on "Stop (keep
    what arrived)", never on "Delete what arrived".
  - Press Stop. Expected: "The receive of <name> is paused: ... stays as <path>. Send it again from the PC ...";
    the PC stops, keeps what arrived and says it was stopped on the console (it does not go on by itself); the
    Install tab installs again. `/api/receive/status?id=...` with the code answers `"state":"paused","reason":"stopped"`.
    Run the same send again. Expected: the log says `going on with its token at N`, exactly where it was (no 64 MB
    back-off), and it ends as in 13.4.
  - During another send, Delete what arrived and confirm. Expected: the PC stops with a "cancelled" answer, the
    `.maxpack-recv` is gone, the log says `cancelled at N of M bytes`.
  - Start a send and end the PC's command (Ctrl+C), or Cancel it in the window, without running it again. Expected
    at once: the banner says the receive is paused, the log says `paused at N of M bytes (the PC stopped the send and
    kept what arrived)`, `/api/receive/status?id=...` answers `"state":"paused","reason":"left"`, and installs,
    verifies and the switch work again; the same send run again goes on with its token, exactly where it was.
  - Start a send and end the PC's process from the Task Manager (or pull its network cable) so it cannot say it left.
    Expected: within 10 minutes the banner says the receive is paused (`nothing from the PC for 10 min` in the log,
    reason `idle`); the same send run again goes on with its token. Settings lists the `.maxpack-recv` under
    "Unfinished games from the PC" with its size; Delete asks first and removes it.
  - Fill a USB drive's free space to less than the game (optional). Expected: the PC is refused with how much is
    missing; if the drive fills during the send, the receive pauses with "the drive is full: N more bytes needed".
  - "New code" in Settings. Expected: the PC's old code is refused, the new one works.
- [ ] **13.9. Delete what a send left, from the PC (the contract's v3 and v3.1).**
  - Start a send of the large game to `usb0` and press Stop on the console halfway. On
    the PC, Delete what arrived (`maxpack send --discard "<large game>.p5z" <ip> --code <code> --drive usb0`, or the
    window's button). Expected: the PC says what it deleted; `/mnt/usb0/homebrew/<name>.maxpack-recv` is gone;
    Settings no longer lists it; the banner goes; the log has one line, `receive: discard of <name> from the PC:
    deleted /mnt/usb0/homebrew/<name>.maxpack-recv (N bytes); this run's receive of it ended`, and never the code.
    The old token's status (`/api/receive/status?id=...` with the code) answers 404 `unknown_id`.
  - The same again. Expected: the PC says nothing of it is on the console (not "deleted"); the log says
    `nothing of it at ...`.
  - Start the send again, Cancel it on the PC (the window's Cancel, or Ctrl+C), then Delete what arrived at once.
    Expected: deleted at once (the PC said it left, so the receive was paused with reason `left`); the log has
    `... (the PC stopped the send and kept what arrived)`, then the discard's one line.
  - Start the send again and end the PC's process from the Task Manager (it cannot say it left), then Delete what
    arrived from another window right away. Expected: the PC says the console is letting go of it and tries again
    (the console answers 409 `busy` with `retry_after`, the seconds until 60 s without data are up); within about
    a minute it is deleted, and the log's line says the receive, with nothing from the PC for about 60 s, was paused
    and ended. With curl the same: `busy` with `retry_after` at first, deleted once 60 s passed with no data.
  - During a send of that game, Delete what arrived from another window. Expected: refused as busy (with
    `retry_after`); the send goes on. Also with the name in another case (curl, `"name":"<NAME IN CAPITALS>.p5z"`):
    busy, and the file is not touched.
  - With curl: `curl -X POST -H "X-MaxPack-Code: <code>" --data '{"name":"../x.p5z"}' http://<ip>:8095/api/receive/discard`
    answers 400 `bad_name`; with `"drive":"usb7"` (nothing there) 404 `no_drive`; with no drive at all it looks on
    the internal drive.
  - A full drive (optional): leave a large send's `.maxpack-recv` on a USB drive, then fill the drive so the rest
    does not fit, and send the same game again. Expected: refused for space with `have` (what is there) and
    `need`, and the PC offers Delete what arrived; it deletes the file although the drive is full, and the drive's
    free space comes back.

## 14. Play .exfat images

With a build of this version and MaxPack alone at first. You need a game packed on the PC as an image, `maxpack pack <dump> --exfat`, and for 14.3 a
mounter that plays images (ShadowMountPlus, "ShadowMount+" on the page; Kraken Mount, 14.10). The page names the
tool that holds an image, and `/api/state` has `kind == "exfat"`, `image`, `held_by` and, in `images`, `code` and
`detail` of the `.exfat` files MaxPack does not play. Note the firmware, the drive and, for each test, the mount's
`lvd type` from the log.

Where to look: the log's lines `<image>: mounted /dev/lvdN on /mnt/maxpack/<name> (exfatfs, read-only, lvd type T
sector S unit 0x10000)`, `<image>: reusing /dev/lvdN on /mnt/maxpack/<name>` and `/mnt/maxpack/<name>: released`.

- [ ] **14.1. An image from MaxPack, on the internal SSD.**
  - Copy an `.exfat` made by `maxpack pack <dump> --exfat` to `/data/homebrew` (over FTP, in binary mode). While it
    arrives it is listed under "Images MaxPack does not play" as pending, or not at all, and nothing is mounted.
  - Expected: once complete and quiet for `stability_wait_seconds`, the game shows up with the EXFAT badge (and under
    the EXFAT chip), Ready. The log has `<image>: mounted /dev/lvdN on /mnt/maxpack/<name> (exfatfs, read-only, lvd
    type 5 ...)` and then the tile appears. `/api/state` has `kind "exfat"`, `image` the file, `path` the game's
    folder under `/mnt/maxpack/` and `held_by null`.
  - Start the game from the tile: it boots, saves and loads, and it plays for 10 minutes.
  - Open its sheet. Expected: Path is the image file, "Mounted at" is `/mnt/maxpack/...`, Type says `EXFAT (.exfat`
    with the packing of the game inside.
- [ ] **14.2. The same image on the M.2 drive in a USB-C enclosure.**
  - First take the copy of 14.1 out of the scan folders: delete it from its sheet (as in 14.5), or move it over FTP
    to a folder MaxPack does not scan, for example a new folder `/data/exfat-test`. Two copies of one game are
    duplicates, and the one on the internal SSD would win, so the drive's copy would never be mounted.
  - Copy it to `homebrew/` of that drive. Expected: the same as 14.1, with `lvd type 0` in the log (type 5 is for
    `/data` and `/user` only), and it plays. If you moved the 14.1 copy, the log also releases its mount
    (`/mnt/maxpack/<name>: released`), and a message may say the game moved to the drive's image; if the copy to the
    drive takes more than 5 minutes, the tile may go meanwhile and comes back with the drive's copy.
  - If you forgot to take the 14.1 copy out: the drive's copy shows as a duplicate, the log has no `lvd type 0` line
    and it does not play. That is expected: take the 14.1 copy out, and within a pass or two the drive's copy is
    mounted and plays.
- [ ] **14.3. An image another tool has mounted.**
  - Use the copy on the USB or M.2 drive from 14.2 (the only copy now; the internal SSD cannot be ejected, and the
    Eject check below needs a drive that can). Stop MaxPack. Start ShadowMountPlus, and let it play that image. Then
    Stop it and start MaxPack again, without a reboot.
  - Expected: the game shows with an error that says "ShadowMount+ has this image mounted ... Restart the console";
    the log says `<TID> (<image>): ShadowMount+ has this image mounted; MaxPack leaves another tool's mounts alone
    (restart the console to play it here)` once; `/api/state` has `status "error"`, `error_code "image_held"` and
    `held_by "ShadowMount+"`; Delete and Rebuild are greyed, and `POST /api/delete/<TID>` with the image's path
    answers 409. Eject of that USB or M.2 drive (the pill's Unmount) refuses, saying which file is mounted by which
    tool, and releases nothing. MaxPack does not attach it a second time and does not release the other tool's mount
    (check the mount in ShadowMountPlus's own page or log), and the title gets no overlay of MaxPack's when it is
    launched from the other tool's tile.
  - Two things are expected here too:
    - Only in the held case, when MaxPack starts again it releases its own mount of that image, left from 14.2: the
      log has `/mnt/maxpack/<name>: released` in that first pass. That mount was MaxPack's, not ShadowMountPlus's.
      In any other case there is no `released` line for it: MaxPack reuses its own mount, and the log has
      `<image>: reusing /dev/lvdN on /mnt/maxpack/<name>`.
    - If ShadowMountPlus released its own mount when it stopped, nobody holds the image any more: MaxPack reuses or
      mounts it and plays it as in 14.2, with no error and no `released` line. The held case cannot be shown this
      way then; note it.
  - Reboot the console and start MaxPack alone. Expected: it plays the image (14.1).
- [ ] **14.4. An image from another tool**, if you have one.
  - An `.exfat` made by Dump Forge, ps5upload or Alembic (or one a ShadowMountPlus user has), in a scan root.
  - Expected: it plays as in 14.1. If it does not, `images` says why (`code` and `detail`), under "Images MaxPack
    does not play".
- [ ] **14.5. Delete.**
  - Delete the image game from its sheet and confirm (the confirmation names the `.exfat` file).
  - Expected: the file is gone from the drive, the tile goes, and the log has `/mnt/maxpack/<name>: released`. Copy the
    same image there again: it mounts again.
- [ ] **14.6. Eject a USB drive with an image game.**
  - With the image of 14.2 mounted, press Unmount on the drive's pill.
  - Expected: the log releases `/mnt/maxpack/<name>` first, then the drive is ejected. Plug it back: it mounts again.
- [ ] **14.7. Restart the payload.**
  - Send the payload again from your loader (no reboot) while an image game is mounted.
  - Expected: the log has `<image>: reusing /dev/lvdN on /mnt/maxpack/<name>` once, and no new `mounted` line for it;
    the game starts. Nothing was released when the old copy quit.
- [ ] **14.8. Unplug the drive under a mounted image.**
  - With the image of 14.2 mounted and no game running, unplug the drive without ejecting it.
  - Expected: within a pass or two the dead mount is released (`/mnt/maxpack/<name>: released`). Plug it back: it mounts again, with a new `mounted` line.
  - Then a quick one: with the image mounted again and no game running, unplug the drive and plug it back within
    20 s.
  - Expected: the next pass makes the mount again. The log has `<image>: changed since it was mounted on
    /mnt/maxpack/<name>; mounting it again` (or `<image>: /mnt/maxpack/<name>: ...; releasing the dead mount`),
    then `/mnt/maxpack/<name>: released` and a new `mounted` line; the game starts from its tile. (If a pass ran
    while the drive was out, it was released as above: fine too.) If no new `mounted` line comes and the game does
    not start, note it, with the log. A replugged drive is told from the old one by the device id among the stamps
    of the mount, so this works only if the console gives the drive a new device id when it comes back: note it if
    the mount is reused (a `reusing` line) while the game does not start.
  - If the drive comes back at another mount point (for example `/mnt/usb1` instead of `/mnt/usb0`), the image is
    at another path. Expected: the old mount is released and the image is mounted again from its new path (a new
    `mounted` line), and the game starts. Note which mount point you had before and after, and the log.
- [ ] **14.9. Images MaxPack does not play.**
  - On a scan drive put these, each with a different name:
    - another format renamed: copy a `.pkg` or a `.p5z` and rename the copy to `<name>.exfat`;
    - one cut short: start an FTP upload of a real `.exfat` and stop it halfway, then leave the half file where it
      is (it must stop growing: it is not a copy still going);
    - one with no game inside, only if you have an exFAT image of other files at hand (optional).
  - Expected: each is listed under "Images MaxPack does not play" with its reason (damaged or cut short, no game, not an
    exFAT image), the same in `/api/state` `images` (`code` and `detail`). An engine refusal shows after the second
    pass; a first read that failed is tried again, and nothing is mounted for any of them.
- [ ] **14.10. Kraken Mount 0.4.2** (optional).
  - The same as 14.3 with Kraken Mount playing the image (`kraken-mount.elf`).
  - Expected: the same, with the page saying "Kraken Mount" has the image.
- [ ] **14.11. Another mounter running.**
  - Start ShadowMountPlus or Kraken Mount while MaxPack runs, with a new image in a scan root.
  - Expected: MaxPack attaches nothing while that mounter runs, as with every other source (the page says MaxPack
    only installs). Both tools mount `.exfat` images themselves, from the same folders, so that mounter may mount the
    new image. After it closes, either is right; note which one you saw:
    - MaxPack mounts the image and plays it (14.1): that mounter did not mount it, or released it when it closed;
    - MaxPack shows it held by that mounter until a reboot (14.3): the error names the tool you started,
      "ShadowMount+" for ShadowMountPlus or "Kraken Mount" for Kraken Mount.
- [ ] **14.12. Upload the same image again by FTP.**
  - While its game is not running, upload the same image again over FTP, to the same path.
  - Expected: it is released while it is written (`/mnt/maxpack/<name>: released`), and mounted again once complete
    (a new `mounted` line); the game starts.
- [ ] **14.13. A mounted image game left idle.**
  - Open the log (`/data/maxpack/maxpack.log`, also on the page, at the bottom) and note its last line. Leave a
    mounted image game idle, with no game running, for three scan passes (`scan_interval_seconds` each, 60 s by
    default: about 3 minutes), then read the log again from that line on.
  - Expected: no line with `released` or `mounted` (`/mnt/maxpack/<name>: released`, `<image>: mounted ...`) for that
    image in those passes: the console itself does not change the image's date, size or device (the stamp of a
    mount holds all three). (If it remounts every pass, note it: the mount's date check would then need a different rule.)

## 15. Receive and verify .exfat images

With a build of this version (Settings > About says 1.2.0), the pairing code (13.2), a PC with MaxPack 1.3.0, which
sends `.exfat` images, and a game packed as an image with `maxpack pack <dump> --exfat`. For 15.6, optionally, an
image of another tool. Note the firmware and the drive. In the commands, `<ip>` is the console's IP and `<code>` the
pairing code. The sheet's lines are on the game's sheet; the log lines are in `/data/maxpack/maxpack.log`.

- [ ] **15.1. Send an image.**
  - Send an image made by `maxpack pack <dump> --exfat` to the internal drive: `maxpack send "<image>.exfat" <ip>
    --code <code>` (or the Console tab of MaxPack on the PC).
  - Expected: the banner "Receiving <name> from the PC ...", then "Checking <name> as it arrived: N %, M MB/s.", then
    "<name> arrived and checks out: ...". The log has `receive: <name>: checks out (the whole file's SHA-256 is the
    PC's, N MB hashed on the CPU's SHA instructions; a game of <TID> inside) in S s in all: now <path>`. If it says
    "with the portable SHA-256 code" instead, note it: the check is then much slower. The game shows up in the library
    and is mounted and played as in 14.1.
  - Write down the MB/s of the send and of the check (the check should be at about the speed of the disk).
- [ ] **15.2. Its sheet.**
  - Open the sent game's sheet. Expected: "Verified on <date>: the whole file matches the SHA-256 it was sent with."
  - Press "Verify quickly". Expected: the same line with a newer date, and the log has `<TID>: SHA-256 of <image>:
    OK in S s (N MB, on the CPU's SHA instructions)`.
  - After the game has been mounted and played (14.1), with its mount still there, press "Verify quickly" again.
    Expected: still "the whole file matches the SHA-256 it was sent with", not the file-by-file line: the SHA-256 the
    PC sent stays with the file through the mount, the scan and a restart of the payload.
- [ ] **15.3. A resume.**
  - Send another image. Halfway press "Stop (keep what arrived)" on the console, then send the same image again.
  - Expected: the PC hashes what is there, goes on where it was (the log has `resuming the file there at N bytes`),
    and it ends as in 15.1: it checks out.
- [ ] **15.4. Verify fully on it.**
  - On the sent game's sheet press "Verify fully".
  - Expected: the quick phase, then the unpacking, and "Verified on <date>: all N files match". The log has `<TID>:
    full verify of <image>: OK in S s: a files OK, 0 failed, 0 skipped (not in the .exfat: only a .p5z keeps them)
    (N MB checked)`.
- [ ] **15.5. The same image copied another way.**
  - Copy the image over FTP (binary mode) to a USB drive under another name, and wait for it to show in the library
    (a game of the same title on another drive is a duplicate: take the other copy out of the scan folders first, as
    in 14.2). Press "Verify quickly" on it.
  - Expected: "Verified quickly on <date>: its N volumes and files match.", and no `mounted` line in the log for that
    check: it reads the file without mounting it. (This copy was not sent, so it has no SHA-256 of its own.)
- [ ] **15.6. Another tool's image, if there is one.**
  - Copied over FTP (it was not sent, and has no `maxpack.sums`): both Verify buttons answer "This .exfat cannot be
    verified: MaxPack did not make it (it has no maxpack.sums) and it was not sent from the PC.", and nothing runs
    (`POST /api/verify/<TID>` answers 409 `not_verifiable`).
  - Sent from the PC with `maxpack send`: both buttons check the whole file against the SHA-256 it was sent with.
- [ ] **15.7. What the console refuses, with `curl.exe` on the PC (no MaxPack needed).**
  - In an empty folder on the PC, make a 1 MiB file with `fsutil file createnew junk.bin 1048576`, and `certutil
    -hashfile junk.bin SHA256` for its SHA-256 (lowercase it). Write these three bodies to files, so that PowerShell
    does not touch their quotes (use 64 zeros, and the SHA-256 of `junk.bin` in lowercase):
    - `start.json`: `{"name":"Junk [PPSA01234].exfat","size":1048576,"drive":"internal"}`
    - `zeros.json`: `{"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}`
    - `right.json`: `{"sha256":"<the lowercase hex of junk.bin>"}`
  - The commands, as they are typed (the first one answers the `id`):
    ```
    curl.exe -s -H "X-MaxPack-Code: <code>" --data-binary "@start.json" http://<ip>:8095/api/receive/start
    curl.exe -s -X PUT -H "X-MaxPack-Code: <code>" --data-binary "@junk.bin" "http://<ip>:8095/api/receive/data?id=<id>&offset=0"
    curl.exe -s -X POST -H "X-MaxPack-Code: <code>" "http://<ip>:8095/api/receive/finish?id=<id>"
    curl.exe -s -H "X-MaxPack-Code: <code>" --data-binary "@zeros.json" "http://<ip>:8095/api/receive/finish?id=<id>"
    ```
  - Expected, in this order:
    - the finish with no body answers 400 `bad_sha256`, and the receive is still there;
    - the finish with `zeros.json` ends in the banner "Junk [PPSA01234].exfat arrived damaged: the whole file does
      not match the SHA-256 MaxPack on the PC sent ...", and `/api/state` has `receive.failed_check` `"sha256"`;
    - start again (`have` is 0: a file that failed its SHA-256 begins from 0), send the PUT again, and finish with
      `right.json`: the banner "Junk [PPSA01234].exfat arrived whole, but it is not a game image MaxPack can play:
      not an exFAT image ...", `receive.failed_check` `"image"`, and the file stays as `<name>.maxpack-recv`;
    - "Delete what arrived" removes the file.
  - A wrong length (optional, with FTP): start and send the PUT as above, then, before the finish, replace
    `/data/homebrew/Junk [PPSA01234].exfat.maxpack-recv` over FTP with a file of 1048000 bytes, and finish with
    `right.json`. Expected: the banner says it arrived but could not be checked, with "the file that arrived is 1048000
    bytes, not 1048576: it is not what the PC sent"; start again: `have` is 0.
  - Could not be read back now (optional, with a USB drive that can be lost; never the internal one): send a large
    image to the USB drive, and unplug the drive when the banner says "Checking <name> as it arrived". Expected: the
    banner says it arrived whole but could not be read back now, and that sent again it goes on from what arrived and is
    checked again. Plug the drive back and send it again: the PC resumes (it does not start from 0), the console
    hashes it again, and it checks out. Then repeat the unplug during the check of the same file twice in a row: the
    second time the banner says it again could not be read back, and the next send starts from 0.
  - Delete what is left of these tests.
- [ ] **15.8. A `.p5z` still arrives as in 13.4,** from MaxPack 1.3.0 for the PC (and from 1.2.0, if it is at hand).
  - Expected: the same banners, the quick verify on arrival, and "Verified quickly on <date>" on its sheet.
- [ ] **15.9. An `.exfat` installed from the Install tab.**
  - Install an `.exfat` from the Install tab.
  - With ShadowMount+ running: ShadowMount+ plays it, and MaxPack mounts nothing.
  - With ShadowMount+ not running: MaxPack plays it, as in 14.1.
- [ ] **15.10. The version.** Settings > About says 1.2.0, and it names ps5upload and LZ4.

## 16. Play, receive and verify .ffpkg images

Nothing in this section has been tried on a console yet: it is the first pass. With a build of this version (Settings > About says 1.2.0-beta.2 or the next one), the pairing code (13.2), MaxPack for the PC with `Convert > To .ffpkg` and the Console tab, a test dump of a game (a plain folder is enough), and, for 16.5, ShadowMountPlus's `mkufs2.sh` (on FreeBSD, or on Linux with `makefs`). The examples use "Copper Vale" and the ids `PPSA01234` and `TEST00001`; use your own test game. Note the firmware (13.60) and each drive. The sheet's lines are on the game's sheet; the log lines are in `/data/maxpack/maxpack.log`; the state is `http://<console-ip>:8095/api/state` (`kind == "ffpkg"`, and `code` `not_ufs2` in `images`).

- [ ] **16.1. An image from MaxPack, copied by FTP.**
  - Make `Copper Vale [PPSA01234].ffpkg` with MaxPack for the PC (`Convert > To .ffpkg`) from the test dump, and copy it to `/data/homebrew/` over FTP (binary mode).
  - Expected: a card with the FFPKG badge (and under the FFPKG chip), Ready. The log has `<image>: mounted /dev/lvdN on /mnt/maxpack/CopperValePPSA01234_<hash> (ufs, read-only, lvd type 5 sector 4096 unit 0x10000)`. `/api/state` has `kind "ffpkg"`, `image` the file and `held_by null`. The game starts and plays.
  - Open its sheet. Expected: Path is the image file, "Mounted at" is `/mnt/maxpack/...`, and the Type says `FFPKG (.ffpkg` (with the packing of the game inside, if packed).
- [ ] **16.2. The same file, sent from the PC.**
  - Delete the game from its sheet (the image goes). Then send the same file from the PC's Console tab to the internal drive (or `maxpack send "Copper Vale [PPSA01234].ffpkg" <ip> --code <code>`).
  - Expected: the PC shows progress, the console's banner says "Checking <name> as it arrived", and the log has `receive: <name>: checks out (the whole file's SHA-256 is the PC's ...)`. The game appears in the library and plays.
  - Write down the MB/s of the send and of the check.
- [ ] **16.3. A restart of the payload.**
  - Send `maxpack.elf` again, with no reboot.
  - Expected: the log has `reusing /dev/lvdN on /mnt/maxpack/...` once, with no new attach (no new `mounted` line); the game still starts.
- [ ] **16.4. Verify, quickly and fully.**
  - On the sent game's sheet press "Verify quickly", then "Verify fully".
  - Expected: quick is "Verified ... the whole file matches the SHA-256 it was sent with" (the `sha256` check: the SHA-256 the PC sent survived the mount and the restart); the log has `<TID>: SHA-256 of <image>: OK in S s ...`. Full is OK with its file counts, and no `mounted` line for either check: the image is read as it is.
- [ ] **16.5. An image from another tool.**
  - Make `Copper Vale [TEST00001].ffpkg` with `mkufs2.sh` from a plain test dump folder, and copy it over FTP to `/data/homebrew/`.
  - Expected: it plays (it is mounted as in 16.1). Press "Verify quickly": it answers that it cannot be verified (`POST /api/verify/<TID>` is 409 `not_verifiable`: no `maxpack.sums`, and it was not sent), and nothing runs.
- [ ] **16.6. An image on a USB drive.**
  - Copy the image of 16.1 to `homebrew/` of a USB drive. If the internal copy is still there, take it out of the scan folders first: two copies of one game are duplicates, and the internal one would win.
  - Expected: the log has `(ufs, read-only, lvd type 7 sector 4096 unit 0x1000)` (when the drive's block size is 1 to 4095 bytes, the sector and the unit are that block size instead: `sector <bsize> unit <bsize>`, which is not a failure); it plays. The pill's Unmount (Eject) releases the image's mount first, and the drive goes.
- [ ] **16.7. A file named `.ffpkg` that is not a UFS2 image.**
  - Rename a `.pkg` to `Renamed [TEST00001].ffpkg` in `/data/homebrew/`.
  - Expected: it is listed under "Images MaxPack does not play" as "Not a UFS2 image", `/api/state` has `code "not_ufs2"` for it, and the log never says it was mounted.
- [ ] **16.7b. The same game as `.exfat` and as `.ffpkg`, side by side.**
  - Put `Copper Vale [PPSA01234].exfat` and `Copper Vale [PPSA01234].ffpkg` (MaxPack for the PC makes both) in `/data/homebrew/`.
  - Expected: two mount points (their names carry the hash of each path), but only one copy plays: the other shows on the page as "Duplicate", `/api/state` lists it among the games with `status "duplicate"`, and the log never says it was mounted (a duplicate is never attached).
- [ ] **16.8. Optional, only if you agree: ShadowMountPlus plays it too.**
  - Stop MaxPack, and start ShadowMountPlus with the image of 16.1.
  - Expected: it plays (that is ShadowMountPlus's own `.ffpkg` support, and the reference of MaxPack's profile). Then restart the console before using MaxPack again, since MaxPack leaves another tool's mounts alone (the game shows as held until then).

## 17. Play, receive and verify .ffpfs and .ffpfsc images

Nothing in this section has been tried on a console yet: it is the first pass.

What you need:
- a build of this version on the console (Settings > About says 1.4.0 or a pre-release of it), and its pairing code (13.2);
- MaxPack for the PC 1.5.0, with `Convert > To .ffpfs`, `Convert > To .ffpfsc` and the Console tab;
- a test dump of a game that has one folder with thousands of files (more than 2,000) in it;
- for 17.5, the file `tests/data/mkpfs_exfat.ffpfsc.gz` of the MaxPack for the PC repository;
- an FTP client set to binary mode, for every copy to the console.

Where to look:
- the sheet's lines are on the game's sheet (press the game's card);
- the log lines are in `/data/maxpack/maxpack.log` (also on the page, at the bottom);
- the state is `http://<console-ip>:8095/api/state`, opened in a browser: find the game by its `title_id` and read its `kind` (`"ffpfs"` or `"ffpfsc"`); a file MaxPack does not play is under `images`, with its `code` (`not_pfs` or `not_pfsc`).

Two words used below. The **scan folders** are the folders MaxPack looks for games in (the `homebrew/` folder of each drive, and those in Settings); a file moved anywhere else, such as `/data/maxpack-test/` (make it over FTP), is no longer seen. Two copies of one game in the scan folders are **duplicates**: only one of them plays, and the other shows as "Duplicate" on the page. The examples use "Copper Vale" and the ids `PPSA01234` and `TEST00001`; use your own test game. Note the firmware (13.60) and each drive.

- [ ] **17.1. An `.ffpfs` from MaxPack, copied by FTP.**
  - With MaxPack for the PC, `Convert > To .ffpfs` of the test dump; copy `Copper Vale [PPSA01234].ffpfs` to `/data/homebrew/` over FTP (binary mode).
  - Expected: a card with the FFPFS badge (and under the FFPFS chip), Ready. The log has `<image>: mounted /dev/lvdN on /mnt/maxpack/CopperValePPSA01234_<hash> (pfs, read-only, lvd type 5 sector 4096 unit 0x10000)`. In `/api/state` the game has `kind "ffpfs"`, `image` the file and `held_by null`. The game starts and plays, and the files of its folder with thousands of files are read (the game does not stop on them).
- [ ] **17.2. An `.ffpfsc`, sent from the PC.**
  - Quit the game of 17.1 first. Then move its `.ffpfs` out of the scan folders (to `/data/maxpack-test/` over FTP), or the two copies are duplicates.
  - With MaxPack for the PC, `Convert > To .ffpfsc` of the same dump; send `Copper Vale [PPSA01234].ffpfsc` from the PC's Console tab to the internal drive (or `maxpack send "Copper Vale [PPSA01234].ffpfsc" <ip> --code <code>`).
  - Expected: the console's log says it checks out (`receive: <name>: checks out (the whole file's SHA-256 is the PC's ...)`), then `<image>: mounted /dev/lvdN on /mnt/maxpack/pfsc/CopperValePPSA01234_<hash> (pfs container, read-only, lvd type 9 sector 4096 unit 0x1000)` and `<image>: mounted /dev/lvdM on /mnt/maxpack/CopperValePPSA01234_<hash> (pfs inside the container, read-only, lvd type 8 sector 4096 unit 0x1000)`. The card has the FFPFSC badge, and the game plays.
  - Write down the MB/s of the send (on the PC's Console tab, and in the console's banner "Receiving <name> from the PC ...: N %, M MB/s") and of the check (the banner "Checking <name> as it arrived: N %, M MB/s").
- [ ] **17.3. A restart of the payload.**
  - Send `maxpack.elf` again, with no reboot.
  - Expected: both mounts are reused (the log has `reusing /dev/lvdN on ...` twice: the container's and the image's inside it), with no new attach (no new `mounted` line); the game still starts.
- [ ] **17.4. Verify, quickly and fully, each of the two.**
  - On the `.ffpfsc` game's sheet press "Verify quickly", then "Verify fully".
  - Then, over FTP, move the `.ffpfsc` to `/data/maxpack-test/` and the `.ffpfs` back to `/data/homebrew/`; once its card is Ready, do the same on the `.ffpfs` game's sheet.
  - Expected: quick is the `sha256` check for the sent `.ffpfsc` ("Verified ... the whole file matches the SHA-256 it was sent with") and the `maxpack.sums` check for the copied `.ffpfs` (each stored file against it); full is OK with its file counts for each. No `mounted` line for any check: the image is read as it is.
- [ ] **17.5. A container of another tool, with an exFAT image inside.**
  - Unpack `tests/data/mkpfs_exfat.ffpfsc.gz` with 7-Zip (right-click > 7-Zip > Extract Here) of the MaxPack for the PC repository (MkPFS's container holding an exFAT image of the made-up game `BREW00000`) and copy `mkpfs_exfat.ffpfsc` to `/data/homebrew/`.
  - Expected: the log has `(pfs container, read-only, lvd type 9 sector 4096 unit 0x1000)`, then `(exfatfs inside the container, read-only, lvd type 0 sector 512 unit 0x10000)`; it is listed as `BREW00000`. Do not launch it: it is not a real game. "Verify quickly" answers that it cannot be verified (`POST /api/verify/BREW00000` is 409 `not_verifiable`: no `maxpack.sums`, and it was not sent), and nothing runs.
- [ ] **17.6. An `.ffpfs` on a USB drive.**
  - Copy the `.ffpfs` to `homebrew/` of a USB drive, then move the internal copy out of the scan folders (to `/data/maxpack-test/`): two copies of one game are duplicates, and the internal one would win.
  - Expected: the log has `(pfs, read-only, lvd type 5 sector 4096 unit 0x1000)` (when the drive's block size is 1 to 4095 bytes, the sector and the unit are that block size instead: `sector <bsize> unit <bsize>`, which is not a failure); it plays. The pill's Unmount (Eject) releases the image's mount first, and the drive goes.
- [ ] **17.7. Delete an `.ffpfsc` game.**
  - Over FTP, take the `.ffpfs` out of the scan folders (from the USB drive too, or leave that drive unplugged) and move the `.ffpfsc` of 17.2 back to `/data/homebrew/`; once its card is Ready, delete the game from its sheet (the image goes).
  - Expected: the log shows the mount of the image inside released first (`/mnt/maxpack/CopperValePPSA01234_<hash>: released`), then the container's (`/mnt/maxpack/pfsc/CopperValePPSA01234_<hash>: released`). Over FTP, the folders `/mnt/maxpack/pfsc/` and `/data/maxpack/image-mounts/pfsc/` have no `CopperValePPSA01234_...` entry any more.
- [ ] **17.8. Files named `.ffpfs` and `.ffpfsc` that are not one.**
  - Rename a `.pkg` to `Renamed [TEST00001].ffpfs` and an `.ffpkg` to `Renamed [TEST00001].ffpfsc` in `/data/homebrew/`.
  - Expected: they are listed under "Images MaxPack does not play" as "Not a PFS image" and "Not a container MaxPack plays", `/api/state` has `code "not_pfs"` and `code "not_pfsc"` for them under `images`, and the log never says they were mounted.
- [ ] **17.9. Optional, only if you agree: ShadowMountPlus with the `.ffpfsc`.**
  - Stop MaxPack, and start ShadowMountPlus instead with the `.ffpfsc` of 17.2.
  - Expected: note whether ShadowMountPlus mounts it (MaxPack's `.ffpfsc` is made to be mounted by ShadowMountPlus; this step only records what happens, whichever way). Then restart the console before using MaxPack again, since MaxPack leaves another tool's mounts alone (the game shows as held until then).

## 18. The new page: screens, Settings in sections and the controller

Nothing in this section has been tried on a console yet: it is the first pass. It needs no game of a new kind: any
game the library already has will do.

What you need:
- a build of this version on the console, and the page open in the console's own browser (the MaxPack tile);
- a phone or a PC on the same network, for 18.9.

- [ ] **18.1. The header and the tile.**
  - Open the page.
  - Expected: on the left the new icon, "MaxPack" and the version; on the right a green dot with "Connected", the
    language and Stop. The tile on the home screen has the new icon too (the home screen may keep the old one until
    the console restarts: that is not a failure). A notification of MaxPack shows the new icon.
- [ ] **18.2. L1 and R1 switch the screens, and Circle goes back.**
  - Press R1 three times. Then press R1 twice (Settings) and L1 once.
  - Expected: one screen per press (Library, Install, Settings and back to Library; then Install), the keycap pressed
    flashes, and the page never leaves. From the library L1 does nothing (there is nothing before it). If a press goes
    to another page or reloads this one, write down which press it was.
  - On Install or Settings press Circle: the library opens. Open a game's sheet and press Circle: the sheet closes.
  - On the library, with nothing open, press Circle: MaxPack closes, as it always did.
- [ ] **18.3. L1 and R1 after a link.**
  - Press the GitHub icon in the header (its page opens), then come back to MaxPack (Circle, or the browser's Back).
  - Expected: R1 and L1 still switch the screens; R1 does not open the GitHub page again.
- [ ] **18.4. The sections of Settings.**
  - Open Settings. Press R2 five times, then L2 five times; then open each section with the cursor.
  - Expected: Overview, System, Library, Paths, From the PC and Log, one per press; the white pill slides to the open
    one and its cards come in. Overview shows each drive's free space with a bar, and the versions of MaxPack and
    ampr-emu-ng. Log shows the last lines of the log.
- [ ] **18.5. Save, and a change not saved yet.**
  - In Paths, change "Scan interval" (say from 10 to 15). Press R1 twice and L1 twice to leave Settings and come
    back. Then press Save, and reload the page.
  - Expected: after the change the bar under the cards has an amber dot and "Changes not saved yet"; coming back, the
    15 is still there; Save says "Saved." and the dot turns grey; after the reload Paths shows 15
    (`/data/maxpack/config.toml` has `scan_interval_seconds = 15`). Put it back to 10 and Save.
- [ ] **18.6. Every control with the cursor.**
  - In each section, press Cross on each switch, each number box and each button that is safe to press (not Purge
    cache, not Rebuild all).
  - Expected: each switch slides and turns blue or grey; a number box opens the keyboard; nothing needs the D-pad's
    focus to be reached. The switch "Receive games from the PC" acts at once and needs no Save.
- [ ] **18.7. Install fits the screen.**
  - Open Install and choose a game in the list. Press R2 and L2. Then put the cursor over the list and scroll it with
    the right stick, down to the last game.
  - Expected: the whole of Install is on the screen at once, nothing below the bottom bar; the page itself does not
    scroll. R2 and L2 switch between "Games to install", "Installed with MaxPack" (and "Unfinished installs" when
    there is one). The chosen game's name and size show on the right, over "Where to install", with the drives two a
    row. The list moves inside its card and reaches the last game; the right column and Install stay where they are.
    If the right stick scrolls nothing, or the last games cannot be reached, write it down: it is the one thing this
    layout needs from the PS5's browser.
- [ ] **18.7b. Several games, the layer and Cancel.**
  - In Install press three games of the list (they get 1, 2 and 3), pick a drive with room for them and press
    "Install 3". Close the layer with Circle and open it again with "Full view". Press the × on the last cover of the
    queue, then Cancel (and "Stop and delete").
  - Expected: the layer opens with the first game's cover, its share and a bar that moves, and the second and third
    covers under it. After the ×, the third is gone from the queue; after Cancel, "Cancelling..." and then the second
    game starts, the first leaves nothing under "Unfinished installs", and the third never installs. Write down the
    time between Cancel and the next game starting.
- [ ] **18.7c. Copy a .p5z to another drive.** The first time on a console: keep the previous `maxpack.elf` at hand
  to put back, and do the steps in this order.
  - Open the page and leave it a minute: it stays "Connected" (the state now carries the copies).
  - A copy that keeps the original: in Install press a small `.p5z` on the internal SSD, choose "Copy the .p5z", turn
    "Delete the original" off, pick a USB drive and press Copy. Expected: "Copying ... as it is", then "Checking the
    copy of ...", then "... copied to USB ..."; the USB drive's `homebrew` has the `.p5z`, the internal one still
    has it, and the library lists the USB one as a duplicate. Delete that copy by FTP.
  - A move: press a small `.p5z` on a USB drive, choose "Copy the .p5z", pick Internal, leave "Delete the original"
    on and press Copy. Expected: the note "... moved to Internal"; `/data/homebrew` has the `.p5z` and the USB drive
    no longer does. About 15 seconds later the game is back in the library and starts, and the log says
    `moved ... relinking` (nothing extracted again). No `.maxpack-copy` file is left anywhere. If the note says "it
    changed since it was copied" although nothing touched the file, write it down: that drive's file numbers are not
    stable.
- [ ] **18.8. Smooth on the PS5.**
  - Move the cursor across the cards of the library, change the filter with L2/R2 and open the sections of Settings.
  - Expected: no stutter. The first cards come in one after the other only when the page opens and on a new filter.
    Write down anything that jerks.
- [ ] **18.9. On a phone.**
  - Open `http://<console-ip>:8095` on a phone.
  - Expected: no bar of keys at the bottom, no L1/R1 keycaps; in Settings the sections are a row that scrolls
    sideways, and the cards are one under the other.
