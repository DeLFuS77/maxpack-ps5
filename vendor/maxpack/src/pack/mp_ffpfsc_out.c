// SPDX-License-Identifier: GPL-3.0-or-later
// The .ffpfsc image output (docs/pfs-image.md): the game's own files in an inner .ffpfs, stored as one PFSC stream
// of 64 KiB zlib blocks in an outer PFS image, as MkPFS's two passes make it (PSBrew/MkPFS, GPL-3.0; no code
// taken). A .ffpfsc has no volumes, so plan knows every file's size and date: it lays the whole inner image out
// then (the files in mp_pfs_path_cmp order, then the blocks of maxpack.sums's largest size) and feeds the encoder
// its metadata, every block deflated but the inode block that holds maxpack.sums's inode, kept raw. The files then
// stream through the encoder in that order. finish puts maxpack.sums into its blocks, writes its inode into the raw
// block, the PFSC header and table and the outer image's blocks 0-5, and reads the image back.
// MaxPack for the console builds this file too: no global state and no OS call outside mp_platform.h.
#include <stdlib.h>
#include <string.h>

#include "mp_ffpfs.h"
#include "mp_hash.h"
#include "mp_maximg.h"
#include "mp_pfs_fmt.h"
#include "mp_pfsc_enc.h"
#include "mp_platform.h"
#include "mp_sums.h"

#define BS ((uint64_t)MP_PFS_BSIZE)
#define BLOCKS_MAX 0x80000000ull   // block numbers are signed 32-bit in an inode
#define OUTER_META 6u              // the outer image's blocks before the stream: header to uroot

typedef struct {
    char *path;
    uint64_t size;
    int64_t mtime;
    uint8_t sha[32];
} cfile;

typedef struct {
    char *path;
    mp_ffpfsc_opts opts;
    const char *code;
    int planned, created, finished;
    mp_wfile *f;
    mp_pfsc_enc *z;
    cfile *files;            // in mp_pfs_path_cmp order of path
    size_t nfiles, next;     // next: the file file_begin takes next
    const char **paths;      // the files' paths, then maxpack.sums: the tree's
    mp_pfs_tree *t;
    mp_pfs_place *pl;        // where paths[i] is
    uint64_t sums_max, nblocks;
    uint64_t raw_block, raw_off;   // the inner block kept raw, and where its bytes are in the file
    int64_t gen_mtime;
    cfile *cf;               // the file being written
    uint64_t got;
    mp_sha256 sha;
    uint8_t *zero;           // one block of zeros
} cout;

static int oom(mp_err *e) {
    mp_err_set(e, "out of memory");
    return -1;
}

static uint64_t blocks_of(uint64_t bytes) {
    uint64_t b = (bytes + BS - 1) / BS;
    return b ? b : 1;
}

static int cmp_file(const void *a, const void *b) {
    return mp_pfs_path_cmp(((const cfile *)a)->path, ((const cfile *)b)->path);
}

static int cmp_stored(const void *a, const void *b) {
    return strcmp(((const mp_sums_stored *)a)->path, ((const mp_sums_stored *)b)->path);
}

static int zero_blocks(cout *x, uint64_t n, mp_err *e) {
    for (uint64_t i = 0; i < n; i++)
        if (mp_pfsc_enc_put(x->z, x->zero, (size_t)BS, e) != 0) return -1;
    return 0;
}

// ---- plan ---------------------------------------------------------------------------------------------------

