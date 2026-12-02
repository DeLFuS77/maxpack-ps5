// SPDX-License-Identifier: GPL-3.0-or-later
// The kinds of MaxPack image, .exfat, .ffpkg, .ffpfs and .ffpfsc, seen through one door: which kind a file is (by
// its signature, MaxPack-made or not), how to open it, and the quick verify of its maxpack.sums. Built by MaxPack
// for the console too: no global state (not mp_cancel_check, not mp_parallel) and no OS call outside
// mp_platform.h.
#ifndef MP_MAXIMG_H
#define MP_MAXIMG_H

#include <stddef.h>
#include <stdint.h>

#include "mp_err.h"
#include "mp_exfat_fmt.h"
#include "mp_hash.h"
#include "mp_pack.h"
#include "mp_platform.h"
#include "mp_source.h"
#include "mp_sums.h"
#include "mp_verify_quick.h"

// ---- what the image writers (.exfat, .ffpkg, .ffpfs) and name rules share (mp_maximg_names.c) ----------

// 1 when the file name of path is <stem><ext> (ext lowercase, as ".exfat"; matched ASCII case-insensitive) or
// <stem><ext>.maxpack-tmp, with a stem of 1 to stem_max bytes; else 0.
int mp_maximg_name_ok(const char *path, const char *ext, size_t stem_max);

// 0 when an image can take the plan p: every file with a path and of a role an image holds (loose, the indexes,
// the runtime), and at most MP_ZPK_MAX_VOLUMES volumes; else -1 with e saying which.
int mp_maximg_plan_ok(const mp_pack_plan *p, mp_err *e);

// Refuses the names bad[0..nbad): sorts them by path, says each on stderr as "bad name: <path>: <why>", and all of
// them in e as "<n> name(s) <kind> image cannot hold: <list>" (as many as fit, kind "an exFAT", "a UFS2" or "a
// PFS"). -1.
int mp_maximg_refuse_names(mp_exfat_bad *bad, size_t nbad, const char *kind, mp_err *e);

// The names of a plan, those of its files and of every volume it may have (ampr_zstd-NNN.pak for NNN <
// p->volumes_max), checked all at once by check (mp_ufs2_check_names, mp_pfs_check_names). 0 when every name
// passes; 1 when some do not, after mp_maximg_refuse_names said them with kind (e set); -1 with e set when out of
// memory.
typedef int (*mp_maximg_names_fn)(const char *const *paths, size_t n, mp_exfat_bad **bad, size_t *nbad, mp_err *e);
int mp_maximg_check_names(const mp_pack_plan *p, mp_maximg_names_fn check, const char *kind, mp_err *e);

// 0 when the plan is a game's: eboot.bin and sce_sys/param.json at its root (fold: ASCII case-insensitive, for a
// file system that is); else -1 with e saying "not a game: ...".
int mp_maximg_check_game(const mp_pack_plan *p, int fold, mp_err *e);

// The checks every image writer's plan starts with but the .exfat's: *planned set (a second plan is refused, "the
// image is planned already"), mp_maximg_plan_ok, every name at once by mp_maximg_check_names with check and kind
// (*code "bad_names"), and mp_maximg_check_game with fold (*code "not_a_game"). 0, or -1 with e set.
int mp_maximg_plan_checks(int *planned, const mp_pack_plan *p, mp_maximg_names_fn check, const char *kind, int fold,
                          const char **code, mp_err *e);

// The text of an image's maxpack.sums (malloc'd, *len bytes) at finish: every loose original of m must be among
// the files st[0..nfiles) (in strcmp order of path) with its size and SHA-256 ("the image lacks the loose file
// <path>"); the records are st[0..nfiles + nvol) (the volumes after the files) and the manifest m, with level 0 and
// an archive_id of zeros for an image without volumes, whatever m says. 0, or -1 with e set.
int mp_maximg_sums_text(const mp_pack_manifest *m, const mp_sums_stored *st, size_t nfiles, size_t nvol,
                        char **text, size_t *len, mp_err *e);

// The read-back of an image a writer finished, as verify --quick would: layout (its layout check, 0 or -1 with e),
// then quick (its quick verify with o's progress and cancel; NULL: the layout alone). 0 when it reads back as it
// was written; -1 with e "cancelled" when o's cancel stopped it; -1 with e "the image does not read back as it was
// written: <path>: <why>" and *code "verify_failed" otherwise.
int mp_maximg_read_back(const char *path, int (*layout)(const char *path, mp_err *e),
                        int (*quick)(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                                     mp_qv_report *report, mp_err *e),
                        const mp_qv_progress *progress, const mp_qv_cancel *cancel, const char **code, mp_err *e);

