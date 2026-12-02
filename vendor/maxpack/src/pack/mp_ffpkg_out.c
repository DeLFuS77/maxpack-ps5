// SPDX-License-Identifier: GPL-3.0-or-later
// The .ffpkg image output (docs/ffpkg-image.md): a UFS2 file system with 64 KiB blocks and fragments (frag 1),
// as newfs -O 2 -b 65536 -f 65536 -m 0 lays it out, written in one pass. plan takes the geometry from a bound
// on what the image can take (mp_ffpkg_bound), gives every inode its number, sizes every folder and places
// the summary area and the folders in cylinder group 0; the file is created and cut to the first frag of the
// files. Each file then streams forward from the next free frag, hashed on the way (a volume from byte 64):
// the indirect blocks are reserved right before the logical blocks FFS's sequential allocation puts them
// before, and every group's superblock copy, header and inodes are jumped over by cutting the file longer,
// never by writing zeros. finish adds maxpack.sums last, then writes the indirect blocks, the folders, every
// initialized block of inodes, every cylinder group with its superblock copy, the summary and the superblock
// into the room left, cuts the file to its size and reads it back.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_ffpkg.h"
#include "mp_hash.h"
#include "mp_maximg.h"
#include "mp_platform.h"
#include "mp_sums.h"
#include "mp_ufs2_fmt.h"

#define BS ((uint64_t)MP_UFS2_BSIZE)
#define N1 ((uint64_t)MP_UFS2_NINDIR)
#define NDADDR MP_UFS2_NDADDR
#define DIRBLK MP_UFS2_DIRBLK
#define SBSIZE 8192u              // the superblock's bytes (fs_sbsize)
#define SBLKNO 2u                 // a group's superblock copy, header and inodes: frags 2 ... dblkno - 1
#define CBLKNO 3u
#define IBLKNO 4u
#define CG_SIZEOF 168u            // sizeof(struct cg)
#define CSUM 16u                  // sizeof(struct csum)
#define SPARE_BLOCKS (MP_FFPKG_SPARE_MAX / BS)
#define SECTORS (BS / 512)        // di_blocks counts 512-byte sectors
#define FRAGS_MAX (1ull << 40)    // 64 PiB: more than any game
#define ROOTINO 2u
#define SNAPINO 3u
#define OPERATOR_GID 5u           // .snap's group, as newfs makes it
#define CG_MAGIC 0x090255u
#define DT_DIR 4
#define DT_REG 8
#define IFDIR 0040000u
#define IFREG 0100000u

enum { CUR_NONE, CUR_FILE, CUR_SKIP, CUR_VOLUME };

// Where a file's blocks are: logical blocks [lbn, lbn + n) at frags [frag, frag + n), and its indirect blocks
// in the order they were reserved.
typedef struct {
    uint64_t lbn, frag, n;
} run;

typedef struct {
    run *r;
    size_t nr, capr;
    uint64_t *ind;
    size_t ni, capi;
    uint64_t nblocks;
    uint64_t ib[3];     // set when its indirect blocks are written
} fmap;

typedef struct {
    char *path;
    const char *name;   // its last component, inside path
    int role;
    uint64_t size_max;
    uint32_t dir;       // its folder in dirs
    uint32_t ino;
    int written;
    uint64_t size;
    int64_t mtime;
    uint8_t sha[32];
    fmap m;
} ffile;

typedef struct {
    char *path;         // "" for the root
    size_t plen;
    const char *name;
    uint32_t parent, ino, depth, nsub;
    uint64_t blocks;    // planned
    uint64_t size;      // its entries' bytes, in 512-byte chunks (at finish)
    fmap m;
} fdir;

typedef struct {
    char name[24];
    uint32_t ino;
    int written;
    uint64_t size;      // with its header
    uint8_t sha[32];    // of bytes [64, end)
    fmap m;
} fvol;

