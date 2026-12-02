// SPDX-License-Identifier: GPL-3.0-or-later
// MaxPack .ffpkg images: a game folder inside a UFS2 file system that the PS5 mounts, with maxpack.sums at its
// root. The format is in docs/ffpkg-image.md. The writer (mp_ffpkg_out.c) is a packing output; the name rule and
// the layout check (mp_ffpkg_check.c) are built by MaxPack for the console too, so they have no global state and
// no OS call outside mp_platform.h.
#ifndef MP_FFPKG_H
#define MP_FFPKG_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

#include "mp_err.h"
#include "mp_exfat.h"
#include "mp_pack.h"

#define MP_FFPKG_SPARE_MIN (64ull << 20)    // the free blocks an image ends with: 0.5 % of its data,
#define MP_FFPKG_SPARE_MAX (512ull << 20)   // within these
#define MP_FFPKG_STEM_MAX 63                // bytes of an image's name without .ffpkg

// The read-back after writing: its progress and what may cancel it (as for an .exfat).
typedef mp_exfat_opts mp_ffpkg_opts;

// The planned bound U of an image, in 64 KiB frags: the least U with U >= D + ncg(U) x dblkno(U), where D is
// the summary blocks, every folder's blocks, each file at its largest with its indirect blocks, the volumes'
// bytes (and for each one, a block more and the indirect blocks of one as large as all of them), maxpack.sums
// at its largest, 8192 spare blocks and frags 0-1; ncg and dblkno are those mp_ufs2_geometry gives U. The
// geometry of the image is mp_ufs2_geometry(U). 0, or -1 with e set (out of memory, too large).
int mp_ffpkg_bound(const mp_pack_plan *p, uint64_t *frags, mp_err *e);

// The image at path as a packing output, with the life cycle of mp_pack_out_exfat: o NULL is no progress and no
// cancel; the file must not exist; plan checks every name at once (each refused one on stderr as "bad name:
// <path>: <why>"), that the tree is a game's (eboot.bin and sce_sys/param.json at its root), gives the inode
// numbers, sizes every folder, takes the geometry from the bound and creates the file. Every file then streams
// forward from the next free frag, its indirect blocks reserved where FFS puts them and every group's metadata
// skipped; finish writes maxpack.sums last, then the indirect blocks, the folders, the inodes, every cylinder
// group with its superblock copy, the summary and the superblock, cuts the file to its size and reads it back
// before it counts as done. destroy deletes an image that did not finish.
int mp_pack_out_ffpkg(const char *path, const mp_ffpkg_opts *o, mp_pack_out *out, mp_err *e);
// Why the output stopped, as a code for a front end: NULL, "bad_names", "not_a_game" or "verify_failed".
const char *mp_pack_out_ffpkg_code(const mp_pack_out *out);

// 1 when the file name of path is <stem>.ffpkg (ASCII case-insensitive) or <stem>.ffpkg.maxpack-tmp, with a stem
// of 1 to MP_FFPKG_STEM_MAX bytes; else 0.
int mp_ffpkg_image_name_ok(const char *path);

// What mp_ffpkg_check_layout read of an image: the file's size, fs_size, fs_dsize, fs_csaddr, the totals of
// fs_cstotal (folders, free blocks, free inodes), the geometry, fs_cssize, fs_id, fs_time and the volume name.
typedef struct {
    uint64_t size, fs_size, dsize, csaddr, ndir, nbfree, nifree;
    uint32_t ncg, fpg, ipg, sblkno, cblkno, iblkno, dblkno, cssize, id[2];
    int64_t time;
    char volname[32];
} mp_ffpkg_layout;

// Checks that the image at path has the layout MaxPack writes (docs/ffpkg-image.md): the superblock's fields
// and FreeBSD's validate_sblock checks, the size, the geometry, every cylinder group's header and free count,
// every backup superblock, and the summary. 0 and l filled, or -1 with e saying what does not match
// ("superblock: ...", "cylinder group N: ...", "backup superblock N", "summary").
int mp_ffpkg_check_layout(const char *path, mp_ffpkg_layout *l, mp_err *e);

// The quick verify of the image at path, with the signature and the results of mp_exfat_verify_quick: the layout
// (mp_ffpkg_check_layout), then every file maxpack.sums lists read once and hashed and the files it does not list
// (mp_maximg_verify_source). A layout that does not match on an image without maxpack.sums is another tool's, not
// damage: MP_QV_NOT_MAXPACK ("cannot be verified: it was not made by MaxPack (it has no maxpack.sums)").
// Single-threaded, with no global state, so the console can run it.
int mp_ffpkg_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                          mp_qv_report *report, mp_err *e);

// ---- reading a MaxPack .ffpkg through its maxpack.sums (mp_exfat_read.c, the PC's: threads, cancel) ----------
// As for an .exfat (mp_exfat.h): MP_VERIFY_NOT_MAXPACK, MP_VERIFY_INVALID, mp_path_list and mp_exfat_why_text
// serve both kinds.

// The full verify of a MaxPack .ffpkg, with the signature and the meaning of mp_verify_exfat: the quick verify
// (mp_ffpkg_verify_quick), then each packed original decoded from the image's packs against its SHA-256. A
// replaced original is counted in files_skipped and said as "skipped: <path>: not in the .ffpkg (only a .p5z
// keeps it)". An image of another tool (no maxpack.sums) is MP_VERIFY_NOT_MAXPACK.
int mp_verify_ffpkg(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e);

// The original dump of a MaxPack .ffpkg into out_dir, as mp_unpack_original_exfat makes it of an .exfat.
int mp_unpack_original_ffpkg(const char *path, const char *out_dir, unsigned threads, int progress,
                             mp_path_list *not_stored, mp_err *e);

// What an .ffpkg holds, for people, as mp_exfat_info says it of an .exfat: "made by MaxPack", or for an image of
// another tool "not made by MaxPack (it has no maxpack.sums): it cannot be verified". 0, or -1 with e set.
int mp_ffpkg_info(const char *path, FILE *out, mp_err *e);

#endif