// The volumes' bytes so far, *used, grown by n when it stays within max ("the volumes are larger than planned
// (<max> bytes at most)" otherwise). 0, or -1 with e set.
int mp_maximg_volumes_room(uint64_t *used, uint64_t max, uint64_t n, mp_err *e);

// ---- writing files and volumes forward, each one contiguous (mp_maximg_stream.c) -----------------------------
// The .exfat and .ffpfs writers' streams: every file and volume starts at the next free unit (a cluster, a block)
// and is written forward, hashed on the way (a volume from byte 64); the room before it is made by cutting the file
// longer, never by writing zeros. The writer keeps its own records of what was written.

typedef struct {
    mp_wfile *f;                       // the image; NULL before plan and once finish closed it
    uint64_t unit, base, base_unit;    // unit u starts at byte base + (u - base_unit) x unit
    int empty_unit;                    // an empty file takes one unit (else none, and its first unit is 0)
    uint64_t next;                     // the next free unit
    uint32_t volumes_max, nvol;
    uint64_t volume_bytes_max, volume_bytes;
    int cur;                           // none, a file, a skipped original, a volume
    const char *path;                  // the file being written, for messages
    uint64_t size, got;                // its size and the bytes it got (a volume's: with its header)
    mp_sha256 sha;
} mp_maximg_stream;

// The byte where unit u starts.
uint64_t mp_maximg_stream_at(const mp_maximg_stream *s, uint64_t u);
// 0 when a file or a volume may begin: the image is planned and nothing is open; else -1 with e set.
int mp_maximg_stream_ready(const mp_maximg_stream *s, mp_err *e);
// An original the image does not hold (only a .p5z keeps it): its bytes are taken and dropped.
void mp_maximg_stream_skip(mp_maximg_stream *s);
// The file path of size bytes (the plan checked) begins at the next free unit, *first (0 for an empty file
// without a unit). 0, or -1 with e set.
int mp_maximg_stream_begin(mp_maximg_stream *s, const char *path, uint64_t size, uint64_t *first, mp_err *e);
int mp_maximg_stream_write(mp_maximg_stream *s, const void *p, size_t n, mp_err *e);
// The end of the file: 0 with sha its SHA-256 (the next free unit moved past it), 1 for a skipped original, or -1
// with e set (not all its bytes came).
int mp_maximg_stream_end(mp_maximg_stream *s, uint8_t sha[32], mp_err *e);
// Volume vol (the next one, within volumes_max) begins at the next free unit, *first, with room for its header.
int mp_maximg_stream_vol_begin(mp_maximg_stream *s, uint32_t vol, uint64_t *first, mp_err *e);
int mp_maximg_stream_vol_write(mp_maximg_stream *s, const void *p, size_t n, mp_err *e);
// The end of volume vol: sha of its bytes from 64 on and *size with its header. 0, or -1 with e set.
int mp_maximg_stream_vol_end(mp_maximg_stream *s, uint32_t vol, uint8_t sha[32], uint64_t *size, mp_err *e);

enum { MP_MAXIMG_NONE = 0, MP_MAXIMG_EXFAT = 1, MP_MAXIMG_FFPKG = 2, MP_MAXIMG_FFPFS = 3, MP_MAXIMG_FFPFSC = 4 };

// The kind of image at path by its signature (an exFAT boot sector, a UFS2 superblock, a PFS header), whether
// MaxPack made it or not: a PFS image whose uroot holds one file, a PFSC stream or an image stored as is, is a
// container, MP_MAXIMG_FFPFSC (told from the outer image alone, so a container whose inside is damaged is one too);
// any other PFS image MP_MAXIMG_FFPFS; MP_MAXIMG_NONE for anything else, a folder or a file that cannot be read
// included.
int mp_maximg_kind_of(const char *path);

// ".exfat", ".ffpkg", ".ffpfs", ".ffpfsc", or "" for MP_MAXIMG_NONE.
const char *mp_maximg_ext(int kind);

// Opens the image at path of the given kind as a source: the exFAT reader, the UFS2 reader, or the PFS reader (a
// .ffpfsc opened through to the image its container holds). 0, or -1 with e saying why (also for a kind that is
// none).
int mp_maximg_open(const char *path, int kind, mp_source **out, mp_err *e);

