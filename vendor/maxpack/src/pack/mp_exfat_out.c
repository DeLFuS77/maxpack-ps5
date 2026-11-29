// SPDX-License-Identifier: GPL-3.0-or-later
// The .exfat image output (docs/exfat-image.md). plan lays the whole image out from what will come: the
// clusters of a bitmap, a FAT and a heap big enough for the most the files can take, the up-case table, and
// the root and every folder sized exactly; the file is created and cut to the first cluster of the files. Each
// file then starts at the next free cluster, written as it comes and hashed on the way (a volume from byte 64);
// the gaps are made by cutting the file longer, never by writing zeros. finish adds maxpack.sums last, then
// writes the bitmap, the FAT chains, every folder and the boot region twice into the room plan left, and cuts
// the file to its last free cluster. Written from Microsoft's published exFAT specification, with Dump Forge,
// ps5upload, Alembic and ShadowMountPlus read as references (THIRD_PARTY_NOTICES).
#include "mp_exfat.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_exfat_fmt.h"
#include "mp_hash.h"
#include "mp_platform.h"
#include "mp_sums.h"

#define CS ((uint64_t)MP_EXFAT_CLUSTER)
#define SECTOR 512u
#define FAT_OFFSET 128u                  // sectors
#define BOOT_REGION (12u * SECTOR)
#define FOLDER_MAX (64ull << 20)         // what mp_exfat_check_names lets a folder take
#define CLUSTERS_MAX 0xFFFFFFF5ull       // the most clusters of an exFAT volume
#define EOC 0xFFFFFFFFu                  // end of a FAT chain
#define FILE_ATTR 0x20u
#define DIR_ATTR 0x10u
#define SUMS_ATTR 0x22u                  // a file, hidden

enum { CUR_NONE, CUR_FILE, CUR_SKIP, CUR_VOLUME };

typedef struct {
    char *path;
    const char *name;   // its last component, inside path
    int role;
    uint64_t size_max;
    uint32_t dir;       // its folder in dirs
    int written;
    uint64_t size;
    int64_t mtime;
    uint32_t first;     // 0 for an empty file
    uint8_t sha[32];
} xfile;

typedef struct {
    char *path;         // "" for the root
    size_t plen;
    const char *name;
    uint32_t parent;
    uint64_t bytes;     // its entries, with the unused slot at its end
    uint32_t first, clusters;
} xdir;

typedef struct {
    char name[24];
    int written;
    uint64_t size;      // with its header
    uint32_t first;
    uint8_t sha[32];    // of bytes [64, end)
} xvol;

typedef struct {
    char *path;
    mp_exfat_opts opts;   // for the read-back
    const char *code;
    mp_wfile *f;
    int planned, created, finished;
    xfile *files;   // sorted by path
    size_t nfiles;
    xdir *dirs;     // sorted by path, so the root is first
    size_t ndirs;
    xvol *vols;
    uint32_t volumes_max, nvol;
    uint64_t volume_bytes_max, volume_bytes;
    uint64_t sums_max;
    int64_t gen_mtime;
    mp_exfat_geom g;
    uint32_t upcase, next;   // the up-case table's cluster; the next free one
    int cur;                 // CUR_*
    xfile *cf;               // CUR_FILE: the file being written
    uint64_t got;
    mp_sha256 sha;
} xout;

static void wr16(uint8_t *p, uint16_t v) {
    p[0] = (uint8_t)v;
    p[1] = (uint8_t)(v >> 8);
}
static void wr32(uint8_t *p, uint32_t v) {
    for (int i = 0; i < 4; i++) p[i] = (uint8_t)(v >> (8 * i));
}
static void wr64(uint8_t *p, uint64_t v) {
    wr32(p, (uint32_t)v);
    wr32(p + 4, (uint32_t)(v >> 32));
}

static uint64_t clusters_of(uint64_t n) { return n / CS + (n % CS != 0); }
static uint64_t sat_add(uint64_t a, uint64_t b) { return a > UINT64_MAX - b ? UINT64_MAX : a + b; }
static uint64_t cluster_off(const xout *x, uint32_t c) { return (uint64_t)x->g.heap_sector * SECTOR + (c - 2ull) * CS; }

static int ieq(const char *a, const char *b) {
    for (;; a++, b++) {
        int p = (unsigned char)*a, q = (unsigned char)*b;
        if (p >= 'A' && p <= 'Z') p += 32;
        if (q >= 'A' && q <= 'Z') q += 32;
        if (p != q) return 0;
        if (!p) return 1;
    }
}

// The bytes of the entry set of a name (the names are checked by then).
static uint64_t set_bytes(const char *name) {
    uint16_t u[255];
    size_t n = 0;
    if (mp_exfat_utf16(name, strlen(name), u, &n) != 0) n = 255;
    return 32ull * (2 + (n + 14) / 15);
}

static int oom(mp_err *e) {
    mp_err_set(e, "out of memory");
    return -1;
}

// ---- plan -----------------------------------------------------------------------------------------

