// SPDX-License-Identifier: GPL-3.0-or-later
// The quick verify of a MaxPack image against its maxpack.sums (see mp_maximg.h), apart from the layout
// check of each kind: maxpack.sums read, every file it lists read once and hashed, then the files of the image
// it does not list. Serves every kind of MaxPack image alike, and tells every kind of image apart. MaxPack for the
// console builds this file too: no global state (not mp_cancel_check, not mp_parallel) and no OS call outside
// mp_platform.h.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_exfat.h"
#include "mp_exfat_fmt.h"
#include "mp_ffpfs.h"
#include "mp_ffpkg.h"
#include "mp_hash.h"
#include "mp_maximg.h"
#include "mp_pfs_fmt.h"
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

// ---- a PFS container, told from the outer image alone -------------------------------------------------------

#define PFS_INODE 0xA8u   // an unsigned 32-bit inode
#define PFS_DIR_MAX (1u << 20)

// The bytes of the folder whose inode is di (at most PFS_DIR_MAX, malloc'd, *len), or NULL.
static uint8_t *pfs_dir(mp_image *img, uint32_t bs, const uint8_t *di, uint64_t *len) {
    uint64_t size = rd64(di + 0x08), db0 = rd32(di + 0x64);
    size_t got = 0;
    if ((rd32(di) & 0xF000u) != 0x4000u || size == 0 || size > PFS_DIR_MAX) return NULL;
    uint8_t *d = malloc((size_t)size);
    if (d && (mp_image_pread(img, d, (size_t)size, db0 * bs, &got, NULL) != 0 || got != size)) {
        free(d);
        d = NULL;
    }
    *len = size;
    return d;
}

// The entries of a folder's bytes but "." and "..": how many (up to 2), and the first one's inode and type.
static int pfs_entries(const uint8_t *d, uint64_t len, const char *only, uint32_t *ino, int32_t *type) {
    int n = 0;
    for (uint64_t at = 0; at + 16 <= len && n < 2;) {
        uint32_t namelen = rd32(d + at + 8), size = rd32(d + at + 12);
        int32_t t = (int32_t)rd32(d + at + 4);
        if (size < 17 || size % 8 || namelen + 16 > size || size > len - at) break;   // the end, or damage
        const uint8_t *e = d + at;
        at += size;
        if (t == 4 || t == 5) continue;
        if (only && (namelen != strlen(only) || memcmp(e + 16, only, namelen) != 0)) continue;
        if (n++ == 0) {
            *ino = rd32(e);
            *type = t;
        }
    }
    return n;
}

// 1 when the PFS image at path is a container: its uroot holds one file, a PFSC stream or (stored as is) an
// image by its signature. Only the outer image's header, inode table and two folders are read.
static int pfs_container(const char *path) {
    mp_image *img = NULL;
    if (mp_image_open_file(path, &img, NULL) != 0) return 0;
    uint8_t h[0x50], *sr = NULL, *ur = NULL, *it = NULL;
    size_t got = 0;
    int yes = 0;
    uint32_t bs = 0, uroot = 0, file = 0;
    int32_t type = 0;
    uint64_t len = 0, ninodes = 0;
    if (mp_image_pread(img, h, sizeof h, 0, &got, NULL) != 0 || got != sizeof h) goto done;
    bs = rd32(h + 0x20);   // a power of two from 4096 (mp_pfs_is_image)
    ninodes = rd64(h + 0x30);
    uint64_t itab = rd64(h + 0x40), ipb = bs / PFS_INODE;
    // The table must hold every inode the header counts: an index is then always inside the bytes read. Its blocks
    // are bounded before itab * bs is taken, so that the product cannot wrap (nor db0 * bs below: 2^32 x 2^20).
    if (ninodes == 0 || itab > (64u << 20) / bs || itab > img->size / bs ||
        itab < ninodes / ipb + (ninodes % ipb != 0) || itab > ninodes / ipb + 1)
        goto done;
    if (!(it = malloc((size_t)(itab * bs))) || mp_image_pread(img, it, (size_t)(itab * bs), bs, &got, NULL) != 0 ||
        got != itab * bs)
        goto done;
#define INO(i) (it + ((i) / ipb) * bs + ((i) % ipb) * PFS_INODE)
    uint64_t root = rd64(h + 0x48);
    if (root >= ninodes || !(sr = pfs_dir(img, bs, INO(root), &len))) goto done;
    if (pfs_entries(sr, len, "uroot", &uroot, &type) < 1 || type != 3 || uroot >= ninodes) goto done;
    if (!(ur = pfs_dir(img, bs, INO(uroot), &len))) goto done;
    if (pfs_entries(ur, len, NULL, &file, &type) != 1 || type != 2 || file >= ninodes) goto done;
    const uint8_t *di = INO(file);
#undef INO
    uint64_t size = rd64(di + 0x08), db0 = rd32(di + 0x64), size2 = rd64(di + 0x10);
    if (db0 * bs > img->size || size > img->size - db0 * bs || size < 4) goto done;
    if (rd32(di + 0x04) & 0x1u) {   // compressed: a PFSC stream
        uint8_t m[4];
        yes = mp_image_pread(img, m, 4, db0 * bs, &got, NULL) == 0 && got == 4 && !memcmp(m, "PFSC", 4) && size2;
        goto done;
    }
    mp_image *view = NULL;
    mp_image_type t = MP_IMG_UNKNOWN;
    mp_image *outer = img;
    img = NULL;
    if (mp_image_slice(outer, db0 * bs, size, path, &view, NULL) != 0) goto done;   // takes outer
    yes = mp_image_probe(view, &t, NULL) == 0 && (t == MP_IMG_EXFAT || t == MP_IMG_UFS2 || t == MP_IMG_PFS);
    mp_image_close(view);
done:
    free(sr);
    free(ur);
    free(it);
    mp_image_close(img);
    return yes;
}

