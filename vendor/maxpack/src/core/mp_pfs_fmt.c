// SPDX-License-Identifier: GPL-3.0-or-later
// PFS format primitives: the name rules of a PFS image MaxPack writes, the flat path table's hash,
// MkPFS's inode numbering and the metadata region of an unsigned PFS image. The layout was read
// from MkPFS (PSBrew/MkPFS, GPL-3.0; no code taken) and the images it writes; see
// docs/superpowers/specs/2026-12-02-pfs-image-design.md, section 2.
#include "mp_pfs_fmt.h"

#include <stdlib.h>
#include <string.h>

#include "mp_name_tree.h"
#include "mp_platform.h"

#define MAX_DEPTH 64u                  // MP_IMAGE_MAX_LEVELS
#define MAX_FOLDER_BYTES (256ull << 20)  // the engine's reader refuses a larger folder
#define MAX_LINKS 65535u               // nlink is a u16
#define MAX_PATH 1018u                 // a path of this many bytes or more is refused
#define SUMS_NAME "maxpack.sums"

#define BS MP_PFS_BSIZE
#define MODE_DIR 040555u
#define MODE_FILE 0100555u
#define FLAG_INTERNAL 0x20000u  // the super-root, the path table and the resolver
#define FLAG_READONLY 0x10u
#define FLAG_COMPRESSED 0x1u
#define DT_FILE 2u
#define DT_DIR 3u
#define DT_DOT 4u
#define DT_DOTDOT 5u
#define FPT_DIR 0x20000000u
#define FPT_SHARED 0x80000000u
#define RESOLVER_END 24u  // zero bytes after each group of the resolver

// ---- small helpers -----------------------------------------------------------------------------

static unsigned char lower(unsigned char c) {
    return c >= 'A' && c <= 'Z' ? (unsigned char)(c + 32) : c;
}
static unsigned char upper(unsigned char c) {
    return c >= 'a' && c <= 'z' ? (unsigned char)(c - 32) : c;
}

// mp_pfs_path_cmp of a[0..la) and b[0..lb).
static int cmp_low(const char *a, size_t la, const char *b, size_t lb) {
    size_t m = la < lb ? la : lb;
    for (size_t i = 0; i < m; i++) {
        unsigned char x = lower((unsigned char)a[i]), y = lower((unsigned char)b[i]);
        if (x != y) return x < y ? -1 : 1;
    }
    return la == lb ? 0 : (la < lb ? -1 : 1);
}

// strcmp order of two names that hold no NUL.
static int cmp_exact(const char *a, size_t la, const char *b, size_t lb) {
    size_t m = la < lb ? la : lb;
    int c = memcmp(a, b, m);
    if (c) return c < 0 ? -1 : 1;
    return la == lb ? 0 : (la < lb ? -1 : 1);
}

static uint32_t hash_n(const char *p, size_t len) {
    uint32_t h = '/';
    for (size_t i = 0; i < len; i++) h = h * 31u + upper((unsigned char)p[i]);
    return h;
}

static uint64_t blocks_of(uint64_t bytes) {
    uint64_t b = (bytes + BS - 1) / BS;
    return b ? b : 1;
}

static void wr16(uint8_t *p, uint16_t v) {
    p[0] = (uint8_t)v;
    p[1] = (uint8_t)(v >> 8);
}
static void wr32(uint8_t *p, uint32_t v) {
    for (int i = 0; i < 4; i++) p[i] = (uint8_t)(v >> (8 * i));
}
static void wr64(uint8_t *p, uint64_t v) {
    for (int i = 0; i < 8; i++) p[i] = (uint8_t)(v >> (8 * i));
}

static int oom(mp_err *e) {
    mp_err_set(e, "out of memory");
    return -1;
}

uint32_t mp_pfs_hash(const char *path) { return hash_n(path, strlen(path)); }

size_t mp_pfs_dirent_size(size_t namelen) { return (16 + namelen + 1 + 7) & ~(size_t)7; }

int mp_pfs_path_cmp(const char *a, const char *b) { return cmp_low(a, strlen(a), b, strlen(b)); }

// ---- the name rules ----------------------------------------------------------------------------

