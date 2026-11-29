// SPDX-License-Identifier: GPL-3.0-or-later
#include "mp_idx3.h"

#include <stdlib.h>
#include <string.h>

#include "mp_hash.h"
#include "mp_platform.h"

#define IDX3_HEADER 48u
#define IDX3_RECORD 24u
#define IDX3_SLOT 16u
#define IDX3_SLOT_ALIGN 8u   // what reading a slot requires: mp_idx3_build aligns to 16, other generators to 8
#define APP0 "/app0/"
#define APP0_LEN 6u

static int fold(int c) { return c >= 'A' && c <= 'Z' ? c + 32 : c; }

static int fold_cmp(const char *a, const char *b) {
    for (;; a++, b++) {
        int x = fold((unsigned char)*a), y = fold((unsigned char)*b);
        if (x != y || !x) return x - y;
    }
}

static void wr32(uint8_t *p, uint32_t v) {
    for (int i = 0; i < 4; i++) p[i] = (uint8_t)(v >> (8 * i));
}
static void wr64(uint8_t *p, uint64_t v) {
    for (int i = 0; i < 8; i++) p[i] = (uint8_t)(v >> (8 * i));
}
static uint32_t rd32(const uint8_t *p) { return p[0] | p[1] << 8 | p[2] << 16 | (uint32_t)p[3] << 24; }
static uint64_t rd64(const uint8_t *p) { return rd32(p) | (uint64_t)rd32(p + 4) << 32; }

int mp_pack_path_check(const char *rel, mp_err *e) {
    size_t len = strlen(rel);
    if (len == 0 || rel[0] == '/') {
        mp_err_set(e, "invalid path (empty or absolute): %s", rel);
        return -1;
    }
    if (APP0_LEN + len >= 1024) {
        mp_err_set(e, "path too long for the PS5 (1024 bytes with /app0/): %s", rel);
        return -1;
    }
    const char *part = rel;
    for (const char *p = rel;; p++) {
        unsigned char c = (unsigned char)*p;
        if (c == '\\' || c == '\t' || c == '\n' || c == '\r') {
            mp_err_set(e, "path with an unsupported character (\\, tab or line break): %s", rel);
            return -1;
        }
        if (c == '/' || c == 0) {
            size_t k = (size_t)(p - part);
            if (k == 0 || (k == 1 && part[0] == '.') || (k == 2 && part[0] == '.' && part[1] == '.')) {
                mp_err_set(e, "path with an empty part, '.' or '..': %s", rel);
                return -1;
            }
            if (k > 255) {
                mp_err_set(e, "name of more than 255 bytes in: %s", rel);
                return -1;
            }
            if (!c) break;
            part = p + 1;
        }
    }
    return 0;
}

typedef struct {
    const mp_idx3_row *r;
} srow;

static int cmp_row(const void *a, const void *b) {
    return fold_cmp(((const srow *)a)->r->path, ((const srow *)b)->r->path);
}

static uint64_t slot_count(size_t n) {
    uint64_t s = 2;
    while (s < 2 * (uint64_t)n) s <<= 1;
    return s;
}

static uint64_t row_hash(const char *rel) {
    // Hash of "/app0/" + rel without building the string: same byte-by-byte count.
    uint64_t h = MP_FNV_BASIS_IDX3;
    for (const char *p = APP0; *p; p++) {
        h ^= (unsigned char)fold((unsigned char)*p);
        h *= 1099511628211ULL;
    }
    for (const unsigned char *p = (const unsigned char *)rel; *p; p++) {
        h ^= (unsigned char)fold(*p);
        h *= 1099511628211ULL;
    }
    return h ? h : 1;
}

// The parts of the index of rows[0..n): the bytes of its paths, where its hash slots start and how many there
// are; its length.
static uint64_t layout(const mp_idx3_row *rows, size_t n, uint64_t *blob, uint64_t *hash_off, uint64_t *slots) {
    *blob = 0;
    for (size_t i = 0; i < n; i++) *blob += APP0_LEN + strlen(rows[i].path) + 1;
    uint64_t path_end = IDX3_HEADER + (uint64_t)IDX3_RECORD * n + *blob;
    *hash_off = (path_end + IDX3_SLOT - 1) & ~(uint64_t)(IDX3_SLOT - 1);
    *slots = slot_count(n);
    return *hash_off + IDX3_SLOT * *slots;
}

uint64_t mp_idx3_size(const mp_idx3_row *rows, size_t n) {
    uint64_t blob, hash_off, slots;
    return layout(rows, n, &blob, &hash_off, &slots);
}

