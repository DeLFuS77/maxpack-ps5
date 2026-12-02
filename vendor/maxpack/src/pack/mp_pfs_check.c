// SPDX-License-Identifier: GPL-3.0-or-later
// The name rule and the layout check of a MaxPack .ffpfs image (docs/pfs-image.md), on any image: the header's
// fields, then the tree is walked from the super-root, its files' places taken from their inodes, and the whole
// metadata region MaxPack would write for that tree and those places (mp_pfs_meta) compared with the image's,
// section by section. The layout is MkPFS's (PSBrew/MkPFS, GPL-3.0; no code taken). Built by MaxPack for the
// console too: no global state and no OS call outside mp_platform.h.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_ffpfs.h"
#include "mp_maximg.h"
#include "mp_pfs_fmt.h"
#include "mp_pfsc_enc.h"
#include "mp_platform.h"
#include "mp_source_impl.h"

#define BS ((uint64_t)MP_PFS_BSIZE)
#define IPB MP_PFS_IPB
#define INODE MP_PFS_INODE
#define SUMS "maxpack.sums"

// the header, by byte offset
#define H_VERSION 0x00
#define H_MAGIC 0x08
#define H_SEED 0x10
#define H_MODE 0x1C
#define H_BSIZE 0x20
#define H_NBLOCK 0x28
#define H_NINODES 0x30
#define H_NDBLOCK 0x38
#define H_IBLOCKS 0x40
#define H_SUPERROOT 0x48
#define H_ITAB_TIME 0x68   // the inode table's own record: its first time is gen_mtime

// an inode, by byte offset
#define DI_MODE 0x00
#define DI_FLAGS 0x04
#define DI_SIZE 0x08
#define DI_MTIME 0x20
#define DI_BLOCKS 0x60
#define DI_DB 0x64
#define IF_MASK 0170000u
#define IF_DIR 0040000u
#define IF_FILE 0100000u

#define DT_FILE 2
#define DT_DIR 3
#define DT_DOT 4
#define DT_DOTDOT 5
#define FPT_SHARED 0x80000000u

static uint16_t rd16(const uint8_t *p) { return (uint16_t)(p[0] | p[1] << 8); }
static uint32_t rd32(const uint8_t *p) {
    return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}
static uint64_t rd64(const uint8_t *p) { return (uint64_t)rd32(p) | (uint64_t)rd32(p + 4) << 32; }

int mp_ffpfs_image_name_ok(const char *path) { return mp_maximg_name_ok(path, ".ffpfs", MP_FFPFS_STEM_MAX); }
int mp_ffpfsc_image_name_ok(const char *path) { return mp_maximg_name_ok(path, ".ffpfsc", MP_FFPFS_STEM_MAX); }

static uint64_t blocks_of(uint64_t bytes) {
    uint64_t b = (bytes + BS - 1) / BS;
    return b ? b : 1;
}

// A file or a folder found by the walk.
typedef struct {
    char *path;     // without a leading '/'; "" for uroot
    uint32_t ino;
} found;

typedef struct {
    mp_image *img;
    const char *name;
    const char *part;   // what every message starts with: "", "outer: ", "pfsc: " or "inner: "
    uint64_t ninodes, iblocks, ndblock;
    uint8_t *itab;     // the inode table
    uint8_t *seen;     // one bit per inode
    found *files, *dirs;
    size_t nfiles, capf, ndirs, capd;
    uint64_t entries, dir_bytes;
    mp_err *e;
} chk;

// Sets e to "<image>: invalid PFS layout (<part><what>)". -1.
static int bad(chk *c, const char *what) {
    mp_err_set(c->e, "%s: invalid PFS layout (%s%s)", c->name, c->part, what);
    return -1;
}

static int oom(chk *c) {
    mp_err_set(c->e, "out of memory");
    return -1;
}

static const uint8_t *inode(const chk *c, uint64_t ino) {
    return c->itab + (ino / IPB) * BS + (ino % IPB) * INODE;
}

