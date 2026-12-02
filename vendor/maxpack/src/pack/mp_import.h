// SPDX-License-Identifier: GPL-3.0-or-later
// A game packed already, as a source of its original files: with zstd packs (ampr_zstd.index and
// ampr_zstd-NNN.pak, AMPRZPK1, as Dump Forge, Alembic or a .zstd exFAT image make it) or with LZ4 packs
// (ampr_assets.index and its volumes, AMPRPAK4: drakmor's ampr_emu, exFAT2AMPR, Dump Forge's LZ4; see
// mp_lz4pk.h). The loose files of the source but the AMPR files (the indexes, the packs and their sidecars,
// ampr_commands.bin and the runtime's logs), the other tool's runtime (fakelib/libSceAmpr.sprx) and the
// maxpack.sums of a MaxPack image, and the files in its packs, decompressed as they are read, with the size the
// packs give and the date ampr_emu.index (zstd) or the manifest (LZ4) gives. The packs are read from the source
// itself, so a folder, an image or a package with packs in it all work; nothing is ever written to it.
#ifndef MP_IMPORT_H
#define MP_IMPORT_H

#include <stdint.h>

#include "mp_source.h"
#include "mp_zpk.h"

// Why a packed game is refused (mp_import_info.code), for --progress json.
#define MP_IMPORT_DAMAGED "packs_damaged"          // packs or indexes that are damaged or disagree
#define MP_IMPORT_MISSING "packed_file_missing"    // a file ampr_emu.index lists is not there
#define MP_IMPORT_LZ4 "packs_lz4"                  // LZ4 packs it does not read: an older manifest, or zstd ones too
#define MP_IMPORT_TWICE "packed_and_loose"        // a path loose and packed, not the same (or a file and a folder)
#define MP_IMPORT_DLC "dlc_packed"                 // a DLC packed already (no eboot.bin), given as a game

typedef struct {
    int packed;                 // the source is a game packed with zstd packs
    const char *packs;          // "zstd" or "lz4" (static), NULL when it is not packed
    int level;                  // the zstd level its packs say (0 for LZ4 packs)
    uint64_t packed_files, packed_bytes, volumes;
    const char *code;           // when it is refused: one of the codes above (NULL for anything else)
} mp_import_info;

// Opens path as mp_source_open_as does (what: MP_OPEN_GAME, MP_OPEN_DLC or MP_OPEN_ANY) and, when it is a
// packed game, gives the source of its original files instead (info->packed). A source that is not packed
// is given as it is, but for a MaxPack image (an .exfat, .ffpkg, .ffpfs or .ffpfsc with maxpack.sums at the root
// of the image holding the game), whose maxpack.sums is left out. Refused, with e and info->code set: LZ4 packs it
// does not read, a pack volume without its
// index, packs or indexes that are damaged or disagree with each other (no ampr_emu.index, a packed file it
// does not list or lists with another size), a path both loose and packed whose loose copy is of another size
// or a file that is a folder too (ASCII case aside), and a file ampr_emu.index lists that is neither loose nor
// packed, or loose of another size (the files that are left out, OS junk and what dump tools leave behind
// aside). A loose copy of the size of the packed file (a game packed in place, its files kept) is taken once,
// from the packs, and compared with them as it is read (mp_import_differs). info->packed_files and
// packed_bytes count the files of the game in the packs, not what is left out of it. The names the runtime
// opens (the index, the volumes) are taken as it names them, and in another case only when there are none so.
// Asked for a game only (MP_OPEN_GAME), a packed source without eboot.bin is a DLC packed already: refused too.
int mp_import_open(const char *path, int what, mp_source **out, mp_import_info *info, mp_err *e);
// The same for a source already open, base, which it takes when it succeeds (the source it gives holds it)
// and leaves open when it fails; path only words the messages.
int mp_import_source(const char *path, mp_source *base, int what, mp_source **out, mp_import_info *info, mp_err *e);
// The zstd packs of a source mp_import_open made of a packed game (NULL for any other source, and for LZ4
// packs, which cannot go into a .p5z as they are), valid while it is open: a file of the source with a path
// the packs have is read from them.
mp_zpk *mp_import_zpk(mp_source *s);
// 1 once reading a file of the packs found a block that is not what the runtime takes or does not decode: what
// stopped was the packs (a read of the source that fails is not that).
int mp_import_failed(mp_source *s);
// 1 once reading a file of the packs found its loose copy is not the same (mp_import_failed is 1 too): the game
// has two files of one name.
int mp_import_differs(mp_source *s);
// After reading s (a source mp_import_open made) stopped with e: when what stopped it was its packs
// (mp_import_failed), e says so as "<path>: its packs are damaged: <why>" (or "<path>: <why>" when the game has two
// files of one name) and the code is MP_IMPORT_DAMAGED (or MP_IMPORT_TWICE); else NULL, and e is left as it was. A
// cancel is not the packs: the caller does not ask then.
const char *mp_import_explain(mp_source *s, const char *path, mp_err *e);
// --keep-packs: while on, a read of s (the source mp_import_open made of a packed game) keeps the stored bytes of
// each compressed block it decodes, for mp_import_take to give once (mp_zpk_opts.keep_take, with s as its ctx):
// the bytes copied are the ones decoded and hashed, read once. Off, what is kept goes.
void mp_import_keep(mp_source *s, int on);
int mp_import_take(void *s, uint64_t chunk, void *buf, size_t cap, uint32_t *len);
// The bytes read from the volumes of its packs so far (0 for another source).
uint64_t mp_import_volume_bytes(mp_source *s);
// 1 for a file of a packed game that mp_import_open leaves out (the AMPR files, the runtime and the maxpack.sums
// of a MaxPack image, at the root, ASCII case aside).
int mp_import_left_out(const char *path);
// 1 for what LZ4 packs are at the root (ampr_assets.index, its sidecars, its packs, an ampr_assets folder),
// ASCII case aside.
int mp_import_lz4(const char *path);

#endif
