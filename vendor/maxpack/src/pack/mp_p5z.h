// SPDX-License-Identifier: GPL-3.0-or-later
// .p5z: the game packed into a single file to keep on the PC (design 6.4).
// Full format in docs/p5z-format.md.
#ifndef MP_P5Z_H
#define MP_P5Z_H

#include <stdint.h>
#include <stdio.h>

#include "mp_pack.h"

#define P5Z_HEADER 64u
#define P5Z_FOOTER 32u
#define P5Z_INDEX_HEADER 56u
#define P5Z_FILE_REC 88u
#define P5Z_FRAME_REC 16u
#define P5Z_MANIFEST_REC 64u
#define P5Z_STORE_RAW 0
#define P5Z_STORE_FRAMES 1
#define P5Z_NO_FILE 0xFFFFFFFFu

// .p5z output (the file must not exist). threads: threads to compress the loose files.
int mp_pack_out_p5z(const char *path, unsigned threads, mp_pack_out *out, mp_err *e);
// Same, with a cap: if the .p5z is going to go over max_size bytes, the write fails with the message
// "the .p5z would go over N bytes" and what was written is deleted (0 = no cap).
int mp_pack_out_p5z_ex(const char *path, unsigned threads, uint64_t max_size, mp_pack_out *out, mp_err *e);
// 1 if the .p5z output failed because of the cap (and not something else), 0 if not; ask before destroy.
int mp_pack_out_p5z_too_big(const mp_pack_out *out);

// ---- Reading (Task 7) -------------------------------------------------------------------

typedef struct mp_p5z mp_p5z;
// 1 when path is a file that starts as a .p5z does (MAXPKP5Z), whatever its name; else 0.
int mp_p5z_is_file(const char *path);
int mp_p5z_open(const char *path, mp_p5z **out, mp_err *e);
// mp_p5z_open with flags: MP_P5Z_OPEN_V1 refuses a .p5z that grew (index version 2), for a reader that
// takes only what a fresh pack writes (the installer, which leaves the packs as a folder).
#define MP_P5Z_OPEN_V1 1
int mp_p5z_open_ex(const char *path, int flags, mp_p5z **out, mp_err *e);
// 1 for a .p5z as packed; 2 for one that grew by appending (maxpack add or update), whose packs follow
// ampr-emu-ng's p5z rules (mp_zpk_open_ex).
uint32_t mp_p5z_version(const mp_p5z *p);
uint32_t mp_p5z_grown(const mp_p5z *p);   // how many times it grew (0 for version 1)

// An append to a .p5z writes first, next to it, <name>.p5z.maxpack-append (the journal): the size the
// .p5z had and its footer then. mp_p5z_recover, which every command that opens a .p5z runs first, takes
// a .p5z with a journal back to that size, exactly as it was, and deletes the journal: NONE (no journal),
// RESTORED, BUSY (another MaxPack is appending to it now: nothing is touched), STALE (a journal that is
// damaged or not of this file as it is: it goes, the .p5z is not touched) or COMMITTED (the append had
// ended, its new index and footer written, before its journal went: the .p5z is kept as it grew and only
// the journal goes). -1 when the .p5z could not be cut back, when the journal is there and cannot be read
// (both are left as they are) or when it could not be deleted. Meanwhile mp_p5z_open reads a .p5z with a
// journal that matches it as it was before the append, or as it grew once that append had ended.
#define MP_P5Z_JOURNAL ".maxpack-append"
enum { MP_RECOVER_NONE = 0, MP_RECOVER_RESTORED, MP_RECOVER_BUSY, MP_RECOVER_STALE, MP_RECOVER_COMMITTED };
// What a refusal says when another program holds the .p5z (%s, its path) so that it cannot be the only writer of
// it: on Windows a reader that lets others only read it holds it too, as the Explorer does while it makes its
// cover, or an antivirus.
#define MP_P5Z_BUSY_TEXT                                                                                         \
    "%s is held by another program (another MaxPack changing it, the Explorer making its cover, or an antivirus): " \
    "try again in a moment"
