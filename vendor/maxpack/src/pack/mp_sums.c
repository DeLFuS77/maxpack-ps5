// SPDX-License-Identifier: GPL-3.0-or-later
// maxpack.sums, version 1 (docs/exfat-image.md). Console-bound: no global state.
#include "mp_sums.h"

#include <inttypes.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_exfat_fmt.h"
#include "mp_hash.h"
#include "mp_idx3.h"

#define BAD "maxpack.sums is damaged"

// A path a reader may join to the folder it writes in: what a .p5z's manifest takes (mp_pack_path_check:
// relative, no backslash, no empty part, '.' or '..'), not beginning with a drive letter ("C:"), and without a
// NUL (len, its bytes). 0, or -1 with e saying why.
static int path_safe(const char *p, size_t len, mp_err *e) {
    if (memchr(p, 0, len)) {
        mp_err_set(e, "path with a NUL byte");
        return -1;
    }
    if (mp_pack_path_check(p, e) != 0) return -1;
    if (((p[0] >= 'A' && p[0] <= 'Z') || (p[0] >= 'a' && p[0] <= 'z')) && p[1] == ':') {
        mp_err_set(e, "path with a drive letter: %s", p);
        return -1;
    }
    return 0;
}

// ---- writing --------------------------------------------------------------------------------

typedef struct {
    char *p;
    size_t n, cap;
    int fail;
} buf;

static void put(buf *b, const char *fmt, ...) {
    if (b->fail) return;
    char tmp[512];
    va_list ap;
    va_start(ap, fmt);
    int k = vsnprintf(tmp, sizeof tmp, fmt, ap);
    va_end(ap);
    if (k < 0 || (size_t)k >= sizeof tmp) {
        b->fail = 1;
        return;
    }
    if (b->n + (size_t)k + 1 > b->cap) {
        size_t nc = b->cap ? b->cap * 2 : 4096;
        while (nc < b->n + (size_t)k + 1) nc *= 2;
        char *q = realloc(b->p, nc);
        if (!q) {
            b->fail = 1;
            return;
        }
        b->p = q;
        b->cap = nc;
    }
    memcpy(b->p + b->n, tmp, (size_t)k);
    b->n += (size_t)k;
}

static void put_raw(buf *b, const char *s, size_t n) {
    if (b->fail) return;
    if (b->n + n + 1 > b->cap) {
        size_t nc = b->cap ? b->cap * 2 : 4096;
        while (nc < b->n + n + 1) nc *= 2;
        char *q = realloc(b->p, nc);
        if (!q) {
            b->fail = 1;
            return;
        }
        b->p = q;
        b->cap = nc;
    }
    memcpy(b->p + b->n, s, n);
    b->n += n;
}

static int path_ok(const char *p) {
    if (!p || !*p) return 0;
    for (; *p; p++)
        if (*p == '\t' || *p == '\n' || *p == '\r') return 0;
    return 1;
}

static int cmp_stored(const void *a, const void *b) {
    return strcmp((*(const mp_sums_stored *const *)a)->path, (*(const mp_sums_stored *const *)b)->path);
}
static int cmp_orig(const void *a, const void *b) {
    return strcmp((*(const mp_manifest_entry *const *)a)->path,
                  (*(const mp_manifest_entry *const *)b)->path);
}

// A header value with control characters as spaces, at most max-1 bytes.
static void put_clean(buf *b, const char *key, const char *v, size_t max) {
    char c[128];
    size_t n = 0;
    for (; v[n] && n < max - 1 && n < sizeof c - 1; n++) {
        unsigned char ch = (unsigned char)v[n];
        c[n] = (ch < 0x20 || ch == 0x7f) ? ' ' : (char)ch;
    }
    c[n] = 0;
    put(b, "%s\t%s\n", key, c);
}