// The order of siblings: by parent, then by name ignoring ASCII case, then in strcmp order (so the
// first of names equal but for case is the one kept), folders first.
static int cmp_nodes(const void *pa, const void *pb) {
    const mp_nt_node *a = *(const mp_nt_node *const *)pa, *b = *(const mp_nt_node *const *)pb;
    if (a->parent != b->parent) return a->parent < b->parent ? -1 : 1;
    int c = cmp_low(mp_nt_name(a), a->nlen, mp_nt_name(b), b->nlen);
    if (c) return c;
    c = cmp_exact(mp_nt_name(a), a->nlen, mp_nt_name(b), b->nlen);
    if (c) return c;
    if (a->dir != b->dir) return a->dir ? -1 : 1;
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
        for (size_t j = 0; j < l; j++)
            if ((uint8_t)s[j] >= 0x80) return "not_ascii";
        if (l > MP_PFS_NAME_MAX) return "too_long";
        if ((l == 1 && s[0] == '.') || (l == 2 && s[0] == '.' && s[1] == '.'))
            return "forbidden_char";
        for (size_t j = 0; j < l; j++)
            if ((uint8_t)s[j] < 0x20 || s[j] == 0x7F || s[j] == '\\') return "forbidden_char";
        comps++;
        start = i + 1;
    }
    if (comps - 1 > MAX_DEPTH) return "too_deep";
    if (len >= MAX_PATH) return "path_too_long";
    return NULL;
}

static int is_sums_name(const char *s, size_t l) {
    return cmp_low(s, l, SUMS_NAME, sizeof SUMS_NAME - 1) == 0;
}

static int same_low(const mp_nt_node *a, const mp_nt_node *b) {
    return cmp_low(mp_nt_name(a), a->nlen, mp_nt_name(b), b->nlen) == 0;
}
static int same_exact(const mp_nt_node *a, const mp_nt_node *b) {
    return a->nlen == b->nlen && memcmp(mp_nt_name(a), mp_nt_name(b), a->nlen) == 0;
}