int mp_p5z_recover(const char *p5z, int *what, mp_err *e);
// 1 when a journal (its final or its temporary name) is next to a .p5z that is a regular file, else 0: what
// a reader that must not write (info --json --read-only) asks instead of mp_p5z_recover. It never writes.
int mp_p5z_journal_pending(const char *p5z);
const mp_pack_manifest *mp_p5z_manifest(const mp_p5z *p);
int mp_p5z_info(const mp_p5z *p, FILE *out);
int mp_p5z_zpk(mp_p5z *p, mp_zpk **out, mp_err *e);
uint64_t mp_p5z_volume_offset(const mp_p5z *p, uint32_t vol);   // where the volume starts in the .p5z
// The bytes of the .p5z that nothing uses any more: the indexes and footers an append replaced, the
// regions of the files an update changed or removed, the room in the volumes no chunk uses. 0 for a .p5z
// that never grew; maxpack compact makes a copy without them.
int mp_p5z_unused(mp_p5z *p, uint64_t *unused, mp_err *e);
// The files of the dump the .p5z was made of (its manifest) that take(ctx, path) takes (all with NULL), as a
// source: each one read from the .p5z. p must stay open while the source is.
int mp_p5z_source(mp_p5z *p, int (*take)(void *ctx, const char *path), void *ctx, mp_source **out, mp_err *e);
// What the index of a .p5z records of its packs, to compare two packs of the same game (the console's
// pack prints the same): the header's archive_id and zstd level, and each volume record in its order, with
// its size (the whole volume, its 64-byte header too) and its SHA-256, which is of the volume's bytes from
// 64 to its end (the header has a CRC of its own). Read from the index: nothing is hashed again. Of a .p5z
// that grew too: its old volumes keep their records and the new ones follow them.
typedef struct {
    char name[65];   // ampr_zstd-000.pak...
    uint64_t size;
    uint8_t sha256[32];
} mp_p5z_volume_sum;
typedef struct {
    uint8_t archive_id[16];
    int level;
    size_t nvolumes;
    mp_p5z_volume_sum *volumes;
} mp_p5z_sums;
// Fails on a volume record whose name is not of letters, digits, '_', '-' and '.' (a crafted file).
int mp_p5z_sums_get(const mp_p5z *p, mp_p5z_sums *out, mp_err *e);
void mp_p5z_sums_free(mp_p5z_sums *s);
// The lines the console's pack prints after its "# " notes, so that a diff of the two compares them:
// "level N", "archive_id <32 hex>" and "<volume> <size> <sha256>" per volume, lowercase hex, each ending in
// "\n". malloc'd, NULL when out of memory.
char *mp_p5z_sums_lines(const mp_p5z_sums *s);
// The same as JSON, as ps5/pack.c gives it: {"archive_id":"<hex>","level":N,"volumes":[{"name":"...",
// "size":N,"sha256":"<hex>"},...]}. malloc'd, NULL when out of memory.
char *mp_p5z_sums_json(const mp_p5z_sums *s);
int mp_unpack_folder(mp_p5z *p, const char *out_dir, unsigned threads, int progress, mp_err *e);
// The same with volumes of at most volume_limit bytes (MP_ZPK_VOLUME_LIMIT, smaller in tests) for a .p5z that
// grew: its volumes are laid out again as pack --folder lays them out; one that did not is copied as it is.
// It is mp_unpack_to into mp_pack_out_dir.
int mp_unpack_folder_ex(mp_p5z *p, const char *out_dir, uint64_t volume_limit, unsigned threads, int progress,
                        mp_err *e);

// How mp_unpack_to writes. volume_limit: of the volumes of a .p5z that grew, laid out again (0:
// MP_ZPK_VOLUME_LIMIT). progress: on stderr (the hook gets it anyway), as phase (NULL: "Extracting the folder").
// runtime: the libSceAmpr.sprx to put at fakelib/ instead of the .p5z's (NULL keeps the .p5z's, or none).
typedef struct {
    uint64_t volume_limit;
    int progress;
    const char *phase;
    const char *runtime;
} mp_unpack_opts;

// What it wrote: bytes, of every file (each volume with its header); relaid, 1 when the volumes were laid out
// again (a .p5z that grew); runtime_without_zstd, as pack's: the runtime it put does not seem to read zstd packs;
// original_bytes, the dump's size as pack gives it (loose_bytes + packed_bytes): the originals the output holds,
// loose or packed, without the replaced ones (those of the .p5z, and a runtime o->runtime replaces).
typedef struct {
    uint64_t bytes;
    int relaid;
    int runtime_without_zstd;
    uint64_t original_bytes;
} mp_unpack_result;

// The folder for the console of a .p5z into any packing output (a folder, an .exfat image), nothing compressed
// again. In order: out->plan (when it has one) with each file's exact size, and the volumes laid out again at
// their largest (mp_zpk_relayout_bound); for a .p5z that grew, each of its volume records read whole against its
// SHA-256 (the relayout copies their chunks unchecked; a damaged one stops it: "<volume>: the SHA-256 does not
// match (file damaged in the .p5z)"); every record but the originals, in the .p5z's order, as it is stored (the
// volumes of one that did not grow through out->zpk, byte for byte), a record dated 0 with the game's newest
// date (the manifest's); for a .p5z that grew, its volumes and ampr_zstd.index laid out again (mp_zpk_relayout,
// its archive_id a fresh pack's); with o->runtime, that file at fakelib/libSceAmpr.sprx right after
// ampr_emu.index, which is made again from the manifest with the runtime's row; last, out->finish with the
// manifest, where a loose runtime of the dump that o->runtime replaces is marked MP_MANIFEST_REPLACED. It does
// not destroy out.
int mp_unpack_to(mp_p5z *p, mp_pack_out *out, const mp_unpack_opts *o, mp_unpack_result *r, mp_err *e);
int mp_unpack_original(mp_p5z *p, const char *out_dir, unsigned threads, int progress, mp_err *e);
void mp_p5z_close(mp_p5z *p);

#endif
