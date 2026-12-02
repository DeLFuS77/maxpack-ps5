// SPDX-License-Identifier: GPL-3.0-or-later
// UFS2 format primitives: newfs's cylinder-group sizing, where FFS places indirect blocks, the name
// rules of a .ffpkg image and recognizing one.
//
// mp_ufs2_geometry ports the arithmetic of the cylinder-group sizing in FreeBSD's sbin/newfs/mkfs.c
// (releng/14.3), and mp_ufs2_cgsize the CGSIZE() macro of sys/ufs/ffs/fs.h; both are BSD-licensed
// (see THIRD_PARTY_NOTICES).
#include "mp_ufs2_fmt.h"

#include <stdlib.h>
#include <string.h>

#include "mp_platform.h"

// ---- geometry ----------------------------------------------------------------------------------

#define CG_STRUCT_SIZE 168u  // sizeof(struct cg) of fs.h
#define CGSIZEFUDGE 8u       // mkfs.c keeps CGSIZE below bsize - CGSIZEFUDGE
#define NFPI 2u              // newfs.h: one inode per NFPI frags
#define MINCYLGRPS 4u        // fs.h: the fewest groups the growth loop leaves
#define MAXPHYS (1u << 20)   // sys/param.h on 64-bit FreeBSD 14
#define FS_MAXCONTIG 16u     // fs.h
#define AVFILESIZ 16384u     // fs.h
#define AFPDIR 64u           // fs.h
#define SBLOCKSIZE 8192u     // fs.h

uint32_t mp_ufs2_cgsize(uint32_t fpg, uint32_t ipg, uint32_t contigsumsize) {
    // fs_old_cpg is 0 for UFS2, so the old block totals and positions take no room. frag is 1, so
    // fragstoblks(fpg) is fpg.
    uint64_t s = CG_STRUCT_SIZE + (ipg + 7u) / 8u + (fpg + 7u) / 8u + sizeof(int32_t);
    if (contigsumsize > 0) s += contigsumsize * sizeof(int32_t) + (fpg + 7u) / 8u;
    return (uint32_t)s;
}

static uint64_t roundup_u64(uint64_t x, uint64_t y) { return (x + y - 1) / y * y; }
static uint64_t howmany_u64(uint64_t x, uint64_t y) { return (x + y - 1) / y; }

void mp_ufs2_geometry(uint64_t frags, mp_ufs2_geom *g) {
    const uint64_t bsize = MP_UFS2_BSIZE, frag = 1, inopb = MP_UFS2_INOPB, inopf = inopb / frag;
    const uint64_t limit = bsize - CGSIZEFUDGE;
    memset(g, 0, sizeof *g);
    uint64_t size = frags;

    g->maxcontig = MAXPHYS / (uint32_t)bsize > 1 ? MAXPHYS / (uint32_t)bsize : 1;
    g->contigsumsize = g->maxcontig > 1 ? (g->maxcontig < FS_MAXCONTIG ? g->maxcontig : FS_MAXCONTIG)
                                        : 0;
    g->sblkno = (uint32_t)roundup_u64(howmany_u64(MP_UFS2_SBLOCK + SBLOCKSIZE, bsize), frag);
    g->cblkno = g->sblkno + (uint32_t)roundup_u64(howmany_u64(SBLOCKSIZE, bsize), frag);
    g->iblkno = g->cblkno + (uint32_t)frag;

    // The smallest group that meets the density (one inode per NFPI frags), lowering the density
    // until its header fits a block.
    const uint64_t maxinum = (1ull << 32) - inopb;
    const uint64_t minfpi = 1 + size / maxinum;
    uint64_t density = (NFPI > minfpi ? NFPI : minfpi);  // in frags (density / fsize)
    uint64_t fpi, fpg, ipg;
    for (;;) {
        fpi = density > 1 ? density : 1;
        uint64_t minfpg = fpi * inopb;
        if (minfpg > size) minfpg = size;
        ipg = inopb;
        fpg = roundup_u64(g->iblkno + ipg / inopf, frag);
        if (fpg < minfpg) fpg = minfpg;
        ipg = roundup_u64(howmany_u64(fpg, fpi), inopb);
        fpg = roundup_u64(g->iblkno + ipg / inopf, frag);
        if (fpg < minfpg) fpg = minfpg;
        ipg = roundup_u64(howmany_u64(fpg, fpi), inopb);
        if (mp_ufs2_cgsize((uint32_t)fpg, (uint32_t)ipg, g->contigsumsize) < limit || density <= 1)
            break;
        density -= frag;
    }

    // Grow the group until its header fills a block or fewer than MINCYLGRPS groups would remain.
    for (; fpg < 0x7fffffffu; fpg += frag) {
        ipg = roundup_u64(howmany_u64(fpg, fpi), inopb);
        if (size / fpg < MINCYLGRPS) break;
        uint32_t cs = mp_ufs2_cgsize((uint32_t)fpg, (uint32_t)ipg, g->contigsumsize);
        if (cs < limit) continue;
        if (cs == limit) break;
        fpg -= frag;
        ipg = roundup_u64(howmany_u64(fpg, fpi), inopb);
        break;
    }

    // Shrink it until the last group holds its own metadata (or the size is whole groups).
    uint64_t ncg;
    for (;;) {
        ncg = howmany_u64(size, fpg);
        uint64_t lastminfpg = roundup_u64(g->iblkno + ipg / inopf, frag);
        if (size < lastminfpg) break;  // newfs refuses such a size
        if (size % fpg >= lastminfpg || size % fpg == 0) break;
        fpg -= frag;
        ipg = roundup_u64(howmany_u64(fpg, fpi), inopb);
    }

    g->size = size;
    g->fpg = (uint32_t)fpg;
    g->ipg = (uint32_t)ipg;
    g->ncg = (uint32_t)ncg;
    g->dblkno = g->iblkno + (uint32_t)(ipg / inopf);
    g->cgsize = (uint32_t)roundup_u64(mp_ufs2_cgsize(g->fpg, g->ipg, g->contigsumsize), bsize);
    g->maxbpg = (uint32_t)(bsize / sizeof(int64_t));  // MAXBLKPG(bsize)
    g->avgfilesize = AVFILESIZ;
    g->avgfpdir = AFPDIR;
}