// A folder at the root that up-cases to maxpack.sums (mp_exfat_check_names refuses only a file of that name).
static int is_sums_name(const char *s, size_t len) {
    uint16_t a[255], b[255];
    size_t na = 0, nb = 0;
    if (mp_exfat_utf16(s, len, a, &na) != 0 || mp_exfat_utf16(MP_EXFAT_SUMS, strlen(MP_EXFAT_SUMS), b, &nb) != 0 ||
        na != nb)
        return 0;
    for (size_t i = 0; i < na; i++)
        if (mp_exfat_upcase(a[i]) != mp_exfat_upcase(b[i])) return 0;
    return 1;
}

static int cmp_bad(const void *a, const void *b) {
    return strcmp(((const mp_exfat_bad *)a)->path, ((const mp_exfat_bad *)b)->path);
}

// Adds a refused folder by its path s[0..len), once.
static int add_bad(mp_exfat_bad **bad, size_t *nbad, const char *s, size_t len, const char *why) {
    for (size_t i = 0; i < *nbad; i++)
        if (strlen((*bad)[i].path) == len && !memcmp((*bad)[i].path, s, len)) return 0;
    mp_exfat_bad *v = realloc(*bad, (*nbad + 1) * sizeof *v);
    if (!v) return -1;
    *bad = v;
    char *p = malloc(len + 1);
    if (!p) return -1;
    memcpy(p, s, len);
    p[len] = 0;
    v[*nbad].path = p;
    v[*nbad].why = why;
    (*nbad)++;
    return 0;
}

// Says each refused name on stderr and all of them in e (as many as fit).
static int refuse_names(xout *x, mp_exfat_bad *bad, size_t nbad, mp_err *e) {
    if (nbad > 1) qsort(bad, nbad, sizeof *bad, cmp_bad);
    for (size_t i = 0; i < nbad; i++) fprintf(stderr, "bad name: %s: %s\n", bad[i].path, bad[i].why);
    char list[400];
    size_t at = 0, shown = 0;
    list[0] = 0;
    for (; shown < nbad; shown++) {
        size_t k = strlen(bad[shown].path);
        if (at + 2 + k >= sizeof list) break;
        at += (size_t)snprintf(list + at, sizeof list - at, "%s%s", shown ? ", " : "", bad[shown].path);
    }
    if (shown == 0) {   // the first name alone is too long for the list: show its start, cut between characters
        size_t k = sizeof list - 4;
        while (k > 0 && ((unsigned char)bad[0].path[k] & 0xC0) == 0x80) k--;
        snprintf(list, sizeof list, "%.*s...", (int)k, bad[0].path);
        shown = 1;
    }
    char more[48] = "";
    if (shown < nbad) snprintf(more, sizeof more, " and %zu more", nbad - shown);
    mp_err_set(e, "%zu name%s an exFAT image cannot hold: %s%s", nbad, nbad == 1 ? "" : "s", list, more);
    x->code = "bad_names";
    return -1;
}

// 1. The names: those of the plan's files and of every volume it may have, all at once.
static int check_names(xout *x, const mp_pack_plan *p, mp_err *e) {
    size_t n = p->nfiles + x->volumes_max;
    const char **paths = malloc((n ? n : 1) * sizeof *paths);
    if (!paths) return oom(e);
    for (size_t i = 0; i < p->nfiles; i++) paths[i] = p->files[i].path;
    for (uint32_t v = 0; v < x->volumes_max; v++) paths[p->nfiles + v] = x->vols[v].name;
    mp_exfat_bad *bad = NULL;
    size_t nbad = 0;
    int rc = mp_exfat_check_names(paths, n, &bad, &nbad, e);
    free(paths);
    if (rc != 0) return -1;
    for (size_t i = 0; i < p->nfiles; i++) {
        const char *s = p->files[i].path, *slash = strchr(s, '/');
        size_t len = slash ? (size_t)(slash - s) : 0;
        if (slash && is_sums_name(s, len) && add_bad(&bad, &nbad, s, len, "reserved") != 0) {
            mp_exfat_bad_free(bad, nbad);
            return oom(e);
        }
    }
    rc = nbad ? refuse_names(x, bad, nbad, e) : 0;
    mp_exfat_bad_free(bad, nbad);
    return rc;
}

// 2. A game: eboot.bin and sce_sys/param.json at the root.
static int check_game(xout *x, const mp_pack_plan *p, mp_err *e) {
    int eboot = 0, param = 0;
    for (size_t i = 0; i < p->nfiles; i++) {
        eboot |= ieq(p->files[i].path, "eboot.bin");
        param |= ieq(p->files[i].path, "sce_sys/param.json");
    }
    if (eboot && param) return 0;
    if (!eboot && !param)
        mp_err_set(e, "not a game: it has neither eboot.bin nor sce_sys/param.json");
    else
        mp_err_set(e, "not a game: it has no %s", eboot ? "sce_sys/param.json" : "eboot.bin");
    x->code = "not_a_game";
    return -1;
}

typedef struct {
    const char *p;
    size_t len;
} span;

static int cmp_span(const void *a, const void *b) {
    const span *x = a, *y = b;
    size_t m = x->len < y->len ? x->len : y->len;
    int c = memcmp(x->p, y->p, m);
    if (c) return c;
    return x->len < y->len ? -1 : x->len > y->len;
}

static int cmp_file(const void *a, const void *b) { return strcmp(((const xfile *)a)->path, ((const xfile *)b)->path); }