int mp_pfs_check_names(const char *const *paths, size_t n, mp_exfat_bad **bad, size_t *nbad,
                       mp_err *e) {
    mp_nt_bad out = {0};
    const char **sorted = NULL, **good = NULL;
    mp_nt_node *nodes = NULL;
    mp_nt_node **cand = NULL;
    size_t ngood = 0, nn = 0;
    int rc = -1;
    *bad = NULL;
    *nbad = 0;

    if (n) {
        sorted = (const char **)malloc(n * sizeof *sorted);
        good = (const char **)malloc(n * sizeof *good);
        if (!sorted || !good) goto oom;
        memcpy(sorted, paths, n * sizeof *sorted);
        mp_nt_sort_paths(sorted, n);
    }

    // Per path: its names, its depth and its length.
    for (size_t i = 0; i < n; i++) {
        const char *why = path_rule(sorted[i]);
        if (why) {
            if (mp_nt_bad_add(&out, sorted[i], strlen(sorted[i]), why)) goto oom;
        } else {
            good[ngood++] = sorted[i];
        }
    }

    // The tree of the good paths.
    if (mp_nt_build((const char *const *)good, ngood, &nodes, &nn) != 0) goto oom;

    // The rules among siblings, one level at a time so that what is under a refused folder is not
    // judged by them (a path under it that broke a per-path rule above is listed all the same). A
    // folder is listed by its own path, a file by its own; a name is listed once.
    if (nn) {
        cand = (mp_nt_node **)malloc(nn * sizeof *cand);
        if (!cand) goto oom;
        int root_dead = 0;
        for (uint32_t depth = 1; depth <= MAX_DEPTH + 1 && !root_dead; depth++) {
            size_t nc = mp_nt_level(nodes, nn, depth, cand);
            if (!nc) break;
            qsort(cand, nc, sizeof *cand, cmp_nodes);
            for (size_t gs = 0; gs < nc;) {
                size_t ge = gs;
                while (ge < nc && cand[ge]->parent == cand[gs]->parent) ge++;
                uint32_t parent = cand[gs]->parent;
                const mp_nt_node *listed = NULL;  // the last node listed in this folder
                if (parent == 0) {
                    for (size_t i = gs; i < ge; i++) {
                        mp_nt_node *c = cand[i];
                        if (!is_sums_name(mp_nt_name(c), c->nlen)) continue;
                        if (!listed || !same_exact(listed, c))
                            if (mp_nt_bad_add(&out, c->src, c->plen, "reserved")) goto oom;
                        listed = c;
                        c->dead = 1;
                    }
                }
                const mp_nt_node *surv = NULL;
                for (size_t i = gs; i < ge; i++) {
                    mp_nt_node *c = cand[i];
                    if (c->dead) continue;
                    if (surv && same_low(surv, c)) {
                        // The same name twice: a file next to a folder (a folder's paths make one
                        // node, and the same file twice is one file), or a name that differs from
                        // the one kept by ASCII case only.
                        const char *why = NULL;
                        if (!same_exact(surv, c))
                            why = "case_clash";
                        else if (surv->dir && !c->dir)
                            why = "file_and_folder";
                        if (why && (!listed || !same_exact(listed, c))) {
                            if (mp_nt_bad_add(&out, c->src, c->plen, why)) goto oom;
                            listed = c;
                        }
                        c->dead = 1;
                    } else {
                        surv = c;
                    }
                }
                // The folder's entries: "." and "..", the children, and at the root maxpack.sums.
                uint64_t bytes = 2 * mp_pfs_dirent_size(1);
                uint64_t links = 2 + (parent == 0);
                if (parent == 0) bytes += mp_pfs_dirent_size(sizeof SUMS_NAME - 1);
                for (size_t i = gs; i < ge; i++) {
                    if (cand[i]->dead) continue;
                    bytes += mp_pfs_dirent_size(cand[i]->nlen);
                    if (cand[i]->dir) links++;
                }
                if (bytes > MAX_FOLDER_BYTES || links > MAX_LINKS) {
                    if (parent == 0) {
                        if (mp_nt_bad_add(&out, NULL, 0, "folder_too_big")) goto oom;
                        root_dead = 1;
                    } else {
                        mp_nt_node *pn = &nodes[parent - 1];
                        if (mp_nt_bad_add(&out, pn->src, pn->plen, "folder_too_big")) goto oom;
                        pn->dead = 1;
                    }
                }
                gs = ge;
            }
        }
    }

    mp_nt_bad_take(&out, bad, nbad);
    rc = 0;
    goto done;

oom:
    mp_err_set(e, "out of memory");
    rc = -1;
done:
    mp_nt_free(nodes, nn);
    free(cand);
    free(sorted);
    free(good);
    mp_exfat_bad_free(out.v, out.n);
    return rc;
}

// ---- recognizing an image ----------------------------------------------------------------------

int mp_pfs_is_image(const char *path) {
    mp_file *f = NULL;
    uint8_t h[0x28];
    size_t got = 0;
    mp_err e;
    if (mp_file_open_read(path, &f, &e) != 0) return 0;
    int ok = mp_file_pread(f, h, sizeof h, 0, &got, &e) == 0 && got == sizeof h;
    mp_file_close(f);
    if (!ok) return 0;
    uint64_t version = 0, magic = 0;
    for (int i = 7; i >= 0; i--) {
        version = version << 8 | h[i];
        magic = magic << 8 | h[8 + i];
    }
    uint32_t mode = (uint32_t)(h[0x1C] | h[0x1D] << 8);
    uint32_t bs = (uint32_t)h[0x20] | (uint32_t)h[0x21] << 8 | (uint32_t)h[0x22] << 16 |
                  (uint32_t)h[0x23] << 24;
    return (version == 1 || version == 2) && magic == MP_PFS_MAGIC && !(mode & 0x5u) &&
           bs >= 4096 && bs <= (1u << 20) && (bs & (bs - 1)) == 0;
}

// ---- the tree ----------------------------------------------------------------------------------

typedef struct {
    const char *p;
    uint32_t len;     // the path is p[0..len); uroot's is empty
    uint32_t parent;  // index in dirs (uroot is 0 and its own parent)
    uint32_t nsub;    // its subfolders
    uint32_t sub, sub_last, file, file_last, next;  // children lists (index + 1, 0 none)
    uint64_t bytes, blocks, block;  // its entries, its blocks, its first block
} pdir;