static int push(found **v, size_t *n, size_t *cap, char *path, uint32_t ino) {
    if (*n == *cap) {
        size_t k = *cap ? *cap * 2 : 64;
        found *g = realloc(*v, k * sizeof *g);
        if (!g) return -1;
        *v = g;
        *cap = k;
    }
    (*v)[*n].path = path;
    (*v)[(*n)++].ino = ino;
    return 0;
}

// ---- the header ---------------------------------------------------------------------------------------------

static int check_header(chk *c, const uint8_t *h) {
    char w[160];
    static const uint8_t ro[4] = {0, 0, 1, 0};
    uint64_t ninodes = rd64(h + H_NINODES), iblocks = rd64(h + H_IBLOCKS), ndblock = rd64(h + H_NDBLOCK);
    const char *what = NULL;
    if (rd64(h + H_VERSION) != MP_PFS_VERSION)
        what = "header: version";
    else if (rd64(h + H_MAGIC) != MP_PFS_MAGIC)
        what = "header: magic";
    else if (rd64(h + H_SEED) != 0)
        what = "header: seed";
    else if (memcmp(h + 0x18, ro, 4) != 0)
        what = "header: read-only byte";
    else if (rd16(h + H_MODE) != MP_PFS_MODE)
        what = "header: mode";
    else if (rd32(h + H_BSIZE) != BS)
        what = "header: block size";
    else if (rd64(h + H_NBLOCK) != 1)
        what = "header: nblock";
    else if (ninodes < 3 || ninodes > MP_IMAGE_MAX_ENTRIES + 64)
        what = "header: inode count";
    else if (iblocks != (ninodes + IPB - 1) / IPB)
        what = "header: inode-table blocks";
    else if (rd64(h + H_SUPERROOT) != 0)
        what = "header: super-root";
    if (what) return bad(c, what);
    if (ndblock > 0x80000000u || ndblock <= 1 + iblocks || ndblock * BS != c->img->size) {
        snprintf(w, sizeof w, "header: ndblock %llu for a file of %llu bytes", (unsigned long long)ndblock,
                 (unsigned long long)c->img->size);
        return bad(c, w);
    }
    c->ninodes = ninodes;
    c->iblocks = iblocks;
    c->ndblock = ndblock;
    return 0;
}

// ---- the walk -----------------------------------------------------------------------------------------------

// The bytes of folder ino (malloc'd, *len): its inode must be a folder whose blocks are whole and in the image.
static int read_dir(chk *c, uint32_t ino, uint8_t **out, uint64_t *len) {
    char w[96];
    const uint8_t *di = inode(c, ino);
    uint64_t size = rd64(di + DI_SIZE), db0 = (uint64_t)(int64_t)(int32_t)rd32(di + DI_DB);
    *out = NULL;
    if ((rd16(di + DI_MODE) & IF_MASK) != IF_DIR) {
        snprintf(w, sizeof w, "inode %u: mode", ino);
        return bad(c, w);
    }
    if (size == 0 || size % BS || size > (256ull << 20) || db0 <= c->iblocks || db0 >= c->ndblock ||
        size / BS > c->ndblock - db0) {
        snprintf(w, sizeof w, "inode %u: size or blocks", ino);
        return bad(c, w);
    }
    c->dir_bytes += size;
    if (c->dir_bytes > c->img->size) return bad(c, "the folders take more room than the image has");
    uint8_t *d = malloc((size_t)size);
    size_t got = 0;
    if (!d) return oom(c);
    if (mp_image_pread(c->img, d, (size_t)size, db0 * BS, &got, c->e) != 0 || got != size) {
        free(d);
        snprintf(w, sizeof w, "inode %u: blocks", ino);
        return bad(c, w);
    }
    *out = d;
    *len = size;
    return 0;
}

typedef struct {
    uint32_t ino;
    int32_t type;
    const uint8_t *name;
    size_t len;
} dent;

