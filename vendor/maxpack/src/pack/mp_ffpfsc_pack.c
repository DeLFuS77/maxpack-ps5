// SPDX-License-Identifier: GPL-3.0-or-later
// pack --ffpfsc: the original files of a game into a .ffpfsc (D12). They come from any source that gives them whole:
// a .p5z (its manifest's files), a MaxPack image whose maxpack.sums lists no replaced original (checked against it
// first, then each file as it is copied), or anything else mp_import_open reads (a dump, another tool's image or
// package, a game packed by another tool, read from its packs). Every file goes in loose, in the image's order, with
// its own date; nothing is packed and the image holds no runtime. The PC's only (mp_cancel_check, mp_progress).
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_complete.h"
#include "mp_exfat_fmt.h"
#include "mp_ffpfs.h"
#include "mp_import.h"
#include "mp_maximg.h"
#include "mp_p5z.h"
#include "mp_param.h"
#include "mp_parallel.h"
#include "mp_pfs_fmt.h"
#include "mp_sums.h"

#define PIECE (4u << 20)
#define PARAM "sce_sys/param.json"
#define PARAM_MAX (1u << 20)

// One original file: where it is in the source, its path, and its date; and the record of maxpack.sums it must match
// (a MaxPack image's), or NULL.
typedef struct {
    size_t i;
    const char *path;
    int64_t mtime;
    const mp_manifest_entry *want;
} item;

static int item_cmp(const void *a, const void *b) {
    return mp_pfs_path_cmp((*(const item *const *)a)->path, (*(const item *const *)b)->path);
}

// A phase whose progress comes as done of total (a quick verify's), through mp_progress: on stderr when print, and to
// the hook (--progress json).
typedef struct {
    const char *phase;
    int print, on;
    uint64_t done;
    mp_progress p;
} bar;

static void bar_step(void *ctx, uint64_t done, uint64_t total) {
    bar *b = ctx;
    if (!b->on) {
        mp_progress_init(&b->p, b->phase, total, b->print);
        b->on = 1;
    }
    if (done > b->done) {
        mp_progress_add(&b->p, done - b->done);
        b->done = done;
    }
    mp_progress_maybe_print(&b->p);
}

// Its end: "100.0 %" said when it ran to its end.
static void bar_end(bar *b, int whole) {
    if (!b->on) return;
    if (whole && b->p.print) fprintf(stderr, "\r%s: 100.0 %%\n", b->phase);
    mp_progress_free(&b->p);
    b->on = 0;
}

// Asked before each piece a verify reads: while paused it waits there.
static int qv_cancelled(void *ctx) {
    (void)ctx;
    mp_pause_wait(NULL, NULL);
    return mp_cancelled();
}

static int mismatch(const char *path, mp_err *e) {
    mp_err_set(e, "the source image does not match its maxpack.sums: %s: verify it", path);
    return -1;
}

// A MaxPack image as a source of its original dump: its maxpack.sums (in sums) lists none that only a .p5z keeps,
// and the image matches it. 0, or -1 with e and *code set.
static int check_maxpack(const char *src, int kind, int progress, mp_sums *sums, const char **code, mp_err *e) {
    mp_source *s = NULL;
    *code = "bad_input";
    if (mp_maximg_open(src, kind, &s, e) != 0) return -1;
    mp_err se = {{0}};
    int got = mp_sums_read(s, sums, &se);
    mp_source_close(s);
    if (got != 0) {
        mp_err_set(e, "%s is unusable: %s", MP_EXFAT_SUMS, se.msg);
        return -1;
    }
    size_t replaced = 0;
    for (size_t k = 0; k < sums->man.n; k++) replaced += (sums->man.v[k].flags & MP_MANIFEST_REPLACED) != 0;
    if (replaced) {
        *code = "not_whole";
        mp_err_set(e, "its original dump cannot be made whole: %zu files of it are only in a .p5z", replaced);
        return -1;
    }
    bar vb = {"Checking the source image", progress, 0, 0};
    mp_qv_progress qp = {bar_step, &vb};
    mp_qv_cancel qc = {qv_cancelled, NULL};
    mp_qv_report rep;
    int rc = mp_maximg_verify_quick(src, &qp, &qc, &rep, e);
    bar_end(&vb, rc == MP_QV_CHECKED);
    if (rc == MP_QV_CANCELLED) {
        *code = NULL;
        mp_err_set(e, "cancelled");
    } else if (rc == MP_QV_CHECKED && !rep.ok) {
        mismatch(rep.nlisted ? rep.bad[0].path : src, e);
    }
    int ok = rc == MP_QV_CHECKED && rep.ok;
    mp_qv_report_free(&rep);
    if (ok) *code = NULL;
    return ok ? 0 : -1;
}

