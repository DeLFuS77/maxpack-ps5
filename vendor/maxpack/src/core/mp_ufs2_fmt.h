// SPDX-License-Identifier: GPL-3.0-or-later
// UFS2 format primitives the .ffpkg image writer, its layout check and the console's reader share:
// newfs's cylinder-group sizing for 64 KiB blocks and fragments, where FFS places a file's indirect
// blocks, the rules for the names an image refuses, and recognizing an image.
// No global state and no OS call outside mp_platform.h.
#ifndef MP_UFS2_FMT_H
#define MP_UFS2_FMT_H

#include <stddef.h>
#include <stdint.h>

#include "mp_err.h"
#include "mp_exfat_fmt.h"

#define MP_UFS2_BSIZE 65536u     // block size = fragment size (frag 1)
#define MP_UFS2_SBLOCK 65536u    // byte offset of the superblock (SBLOCK_UFS2)
#define MP_UFS2_MAGIC 0x19540119u
#define MP_UFS2_INOPB 256u       // inodes per block (256-byte ufs2_dinode)
#define MP_UFS2_NINDIR 8192u     // block pointers per indirect block
#define MP_UFS2_NDADDR 12        // direct block pointers in an inode
#define MP_UFS2_DIRBLK 512u      // directory chunk (DIRBLKSIZ)
#define MP_UFS2_SNAP ".snap"     // the folder newfs makes at the root

// The superblock fields newfs derives from the size, in frags (of 64 KiB) unless said otherwise.
// Field names follow struct fs without the fs_ prefix, as dumpfs prints them.
typedef struct {
    uint64_t size;  // frags in the file system
    uint32_t fpg, ipg, ncg, sblkno, cblkno, iblkno, dblkno;
    uint32_t cgsize;  // fs_cgsize: CGSIZE() rounded up to a frag (65536)
    uint32_t maxcontig, contigsumsize, maxbpg, avgfilesize, avgfpdir;
} mp_ufs2_geom;

// What newfs -O 2 -b 65536 -f 65536 -m 0 -S 4096 (FreeBSD 14.3 mkfs.c) gives a device of
// frags x 64 KiB. 14.3 shrinks fpg until the last group holds its metadata, so size == frags.
void mp_ufs2_geometry(uint64_t frags, mp_ufs2_geom *g);

// CGSIZE() of fs.h for a UFS2 group of fpg frags (frag 1) and ipg inodes: the bytes of its group
// header. fs_cgsize is this rounded up to a frag.
uint32_t mp_ufs2_cgsize(uint32_t fpg, uint32_t ipg, uint32_t contigsumsize);

// The indirect blocks FFS's sequential allocation places right before logical block lbn of a file:
// 1 before block 12 (single), 2 before 12 + 8192 (double, then its first single), 1 before each
// later run of 8192, 3 before 12 + 8192 + 8192^2 (triple, double, single), and in the triple range
// 2 before each later run of 8192^2 and 1 before each other run of 8192. Else 0.
uint64_t mp_ufs2_indirect_before(uint64_t lbn);
// The sum of mp_ufs2_indirect_before over the blocks 0 ... nblocks - 1 of a file.
uint64_t mp_ufs2_indirect_total(uint64_t nblocks);

// Checks the names of the files in paths (UTF-8, '/' separated, relative; the folders are derived)
// all at once, with the contract of mp_exfat_check_names: 0 when it checked, *bad an array of *nbad
// entries in strcmp order of path (NULL when none) to free with mp_exfat_bad_free; -1 when out of
// memory. A folder that cannot be held is listed by its own path (the root as "/"); the folder
// rules (file_and_folder, folder_too_big, reserved) are not applied under it again, but a path
// under it that breaks a rule of its own (empty ... path_too_long) is still listed. why is one of
// the static codes:
//   "empty", "too_long" (a name over 255 bytes), "forbidden_char" ('\', U+0000-001F, "." or ".."),
//   "not_utf8", "too_deep" (over 64 folder levels), "path_too_long" (6 + strlen(path) >= 1024),
//   "file_and_folder", "folder_too_big" (its entries pass 256 MiB, or it has more subfolders than
//   a link count of 32767 holds: 32765, 32764 at the root beside .snap), "reserved" (maxpack.sums,
//   ASCII case-insensitive, or .snap, at the root).
// '\', the control characters and non-UTF-8 are refused as policy: the engine's reader and
// maxpack.sums (TAB, LF and CR) cannot hold all of them.
int mp_ufs2_check_names(const char *const *paths, size_t n, mp_exfat_bad **bad, size_t *nbad,
                        mp_err *e);

// 1 when the 4 bytes at 65536 + 1372 are the UFS2 magic and the u64 at 65536 + 1000
// (fs_sblockloc) is 65536, both little-endian; else 0 (also for a missing or short file).
int mp_ufs2_is_image(const char *path);

#endif