int mp_sums_write(const mp_sums *s, char **out, size_t *len, mp_err *e) {
    *out = NULL;
    *len = 0;
    const mp_sums_stored **ps = NULL;
    const mp_manifest_entry **po = NULL;
    buf b = {0};
    int rc = -1;
    if (s->man.n && !s->man.v) goto nomem;
    ps = malloc((s->nstored + 1) * sizeof *ps);
    po = malloc((s->man.n + 1) * sizeof *po);
    if (!ps || !po) goto nomem;
    for (size_t i = 0; i < s->nstored; i++) {
        if (!path_ok(s->stored[i].path)) {
            mp_err_set(e, "a stored path is empty or has a TAB or a line break");
            goto done;
        }
        mp_err pe = {{0}};
        if (path_safe(s->stored[i].path, strlen(s->stored[i].path), &pe) != 0) {
            mp_err_set(e, "a stored path cannot be in maxpack.sums: %s", pe.msg);
            goto done;
        }
        if (s->stored[i].kind != MP_SUMS_FILE && s->stored[i].kind != MP_SUMS_VOLUME) {
            mp_err_set(e, "\"%s\" has an unknown kind", s->stored[i].path);
            goto done;
        }
        ps[i] = &s->stored[i];
    }
    for (size_t i = 0; i < s->man.n; i++) {
        if (!path_ok(s->man.v[i].path)) {
            mp_err_set(e, "an original path is empty or has a TAB or a line break");
            goto done;
        }
        mp_err pe = {{0}};
        if (path_safe(s->man.v[i].path, strlen(s->man.v[i].path), &pe) != 0) {
            mp_err_set(e, "an original path cannot be in maxpack.sums: %s", pe.msg);
            goto done;
        }
        if (s->man.v[i].flags & ~(uint32_t)(MP_MANIFEST_PACKED | MP_MANIFEST_REPLACED) ||
            (s->man.v[i].flags & MP_MANIFEST_PACKED && s->man.v[i].flags & MP_MANIFEST_REPLACED)) {
            mp_err_set(e, "\"%s\" has unknown flags", s->man.v[i].path);
            goto done;
        }
        po[i] = &s->man.v[i];
    }
    if (s->nstored > 1) qsort(ps, s->nstored, sizeof *ps, cmp_stored);
    if (s->man.n > 1) qsort(po, s->man.n, sizeof *po, cmp_orig);
    for (size_t i = 1; i < s->nstored; i++)
        if (!strcmp(ps[i - 1]->path, ps[i]->path)) {
            mp_err_set(e, "\"%s\" is stored twice", ps[i]->path);
            goto done;
        }
    for (size_t i = 1; i < s->man.n; i++)
        if (!strcmp(po[i - 1]->path, po[i]->path)) {
            mp_err_set(e, "\"%s\" is listed twice", po[i]->path);
            goto done;
        }

    char id[33], hex[65];
    for (int i = 0; i < 16; i++) snprintf(id + 2 * i, 3, "%02x", s->man.archive_id[i]);
    put(&b, "maxpack.sums %d\n", MP_SUMS_VERSION);
    put_clean(&b, "title_id", s->man.title_id, sizeof s->man.title_id);
    put_clean(&b, "content_version", s->man.content_version, sizeof s->man.content_version);
    put_clean(&b, "title_name", s->man.title_name, sizeof s->man.title_name);
    put(&b, "level\t%d\n", s->man.level);
    put(&b, "archive_id\t%s\n", id);
    put(&b, "stored\t%zu\n", s->nstored);
    for (size_t i = 0; i < s->nstored; i++) {
        mp_sha256_hex(ps[i]->sha, hex);
        put(&b, "%s\t%" PRIu64 "\t%" PRId64 "\t%s\t", ps[i]->kind == MP_SUMS_VOLUME ? "volume" : "file",
            ps[i]->size, ps[i]->mtime, hex);
        put_raw(&b, ps[i]->path, strlen(ps[i]->path));
        put_raw(&b, "\n", 1);
    }
    put(&b, "original\t%zu\n", s->man.n);
    for (size_t i = 0; i < s->man.n; i++) {
        uint32_t f = po[i]->flags;
        mp_sha256_hex(po[i]->sha, hex);
        put(&b, "%s\t%" PRIu64 "\t%" PRId64 "\t%s\t",
            (f & MP_MANIFEST_PACKED) ? "packed" : (f & MP_MANIFEST_REPLACED) ? "replaced" : "loose",
            po[i]->size, po[i]->mtime, hex);
        put_raw(&b, po[i]->path, strlen(po[i]->path));
        put_raw(&b, "\n", 1);
    }
    if (b.fail) goto nomem;
    if (b.n + 70 > MP_SUMS_MAX) {
        mp_err_set(e, "maxpack.sums would be over %u MiB", MP_SUMS_MAX >> 20);
        goto done;
    }
    {
        uint8_t d[32];
        mp_sha256 h;
        mp_sha256_init(&h);
        mp_sha256_update(&h, b.p, b.n);
        mp_sha256_final(&h, d);
        mp_sha256_hex(d, hex);
        put(&b, "end\t%s\n", hex);
    }
    if (b.fail) goto nomem;
    *out = b.p;
    *len = b.n;
    b.p = NULL;
    rc = 0;
    goto done;
nomem:
    mp_err_set(e, "out of memory");
done:
    free(b.p);
    free(ps);
    free(po);
    return rc;
}

