// SPDX-License-Identifier: GPL-3.0-or-later
// The quick verify of a MaxPack image against its maxpack.sums (see mp_maximg.h), apart from the layout
// check of each kind: maxpack.sums read, every file it lists read once and hashed, then the files of the image
// it does not list. Serves .exfat and .ffpkg images alike. MaxPack for the console builds this file too: no
// global state (not mp_cancel_check, not mp_parallel) and no OS call outside mp_platform.h.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_exfat.h"
#include "mp_exfat_fmt.h"
#include "mp_ffpkg.h"
#include "mp_hash.h"
#include "mp_maximg.h"
#include "mp_source_impl.h"
#include "mp_sums.h"
#include "mp_ufs2_fmt.h"
#include "mp_zpk.h"

#define PIECE (4u << 20)

static uint32_t rd32(const uint8_t *p) { return p[0] | p[1] << 8 | p[2] << 16 | (uint32_t)p[3] << 24; }
static uint64_t rd64(const uint8_t *p) { return rd32(p) | (uint64_t)rd32(p + 4) << 32; }

typedef struct {
    mp_source *src;
    const mp_sums *sums;
    const mp_qv_progress *prog;
    const mp_qv_cancel *cancel;
    mp_qv_report *r;
    uint8_t *buf;     // PIECE
    uint32_t nvol;    // volume records in maxpack.sums
} qv;

static int cancelled(const qv *q) { return q->cancel && q->cancel->fn && q->cancel->fn(q->cancel->ctx); }

static void advance(qv *q, uint64_t n) {
    q->r->bytes += n;
    if (q->prog && q->prog->fn) q->prog->fn(q->prog->ctx, q->r->bytes, q->r->total);
}

static void add_bad(qv *q, const mp_sums_stored *s, const uint8_t *found, const char *why, uint32_t id) {
    mp_qv_report *r = q->r;
    r->nbad++;
    if (r->nlisted >= MP_QV_MAX_LISTED || !r->bad) return;
    mp_qv_bad *b = &r->bad[r->nlisted++];
    memset(b, 0, sizeof *b);
    b->kind = s->kind == MP_SUMS_VOLUME ? MP_QV_VOLUME : MP_QV_FILE;
    b->volume = s->kind == MP_SUMS_VOLUME ? id : 0;
    snprintf(b->path, sizeof b->path, "%s", s->path);
    memcpy(b->expected, s->sha, 32);
    if (found) {
        memcpy(b->found, found, 32);
        b->has_found = 1;
    }
    snprintf(b->why, sizeof b->why, "%s", why);
}

int mp_maximg_vol_header_ok(const uint8_t h[64], uint32_t id, uint32_t nvol, const uint8_t archive_id[16],
                            uint64_t size) {
    int ok = memcmp(h, "AMPRZDT1", 8) == 0 && rd32(h + 8) == 1 && rd32(h + 12) == 64 && rd32(h + 16) == id &&
             rd32(h + 20) == nvol && memcmp(h + 24, archive_id, 16) == 0 && size >= MP_ZPK_VOL_HEADER &&
             rd64(h + 40) == size - MP_ZPK_VOL_HEADER;
    for (int i = 48; i < 60 && ok; i++) ok = h[i] == 0;
    uint8_t hz[64];
    memcpy(hz, h, 64);
    memset(hz + 60, 0, 4);
    return ok && mp_crc32(hz, 64, 0) == rd32(h + 60);
}

// One stored record: 0 when it was checked (a mismatch is added to the report), MP_QV_CANCELLED.
static int check_record(qv *q, const mp_sums_stored *s) {
    int is_volume = s->kind == MP_SUMS_VOLUME;
    uint32_t id = 0xFFFFFFFFu;
    unsigned n = 0;
    char tail = 0;
    if (is_volume && sscanf(s->path, "ampr_zstd-%u.pak%c", &n, &tail) == 1) id = n;
    if (cancelled(q)) return MP_QV_CANCELLED;
    long i = mp_source_find(q->src, s->path);
    const mp_entry *en = i >= 0 ? mp_source_entry(q->src, (size_t)i) : NULL;
    if (!en || en->size != s->size) {
        advance(q, s->size);   // nothing whole to read: its bytes count as gone through
        add_bad(q, s, NULL, en ? "size" : "missing", id);
        return 0;
    }
    mp_sha256 h;
    mp_sha256_init(&h);
    int header_bad = is_volume && s->size < MP_ZPK_VOL_HEADER;
    for (uint64_t off = 0; off < s->size; off += PIECE) {
        size_t k = s->size - off < PIECE ? (size_t)(s->size - off) : PIECE;
        if (cancelled(q)) return MP_QV_CANCELLED;
        if (mp_source_read(q->src, (size_t)i, off, q->buf, k, NULL) != 0) {
            advance(q, s->size - off);
            add_bad(q, s, NULL, "read", id);
            return 0;
        }
        if (is_volume && off == 0 && k >= MP_ZPK_VOL_HEADER) {   // the header is outside the SHA-256
            header_bad = !mp_maximg_vol_header_ok(q->buf, id, q->nvol, q->sums->man.archive_id, s->size);
            mp_sha256_update(&h, q->buf + MP_ZPK_VOL_HEADER, k - MP_ZPK_VOL_HEADER);
        } else {
            mp_sha256_update(&h, q->buf, k);
        }
        advance(q, k);
    }
    uint8_t d[32];
    mp_sha256_final(&h, d);
    if (memcmp(d, s->sha, 32) != 0) add_bad(q, s, d, "sha256", id);
    else if (header_bad) add_bad(q, s, d, "header", id);
    return 0;
}

