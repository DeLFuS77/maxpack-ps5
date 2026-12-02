// SPDX-License-Identifier: GPL-3.0-or-later
// A MaxPack image, .exfat, .ffpkg, .ffpfs or .ffpfsc, read through its maxpack.sums (see mp_exfat.h, mp_ffpkg.h and
// mp_ffpfs.h): the full verify, the original dump rebuilt from the image, and what info says of it. Each is one core
// for every kind,
// which opens the image with mp_maximg_open, runs mp_maximg_verify_quick and names it by mp_maximg_ext. The
// PC's only: it runs threads (mp_parallel_run) and stops on a cancel as pack and verify do (mp_cancel_check);
// the quick verify it begins with is the console's too.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_describe.h"
#include "mp_exfat.h"
#include "mp_exfat_fmt.h"
#include "mp_ffpfs.h"
#include "mp_ffpkg.h"
#include "mp_hash.h"
#include "mp_maximg.h"
#include "mp_parallel.h"
#include "mp_platform.h"
#include "mp_source_impl.h"
#include "mp_sums.h"
#include "mp_zpk.h"

#define PIECE (4u << 20)
#define MAX_LISTED 20                // FAILED lines, as mp_verify_p5z gives them
#define ZPK_INDEX "ampr_zstd.index"
#define ZPK_INDEX_MAX (512u << 20)   // what ampr-emu-ng takes (AMPR_EMU_PACK_INDEX_MAX_BYTES)

const char *mp_exfat_why_text(const char *why) {
    if (!strcmp(why, "sha256")) return "the SHA-256 does not match maxpack.sums";
    if (!strcmp(why, "header")) return "its 64-byte header is damaged or not of this image";
    if (!strcmp(why, "read")) return "its bytes could not be read";
    if (!strcmp(why, "missing")) return "maxpack.sums lists it, and the image does not have it";
    if (!strcmp(why, "size")) return "it is not the size maxpack.sums gives";
    if (!strcmp(why, "extra")) return "the image has it, and maxpack.sums does not list it";
    return why;
}

void mp_path_list_free(mp_path_list *l) {
    if (!l) return;
    for (size_t i = 0; i < l->n; i++) free(l->v[i]);
    free(l->v);
    l->v = NULL;
    l->n = 0;
}

// ---- the image, its maxpack.sums and its packs -----------------------------------------------------

typedef struct {
    mp_source *src;
    mp_sums sums;
    uint8_t *zidx;      // ampr_zstd.index, which z reads
    mp_zpk_volsrc vs;   // its volumes, the image's files
    mp_zpk *z;
} ximg;

static void ximg_close(ximg *x) {
    mp_zpk_close(x->z);
    mp_zpk_volsrc_free(&x->vs);
    free(x->zidx);
    mp_sums_free(&x->sums);
    mp_source_close(x->src);
    memset(x, 0, sizeof *x);
}

// The image at path, of the given kind, and its maxpack.sums: 0, MP_VERIFY_NOT_MAXPACK (it has none) or
// MP_VERIFY_INVALID (the image or its maxpack.sums cannot be read), with e set as the quick verify sets it.
static int ximg_open(const char *path, int kind, ximg *x, mp_err *e) {
    memset(x, 0, sizeof *x);
    if (mp_maximg_open(path, kind, &x->src, e) != 0) return MP_VERIFY_INVALID;
    mp_err se = {{0}};
    int r = mp_sums_read(x->src, &x->sums, &se);
    if (r == 0) return 0;
    if (r > 0)
        mp_err_set(e, "%s cannot be verified: it was not made by MaxPack (it has no %s)", path, MP_EXFAT_SUMS);
    else if (strstr(se.msg, MP_EXFAT_SUMS))
        mp_err_set(e, "%s", se.msg);
    else
        mp_err_set(e, "%s is unusable: %s", MP_EXFAT_SUMS, se.msg);
    ximg_close(x);
    return r > 0 ? MP_VERIFY_NOT_MAXPACK : MP_VERIFY_INVALID;
}