uint64_t mp_sums_size_max(size_t nstored, uint64_t stored_path_bytes, size_t noriginals,
                          uint64_t original_path_bytes) {
    return 1024 + 128 + 120 * (uint64_t)nstored + stored_path_bytes + 120 * (uint64_t)noriginals +
           original_path_bytes;
}

// ---- reading --------------------------------------------------------------------------------

void mp_sums_free(mp_sums *s) {
    if (!s) return;
    for (size_t i = 0; i < s->nstored; i++) free(s->stored[i].path);
    free(s->stored);
    s->stored = NULL;
    s->nstored = 0;
    mp_pack_manifest_free(&s->man);
}

typedef struct {
    const char *p, *end;
} cur;

// The next line of c, without its LF; 0 when there is none (no more text, or no LF before the end).
static int next_line(cur *c, const char **ls, size_t *ll) {
    if (c->p >= c->end) return 0;
    const char *nl = memchr(c->p, '\n', (size_t)(c->end - c->p));
    if (!nl) return 0;
    *ls = c->p;
    *ll = (size_t)(nl - c->p);
    c->p = nl + 1;
    return 1;
}

// A line "key\tvalue": the value, or NULL when the key is another or there is no TAB.
static int key_value(const char *ls, size_t ll, const char *key, const char **v, size_t *vl) {
    size_t kl = strlen(key);
    if (ll < kl + 1 || memcmp(ls, key, kl) != 0 || ls[kl] != '\t') return 0;
    *v = ls + kl + 1;
    *vl = ll - kl - 1;
    return memchr(*v, '\t', *vl) == NULL;
}

static int parse_u64(const char *p, size_t n, uint64_t *v) {
    if (n == 0 || n > 20 || (p[0] == '0' && n > 1)) return 0;
    uint64_t r = 0;
    for (size_t i = 0; i < n; i++) {
        if (p[i] < '0' || p[i] > '9') return 0;
        unsigned d = (unsigned)(p[i] - '0');
        if (r > (UINT64_MAX - d) / 10) return 0;
        r = r * 10 + d;
    }
    *v = r;
    return 1;
}

static int parse_i64(const char *p, size_t n, int64_t *v) {
    int neg = n > 0 && p[0] == '-';
    uint64_t u;
    if (neg && (n == 2 && p[1] == '0')) return 0;   // "-0"
    if (!parse_u64(p + neg, n - (size_t)neg, &u)) return 0;
    if (neg) {
        if (u > (uint64_t)INT64_MAX + 1) return 0;
        *v = u == (uint64_t)INT64_MAX + 1 ? INT64_MIN : -(int64_t)u;
    } else {
        if (u > (uint64_t)INT64_MAX) return 0;
        *v = (int64_t)u;
    }
    return 1;
}

static int hex_digit(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    return -1;
}

static int parse_hex(const char *p, size_t n, uint8_t *out, size_t bytes) {
    if (n != bytes * 2) return 0;
    for (size_t i = 0; i < bytes; i++) {
        int a = hex_digit(p[2 * i]), b = hex_digit(p[2 * i + 1]);
        if (a < 0 || b < 0) return 0;
        out[i] = (uint8_t)(a << 4 | b);
    }
    return 1;
}

static int copy_value(char *dst, size_t cap, const char *v, size_t vl) {
    if (vl >= cap) return 0;
    memcpy(dst, v, vl);
    dst[vl] = 0;
    return 1;
}

// One record line: size, mtime, sha and path (after the kind word, already matched); *plen, the path's bytes
// (a NUL among them is for the caller to refuse).
static int record(const char *v, size_t vl, uint64_t *size, int64_t *mtime, uint8_t sha[32],
                  char **path, size_t *plen) {
    const char *t[3];
    size_t at = 0;
    for (int i = 0; i < 3; i++) {
        const char *tab = memchr(v + at, '\t', vl - at);
        if (!tab) return 0;
        t[i] = tab;
        at = (size_t)(tab - v) + 1;
    }
    const char *pa = v + at;
    size_t pl = vl - at;
    if (pl == 0 || memchr(pa, '\t', pl)) return 0;
    if (!parse_u64(v, (size_t)(t[0] - v), size)) return 0;
    if (!parse_i64(t[0] + 1, (size_t)(t[1] - t[0] - 1), mtime)) return 0;
    if (!parse_hex(t[1] + 1, (size_t)(t[2] - t[1] - 1), sha, 32)) return 0;
    char *c = malloc(pl + 1);
    if (!c) return 0;
    memcpy(c, pa, pl);
    c[pl] = 0;
    *path = c;
    *plen = pl;
    return 1;
}