// The next entry of a folder's bytes, back to back up to the first empty one: 0, 1 at the end, -1 when damaged.
static int next_entry(const uint8_t *d, uint64_t len, uint64_t *pos, dent *de) {
    if (*pos + 16 > len) return 1;
    const uint8_t *p = d + *pos;
    uint32_t ino = rd32(p), namelen = rd32(p + 8), size = rd32(p + 12);
    int32_t type = (int32_t)rd32(p + 4);
    if (!ino && !type && !namelen && !size) return 1;
    if (size < 17 || size % 8 || namelen < 1 || namelen > size - 17 || size > len - *pos) return -1;
    de->ino = ino;
    de->type = type;
    de->name = p + 16;
    de->len = namelen;
    *pos += size;
    return 0;
}

static int is_seen(chk *c, uint32_t ino) {
    int was = (c->seen[ino >> 3] >> (ino & 7)) & 1;
    c->seen[ino >> 3] |= (uint8_t)(1u << (ino & 7));
    return was;
}

static int walk(chk *c, uint32_t dino, const char *prefix, unsigned depth);

// One entry of the folder prefix: a folder (walked) or a file (taken).
static int child(chk *c, const dent *de, const char *prefix, unsigned depth) {
    char w[1200];
    for (size_t i = 0; i < de->len; i++)
        if (de->name[i] < 0x20 || de->name[i] > 0x7E || de->name[i] == '/') {
            snprintf(w, sizeof w, "folder /%s: a name it cannot hold", prefix);
            return bad(c, w);
        }
    if (++c->entries > MP_IMAGE_MAX_ENTRIES) return bad(c, "too many files and folders");
    size_t pl = strlen(prefix);
    char *path = malloc(pl + 1 + de->len + 1);
    if (!path) return oom(c);
    if (pl) {
        memcpy(path, prefix, pl);
        path[pl++] = '/';
    }
    memcpy(path + pl, de->name, de->len);
    path[pl + de->len] = 0;
    if (de->ino >= c->ninodes || is_seen(c, de->ino)) {
        snprintf(w, sizeof w, "folder /%s: the inode of %s", prefix, path);
        free(path);
        return bad(c, w);
    }
    unsigned fmt = rd16(inode(c, de->ino) + DI_MODE) & IF_MASK;
    if ((de->type == DT_DIR && fmt != IF_DIR) || (de->type == DT_FILE && fmt != IF_FILE) ||
        (de->type != DT_DIR && de->type != DT_FILE)) {
        free(path);
        snprintf(w, sizeof w, "inode %u: mode", de->ino);
        return bad(c, w);
    }
    if (de->type == DT_FILE) {
        if (push(&c->files, &c->nfiles, &c->capf, path, de->ino) != 0) {
            free(path);
            return oom(c);
        }
        return 0;
    }
    if (push(&c->dirs, &c->ndirs, &c->capd, path, de->ino) != 0) {
        free(path);
        return oom(c);
    }
    return walk(c, de->ino, path, depth + 1);
}

static int walk(chk *c, uint32_t dino, const char *prefix, unsigned depth) {
    char w[1200];
    if (depth > MP_IMAGE_MAX_LEVELS + 1) {
        snprintf(w, sizeof w, "folder /%s: too deep", prefix);
        return bad(c, w);
    }
    uint8_t *d = NULL;
    uint64_t len = 0, pos = 0;
    if (read_dir(c, dino, &d, &len) != 0) return -1;
    dent de;
    int r, k = 0;
    while ((r = next_entry(d, len, &pos, &de)) == 0) {
        if (k < 2) {   // "." and ".." first; their inodes are compared with the rest of the folder
            if (de.type != (k == 0 ? DT_DOT : DT_DOTDOT) || de.len != (size_t)k + 1 ||
                memcmp(de.name, "..", de.len) != 0) {
                r = -1;
                break;
            }
            k++;
            continue;
        }
        if (child(c, &de, prefix, depth) != 0) {
            free(d);
            return -1;
        }
    }
    free(d);
    if (r < 0 || k < 2) {
        snprintf(w, sizeof w, "folder /%s: %s", prefix, r < 0 ? "an invalid entry" : "no . and ..");
        return bad(c, w);
    }
    return 0;
}