// The image's packs: its ampr_zstd.index, the volumes read through its files. 0, or -1 with e set.
static int ximg_packs(ximg *x, mp_err *e) {
    long i = mp_source_find(x->src, ZPK_INDEX);
    if (i < 0) {
        mp_err_set(e, "the image has no %s", ZPK_INDEX);
        return -1;
    }
    uint64_t size = mp_source_entry(x->src, (size_t)i)->size;
    if (size > ZPK_INDEX_MAX) {
        mp_err_set(e, "%s is too large (%llu bytes)", ZPK_INDEX, (unsigned long long)size);
        return -1;
    }
    if (!(x->zidx = malloc(size ? (size_t)size : 1))) {
        mp_err_set(e, "out of memory");
        return -1;
    }
    if (mp_source_read(x->src, (size_t)i, 0, x->zidx, (size_t)size, e) != 0 ||
        mp_zpk_volsrc_source(x->src, &x->vs, e) != 0)
        return -1;
    return mp_zpk_open(x->zidx, (size_t)size, &x->vs, &x->z, e);
}

static int has_packed(const mp_sums *s) {
    for (size_t i = 0; i < s->man.n; i++)
        if (s->man.v[i].flags & MP_MANIFEST_PACKED) return 1;
    return 0;
}

// ---- the full verify --------------------------------------------------------------------------------

// A packed original to check, and what it found.
typedef struct {
    const mp_manifest_entry *m;
    int bad;
    char why[256];
} pcheck;

typedef struct {
    mp_zpk *z;
    pcheck *c;
    mp_progress *prog;
} vctx;

// The SHA-256 of file zi of the packs, decoded in pieces through buf (cap bytes); what it reads goes to prog,
// and what it does not when it fails too, so that the phase still ends. 0, or -1 with e set.
static int sha_packed(mp_zpk *z, size_t zi, uint8_t d[32], uint8_t *buf, size_t cap, mp_progress *prog, mp_err *e) {
    mp_sha256 h;
    mp_sha256_init(&h);
    uint64_t size = mp_zpk_size(z, zi), off = 0;
    int rc = 0;
    while (off < size && rc == 0) {
        size_t k = size - off < cap ? (size_t)(size - off) : cap;
        rc = mp_cancel_check(e);
        if (rc == 0) rc = mp_zpk_read_file(z, zi, off, buf, k, e);
        if (rc != 0) break;
        mp_sha256_update(&h, buf, k);
        mp_progress_add(prog, k);
        mp_progress_maybe_print(prog);
        off += k;
    }
    if (off < size) mp_progress_add(prog, size - off);
    mp_sha256_final(&h, d);
    return rc;
}

static int packed_work(void *ctx, size_t i, unsigned tid) {
    vctx *v = ctx;
    pcheck *c = &v->c[i];
    (void)tid;
    if (mp_cancelled()) return 0;   // the cancel is said when the run ends
    mp_err e = {{0}};
    uint8_t got[32];
    size_t cap = c->m->size < PIECE ? (size_t)c->m->size : PIECE;
    uint8_t *buf = malloc(cap ? cap : 1);
    long zi = mp_zpk_find(v->z, c->m->path);
    int rc = -1;
    if (!buf) {
        mp_err_set(&e, "out of memory");
    } else if (zi < 0 || mp_zpk_size(v->z, (size_t)zi) != c->m->size) {
        mp_err_set(&e, "not in the packs with the size maxpack.sums gives");
        mp_progress_add(v->prog, c->m->size);
    } else if ((rc = sha_packed(v->z, (size_t)zi, got, buf, cap ? cap : 1, v->prog, &e)) == 0 &&
               memcmp(got, c->m->sha, 32) != 0) {
        mp_err_set(&e, "the SHA-256 does not match the original dump's");
        rc = -1;
    }
    if (rc != 0) {
        c->bad = 1;
        snprintf(c->why, sizeof c->why, "%s", e.msg[0] ? e.msg : "error");
    }
    mp_progress_maybe_print(v->prog);
    free(buf);
    return 0;   // a failure does not stop checking the rest
}

// The quick part's progress, in the whole verify's.
typedef struct {
    mp_progress *prog;
    uint64_t last;
} qprog;

static void quick_progress(void *ctx, uint64_t done, uint64_t total) {
    qprog *q = ctx;
    (void)total;
    if (done > q->last) {
        mp_progress_add(q->prog, done - q->last);
        q->last = done;
    }
    mp_progress_maybe_print(q->prog);
}