// The folder whose path is s[0..len) (they are sorted by path).
static uint32_t find_dir(const xout *x, const char *s, size_t len) {
    size_t lo = 0, hi = x->ndirs;
    span key = {s, len};
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        span d = {x->dirs[mid].path, x->dirs[mid].plen};
        int c = cmp_span(&d, &key);
        if (c == 0) return (uint32_t)mid;
        if (c < 0) lo = mid + 1;
        else hi = mid;
    }
    return 0;   // cannot happen: every folder of a path is in dirs
}

static xfile *find_file(const xout *x, const char *path) {
    size_t lo = 0, hi = x->nfiles;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        int c = strcmp(x->files[mid].path, path);
        if (c == 0) return &x->files[mid];
        if (c < 0) lo = mid + 1;
        else hi = mid;
    }
    return NULL;
}

// 3. The files, sorted, and the folders their paths make, each sized exactly.
static int build_tree(xout *x, const mp_pack_plan *p, mp_err *e) {
    x->files = calloc(p->nfiles ? p->nfiles : 1, sizeof *x->files);
    if (!x->files) return oom(e);
    size_t nspans = 1;
    for (size_t i = 0; i < p->nfiles; i++) {
        xfile *f = &x->files[i];
        if (!(f->path = mp_strdup(p->files[i].path))) return oom(e);
        x->nfiles++;
        f->role = p->files[i].role;
        f->size_max = p->files[i].size_max;
        for (const char *s = f->path; *s; s++) nspans += *s == '/';
    }
    if (x->nfiles > 1) qsort(x->files, x->nfiles, sizeof *x->files, cmp_file);
    span *sp = malloc(nspans * sizeof *sp);
    if (!sp) return oom(e);
    size_t k = 0;
    sp[k++] = (span){"", 0};
    for (size_t i = 0; i < x->nfiles; i++)
        for (const char *s = x->files[i].path; *s; s++)
            if (*s == '/') sp[k++] = (span){x->files[i].path, (size_t)(s - x->files[i].path)};
    qsort(sp, k, sizeof *sp, cmp_span);
    size_t nd = 0;
    for (size_t i = 0; i < k; i++)
        if (nd == 0 || cmp_span(&sp[nd - 1], &sp[i]) != 0) sp[nd++] = sp[i];
    x->dirs = calloc(nd, sizeof *x->dirs);
    if (!x->dirs) {
        free(sp);
        return oom(e);
    }
    for (size_t i = 0; i < nd; i++) {
        xdir *d = &x->dirs[i];
        if (!(d->path = malloc(sp[i].len + 1))) {
            free(sp);
            return oom(e);
        }
        x->ndirs++;
        memcpy(d->path, sp[i].p, sp[i].len);
        d->path[sp[i].len] = 0;
        d->plen = sp[i].len;
    }
    free(sp);
    // the root holds its label, bitmap and up-case entries, and every folder an unused slot at its end
    x->dirs[0].bytes = 3 * 32 + 32;
    for (size_t i = 1; i < x->ndirs; i++) {
        xdir *d = &x->dirs[i];
        const char *slash = strrchr(d->path, '/');
        d->parent = slash ? find_dir(x, d->path, (size_t)(slash - d->path)) : 0;
        d->name = slash ? slash + 1 : d->path;
        d->bytes += 32;
        x->dirs[d->parent].bytes += set_bytes(d->name);
    }
    for (size_t i = 0; i < x->nfiles; i++) {
        xfile *f = &x->files[i];
        const char *slash = strrchr(f->path, '/');
        f->dir = slash ? find_dir(x, f->path, (size_t)(slash - f->path)) : 0;
        f->name = slash ? slash + 1 : f->path;
        x->dirs[f->dir].bytes += set_bytes(f->name);
    }
    for (uint32_t v = 0; v < x->volumes_max; v++) x->dirs[0].bytes += set_bytes(x->vols[v].name);
    x->dirs[0].bytes += set_bytes(MP_EXFAT_SUMS);
    // only the root can pass what the name rules allowed, by the entries of maxpack.sums
    if (x->dirs[0].bytes > FOLDER_MAX) {
        mp_exfat_bad one = {(char *)"/", "folder_too_big"};
        return refuse_names(x, &one, 1, e);
    }
    for (size_t i = 0; i < x->ndirs; i++) x->dirs[i].clusters = (uint32_t)clusters_of(x->dirs[i].bytes);
    return 0;
}