typedef struct {
    const char *p;
    uint32_t len, parent, orig, next;  // parent: index in dirs; orig: index in the paths given
} pfile;

struct mp_pfs_tree {
    char *blob;  // the paths, copied
    pdir *dirs;
    pfile *files;  // in mp_pfs_path_cmp order
    uint32_t *ino_of;  // of each path given
    size_t ndirs, nfiles;
    uint32_t uroot, ninodes;  // uroot's inode
    uint64_t iblocks, sr_block, fpt_block, res_block, meta_blocks;
    uint8_t *fpt, *res;  // the path table and the resolver (NULL when none)
    size_t fpt_bytes, res_bytes;
};

typedef struct {
    const char *p;
    size_t len;
} span;

static int cmp_span(const void *a, const void *b) {
    const span *x = (const span *)a, *y = (const span *)b;
    int c = cmp_low(x->p, x->len, y->p, y->len);
    return c ? c : cmp_exact(x->p, x->len, y->p, y->len);
}

static int cmp_pfile(const void *a, const void *b) {
    const pfile *x = (const pfile *)a, *y = (const pfile *)b;
    int c = cmp_low(x->p, x->len, y->p, y->len);
    if (c) return c;
    c = cmp_exact(x->p, x->len, y->p, y->len);
    return c ? c : (x->orig < y->orig ? -1 : (x->orig > y->orig));
}

typedef struct {
    uint32_t hash, kind, idx;  // kind 0 a folder (idx in dirs), 1 a file (idx in files)
} fpt_rec;

static int cmp_fpt(const void *a, const void *b) {
    const fpt_rec *x = (const fpt_rec *)a, *y = (const fpt_rec *)b;
    if (x->hash != y->hash) return x->hash < y->hash ? -1 : 1;
    if (x->kind != y->kind) return x->kind < y->kind ? -1 : 1;
    return x->idx < y->idx ? -1 : (x->idx > y->idx);
}

// The folder of path p[0..len) among dirs[1..ndirs) (in cmp_low order); 0 (uroot) when none.
static uint32_t find_dir(const pdir *dirs, size_t ndirs, const char *p, size_t len) {
    size_t lo = 1, hi = ndirs;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        int c = cmp_low(dirs[mid].p, dirs[mid].len, p, len);
        if (c == 0) return (uint32_t)mid;
        if (c < 0)
            lo = mid + 1;
        else
            hi = mid;
    }
    return 0;
}

static size_t parent_len(const char *p, size_t len) {
    while (len && p[len - 1] != '/') len--;
    return len ? len - 1 : 0;
}

static const char *name_of(const char *p, uint32_t len, uint32_t *nlen) {
    uint32_t s = len;
    while (s && p[s - 1] != '/') s--;
    *nlen = len - s;
    return p + s;
}

static uint32_t dir_ino(const mp_pfs_tree *t, size_t d) { return t->uroot + (uint32_t)d; }
static uint32_t file_ino(const mp_pfs_tree *t, size_t f) {
    return t->uroot + (uint32_t)t->ndirs + (uint32_t)f;
}

// Writes a folder entry at p; returns its size.
static size_t put_dirent(uint8_t *p, uint32_t ino, uint32_t type, const char *pre, size_t lpre,
                         const char *name, size_t nlen) {
    size_t es = mp_pfs_dirent_size(lpre + nlen);
    wr32(p, ino);
    wr32(p + 4, type);
    wr32(p + 8, (uint32_t)(lpre + nlen));
    wr32(p + 12, (uint32_t)es);
    memcpy(p + 16, pre, lpre);
    memcpy(p + 16 + lpre, name, nlen);
    return es;
}