static int quick_cancel(void *ctx) {
    (void)ctx;
    return mp_cancel_check(NULL) != 0;   // a pause waits there
}

// A FAILED line, as mp_verify_p5z writes them: the first MAX_LISTED, without the path a reader's message starts with.
static void failed(size_t *listed, const char *path, const char *why) {
    size_t pl = strlen(path);
    if (!strncmp(why, path, pl) && why[pl] == ':') why += pl + (why[pl + 1] == ' ' ? 2 : 1);
    if ((*listed)++ < MAX_LISTED) fprintf(stderr, "FAILED: %s: %s\n", path, why);
}

static int verify_image(const char *path, int kind, unsigned threads, int progress, mp_verify_result *r,
                        mp_err *e) {
    memset(r, 0, sizeof *r);
    ximg x;
    int rc = ximg_open(path, kind, &x, e);
    if (rc != 0) return rc;
    const mp_sums *s = &x.sums;
    uint64_t total = 0, packed_bytes = 0;
    size_t npacked = 0, extra = 0;
    for (size_t i = 0; i < s->nstored; i++) total += s->stored[i].size;
    for (size_t i = 0; i < s->man.n; i++)
        if (s->man.v[i].flags & MP_MANIFEST_PACKED) {
            packed_bytes += s->man.v[i].size;
            npacked++;
        }
    total += packed_bytes;
    // what the image holds that maxpack.sums does not list: failures of the quick part, but no stored files
    for (size_t i = 0; i < mp_source_count(x.src); i++) {
        const char *p = mp_source_entry(x.src, i)->path;
        if (strcmp(p, MP_EXFAT_SUMS) != 0 && mp_sums_find(s, p) < 0) extra++;
    }
    pcheck *c = calloc(npacked ? npacked : 1, sizeof *c);
    if (!c) {
        mp_err_set(e, "out of memory");
        ximg_close(&x);
        return -1;
    }
    mp_progress prog;
    mp_progress_init(&prog, "Verifying", total, progress);
    // each stored file: the quick verify, which reads them once, at the speed of the disk
    qprog qp = {&prog, 0};
    mp_qv_progress qpr = {quick_progress, &qp};
    mp_qv_cancel qca = {quick_cancel, NULL};
    mp_qv_report q;
    int qr = mp_maximg_verify_quick(path, &qpr, &qca, &q, e);
    int invalid = qr == MP_QV_ERROR;   // its layout or maxpack.sums did not check, or it could not be read
    if (qr == MP_QV_CHECKED) {
        if (qp.last < q.total) mp_progress_add(&prog, q.total - qp.last);
        // each packed original, decoded from the packs, in parallel
        mp_err ze = {{0}};
        int packs_ok = npacked == 0 || ximg_packs(&x, &ze) == 0;
        size_t n = 0;
        for (size_t i = 0; packs_ok && i < s->man.n; i++)
            if (s->man.v[i].flags & MP_MANIFEST_PACKED) c[n++].m = &s->man.v[i];
        if (!packs_ok) mp_progress_add(&prog, packed_bytes);
        vctx v = {x.z, c, &prog};
        int pr = mp_parallel_run(threads ? threads : 1, n, packed_work, &v, NULL);
        if (mp_cancel_check(e) != 0) {
            qr = MP_QV_CANCELLED;
        } else if (pr != 0) {   // it ran nothing (packed_work never fails): no thread lock could be made
            mp_err_set(e, "out of memory: the packed files could not be checked");
            qr = MP_QV_ERROR;
        } else {
            if (progress) fprintf(stderr, "\rVerifying: 100.0 %%\n");
            r->bytes_checked = prog.done;
            size_t listed = 0;
            for (size_t i = 0; i < q.nlisted; i++) failed(&listed, q.bad[i].path, mp_exfat_why_text(q.bad[i].why));
            listed += q.nbad - q.nlisted;   // the ones past what the report lists
            size_t stored_bad = q.nbad > extra ? q.nbad - extra : 0;
            r->files_bad += q.nbad;
            r->files_ok += s->nstored > stored_bad ? s->nstored - stored_bad : 0;
            if (!packs_ok) {   // the packs cannot even be opened: a single failure that says why
                r->files_bad++;
                failed(&listed, ZPK_INDEX, ze.msg);
            }
            size_t k = 0;
            for (size_t i = 0; i < s->man.n; i++) {
                const mp_manifest_entry *m = &s->man.v[i];
                if (m->flags & MP_MANIFEST_REPLACED) {
                    r->files_skipped++;
                } else if (m->flags & MP_MANIFEST_PACKED) {
                    if (!packs_ok) continue;
                    const pcheck *pc = &c[k++];
                    if (!pc->bad) {
                        r->files_ok++;
                        continue;
                    }
                    r->files_bad++;
                    failed(&listed, m->path, pc->why);
                } else {
                    // a loose original is its stored copy, which the quick part checked: maxpack.sums must give
                    // that copy the original's bytes
                    long si = mp_sums_find(s, m->path);
                    const mp_sums_stored *st = si >= 0 ? &s->stored[si] : NULL;
                    if (st && st->kind == MP_SUMS_FILE && st->size == m->size && !memcmp(st->sha, m->sha, 32)) continue;
                    r->files_bad++;
                    failed(&listed, m->path,
                           "maxpack.sums does not give its copy in the image the original's size and SHA-256");
                }
            }
            if (listed > MAX_LISTED) fprintf(stderr, "... and %zu more failures\n", listed - MAX_LISTED);
            for (size_t i = 0; i < s->man.n; i++)
                if (s->man.v[i].flags & MP_MANIFEST_REPLACED)
                    fprintf(stderr, "skipped: %s: not in the %s (only a .p5z keeps it)\n", s->man.v[i].path,
                            mp_maximg_ext(kind));
        }
    }
    if (qr == MP_QV_CANCELLED) mp_err_set(e, "cancelled");
    mp_qv_report_free(&q);
    mp_progress_free(&prog);
    free(c);
    ximg_close(&x);
    if (qr == MP_QV_CHECKED) return 0;
    memset(r, 0, sizeof *r);
    return qr == MP_QV_NOT_MAXPACK ? MP_VERIFY_NOT_MAXPACK : invalid ? MP_VERIFY_INVALID : -1;
}

