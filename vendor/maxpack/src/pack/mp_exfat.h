// SPDX-License-Identifier: GPL-3.0-or-later
// MaxPack .exfat images: a game folder inside an exFAT volume that the PS5 mounts, with maxpack.sums hidden
// at its root. The format is in docs/exfat-image.md. The writer (mp_exfat_out.c) is a packing output; the
// geometry, the name rule and the layout check (mp_exfat_check.c) are built by MaxPack for the console too, so
// they have no global state and no OS call outside mp_platform.h.
#ifndef MP_EXFAT_H
#define MP_EXFAT_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

#include "mp_err.h"
#include "mp_pack.h"
#include "mp_verify_quick.h"

#define MP_EXFAT_CLUSTER 65536u              // bytes per cluster (shift 7 of 512-byte sectors)
#define MP_EXFAT_SPARE_MIN (64ull << 20)     // the free clusters an image ends with: 0.5 % of its data,
#define MP_EXFAT_SPARE_MAX (512ull << 20)    // within these
#define MP_EXFAT_STEM_MAX 63                 // bytes of an image's name without .exfat

// Where the heap starts for a number of clusters: bitmap_clusters, the least that hold one bit for each of
// those clusters and for themselves; count_max = clusters + bitmap_clusters; fat_sectors, FatLength (the
// FAT of count_max clusters, rounded up to 128 sectors); heap_sector = 128 + fat_sectors.
typedef struct {
    uint32_t bitmap_clusters;
    uint64_t count_max;
    uint32_t fat_sectors, heap_sector;
} mp_exfat_geom;

// clusters: every cluster but the bitmap's own.
void mp_exfat_geometry(uint64_t clusters, mp_exfat_geom *g);

// The read-back after writing: its progress and what may cancel it (NULL members: none).
typedef struct {
    mp_qv_progress verify_progress;
    mp_qv_cancel verify_cancel;
} mp_exfat_opts;

// The image at path as a packing output; o NULL: no progress and no cancel. The file must not exist: it is
// created by plan (a refused plan leaves nothing) and deleted by destroy unless finish succeeded. plan is
// required, before any file: it checks every name at once (each refused one on stderr as "bad name: <path>:
// <why>"), that the tree is a game's (eboot.bin and sce_sys/param.json at its root), and lays out the image.
// Then every file starts at the next free cluster, in the order they come; finish writes maxpack.sums last,
// then the bitmap, the FAT, every folder and both boot regions, cuts the file to its size and reads it back
// (layout and mp_exfat_verify_quick, with opts) before it counts as done.
int mp_pack_out_exfat(const char *path, const mp_exfat_opts *o, mp_pack_out *out, mp_err *e);
// Why the output stopped, as a code for a front end: NULL, "bad_names", "not_a_game" or "verify_failed" (finish
// read the image back and it does not match what was written; destroy deletes it). A read-back that its cancel
// stops is a cancel as any pack's: e says "cancelled", the code is NULL and destroy deletes the image too.
const char *mp_pack_out_exfat_code(const mp_pack_out *out);

// 1 when the file name of path is <stem>.exfat (ASCII case-insensitive) or <stem>.exfat.maxpack-tmp, with a stem
// of 1 to MP_EXFAT_STEM_MAX bytes; else 0.
int mp_exfat_image_name_ok(const char *path);

// What mp_exfat_check_layout read of an image: its size, ClusterCount, the bitmap's DataLength, FatLength,
// ClusterHeapOffset, the first clusters of the bitmap, the up-case table and the root, and the label (ASCII,
// "" without one).
typedef struct {
    uint64_t size, cluster_count, bitmap_len;
    uint32_t fat_sectors, heap_sector, bitmap_cluster, upcase_cluster, root_cluster;
    char label[12];
} mp_exfat_layout;

// Checks that the image at path has the layout MaxPack writes (docs/exfat-image.md): the boot sector's fields,
// its checksum and its backup, the bitmap's length and the standard up-case table. 0 and l filled, or -1 with
// e saying what does not match.
int mp_exfat_check_layout(const char *path, mp_exfat_layout *l, mp_err *e);