static int x_plan(void *ctx, const mp_pack_plan *p, mp_err *e) {
    xout *x = ctx;
    if (x->planned) {
        mp_err_set(e, "the image is planned already");
        return -1;
    }
    x->planned = 1;
    if (p->nfiles && !p->files) {
        mp_err_set(e, "the image's plan has no files");
        return -1;
    }
    for (size_t i = 0; i < p->nfiles; i++) {
        int r = p->files[i].role;
        if (!p->files[i].path ||
            (r != MP_ROLE_LOOSE && r != MP_ROLE_ZPK_INDEX && r != MP_ROLE_IDX3 && r != MP_ROLE_RUNTIME)) {
            mp_err_set(e, "the image's plan has a file without a path or of a role it cannot hold");
            return -1;
        }
    }
    if (p->volumes_max > MP_ZPK_MAX_VOLUMES) {
        mp_err_set(e, "the image's plan has more than %u volumes", MP_ZPK_MAX_VOLUMES);
        return -1;
    }
    x->volumes_max = p->volumes_max;
    x->volume_bytes_max = p->volume_bytes_max;
    x->gen_mtime = p->gen_mtime;
    x->vols = calloc(x->volumes_max ? x->volumes_max : 1, sizeof *x->vols);
    if (!x->vols) return oom(e);
    for (uint32_t v = 0; v < x->volumes_max; v++)
        snprintf(x->vols[v].name, sizeof x->vols[v].name, "ampr_zstd-%03u.pak", v);

    if (check_names(x, p, e) != 0 || check_game(x, p, e) != 0 || build_tree(x, p, e) != 0) return -1;

    // 4. The most clusters the image can take, for the size of the bitmap and the FAT: the up-case table,
    // the folders, each file at its largest, the volumes (each may take one cluster more than their sum
    // says), maxpack.sums at its largest and the most free clusters.
    uint64_t bound = 1, path_bytes = 0;
    for (size_t i = 0; i < x->ndirs; i++) bound += x->dirs[i].clusters;
    for (size_t i = 0; i < x->nfiles; i++) {
        bound = sat_add(bound, clusters_of(x->files[i].size_max));
        path_bytes += strlen(x->files[i].path);
    }
    for (uint32_t v = 0; v < x->volumes_max; v++) path_bytes += strlen(x->vols[v].name);
    bound = sat_add(bound, sat_add(clusters_of(x->volume_bytes_max), x->volumes_max));
    x->sums_max = mp_sums_size_max(x->nfiles + x->volumes_max, path_bytes, p->noriginals, p->original_path_bytes);
    bound = sat_add(bound, sat_add(clusters_of(x->sums_max), MP_EXFAT_SPARE_MAX / CS));
    if (bound <= CLUSTERS_MAX) mp_exfat_geometry(bound, &x->g);
    if (bound > CLUSTERS_MAX || x->g.count_max > CLUSTERS_MAX) {
        mp_err_set(e, "the game is too large for an exFAT image");
        return -1;
    }
    uint32_t c = 2 + x->g.bitmap_clusters;
    x->upcase = c++;
    for (size_t i = 0; i < x->ndirs; i++) {
        x->dirs[i].first = c;
        c += x->dirs[i].clusters;
    }
    x->next = c;

    // 5. The file, up to the first cluster of the files.
    if (mp_wfile_create(x->path, &x->f, e) != 0) return -1;
    x->created = 1;
    return mp_wfile_truncate(x->f, cluster_off(x, x->next), e);
}

// ---- the files ------------------------------------------------------------------------------------

static int ready(xout *x, mp_err *e) {
    if (!x->f || x->finished) {
        mp_err_set(e, "the image is not planned");
        return -1;
    }
    if (x->cur != CUR_NONE) {
        mp_err_set(e, "a file of the image is not finished");
        return -1;
    }
    return 0;
}

static int x_begin(void *ctx, const char *rel, int role, uint64_t size, int64_t mtime, mp_err *e) {
    xout *x = ctx;
    if (ready(x, e) != 0) return -1;
    if (role == MP_ROLE_ORIGINAL) {   // only a .p5z keeps the originals that the folder replaces
        x->cur = CUR_SKIP;
        return 0;
    }
    xfile *f = find_file(x, rel);
    if (!f || f->role != role) {
        mp_err_set(e, "%s is not in the image's plan", rel);
        return -1;
    }
    if (f->written) {
        mp_err_set(e, "%s is written twice", rel);
        return -1;
    }
    if (size > f->size_max) {
        mp_err_set(e, "%s is larger than planned (%llu bytes, at most %llu)", rel, (unsigned long long)size,
                   (unsigned long long)f->size_max);
        return -1;
    }
    if (size && mp_wfile_truncate(x->f, cluster_off(x, x->next), e) != 0) return -1;
    f->first = size ? x->next : 0;
    f->size = size;
    f->mtime = mtime ? mtime : x->gen_mtime;
    mp_sha256_init(&x->sha);
    x->got = 0;
    x->cf = f;
    x->cur = CUR_FILE;
    return 0;
}

static int x_write(void *ctx, const void *p, size_t n, mp_err *e) {
    xout *x = ctx;
    if (x->cur == CUR_SKIP) return 0;
    if (x->cur != CUR_FILE) {
        mp_err_set(e, "no file of the image is open");
        return -1;
    }
    if (n > x->cf->size - x->got) {
        mp_err_set(e, "%s has more bytes than its size (%llu)", x->cf->path, (unsigned long long)x->cf->size);
        return -1;
    }
    mp_sha256_update(&x->sha, p, n);
    if (mp_wfile_write(x->f, p, n, e) != 0) return -1;
    x->got += n;
    return 0;
}

// The sha given is not used: the image's are those of the bytes that went into it.
static int x_end(void *ctx, const uint8_t sha[32], mp_err *e) {
    xout *x = ctx;
    (void)sha;
    if (x->cur == CUR_SKIP) {
        x->cur = CUR_NONE;
        return 0;
    }
    if (x->cur != CUR_FILE) {
        mp_err_set(e, "no file of the image is open");
        return -1;
    }
    xfile *f = x->cf;
    if (x->got != f->size) {
        mp_err_set(e, "%s: %llu bytes of %llu", f->path, (unsigned long long)x->got, (unsigned long long)f->size);
        return -1;
    }
    mp_sha256_final(&x->sha, f->sha);
    f->written = 1;
    x->next += (uint32_t)clusters_of(f->size);
    x->cf = NULL;
    x->cur = CUR_NONE;
    return 0;
}