// The path table and, when two paths share a hash, the resolver.
static int build_fpt(mp_pfs_tree *t, mp_err *e) {
    size_t nrec = t->ndirs - 1 + t->nfiles;
    fpt_rec *r = (fpt_rec *)malloc((nrec ? nrec : 1) * sizeof *r);
    if (!r) return oom(e);
    size_t k = 0;
    for (size_t d = 1; d < t->ndirs; d++) {
        r[k].hash = hash_n(t->dirs[d].p, t->dirs[d].len);
        r[k].kind = 0;
        r[k++].idx = (uint32_t)d;
    }
    for (size_t f = 0; f < t->nfiles; f++) {
        r[k].hash = hash_n(t->files[f].p, t->files[f].len);
        r[k].kind = 1;
        r[k++].idx = (uint32_t)f;
    }
    qsort(r, nrec, sizeof *r, cmp_fpt);
    size_t distinct = 0, res = 0;
    for (size_t i = 0; i < nrec;) {
        size_t j = i;
        while (j < nrec && r[j].hash == r[i].hash) j++;
        distinct++;
        if (j - i > 1) {
            for (size_t m = i; m < j; m++) {
                size_t len = r[m].kind ? t->files[r[m].idx].len : t->dirs[r[m].idx].len;
                res += mp_pfs_dirent_size(1 + len);
            }
            res += RESOLVER_END;
        }
        i = j;
    }
    // Numbering: the resolver, when there is one, comes before uroot.
    t->uroot = res ? 3 : 2;
    t->fpt_bytes = distinct * 8;
    t->res_bytes = res;
    t->fpt = (uint8_t *)calloc(t->fpt_bytes ? t->fpt_bytes : 1, 1);
    if (res) t->res = (uint8_t *)calloc(res, 1);
    if (!t->fpt || (res && !t->res)) {
        free(r);
        return oom(e);
    }
    size_t off = 0, at = 0;
    for (size_t i = 0; i < nrec;) {
        size_t j = i;
        while (j < nrec && r[j].hash == r[i].hash) j++;
        uint32_t v;
        if (j - i == 1) {
            v = r[i].kind ? file_ino(t, r[i].idx) : (dir_ino(t, r[i].idx) | FPT_DIR);
        } else {
            v = FPT_SHARED | (uint32_t)off;
            for (size_t m = i; m < j; m++) {
                int f = r[m].kind != 0;
                const char *p = f ? t->files[r[m].idx].p : t->dirs[r[m].idx].p;
                size_t len = f ? t->files[r[m].idx].len : t->dirs[r[m].idx].len;
                off += put_dirent(t->res + off, f ? file_ino(t, r[m].idx) : dir_ino(t, r[m].idx),
                                  f ? DT_FILE : DT_DIR, "/", 1, p, len);
            }
            off += RESOLVER_END;
        }
        wr32(t->fpt + at, r[i].hash);
        wr32(t->fpt + at + 4, v);
        at += 8;
        i = j;
    }
    free(r);
    return 0;
}