// The source of the original files of src: *p5z (closed after *s) for a .p5z; sums filled for a MaxPack image. 0, or
// -1 with e and *code set.
static int open_source(const char *src, int progress, mp_p5z **p5z, mp_source **s, mp_sums *sums, int *maxpack,
                       const char **code, mp_err *e) {
    *maxpack = 0;
    if (mp_p5z_is_file(src)) {
        *code = "bad_input";
        if (mp_p5z_open(src, p5z, e) != 0 || mp_p5z_source(*p5z, NULL, NULL, s, e) != 0) return -1;
        *code = NULL;
        return 0;
    }
    int kind = mp_maximg_has_sums(src);
    if (kind && check_maxpack(src, kind, progress, sums, code, e) != 0) return -1;
    *maxpack = kind != 0;
    mp_import_info imp;
    if (mp_import_open(src, MP_OPEN_GAME, s, &imp, e) != 0) {
        *code = imp.code;
        return -1;
    }
    return 0;
}

// The originals to write: it[0..*n) in strcmp order of path, without the leftovers when they are proven not the
// game's and left out; for a MaxPack image, the originals its maxpack.sums lists, each found in s with its size.
// *checked the completeness of s (counts only). 0, or -1 with e set (*code "bad_input" for an image that lacks
// one).
static int gather(mp_source *s, const mp_sums *sums, int maxpack, int leave_out, item *it, size_t *n,
                  mp_complete *checked, const char **code, mp_err *e) {
    size_t ns = mp_source_count(s);
    uint8_t *cls = malloc(ns ? ns : 1);
    mp_complete c;
    memset(&c, 0, sizeof c);
    *n = 0;
    if (!cls) {
        mp_err_set(e, "out of memory");
        return -1;
    }
    int rc = -1;
    if (mp_complete_source(s, &c, cls, e) != 0) goto done;
    int drop = leave_out && mp_complete_proves_leftovers(&c);
    size_t want = maxpack ? sums->man.n : ns;
    for (size_t k = 0; k < want; k++) {
        const mp_manifest_entry *m = maxpack ? &sums->man.v[k] : NULL;
        long i = maxpack ? mp_source_find(s, m->path) : (long)k;
        if (i < 0 || (m && mp_source_entry(s, (size_t)i)->size != m->size)) {
            *code = "bad_input";
            mismatch(m->path, e);
            goto done;
        }
        if (drop && cls[i] == MP_CF_LEFTOVER) continue;
        const mp_entry *en = mp_source_entry(s, (size_t)i);
        it[(*n)++] = (item){(size_t)i, en->path, m ? m->mtime : en->mtime, m};
    }
    rc = 0;
done:
    mp_complete_counts_only(&c);
    *checked = c;
    free(cls);
    return rc;
}

// The manifest's TITLE_ID, version and name from sce_sys/param.json (ASCII case aside), when it reads.
static void title_of(mp_source *s, const item *it, size_t n, mp_pack_manifest *man) {
    for (size_t k = 0; k < n; k++) {
        if (mp_pfs_path_cmp(it[k].path, PARAM) != 0) continue;
        uint64_t size = mp_source_entry(s, it[k].i)->size;
        uint8_t *b = size <= PARAM_MAX ? malloc((size_t)size + 1) : NULL;
        if (b && mp_source_read(s, it[k].i, 0, b, (size_t)size, NULL) == 0)
            mp_param_read((const char *)b, (size_t)size, man->title_id, man->content_version, man->title_name);
        free(b);
        return;
    }
}