static int volumes_room(xout *x, uint64_t n, mp_err *e) {
    if (n > x->volume_bytes_max - x->volume_bytes) {
        mp_err_set(e, "the volumes are larger than planned (%llu bytes at most)",
                   (unsigned long long)x->volume_bytes_max);
        return -1;
    }
    x->volume_bytes += n;
    return 0;
}

static int v_begin(void *ctx, uint32_t vol, mp_err *e) {
    xout *x = ctx;
    if (ready(x, e) != 0) return -1;
    if (vol >= x->volumes_max) {
        mp_err_set(e, "the packs have more volumes than planned (%u)", x->volumes_max);
        return -1;
    }
    if (vol != x->nvol) {
        mp_err_set(e, "volume %u comes after %u volumes", vol, x->nvol);
        return -1;
    }
    if (volumes_room(x, MP_ZPK_VOL_HEADER, e) != 0) return -1;
    xvol *v = &x->vols[vol];
    v->first = x->next;
    v->size = MP_ZPK_VOL_HEADER;
    // the header is fixed up at the end: room for it, and the SHA-256 is of what follows it
    if (mp_wfile_truncate(x->f, cluster_off(x, x->next) + MP_ZPK_VOL_HEADER, e) != 0) return -1;
    mp_sha256_init(&x->sha);
    x->cur = CUR_VOLUME;
    return 0;
}

static int v_write(void *ctx, const void *p, size_t n, mp_err *e) {
    xout *x = ctx;
    if (x->cur != CUR_VOLUME) {
        mp_err_set(e, "no volume of the image is open");
        return -1;
    }
    if (volumes_room(x, n, e) != 0) return -1;
    mp_sha256_update(&x->sha, p, n);
    if (mp_wfile_write(x->f, p, n, e) != 0) return -1;
    x->vols[x->nvol].size += n;
    return 0;
}

static int v_end(void *ctx, uint32_t vol, mp_err *e) {
    xout *x = ctx;
    if (x->cur != CUR_VOLUME || vol != x->nvol) {
        mp_err_set(e, "volume %u of the image is not open", vol);
        return -1;
    }
    xvol *v = &x->vols[vol];
    mp_sha256_final(&x->sha, v->sha);
    v->written = 1;
    x->next += (uint32_t)clusters_of(v->size);
    x->nvol++;
    x->cur = CUR_NONE;
    return 0;
}

static int v_header(void *ctx, uint32_t vol, const uint8_t hdr[64], mp_err *e) {
    xout *x = ctx;
    if (!x->f || x->finished || vol >= x->nvol) {
        mp_err_set(e, "volume %u is not in the image", vol);
        return -1;
    }
    return mp_wfile_pwrite(x->f, hdr, MP_ZPK_VOL_HEADER, cluster_off(x, x->vols[vol].first), e);
}

// ---- finish ---------------------------------------------------------------------------------------

typedef struct {
    uint8_t *fat, *bm;
    uint64_t used;
} alloc_map;

// Clusters [first, first + n) as one allocation: a FAT chain and their bits.
static void take(alloc_map *a, uint32_t first, uint64_t n) {
    for (uint64_t j = 0; j < n; j++) {
        uint32_t c = first + (uint32_t)j;
        wr32(a->fat + 4ull * c, j + 1 < n ? c + 1 : EOC);
        a->bm[(c - 2u) >> 3] |= (uint8_t)(1u << ((c - 2u) & 7));
        a->used++;
    }
}

// An entry set (File, Stream, names) at d; its bytes.
static size_t put_set(uint8_t *d, const char *name, uint16_t attr, int64_t mtime, uint32_t first, uint64_t len) {
    uint16_t u[255];
    size_t nu = 0;
    if (mp_exfat_utf16(name, strlen(name), u, &nu) != 0) nu = 0;   // checked at plan
    size_t nn = (nu + 14) / 15, bytes = 32 * (2 + nn);
    uint32_t ts;
    uint8_t ms10;
    mp_exfat_time(mtime, &ts, &ms10);
    memset(d, 0, bytes);
    d[0] = 0x85;
    d[1] = (uint8_t)(1 + nn);
    wr16(d + 4, attr);
    wr32(d + 8, ts);    // created
    wr32(d + 12, ts);   // modified
    wr32(d + 16, ts);   // accessed
    d[20] = ms10;
    d[21] = ms10;
    d[22] = d[23] = d[24] = 0x80;   // UTC
    uint8_t *s = d + 32;
    s[0] = 0xC0;
    s[1] = 0x01;   // AllocationPossible, with its FAT chain
    s[3] = (uint8_t)nu;
    wr16(s + 4, mp_exfat_name_hash(u, nu));
    wr64(s + 8, len);
    wr32(s + 20, first);
    wr64(s + 24, len);
    for (size_t k = 0; k < nn; k++) {
        uint8_t *ne = d + 64 + 32 * k;
        ne[0] = 0xC1;
        for (size_t j = 0; j < 15 && 15 * k + j < nu; j++) wr16(ne + 2 + 2 * j, u[15 * k + j]);
    }
    wr16(d + 2, mp_exfat_set_checksum(d, bytes));
    return bytes;
}