int mp_pfs_tree_new(const char *const *paths, size_t n, mp_pfs_tree **out, mp_err *e) {
    *out = NULL;
    mp_pfs_tree *t = (mp_pfs_tree *)calloc(1, sizeof *t);
    span *sp = NULL;
    if (!t) return oom(e);
    if (n >= 0x7FFFFFFFu) {
        mp_err_set(e, "too many files for a PFS image");
        goto fail;
    }
    // The paths, copied.
    size_t total = 0, nprefix = 0;
    for (size_t i = 0; i < n; i++) {
        size_t len = strlen(paths[i]);
        total += len + 1;
        for (size_t j = 0; j < len; j++) nprefix += paths[i][j] == '/';
        if (len >= MAX_PATH) {
            mp_err_set(e, "%s: the path is too long for a PFS image", paths[i]);
            goto fail;
        }
    }
    t->blob = (char *)malloc(total ? total : 1);
    t->files = (pfile *)malloc((n ? n : 1) * sizeof *t->files);
    t->ino_of = (uint32_t *)malloc((n ? n : 1) * sizeof *t->ino_of);
    sp = (span *)malloc((nprefix ? nprefix : 1) * sizeof *sp);
    if (!t->blob || !t->files || !t->ino_of || !sp) goto nomem;
    {
        size_t at = 0, k = 0;
        for (size_t i = 0; i < n; i++) {
            size_t len = strlen(paths[i]);
            char *p = t->blob + at;
            memcpy(p, paths[i], len + 1);
            at += len + 1;
            t->files[i].p = p;
            t->files[i].len = (uint32_t)len;
            t->files[i].orig = (uint32_t)i;
            t->files[i].next = 0;
            for (size_t j = 0; j < len; j++)
                if (p[j] == '/') {
                    sp[k].p = p;
                    sp[k++].len = j;
                }
        }
    }
    t->nfiles = n;
    qsort(t->files, n, sizeof *t->files, cmp_pfile);
    for (size_t i = 1; i < n; i++)
        if (cmp_low(t->files[i - 1].p, t->files[i - 1].len, t->files[i].p, t->files[i].len) == 0) {
            mp_err_set(e, "%s and %s are one path in a PFS image", t->files[i - 1].p,
                       t->files[i].p);
            goto fail;
        }

    // The folders: every prefix, once.
    qsort(sp, nprefix, sizeof *sp, cmp_span);
    size_t nd = 1;
    for (size_t i = 0; i < nprefix; i++)
        if (i == 0 || cmp_low(sp[i - 1].p, sp[i - 1].len, sp[i].p, sp[i].len) != 0) nd++;
    t->dirs = (pdir *)calloc(nd, sizeof *t->dirs);
    if (!t->dirs) goto nomem;
    t->dirs[0].p = "";
    t->ndirs = 1;
    for (size_t i = 0; i < nprefix; i++) {
        if (i && cmp_low(sp[i - 1].p, sp[i - 1].len, sp[i].p, sp[i].len) == 0) {
            if (cmp_exact(sp[i - 1].p, sp[i - 1].len, sp[i].p, sp[i].len) != 0) {
                mp_err_set(e, "%.*s and %.*s are one folder in a PFS image", (int)sp[i - 1].len,
                           sp[i - 1].p, (int)sp[i].len, sp[i].p);
                goto fail;
            }
            continue;
        }
        t->dirs[t->ndirs].p = sp[i].p;
        t->dirs[t->ndirs++].len = (uint32_t)sp[i].len;
    }
    free(sp);
    sp = NULL;

    // Parents and children lists, in order.
    for (size_t d = 1; d < t->ndirs; d++) {
        pdir *x = &t->dirs[d];
        size_t pl = parent_len(x->p, x->len);
        uint32_t par = pl ? find_dir(t->dirs, t->ndirs, x->p, pl) : 0;
        pdir *pd = &t->dirs[par];
        x->parent = par;
        pd->nsub++;
        if (pd->sub_last)
            t->dirs[pd->sub_last - 1].next = (uint32_t)d + 1;
        else
            pd->sub = (uint32_t)d + 1;
        pd->sub_last = (uint32_t)d + 1;
    }
    for (size_t f = 0; f < n; f++) {
        pfile *x = &t->files[f];
        if (find_dir(t->dirs, t->ndirs, x->p, x->len)) {
            mp_err_set(e, "%s is a file and a folder", x->p);
            goto fail;
        }
        size_t pl = parent_len(x->p, x->len);
        uint32_t par = pl ? find_dir(t->dirs, t->ndirs, x->p, pl) : 0;
        pdir *pd = &t->dirs[par];
        x->parent = par;
        if (pd->file_last)
            t->files[pd->file_last - 1].next = (uint32_t)f + 1;
        else
            pd->file = (uint32_t)f + 1;
        pd->file_last = (uint32_t)f + 1;
    }

    // Each folder's entries.
    for (size_t d = 0; d < t->ndirs; d++) {
        pdir *x = &t->dirs[d];
        if (2u + (d == 0) + x->nsub > MAX_LINKS) {
            mp_err_set(e, "%s: too many subfolders for a PFS image", d ? x->p : "/");
            goto fail;
        }
        uint64_t bytes = 2 * mp_pfs_dirent_size(1);
        uint32_t nl;
        for (uint32_t s = x->sub; s; s = t->dirs[s - 1].next) {
            name_of(t->dirs[s - 1].p, t->dirs[s - 1].len, &nl);
            bytes += mp_pfs_dirent_size(nl);
        }
        for (uint32_t f = x->file; f; f = t->files[f - 1].next) {
            name_of(t->files[f - 1].p, t->files[f - 1].len, &nl);
            bytes += mp_pfs_dirent_size(nl);
        }
        x->bytes = bytes;
        x->blocks = blocks_of(bytes);
    }

    if (build_fpt(t, e) != 0) goto fail;
    if ((uint64_t)t->uroot + t->ndirs + t->nfiles > 0x7FFFFFFFu) {
        mp_err_set(e, "too many files and folders for a PFS image");
        goto fail;
    }
    t->ninodes = t->uroot + (uint32_t)t->ndirs + (uint32_t)t->nfiles;
    for (size_t f = 0; f < n; f++) t->ino_of[t->files[f].orig] = file_ino(t, f);

    // The blocks of the metadata region.
    t->iblocks = (t->ninodes + MP_PFS_IPB - 1) / MP_PFS_IPB;
    uint64_t b = 1 + t->iblocks;
    t->sr_block = b++;
    t->fpt_block = b;
    b += blocks_of(t->fpt_bytes);
    t->res_block = b;
    b += t->res ? blocks_of(t->res_bytes) : 1;
    for (size_t d = 0; d < t->ndirs; d++) {
        t->dirs[d].block = b;
        b += t->dirs[d].blocks;
    }
    t->meta_blocks = b;
    *out = t;
    return 0;

nomem:
    oom(e);
fail:
    free(sp);
    mp_pfs_tree_free(t);
    return -1;
}