int mp_verify_exfat(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e) {
    return verify_image(path, MP_MAXIMG_EXFAT, threads, progress, r, e);
}

int mp_verify_ffpkg(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e) {
    return verify_image(path, MP_MAXIMG_FFPKG, threads, progress, r, e);
}

int mp_verify_ffpfs(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e) {
    return verify_image(path, MP_MAXIMG_FFPFS, threads, progress, r, e);
}

int mp_verify_ffpfsc(const char *path, unsigned threads, int progress, mp_verify_result *r, mp_err *e) {
    return verify_image(path, MP_MAXIMG_FFPFSC, threads, progress, r, e);
}

// ---- the original dump ------------------------------------------------------------------------------

// The output: a new folder, or an empty one.
static int prepare_out(const char *dir, mp_err *e) {
    int kind = mp_path_kind(dir);
    if (kind == 1) {
        mp_err_set(e, "the output is a file: %s", dir);
        return -1;
    }
    if (kind == 2 && mp_dir_is_empty(dir) != 1) {
        mp_err_set(e, "the output folder is not empty: %s", dir);
        return -1;
    }
    return kind == 0 ? mp_make_dirs(dir, e) : 0;
}

static char *join(const char *dir, const char *rel) {
    size_t a = strlen(dir), b = strlen(rel);
    char *p = malloc(a + b + 2);
    if (!p) return NULL;
    memcpy(p, dir, a);
    p[a] = '/';
    memcpy(p + a + 1, rel, b + 1);
    return p;
}

typedef struct {
    ximg *x;
    const mp_manifest_entry **todo;   // the originals to write
    const char *out_dir;
    uint8_t **buf;                    // one of cap bytes for each thread, made when it starts
    size_t cap;
    mp_progress *prog;
    mp_mutex *mu;                     // for what follows
    int failed;
    mp_err err;                       // the first failure
} uctx;