// The super-root's entries: flat_path_table, collision_resolver perhaps, and uroot, whose inode *uroot gets.
static int find_uroot(chk *c, uint32_t *uroot) {
    uint8_t *d = NULL;
    uint64_t len = 0, pos = 0;
    if (read_dir(c, 0, &d, &len) != 0) return -1;
    dent de;
    int found = 0;
    while (!found && next_entry(d, len, &pos, &de) == 0)
        if (de.type == DT_DIR && de.len == 5 && !memcmp(de.name, "uroot", 5) && de.ino < c->ninodes) {
            *uroot = de.ino;
            found = 1;
        }
    free(d);
    return found ? 0 : bad(c, "super-root: no uroot");
}

// ---- the comparison -----------------------------------------------------------------------------------------

// The field of an inode at byte off, for messages.
static const char *field(size_t off) {
    if (off < 0x02) return "mode";
    if (off < 0x04) return "nlink";
    if (off < 0x08) return "flags";
    if (off < 0x10) return "size";
    if (off < 0x18) return "size2";
    if (off < 0x38) return "times";
    if (off < 0x60) return "zero fields";
    if (off < 0x64) return "blocks";
    if (off < 0x94) return "direct blocks";
    return "indirect blocks";
}

static size_t first_diff(const uint8_t *a, const uint8_t *b, size_t n) {
    size_t i = 0;
    while (i < n && a[i] == b[i]) i++;
    return i;
}

// What block b of the metadata region is, for messages: the inode whose blocks hold it among the super-root,
// the path table, the resolver and the folders (uroot .. uroot + ndirs - 1), in the region want.
static void block_name(const chk *c, const uint8_t *want, uint32_t uroot, uint64_t b, char *w, size_t n) {
    for (uint32_t ino = 0; ino < uroot + c->ndirs; ino++) {
        const uint8_t *di = want + (1 + ino / IPB) * BS + (ino % IPB) * INODE;
        uint64_t db0 = rd32(di + DI_DB), nb = rd32(di + DI_BLOCKS);
        if (b < db0 || b >= db0 + nb) continue;
        if (ino == 0) {
            snprintf(w, n, "super-root");
        } else if (ino < uroot) {
            snprintf(w, n, "%s", ino == 1 ? "flat_path_table" : "collision_resolver");
        } else {
            const char *path = "";
            for (size_t i = 0; i < c->ndirs; i++)
                if (c->dirs[i].ino == ino) path = c->dirs[i].path;
            snprintf(w, n, "folder /%s", path);
        }
        return;
    }
    snprintf(w, n, "metadata block %llu, which no inode holds", (unsigned long long)b);
}

// The image's metadata region against want (meta blocks), section by section.
static int compare(chk *c, const uint8_t *want, uint64_t meta, uint32_t uroot) {
    char w[1200];
    uint8_t *blk = malloc((size_t)BS);
    size_t got = 0;
    int rc = -1;
    if (!blk) return oom(c);
    for (uint64_t b = 0; b < meta; b++) {
        if (mp_image_pread(c->img, blk, (size_t)BS, b * BS, &got, c->e) != 0 || got != BS) {
            snprintf(w, sizeof w, "metadata block %llu cannot be read", (unsigned long long)b);
            bad(c, w);
            goto done;
        }
        const uint8_t *x = want + b * BS;
        size_t at = first_diff(blk, x, (size_t)BS);
        if (at == BS) continue;
        if (b == 0) {
            snprintf(w, sizeof w, "header: byte 0x%zx", at);
        } else if (b <= c->iblocks) {
            uint64_t ino = (b - 1) * IPB + at / INODE;
            if (at / INODE < IPB && ino < c->ninodes)
                snprintf(w, sizeof w, "inode %llu: %s", (unsigned long long)ino, field(at % INODE));
            else
                snprintf(w, sizeof w, "inode table: bytes past the inodes");
        } else {
            block_name(c, want, uroot, b, w, sizeof w);
        }
        bad(c, w);
        goto done;
    }
    rc = 0;
done:
    free(blk);
    return rc;
}

// ---- the check ----------------------------------------------------------------------------------------------

typedef struct {
    uint64_t db0, nb;
    uint32_t ino;
} span;