uint32_t mp_pfs_tree_inodes(const mp_pfs_tree *t) { return t->ninodes; }

uint32_t mp_pfs_tree_ino(const mp_pfs_tree *t, size_t i) { return t->ino_of[i]; }

uint64_t mp_pfs_meta_blocks(const mp_pfs_tree *t) { return t->meta_blocks; }

uint64_t mp_pfs_meta_inode_block(const mp_pfs_tree *t, uint32_t ino) {
    (void)t;
    return 1 + ino / MP_PFS_IPB;
}

void mp_pfs_tree_free(mp_pfs_tree *t) {
    if (!t) return;
    free(t->blob);
    free(t->dirs);
    free(t->files);
    free(t->ino_of);
    free(t->fpt);
    free(t->res);
    free(t);
}

// ---- the metadata region -----------------------------------------------------------------------

// Writes inode ino: every time `time`, db[0] first and db[1..11] rest.
static void put_inode(uint8_t *region, uint32_t ino, uint16_t mode, uint16_t nlink, uint32_t flags,
                      uint64_t size, uint64_t size2, int64_t time, uint64_t blocks, uint64_t first,
                      uint32_t rest) {
    uint8_t *p = region + (size_t)(1 + ino / MP_PFS_IPB) * BS +
                 (size_t)(ino % MP_PFS_IPB) * MP_PFS_INODE;
    wr16(p, mode);
    wr16(p + 2, nlink);
    wr32(p + 4, flags);
    wr64(p + 0x08, size);
    wr64(p + 0x10, size2);
    for (int k = 0; k < 4; k++) wr64(p + 0x18 + 8 * k, (uint64_t)time);
    wr32(p + 0x60, (uint32_t)blocks);
    wr32(p + 0x64, (uint32_t)first);
    for (int k = 1; k < 12; k++) wr32(p + 0x64 + 4 * k, rest);
}