enum { REF_DIR, REF_FILE, REF_VOLUME, REF_SUMS };

typedef struct {
    uint32_t dir;
    const char *name;
    int kind;
    size_t i;
} child;

static int cmp_child(const void *a, const void *b) {
    const child *x = a, *y = b;
    if (x->dir != y->dir) return x->dir < y->dir ? -1 : 1;
    return strcmp(x->name, y->name);
}

// Every folder, its children's entry sets in strcmp order of their names; the root after its label, bitmap
// and up-case entries.
static int write_dirs(xout *x, const char *label, uint64_t bm_len, uint32_t sums_first, uint64_t sums_len,
                      mp_err *e) {
    size_t n = x->nfiles + (x->ndirs - 1) + x->nvol + 1, k = 0;
    child *v = malloc(n * sizeof *v);
    uint8_t *buf = NULL;
    int rc = -1;
    if (!v) return oom(e);
    for (size_t i = 1; i < x->ndirs; i++) v[k++] = (child){x->dirs[i].parent, x->dirs[i].name, REF_DIR, i};
    for (size_t i = 0; i < x->nfiles; i++) v[k++] = (child){x->files[i].dir, x->files[i].name, REF_FILE, i};
    for (uint32_t i = 0; i < x->nvol; i++) v[k++] = (child){0, x->vols[i].name, REF_VOLUME, i};
    v[k++] = (child){0, MP_EXFAT_SUMS, REF_SUMS, 0};
    qsort(v, k, sizeof *v, cmp_child);
    size_t at = 0;
    for (size_t d = 0; d < x->ndirs; d++) {
        const xdir *dir = &x->dirs[d];
        uint64_t cap = (uint64_t)dir->clusters * CS;
        free(buf);
        if (!(buf = calloc(1, (size_t)cap))) {
            oom(e);
            goto done;
        }
        size_t pos = 0;
        if (d == 0) {
            buf[0] = 0x83;
            size_t ll = strlen(label);
            buf[1] = (uint8_t)ll;
            for (size_t i = 0; i < ll; i++) wr16(buf + 2 + 2 * i, (uint8_t)label[i]);
            buf[32] = 0x81;
            wr32(buf + 32 + 20, 2);
            wr64(buf + 32 + 24, bm_len);
            buf[64] = 0x82;
            wr32(buf + 64 + 4, MP_EXFAT_UPCASE_SUM);
            wr32(buf + 64 + 20, x->upcase);
            wr64(buf + 64 + 24, MP_EXFAT_UPCASE_LEN);
            pos = 96;
        }
        for (; at < k && v[at].dir == d; at++) {
            const child *c = &v[at];
            if (pos + set_bytes(c->name) + 32 > cap) {   // cannot happen: plan sized it
                mp_err_set(e, "the folder %s outgrew its plan", dir->path[0] ? dir->path : "/");
                goto done;
            }
            if (c->kind == REF_DIR) {
                const xdir *s = &x->dirs[c->i];
                pos += put_set(buf + pos, c->name, DIR_ATTR, x->gen_mtime, s->first, (uint64_t)s->clusters * CS);
            } else if (c->kind == REF_FILE) {
                const xfile *f = &x->files[c->i];
                pos += put_set(buf + pos, c->name, FILE_ATTR, f->mtime, f->first, f->size);
            } else if (c->kind == REF_VOLUME) {
                const xvol *vo = &x->vols[c->i];
                pos += put_set(buf + pos, c->name, FILE_ATTR, x->gen_mtime, vo->first, vo->size);
            } else {
                pos += put_set(buf + pos, c->name, SUMS_ATTR, x->gen_mtime, sums_first, sums_len);
            }
        }
        if (mp_wfile_pwrite(x->f, buf, (size_t)cap, cluster_off(x, dir->first), e) != 0) goto done;
    }
    rc = 0;
done:
    free(buf);
    free(v);
    return rc;
}

// The boot region: the boot sector, 8 extended boot sectors, the OEM and reserved sectors, and the checksum.
static void boot_region(const xout *x, uint64_t count, uint32_t serial, uint8_t pct, uint8_t b[BOOT_REGION]) {
    memset(b, 0, BOOT_REGION);
    b[0] = 0xEB;
    b[1] = 0x76;
    b[2] = 0x90;
    memcpy(b + 3, "EXFAT   ", 8);
    wr64(b + 64, 0);                                                        // PartitionOffset
    wr64(b + 72, (uint64_t)x->g.heap_sector + count * (CS / SECTOR));     // VolumeLength
    wr32(b + 80, FAT_OFFSET);
    wr32(b + 84, x->g.fat_sectors);
    wr32(b + 88, x->g.heap_sector);
    wr32(b + 92, (uint32_t)count);
    wr32(b + 96, x->dirs[0].first);
    wr32(b + 100, serial);
    wr16(b + 104, 0x0100);   // FileSystemRevision 1.00
    wr16(b + 106, 0);        // VolumeFlags
    b[108] = 9;              // 512-byte sectors
    b[109] = 7;              // 128 sectors per cluster
    b[110] = 1;              // one FAT
    b[111] = 0x80;           // DriveSelect
    b[112] = pct;
    b[510] = 0x55;
    b[511] = 0xAA;
    for (unsigned s = 1; s <= 8; s++) {
        b[s * SECTOR + 510] = 0x55;
        b[s * SECTOR + 511] = 0xAA;
    }
    uint32_t sum = mp_exfat_boot_checksum(b, 11 * SECTOR);
    for (unsigned i = 0; i < SECTOR / 4; i++) wr32(b + 11 * SECTOR + 4 * i, sum);
}

