// SPDX-License-Identifier: GPL-3.0-or-later
// The PFSC encoder of a .ffpfsc: a stream of 64 KiB logical blocks, each a level-9 zlib stream or,
// when that is not shorter, the block as is, after the header and table mp_image.c's reader reads
// (see docs/superpowers/specs/2026-12-02-pfs-image-design.md, section 3 and D9). Blocks are
// deflated by the encoder's own workers in batches and appended in logical order; the bytes do not
// depend on the number of workers. No global state and no OS call outside mp_platform.h.
#ifndef MP_PFSC_ENC_H
#define MP_PFSC_ENC_H

#include <stddef.h>
#include <stdint.h>

#include "mp_err.h"
#include "mp_platform.h"

#define MP_PFSC_LEVEL 9
#define MP_PFSC_BLOCK 65536u

typedef struct mp_pfsc_enc mp_pfsc_enc;

// Where the blocks of a stream of nblocks blocks start, relative to the stream: the table (N + 1
// u64 at 0x400) rounded up to whole 64 KiB blocks, at least 0x10000.
uint64_t mp_pfsc_data_start(uint64_t nblocks);

// A stream of nblocks logical blocks written into f from file offset `at` (f stays the caller's
// and must outlive the encoder). threads: how many deflate at once, the caller's thread included
// (0 is 1). 0, or -1 (e set).
int mp_pfsc_enc_new(mp_wfile *f, uint64_t at, uint64_t nblocks, unsigned threads, mp_pfsc_enc **out,
                    mp_err *e);
// The next n logical bytes. Full blocks are deflated in batches and written in order. Bytes past
// nblocks blocks fail ("more blocks than planned").
int mp_pfsc_enc_put(mp_pfsc_enc *z, const void *p, size_t n, mp_err *e);
// Zeros up to the next block boundary (nothing at a boundary).
int mp_pfsc_enc_pad(mp_pfsc_enc *z, mp_err *e);
// At a block boundary: the next block, stored raw as zeros; *off is its offset in the file, where
// the caller writes its real 65536 bytes after mp_pfsc_enc_finish.
int mp_pfsc_enc_raw_block(mp_pfsc_enc *z, uint64_t *off, mp_err *e);
// Fails unless exactly nblocks blocks came ("fewer blocks than planned"); writes the last blocks,
// the header and the table. *stored is the stream's length (its end is at + *stored).
int mp_pfsc_enc_finish(mp_pfsc_enc *z, uint64_t *stored, mp_err *e);
// Joins the workers and frees z (NULL is fine). Writes nothing.
void mp_pfsc_enc_free(mp_pfsc_enc *z);

#endif