// Splits "word\trest" where word is one of the two given; gives which (0 or 1) and the rest.
static int record_kind(const char *ls, size_t ll, const char *w0, const char *w1, const char **rest,
                       size_t *rl) {
    const char *w[2] = {w0, w1};
    for (int i = 0; i < 2; i++) {
        size_t k = strlen(w[i]);
        if (ll > k && memcmp(ls, w[i], k) == 0 && ls[k] == '\t') {
            *rest = ls + k + 1;
            *rl = ll - k - 1;
            return i;
        }
    }
    return -1;
}

int mp_sums_parse(const char *p, size_t n, mp_sums *out, mp_err *e) {
    memset(out, 0, sizeof *out);
    if (n > MP_SUMS_MAX) {
        mp_err_set(e, "maxpack.sums is over %u MiB", MP_SUMS_MAX >> 20);
        return -1;
    }
    static const char first[] = "maxpack.sums ";
    const size_t fl = sizeof first - 1;
    const char *nl = n ? memchr(p, '\n', n) : NULL;
    if (!nl) {
        mp_err_set(e, "maxpack.sums is cut short");
        return -1;
    }
    if ((size_t)(nl - p) < fl || memcmp(p, first, fl) != 0) {
        mp_err_set(e, "not a maxpack.sums file");
        return -1;
    }
    {
        uint64_t ver;
        if (!parse_u64(p + fl, (size_t)(nl - p) - fl, &ver)) {
            mp_err_set(e, BAD);
            return -1;
        }
        if (ver > MP_SUMS_VERSION) {
            mp_err_set(e, "maxpack.sums is version %" PRIu64 ": a newer MaxPack wrote it", ver);
            return -1;
        }
        if (ver != MP_SUMS_VERSION) {
            mp_err_set(e, BAD);
            return -1;
        }
    }
    if (memchr(p, '\r', n)) {
        mp_err_set(e, BAD " (CR in it)");
        return -1;
    }
    // the end line: the last one, "end\t<64 hex>\n"
    if (p[n - 1] != '\n') {
        mp_err_set(e, "maxpack.sums is cut short");
        return -1;
    }
    size_t last = n - 1;
    while (last > 0 && p[last - 1] != '\n') last--;
    if (n - last != 4 + 64 + 1 || memcmp(p + last, "end\t", 4) != 0) {
        mp_err_set(e, "maxpack.sums is cut short");
        return -1;
    }
    {
        uint8_t want[32], d[32];
        if (!parse_hex(p + last + 4, 64, want, 32)) {
            mp_err_set(e, BAD);
            return -1;
        }
        mp_sha256 h;
        mp_sha256_init(&h);
        mp_sha256_update(&h, p, last);
        mp_sha256_final(&h, d);
        if (memcmp(d, want, 32) != 0) {
            mp_err_set(e, BAD);
            return -1;
        }
    }

    cur c = {nl + 1, p + last};
    const char *ls, *v;
    size_t ll, vl, pl = 0;
    uint64_t cnt, at = 0;
    const char *what = "";
    mp_err pe = {{0}};
    // the header
    if (!next_line(&c, &ls, &ll) || !key_value(ls, ll, "title_id", &v, &vl) ||
        !copy_value(out->man.title_id, sizeof out->man.title_id, v, vl))
        goto bad;
    if (!next_line(&c, &ls, &ll) || !key_value(ls, ll, "content_version", &v, &vl) ||
        !copy_value(out->man.content_version, sizeof out->man.content_version, v, vl))
        goto bad;
    if (!next_line(&c, &ls, &ll) || !key_value(ls, ll, "title_name", &v, &vl) ||
        !copy_value(out->man.title_name, sizeof out->man.title_name, v, vl))
        goto bad;
    if (!next_line(&c, &ls, &ll) || !key_value(ls, ll, "level", &v, &vl) || !parse_u64(v, vl, &cnt) ||
        cnt > 22)
        goto bad;
    out->man.level = (int)cnt;
    if (!next_line(&c, &ls, &ll) || !key_value(ls, ll, "archive_id", &v, &vl) ||
        !parse_hex(v, vl, out->man.archive_id, 16))
        goto bad;

    // the stored files: the count is bounded by what the text can hold before any allocation
    if (!next_line(&c, &ls, &ll) || !key_value(ls, ll, "stored", &v, &vl) || !parse_u64(v, vl, &cnt) ||
        cnt > (uint64_t)(c.end - c.p) / 8)
        goto bad;
    if (cnt) {
        out->stored = calloc((size_t)cnt, sizeof *out->stored);
        if (!out->stored) goto nomem;
    }
    for (uint64_t i = 0; i < cnt; i++) {
        const char *rest;
        size_t rl;
        int k;
        if (!next_line(&c, &ls, &ll) || (k = record_kind(ls, ll, "file", "volume", &rest, &rl)) < 0) goto bad;
        mp_sums_stored *r = &out->stored[i];
        if (!record(rest, rl, &r->size, &r->mtime, r->sha, &r->path, &pl)) goto bad;
        out->nstored = (size_t)i + 1;   // so mp_sums_free frees its path
        if (path_safe(r->path, pl, &pe) != 0) {
            what = "stored";
            at = i + 1;
            goto unsafe;
        }
        r->kind = k == 1 ? MP_SUMS_VOLUME : MP_SUMS_FILE;
        if (i && strcmp(out->stored[i - 1].path, r->path) >= 0) goto bad;
    }
    // the originals
    if (!next_line(&c, &ls, &ll) || !key_value(ls, ll, "original", &v, &vl) || !parse_u64(v, vl, &cnt) ||
        cnt > (uint64_t)(c.end - c.p) / 8)
        goto bad;
    if (cnt) {
        out->man.v = calloc((size_t)cnt, sizeof *out->man.v);
        if (!out->man.v) goto nomem;
    }
    for (uint64_t i = 0; i < cnt; i++) {
        const char *rest;
        size_t rl;
        int k;
        if (!next_line(&c, &ls, &ll)) goto bad;
        k = record_kind(ls, ll, "loose", "packed", &rest, &rl);
        if (k < 0) {
            k = record_kind(ls, ll, "replaced", "replaced", &rest, &rl);
            if (k < 0) goto bad;
            k = 2;
        }
        mp_manifest_entry *r = &out->man.v[i];
        if (!record(rest, rl, &r->size, &r->mtime, r->sha, &r->path, &pl)) goto bad;
        out->man.n = (size_t)i + 1;
        if (path_safe(r->path, pl, &pe) != 0) {
            what = "original";
            at = i + 1;
            goto unsafe;
        }
        r->flags = k == 0 ? 0 : k == 1 ? MP_MANIFEST_PACKED : MP_MANIFEST_REPLACED;
        if (i && strcmp(out->man.v[i - 1].path, r->path) >= 0) goto bad;
    }
    if (c.p != c.end) goto bad;   // something between the last record and `end`
    return 0;
unsafe:   // a path a reader would write outside its folder, or could not write there
    mp_sums_free(out);
    memset(out, 0, sizeof *out);
    mp_err_set(e, BAD " (%s record %" PRIu64 ": %s)", what, at, pe.msg);
    return -1;
bad:
    mp_sums_free(out);
    memset(out, 0, sizeof *out);
    mp_err_set(e, BAD);
    return -1;
nomem:
    mp_sums_free(out);
    memset(out, 0, sizeof *out);
    mp_err_set(e, "out of memory");
    return -1;
}