// The label: the TITLE_ID when it is 1 to 11 ASCII characters a name can hold, else none.
static void make_label(const char *title, char out[12]) {
    size_t n = 0;
    out[0] = 0;
    for (; n < 16 && title[n]; n++) {
        unsigned char c = (unsigned char)title[n];
        if (n >= 11 || c < 0x20 || c > 0x7E || strchr("\"*/:<>?\\|", c)) return;
    }
    memcpy(out, title, n);
    out[n] = 0;
}

static int x_finish(void *ctx, const mp_pack_manifest *m, mp_err *e) {
    xout *x = ctx;
    if (ready(x, e) != 0) return -1;
    if (!m || (m->n && !m->v)) {
        mp_err_set(e, "the image has no manifest");
        return -1;
    }
    for (size_t i = 0; i < x->nfiles; i++)
        if (!x->files[i].written) {
            mp_err_set(e, "%s was planned but not written", x->files[i].path);
            return -1;
        }
    // 1. Every loose original is in the image with its bytes.
    for (size_t i = 0; i < m->n; i++) {
        const mp_manifest_entry *o = &m->v[i];
        if (o->flags & (MP_MANIFEST_PACKED | MP_MANIFEST_REPLACED)) continue;
        const xfile *f = o->path ? find_file(x, o->path) : NULL;
        if (!f || f->size != o->size || memcmp(f->sha, o->sha, 32) != 0) {
            mp_err_set(e, "the image lacks the loose file %s", o->path ? o->path : "");
            return -1;
        }
    }
    // 2. maxpack.sums, last.
    size_t ns = x->nfiles + x->nvol;
    mp_sums_stored *st = malloc((ns ? ns : 1) * sizeof *st);
    if (!st) return oom(e);
    for (size_t i = 0; i < x->nfiles; i++) {
        const xfile *f = &x->files[i];
        st[i] = (mp_sums_stored){f->path, f->size, f->mtime, {0}, MP_SUMS_FILE};
        memcpy(st[i].sha, f->sha, 32);
    }
    for (uint32_t v = 0; v < x->nvol; v++) {
        mp_sums_stored *r = &st[x->nfiles + v];
        *r = (mp_sums_stored){x->vols[v].name, x->vols[v].size, x->gen_mtime, {0}, MP_SUMS_VOLUME};
        memcpy(r->sha, x->vols[v].sha, 32);
    }
    mp_sums s;
    memset(&s, 0, sizeof s);
    s.man = *m;
    if (!x->nvol) {   // an image without packs: level 0 and an archive_id of zeros, whatever the manifest says
        s.man.level = 0;
        memset(s.man.archive_id, 0, sizeof s.man.archive_id);
    }
    s.stored = st;
    s.nstored = ns;
    char *text = NULL;
    size_t len = 0;
    int rc = mp_sums_write(&s, &text, &len, e);
    free(st);
    if (rc != 0) return -1;
    uint8_t *fat = NULL, *bm = NULL, *boot = NULL;
    rc = -1;
    if (len > x->sums_max) {
        mp_err_set(e, "maxpack.sums is larger than planned");
        goto done;
    }
    uint32_t sums_first = x->next;
    if (mp_wfile_truncate(x->f, cluster_off(x, sums_first), e) != 0 || mp_wfile_write(x->f, text, len, e) != 0)
        goto done;
    x->next += (uint32_t)clusters_of(len);

    // 3. The clusters: those taken, then the free ones (0.5 % of the data, within 64 and 512 MiB).
    uint64_t data = len;
    for (size_t i = 0; i < x->nfiles; i++) data += x->files[i].size;
    for (uint32_t v = 0; v < x->nvol; v++) data += x->vols[v].size;
    uint64_t spare = data / 200 + (data % 200 != 0);
    spare = spare < MP_EXFAT_SPARE_MIN ? MP_EXFAT_SPARE_MIN : spare > MP_EXFAT_SPARE_MAX ? MP_EXFAT_SPARE_MAX : spare;
    uint64_t count = (x->next - 2ull) + clusters_of(spare);
    if (count > x->g.count_max) {   // cannot happen: plan bounded every file
        mp_err_set(e, "the image outgrew its plan (%llu clusters, %llu planned)", (unsigned long long)count,
                   (unsigned long long)x->g.count_max);
        goto done;
    }
    uint64_t bm_len = (count + 7) / 8;
    fat = calloc((size_t)(count + 2), 4);
    bm = calloc(1, (size_t)bm_len);
    boot = malloc(BOOT_REGION);
    if (!fat || !bm || !boot) {
        oom(e);
        goto done;
    }
    alloc_map a = {fat, bm, 0};
    wr32(fat, 0xFFFFFFF8u);   // media
    wr32(fat + 4, EOC);
    take(&a, 2, clusters_of(bm_len));
    take(&a, x->upcase, 1);
    for (size_t i = 0; i < x->ndirs; i++) take(&a, x->dirs[i].first, x->dirs[i].clusters);
    for (size_t i = 0; i < x->nfiles; i++)
        if (x->files[i].size) take(&a, x->files[i].first, clusters_of(x->files[i].size));
    for (uint32_t v = 0; v < x->nvol; v++) take(&a, x->vols[v].first, clusters_of(x->vols[v].size));
    take(&a, sums_first, clusters_of(len));
    char label[12];
    make_label(m->title_id, label);
    boot_region(x, count, mp_crc32(text, len, 0), (uint8_t)(a.used * 100 / count), boot);

    // 4. Into the room plan left, then the file cut to its size.
    if (mp_wfile_pwrite(x->f, bm, (size_t)bm_len, cluster_off(x, 2), e) != 0 ||
        mp_wfile_pwrite(x->f, fat, (size_t)(count + 2) * 4, (uint64_t)FAT_OFFSET * SECTOR, e) != 0 ||
        write_dirs(x, label, bm_len, sums_first, len, e) != 0 ||
        mp_wfile_pwrite(x->f, mp_exfat_upcase_table(), MP_EXFAT_UPCASE_LEN, cluster_off(x, x->upcase), e) != 0 ||
        mp_wfile_pwrite(x->f, boot, BOOT_REGION, 0, e) != 0 ||
        mp_wfile_pwrite(x->f, boot, BOOT_REGION, BOOT_REGION, e) != 0 ||
        mp_wfile_truncate(x->f, (uint64_t)x->g.heap_sector * SECTOR + count * CS, e) != 0)
        goto done;
    mp_wfile *f = x->f;
    x->f = NULL;
    if (mp_wfile_close(f, e) != 0) goto done;
    // 5. The read-back: the image as it lies on disk is checked as verify --quick would, before it is called done.
    {
        mp_exfat_layout lay;
        mp_qv_report rep;
        mp_err ve = {{0}};
        const char *why = NULL;
        char buf[600];
        int vr = mp_exfat_check_layout(x->path, &lay, &ve);
        if (vr == 0) {
            vr = mp_exfat_verify_quick(x->path, &x->opts.verify_progress, &x->opts.verify_cancel, &rep, &ve);
            if (vr == MP_QV_CHECKED && !rep.ok && rep.nlisted) {
                snprintf(buf, sizeof buf, "%s: %s%s", rep.bad[0].path, rep.bad[0].why, rep.nbad > 1 ? " and more" : "");
                snprintf(ve.msg, sizeof ve.msg, "%s", buf);
            }
            int cancelled = vr == MP_QV_CANCELLED;
            vr = vr == MP_QV_CHECKED && rep.ok ? 0 : -1;
            mp_qv_report_free(&rep);
            if (cancelled) {   // a cancel, as any pack's: no image, and no word that it was bad
                mp_err_set(e, "cancelled");
                goto done;
            }
        }
        if (vr != 0) {
            why = ve.msg[0] ? ve.msg : "it does not match maxpack.sums";
            mp_err_set(e, "the image does not read back as it was written: %s: %s", x->path, why);
            x->code = "verify_failed";
            goto done;
        }
    }
    x->finished = 1;
    rc = 0;
done:
    free(text);
    free(fat);
    free(bm);
    free(boot);
    return rc;
}