static int cmp_span(const void *a, const void *b) {
    const span *x = a, *y = b;
    if (x->db0 != y->db0) return x->db0 < y->db0 ? -1 : 1;
    return x->ino < y->ino ? -1 : x->ino > y->ino;
}

// The files' blocks: in the data region, and no two overlapping.
static int check_places(chk *c, uint64_t meta) {
    char w[160];
    span *v = malloc((c->nfiles ? c->nfiles : 1) * sizeof *v);
    if (!v) return oom(c);
    for (size_t i = 0; i < c->nfiles; i++) {
        const uint8_t *di = inode(c, c->files[i].ino);
        int64_t db0 = (int32_t)rd32(di + DI_DB);
        uint64_t nb = blocks_of(rd64(di + DI_SIZE));
        if (db0 < (int64_t)meta || (uint64_t)db0 >= c->ndblock || nb > c->ndblock - (uint64_t)db0) {
            snprintf(w, sizeof w, "inode %u: its blocks are outside the data region", c->files[i].ino);
            free(v);
            return bad(c, w);
        }
        v[i] = (span){(uint64_t)db0, nb, c->files[i].ino};
    }
    if (c->nfiles > 1) qsort(v, c->nfiles, sizeof *v, cmp_span);
    for (size_t i = 1; i < c->nfiles; i++)
        if (v[i].db0 < v[i - 1].db0 + v[i - 1].nb) {
            snprintf(w, sizeof w, "inode %u: its blocks overlap those of inode %u", v[i].ino, v[i - 1].ino);
            free(v);
            return bad(c, w);
        }
    free(v);
    return 0;
}

// The names of the files found, by the rule of a PFS image MaxPack writes (maxpack.sums at the root aside).
static int check_names(chk *c) {
    const char **paths = malloc((c->nfiles ? c->nfiles : 1) * sizeof *paths);
    if (!paths) return oom(c);
    for (size_t i = 0; i < c->nfiles; i++) paths[i] = c->files[i].path;
    mp_exfat_bad *b = NULL;
    size_t nb = 0;
    int rc = mp_pfs_check_names(paths, c->nfiles, &b, &nb, c->e);
    free(paths);
    if (rc != 0) return -1;
    for (size_t i = 0; i < nb && rc == 0; i++) {
        if (!strcmp(b[i].why, "reserved") && !strcmp(b[i].path, SUMS)) continue;
        char w[1200];
        snprintf(w, sizeof w, "folder /%s: %s", b[i].path, b[i].why);
        rc = bad(c, w);
    }
    mp_exfat_bad_free(b, nb);
    return rc;
}