int mp_maximg_kind_of(const char *path) {
    if (mp_exfat_is_image(path)) return MP_MAXIMG_EXFAT;
    if (mp_ufs2_is_image(path)) return MP_MAXIMG_FFPKG;
    if (!mp_pfs_is_image(path)) return MP_MAXIMG_NONE;
    return pfs_container(path) ? MP_MAXIMG_FFPFSC : MP_MAXIMG_FFPFS;
}

const char *mp_maximg_ext(int kind) {
    switch (kind) {
    case MP_MAXIMG_EXFAT: return ".exfat";
    case MP_MAXIMG_FFPKG: return ".ffpkg";
    case MP_MAXIMG_FFPFS: return ".ffpfs";
    case MP_MAXIMG_FFPFSC: return ".ffpfsc";
    default: return "";
    }
}

int mp_maximg_open(const char *path, int kind, mp_source **out, mp_err *e) {
    *out = NULL;
    if (kind == MP_MAXIMG_EXFAT) return mp_exfat_open(path, out, e);
    if (kind != MP_MAXIMG_FFPKG && kind != MP_MAXIMG_FFPFS && kind != MP_MAXIMG_FFPFSC) {
        mp_err_set(e, "%s is not an .exfat, .ffpkg, .ffpfs or .ffpfsc image", path);
        return -1;
    }
    mp_image *img = NULL;
    if (mp_image_open_file(path, &img, e) != 0) return -1;
    // the readers take img, closed on failure too; a container is opened through to the image it holds
    return kind == MP_MAXIMG_FFPKG ? mp_ufs2_open_image(img, out, e) : mp_pfs_open_image(img, 1, out, e);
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

int mp_maximg_verify_laid_out(const char *path, int kind, int (*layout)(const char *path, mp_err *e),
                              const mp_qv_progress *progress, const mp_qv_cancel *cancel, mp_qv_report *report,
                              mp_err *e) {
    memset(report, 0, sizeof *report);
    if (layout(path, e) != 0) {
        // a layout MaxPack does not write is no damage when the image is another tool's: it has no maxpack.sums
        mp_source *o = NULL;
        mp_err oe = {{0}};
        int foreign = mp_maximg_open(path, kind, &o, &oe) == 0 && mp_source_find(o, MP_EXFAT_SUMS) < 0;
        if (o) mp_source_close(o);
        if (!foreign) return MP_QV_ERROR;
        mp_err_set(e, "%s cannot be verified: it was not made by MaxPack (it has no %s)", path, MP_EXFAT_SUMS);
        return MP_QV_NOT_MAXPACK;
    }
    mp_source *src = NULL;
    if (mp_maximg_open(path, kind, &src, e) != 0) return MP_QV_ERROR;
    int rc = mp_maximg_verify_source(src, path, progress, cancel, report, e);
    mp_source_close(src);
    return rc;
}

int mp_maximg_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                           mp_qv_report *report, mp_err *e) {
    switch (mp_maximg_kind_of(path)) {
    case MP_MAXIMG_EXFAT: return mp_exfat_verify_quick(path, progress, cancel, report, e);
    case MP_MAXIMG_FFPKG: return mp_ffpkg_verify_quick(path, progress, cancel, report, e);
    case MP_MAXIMG_FFPFS: return mp_ffpfs_verify_quick(path, progress, cancel, report, e);
    case MP_MAXIMG_FFPFSC: return mp_ffpfsc_verify_quick(path, progress, cancel, report, e);
    default: break;
    }
    memset(report, 0, sizeof *report);
    mp_err_set(e, "%s is not an .exfat, .ffpkg, .ffpfs or .ffpfsc image", path);
    return MP_QV_ERROR;
}