int mp_maximg_verify_source(mp_source *src, const char *path, const mp_qv_progress *progress,
                            const mp_qv_cancel *cancel, mp_qv_report *report, mp_err *e) {
    memset(report, 0, sizeof *report);
    mp_sums sums;
    mp_err se = {{0}};
    int r = mp_sums_read(src, &sums, &se);
    if (r != 0) {
        if (r > 0) {
            mp_err_set(e, "%s cannot be verified: it was not made by MaxPack (it has no %s)", path, MP_EXFAT_SUMS);
        } else if (strstr(se.msg, MP_EXFAT_SUMS)) {
            mp_err_set(e, "%s", se.msg);
        } else {
            mp_err_set(e, "%s is unusable: %s", MP_EXFAT_SUMS, se.msg);
        }
        mp_sums_free(&sums);
        return r > 0 ? MP_QV_NOT_MAXPACK : MP_QV_ERROR;
    }
    qv q;
    memset(&q, 0, sizeof q);
    q.src = src;
    q.sums = &sums;
    q.prog = progress;
    q.cancel = cancel;
    q.r = report;
    report->version = MP_SUMS_VERSION;
    for (size_t i = 0; i < sums.nstored; i++) {
        report->total += sums.stored[i].size;
        q.nvol += sums.stored[i].kind == MP_SUMS_VOLUME;
    }
    report->volumes = q.nvol;
    report->files = (uint32_t)(sums.nstored - q.nvol);
    report->bad = calloc(MP_QV_MAX_LISTED, sizeof *report->bad);
    q.buf = malloc(PIECE);
    int rc = MP_QV_CHECKED;
    if (!report->bad || !q.buf) {
        mp_err_set(e, "out of memory");
        rc = MP_QV_ERROR;
    }
    for (size_t i = 0; i < sums.nstored && rc == MP_QV_CHECKED; i++) rc = check_record(&q, &sums.stored[i]);
    // what the image holds that maxpack.sums does not list
    mp_sums_stored none;
    memset(&none, 0, sizeof none);
    none.kind = MP_SUMS_FILE;
    for (size_t i = 0; i < mp_source_count(src) && rc == MP_QV_CHECKED; i++) {
        const mp_entry *en = mp_source_entry(src, i);
        if (strcmp(en->path, MP_EXFAT_SUMS) == 0 || mp_sums_find(&sums, en->path) >= 0) continue;
        none.path = en->path;
        none.size = en->size;
        add_bad(&q, &none, NULL, "extra", 0);
    }
    if (rc == MP_QV_CANCELLED) {
        mp_err_set(e, "cancelled");
    } else if (rc == MP_QV_CHECKED) {
        report->ok = report->nbad == 0;
        report->bytes = report->total;
        if (progress && progress->fn) progress->fn(progress->ctx, report->total, report->total);
    }
    free(q.buf);
    mp_sums_free(&sums);
    return rc;
}

int mp_maximg_kind_of(const char *path) {
    if (mp_exfat_is_image(path)) return MP_MAXIMG_EXFAT;
    if (mp_ufs2_is_image(path)) return MP_MAXIMG_FFPKG;
    return MP_MAXIMG_NONE;
}

const char *mp_maximg_ext(int kind) {
    return kind == MP_MAXIMG_EXFAT ? ".exfat" : kind == MP_MAXIMG_FFPKG ? ".ffpkg" : "";
}

int mp_maximg_open(const char *path, int kind, mp_source **out, mp_err *e) {
    *out = NULL;
    if (kind == MP_MAXIMG_EXFAT) return mp_exfat_open(path, out, e);
    if (kind != MP_MAXIMG_FFPKG) {
        mp_err_set(e, "%s is not an .exfat or .ffpkg image", path);
        return -1;
    }
    mp_image *img = NULL;
    if (mp_image_open_file(path, &img, e) != 0) return -1;
    return mp_ufs2_open_image(img, out, e);   // takes img, closed on failure too
}

int mp_maximg_has_sums(const char *path) {
    int kind = mp_maximg_kind_of(path);
    if (kind == MP_MAXIMG_NONE) return 0;
    mp_source *s = NULL;
    mp_err e = {{0}};
    if (mp_maximg_open(path, kind, &s, &e) != 0) return 0;
    int has = mp_source_find(s, MP_EXFAT_SUMS) >= 0;
    mp_source_close(s);
    return has ? kind : 0;
}

int mp_maximg_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                           mp_qv_report *report, mp_err *e) {
    int kind = mp_maximg_kind_of(path);
    if (kind == MP_MAXIMG_EXFAT) return mp_exfat_verify_quick(path, progress, cancel, report, e);
    if (kind == MP_MAXIMG_FFPKG) return mp_ffpkg_verify_quick(path, progress, cancel, report, e);
    memset(report, 0, sizeof *report);
    mp_err_set(e, "%s is not an .exfat or .ffpkg image", path);
    return MP_QV_ERROR;
}