static int check(chk *c, mp_pfs_layout *l) {
    char w[1200];
    uint8_t h[0x370];   // up to the unsigned image's word at 0x368
    size_t got = 0;
    if (c->img->size < 2 * BS || mp_image_pread(c->img, h, sizeof h, 0, &got, c->e) != 0 || got != sizeof h)
        return bad(c, "header: the image is too short");
    if (check_header(c, h) != 0) return -1;
    size_t tlen = (size_t)(c->iblocks * BS);
    c->itab = malloc(tlen);
    c->seen = calloc((size_t)(c->ninodes / 8 + 1), 1);
    if (!c->itab || !c->seen) return oom(c);
    if (mp_image_pread(c->img, c->itab, tlen, BS, &got, c->e) != 0 || got != tlen)
        return bad(c, "inode table: it cannot be read");

    // The tree, from the super-root.
    uint32_t uroot = 0;
    if (find_uroot(c, &uroot) != 0) return -1;
    char *root = mp_strdup("");
    if (!root || push(&c->dirs, &c->ndirs, &c->capd, root, uroot) != 0) {
        free(root);
        return oom(c);
    }
    is_seen(c, uroot);
    if (walk(c, uroot, "", 0) != 0 || check_names(c) != 0) return -1;

    // MkPFS's numbering of those paths.
    const char **paths = malloc((c->nfiles ? c->nfiles : 1) * sizeof *paths);
    mp_pfs_place *pl = calloc(c->nfiles ? c->nfiles : 1, sizeof *pl);
    mp_pfs_tree *t = NULL;
    uint8_t *want = NULL;
    int rc = -1;
    if (!paths || !pl) {
        oom(c);
        goto done;
    }
    for (size_t i = 0; i < c->nfiles; i++) paths[i] = c->files[i].path;
    mp_err te = {{0}};
    if (mp_pfs_tree_new(paths, c->nfiles, &t, &te) != 0) {
        snprintf(w, sizeof w, "the tree: %s", te.msg);
        bad(c, w);
        goto done;
    }
    if (mp_pfs_tree_inodes(t) != c->ninodes) {
        snprintf(w, sizeof w, "header: inode count %llu, the tree has %u", (unsigned long long)c->ninodes,
                 mp_pfs_tree_inodes(t));
        bad(c, w);
        goto done;
    }
    for (size_t i = 0; i < c->nfiles; i++)
        if (mp_pfs_tree_ino(t, i) != c->files[i].ino) {
            snprintf(w, sizeof w, "inode %u: %s is inode %u in MkPFS's numbering", c->files[i].ino,
                     c->files[i].path, mp_pfs_tree_ino(t, i));
            bad(c, w);
            goto done;
        }
    uint64_t meta = mp_pfs_meta_blocks(t);
    if (meta > c->ndblock) {
        bad(c, "header: ndblock is smaller than the metadata");
        goto done;
    }
    if (check_places(c, meta) != 0) goto done;

    // The metadata region MaxPack writes for that tree, its files where the image has them.
    for (size_t i = 0; i < c->nfiles; i++) {
        const uint8_t *di = inode(c, c->files[i].ino);
        pl[i].db0 = (uint32_t)rd32(di + DI_DB);
        pl[i].size = pl[i].size2 = rd64(di + DI_SIZE);
        pl[i].mtime = (int64_t)rd64(di + DI_MTIME);
    }
    int64_t gen = (int64_t)rd64(h + H_ITAB_TIME);
    if (mp_pfs_meta(t, pl, gen, c->ndblock, &want, &te) != 0) {
        snprintf(w, sizeof w, "the metadata: %s", te.msg);
        bad(c, w);
        goto done;
    }
    if (compare(c, want, meta, uroot) != 0) goto done;

    // What was read.
    const uint8_t *fpt = want + BS + INODE;   // inode 1
    uint64_t fpt_bytes = rd64(fpt + DI_SIZE), fpt_at = (uint64_t)rd32(fpt + DI_DB) * BS;
    l->collisions = 0;
    for (uint64_t k = 0; k + 8 <= fpt_bytes; k += 8) l->collisions += (rd32(want + fpt_at + k + 4) & FPT_SHARED) != 0;
    l->size = c->img->size;
    l->ndblock = c->ndblock;
    l->ninodes = c->ninodes;
    l->iblocks = c->iblocks;
    l->meta_blocks = meta;
    l->dirs = c->ndirs;
    l->files = c->nfiles;
    l->time = gen;
    rc = 0;
done:
    free(paths);
    free(pl);
    free(want);
    mp_pfs_tree_free(t);
    return rc;
}

static void chk_init(chk *c, mp_image *img, const char *name, const char *part, mp_err *e, mp_err *ignore) {
    memset(c, 0, sizeof *c);
    c->img = img;
    c->name = name ? name : img->name ? img->name : "the image";
    c->part = part;
    c->e = e ? e : ignore;
    c->e->msg[0] = 0;
}

static void chk_free(chk *c) {
    for (size_t i = 0; i < c->nfiles; i++) free(c->files[i].path);
    for (size_t i = 0; i < c->ndirs; i++) free(c->dirs[i].path);
    free(c->files);
    free(c->dirs);
    free(c->itab);
    free(c->seen);
}

// mp_pfs_check_image with the messages named name (NULL: the image's) and their what prefixed with part.
static int check_image(mp_image *img, const char *name, const char *part, mp_pfs_layout *l, mp_err *e) {
    mp_err ignore;
    chk c;
    memset(l, 0, sizeof *l);
    chk_init(&c, img, name, part, e, &ignore);
    int rc = check(&c, l);
    chk_free(&c);
    if (rc != 0) memset(l, 0, sizeof *l);
    return rc;
}