typedef struct {
    char *path;
    mp_ffpkg_opts opts;   // for the read-back
    const char *code;
    mp_wfile *f;
    int planned, created, finished;
    ffile *files;   // sorted by path
    size_t nfiles;
    fdir *dirs;     // sorted by path, so the root is first
    size_t ndirs;
    fvol *vols;
    uint32_t volumes_max, nvol;
    uint64_t volume_bytes_max, volume_bytes;
    uint64_t sums_max;
    uint32_t sums_ino;   // the highest inode
    int64_t gen_mtime;
    mp_ufs2_geom g;
    uint64_t ncg_max, cs_blocks;
    fmap snap, sums;
    uint64_t next;       // the next frag to look at
    int cur;             // CUR_*
    ffile *cf;           // CUR_FILE: the file being written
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

static uint64_t howmany(uint64_t x, uint64_t y) { return x / y + (x % y != 0); }
static uint64_t sat_add(uint64_t a, uint64_t b) { return a > UINT64_MAX - b ? UINT64_MAX : a + b; }

static int oom(mp_err *e) {
    mp_err_set(e, "out of memory");
    return -1;
}

// ---- block maps ---------------------------------------------------------------------------------------------

static int fmap_block(fmap *m, uint64_t lbn, uint64_t frag) {
    if (m->nr) {
        run *l = &m->r[m->nr - 1];
        if (l->lbn + l->n == lbn && l->frag + l->n == frag) {
            l->n++;
            m->nblocks = lbn + 1;
            return 0;
        }
    }
    if (m->nr == m->capr) {
        size_t cap = m->capr ? m->capr * 2 : 4;
        run *v = realloc(m->r, cap * sizeof *v);
        if (!v) return -1;
        m->r = v;
        m->capr = cap;
    }
    m->r[m->nr++] = (run){lbn, frag, 1};
    m->nblocks = lbn + 1;
    return 0;
}

static int fmap_ind(fmap *m, uint64_t frag) {
    if (m->ni == m->capi) {
        size_t cap = m->capi ? m->capi * 2 : 4;
        uint64_t *v = realloc(m->ind, cap * sizeof *v);
        if (!v) return -1;
        m->ind = v;
        m->capi = cap;
    }
    m->ind[m->ni++] = frag;
    return 0;
}

static void fmap_free(fmap *m) {
    free(m->r);
    free(m->ind);
    memset(m, 0, sizeof *m);
}

// The frag of logical block lbn (< nblocks).
static uint64_t frag_of(const fmap *m, uint64_t lbn) {
    size_t lo = 0, hi = m->nr;
    while (hi - lo > 1) {
        size_t mid = lo + (hi - lo) / 2;
        if (m->r[mid].lbn <= lbn) lo = mid;
        else hi = mid;
    }
    return m->r[lo].frag + (lbn - m->r[lo].lbn);
}

// Keeps the first nblocks blocks of m and their indirect blocks.
static void fmap_trim(fmap *m, uint64_t nblocks) {
    size_t k = 0;
    while (k < m->nr && m->r[k].lbn < nblocks) {
        if (m->r[k].lbn + m->r[k].n > nblocks) m->r[k].n = nblocks - m->r[k].lbn;
        k++;
    }
    m->nr = k;
    m->ni = (size_t)mp_ufs2_indirect_total(nblocks);
    m->nblocks = nblocks;
}

// ---- allocation ---------------------------------------------------------------------------------------------

// The next free frag, past any group's superblock copy, header and inodes.
static uint64_t next_frag(xout *x) {
    uint64_t r = x->next % x->g.fpg;
    if (r >= SBLKNO && r < x->g.dblkno) x->next += x->g.dblkno - r;
    return x->next++;
}

// Logical block lbn of m at the next free frag, after the indirect blocks FFS puts right before it.
static int alloc_block(xout *x, fmap *m, uint64_t lbn, uint64_t *frag, mp_err *e) {
    for (uint64_t k = mp_ufs2_indirect_before(lbn); k > 0; k--)
        if (fmap_ind(m, next_frag(x)) != 0) return oom(e);
    *frag = next_frag(x);
    return fmap_block(m, lbn, *frag) == 0 ? 0 : oom(e);
}

// n bytes of a file at its offset pos (p NULL: room left for them, the file cut longer), into the blocks of m
// as they come.
static int stream(xout *x, fmap *m, uint64_t pos, const uint8_t *p, size_t n, mp_err *e) {
    while (n) {
        uint64_t lbn = pos / BS, off = pos % BS, frag = 0;
        if (off == 0) {
            if (alloc_block(x, m, lbn, &frag, e) != 0) return -1;
        } else {
            frag = frag_of(m, lbn);
        }
        uint64_t at = frag * BS + off, size = mp_wfile_size(x->f);
        size_t k = n < BS - off ? n : (size_t)(BS - off);
        if (size > at) {   // cannot happen: every file goes forward
            mp_err_set(e, "the image's files overlap");
            return -1;
        }
        if (size < at && mp_wfile_truncate(x->f, at, e) != 0) return -1;
        if (p) {
            if (mp_wfile_write(x->f, p, k, e) != 0) return -1;
            p += k;
        } else if (mp_wfile_truncate(x->f, at + k, e) != 0) {
            return -1;
        }
        pos += k;
        n -= k;
    }
    return 0;
}

// ---- plan ---------------------------------------------------------------------------------------------------

// Says each refused name on stderr and all of them in e (as many as fit).
static int refuse_names(xout *x, mp_exfat_bad *bad, size_t nbad, mp_err *e) {
    x->code = "bad_names";
    return mp_maximg_refuse_names(bad, nbad, "a UFS2", e);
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
    int rc = mp_ufs2_check_names(paths, n, &bad, &nbad, e);
    free(paths);
    if (rc != 0) return -1;
    rc = nbad ? refuse_names(x, bad, nbad, e) : 0;
    mp_exfat_bad_free(bad, nbad);
    return rc;
}

// 2. A game: eboot.bin and sce_sys/param.json at the root (UFS2 names are case-sensitive).
static int check_game(xout *x, const mp_pack_plan *p, mp_err *e) {
    int eboot = 0, param = 0;
    for (size_t i = 0; i < p->nfiles; i++) {
        eboot |= !strcmp(p->files[i].path, "eboot.bin");
        param |= !strcmp(p->files[i].path, "sce_sys/param.json");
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

static int cmp_file(const void *a, const void *b) { return strcmp(((const ffile *)a)->path, ((const ffile *)b)->path); }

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

static ffile *find_file(const xout *x, const char *path) {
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

// The basics of the plan: the volumes and their names.
static int take_plan(xout *x, const mp_pack_plan *p, mp_err *e) {
    if (mp_maximg_plan_ok(p, e) != 0) return -1;
    x->volumes_max = p->volumes_max;
    x->volume_bytes_max = p->volume_bytes_max;
    x->gen_mtime = p->gen_mtime;
    x->vols = calloc(x->volumes_max ? x->volumes_max : 1, sizeof *x->vols);
    if (!x->vols) return oom(e);
    for (uint32_t v = 0; v < x->volumes_max; v++)
        snprintf(x->vols[v].name, sizeof x->vols[v].name, "ampr_zstd-%03u.pak", v);
    return 0;
}

// ---- folders ------------------------------------------------------------------------------------------------

enum { K_SNAP, K_DIR, K_FILE, K_VOL, K_SUMS };

typedef struct {
    uint32_t dir;
    int kind;
    const char *name;
    uint32_t ino;
} child;

static int cmp_child(const void *a, const void *b) {
    const child *x = a, *y = b;
    if (x->dir != y->dir) return x->dir < y->dir ? -1 : 1;
    if ((x->kind == K_SNAP) != (y->kind == K_SNAP)) return x->kind == K_SNAP ? -1 : 1;   // .snap first
    return strcmp(x->name, y->name);
}

// The children of every folder, sorted by folder and then as they are listed: .snap first in the root, then
// strcmp order of the name. all_vols: every volume the plan allows, else those written. *n gets their count.
static child *children(const xout *x, int all_vols, size_t *n) {
    uint32_t nv = all_vols ? x->volumes_max : x->nvol;
    size_t k = 0, cap = 1 + (x->ndirs - 1) + x->nfiles + nv + 1;
    child *v = malloc(cap * sizeof *v);
    if (!v) return NULL;
    v[k++] = (child){0, K_SNAP, MP_UFS2_SNAP, SNAPINO};
    for (size_t i = 1; i < x->ndirs; i++) v[k++] = (child){x->dirs[i].parent, K_DIR, x->dirs[i].name, x->dirs[i].ino};
    for (size_t i = 0; i < x->nfiles; i++) v[k++] = (child){x->files[i].dir, K_FILE, x->files[i].name, x->files[i].ino};
    for (uint32_t i = 0; i < nv; i++) v[k++] = (child){0, K_VOL, x->vols[i].name, x->vols[i].ino};
    v[k++] = (child){0, K_SUMS, "maxpack.sums", x->sums_ino};
    qsort(v, k, sizeof *v, cmp_child);
    *n = k;
    return v;
}


typedef struct {
    uint8_t *buf;       // NULL: only counted
    uint64_t chunk;     // the chunk being filled
    uint32_t used;      // its bytes
    uint8_t *last;      // its last entry (when buf is set)
    uint32_t last_rec;
} dirfill;

static uint32_t reclen_of(size_t namlen) { return (uint32_t)((8 + namlen + 1 + 3) & ~(size_t)3); }

// One entry; one that does not fit in what is left of its chunk starts the next, the last entry before it
// running to the chunk's end.
static void put_entry(dirfill *d, uint32_t ino, int type, const char *name) {
    size_t len = strlen(name);
    uint32_t r = reclen_of(len);
    if (d->used + r > DIRBLK) {
        if (d->last) wr16(d->last + 4, (uint16_t)(d->last_rec + DIRBLK - d->used));
        d->chunk++;
        d->used = 0;
        d->last = NULL;
    }
    if (d->buf) {
        uint8_t *q = d->buf + d->chunk * DIRBLK + d->used;
        wr32(q, ino);
        wr16(q + 4, (uint16_t)r);
        q[6] = (uint8_t)type;
        q[7] = (uint8_t)len;
        memcpy(q + 8, name, len);
        d->last = q;
        d->last_rec = r;
    }
    d->used += r;
}

// The entries of folder d, "." and ".." and then its children c[0..n), into buf (NULL: only counted): its
// chunks.
static uint64_t lay_dir(const xout *x, uint32_t d, const child *c, size_t n, uint8_t *buf) {
    dirfill f = {buf, 0, 0, NULL, 0};
    put_entry(&f, x->dirs[d].ino, DT_DIR, ".");
    put_entry(&f, x->dirs[x->dirs[d].parent].ino, DT_DIR, "..");   // the root's parent is itself
    for (size_t i = 0; i < n; i++)
        put_entry(&f, c[i].ino, c[i].kind == K_SNAP || c[i].kind == K_DIR ? DT_DIR : DT_REG, c[i].name);
    if (f.last) wr16(f.last + 4, (uint16_t)(f.last_rec + DIRBLK - f.used));
    return f.chunk + 1;
}

// The bytes of every folder's entries (all_vols: with every volume the plan allows).
static int size_dirs(xout *x, int all_vols, mp_err *e) {
    size_t n = 0, at = 0;
    child *c = children(x, all_vols, &n);
    if (!c) return oom(e);
    for (size_t d = 0; d < x->ndirs; d++) {
        size_t from = at;
        while (at < n && c[at].dir == d) at++;
        x->dirs[d].size = lay_dir(x, (uint32_t)d, c + from, at - from, NULL) * DIRBLK;
    }
    free(c);
    return 0;
}

// 3. The files, sorted, the folders their paths make, the inode numbers, and each folder sized exactly.
static int build_tree(xout *x, const mp_pack_plan *p, mp_err *e) {
    x->files = calloc(p->nfiles ? p->nfiles : 1, sizeof *x->files);
    if (!x->files) return oom(e);
    size_t nspans = 1;
    uint64_t path_bytes = 0;
    for (size_t i = 0; i < p->nfiles; i++) {
        ffile *f = &x->files[i];
        if (!(f->path = mp_strdup(p->files[i].path))) return oom(e);
        x->nfiles++;
        f->role = p->files[i].role;
        f->size_max = p->files[i].size_max;
        path_bytes += strlen(f->path);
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
        fdir *d = &x->dirs[i];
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
    // the root is inode 2 and .snap 3; then the folders, the files and the volumes, each in path order, and
    // maxpack.sums
    uint32_t ino = SNAPINO + 1;
    x->dirs[0].ino = ROOTINO;
    x->dirs[0].nsub = 1;   // .snap
    for (size_t i = 1; i < x->ndirs; i++) {
        fdir *d = &x->dirs[i];
        const char *slash = strrchr(d->path, '/');
        d->parent = slash ? find_dir(x, d->path, (size_t)(slash - d->path)) : 0;
        d->name = slash ? slash + 1 : d->path;
        d->depth = x->dirs[d->parent].depth + 1;
        d->ino = ino++;
        x->dirs[d->parent].nsub++;
    }
    for (size_t i = 0; i < x->nfiles; i++) {
        ffile *f = &x->files[i];
        const char *slash = strrchr(f->path, '/');
        f->dir = slash ? find_dir(x, f->path, (size_t)(slash - f->path)) : 0;
        f->name = slash ? slash + 1 : f->path;
        f->ino = ino++;
    }
    for (uint32_t v = 0; v < x->volumes_max; v++) {
        x->vols[v].ino = ino++;
        path_bytes += strlen(x->vols[v].name);
    }
    x->sums_ino = ino;
    x->sums_max = mp_sums_size_max(x->nfiles + x->volumes_max, path_bytes, p->noriginals, p->original_path_bytes);
    if (size_dirs(x, 1, e) != 0) return -1;
    for (size_t i = 0; i < x->ndirs; i++) x->dirs[i].blocks = howmany(x->dirs[i].size, BS);
    return 0;
}

// 4. The bound (mp_ffpkg_bound) of a tree built.
static int bound_of(const xout *x, uint64_t *u, mp_err *e) {
    uint64_t d = 2 + SPARE_BLOCKS + 1;   // frags 0-1, the most free blocks and .snap's block
    for (size_t i = 0; i < x->ndirs; i++)
        d = sat_add(d, x->dirs[i].blocks + mp_ufs2_indirect_total(x->dirs[i].blocks));
    for (size_t i = 0; i < x->nfiles; i++) {
        uint64_t b = howmany(x->files[i].size_max, BS);
        d = sat_add(d, b > FRAGS_MAX ? b : b + mp_ufs2_indirect_total(b));
    }
    // the volumes (each may end a block later than their sum says) and the indirect blocks of each one
    uint64_t vb = howmany(x->volume_bytes_max, BS);
    d = sat_add(d, vb > FRAGS_MAX ? vb : vb + (uint64_t)x->volumes_max * (1 + mp_ufs2_indirect_total(vb)));
    uint64_t sb = howmany(x->sums_max, BS);
    d = sat_add(d, sb + mp_ufs2_indirect_total(sb));
    uint64_t at = d;
    for (;;) {
        if (at > FRAGS_MAX) {
            mp_err_set(e, "the game is too large for a UFS2 image");
            return -1;
        }
        mp_ufs2_geom g;
        mp_ufs2_geometry(at, &g);
        uint64_t ncg = howmany(x->sums_ino + 1ull, g.ipg);
        if (ncg < g.ncg) ncg = g.ncg;
        uint64_t t = d + howmany(ncg * CSUM, BS) + (uint64_t)g.ncg * g.dblkno;
        if (t <= at) break;
        at = t;
    }
    *u = at;
    return 0;
}

static void x_free(xout *x) {
    if (!x) return;
    for (size_t i = 0; i < x->nfiles; i++) {
        free(x->files[i].path);
        fmap_free(&x->files[i].m);
    }
    free(x->files);
    for (size_t i = 0; i < x->ndirs; i++) {
        free(x->dirs[i].path);
        fmap_free(&x->dirs[i].m);
    }
    free(x->dirs);
    for (uint32_t v = 0; v < x->volumes_max && x->vols; v++) fmap_free(&x->vols[v].m);
    free(x->vols);
    fmap_free(&x->snap);
    fmap_free(&x->sums);
    free(x->path);
    free(x);
}

int mp_ffpkg_bound(const mp_pack_plan *p, uint64_t *frags, mp_err *e) {
    *frags = 0;
    xout *x = calloc(1, sizeof *x);
    if (!x) return oom(e);
    int rc = take_plan(x, p, e) == 0 && build_tree(x, p, e) == 0 && bound_of(x, frags, e) == 0 ? 0 : -1;
    x_free(x);
    return rc;
}

static int x_plan(void *ctx, const mp_pack_plan *p, mp_err *e) {
    xout *x = ctx;
    if (x->planned) {
        mp_err_set(e, "the image is planned already");
        return -1;
    }
    x->planned = 1;
    if (take_plan(x, p, e) != 0 || check_names(x, p, e) != 0 || check_game(x, p, e) != 0 ||
        build_tree(x, p, e) != 0)
        return -1;
    uint64_t u = 0;
    if (bound_of(x, &u, e) != 0) return -1;
    mp_ufs2_geometry(u, &x->g);
    x->ncg_max = howmany(x->sums_ino + 1ull, x->g.ipg);
    if (x->ncg_max < x->g.ncg) x->ncg_max = x->g.ncg;
    x->cs_blocks = howmany(x->ncg_max * CSUM, BS);
    if (x->g.dblkno + x->cs_blocks >= x->g.fpg) {   // cannot happen: a block holds 4096 groups' summaries
        mp_err_set(e, "the game is too large for a UFS2 image");
        return -1;
    }
    // 5. In cylinder group 0, after the summary area: the root, .snap and the other folders.
    x->next = x->g.dblkno + x->cs_blocks;
    uint64_t frag = 0;
    for (size_t i = 0; i < x->ndirs; i++) {
        for (uint64_t b = 0; b < x->dirs[i].blocks; b++)
            if (alloc_block(x, &x->dirs[i].m, b, &frag, e) != 0) return -1;
        if (i == 0 && alloc_block(x, &x->snap, 0, &frag, e) != 0) return -1;
    }
    // 6. The file, up to the first frag of the files.
    if (mp_wfile_create(x->path, &x->f, e) != 0) return -1;
    x->created = 1;
    return mp_wfile_truncate(x->f, x->next * BS, e);
}

// ---- the files ----------------------------------------------------------------------------------------------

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
    ffile *f = find_file(x, rel);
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
    if (stream(x, &x->cf->m, x->got, p, n, e) != 0) return -1;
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
    ffile *f = x->cf;
    if (x->got != f->size) {
        mp_err_set(e, "%s: %llu bytes of %llu", f->path, (unsigned long long)x->got, (unsigned long long)f->size);
        return -1;
    }
    mp_sha256_final(&x->sha, f->sha);
    f->written = 1;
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
    fvol *v = &x->vols[vol];
    v->size = MP_ZPK_VOL_HEADER;
    // the header is fixed up at the end: room for it, and the SHA-256 is of what follows it
    if (stream(x, &v->m, 0, NULL, MP_ZPK_VOL_HEADER, e) != 0) return -1;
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
    fvol *v = &x->vols[x->nvol];
    mp_sha256_update(&x->sha, p, n);
    if (stream(x, &v->m, v->size, p, n, e) != 0) return -1;
    v->size += n;
    return 0;
}

static int v_end(void *ctx, uint32_t vol, mp_err *e) {
    xout *x = ctx;
    if (x->cur != CUR_VOLUME || vol != x->nvol) {
        mp_err_set(e, "volume %u of the image is not open", vol);
        return -1;
    }
    fvol *v = &x->vols[vol];
    mp_sha256_final(&x->sha, v->sha);
    v->written = 1;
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
    return mp_wfile_pwrite(x->f, hdr, MP_ZPK_VOL_HEADER, x->vols[vol].m.r[0].frag * BS, e);
}

// ---- finish -------------------------------------------------------------------------------------------------

static void mark(uint8_t *used, uint64_t from, uint64_t n) {
    for (uint64_t i = from; i < from + n; i++) used[i >> 3] |= (uint8_t)(1u << (i & 7));
}

static void mark_map(uint8_t *used, const fmap *m) {
    for (size_t i = 0; i < m->nr; i++) mark(used, m->r[i].frag, m->r[i].n);
    for (size_t i = 0; i < m->ni; i++) mark(used, m->ind[i], 1);
}

// The indirect blocks of m, each pointing at the blocks it covers (blk: a block's room); m->ib gets the
// inode's three pointers.
static int write_ptrs(xout *x, fmap *m, uint8_t *blk, mp_err *e) {
    memset(m->ib, 0, sizeof m->ib);
    if (m->nblocks <= NDADDR) return 0;
    uint64_t ns = howmany(m->nblocks - NDADDR, N1), nd = 0, triple = 0;
    uint64_t *singles = malloc((size_t)ns * sizeof *singles);
    uint64_t *doubles = malloc((size_t)(ns / N1 + 2) * sizeof *doubles);
    int rc = -1;
    if (!singles || !doubles) {
        oom(e);
        goto done;
    }
    // they were reserved in this order: before each run of N1 blocks from block 12 on, the triple, a double
    // and a single, as many of them as mp_ufs2_indirect_before says
    size_t i = 0;
    uint64_t k = 0;
    for (; k < ns; k++) {
        uint64_t c = mp_ufs2_indirect_before(NDADDR + k * N1);
        if (c == 0 || i + c > m->ni) break;
        if (c == 3) triple = m->ind[i++];
        if (c >= 2) doubles[nd++] = m->ind[i++];
        singles[k] = m->ind[i++];
    }
    if (k != ns || i != m->ni) {   // cannot happen: they were reserved so
        mp_err_set(e, "the indirect blocks of a file do not match its size");
        goto done;
    }
    for (k = 0; k < ns; k++) {
        memset(blk, 0, BS);
        for (uint64_t j = 0; j < N1 && NDADDR + k * N1 + j < m->nblocks; j++)
            wr64(blk + 8 * j, frag_of(m, NDADDR + k * N1 + j));
        if (mp_wfile_pwrite(x->f, blk, BS, singles[k] * BS, e) != 0) goto done;
    }
    for (k = 0; k < nd; k++) {   // double k points at singles 1 + k x N1 on
        memset(blk, 0, BS);
        for (uint64_t j = 0; j < N1 && 1 + k * N1 + j < ns; j++) wr64(blk + 8 * j, singles[1 + k * N1 + j]);
        if (mp_wfile_pwrite(x->f, blk, BS, doubles[k] * BS, e) != 0) goto done;
    }
    if (triple) {   // the triple points at the doubles after the first
        memset(blk, 0, BS);
        for (uint64_t j = 0; j < N1 && 1 + j < nd; j++) wr64(blk + 8 * j, doubles[1 + j]);
        if (mp_wfile_pwrite(x->f, blk, BS, triple * BS, e) != 0) goto done;
    }
    m->ib[0] = singles[0];
    m->ib[1] = nd ? doubles[0] : 0;
    m->ib[2] = triple;
    rc = 0;
done:
    free(singles);
    free(doubles);
    return rc;
}

// Every folder's entries into its blocks (c: the children, sorted), and .snap's.
static int write_dirs(xout *x, const child *c, size_t n, uint8_t *blk, mp_err *e) {
    size_t at = 0;
    uint8_t *buf = NULL;
    int rc = -1;
    for (size_t d = 0; d < x->ndirs; d++) {
        const fdir *dir = &x->dirs[d];
        size_t from = at;
        while (at < n && c[at].dir == d) at++;
        free(buf);
        if (!(buf = calloc(1, (size_t)(dir->m.nblocks * BS)))) {
            oom(e);
            goto done;
        }
        lay_dir(x, (uint32_t)d, c + from, at - from, buf);
        for (uint64_t b = 0; b < dir->m.nblocks; b++)
            if (mp_wfile_pwrite(x->f, buf + b * BS, BS, frag_of(&dir->m, b) * BS, e) != 0) goto done;
    }
    {   // .snap: "." and ".." in one chunk
        dirfill f = {blk, 0, 0, NULL, 0};
        memset(blk, 0, BS);
        put_entry(&f, SNAPINO, DT_DIR, ".");
        put_entry(&f, ROOTINO, DT_DIR, "..");
        wr16(f.last + 4, (uint16_t)(f.last_rec + DIRBLK - f.used));
        if (mp_wfile_pwrite(x->f, blk, BS, x->snap.r[0].frag * BS, e) != 0) goto done;
    }
    rc = 0;
done:
    free(buf);
    return rc;
}

// An inode: mode, links, group, size, blocks and times, and its block pointers from m.
static void put_inode(uint8_t *d, uint16_t mode, uint16_t nlink, uint32_t gid, uint64_t size, const fmap *m,
                      int64_t t, uint32_t depth) {
    wr16(d, mode);
    wr16(d + 2, nlink);
    wr32(d + 8, gid);
    wr64(d + 16, size);
    wr64(d + 24, (m->nblocks + m->ni) * SECTORS);
    for (int k = 0; k < 4; k++) wr64(d + 32 + 8 * k, (uint64_t)t);   // atime, mtime, ctime, birthtime
    for (uint64_t k = 0; k < NDADDR && k < m->nblocks; k++) wr64(d + 112 + 8 * k, frag_of(m, k));
    for (int k = 0; k < 3; k++) wr64(d + 208 + 8 * k, m->ib[k]);
    wr32(d + 240, depth);   // di_dirdepth of a folder
}

// What inode ino is, filled into d: a folder, .snap, a file, a volume or maxpack.sums. 1 when it is in use.
static int fill_inode(const xout *x, uint32_t ino, uint64_t sums_len, uint8_t *d) {
    if (ino == SNAPINO) {
        put_inode(d, (uint16_t)(IFDIR | 0775), 2, OPERATOR_GID, DIRBLK, &x->snap, x->gen_mtime, 1);
        return 1;
    }
    if (ino == ROOTINO || (ino > SNAPINO && ino - SNAPINO < x->ndirs)) {
        const fdir *dir = &x->dirs[ino == ROOTINO ? 0 : ino - SNAPINO];
        put_inode(d, (uint16_t)(IFDIR | 0755), (uint16_t)(2 + dir->nsub), 0, dir->size, &dir->m, x->gen_mtime,
                  dir->depth);
        return 1;
    }
    if (ino <= SNAPINO || ino > x->sums_ino) return 0;
    uint64_t k = (uint64_t)ino - SNAPINO - x->ndirs;
    if (k < x->nfiles) {
        const ffile *f = &x->files[k];
        put_inode(d, (uint16_t)(IFREG | 0755), 1, 0, f->size, &f->m, f->mtime, 0);
        return 1;
    }
    k -= x->nfiles;
    if (k < x->nvol) {
        const fvol *v = &x->vols[k];
        put_inode(d, (uint16_t)(IFREG | 0755), 1, 0, v->size, &v->m, x->gen_mtime, 0);
        return 1;
    }
    if (ino == x->sums_ino) {
        put_inode(d, (uint16_t)(IFREG | 0755), 1, 0, sums_len, &x->sums, x->gen_mtime, 0);
        return 1;
    }
    return 0;   // a volume the packs did not need
}

// The volume name: the TITLE_ID when it is 1 to 31 bytes of [A-Za-z0-9_.-], else none.
static void make_volname(const char *title, char out[32]) {
    size_t n = 0;
    memset(out, 0, 32);
    for (; title[n]; n++) {
        char c = title[n];
        if (n >= 31 || !((c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '_' ||
                         c == '.' || c == '-'))
            return;
    }
    memcpy(out, title, n);
}

typedef struct {
    uint64_t size;      // F, in frags
    uint32_t ncg, cssize, id[2];
    uint64_t csfrags;
    int64_t tot[4];     // cs_ndir, cs_nbfree, cs_nifree, cs_nffree
    char volname[32];
} fsinfo;

// The superblock as newfs fills it, with these values (fs_sblockactualloc: the primary's place).
static void make_sb(const xout *x, const fsinfo *s, uint8_t *sb) {
    const mp_ufs2_geom *g = &x->g;
    memset(sb, 0, SBSIZE);
    wr32(sb + 8, SBLKNO);
    wr32(sb + 12, CBLKNO);
    wr32(sb + 16, IBLKNO);
    wr32(sb + 20, g->dblkno);
    wr32(sb + 32, (uint32_t)x->gen_mtime);   // fs_old_time
    wr32(sb + 44, s->ncg);
    wr32(sb + 48, (uint32_t)BS);             // fs_bsize
    wr32(sb + 52, (uint32_t)BS);             // fs_fsize
    wr32(sb + 56, 1);                        // fs_frag
    wr32(sb + 72, 0xFFFF0000u);              // fs_bmask: ~(bsize - 1)
    wr32(sb + 76, 0xFFFF0000u);              // fs_fmask
    wr32(sb + 80, 16);                       // fs_bshift
    wr32(sb + 84, 16);                       // fs_fshift
    wr32(sb + 88, g->maxcontig);
    wr32(sb + 92, g->maxbpg);
    wr32(sb + 100, 7);                       // fs_fsbtodb: 512-byte sectors
    wr32(sb + 104, SBSIZE);
    wr32(sb + 116, (uint32_t)N1);            // fs_nindir
    wr32(sb + 120, MP_UFS2_INOPB);
    wr32(sb + 128, 1);                       // fs_optim: FS_OPTSPACE
    wr32(sb + 144, s->id[0]);
    wr32(sb + 148, s->id[1]);
    wr32(sb + 156, s->cssize);
    wr32(sb + 160, g->cgsize);
    wr32(sb + 184, g->ipg);
    wr32(sb + 188, g->fpg);
    sb[209] = 1;                             // fs_clean
    sb[211] = 0x80;                          // fs_old_flags: FS_FLAGS_UPDATED
    memcpy(sb + 680, s->volname, 32);
    wr32(sb + 860, (uint32_t)BS);            // fs_maxbsize
    wr64(sb + 872, s->size);                 // fs_providersize
    wr64(sb + 992, MP_UFS2_SBLOCK);          // fs_sblockactualloc
    wr64(sb + 1000, MP_UFS2_SBLOCK);         // fs_sblockloc
    for (int k = 0; k < 4; k++) wr64(sb + 1008 + 8 * k, (uint64_t)s->tot[k]);   // fs_cstotal
    wr64(sb + 1072, (uint64_t)x->gen_mtime); // fs_time
    wr64(sb + 1080, s->size);
    wr64(sb + 1088, s->size - SBLKNO - (uint64_t)s->ncg * (g->dblkno - SBLKNO) - s->csfrags);   // fs_dsize
    wr64(sb + 1096, g->dblkno);              // fs_csaddr
    wr32(sb + 1196, g->avgfilesize);
    wr32(sb + 1200, g->avgfpdir);
    wr32(sb + 1316, g->contigsumsize);
    wr32(sb + 1320, (NDADDR + 3) * 8);       // fs_maxsymlinklen
    uint64_t maxfile = BS * NDADDR - 1, pb = BS;
    for (int i = 0; i < 3; i++) {
        pb *= N1;
        maxfile += pb;
    }
    wr64(sb + 1328, maxfile);
    wr64(sb + 1336, BS - 1);                 // fs_qbmask
    wr64(sb + 1344, BS - 1);                 // fs_qfmask
    wr32(sb + 1372, MP_UFS2_MAGIC);
}

// Every group's inodes (each initialized block, with di_gen), its header and its counts, and the summary; then
// every superblock copy and the superblock.
static int write_groups(xout *x, fsinfo *s, const uint8_t *used, uint64_t sums_len, mp_err *e) {
    const mp_ufs2_geom *g = &x->g;
    uint32_t ipg = g->ipg, fpg = g->fpg, csz = g->contigsumsize;
    uint32_t freeoff = CG_SIZEOF + (ipg + 7) / 8, nextfree = freeoff + (fpg + 7) / 8;
    uint32_t sumoff = (nextfree + 3) / 4 * 4 - 4, clusteroff = sumoff + (csz + 1) * 4;
    uint32_t endoff = clusteroff + (fpg + 7) / 8, minited = ipg < 512 ? ipg : 512;
    uint8_t *cg = malloc(g->cgsize), *ib = malloc((size_t)ipg * 256), *sb = malloc(SBSIZE);
    uint8_t *cs = calloc(1, s->cssize);
    int rc = -1;
    if (!cg || !ib || !sb || !cs) {
        oom(e);
        goto done;
    }
    memset(s->tot, 0, sizeof s->tot);
    for (uint32_t c = 0; c < s->ncg; c++) {
        uint64_t base = (uint64_t)c * fpg, ndblk = s->size - base < fpg ? s->size - base : fpg;
        uint32_t first = c * ipg, top = 0, nused = 0, ndir = 0;
        memset(cg, 0, g->cgsize);
        memset(ib, 0, (size_t)ipg * 256);
        if (c == 0) {   // inodes 0 and 1 are never given
            cg[CG_SIZEOF] |= 0x03;
            nused = 2;
            top = 1;
        }
        for (uint32_t i = c == 0 ? ROOTINO : 0; i < ipg && (uint64_t)first + i <= x->sums_ino; i++) {
            uint8_t *d = ib + (size_t)i * 256;
            if (!fill_inode(x, first + i, sums_len, d)) continue;
            cg[CG_SIZEOF + i / 8] |= (uint8_t)(1u << (i & 7));
            nused++;
            top = i;
            ndir += ((uint32_t)d[0] | (uint32_t)d[1] << 8) >> 12 == IFDIR >> 12;
        }
        uint32_t inited = (top + 1 + 255) / 256 * 256;
        if (inited < minited) inited = minited;
        for (uint32_t i = 0; i < inited; i++) {
            uint8_t le[4];
            wr32(le, first + i);
            wr32(ib + (size_t)i * 256 + 80, mp_crc32(le, 4, s->id[0]));   // di_gen
        }
        if (mp_wfile_pwrite(x->f, ib, (size_t)inited * 256, (base + IBLKNO) * BS, e) != 0) goto done;
        // the free blocks, in the block map and the cluster map, and the runs of them
        uint32_t nbfree = 0, run = 0;
        uint32_t sums[17] = {0};
        for (uint64_t d = 0; d <= ndblk; d++) {
            uint64_t fr = base + d;
            if (d == ndblk || (used[fr >> 3] & (1u << (fr & 7)))) {
                if (run) sums[run > csz ? csz : run]++;
                run = 0;
                continue;
            }
            cg[freeoff + d / 8] |= (uint8_t)(1u << (d & 7));
            cg[clusteroff + d / 8] |= (uint8_t)(1u << (d & 7));
            nbfree++;
            run++;
        }
        for (uint32_t k = 1; k <= csz; k++) wr32(cg + sumoff + 4 * k, sums[k]);
        wr32(cg + 4, CG_MAGIC);
        wr32(cg + 12, c);                    // cg_cgx
        wr32(cg + 20, (uint32_t)ndblk);
        wr32(cg + 24, ndir);                 // cg_cs
        wr32(cg + 28, nbfree);
        wr32(cg + 32, ipg - nused);
        wr32(cg + 92, CG_SIZEOF);            // cg_iusedoff
        wr32(cg + 96, freeoff);
        wr32(cg + 100, endoff);              // cg_nextfreeoff
        wr32(cg + 104, sumoff);
        wr32(cg + 108, clusteroff);
        wr32(cg + 112, (uint32_t)ndblk);     // cg_nclusterblks
        wr32(cg + 116, ipg);                 // cg_niblk
        wr32(cg + 120, inited);              // cg_initediblk
        wr64(cg + 136, (uint64_t)x->gen_mtime);
        memcpy(cs + (size_t)CSUM * c, cg + 24, CSUM);
        s->tot[0] += ndir;
        s->tot[1] += nbfree;
        s->tot[2] += ipg - nused;
        if (mp_wfile_pwrite(x->f, cg, g->cgsize, (base + CBLKNO) * BS, e) != 0) goto done;
    }
    make_sb(x, s, sb);
    for (uint32_t c = 0; c < s->ncg; c++) {
        uint64_t at = ((uint64_t)c * fpg + SBLKNO) * BS;
        wr64(sb + 992, at);
        if (mp_wfile_pwrite(x->f, sb, SBSIZE, at, e) != 0) goto done;
    }
    wr64(sb + 992, MP_UFS2_SBLOCK);
    if (mp_wfile_pwrite(x->f, cs, s->cssize, (uint64_t)g->dblkno * BS, e) != 0 ||
        mp_wfile_pwrite(x->f, sb, SBSIZE, MP_UFS2_SBLOCK, e) != 0)
        goto done;
    rc = 0;
done:
    free(cg);
    free(ib);
    free(sb);
    free(cs);
    return rc;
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
        const ffile *f = o->path ? find_file(x, o->path) : NULL;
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
        const ffile *f = &x->files[i];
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
    uint8_t *used = NULL, *blk = NULL;
    child *ch = NULL;
    rc = -1;
    if (len > x->sums_max) {
        mp_err_set(e, "maxpack.sums is larger than planned");
        goto done;
    }
    if (stream(x, &x->sums, 0, (const uint8_t *)text, len, e) != 0) goto done;

    // 3. The size: the free blocks after maxpack.sums (0.5 % of the data, within 64 and 512 MiB), whole groups
    // more if the inodes need them, and a last group that holds more than its metadata.
    fsinfo fi;
    memset(&fi, 0, sizeof fi);
    const mp_ufs2_geom *g = &x->g;
    uint64_t data = len;
    for (size_t i = 0; i < x->nfiles; i++) data += x->files[i].size;
    for (uint32_t v = 0; v < x->nvol; v++) data += x->vols[v].size;
    uint64_t spare = data / 200 + (data % 200 != 0);
    spare = spare < MP_FFPKG_SPARE_MIN ? MP_FFPKG_SPARE_MIN : spare > MP_FFPKG_SPARE_MAX ? MP_FFPKG_SPARE_MAX : spare;
    uint64_t size = x->next + howmany(spare, BS), need = howmany(x->sums_ino + 1ull, g->ipg);
    if (howmany(size, g->fpg) < need) size += (need - howmany(size, g->fpg)) * g->fpg;
    uint64_t r = size % g->fpg;
    if (r >= 1 && r <= g->dblkno) size += g->dblkno + 1 - r;
    fi.size = size;
    fi.ncg = (uint32_t)howmany(size, g->fpg);
    if (fi.ncg > x->ncg_max) {   // cannot happen but by a summary block more: plan bounded every file
        mp_err_set(e, "the image outgrew its plan (%u cylinder groups, %llu planned)", fi.ncg,
                   (unsigned long long)x->ncg_max);
        goto done;
    }
    fi.csfrags = howmany((uint64_t)fi.ncg * CSUM, BS);
    fi.cssize = (uint32_t)(fi.csfrags * BS);
    fi.id[0] = mp_crc32(text, len, 0);
    fi.id[1] = mp_crc32(text, len, fi.id[0]);
    make_volname(m->title_id, fi.volname);

    // 4. The folders with what was written, each within the blocks plan gave it.
    if (size_dirs(x, 0, e) != 0) goto done;
    for (size_t i = 0; i < x->ndirs; i++) {
        uint64_t b = howmany(x->dirs[i].size, BS);
        if (b > x->dirs[i].blocks) {   // cannot happen: plan sized it for every volume
            mp_err_set(e, "the folder %s outgrew its plan", x->dirs[i].path[0] ? x->dirs[i].path : "/");
            goto done;
        }
        fmap_trim(&x->dirs[i].m, b);
    }

    // 5. What is used: every group's metadata, the summary, and every block of the folders and files.
    used = calloc(1, (size_t)((size + 7) / 8));
    blk = malloc(BS);
    size_t nch = 0;
    ch = children(x, 0, &nch);
    if (!used || !blk || !ch) {
        oom(e);
        goto done;
    }
    mark(used, 0, g->dblkno + fi.csfrags);
    for (uint64_t c = 1; c < fi.ncg; c++) mark(used, c * g->fpg + SBLKNO, g->dblkno - SBLKNO);
    mark_map(used, &x->snap);
    for (size_t i = 0; i < x->ndirs; i++) mark_map(used, &x->dirs[i].m);
    for (size_t i = 0; i < x->nfiles; i++) mark_map(used, &x->files[i].m);
    for (uint32_t v = 0; v < x->nvol; v++) mark_map(used, &x->vols[v].m);
    mark_map(used, &x->sums);

    // 6. Into the room plan and the files left, then the file cut to its size.
    int ok = write_ptrs(x, &x->snap, blk, e) == 0 && write_ptrs(x, &x->sums, blk, e) == 0;
    for (size_t i = 0; ok && i < x->ndirs; i++) ok = write_ptrs(x, &x->dirs[i].m, blk, e) == 0;
    for (size_t i = 0; ok && i < x->nfiles; i++) ok = write_ptrs(x, &x->files[i].m, blk, e) == 0;
    for (uint32_t v = 0; ok && v < x->nvol; v++) ok = write_ptrs(x, &x->vols[v].m, blk, e) == 0;
    if (!ok || write_dirs(x, ch, nch, blk, e) != 0 || write_groups(x, &fi, used, len, e) != 0 ||
        mp_wfile_truncate(x->f, size * BS, e) != 0)
        goto done;
    mp_wfile *f = x->f;
    x->f = NULL;
    if (mp_wfile_close(f, e) != 0) goto done;
    // 7. The read-back: the image as it lies on disk is checked as verify --quick would, before it is called done.
    {
        mp_ffpkg_layout lay;
        mp_qv_report rep;
        mp_err ve = {{0}};
        char buf[600];
        int vr = mp_ffpkg_check_layout(x->path, &lay, &ve);
        if (vr == 0) {
            vr = mp_ffpkg_verify_quick(x->path, &x->opts.verify_progress, &x->opts.verify_cancel, &rep, &ve);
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
            mp_err_set(e, "the image does not read back as it was written: %s: %s", x->path,
                       ve.msg[0] ? ve.msg : "it does not match maxpack.sums");
            x->code = "verify_failed";
            goto done;
        }
    }
    x->finished = 1;
    rc = 0;
done:
    free(text);
    free(used);
    free(blk);
    free(ch);
    return rc;
}

static void x_destroy(void *ctx) {
    xout *x = ctx;
    if (!x) return;
    if (x->f) mp_wfile_close(x->f, NULL);
    if (x->created && !x->finished) mp_remove_file(x->path);   // a half-written image is no use
    x_free(x);
}

const char *mp_pack_out_ffpkg_code(const mp_pack_out *out) {
    return out && out->destroy == x_destroy && out->ctx ? ((const xout *)out->ctx)->code : NULL;
}

int mp_pack_out_ffpkg(const char *path, const mp_ffpkg_opts *o, mp_pack_out *out, mp_err *e) {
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
