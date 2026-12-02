// SPDX-License-Identifier: GPL-3.0-or-later
// MaxPack .ffpfs images: a game folder inside an unsigned PFS image (MkPFS's raw layout, every file stored as is)
// that the PS5 mounts, with maxpack.sums at its root. The format is in docs/pfs-image.md. The writer
// (mp_ffpfs_out.c) is a packing output; the name rule, the layout check (mp_pfs_check.c) and the quick verify
// (mp_pfs_verify.c) are built by MaxPack for the console too, so they have no global state and no OS call outside
// mp_platform.h.
#ifndef MP_FFPFS_H
#define MP_FFPFS_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

#include "mp_err.h"
#include "mp_exfat.h"
#include "mp_image.h"
#include "mp_pack.h"

#define MP_FFPFS_STEM_MAX 63   // bytes of an image's name without .ffpfs or .ffpfsc

// The read-back after writing: its progress and what may cancel it (as for an .exfat).
typedef mp_exfat_opts mp_ffpfs_opts;

// The image at path as a packing output, with the life cycle of mp_pack_out_ffpkg: o NULL is no progress and no
// cancel; the file must not exist; plan checks every name at once (each refused one on stderr as "bad name:
// <path>: <why>"), that the tree is a game's (eboot.bin and sce_sys/param.json at its root), takes the metadata
// blocks of the largest tree the plan allows (every file, every volume, maxpack.sums) and creates the file cut to
// them. Every file then streams forward from the next free block, contiguous; finish writes maxpack.sums last, lays
// the metadata of the files written (header, inodes, super-root, path table, resolver, folders) from block 0, cuts
// the file to the end of maxpack.sums and reads it back before it counts as done. destroy deletes an image that
// did not finish.
int mp_pack_out_ffpfs(const char *path, const mp_ffpfs_opts *o, mp_pack_out *out, mp_err *e);
// Why the output stopped, as a code for a front end: NULL, "bad_names", "not_a_game" or "verify_failed".
const char *mp_pack_out_ffpfs_code(const mp_pack_out *out);

// 1 when the file name of path is <stem>.ffpfs (or <stem>.ffpfsc) (ASCII case-insensitive), or that name and
// .maxpack-tmp, with a stem of 1 to MP_FFPFS_STEM_MAX bytes; else 0.
int mp_ffpfs_image_name_ok(const char *path);
int mp_ffpfsc_image_name_ok(const char *path);

// What mp_pfs_check_image read of an image: its bytes, ndblock, the inode count, the inode-table blocks, the
// metadata blocks, the folders (uroot included) and files, the hashes the collision resolver holds, and the time
// of the header's inode-table record (gen_mtime).
typedef struct {
    uint64_t size, ndblock, ninodes, iblocks, meta_blocks, dirs, files;
    uint32_t collisions;
    int64_t time;
} mp_pfs_layout;

// Checks that img has the layout MaxPack writes (docs/pfs-image.md): the header's fields ("header: <what>"), the
// inode count and table, every inode's mode, flags, size and blocks ("inode N: <what>"), no two files' blocks
// overlapping, the super-root, the path table and the resolver recomputed from the tree ("flat_path_table",
// "collision_resolver"), each folder's entries in the Contract's order ("folder <path>"), and ndblock x 65536 the
// image's size. 0 and l filled, or -1 with e saying what does not match.
int mp_pfs_check_image(mp_image *img, mp_pfs_layout *l, mp_err *e);

// mp_pfs_check_image on the file at path.
int mp_ffpfs_check_layout(const char *path, mp_pfs_layout *l, mp_err *e);

// The quick verify of a MaxPack .ffpfs (mp_pfs_verify.c), as mp_ffpkg_verify_quick's: mp_ffpfs_check_layout, then
// every record of maxpack.sums read once through the PFS reader and hashed (a volume over bytes [64, end), its
// header by its own fields), then the files it does not list. A layout that fails on an image without maxpack.sums
// is another tool's: MP_QV_NOT_MAXPACK. Results, report, progress and cancel as mp_exfat_verify_quick's.
// Single-threaded.
int mp_ffpfs_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                          mp_qv_report *report, mp_err *e);

// ---- .ffpfsc: the game's own files in an inner .ffpfs, stored as one PFSC stream in an outer PFS image ---------

// The read-back after writing (its progress and what may cancel it) and how many threads deflate the blocks (0 is
// 1); the bytes do not depend on threads.
typedef struct {
    mp_qv_progress verify_progress;
    mp_qv_cancel verify_cancel;
    unsigned threads;
} mp_ffpfsc_opts;

// The .ffpfsc at path as a packing output (o NULL: no progress, no cancel, one thread); the file must not exist.
// plan refuses a role other than MP_ROLE_LOOSE or volumes ("a .ffpfsc holds the game's own files only"), checks
// every name at once and the game files as mp_pack_out_ffpfs does, lays out the whole inner image from the exact
// sizes (the files in mp_pfs_path_cmp order of path, then the blocks of maxpack.sums's largest size), creates the
// file and feeds the PFSC encoder the inner metadata, every block deflated but the inode block that holds
// maxpack.sums's inode, kept raw. file_begin takes only the next file of that order with its planned size and date
// ("not the planned file: <path>"); its bytes are streamed through the encoder, and file_end refuses one that got fewer
// ("smaller than planned"). finish writes maxpack.sums into its blocks, its inode into the raw block, the PFSC
// header and table and the outer image's blocks 0-5 (the inner file named <TITLE_ID>.ffpfs from the manifest's
// title_id, game.ffpfs without one), and reads the image back. destroy deletes an image that did not finish. There
// are no volumes (zpk is empty) and no packs_begin.
int mp_pack_out_ffpfsc(const char *path, const mp_ffpfsc_opts *o, mp_pack_out *out, mp_err *e);
// Why the output stopped, as a code for a front end: NULL, "bad_names", "not_a_game" or "verify_failed".
const char *mp_pack_out_ffpfsc_code(const mp_pack_out *out);