// ---- indirect blocks ---------------------------------------------------------------------------

#define N1 ((uint64_t)MP_UFS2_NINDIR)
#define N2 (N1 * N1)
#define N3 (N2 * N1)

uint64_t mp_ufs2_indirect_before(uint64_t lbn) {
    if (lbn < MP_UFS2_NDADDR) return 0;
    uint64_t d = lbn - MP_UFS2_NDADDR;
    if (d == 0) return 1;
    if (d < N1) return 0;
    d -= N1;
    if (d < N2) return d == 0 ? 2 : (d % N1 == 0 ? 1 : 0);
    d -= N2;
    if (d < N3) return d == 0 ? 3 : (d % N2 == 0 ? 2 : (d % N1 == 0 ? 1 : 0));
    return 0;
}

uint64_t mp_ufs2_indirect_total(uint64_t nblocks) {
    if (nblocks <= MP_UFS2_NDADDR) return 0;
    uint64_t n = nblocks - MP_UFS2_NDADDR, t = 1;  // the single-indirect block
    if (n <= N1) return t;
    n -= N1;
    uint64_t m = n < N2 ? n : N2;
    t += 1 + howmany_u64(m, N1);  // the double-indirect block and its singles
    if (n <= N2) return t;
    n -= N2;
    m = n < N3 ? n : N3;
    t += 1 + howmany_u64(m, N2) + howmany_u64(m, N1);  // the triple, its doubles and singles
    return t;
}

// ---- the name rules ----------------------------------------------------------------------------

#define MAX_DEPTH 64u                       // MP_IMAGE_MAX_LEVELS
#define MAX_FOLDER_BYTES (256ull << 20)
#define MAX_LINKS 32767u  // LINK_MAX of the PS5's FreeBSD-11-based kernel, whose di_nlink is int16
#define SUMS_NAME "maxpack.sums"

typedef struct {
    const char *src;  // the input path this node comes from
    size_t plen;      // the node's path is src[0..plen)
    size_t nlen;      // the node's name is the last nlen bytes of that
    uint32_t parent;  // index + 1 of the parent folder, 0 for the root
    uint32_t depth;   // 1 for the root's children
    int dir;
    int dead;
} node;

static const char *node_name(const node *n) { return n->src + n->plen - n->nlen; }

typedef struct {
    mp_exfat_bad *v;
    size_t n, cap;
} badlist;