static int x_plan(void *ctx, const mp_pack_plan *p, mp_err *e) {
    cout *x = ctx;
    // 1. Every name at once, then the game; and only the game's own files.
    if (mp_maximg_plan_checks(&x->planned, p, mp_pfs_check_names, "a PFS", 1, &x->code, e) != 0) return -1;
    int own = p->volumes_max == 0;
    for (size_t i = 0; own && i < p->nfiles; i++) own = p->files[i].role == MP_ROLE_LOOSE;
    if (!own) {
        mp_err_set(e, "a .ffpfsc holds the game's own files only");
        return -1;
    }
    // 2. The files in the image's order, and the tree with maxpack.sums.
    x->gen_mtime = p->gen_mtime;
    size_t n = p->nfiles;
    x->files = calloc(n ? n : 1, sizeof *x->files);
    x->paths = malloc((n + 1) * sizeof *x->paths);
    x->pl = calloc(n + 1, sizeof *x->pl);
    x->zero = calloc(1, (size_t)BS);
    if (!x->files || !x->paths || !x->pl || !x->zero) return oom(e);
    uint64_t path_bytes = 0;
    for (size_t i = 0; i < n; i++) {
        cfile *f = &x->files[i];
        if (!(f->path = mp_strdup(p->files[i].path))) return oom(e);
        x->nfiles++;
        f->size = p->files[i].size_max;
        f->mtime = p->files[i].mtime;
        path_bytes += strlen(f->path);
    }
    if (n > 1) qsort(x->files, n, sizeof *x->files, cmp_file);
    for (size_t i = 0; i < n; i++) x->paths[i] = x->files[i].path;
    x->paths[n] = MP_EXFAT_SUMS;
    if (mp_pfs_tree_new(x->paths, n + 1, &x->t, e) != 0) return -1;
    x->sums_max = mp_sums_size_max(n, path_bytes, p->noriginals, p->original_path_bytes);
    // 3. Every block: the metadata, the files one after the other, maxpack.sums's largest size.
    uint64_t at = mp_pfs_meta_blocks(x->t);
    for (size_t i = 0; i < n; i++) {
        const cfile *f = &x->files[i];
        x->pl[i] = (mp_pfs_place){at, f->size, f->size, f->mtime, 0};
        at += blocks_of(f->size);
    }
    x->pl[n] = (mp_pfs_place){at, 0, 0, x->gen_mtime, 0};   // its size comes at finish
    at += blocks_of(x->sums_max);
    if (at >= BLOCKS_MAX) {
        mp_err_set(e, "the game is too large for a PFS image");
        return -1;
    }
    x->nblocks = at;
    x->raw_block = mp_pfs_meta_inode_block(x->t, mp_pfs_tree_ino(x->t, n));
    // 4. The file and the encoder after the outer image's blocks, fed the inner metadata.
    uint8_t *region = NULL;
    if (mp_pfs_meta(x->t, x->pl, x->gen_mtime, x->nblocks, &region, e) != 0) return -1;
    int rc = -1;
    if (mp_wfile_create(x->path, &x->f, e) != 0) goto done;
    x->created = 1;
    if (mp_pfsc_enc_new(x->f, OUTER_META * BS, x->nblocks, x->opts.threads, &x->z, e) != 0) goto done;
    for (uint64_t b = 0; b < mp_pfs_meta_blocks(x->t); b++) {
        if (b == x->raw_block ? mp_pfsc_enc_raw_block(x->z, &x->raw_off, e)
                              : mp_pfsc_enc_put(x->z, region + b * BS, (size_t)BS, e))
            goto done;
    }
    rc = 0;
done:
    free(region);
    return rc;
}

// ---- the files ----------------------------------------------------------------------------------------------

static int ready(const cout *x, mp_err *e) {
    if (!x->z || x->cf) {
        mp_err_set(e, !x->z ? "the image is not planned or is finished" : "a file is still open");
        return -1;
    }
    return 0;
}

static int x_begin(void *ctx, const char *rel, int role, uint64_t size, int64_t mtime, mp_err *e) {
    cout *x = ctx;
    if (ready(x, e) != 0) return -1;
    cfile *f = x->next < x->nfiles ? &x->files[x->next] : NULL;
    if (!f || role != MP_ROLE_LOOSE || strcmp(rel, f->path) != 0 || size != f->size || mtime != f->mtime) {
        mp_err_set(e, "not the planned file: %s", rel);
        return -1;
    }
    x->cf = f;
    x->got = 0;
    mp_sha256_init(&x->sha);
    return 0;
}