int mp_idx3_build(const mp_idx3_row *rows, size_t n, uint8_t **out, size_t *out_len, mp_err *e) {
    *out = NULL;
    *out_len = 0;
    if (n == 0 || n > 0xFFFFFFFEu) {
        mp_err_set(e, "ampr_emu.index: invalid number of files (%zu)", n);
        return -1;
    }
    for (size_t i = 0; i < n; i++)
        if (mp_pack_path_check(rows[i].path, e) != 0) return -1;
    srow *v = malloc(n * sizeof *v);
    if (!v) {
        mp_err_set(e, "out of memory");
        return -1;
    }
    for (size_t i = 0; i < n; i++) v[i].r = &rows[i];
    qsort(v, n, sizeof *v, cmp_row);
    for (size_t i = 1; i < n; i++) {
        if (fold_cmp(v[i - 1].r->path, v[i].r->path) == 0) {
            mp_err_set(e, "two paths that differ only in case: %s and %s (the runtime does not "
                          "tell them apart)", v[i - 1].r->path, v[i].r->path);
            free(v);
            return -1;
        }
    }
    // the layout mp_idx3_size gives, so the length planned before is the one built
    uint64_t blob, hash_off, slots, total = layout(rows, n, &blob, &hash_off, &slots);
    if (blob > 0xFFFFFFFFu || total > ((uint64_t)SIZE_MAX >> 1)) {
        mp_err_set(e, "ampr_emu.index too large");
        free(v);
        return -1;
    }
    uint8_t *d = calloc(1, (size_t)total);
    if (!d) {
        free(v);
        mp_err_set(e, "out of memory");
        return -1;
    }
    memcpy(d, "AMPRIDX3", 8);
    wr32(d + 8, 3);
    wr32(d + 12, IDX3_RECORD);
    wr64(d + 16, n);
    wr64(d + 24, blob);
    wr64(d + 32, hash_off);
    wr32(d + 40, IDX3_SLOT);
    wr32(d + 44, (uint32_t)slots);
    uint8_t *rec = d + IDX3_HEADER, *bp = d + IDX3_HEADER + (size_t)IDX3_RECORD * n;
    uint32_t off = 0;
    for (size_t i = 0; i < n; i++) {
        size_t pl = strlen(v[i].r->path);
        wr32(rec, off);
        wr32(rec + 4, (uint32_t)(APP0_LEN + pl));
        wr64(rec + 8, v[i].r->size);
        wr64(rec + 16, (uint64_t)v[i].r->mtime);
        memcpy(bp + off, APP0, APP0_LEN);
        memcpy(bp + off + APP0_LEN, v[i].r->path, pl);
        off += (uint32_t)(APP0_LEN + pl + 1);   // the NUL is already there thanks to calloc
        rec += IDX3_RECORD;
    }
    // Linear open addressing, like build_hash_slots: a repeated hash sets flag 1 on the
    // slot that was already there and also on the new one.
    uint8_t *sl = d + hash_off;
    uint64_t mask = slots - 1;
    for (size_t i = 0; i < n; i++) {
        uint64_t h = row_hash(v[i].r->path), pos = h & mask;
        int dup = 0;
        while (rd32(sl + IDX3_SLOT * pos + 8) != 0) {
            uint8_t *s = sl + IDX3_SLOT * pos;
            if (rd64(s) == h) {
                wr32(s + 12, rd32(s + 12) | 1u);
                dup = 1;
            }
            pos = (pos + 1) & mask;
        }
        uint8_t *s = sl + IDX3_SLOT * pos;
        wr64(s, h);
        wr32(s + 8, (uint32_t)i + 1);
        wr32(s + 12, dup ? 1u : 0u);
    }
    free(v);
    *out = d;
    *out_len = (size_t)total;
    return 0;
}

static int bad(mp_err *e, const char *why) {
    mp_err_set(e, "invalid ampr_emu.index: %s", why);
    return -1;
}

long mp_idx3_find(const mp_idx3_entry *v, size_t n, const char *rel) {
    size_t lo = 0, hi = n;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        const char *p = v[mid].app0_path;
        int c = strncmp(p, APP0, APP0_LEN) ? strcmp(p, APP0) : fold_cmp(p + APP0_LEN, rel);
        if (c == 0) return (long)mid;
        if (c < 0)
            lo = mid + 1;
        else
            hi = mid;
    }
    return -1;
}

int mp_idx3_set_row(const uint8_t *idx, size_t n, const char *rel, uint64_t size, int64_t mtime,
                    uint8_t **out, size_t *out_len, mp_err *e) {
    *out = NULL;
    *out_len = 0;
    mp_idx3_entry *v = NULL;
    size_t m = 0;
    if (mp_idx3_parse(idx, n, &v, &m, e) != 0) return -1;
    mp_idx3_row *rows = malloc((m + 1) * sizeof *rows);
    if (!rows) {
        mp_idx3_entries_free(v, m);
        mp_err_set(e, "out of memory");
        return -1;
    }
    size_t k = 0;
    int found = 0;
    for (size_t i = 0; i < m; i++) {
        rows[k].path = v[i].app0_path + APP0_LEN;
        rows[k].size = v[i].size;
        rows[k].mtime = v[i].mtime;
        if (fold_cmp(rows[k].path, rel) == 0) {   // the runtime does not distinguish case
            rows[k].path = rel;
            rows[k].size = size;
            rows[k].mtime = mtime;
            found = 1;
        }
        k++;
    }
    if (!found) {
        rows[k].path = rel;
        rows[k].size = size;
        rows[k].mtime = mtime;
        k++;
    }
    int rc = mp_idx3_build(rows, k, out, out_len, e);
    free(rows);
    mp_idx3_entries_free(v, m);
    return rc;
}

