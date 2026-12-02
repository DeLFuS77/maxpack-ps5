// SPDX-License-Identifier: GPL-3.0-or-later
// PFS format primitives the .ffpfs and .ffpfsc writers, their layout check and the console share:
// the names a PFS image MaxPack writes refuses, the flat path table's hash, MkPFS's inode numbering
// and the metadata region (header, inode table, super-root, path table, collision resolver or spare
// block, folders) an unsigned PFS image starts with. The layout is MkPFS's (PSBrew/MkPFS, GPL-3.0;
// no code taken); see docs/superpowers/specs/2026-12-02-pfs-image-design.md, section 2.
// No global state and no OS call outside mp_platform.h.
#ifndef MP_PFS_FMT_H
#define MP_PFS_FMT_H

#include <stddef.h>
#include <stdint.h>

#include "mp_err.h"
#include "mp_exfat_fmt.h"

#define MP_PFS_BSIZE 65536u     // block size
#define MP_PFS_MAGIC 20130315u
#define MP_PFS_VERSION 2
#define MP_PFS_MODE 0x8u        // case-insensitive; not signed, not encrypted, 32-bit inodes
#define MP_PFS_INODE 0xA8u      // bytes of an unsigned 32-bit inode
#define MP_PFS_IPB 390u         // inodes per block (the last 16 bytes of a table block are zero)
#define MP_PFS_NAME_MAX 255

// The flat path table's hash of "/" + path (path without a leading '/'): h = h * 31 + c over its
// bytes, each ASCII letter uppercased, modulo 2^32.
uint32_t mp_pfs_hash(const char *path);

// The bytes of a folder entry whose name is namelen bytes: (16 + namelen + 1 + 7) & ~7.
size_t mp_pfs_dirent_size(size_t namelen);

// The order of paths and names in a PFS image: bytes compared after ASCII lowercasing (<0, 0, >0).
int mp_pfs_path_cmp(const char *a, const char *b);

// Checks the names of the files in paths ('/' separated, relative, distinct; the folders are
// derived) all at once, with the contract of mp_ufs2_check_names (a path given twice is one file,
// not a refusal): 0 when it checked, *bad an array of *nbad entries in strcmp order of path (NULL
// when none) to free with mp_exfat_bad_free; -1 when out of memory. A folder that cannot be held
// is listed by its own path (the root as "/"). why is one of the static codes:
//   "empty", "too_long" (a name over 255 bytes), "not_ascii" (a byte of 0x80 or more),
//   "forbidden_char" ('\', a byte below 0x20 or 0x7F, "." or ".."), "case_clash" (the later in
//   strcmp order of two names of one folder equal but for ASCII case), "too_deep" (over 64 folder
//   levels), "path_too_long" (1018 bytes or more), "file_and_folder", "folder_too_big" (its entries
//   pass 256 MiB, or it has more subfolders than its 16-bit link count holds), "reserved"
//   (maxpack.sums at the root, ASCII case-insensitive).
int mp_pfs_check_names(const char *const *paths, size_t n, mp_exfat_bad **bad, size_t *nbad,
                       mp_err *e);

// 1 when the first 0x28 bytes of the file are a PFS header: version 1 or 2 (u64 at 0), the magic
// (u64 at 8), a mode (u16 at 0x1C) without 0x1 (signed) or 0x4 (encrypted), and a block size (u32
// at 0x20) that is a power of two from 4096 to 1 MiB; else 0 (also for a missing or short file).
int mp_pfs_is_image(const char *path);

// The tree of a PFS image: its folders (implied by the files' paths) and files, numbered as MkPFS
// numbers them: 0 the super-root, 1 flat_path_table, 2 collision_resolver (only when two paths
// share a hash), then uroot, every other folder and every file, each group in mp_pfs_path_cmp
// order of path.
typedef struct mp_pfs_tree mp_pfs_tree;

// Builds the tree of the files in paths, which must be distinct and pass mp_pfs_check_names
// (maxpack.sums at the root aside). The paths are copied. 0, or -1 with e set (out of memory, a
// path given twice or two equal but for ASCII case, or a path that is also a folder).
int mp_pfs_tree_new(const char *const *paths, size_t n, mp_pfs_tree **out, mp_err *e);
uint32_t mp_pfs_tree_inodes(const mp_pfs_tree *t);              // the inode count
uint32_t mp_pfs_tree_ino(const mp_pfs_tree *t, size_t i);       // the inode of paths[i]

// The blocks of the metadata region: header, inode table, super-root, path table, the resolver or
// the spare block, and every folder's entries (uroot's first, then in inode order).
uint64_t mp_pfs_meta_blocks(const mp_pfs_tree *t);

// Where a file is: db0 its first block, size its stored bytes (the PFSC stream when compressed),
// size2 its logical bytes, mtime its date (in all four times), compressed its PFSC flag (0x1).
typedef struct {
    uint64_t db0, size, size2;
    int64_t mtime;
    int compressed;
} mp_pfs_place;

// The metadata region of the tree, mp_pfs_meta_blocks(t) * 65536 bytes (malloc'd, *region), laid
// from block 0: files[i] is where paths[i] is, gen_mtime the time of everything but the files, and
// ndblock the blocks of the whole image (the header's). 0, or -1 with e set when out of memory or
// when a file's blocks start inside the region, pass ndblock or block 2^31.
int mp_pfs_meta(const mp_pfs_tree *t, const mp_pfs_place *files, int64_t gen_mtime,
                uint64_t ndblock, uint8_t **region, mp_err *e);

// The block of the region that holds inode ino.
uint64_t mp_pfs_meta_inode_block(const mp_pfs_tree *t, uint32_t ino);

void mp_pfs_tree_free(mp_pfs_tree *t);  // t may be NULL

#endif