static int x_write(void *ctx, const void *p, size_t n, mp_err *e) {
    cout *x = ctx;
    if (!x->cf) {
        mp_err_set(e, "no file is open");
        return -1;
    }
    if (n > x->cf->size - x->got) {
        mp_err_set(e, "%s is larger than planned (%llu bytes)", x->cf->path, (unsigned long long)x->cf->size);
        return -1;
    }
    mp_sha256_update(&x->sha, p, n);
    x->got += n;
    return mp_pfsc_enc_put(x->z, p, n, e);
}

// The sha given is not used: the image's are those of the bytes that went into it.
static int x_end(void *ctx, const uint8_t sha[32], mp_err *e) {
    cout *x = ctx;
    (void)sha;
    cfile *f = x->cf;
    if (!f) {
        mp_err_set(e, "no file is open");
        return -1;
    }
    if (x->got != f->size) {
        mp_err_set(e, "%s is smaller than planned (%llu bytes of %llu)", f->path, (unsigned long long)x->got,
                   (unsigned long long)f->size);
        return -1;
    }
    if ((f->size ? mp_pfsc_enc_pad(x->z, e) : zero_blocks(x, 1, e)) != 0) return -1;
    mp_sha256_final(&x->sha, f->sha);
    x->cf = NULL;
    x->next++;
    return 0;
}

// ---- finish -------------------------------------------------------------------------------------------------

static int layout_of(const char *path, mp_err *e) {
    mp_ffpfsc_layout l;
    return mp_ffpfsc_check_layout(path, &l, e);
}

// The inner file's name: <TITLE_ID>.ffpfs, or game.ffpfs when the manifest gives no TITLE_ID a name can hold.
static void inner_name(const mp_pack_manifest *m, char name[32]) {
    const char *id = m->title_id;
    const char *end = memchr(id, 0, sizeof m->title_id);
    size_t n = end ? (size_t)(end - id) : sizeof m->title_id;
    int ok = n > 0 && n < sizeof m->title_id;
    for (size_t i = 0; ok && i < n; i++)
        ok = (id[i] >= 'A' && id[i] <= 'Z') || (id[i] >= 'a' && id[i] <= 'z') || (id[i] >= '0' && id[i] <= '9') ||
             id[i] == '-' || id[i] == '_';
    memcpy(name, ok ? id : "game", ok ? n : 4);
    memcpy(name + (ok ? n : 4), ".ffpfs", 7);
}