int mp_ffpfsc_pack(const char *src, const char *dst, const mp_ffpfsc_pack_opts *o, mp_ffpfsc_pack_result *r,
                   mp_err *e) {
    memset(r, 0, sizeof *r);
    mp_ffpfsc_pack_opts dflt = {0, 0, 0};
    if (!o) o = &dflt;
    mp_p5z *p5z = NULL;
    mp_source *s = NULL;
    mp_sums sums;
    memset(&sums, 0, sizeof sums);
    mp_pack_manifest man;
    memset(&man, 0, sizeof man);
    item *it = NULL, **ord = NULL;
    mp_plan_file *pf = NULL;
    uint8_t *buf = NULL;
    mp_pack_out out;
    memset(&out, 0, sizeof out);
    int maxpack = 0, rc = -1, made = 0;
    bar vb = {"Verifying the image", o->progress, 0, 0};

    // 1. The source of the original files, and which they are.
    if (open_source(src, o->progress, &p5z, &s, &sums, &maxpack, &r->code, e) != 0) goto done;
    size_t ns = mp_source_count(s), n = 0;
    if (!(it = malloc((ns ? ns : 1) * sizeof *it)) || !(ord = malloc((ns ? ns : 1) * sizeof *ord)) ||
        !(pf = malloc((ns ? ns : 1) * sizeof *pf)) || !(man.v = calloc(ns ? ns : 1, sizeof *man.v)) ||
        !(buf = malloc(PIECE)))
        goto oom;
    if (gather(s, &sums, maxpack, o->leave_out_leftovers, it, &n, &r->complete, &r->code, e) != 0) goto done;
    if (n == 0) {
        mp_err_set(e, "the source has no files: %s", src);
        goto done;
    }

    // 2. The plan (the files in the image's order, each with its size and date) and the manifest (in path order).
    mp_pack_plan plan;
    memset(&plan, 0, sizeof plan);
    uint64_t total = 0;
    for (size_t k = 0; k < n; k++) {
        ord[k] = &it[k];
        uint64_t size = mp_source_entry(s, it[k].i)->size;
        man.v[k] = (mp_manifest_entry){(char *)it[k].path, size, it[k].mtime, {0}, 0};
        plan.original_path_bytes += strlen(it[k].path);
        if (it[k].mtime > plan.gen_mtime) plan.gen_mtime = it[k].mtime;
        total += size;
    }
    man.n = n;
    if (n > 1) qsort(ord, n, sizeof *ord, item_cmp);
    for (size_t k = 0; k < n; k++)
        pf[k] = (mp_plan_file){ord[k]->path, MP_ROLE_LOOSE, man.v[ord[k] - it].size, ord[k]->mtime};
    plan.files = pf;
    plan.nfiles = n;
    plan.noriginals = n;
    title_of(s, it, n, &man);
    memcpy(r->title_id, man.title_id, sizeof r->title_id);

    // 3. The output, read back once written as verify --quick would.
    mp_ffpfsc_opts fo = {{bar_step, &vb}, {qv_cancelled, NULL}, o->threads};
    if (mp_pack_out_ffpfsc(dst, &fo, &out, e) != 0) goto done;
    made = 1;
    if (out.plan(out.ctx, &plan, e) != 0) goto refused;

    // 4. Every file, in the image's order, hashed as it goes (a MaxPack image's against its maxpack.sums).
    mp_progress prog;
    mp_progress_init(&prog, "Packing", total, o->progress);
    for (size_t k = 0; k < n; k++) {
        const item *t = ord[k];
        mp_manifest_entry *m = &man.v[t - it];
        if (mp_cancel_check(e) != 0 ||
            mp_pack_copy_file_as(s, t->i, t->path, MP_ROLE_LOOSE, t->mtime, &out, buf, m->sha, &prog, e) != 0) {
            mp_progress_free(&prog);
            goto refused;
        }
        if (t->want && memcmp(m->sha, t->want->sha, 32) != 0) {
            mp_progress_free(&prog);
            r->code = "bad_input";
            mismatch(t->path, e);
            goto done;
        }
    }
    if (prog.print && total) fprintf(stderr, "\rPacking: 100.0 %%\n");
    mp_progress_free(&prog);

    // 5. maxpack.sums, and the read-back.
    if (mp_cancel_check(e) != 0 || out.finish(out.ctx, &man, e) != 0) goto refused;
    bar_end(&vb, 1);
    r->files = n;
    r->bytes = total;
    mp_stat(dst, &r->output_size, NULL);
    rc = 0;
    goto done;
oom:
    mp_err_set(e, "out of memory");
    goto done;
refused:
    // the image refused (bad_names, not_a_game, verify_failed), or the packs of the game stopped it
    if (!mp_cancelled()) {
        const char *why = mp_import_explain(s, src, e);
        r->code = why ? why : mp_pack_out_ffpfsc_code(&out);
    }
done:
    bar_end(&vb, 0);
    if (made) out.destroy(out.ctx);   // an image that did not finish is deleted
    free(it);
    free(ord);
    free(pf);
    free(man.v);   // its paths are the source's
    free(buf);
    mp_sums_free(&sums);
    mp_source_close(s);
    if (p5z) mp_p5z_close(p5z);
    return rc;
}
