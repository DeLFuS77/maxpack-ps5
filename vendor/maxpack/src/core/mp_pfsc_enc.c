// SPDX-License-Identifier: GPL-3.0-or-later
// The PFSC encoder: full blocks gather in a batch; the batch's blocks are deflated by the workers
// and the caller's thread, each taking the next block by index, then the caller writes the batch's
// outputs in logical order before filling the next one. Each block is one compress2 call on its
// own bytes, so the stream does not depend on which thread deflated what. The header and the table
// are written at finish (their room, up to data_start, is left before the first block).
#include "mp_pfsc_enc.h"

#include <inttypes.h>
#include <stdlib.h>
#include <string.h>
#include <zlib.h>

#include "mp_image.h"

#define BS MP_PFSC_BLOCK
#define BATCH 64u          // blocks deflated at once
#define TABLE_AT 0x400u    // where the table starts, as MkPFS writes it

struct mp_pfsc_enc {
    mp_wfile *f;
    uint64_t at, nblocks, data_start;
    uint64_t *offs;   // nblocks + 1 offsets, relative to the stream
    uint64_t done;    // blocks written to the file
    uint64_t pos;     // where the next block goes, relative to the stream
    int broken;       // a call failed, or finish ran: nothing more is taken
    // the batch: nb full blocks and fill bytes of the next one in `in`; outputs in `out`
    uint8_t *in, *out;
    uint32_t outlen[BATCH];
    int how[BATCH];   // 0 deflated, 1 stored as is, -1 zlib failed
    unsigned nb;
    size_t fill;
    // the workers
    mp_mutex *mu;
    mp_cond *go, *idle;
    mp_thread *th[BATCH];
    unsigned nth;
    unsigned job_n, job_next, job_done;
    uint64_t gen;
    int quit;
};

uint64_t mp_pfsc_data_start(uint64_t nblocks) {
    uint64_t end = TABLE_AT + (nblocks + 1) * 8;
    uint64_t r = (end + BS - 1) / BS * BS;
    return r < BS ? BS : r;
}

static void wr32(uint8_t *p, uint32_t v) {
    for (int i = 0; i < 4; i++) p[i] = (uint8_t)(v >> (8 * i));
}
static void wr64(uint8_t *p, uint64_t v) {
    wr32(p, (uint32_t)v);
    wr32(p + 4, (uint32_t)(v >> 32));
}

// Block i of the batch: a zlib stream shorter than a block, or the block as is.
static void deflate_one(mp_pfsc_enc *z, unsigned i) {
    uLongf n = BS - 1;
    int rc = compress2(z->out + (size_t)i * BS, &n, z->in + (size_t)i * BS, BS, MP_PFSC_LEVEL);
    if (rc == Z_OK) {
        z->outlen[i] = (uint32_t)n;
        z->how[i] = 0;
    } else {
        z->how[i] = rc == Z_BUF_ERROR ? 1 : -1;   // Z_BUF_ERROR: not shorter than the block
    }
}

// Takes blocks of the current batch until none is left; called with mu held, returns with it held.
static void take_jobs(mp_pfsc_enc *z) {
    while (z->job_next < z->job_n) {
        unsigned i = z->job_next++;
        mp_mutex_unlock(z->mu);
        deflate_one(z, i);
        mp_mutex_lock(z->mu);
        if (++z->job_done == z->job_n) mp_cond_signal(z->idle);
    }
}

static void worker(void *arg) {
    mp_pfsc_enc *z = arg;
    uint64_t seen = 0;
    mp_mutex_lock(z->mu);
    for (;;) {
        while (!z->quit && z->gen == seen) mp_cond_wait(z->go, z->mu);
        if (z->quit) break;
        seen = z->gen;
        take_jobs(z);
    }
    mp_mutex_unlock(z->mu);
}

static int fail(mp_pfsc_enc *z, mp_err *e, const char *msg) {
    z->broken = 1;
    mp_err_set(e, "PFSC stream: %s", msg);
    return -1;
}

static int pwrite_at(mp_pfsc_enc *z, const void *p, size_t n, uint64_t rel, mp_err *e) {
    if (mp_wfile_pwrite(z->f, p, n, z->at + rel, e) != 0) {
        z->broken = 1;
        return -1;
    }
    return 0;
}

// Deflates the batch's full blocks and appends them in order.
static int flush(mp_pfsc_enc *z, mp_err *e) {
    if (z->nb == 0) return 0;
    mp_mutex_lock(z->mu);
    z->job_n = z->nb;
    z->job_next = z->job_done = 0;
    z->gen++;
    mp_cond_broadcast(z->go);
    take_jobs(z);
    while (z->job_done < z->job_n) mp_cond_wait(z->idle, z->mu);
    mp_mutex_unlock(z->mu);
    // gather the outputs at the front of `out` (block i's never starts after i * BS)
    size_t w = 0;
    for (unsigned i = 0; i < z->nb; i++) {
        if (z->how[i] < 0) return fail(z, e, "zlib failed (out of memory)");
        z->offs[z->done + i] = z->pos + w;
        if (z->how[i] == 1) {
            memcpy(z->out + w, z->in + (size_t)i * BS, BS);
            w += BS;
        } else {
            memmove(z->out + w, z->out + (size_t)i * BS, z->outlen[i]);
            w += z->outlen[i];
        }
    }
    if (pwrite_at(z, z->out, w, z->pos, e) != 0) return -1;
    z->pos += w;
    z->done += z->nb;
    z->nb = 0;
    return 0;
}

static int usable(mp_pfsc_enc *z, mp_err *e) {
    if (!z->broken) return 0;
    mp_err_set(e, "PFSC stream: already finished or failed");
    return -1;
}