long mp_sums_find(const mp_sums *s, const char *path) {
    size_t lo = 0, hi = s->nstored;   // the records are in strcmp order (mp_sums_parse checks it)
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        int c = strcmp(s->stored[mid].path, path);
        if (c == 0) return (long)mid;
        if (c < 0) lo = mid + 1;
        else hi = mid;
    }
    return -1;
}

int mp_sums_read(mp_source *img, mp_sums *out, mp_err *e) {
    memset(out, 0, sizeof *out);
    long i = mp_source_find(img, MP_EXFAT_SUMS);
    if (i < 0) return 1;
    const mp_entry *en = mp_source_entry(img, (size_t)i);
    if (!en) return -1;
    if (en->size > MP_SUMS_MAX) {
        mp_err_set(e, "maxpack.sums is over %u MiB", MP_SUMS_MAX >> 20);
        return -1;
    }
    size_t n = (size_t)en->size;
    char *t = malloc(n ? n : 1);
    if (!t) {
        mp_err_set(e, "out of memory");
        return -1;
    }
    if (n && mp_source_read(img, (size_t)i, 0, t, n, e) != 0) {
        free(t);
        return -1;
    }
    int r = mp_sums_parse(t, n, out, e);
    free(t);
    return r == 0 ? 0 : -1;
}