static void x_destroy(void *ctx) {
    xout *x = ctx;
    if (!x) return;
    if (x->f) mp_wfile_close(x->f, NULL);
    if (x->created && !x->finished) mp_remove_file(x->path);   // a half-written image is no use
    for (size_t i = 0; i < x->nfiles; i++) free(x->files[i].path);
    free(x->files);
    for (size_t i = 0; i < x->ndirs; i++) free(x->dirs[i].path);
    free(x->dirs);
    free(x->vols);
    free(x->path);
    free(x);
}

const char *mp_pack_out_exfat_code(const mp_pack_out *out) {
    return out && out->destroy == x_destroy && out->ctx ? ((const xout *)out->ctx)->code : NULL;
}

int mp_pack_out_exfat(const char *path, const mp_exfat_opts *o, mp_pack_out *out, mp_err *e) {
    memset(out, 0, sizeof *out);
    if (!path || !*path || mp_path_kind(path) != 0) {
        mp_err_set(e, "the output image already exists: %s", path ? path : "");
        return -1;
    }
    xout *x = calloc(1, sizeof *x);
    if (!x || !(x->path = mp_strdup(path))) {
        free(x);
        return oom(e);
    }
    if (o) x->opts = *o;
    out->zpk.vol_begin = v_begin;
    out->zpk.vol_write = v_write;
    out->zpk.vol_end = v_end;
    out->zpk.vol_header = v_header;
    out->zpk.ctx = x;
    out->plan = x_plan;
    out->file_begin = x_begin;
    out->file_write = x_write;
    out->file_end = x_end;
    out->finish = x_finish;
    out->destroy = x_destroy;
    out->ctx = x;
    return 0;
}