int mp_pfs_check_image(mp_image *img, mp_pfs_layout *l, mp_err *e) { return check_image(img, NULL, "", l, e); }

int mp_ffpfs_check_layout(const char *path, mp_pfs_layout *l, mp_err *e) {
    mp_image *img = NULL;
    memset(l, 0, sizeof *l);
    if (mp_image_open_file(path, &img, e) != 0) return -1;
    int rc = mp_pfs_check_image(img, l, e);
    mp_image_close(img);
    return rc;
}

// ---- .ffpfsc ------------------------------------------------------------------------------------------------

#define PFSC_TABLE 0x400u
#define PFSC_PIECE 8192u   // table entries read at once

// The outer image's structure: a header as MaxPack writes it, uroot holding one file (the PFSC stream), its inode.
// The inner file's name goes to l->inner; *db0, *stored and *size2 are where the stream is, its bytes and the
// inner image's.
static int check_outer(chk *c, mp_ffpfsc_layout *l, uint64_t *db0, uint64_t *stored, uint64_t *size2) {
    char w[160];
    uint8_t h[0x370];
    size_t got = 0;
    if (c->img->size < 2 * BS || mp_image_pread(c->img, h, sizeof h, 0, &got, c->e) != 0 || got != sizeof h)
        return bad(c, "header: the image is too short");
    if (check_header(c, h) != 0) return -1;
    size_t tlen = (size_t)(c->iblocks * BS);
    if (!(c->itab = malloc(tlen))) return oom(c);
    if (mp_image_pread(c->img, c->itab, tlen, BS, &got, c->e) != 0 || got != tlen)
        return bad(c, "inode table: it cannot be read");
    uint32_t uroot = 0, file = 0;
    if (find_uroot(c, &uroot) != 0) return -1;
    uint8_t *d = NULL;
    uint64_t len = 0, pos = 0;
    if (read_dir(c, uroot, &d, &len) != 0) return -1;
    dent de;
    int r, k = 0, nfiles = 0, others = 0;
    while ((r = next_entry(d, len, &pos, &de)) == 0) {
        if (k < 2 && de.type == (k == 0 ? DT_DOT : DT_DOTDOT)) {
            k++;
            continue;
        }
        if (de.type != DT_FILE || de.len >= sizeof l->inner || de.ino >= c->ninodes) {
            others++;
            continue;
        }
        if (nfiles++ == 0) {
            file = de.ino;
            memcpy(l->inner, de.name, de.len);
            l->inner[de.len] = 0;
        }
    }
    free(d);
    if (r < 0) return bad(c, "folder /: an invalid entry");
    if (nfiles != 1 || others) return bad(c, "uroot does not hold one file");
    for (const char *p = l->inner; *p; p++)
        if (*p < 0x20 || *p > 0x7E || *p == '/' || *p == '\\') return bad(c, "the inner file's name");
    const uint8_t *di = inode(c, file);
    int64_t at = (int32_t)rd32(di + DI_DB);
    uint64_t size = rd64(di + DI_SIZE), sz2 = rd64(di + DI_SIZE + 8);
    if ((rd16(di + DI_MODE) & IF_MASK) != IF_FILE) {
        snprintf(w, sizeof w, "inode %u: mode", file);
        return bad(c, w);
    }
    if (rd32(di + DI_FLAGS) != 0x11) {
        snprintf(w, sizeof w, "inode %u: flags, not 0x11 (read-only, compressed)", file);
        return bad(c, w);
    }
    if (size < MP_PFSC_HEADER || at <= (int64_t)c->iblocks || (uint64_t)at >= c->ndblock ||
        blocks_of(size) > c->ndblock - (uint64_t)at || rd32(di + DI_BLOCKS) != blocks_of(size)) {
        snprintf(w, sizeof w, "inode %u: its blocks are outside the image", file);
        return bad(c, w);
    }
    if (sz2 == 0 || sz2 % BS || sz2 / BS >= 0x80000000ull) {
        snprintf(w, sizeof w, "inode %u: size2", file);
        return bad(c, w);
    }
    *db0 = (uint64_t)at;
    *stored = size;
    *size2 = sz2;
    return 0;
}