int mp_pfs_meta(const mp_pfs_tree *t, const mp_pfs_place *files, int64_t gen_mtime,
                uint64_t ndblock, uint8_t **region, mp_err *e) {
    *region = NULL;
    for (size_t f = 0; f < t->nfiles; f++) {
        const mp_pfs_place *pl = &files[t->files[f].orig];
        uint64_t nb = blocks_of(pl->size);
        if (pl->db0 < t->meta_blocks || pl->db0 > ndblock || nb > ndblock - pl->db0 ||
            pl->db0 + nb > 0x80000000u) {
            mp_err_set(e, "%s: its blocks %llu (%llu of them) are outside the image's data blocks",
                       t->files[f].p, (unsigned long long)pl->db0, (unsigned long long)nb);
            return -1;
        }
    }
    if (t->meta_blocks > SIZE_MAX / BS) return oom(e);
    uint8_t *r = (uint8_t *)calloc((size_t)t->meta_blocks * BS, 1);
    if (!r) return oom(e);

    // The header and the inode table's own record.
    wr64(r + 0x00, MP_PFS_VERSION);
    wr64(r + 0x08, MP_PFS_MAGIC);
    r[0x1A] = 1;
    wr16(r + 0x1C, (uint16_t)MP_PFS_MODE);
    wr32(r + 0x20, BS);
    wr64(r + 0x28, 1);
    wr64(r + 0x30, t->ninodes);
    wr64(r + 0x38, ndblock);
    wr64(r + 0x40, t->iblocks);
    wr64(r + 0x48, 0);
    wr16(r + 0x52, 1);
    wr32(r + 0x54, FLAG_READONLY);
    wr64(r + 0x58, t->iblocks * BS);
    wr64(r + 0x60, t->iblocks * BS);
    for (int k = 0; k < 4; k++) wr64(r + 0x68 + 8 * k, (uint64_t)gen_mtime);
    wr32(r + 0xB0, (uint32_t)t->iblocks);
    wr64(r + 0xD8, 1);
    wr32(r + 0x368, 1);

    // The super-root, the path table, the resolver.
    const uint32_t internal = FLAG_INTERNAL | FLAG_READONLY;
    put_inode(r, 0, MODE_DIR, 1, internal, BS, BS, gen_mtime, 1, t->sr_block, 0);
    put_inode(r, 1, MODE_FILE, 1, internal, t->fpt_bytes, t->fpt_bytes, gen_mtime,
              blocks_of(t->fpt_bytes), t->fpt_block, 0xFFFFFFFFu);
    memcpy(r + t->fpt_block * BS, t->fpt, t->fpt_bytes);
    uint8_t *sr = r + t->sr_block * BS;
    sr += put_dirent(sr, 1, DT_FILE, "", 0, "flat_path_table", 15);
    if (t->res) {
        put_inode(r, 2, MODE_FILE, 1, internal, t->res_bytes, t->res_bytes,
                  gen_mtime, blocks_of(t->res_bytes), t->res_block, 0xFFFFFFFFu);
        memcpy(r + t->res_block * BS, t->res, t->res_bytes);
        sr += put_dirent(sr, 2, DT_FILE, "", 0, "collision_resolver", 18);
    }
    put_dirent(sr, t->uroot, DT_DIR, "", 0, "uroot", 5);

    // The folders and their entries: ".", "..", the folders, the files.
    for (size_t d = 0; d < t->ndirs; d++) {
        const pdir *x = &t->dirs[d];
        put_inode(r, dir_ino(t, d), MODE_DIR, (uint16_t)(2 + (d == 0) + x->nsub), FLAG_READONLY,
                  x->blocks * BS, x->blocks * BS, gen_mtime, x->blocks, x->block, 0xFFFFFFFFu);
        uint8_t *p = r + x->block * BS;
        uint32_t nl;
        p += put_dirent(p, dir_ino(t, d), DT_DOT, "", 0, ".", 1);
        p += put_dirent(p, dir_ino(t, x->parent), DT_DOTDOT, "", 0, "..", 2);
        for (uint32_t s = x->sub; s; s = t->dirs[s - 1].next) {
            const char *nm = name_of(t->dirs[s - 1].p, t->dirs[s - 1].len, &nl);
            p += put_dirent(p, dir_ino(t, s - 1), DT_DIR, "", 0, nm, nl);
        }
        for (uint32_t f = x->file; f; f = t->files[f - 1].next) {
            const char *nm = name_of(t->files[f - 1].p, t->files[f - 1].len, &nl);
            p += put_dirent(p, file_ino(t, f - 1), DT_FILE, "", 0, nm, nl);
        }
    }

    // The files.
    for (size_t f = 0; f < t->nfiles; f++) {
        const mp_pfs_place *pl = &files[t->files[f].orig];
        uint32_t flags = FLAG_READONLY | (pl->compressed ? FLAG_COMPRESSED : 0);
        put_inode(r, file_ino(t, f), MODE_FILE, 1, flags, pl->size, pl->size2, pl->mtime,
                  blocks_of(pl->size), pl->db0, 0xFFFFFFFFu);
    }
    *region = r;
    return 0;
}
