// SPDX-License-Identifier: GPL-3.0-or-later
// The two kinds of MaxPack image, .exfat and .ffpkg, seen through one door: which kind a file is (by its
// signature, MaxPack-made or not), how to open it, and the quick verify of its maxpack.sums. Built by MaxPack
// for the console too: no global state (not mp_cancel_check, not mp_parallel) and no OS call outside
// mp_platform.h.
#ifndef MP_MAXIMG_H
#define MP_MAXIMG_H

#include <stddef.h>
#include <stdint.h>

#include "mp_err.h"
#include "mp_exfat_fmt.h"
#include "mp_pack.h"
#include "mp_source.h"
#include "mp_verify_quick.h"

// ---- what both writers and name rules share (mp_maximg_names.c) --------------------------------------------

// 1 when the file name of path is <stem><ext> (ext lowercase, as ".exfat"; matched ASCII case-insensitive) or
// <stem><ext>.maxpack-tmp, with a stem of 1 to stem_max bytes; else 0.
int mp_maximg_name_ok(const char *path, const char *ext, size_t stem_max);

// 0 when an image can take the plan p: every file with a path and of a role an image holds (loose, the indexes,
// the runtime), and at most MP_ZPK_MAX_VOLUMES volumes; else -1 with e saying which.
int mp_maximg_plan_ok(const mp_pack_plan *p, mp_err *e);

// Refuses the names bad[0..nbad): sorts them by path, says each on stderr as "bad name: <path>: <why>", and all of
// them in e as "<n> name(s) <kind> image cannot hold: <list>" (as many as fit, kind "an exFAT" or "a UFS2"). -1.
int mp_maximg_refuse_names(mp_exfat_bad *bad, size_t nbad, const char *kind, mp_err *e);

enum { MP_MAXIMG_NONE = 0, MP_MAXIMG_EXFAT = 1, MP_MAXIMG_FFPKG = 2 };

// The kind of image at path by its signature (an exFAT boot sector, a UFS2 superblock), whether MaxPack made
// it or not; MP_MAXIMG_NONE for anything else, a folder or a file that cannot be read included.
int mp_maximg_kind_of(const char *path);

// ".exfat", ".ffpkg", or "" for MP_MAXIMG_NONE.
const char *mp_maximg_ext(int kind);

// Opens the image at path of the given kind as a source: the exFAT reader, or the UFS2 reader. 0, or -1 with e
// saying why (also for a kind that is none).
int mp_maximg_open(const char *path, int kind, mp_source **out, mp_err *e);

// The kind of the image at path when it has a maxpack.sums entry at its root (damaged or not), else 0.
int mp_maximg_has_sums(const char *path);

// Steps 2 to 4 of mp_exfat_verify_quick on an image already opened as src: maxpack.sums is read, every stored
// record is read once and hashed (a volume over bytes [64, end), its header by its own fields), and the files
// of the image it does not list are reported. path is only for the messages. Results as mp_exfat_verify_quick
// (report filled, MP_QV_CHECKED, MP_QV_ERROR, MP_QV_CANCELLED or MP_QV_NOT_MAXPACK). src is not closed.
int mp_maximg_verify_source(mp_source *src, const char *path, const mp_qv_progress *progress,
                            const mp_qv_cancel *cancel, mp_qv_report *report, mp_err *e);

// The quick verify of a MaxPack image by its kind: mp_exfat_verify_quick for an .exfat, the .ffpkg one for a
// .ffpkg. MP_QV_ERROR with "<path> is not an .exfat or .ffpkg image" for any other file.
int mp_maximg_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                           mp_qv_report *report, mp_err *e);

// 1 when h is the 64-byte header of volume id of an image whose maxpack.sums lists nvol volumes with that
// archive_id, for a volume of size bytes: AMPRZDT1, version 1, size 64, its number, the count, the archive_id,
// its size less the header, zeros and the CRC (as mp_p5z_verify_quick checks it); else 0.
int mp_maximg_vol_header_ok(const uint8_t h[64], uint32_t id, uint32_t nvol, const uint8_t archive_id[16],
                            uint64_t size);

// ---- a MaxPack image into the other kind, nothing compressed again (mp_maximg_copy.c) -----------------------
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

// The MaxPack image src (an .exfat or an .ffpkg) into out, its files copied as they are. In order: out->plan with
// every record of its maxpack.sums (ampr_emu.index, ampr_zstd.index, fakelib/libSceAmpr.sprx and the volumes by
// their roles, the others loose; gen_mtime the volumes' date, or with none the newest record's); every record but
// the volumes in strcmp order of its path, dated as maxpack.sums dates it; out->packs_begin; each volume's bytes
// from 64 on through out->zpk; each volume's own header through vol_header; out->finish with the manifest of
// maxpack.sums. Each file is hashed as it is copied (a volume from byte 64, its header checked by its fields):
// one that is missing, of another size or another SHA-256 stops it. 0; MP_VERIFY_NOT_MAXPACK (no maxpack.sums);
// MP_VERIFY_INVALID (an image it cannot read, a damaged maxpack.sums, or "the source image does not match its
// maxpack.sums: <path>: verify it"); or -1 with e set (out of memory, the output's errors, a cancel). It does not
// destroy out.
int mp_maximg_copy(const char *src, mp_pack_out *out, const mp_maximg_copy_opts *o, mp_maximg_copy_result *r,
                   mp_err *e);

#endif