static int x_finish(void *ctx, const mp_pack_manifest *m, mp_err *e) {
    cout *x = ctx;
    if (ready(x, e) != 0) return -1;
    if (!m || (m->n && !m->v)) {
        mp_err_set(e, "the image has no manifest");
        return -1;
    }
    if (x->next < x->nfiles) {
        mp_err_set(e, "%s was planned but not written", x->files[x->next].path);
        return -1;
    }
    size_t n = x->nfiles;
    mp_sums_stored *st = malloc((n ? n : 1) * sizeof *st);
    char *text = NULL;
    size_t len = 0;
    uint8_t *region = NULL, *outer = NULL;
    mp_pfs_tree *ot = NULL;
    int rc = -1;
    if (!st) {
        oom(e);
        goto done;
    }
    // 1. maxpack.sums (records in strcmp order) into its blocks, zeros to its reservation.
    for (size_t i = 0; i < n; i++) {
        const cfile *f = &x->files[i];
        st[i] = (mp_sums_stored){f->path, f->size, f->mtime, {0}, MP_SUMS_FILE};
        memcpy(st[i].sha, f->sha, 32);
    }
    if (n > 1) qsort(st, n, sizeof *st, cmp_stored);
    if (mp_maximg_sums_text(m, st, n, 0, &text, &len, e) != 0) goto done;
    if (len > x->sums_max) {
        mp_err_set(e, "maxpack.sums is larger than planned");
        goto done;
    }
    uint64_t used = (len + BS - 1) / BS;
    if (mp_pfsc_enc_put(x->z, text, len, e) != 0 || mp_pfsc_enc_pad(x->z, e) != 0 ||
        zero_blocks(x, blocks_of(x->sums_max) - used, e) != 0)
        goto done;
    uint64_t stored = 0;
    if (mp_pfsc_enc_finish(x->z, &stored, e) != 0) goto done;
    // 2. The raw block with maxpack.sums's inode, now that its size is known.
    x->pl[n].size = x->pl[n].size2 = len;
    if (mp_pfs_meta(x->t, x->pl, x->gen_mtime, x->nblocks, &region, e) != 0 ||
        mp_wfile_pwrite(x->f, region + x->raw_block * BS, (size_t)BS, x->raw_off, e) != 0)
        goto done;
    // 3. The outer image: one compressed file in uroot, from block 6.
    char name[32];
    inner_name(m, name);
    const char *op[1] = {name};
    uint64_t ndblock = OUTER_META + blocks_of(stored);
    mp_pfs_place place = {OUTER_META, stored, x->nblocks * BS, x->gen_mtime, 1};
    if (mp_pfs_tree_new(op, 1, &ot, e) != 0) goto done;
    if (mp_pfs_meta_blocks(ot) != OUTER_META) {   // cannot happen: one file at the root
        mp_err_set(e, "the outer image's metadata is not %u blocks", OUTER_META);
        goto done;
    }
    if (mp_pfs_meta(ot, &place, x->gen_mtime, ndblock, &outer, e) != 0 ||
        mp_wfile_pwrite(x->f, outer, (size_t)(OUTER_META * BS), 0, e) != 0 ||
        mp_wfile_truncate(x->f, ndblock * BS, e) != 0)
        goto done;
    mp_wfile *f = x->f;
    x->f = NULL;
    if (mp_wfile_close(f, e) != 0) goto done;
    // 4. The read-back: the image as it lies on disk is checked as verify --quick would, before it is called done.
    if (mp_maximg_read_back(x->path, layout_of, mp_ffpfsc_verify_quick, &x->opts.verify_progress, &x->opts.verify_cancel,
                            &x->code, e) != 0)
        goto done;
    x->finished = 1;
    rc = 0;
done:
    free(st);
    free(text);
    free(region);
    free(outer);
    mp_pfs_tree_free(ot);
    return rc;
}

static void x_destroy(void *ctx) {
    cout *x = ctx;
    if (!x) return;
    mp_pfsc_enc_free(x->z);
    if (x->f) mp_wfile_close(x->f, NULL);
    if (x->created && !x->finished) mp_remove_file(x->path);   // a half-written image is no use
    for (size_t i = 0; i < x->nfiles; i++) free(x->files[i].path);
    free(x->files);
    free(x->paths);
    free(x->pl);
    free(x->zero);
    mp_pfs_tree_free(x->t);
    free(x->path);
    free(x);
}

const char *mp_pack_out_ffpfsc_code(const mp_pack_out *out) {
    return out && out->destroy == x_destroy && out->ctx ? ((const cout *)out->ctx)->code : NULL;
}

int mp_pack_out_ffpfsc(const char *path, const mp_ffpfsc_opts *o, mp_pack_out *out, mp_err *e) {
    memset(out, 0, sizeof *out);
    if (!path || !*path || mp_path_kind(path) != 0) {
        mp_err_set(e, "the output image already exists: %s", path ? path : "");
        return -1;
    }
    cout *x = calloc(1, sizeof *x);
    if (!x || !(x->path = mp_strdup(path))) {
        free(x);
        return oom(e);
    }
    if (o) x->opts = *o;
    out->plan = x_plan;
    out->file_begin = x_begin;
    out->file_write = x_write;
    out->file_end = x_end;
    out->finish = x_finish;
    out->destroy = x_destroy;
    out->ctx = x;
    return 0;
}