// The quick verify of a MaxPack .exfat: the layout (mp_exfat_check_layout), then each file maxpack.sums lists
// (a volume over bytes [64, end), its header by its own fields) read once in 4 MiB pieces and hashed, then
// the files of the image it does not list. report as for mp_p5z_verify_quick: version 1, volumes and files the
// stored records, total their sizes. MP_QV_ERROR when the layout or maxpack.sums is damaged or the image
// cannot be read (e says which), MP_QV_NOT_MAXPACK for an image without maxpack.sums. Single-threaded, no
// global state; progress and cancel may be NULL, e may be NULL.
int mp_exfat_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                          mp_qv_report *report, mp_err *e);

// ---- reading a MaxPack .exfat through its maxpack.sums (mp_exfat_read.c, the PC's: threads, cancel) ----------

// An exFAT image without maxpack.sums, made by another tool: there is nothing to check it against, nor to
// rebuild the dump from. e says "<path> cannot be verified: it was not made by MaxPack (it has no maxpack.sums)".
#define MP_VERIFY_NOT_MAXPACK (-2)
// An image it cannot check against its maxpack.sums: its layout or maxpack.sums is damaged, or it cannot be read
// as an exFAT image (what mp_exfat_verify_quick returns MP_QV_ERROR for; e says which). A front end says it as
// verify --quick says that (invalid).
#define MP_VERIFY_INVALID (-3)

// What a report's why ("sha256", "header", "read", "missing", "size", "extra") says of a file of an .exfat or an
// .ffpkg, in words for its FAILED line; another why, as it is.
const char *mp_exfat_why_text(const char *why);

// The full verify of a MaxPack .exfat: the quick verify (mp_exfat_verify_quick: the layout, each stored file
// against maxpack.sums, what it does not list), then each packed original decoded from the image's packs
// against its SHA-256, in parallel as mp_verify_p5z does. files_ok and files_bad count the stored files and the
// packed originals; a loose original is its stored copy and is not counted again (that maxpack.sums gives it
// the same size and SHA-256 is checked); a replaced original, which only a .p5z keeps, is counted in
// files_skipped and said on stderr as "skipped: <path>: not in the .exfat (only a .p5z keeps it)". The
// failures are listed on stderr as mp_verify_p5z lists them ("FAILED: <path>: <why>"). 0 when it could check,
// MP_VERIFY_NOT_MAXPACK, MP_VERIFY_INVALID (a damaged layout or maxpack.sums, an image it cannot read), or -1
// with e set (out of memory, a cancel).
int mp_verify_exfat(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e);

// Paths, each from malloc.
typedef struct {
    char **v;
    size_t n;
} mp_path_list;
void mp_path_list_free(mp_path_list *l);   // and empties it

// The original dump of a MaxPack .exfat into out_dir (new, or an empty folder): every original but the
// replaced ones, the loose ones from their copy in the image and the packed ones decoded from its packs, each
// checked against its SHA-256 in maxpack.sums and dated as it was, threads at a time. not_stored gets the
// replaced ones, which only a .p5z keeps, in path order (empty when it fails). 0, MP_VERIFY_NOT_MAXPACK or
// MP_VERIFY_INVALID (an image or a maxpack.sums it cannot read: nothing is made), or -1 with e set; what it
// wrote is left for the caller to delete.
int mp_unpack_original_exfat(const char *path, const char *out_dir, unsigned threads, int progress,
                             mp_path_list *not_stored, mp_err *e);

// What an .exfat holds, for people (as mp_p5z_info for a .p5z): title, ID, version, files, packs and size, and
// whether MaxPack made it (an image without maxpack.sums is described from its files, and cannot be verified).
// 0, or -1 with e set when it cannot be read.
int mp_exfat_info(const char *path, FILE *out, mp_err *e);

#endif