// Writes original m into the output from where the image keeps it, checks its SHA-256 and dates it.
static int write_original(uctx *u, const mp_manifest_entry *m, uint8_t *buf, mp_err *e) {
    long zi = -1, si = -1;
    if (m->flags & MP_MANIFEST_PACKED) {
        zi = mp_zpk_find(u->x->z, m->path);
        if (zi < 0 || mp_zpk_size(u->x->z, (size_t)zi) != m->size) {
            mp_err_set(e, "%s is not in the image's packs with the size maxpack.sums gives", m->path);
            return -1;
        }
    } else {
        si = mp_source_find(u->x->src, m->path);
        if (si < 0 || mp_source_entry(u->x->src, (size_t)si)->size != m->size) {
            mp_err_set(e, "%s is not in the image with the size maxpack.sums gives", m->path);
            return -1;
        }
    }
    char *path = join(u->out_dir, m->path);
    if (!path) {
        mp_err_set(e, "out of memory");
        return -1;
    }
    mp_wfile *w = NULL;
    mp_sha256 h;
    mp_sha256_init(&h);
    int rc = mp_wfile_create(path, &w, e);
    uint64_t off = 0;
    while (rc == 0 && off < m->size) {
        size_t k = m->size - off < u->cap ? (size_t)(m->size - off) : u->cap;
        rc = mp_cancel_check(e);
        if (rc == 0)
            rc = zi >= 0 ? mp_zpk_read_file(u->x->z, (size_t)zi, off, buf, k, e)
                         : mp_source_read(u->x->src, (size_t)si, off, buf, k, e);
        if (rc == 0) rc = mp_wfile_write(w, buf, k, e);
        if (rc != 0) break;
        mp_sha256_update(&h, buf, k);
        mp_progress_add(u->prog, k);
        mp_progress_maybe_print(u->prog);
        off += k;
    }
    mp_err ce = {{0}};
    if (w && mp_wfile_close(w, &ce) != 0 && rc == 0) {
        mp_err_set(e, "%s", ce.msg);
        rc = -1;
    }
    uint8_t d[32];
    mp_sha256_final(&h, d);
    if (rc == 0 && memcmp(d, m->sha, 32) != 0) {
        mp_err_set(e, "%s: the SHA-256 does not match the original dump's", m->path);
        rc = -1;
    }
    if (rc == 0) rc = mp_set_mtime(path, m->mtime, e);
    free(path);
    return rc;
}

static int unpack_work(void *ctx, size_t i, unsigned tid) {
    uctx *u = ctx;
    mp_err e = {{0}};
    int rc = mp_cancel_check(&e);
    if (rc == 0 && !u->buf[tid] && !(u->buf[tid] = malloc(u->cap))) {
        mp_err_set(&e, "out of memory");
        rc = -1;
    }
    if (rc == 0) rc = write_original(u, u->todo[i], u->buf[tid], &e);
    if (rc == 0) return 0;
    mp_mutex_lock(u->mu);
    if (!u->failed) {
        u->failed = 1;
        u->err = e;
    }
    mp_mutex_unlock(u->mu);
    return -1;   // nothing more is handed out
}