void mp_idx3_entries_free(mp_idx3_entry *v, size_t n) {
    if (!v) return;
    for (size_t i = 0; i < n; i++) free(v[i].app0_path);
    free(v);
}

int mp_idx3_parse(const uint8_t *d, size_t n, mp_idx3_entry **out, size_t *count, mp_err *e) {
    *out = NULL;
    *count = 0;
    if (n < IDX3_HEADER || memcmp(d, "AMPRIDX3", 8) != 0) return bad(e, "header");
    if (rd32(d + 8) != 3 || rd32(d + 12) != IDX3_RECORD || rd32(d + 40) != IDX3_SLOT)
        return bad(e, "version or record sizes");
    uint64_t rows = rd64(d + 16), blob = rd64(d + 24), hash_off = rd64(d + 32), slots = rd32(d + 44);
    if (rows == 0 || rows > 0xFFFFFFFEu || rows > n / IDX3_RECORD) return bad(e, "number of rows");
    uint64_t path_end = IDX3_HEADER + IDX3_RECORD * rows + blob;
    if (blob > n || path_end > hash_off || hash_off % IDX3_SLOT_ALIGN || slots < 2 || (slots & (slots - 1)) ||
        slots < 2 * rows || hash_off > n || n - hash_off != IDX3_SLOT * slots)   // no wrapping around
        return bad(e, "position or size of the tables");
    const uint8_t *bp = d + IDX3_HEADER + IDX3_RECORD * rows;
    mp_idx3_entry *v = calloc((size_t)rows, sizeof *v);
    if (!v) {
        mp_err_set(e, "out of memory");
        return -1;
    }
    int rc = 0;
    for (uint64_t i = 0; i < rows && !rc; i++) {
        const uint8_t *r = d + IDX3_HEADER + IDX3_RECORD * i;
        uint32_t off = rd32(r), len = rd32(r + 4);
        if ((uint64_t)off + len >= blob || bp[off + len] != 0 || memchr(bp + off, 0, len)) {
            rc = bad(e, "path outside the blob or without a NUL");
            break;
        }
        v[i].app0_path = malloc(len + 1u);
        if (!v[i].app0_path) {
            mp_err_set(e, "out of memory");
            rc = -1;
            break;
        }
        memcpy(v[i].app0_path, bp + off, len);
        v[i].app0_path[len] = 0;
        v[i].size = rd64(r + 8);
        v[i].mtime = (int64_t)rd64(r + 16);
        if (len <= APP0_LEN || memcmp(v[i].app0_path, APP0, APP0_LEN) != 0 ||
            mp_pack_path_check(v[i].app0_path + APP0_LEN, e) != 0) {
            rc = -1;
            if (!e || strncmp(e->msg, "ampr_emu", 8)) bad(e, "path that does not start with /app0/ or is invalid");
            break;
        }
        if (i && fold_cmp(v[i - 1].app0_path, v[i].app0_path) >= 0) {
            rc = bad(e, "rows out of order, or repeated apart from case");
            break;
        }
    }
    // Each row has to be in the hash table: in a slot with its hash and number, with no empty slot between
    // that slot and the one its hash starts at, as a lookup probes them. One pass over the slots, from an empty
    // one: a lookup of each row in turn takes rows x slots steps on a forged table (none empty, every row far
    // from its start), minutes or hours.
    const uint8_t *sl = d + hash_off;
    uint64_t mask = slots - 1, start = slots, run = 0;   // full slots right before the one looked at
    uint64_t *hv = rc ? NULL : malloc((size_t)rows * sizeof *hv);
    uint8_t *found = rc ? NULL : calloc((size_t)rows, 1);
    if (!rc && (!hv || !found)) {
        mp_err_set(e, "out of memory");
        rc = -1;
    }
    for (uint64_t i = 0; i < rows && !rc; i++) hv[i] = mp_idx3_path_hash(v[i].app0_path);
    for (uint64_t k = 0; k < slots && !rc && start == slots; k++)
        if (rd32(sl + IDX3_SLOT * k + 8) == 0) start = k;
    for (uint64_t step = 1; step <= slots && !rc; step++) {
        uint64_t pos = start == slots ? step - 1 : (start + step) & mask;   // none empty: one run, all reachable
        const uint8_t *s = sl + IDX3_SLOT * pos;
        uint32_t at = rd32(s + 8);
        if (at == 0) {
            run = 0;
            continue;
        }
        if (at <= rows && rd64(s) == hv[at - 1] && (start == slots || ((pos - (hv[at - 1] & mask)) & mask) <= run))
            found[at - 1] = 1;
        run++;
    }
    for (uint64_t i = 0; i < rows && !rc; i++)
        if (!found[i]) rc = bad(e, "a row is not in the hash table");
    free(hv);
    free(found);
    if (rc) {
        mp_idx3_entries_free(v, (size_t)rows);
        return -1;
    }
    *out = v;
    *count = (size_t)rows;
    return 0;
}