// The kind of the image at path when it has a maxpack.sums entry at its root (damaged or not), else 0.
int mp_maximg_has_sums(const char *path);

// Steps 2 to 4 of mp_exfat_verify_quick on an image already opened as src: maxpack.sums is read, every stored
// record is read once and hashed (a volume over bytes [64, end), its header by its own fields), and the files
// of the image it does not list are reported. path is only for the messages. Results as mp_exfat_verify_quick
// (report filled, MP_QV_CHECKED, MP_QV_ERROR, MP_QV_CANCELLED or MP_QV_NOT_MAXPACK). src is not closed.
int mp_maximg_verify_source(mp_source *src, const char *path, const mp_qv_progress *progress,
                            const mp_qv_cancel *cancel, mp_qv_report *report, mp_err *e);

// The quick verify of an image of kind whose layout check is layout (0, or -1 with e): the layout,
// then mp_maximg_verify_source on it opened by mp_maximg_open. A layout that fails on an image without
// maxpack.sums is another tool's: MP_QV_NOT_MAXPACK ("<path> cannot be verified: it was not made by MaxPack (it has
// no maxpack.sums)"); on one with it, MP_QV_ERROR with layout's e. Results otherwise as mp_maximg_verify_source.
int mp_maximg_verify_laid_out(const char *path, int kind, int (*layout)(const char *path, mp_err *e),
                              const mp_qv_progress *progress, const mp_qv_cancel *cancel, mp_qv_report *report,
                              mp_err *e);

// The quick verify of a MaxPack image by its kind: mp_exfat_verify_quick for an .exfat, the .ffpkg, .ffpfs or
// .ffpfsc one for the others. MP_QV_ERROR with "<path> is not an .exfat, .ffpkg, .ffpfs or .ffpfsc image" for any
// other file.
int mp_maximg_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                           mp_qv_report *report, mp_err *e);

// 1 when h is the 64-byte header of volume id of an image whose maxpack.sums lists nvol volumes with that
// archive_id, for a volume of size bytes: AMPRZDT1, version 1, size 64, its number, the count, the archive_id,
// its size less the header, zeros and the CRC (as mp_p5z_verify_quick checks it); else 0.
int mp_maximg_vol_header_ok(const uint8_t h[64], uint32_t id, uint32_t nvol, const uint8_t archive_id[16],
                            uint64_t size);

// ---- a MaxPack image into another kind, nothing compressed again (mp_maximg_copy.c) -------------------------
// The PC's only: it uses mp_cancel_check and mp_progress, so the console does not build it.

// progress: on stderr (the hook gets it anyway), as phase (NULL: "Copying into the image").
typedef struct {
    int progress;
    const char *phase;
} mp_maximg_copy_opts;

// What it wrote: bytes, of every stored file (each volume with its header); original_bytes, the dump's size as
// pack gives it (the originals of maxpack.sums but the replaced ones).
typedef struct {
    uint64_t bytes, original_bytes;
} mp_maximg_copy_result;

// The MaxPack image src (an .exfat, an .ffpkg or an .ffpfs) into out, its files copied as they are (a .ffpfsc is
// not for it: its files are packed as a dump's are). In order: out->plan with every record of its maxpack.sums
// (ampr_emu.index, ampr_zstd.index, fakelib/libSceAmpr.sprx and the volumes by their roles, the others loose;
// gen_mtime the volumes' date, or with none the newest record's); every record but the volumes in strcmp order of
// its path, dated as maxpack.sums dates it; out->packs_begin; each volume's bytes from 64 on through out->zpk;
// each volume's own header through vol_header; out->finish with the manifest of maxpack.sums. Each file is hashed
// as it is copied (a volume from byte 64, its header checked by its fields): one that is missing, of another size
// or another SHA-256 stops it. 0; MP_VERIFY_NOT_MAXPACK (no maxpack.sums); MP_VERIFY_INVALID (an image it cannot
// read, a damaged maxpack.sums, or "the source image does not match its maxpack.sums: <path>: verify it"); or -1
// with e set (out of memory, the output's errors, a cancel). It does not destroy out.
int mp_maximg_copy(const char *src, mp_pack_out *out, const mp_maximg_copy_opts *o, mp_maximg_copy_result *r,
                   mp_err *e);

#endif