static int unpack_original_image(const char *path, int kind, const char *out_dir, unsigned threads, int progress,
                                 mp_path_list *not_stored, mp_err *e) {
    memset(not_stored, 0, sizeof *not_stored);
    if (!threads) threads = 1;
    ximg x;
    int rc = ximg_open(path, kind, &x, e);
    if (rc != 0) return rc;
    const mp_sums *s = &x.sums;
    size_t n = 0, nrep = 0;
    uint64_t total = 0, largest = 0;
    const mp_manifest_entry **todo = malloc((s->man.n ? s->man.n : 1) * sizeof *todo);
    uint8_t **bufs = calloc(threads, sizeof *bufs);
    mp_mutex *mu = mp_mutex_new();
    rc = todo && bufs && mu ? 0 : -1;
    if (rc != 0) mp_err_set(e, "out of memory");
    for (size_t i = 0; rc == 0 && i < s->man.n; i++) {
        const mp_manifest_entry *m = &s->man.v[i];
        if (m->flags & MP_MANIFEST_REPLACED) {
            nrep++;
            continue;
        }
        todo[n++] = m;
        total += m->size;
        if (m->size > largest) largest = m->size;
    }
    if (rc == 0 && nrep && !(not_stored->v = calloc(nrep, sizeof *not_stored->v))) {
        mp_err_set(e, "out of memory");
        rc = -1;
    }
    for (size_t i = 0; rc == 0 && i < s->man.n; i++) {
        if (!(s->man.v[i].flags & MP_MANIFEST_REPLACED)) continue;
        if (!(not_stored->v[not_stored->n] = mp_strdup(s->man.v[i].path))) {
            mp_err_set(e, "out of memory");
            rc = -1;
        } else {
            not_stored->n++;
        }
    }
    if (rc == 0 && has_packed(s)) rc = ximg_packs(&x, e);
    if (rc == 0) rc = prepare_out(out_dir, e);
    // the folders first, one thread: then each file is only written
    char *last = NULL;
    for (size_t i = 0; rc == 0 && i < n; i++) {
        char *p = join(out_dir, todo[i]->path);
        char *slash = p ? strrchr(p, '/') : NULL;
        if (!p) {
            mp_err_set(e, "out of memory");
            rc = -1;
            break;
        }
        *slash = 0;
        if (!last || strcmp(last, p) != 0) rc = mp_make_dirs(p, e);
        free(last);
        last = p;
    }
    free(last);
    if (rc == 0) {
        mp_progress prog;
        mp_progress_init(&prog, "Rebuilding the original", total, progress);
        uctx u;
        memset(&u, 0, sizeof u);
        u.x = &x;
        u.todo = todo;
        u.out_dir = out_dir;
        u.buf = bufs;
        u.cap = largest < PIECE ? (largest ? (size_t)largest : 1) : PIECE;
        u.prog = &prog;
        u.mu = mu;
        int pr = mp_parallel_run(threads, n, unpack_work, &u, NULL);
        if (mp_cancel_check(e) != 0) {
            rc = -1;
        } else if (u.failed) {
            *e = u.err;
            rc = -1;
        } else if (pr != 0) {   // it ran nothing: no thread lock could be made
            mp_err_set(e, "out of memory: the files of the dump could not be written");
            rc = -1;
        } else if (progress) {
            fprintf(stderr, "\rRebuilding the original: 100.0 %%\n");
        }
        mp_progress_free(&prog);
    }
    for (unsigned t = 0; bufs && t < threads; t++) free(bufs[t]);
    free(bufs);
    if (mu) mp_mutex_free(mu);
    free(todo);
    ximg_close(&x);
    if (rc != 0) mp_path_list_free(not_stored);
    return rc;
}

int mp_unpack_original_exfat(const char *path, const char *out_dir, unsigned threads, int progress,
                             mp_path_list *not_stored, mp_err *e) {
    return unpack_original_image(path, MP_MAXIMG_EXFAT, out_dir, threads, progress, not_stored, e);
}

int mp_unpack_original_ffpkg(const char *path, const char *out_dir, unsigned threads, int progress,
                             mp_path_list *not_stored, mp_err *e) {
    return unpack_original_image(path, MP_MAXIMG_FFPKG, out_dir, threads, progress, not_stored, e);
}

int mp_unpack_original_ffpfs(const char *path, const char *out_dir, unsigned threads, int progress,
                             mp_path_list *not_stored, mp_err *e) {
    return unpack_original_image(path, MP_MAXIMG_FFPFS, out_dir, threads, progress, not_stored, e);
}

int mp_unpack_original_ffpfsc(const char *path, const char *out_dir, unsigned threads, int progress,
                              mp_path_list *not_stored, mp_err *e) {
    return unpack_original_image(path, MP_MAXIMG_FFPFSC, out_dir, threads, progress, not_stored, e);
}

// ---- info -------------------------------------------------------------------------------------------

static void size_text(uint64_t b, char out[32]) {
    double v = (double)b;
    const char *u = "B";
    if (v >= 1e9) {
        v /= 1e9;
        u = "GB";
    } else if (v >= 1e6) {
        v /= 1e6;
        u = "MB";
    } else if (v >= 1e3) {
        v /= 1e3;
        u = "KB";
    }
    snprintf(out, 32, "%.2f %s", v, u);
}