// Lists src[0..plen); src NULL lists the root as "/".
static int bad_add(badlist *b, const char *src, size_t plen, const char *why) {
    if (b->n == b->cap) {
        size_t nc = b->cap ? b->cap * 2 : 16;
        mp_exfat_bad *nv = (mp_exfat_bad *)realloc(b->v, nc * sizeof *nv);
        if (!nv) return -1;
        b->v = nv;
        b->cap = nc;
    }
    char *p = (char *)malloc(plen + 2);
    if (!p) return -1;
    if (!src) {
        memcpy(p, "/", 2);
    } else {
        memcpy(p, src, plen);
        p[plen] = 0;
    }
    b->v[b->n].path = p;
    b->v[b->n].why = why;
    b->n++;
    return 0;
}

static int cmp_paths(const void *a, const void *b) {
    return strcmp(*(const char *const *)a, *(const char *const *)b);
}

static int cmp_bad(const void *a, const void *b) {
    return strcmp(((const mp_exfat_bad *)a)->path, ((const mp_exfat_bad *)b)->path);
}

// strcmp order of two names that hold no NUL.
static int cmp_names(const char *a, size_t la, const char *b, size_t lb) {
    size_t m = la < lb ? la : lb;
    int c = memcmp(a, b, m);
    if (c) return c < 0 ? -1 : 1;
    return la == lb ? 0 : (la < lb ? -1 : 1);
}

// The order of siblings: by parent, then by name in strcmp order, folders first.
static int cmp_nodes(const void *pa, const void *pb) {
    const node *a = *(const node *const *)pa, *b = *(const node *const *)pb;
    if (a->parent != b->parent) return a->parent < b->parent ? -1 : 1;
    int c = cmp_names(node_name(a), a->nlen, node_name(b), b->nlen);
    if (c) return c;
    if (a->dir != b->dir) return a->dir ? -1 : 1;
    return 0;
}

// 0 when s[0..len) is valid UTF-8 (no overlong form, surrogate or code point above U+10FFFF).
static int utf8_ok(const char *s, size_t len) {
    for (size_t i = 0; i < len;) {
        uint32_t b = (uint8_t)s[i], cp;
        size_t l;
        if (b < 0x80) {
            i++;
            continue;
        } else if (b >= 0xC2 && b <= 0xDF) {
            cp = b & 0x1F;
            l = 2;
        } else if (b >= 0xE0 && b <= 0xEF) {
            cp = b & 0x0F;
            l = 3;
        } else if (b >= 0xF0 && b <= 0xF4) {
            cp = b & 0x07;
            l = 4;
        } else {
            return -1;
        }
        if (i + l > len) return -1;
        for (size_t j = 1; j < l; j++) {
            uint32_t c = (uint8_t)s[i + j];
            if ((c & 0xC0) != 0x80) return -1;
            cp = (cp << 6) | (c & 0x3F);
        }
        if ((l == 3 && cp < 0x800) || (l == 4 && (cp < 0x10000 || cp > 0x10FFFF)) ||
            (cp >= 0xD800 && cp <= 0xDFFF))
            return -1;
        i += l;
    }
    return 0;
}

// The first rule one path breaks in its names, its depth or its length; NULL when none.
static const char *path_rule(const char *p) {
    size_t len = strlen(p), start = 0, comps = 0;
    if (len == 0) return "empty";
    for (size_t i = 0; i <= len; i++) {
        if (i < len && p[i] != '/') continue;
        const char *s = p + start;
        size_t l = i - start;
        if (l == 0) return "empty";
        if (utf8_ok(s, l) != 0) return "not_utf8";
        if (l > 255) return "too_long";
        if ((l == 1 && s[0] == '.') || (l == 2 && s[0] == '.' && s[1] == '.'))
            return "forbidden_char";
        for (size_t j = 0; j < l; j++)
            if ((uint8_t)s[j] < 0x20 || s[j] == '\\') return "forbidden_char";
        comps++;
        start = i + 1;
    }
    if (comps - 1 > MAX_DEPTH) return "too_deep";
    if (6 + len >= 1024) return "path_too_long";
    return NULL;
}

static int is_sums_name(const char *s, size_t l) {
    if (l != sizeof SUMS_NAME - 1) return 0;
    for (size_t i = 0; i < l; i++) {
        char c = s[i];
        if (c >= 'A' && c <= 'Z') c = (char)(c - 'A' + 'a');
        if (c != SUMS_NAME[i]) return 0;
    }
    return 1;
}

// reclen of a folder entry of a name of namlen bytes.
static uint32_t reclen(size_t namlen) { return (uint32_t)((8 + namlen + 1 + 3) & ~(size_t)3); }