// The block in the making is complete.
static int block_full(mp_pfsc_enc *z, mp_err *e) {
    z->fill = 0;
    return ++z->nb == BATCH ? flush(z, e) : 0;
}

int mp_pfsc_enc_new(mp_wfile *f, uint64_t at, uint64_t nblocks, unsigned threads, mp_pfsc_enc **out,
                    mp_err *e) {
    *out = NULL;
    if (nblocks > MP_PFSC_MAX_LOGICAL / BS) {
        mp_err_set(e, "PFSC stream: %" PRIu64 " blocks is too many", nblocks);
        return -1;
    }
    mp_pfsc_enc *z = calloc(1, sizeof *z);
    if (z) {
        z->offs = malloc((size_t)(nblocks + 1) * 8);
        z->in = malloc((size_t)BATCH * BS);
        z->out = malloc((size_t)BATCH * BS);
        z->mu = mp_mutex_new();
        z->go = mp_cond_new();
        z->idle = mp_cond_new();
    }
    if (!z || !z->offs || !z->in || !z->out || !z->mu || !z->go || !z->idle) {
        mp_pfsc_enc_free(z);
        mp_err_set(e, "out of memory");
        return -1;
    }
    z->f = f;
    z->at = at;
    z->nblocks = nblocks;
    z->data_start = mp_pfsc_data_start(nblocks);
    z->pos = z->data_start;
    if (threads == 0) threads = 1;
    if (threads > BATCH) threads = BATCH;
    // The caller's thread deflates too. A worker that cannot start only makes it slower: the bytes
    // are the same with any number of them.
    while (z->nth + 1 < threads && mp_thread_start(&z->th[z->nth], worker, z) == 0) z->nth++;
    *out = z;
    return 0;
}

int mp_pfsc_enc_put(mp_pfsc_enc *z, const void *p, size_t n, mp_err *e) {
    if (usable(z, e) != 0) return -1;
    const uint8_t *s = p;
    while (n) {
        if (z->fill == 0 && z->done + z->nb == z->nblocks) return fail(z, e, "more blocks than planned");
        size_t k = BS - z->fill;
        if (k > n) k = n;
        memcpy(z->in + (size_t)z->nb * BS + z->fill, s, k);
        z->fill += k;
        s += k;
        n -= k;
        if (z->fill == BS && block_full(z, e) != 0) return -1;
    }
    return 0;
}

int mp_pfsc_enc_pad(mp_pfsc_enc *z, mp_err *e) {
    if (usable(z, e) != 0) return -1;
    if (z->fill == 0) return 0;
    memset(z->in + (size_t)z->nb * BS + z->fill, 0, BS - z->fill);
    return block_full(z, e);
}

int mp_pfsc_enc_raw_block(mp_pfsc_enc *z, uint64_t *off, mp_err *e) {
    if (usable(z, e) != 0) return -1;
    if (z->fill) {
        mp_err_set(e, "PFSC stream: a raw block must start at a block boundary");
        return -1;   // the stream stays usable
    }
    if (z->done + z->nb == z->nblocks) return fail(z, e, "more blocks than planned");
    if (flush(z, e) != 0) return -1;
    memset(z->in, 0, BS);
    z->offs[z->done] = z->pos;
    if (pwrite_at(z, z->in, BS, z->pos, e) != 0) return -1;
    *off = z->at + z->pos;
    z->pos += BS;
    z->done++;
    return 0;
}

int mp_pfsc_enc_finish(mp_pfsc_enc *z, uint64_t *stored, mp_err *e) {
    if (usable(z, e) != 0) return -1;
    if (flush(z, e) != 0) return -1;
    if (z->fill || z->done != z->nblocks) return fail(z, e, "fewer blocks than planned");
    z->offs[z->nblocks] = z->pos;
    // the header, zeros up to the table
    uint8_t *b = z->in;
    memset(b, 0, TABLE_AT);
    memcpy(b, "PFSC", 4);
    wr32(b + 0x04, 0);
    wr32(b + 0x08, 6);
    wr32(b + 0x0C, BS);
    wr64(b + 0x10, BS);
    wr64(b + 0x18, TABLE_AT);
    wr64(b + 0x20, z->data_start);
    wr64(b + 0x28, z->nblocks * BS);
    if (pwrite_at(z, b, TABLE_AT, 0, e) != 0) return -1;
    // the table, a batch buffer at a time
    uint64_t rel = TABLE_AT;
    for (uint64_t i = 0; i <= z->nblocks;) {
        size_t k = (size_t)BATCH * BS / 8;
        if (k > z->nblocks + 1 - i) k = (size_t)(z->nblocks + 1 - i);
        for (size_t j = 0; j < k; j++) wr64(b + 8 * j, z->offs[i + j]);
        if (pwrite_at(z, b, 8 * k, rel, e) != 0) return -1;
        rel += 8 * k;
        i += k;
    }
    // zeros up to the first block (less than a block: data_start is the table rounded up)
    memset(b, 0, BS);
    if (rel < z->data_start && pwrite_at(z, b, (size_t)(z->data_start - rel), rel, e) != 0) return -1;
    z->broken = 1;   // finished: nothing more is taken
    *stored = z->pos;
    return 0;
}

void mp_pfsc_enc_free(mp_pfsc_enc *z) {
    if (!z) return;
    if (z->nth) {
        mp_mutex_lock(z->mu);
        z->quit = 1;
        mp_cond_broadcast(z->go);
        mp_mutex_unlock(z->mu);
        for (unsigned i = 0; i < z->nth; i++) mp_thread_join(z->th[i]);
    }
    mp_cond_free(z->go);
    mp_cond_free(z->idle);
    mp_mutex_free(z->mu);
    free(z->offs);
    free(z->in);
    free(z->out);
    free(z);
}