static int info_image(const char *path, int kind, FILE *out, mp_err *e) {
    mp_describe d;
    if (mp_describe_path(path, &d, e) != 0) return -1;
    uint64_t img = 0;
    mp_stat(path, &img, NULL);
    char a[32], b[32], c[32], z[32], label[16];
    snprintf(label, sizeof label, "%s:", mp_maximg_ext(kind));   // ".exfat:", padded as wide as "Title:     "
    size_text(img, z);
    fprintf(out, "Title:      %s\n", d.name[0] ? d.name : "(no name)");
    fprintf(out, "ID:         %s   version %s\n", d.title_id[0] ? d.title_id : "?", d.version[0] ? d.version : "?");
    ximg x;
    mp_err xe = {{0}};
    int r = ximg_open(path, kind, &x, &xe);
    if (r == 0) {
        // what maxpack.sums says of the dump it was made of, and of the volumes it keeps
        const mp_sums *s = &x.sums;
        uint64_t orig = 0, packed = 0, npacked = 0, nrep = 0, vols = 0, volbytes = 0;
        for (size_t i = 0; i < s->man.n; i++) {
            orig += s->man.v[i].size;
            if (s->man.v[i].flags & MP_MANIFEST_PACKED) {
                npacked++;
                packed += s->man.v[i].size;
            }
            nrep += (s->man.v[i].flags & MP_MANIFEST_REPLACED) != 0;
        }
        for (size_t i = 0; i < s->nstored; i++)
            if (s->stored[i].kind == MP_SUMS_VOLUME) {
                vols++;
                volbytes += s->stored[i].size;
            }
        size_text(orig, a);
        size_text(packed, b);
        size_text(volbytes, c);
        fprintf(out, "Files:      %llu (%llu loose, %llu packed", (unsigned long long)s->man.n,
                (unsigned long long)(s->man.n - npacked - nrep), (unsigned long long)npacked);
        if (nrep) fprintf(out, ", %llu not stored", (unsigned long long)nrep);
        fprintf(out, "), original %s\n", a);
        if (vols)
            fprintf(out, "Packs:      zstd level %d, %s -> %s in %llu volumes\n", s->man.level, b, c,
                    (unsigned long long)vols);
        else
            fprintf(out, "Packs:      none\n");
        fprintf(out, "%-12s%s, made by MaxPack (maxpack.sums %d)\n", label, z, MP_SUMS_VERSION);
        if (nrep) {
            fprintf(out, "Not stored:");
            for (size_t i = 0, k = 0; i < s->man.n; i++)
                if (s->man.v[i].flags & MP_MANIFEST_REPLACED) fprintf(out, "%s %s", k++ ? "," : "", s->man.v[i].path);
            fprintf(out, " (only a .p5z keeps %s)\n", nrep == 1 ? "it" : "them");
        }
        ximg_close(&x);
    } else {
        // another tool's image (or one whose maxpack.sums does not read): what its files are
        size_text(d.original_size, a);
        fprintf(out, "Files:      %llu, %s\n", (unsigned long long)d.files, a);
        if (d.packs[0])
            fprintf(out, "Packs:      %s, %llu files in %llu volumes\n", d.packs, (unsigned long long)d.packed_files,
                    (unsigned long long)d.volumes);
        if (r == MP_VERIFY_NOT_MAXPACK)
            fprintf(out, "%-12s%s, not made by MaxPack (it has no %s): it cannot be verified\n", label, z,
                    MP_EXFAT_SUMS);
        else
            fprintf(out, "%-12s%s, it cannot be verified: %s\n", label, z, xe.msg);
    }
    if (ferror(out)) {
        mp_err_set(e, "cannot write the information");
        return -1;
    }
    return 0;
}

int mp_exfat_info(const char *path, FILE *out, mp_err *e) { return info_image(path, MP_MAXIMG_EXFAT, out, e); }

int mp_ffpkg_info(const char *path, FILE *out, mp_err *e) { return info_image(path, MP_MAXIMG_FFPKG, out, e); }

int mp_ffpfs_info(const char *path, FILE *out, mp_err *e) { return info_image(path, MP_MAXIMG_FFPFS, out, e); }

int mp_ffpfsc_info(const char *path, FILE *out, mp_err *e) { return info_image(path, MP_MAXIMG_FFPFSC, out, e); }
