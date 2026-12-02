// SPDX-License-Identifier: GPL-3.0-or-later
// Packing: from the original dump to an output (a folder for the console or a .p5z for the PC).
#ifndef MP_PACK_H
#define MP_PACK_H

#include <stddef.h>
#include <stdint.h>

#include "mp_complete.h"
#include "mp_zpk.h"

typedef struct {
    int level;                       // 1..22 (19)
    unsigned threads;
    int progress;
    const char *runtime;             // ampr-emu-ng's libSceAmpr.sprx, or NULL
    const char *const *keep_loose;
    size_t nkeep;
    uint64_t volume_limit;           // MP_ZPK_VOLUME_LIMIT
    // leave out what dump tools leave behind (mp_complete.h), only when the game's own list of the
    // original package's files proves it is not the game's (the dump tool's list does not): without
    // one, everything stays
    int leave_out_leftovers;
    // --dlc: the game's DLC (packages, folders or images) to pack with it, in this order (mp_dlc.h)
    const char *const *dlc;
    size_t ndlc;
    // --keep-packs: of a game packed already (mp_import.h), the chunks of its packs go into the output as they
    // are, decompressed only to hash them, and the output keeps their level (level is not used); else, and
    // for any other game, its files are compressed at level
    int keep_packs;
} mp_pack_opts;

void mp_pack_opts_default(mp_pack_opts *o);

enum {
    MP_ROLE_LOOSE = 0,   // loose file of the game
    MP_ROLE_VOLUME,      // ampr_zstd-NNN.pak (handled by the zpk sink)
    MP_ROLE_ZPK_INDEX,   // ampr_zstd.index
    MP_ROLE_IDX3,        // new ampr_emu.index
    MP_ROLE_RUNTIME,     // fakelib/libSceAmpr.sprx from --runtime
    MP_ROLE_ORIGINAL     // original file that the folder replaces (only for --original)
};

#define MP_MANIFEST_PACKED 1u     // its contents are in the packs
#define MP_MANIFEST_REPLACED 2u   // the folder carries another one; the original is kept apart

typedef struct {
    char *path;
    uint64_t size;
    int64_t mtime;
    uint8_t sha[32];
    uint32_t flags;
} mp_manifest_entry;

typedef struct mp_pack_manifest {
    mp_manifest_entry *v;   // one record per file of the original dump, in path order
    size_t n;
    char title_id[16], content_version[16], title_name[128];
    int level;
    uint8_t archive_id[16];
} mp_pack_manifest;

void mp_pack_manifest_free(mp_pack_manifest *m);

// What an output will get, told before the first file (an .exfat image lays itself out from it).
// mtime is the file's date, for an output that lays its inodes out at plan (the .ffpfsc, which refuses a file of
// another date); the other outputs ignore it, and 0 is fine for them.
typedef struct {
    const char *path;
    int role;
    uint64_t size_max;   // its size; for MP_ROLE_ZPK_INDEX, an upper bound
    int64_t mtime;
} mp_plan_file;

typedef struct {
    const mp_plan_file *files;    // every file file_begin will get but the originals
    size_t nfiles;
    uint32_t volumes_max;         // ampr_zstd-NNN.pak for NNN < volumes_max at most
    uint64_t volume_bytes_max;    // what the volumes take in all at most, their headers included
    size_t noriginals;            // the manifest finish will get: its records
    uint64_t original_path_bytes; // and the bytes of their paths
    int64_t gen_mtime;            // the date of the generated files: the game's newest
} mp_pack_plan;

// Packing output. Files arrive as a stream: begin, write..., end.
typedef struct mp_pack_out {
    mp_zpk_sink zpk;
    // Optional (NULL = nothing to do): called once before the first file, with what will come.
    int (*plan)(void *ctx, const mp_pack_plan *p, mp_err *e);
    int (*file_begin)(void *ctx, const char *rel, int role, uint64_t size, int64_t mtime, mp_err *e);
    int (*file_write)(void *ctx, const void *p, size_t n, mp_err *e);
    int (*file_end)(void *ctx, const uint8_t sha[32], mp_err *e);
    // Optional (NULL = nothing to do): called once after the loose files and before the packs, so
    // the output finishes what it still holds of the files before them and frees that memory first.
    int (*packs_begin)(void *ctx, mp_err *e);
    int (*finish)(void *ctx, const mp_pack_manifest *m, mp_err *e);
    void (*destroy)(void *ctx);
    void *ctx;
} mp_pack_out;