// The PFSC header and table of the stream at [off, off + stored) for an inner image of size2 bytes.
static int check_stream(chk *c, uint64_t off, uint64_t stored, uint64_t size2, mp_ffpfsc_layout *l) {
    uint8_t h[MP_PFSC_HEADER];
    size_t got = 0;
    uint64_t n = size2 / BS;
    if (mp_image_pread(c->img, h, sizeof h, off, &got, c->e) != 0 || got != sizeof h)
        return bad(c, "the header cannot be read");
    const char *what = NULL;
    uint64_t data = rd64(h + 0x20);
    if (memcmp(h, "PFSC", 4) != 0)
        what = "no PFSC signature";
    else if (rd32(h + 4) != 0 || rd32(h + 8) != 6)
        what = "the header's fields at 4 and 8";
    else if (rd32(h + 0xC) != BS || rd64(h + 0x10) != BS)
        what = "the block size";
    else if (rd64(h + 0x18) != PFSC_TABLE)
        what = "where the table starts";
    else if (data != mp_pfsc_data_start(n) || data > stored)
        what = "where the data starts";
    else if (rd64(h + 0x28) != size2)
        what = "the logical size";
    if (what) return bad(c, what);
    uint8_t *t = malloc((size_t)PFSC_PIECE * 8);
    if (!t) return oom(c);
    char w[160];
    uint64_t prev = 0, raw = 0;
    int rc = 0;
    for (uint64_t i = 0; rc == 0 && i <= n; i += PFSC_PIECE) {
        size_t k = n + 1 - i < PFSC_PIECE ? (size_t)(n + 1 - i) : PFSC_PIECE;
        if (mp_image_pread(c->img, t, 8 * k, off + PFSC_TABLE + 8 * i, &got, c->e) != 0 || got != 8 * k) {
            rc = bad(c, "the table cannot be read");
            break;
        }
        for (size_t j = 0; j < k; j++) {
            uint64_t v = rd64(t + 8 * j), b = i + j;
            if (b == 0 && v != data) {
                rc = bad(c, "the first block does not start at data_start");
                break;
            }
            if (b > 0 && (v <= prev || v - prev > BS)) {
                snprintf(w, sizeof w, "block %llu is not 1 to 65536 bytes", (unsigned long long)(b - 1));
                rc = bad(c, w);
                break;
            }
            raw += b > 0 && v - prev == BS;
            prev = v;
        }
    }
    free(t);
    if (rc == 0 && prev != stored) rc = bad(c, "the last offset is not the stream's length");
    if (rc == 0) {
        l->stored = stored;
        l->nblocks = n;
        l->data_start = data;
        l->raw_blocks = raw;
    }
    return rc;
}

int mp_ffpfsc_check_layout(const char *path, mp_ffpfsc_layout *l, mp_err *e) {
    mp_err ignore;
    mp_image *img = NULL, *in = NULL;
    memset(l, 0, sizeof *l);
    if (mp_image_open_file(path, &img, e) != 0) return -1;
    chk c;
    uint64_t db0 = 0, stored = 0, size2 = 0;
    chk_init(&c, img, path, "outer: ", e, &ignore);
    int rc = check_outer(&c, l, &db0, &stored, &size2);
    c.part = "pfsc: ";
    if (rc == 0) rc = check_stream(&c, db0 * BS, stored, size2, l);
    chk_free(&c);
    uint64_t size = img->size;
    if (rc == 0) {
        mp_err pe = {{0}};
        rc = mp_image_pfsc(img, db0 * BS, stored, size2, path, &in, &pe);   // takes img
        img = NULL;
        if (rc != 0) mp_err_set(c.e, "%s: invalid PFS layout (pfsc: %s)", path, pe.msg);
        if (rc == 0) rc = check_image(in, path, "inner: ", &l->in, c.e);
    }
    mp_image_close(img);
    mp_image_close(in);
    if (rc != 0) {
        memset(l, 0, sizeof *l);
        return -1;
    }
    l->size = size;
    return 0;
}