// What mp_ffpfsc_check_layout read: the outer file's bytes, the PFSC stream's stored bytes, its blocks (the inner
// image's ndblock), where its blocks start, how many are stored raw, the inner file's name, and the inner image's
// layout.
typedef struct {
    uint64_t size, stored, nblocks, data_start, raw_blocks;
    char inner[64];
    mp_pfs_layout in;
} mp_ffpfsc_layout;

// Checks the .ffpfsc at path: the outer image's structure ("outer: <what>": a header as MaxPack writes it, uroot
// holding one file, its flags 0x11, its blocks in the image), the PFSC header and table ("pfsc: <what>": the fields,
// offsets increasing from data_start, each block 1 to 65536 bytes, the last offset the stored length), then
// mp_pfs_check_image on the inner image read through the stream ("inner: <what>"). The outer image is checked for
// its structure only, so another tool's container of a MaxPack .ffpfs passes. 0 and l filled, or -1 with e set.
int mp_ffpfsc_check_layout(const char *path, mp_ffpfsc_layout *l, mp_err *e);

// The quick verify of a MaxPack .ffpfsc, as mp_ffpfs_verify_quick's with mp_ffpfsc_check_layout: the files of the
// inner image are read through the container, every block of theirs inflated.
int mp_ffpfsc_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                           mp_qv_report *report, mp_err *e);

// ---- reading a MaxPack .ffpfs and .ffpfsc through maxpack.sums (mp_exfat_read.c, the PC's: threads, cancel) --
// As for an .exfat (mp_exfat.h): MP_VERIFY_NOT_MAXPACK, MP_VERIFY_INVALID, mp_path_list and mp_exfat_why_text
// serve these kinds too, and each is the one core of mp_exfat_read.c for every kind.

// The full verify, with the signature and the meaning of mp_verify_ffpkg: the quick verify (mp_ffpfs_verify_quick),
// then each packed original decoded from the image's packs against its SHA-256; a replaced original is counted in
// files_skipped and said as "skipped: <path>: not in the .ffpfs (only a .p5z keeps it)". A .ffpfsc keeps every
// original loose and has no packs: its full verify is its quick one (mp_ffpfsc_verify_quick), files_skipped 0. An
// image of another tool (no maxpack.sums) is MP_VERIFY_NOT_MAXPACK.
int mp_verify_ffpfs(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e);
int mp_verify_ffpfsc(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e);

// The original dump into out_dir, as mp_unpack_original_exfat makes it of an .exfat; of a .ffpfsc, the whole dump
// (not_stored stays empty).
int mp_unpack_original_ffpfs(const char *path, const char *out_dir, unsigned threads, int progress,
                             mp_path_list *not_stored, mp_err *e);
int mp_unpack_original_ffpfsc(const char *path, const char *out_dir, unsigned threads, int progress,
                              mp_path_list *not_stored, mp_err *e);

// What the image holds, for people, as mp_exfat_info says it of an .exfat: "made by MaxPack", or for an image of
// another tool "not made by MaxPack (it has no maxpack.sums): it cannot be verified". 0, or -1 with e set.
int mp_ffpfs_info(const char *path, FILE *out, mp_err *e);
int mp_ffpfsc_info(const char *path, FILE *out, mp_err *e);

// ---- pack --ffpfsc: the game's original files into a .ffpfsc (mp_ffpfsc_pack.c, the PC's only) -----------------

// threads: deflating the blocks (0 is 1); progress: the phases on stderr; leave_out_leftovers: as mp_pack_opts's.
typedef struct {
    unsigned threads;
    int progress;
    int leave_out_leftovers;
} mp_ffpfsc_pack_opts;

// What it wrote: the original files and their bytes, the .ffpfsc's size, the TITLE_ID of sce_sys/param.json ("" if
// it gives none), the completeness of the source (counts only, as mp_pack_result's: a front end warns of what it
// lacks and of leftovers kept because nothing proves them not the game's), and why it stopped, as a code for a
// front end (NULL when it says none).
typedef struct {
    uint64_t files, bytes, output_size;
    char title_id[16];
    mp_complete complete;
    const char *code;
} mp_ffpfsc_pack_result;

// The original files of the game at src into the new .ffpfsc dst (D12): a .p5z's through mp_p5z_source; a MaxPack
// image's (mp_maximg_has_sums) through mp_import_open, once its maxpack.sums has no replaced original (else code
// "not_whole": "its original dump cannot be made whole: <n> files of it are only in a .p5z") and its quick verify
// passes (else code "bad_input": "the source image does not match its maxpack.sums: <path>: verify it"), the files
// its maxpack.sums lists as the originals, each checked against it as it is copied; any other source's through
// mp_import_open (its codes kept). Every file goes in loose, in mp_pfs_path_cmp order of path, with its own date;
// the manifest has every original with flags 0, level 0, a zero archive_id and the TITLE_ID, version and name of
// sce_sys/param.json. It owns the output (mp_pack_out_ffpfsc with o->threads, read back as verify --quick would) and
// deletes it on failure; its codes are the output's otherwise (bad_names, not_a_game, verify_failed). Phases on
// stderr as pack --exfat's: "Packing", then "Verifying the image" (a MaxPack image is checked first, "Checking the
// source image"); a cancel (mp_cancel_request) stops it with "cancelled". 0, or -1 with e set.
int mp_ffpfsc_pack(const char *src, const char *dst, const mp_ffpfsc_pack_opts *o, mp_ffpfsc_pack_result *r,
                   mp_err *e);

#endif