typedef struct {
    uint64_t loose_files, loose_bytes, packed_files, packed_bytes, stored_bytes, volumes;
    int runtime_without_zstd;   // the final libSceAmpr.sprx does not seem to read zstd packs
    char title_id[16];          // the TITLE_ID from sce_sys/param.json ("" if it gives none)
    mp_complete complete;       // the source against its list of the original package (counts only)
    uint64_t left_out_files, left_out_bytes;   // the leftovers left out (leave_out_leftovers)
    // the DLC packed with it: with files of their own (in addcont0/...), licenses only, and what the
    // files of the first take; when they stopped it, why, as a code (mp_dlc_attach), else NULL
    unsigned dlc_data, dlc_license;
    uint64_t dlc_bytes;
    const char *dlc_error;
    // made from a game packed already (mp_import.h): its packs ("zstd" or "lz4", static; NULL for a dump), their
    // zstd level (0 for LZ4), and whether their chunks were kept (only zstd chunks can be)
    int from_packed, packed_level, kept_packs;
    const char *packs;
    // why it stopped, as a code for a front end, when it says one (a packed game refused: mp_import.h), else NULL
    const char *code;
} mp_pack_result;

int mp_pack_run(const char *src_path, mp_pack_out *out, const mp_pack_opts *o, mp_pack_result *r,
                mp_err *e);

// ---- shared with growing a .p5z (mp_grow.c) -----------------------------------------------------

#define MP_RUNTIME_PATH "fakelib/libSceAmpr.sprx"
// 1 for the files of the dump that ampr_emu.index does not list (ampr_commands.bin, apr_emu.log); the
// dump's own ampr_emu.index is not listed either.
int mp_pack_idx3_skip(const char *path);
// 1 for a file that says the dump is packed already (ampr_zstd.index, ampr_zstd-*.pak).
int mp_pack_already_packed(const char *path);
// Copies file i of src to out as rel, with that role, in pieces through buf (4 MiB), and gives its SHA-256.
int mp_pack_copy_file(mp_source *src, size_t i, const char *rel, int role, mp_pack_out *out, uint8_t *buf,
                      uint8_t sha[32], mp_progress *prog, mp_err *e);
// The same with the date mtime given to the output instead of the source's.
int mp_pack_copy_file_as(mp_source *src, size_t i, const char *rel, int role, int64_t mtime, mp_pack_out *out,
                         uint8_t *buf, uint8_t sha[32], mp_progress *prog, mp_err *e);
// Writes the n bytes of p to out as rel.
int mp_pack_put_buffer(mp_pack_out *out, const char *rel, int role, const uint8_t *p, size_t n, int64_t mtime,
                       mp_err *e);
// The runtime given with --runtime (a file of 1 byte to 64 MiB): its bytes in *out (malloc'd), *len of them, and
// its date. 0, or -1 with e set and *out NULL.
int mp_pack_read_runtime(const char *path, uint8_t **out, size_t *len, int64_t *mtime, mp_err *e);

// Folder ready for the console. The folder must not exist or must be empty.
int mp_pack_out_dir(const char *out_dir, mp_pack_out *out, mp_err *e);

// ---- verify -------------------------------------------------------------------------------

typedef struct {
    uint64_t files_ok, files_bad, bytes_checked;
    uint64_t files_skipped;   // an .exfat: the originals it does not keep (mp_verify_exfat); else 0
} mp_verify_result;

// Checks the whole .p5z: each stored file and each packed file against the SHA-256 in the
// manifest. Returns 0 if it could check (failures go in files_bad and are listed on stderr).
int mp_verify_p5z(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e);
// Checks a packed folder (packs, blocks and ampr_emu.index). With against (the source),
// it also compares each file of the original game by SHA-256.
int mp_verify_folder(const char *dir, const char *against, unsigned threads, int progress,
                     mp_verify_result *r, mp_err *e);

#endif