typedef struct {
    uint64_t chunks;
    uint32_t used;
} dirsize;

static void dir_add(dirsize *d, size_t namlen) {
    uint32_t r = reclen(namlen);
    if (d->used + r > MP_UFS2_DIRBLK) {
        d->chunks++;
        d->used = 0;
    }
    d->used += r;
}

int mp_ufs2_check_names(const char *const *paths, size_t n, mp_exfat_bad **bad, size_t *nbad,
                        mp_err *e) {
    badlist out = {0};
    const char **sorted = NULL, **good = NULL;
    node *nodes = NULL;
    node **cand = NULL;
    size_t ngood = 0, nn = 0, ncap = 0;
    int rc = -1;
    *bad = NULL;
    *nbad = 0;

    if (n) {
        sorted = (const char **)malloc(n * sizeof *sorted);
        good = (const char **)malloc(n * sizeof *good);
        if (!sorted || !good) goto oom;
        memcpy(sorted, paths, n * sizeof *sorted);
        qsort(sorted, n, sizeof *sorted, cmp_paths);
    }

    // Per path: its names, its depth and its length.
    for (size_t i = 0; i < n; i++) {
        const char *why = path_rule(sorted[i]);
        if (why) {
            if (bad_add(&out, sorted[i], strlen(sorted[i]), why)) goto oom;
        } else {
            good[ngood++] = sorted[i];
        }
    }

    // The tree of the good paths. A folder's paths are next to each other in strcmp order, so the
    // folders of the previous path that this one shares are found on a stack.
    {
        uint32_t stack[MAX_DEPTH + 1];
        size_t stack_len = 0;
        for (size_t gi = 0; gi < ngood; gi++) {
            const char *p = good[gi];
            size_t len = strlen(p);
            size_t cs[MAX_DEPTH + 2], ce[MAX_DEPTH + 2], m = 0, st = 0;
            for (size_t i = 0; i <= len; i++) {
                if (i < len && p[i] != '/') continue;
                cs[m] = st;
                ce[m] = i;
                m++;
                st = i + 1;
            }
            size_t k = 0;
            while (k < stack_len && k + 1 < m) {
                const node *sn = &nodes[stack[k] - 1];
                if (sn->nlen == ce[k] - cs[k] && memcmp(node_name(sn), p + cs[k], sn->nlen) == 0)
                    k++;
                else
                    break;
            }
            stack_len = k;
            for (size_t d = k; d < m; d++) {
                if (nn == ncap) {
                    size_t nc = ncap ? ncap * 2 : 64;
                    node *nv = (node *)realloc(nodes, nc * sizeof *nv);
                    if (!nv) goto oom;
                    nodes = nv;
                    ncap = nc;
                }
                node *nd = &nodes[nn];
                memset(nd, 0, sizeof *nd);
                nd->src = p;
                nd->plen = ce[d];
                nd->nlen = ce[d] - cs[d];
                nd->parent = d ? stack[d - 1] : 0;
                nd->depth = (uint32_t)d + 1;
                nd->dir = d + 1 < m;
                nn++;
                if (nd->dir) stack[stack_len++] = (uint32_t)nn;
            }
        }
    }

    // The rules among siblings, one level at a time so that what is under a refused folder is not
    // judged by them (a path under it that broke a per-path rule above is listed all the same). A
    // folder is listed by its own path, a file by its own.
    if (nn) {
        cand = (node **)malloc(nn * sizeof *cand);
        if (!cand) goto oom;
        int root_dead = 0;
        for (uint32_t depth = 1; depth <= MAX_DEPTH + 1 && !root_dead; depth++) {
            size_t nc = 0;
            for (size_t i = 0; i < nn; i++) {
                node *nd = &nodes[i];
                if (nd->depth != depth || nd->dead) continue;
                if (nd->parent && nodes[nd->parent - 1].dead) {
                    nd->dead = 1;
                    continue;
                }
                cand[nc++] = nd;
            }
            if (!nc) break;
            qsort(cand, nc, sizeof *cand, cmp_nodes);
            for (size_t gs = 0; gs < nc;) {
                size_t ge = gs;
                while (ge < nc && cand[ge]->parent == cand[gs]->parent) ge++;
                uint32_t parent = cand[gs]->parent;
                if (parent == 0) {
                    for (size_t i = gs; i < ge; i++) {
                        node *c = cand[i];
                        const char *nm = node_name(c);
                        if (is_sums_name(nm, c->nlen) ||
                            (c->nlen == sizeof MP_UFS2_SNAP - 1 &&
                             memcmp(nm, MP_UFS2_SNAP, c->nlen) == 0)) {
                            // A folder and a file of the same name are listed once.
                            const node *prev = i > gs ? cand[i - 1] : NULL;
                            if (!prev || prev->nlen != c->nlen ||
                                memcmp(node_name(prev), nm, c->nlen) != 0)
                                if (bad_add(&out, c->src, c->plen, "reserved")) goto oom;
                            c->dead = 1;
                        }
                    }
                }
                const node *surv = NULL;
                for (size_t i = gs; i < ge; i++) {
                    node *c = cand[i];
                    if (c->dead) continue;
                    if (surv && surv->nlen == c->nlen &&
                        memcmp(node_name(surv), node_name(c), c->nlen) == 0) {
                        // The same name twice: a file next to a folder (a folder's paths make one
                        // node, and the same file twice is one file).
                        if (surv->dir && !c->dir &&
                            bad_add(&out, c->src, c->plen, "file_and_folder"))
                            goto oom;
                        c->dead = 1;
                    } else {
                        surv = c;
                    }
                }
                // The folder's entries in 512-byte chunks: "." and "..", then the children in
                // strcmp order; the root also holds .snap (after "..") and maxpack.sums.
                dirsize ds = {1, 0};
                dir_add(&ds, 1);
                dir_add(&ds, 2);
                int sums_pending = parent == 0;
                if (parent == 0) dir_add(&ds, sizeof MP_UFS2_SNAP - 1);
                for (size_t i = gs; i < ge; i++) {
                    if (cand[i]->dead) continue;
                    if (sums_pending && cmp_names(SUMS_NAME, sizeof SUMS_NAME - 1,
                                                  node_name(cand[i]), cand[i]->nlen) < 0) {
                        dir_add(&ds, sizeof SUMS_NAME - 1);
                        sums_pending = 0;
                    }
                    dir_add(&ds, cand[i]->nlen);
                }
                if (sums_pending) dir_add(&ds, sizeof SUMS_NAME - 1);
                // Its link count: "." and its entry in its parent, and each subfolder's ".." (the
                // root's .snap too).
                uint64_t links = 2 + (parent == 0);
                for (size_t i = gs; i < ge; i++)
                    if (!cand[i]->dead && cand[i]->dir) links++;
                if (ds.chunks * MP_UFS2_DIRBLK > MAX_FOLDER_BYTES || links > MAX_LINKS) {
                    if (parent == 0) {
                        if (bad_add(&out, NULL, 0, "folder_too_big")) goto oom;
                        root_dead = 1;
                    } else {
                        node *pn = &nodes[parent - 1];
                        if (bad_add(&out, pn->src, pn->plen, "folder_too_big")) goto oom;
                        pn->dead = 1;
                    }
                }
                gs = ge;
            }
        }
    }

    if (out.n) qsort(out.v, out.n, sizeof *out.v, cmp_bad);
    *bad = out.v;
    *nbad = out.n;
    out.v = NULL;
    out.n = 0;
    rc = 0;
    goto done;

oom:
    mp_err_set(e, "out of memory");
    rc = -1;
done:
    free(nodes);
    free(cand);
    free(sorted);
    free(good);
    mp_exfat_bad_free(out.v, out.n);
    return rc;
}

// ---- recognizing an image ----------------------------------------------------------------------

int mp_ufs2_is_image(const char *path) {
    mp_file *f = NULL;
    uint8_t loc[8], mag[4];
    size_t got1 = 0, got2 = 0;
    mp_err e;
    if (mp_file_open_read(path, &f, &e) != 0) return 0;
    int ok = mp_file_pread(f, loc, sizeof loc, MP_UFS2_SBLOCK + 1000, &got1, &e) == 0 &&
             got1 == sizeof loc &&
             mp_file_pread(f, mag, sizeof mag, MP_UFS2_SBLOCK + 1372, &got2, &e) == 0 &&
             got2 == sizeof mag;
    mp_file_close(f);
    if (!ok) return 0;
    uint64_t l = 0;
    for (int i = 7; i >= 0; i--) l = (l << 8) | loc[i];
    uint32_t m = (uint32_t)mag[0] | (uint32_t)mag[1] << 8 | (uint32_t)mag[2] << 16 |
                 (uint32_t)mag[3] << 24;
    return m == MP_UFS2_MAGIC && l == MP_UFS2_SBLOCK ? 1 : 0;
}
