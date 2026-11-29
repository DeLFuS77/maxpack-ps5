// SPDX-License-Identifier: GPL-3.0-or-later
// unpack: folder for the console (--folder, or into any output through mp_unpack_to: pack <game.p5z> --exfat)
// or bit-for-bit original dump (--original).
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_hash.h"
#include "mp_idx3.h"
#include "mp_p5z_internal.h"

#define PIECE (4u << 20)

static int prepare_out(const char *dir, mp_err *e) {
    int kind = mp_path_kind(dir);
    if (kind == 1) {
        mp_err_set(e, "the output is a file: %s", dir);
        return -1;
    }
    if (kind == 2 && mp_dir_is_empty(dir) != 1) {
        mp_err_set(e, "the output folder is not empty: %s", dir);
        return -1;
    }
    return kind == 0 ? mp_make_dirs(dir, e) : 0;
}

static char *out_path(const char *dir, const char *rel, mp_err *e) {
    size_t a = strlen(dir), b = strlen(rel);
    char *p = malloc(a + b + 2);
    if (!p) {
        mp_err_set(e, "out of memory");
        return NULL;
    }
    memcpy(p, dir, a);
    p[a] = '/';
    memcpy(p + a + 1, rel, b + 1);
    char *slash = strrchr(p, '/');
    if (slash > p + a) {
        *slash = 0;
        int rc = mp_make_dirs(p, e);
        *slash = '/';
        if (rc != 0) {
            free(p);
            return NULL;
        }
    }
    return p;
}

static int to_wfile(void *ctx, const void *p, size_t n, mp_err *e) {
    if (mp_cancel_check(e) != 0) return -1;
    return mp_wfile_write(ctx, p, n, e);
}

static int write_stored(mp_p5z *p, size_t fi, const char *dir, const char *rel, int64_t mtime,
                        mp_progress *prog, mp_err *e) {
    char *path = out_path(dir, rel, e);
    mp_wfile *w = NULL;
    if (!path) return -1;
    int rc = mp_wfile_create(path, &w, e);
    if (rc == 0) rc = p5z_read_file(p, fi, to_wfile, w, e);
    if (w && mp_wfile_close(w, e) != 0) rc = -1;
    if (rc == 0 && mtime) rc = mp_set_mtime(path, mtime, e);
    mp_progress_add(prog, p->files[fi].size);
    mp_progress_maybe_print(prog);
    free(path);
    return rc;
}

int mp_unpack_folder(mp_p5z *p, const char *out_dir, unsigned threads, int progress, mp_err *e) {
    return mp_unpack_folder_ex(p, out_dir, MP_ZPK_VOLUME_LIMIT, threads, progress, e);
}

int mp_unpack_folder_ex(mp_p5z *p, const char *out_dir, uint64_t volume_limit, unsigned threads, int progress,
                        mp_err *e) {
    (void)threads;
    if (prepare_out(out_dir, e) != 0) return -1;
    mp_pack_out out;
    if (mp_pack_out_dir(out_dir, &out, e) != 0) return -1;
    mp_unpack_opts o = {volume_limit, progress, NULL, NULL};
    mp_unpack_result r;
    int rc = mp_unpack_to(p, &out, &o, &r, e);
    out.destroy(out.ctx);
    return rc;
}

// ---- the folder for the console into any output -------------------------------------------------

static int ieq(const char *a, const char *b) {
    for (;; a++, b++) {
        int x = (unsigned char)*a, y = (unsigned char)*b;
        if (x >= 'A' && x <= 'Z') x += 32;
        if (y >= 'A' && y <= 'Z') y += 32;
        if (x != y) return 0;
        if (!x) return 1;
    }
}

#define MARKER "AMPRZPK1"   // a runtime that reads zstd packs has it (mp_pack.c tells the same way)
#define MARKER_LEN 8u

static int has_marker(const uint8_t *p, size_t n) {
    for (size_t i = 0; i + MARKER_LEN <= n; i++)
        if (p[i] == 'A' && !memcmp(p + i, MARKER, MARKER_LEN)) return 1;
    return 0;
}

// The volumes on their way to the output, counted.
typedef struct {
    const mp_zpk_sink *to;
    uint64_t bytes;
} vol_count;

static int vc_begin(void *ctx, uint32_t vol, mp_err *e) {
    vol_count *c = ctx;
    c->bytes += MP_ZPK_VOL_HEADER;
    return c->to->vol_begin(c->to->ctx, vol, e);
}
static int vc_write(void *ctx, const void *p, size_t n, mp_err *e) {
    vol_count *c = ctx;
    c->bytes += n;
    return c->to->vol_write(c->to->ctx, p, n, e);
}
static int vc_end(void *ctx, uint32_t vol, mp_err *e) {
    vol_count *c = ctx;
    return c->to->vol_end(c->to->ctx, vol, e);
}
static int vc_header(void *ctx, uint32_t vol, const uint8_t hdr[64], mp_err *e) {
    vol_count *c = ctx;
    return c->to->vol_header(c->to->ctx, vol, hdr, e);
}

// A stored record on its way to the output: a file to file_write, or a volume, whose first 64 bytes (its
// header) are kept for vol_header and the rest go to vol_write. scan: look for the runtime's marker in it.
typedef struct {
    mp_pack_out *out;
    const mp_zpk_sink *vols;
    mp_progress *prog;
    int volume;
    uint8_t hdr[MP_ZPK_VOL_HEADER];
    size_t nhdr;
    int scan, found;
    uint8_t tail[MARKER_LEN - 1];   // the last bytes seen, for a marker split between two pieces
    size_t ntail;
} copying;

// Looks for the marker in p and across the seam with the piece before it, then keeps p's last bytes.
static void scan_piece(copying *c, const uint8_t *p, size_t n) {
    uint8_t seam[2 * (MARKER_LEN - 1)];
    size_t head = n < MARKER_LEN - 1 ? n : MARKER_LEN - 1;
    memcpy(seam, c->tail, c->ntail);
    memcpy(seam + c->ntail, p, head);
    c->found = has_marker(seam, c->ntail + head) || has_marker(p, n);
    size_t keep = c->ntail + head < MARKER_LEN - 1 ? c->ntail + head : MARKER_LEN - 1;
    if (n >= MARKER_LEN - 1) {
        memcpy(c->tail, p + n - keep, keep);
    } else {   // the newest bytes of the seam
        memmove(c->tail, seam + c->ntail + head - keep, keep);
    }
    c->ntail = keep;
}

static int copy_piece(void *ctx, const void *p, size_t n, mp_err *e) {
    copying *c = ctx;
    const uint8_t *b = p;
    size_t len = n;
    if (mp_cancel_check(e) != 0) return -1;
    if (c->scan && !c->found) scan_piece(c, b, len);
    if (c->volume && c->nhdr < MP_ZPK_VOL_HEADER) {
        size_t k = MP_ZPK_VOL_HEADER - c->nhdr < len ? MP_ZPK_VOL_HEADER - c->nhdr : len;
        memcpy(c->hdr + c->nhdr, b, k);
        c->nhdr += k;
        b += k;
        len -= k;
    }
    if (len && c->volume && c->vols->vol_write(c->vols->ctx, b, len, e) != 0) return -1;
    if (len && !c->volume && c->out->file_write(c->out->ctx, b, len, e) != 0) return -1;
    mp_progress_add(c->prog, n);
    mp_progress_maybe_print(c->prog);
    return 0;
}

// Record i as it is stored, into out as a file of its path and role dated mtime. *found: whether it has the
// runtime's marker (when found is not NULL).
static int copy_record(mp_p5z *p, size_t i, mp_pack_out *out, int64_t mtime, mp_progress *prog, int *found,
                       mp_err *e) {
    const p5z_file *f = &p->files[i];
    copying c;
    memset(&c, 0, sizeof c);
    c.out = out;
    c.prog = prog;
    c.scan = found != NULL;
    if (out->file_begin(out->ctx, f->path, f->role, f->size, mtime, e) != 0 ||
        p5z_read_file(p, i, copy_piece, &c, e) != 0 || out->file_end(out->ctx, f->sha, e) != 0)
        return -1;
    if (found) *found = c.found;
    return 0;
}

// Volume record i, as it is stored, into vols as volume vol: its bytes after the header, then the header once
// they have matched their SHA-256.
static int copy_volume(mp_p5z *p, size_t i, uint32_t vol, const mp_zpk_sink *vols, mp_progress *prog, mp_err *e) {
    const p5z_file *f = &p->files[i];
    char name[32];
    snprintf(name, sizeof name, "ampr_zstd-%03u.pak", vol);
    if (strcmp(f->path, name) != 0 || f->size < MP_ZPK_VOL_HEADER) {
        mp_err_set(e, "invalid .p5z: %s is not its volume %u", f->path, vol);
        return -1;
    }
    copying c;
    memset(&c, 0, sizeof c);
    c.vols = vols;
    c.prog = prog;
    c.volume = 1;
    if (vols->vol_begin(vols->ctx, vol, e) != 0 || p5z_read_file(p, i, copy_piece, &c, e) != 0 ||
        vols->vol_end(vols->ctx, vol, e) != 0)
        return -1;
    return vols->vol_header(vols->ctx, vol, c.hdr, e);
}

// A record read only to check it against its SHA-256 (p5z_read_file does): its bytes go nowhere but the progress.
static int check_piece(void *ctx, const void *p, size_t n, mp_err *e) {
    (void)p;
    if (mp_cancel_check(e) != 0) return -1;
    mp_progress_add(ctx, n);
    mp_progress_maybe_print(ctx);
    return 0;
}

// A file made here (ampr_emu.index, the runtime) into out, with its progress.
static int put_made(mp_pack_out *out, const char *path, int role, const uint8_t *b, size_t n, int64_t mtime,
                    mp_progress *prog, mp_err *e) {
    if (mp_pack_put_buffer(out, path, role, b, n, mtime, e) != 0) return -1;
    mp_progress_add(prog, n);
    mp_progress_maybe_print(prog);
    return 0;
}

int mp_unpack_to(mp_p5z *p, mp_pack_out *out, const mp_unpack_opts *o, mp_unpack_result *r, mp_err *e) {
    memset(r, 0, sizeof *r);
    uint64_t limit = o->volume_limit ? o->volume_limit : MP_ZPK_VOLUME_LIMIT;
    const char *phase = o->phase ? o->phase : "Extracting the folder";
    const mp_pack_manifest *man = &p->man;
    // a .p5z that grew has its packs laid out again: what is written of them is their chunks, not the room
    // between them, and that is what the progress counts
    int grown = p->version == 2;
    size_t zi = SIZE_MAX, xi = SIZE_MAX, rti = SIZE_MAX;   // ampr_zstd.index's, ampr_emu.index's, the runtime's
    for (size_t i = 0; i < p->nfiles; i++) {
        int role = p->files[i].role;
        if (role == MP_ROLE_ZPK_INDEX) zi = i;
        if (role == MP_ROLE_IDX3) xi = i;
        if (role != MP_ROLE_ORIGINAL && ieq(p->files[i].path, MP_RUNTIME_PATH)) rti = i;
    }
    // the date of what has none: the game's newest, which a pack gives the files it makes
    int64_t newest = 0;
    for (size_t i = 0; i < man->n; i++)
        if (man->v[i].mtime > newest) newest = man->v[i].mtime;
    for (size_t i = 0; !man->n && i < p->nfiles; i++)
        if (p->files[i].mtime > newest) newest = p->files[i].mtime;
    vol_count vc = {&out->zpk, 0};
    mp_zpk_sink vols = {vc_begin, vc_write, vc_end, vc_header, &vc};
    mp_zpk *z = NULL;
    uint8_t *rt = NULL, *idx3 = NULL, *zidx = NULL;
    size_t rt_len = 0, idx3_len = 0, zidx_len = 0, nrows = 0;
    int64_t rt_mtime = 0;
    mp_idx3_row *rows = NULL;
    mp_plan_file *pf = NULL;
    mp_manifest_entry *mv = NULL;
    mp_progress prog;
    int prog_on = 0, rc = -1;

    // With a runtime: it takes the place of the .p5z's (or goes in), and ampr_emu.index is made again from the
    // manifest with its row, as pack --runtime makes it.
    if (o->runtime) {
        if (xi == SIZE_MAX) {
            mp_err_set(e, "invalid .p5z: it has no ampr_emu.index");
            goto done;
        }
        if (mp_pack_read_runtime(o->runtime, &rt, &rt_len, &rt_mtime, e) != 0) goto done;
        if (!(rows = calloc(man->n + 1, sizeof *rows))) goto oom;
        int has_row = 0;
        for (size_t i = 0; i < man->n; i++) {
            const mp_manifest_entry *m = &man->v[i];
            if (ieq(m->path, "ampr_emu.index") || mp_pack_idx3_skip(m->path)) continue;
            int is_rt = ieq(m->path, MP_RUNTIME_PATH);
            rows[nrows++] = (mp_idx3_row){m->path, is_rt ? rt_len : m->size, is_rt ? rt_mtime : m->mtime};
            has_row |= is_rt;
        }
        if (!has_row) rows[nrows++] = (mp_idx3_row){MP_RUNTIME_PATH, rt_len, rt_mtime};
        idx3_len = (size_t)mp_idx3_size(rows, nrows);
    }

    // 1. What the output will get, each file at its size (the volumes laid out again at their largest).
    if (!(pf = malloc((p->nfiles + 2) * sizeof *pf))) goto oom;
    mp_pack_plan pl;
    memset(&pl, 0, sizeof pl);
    uint64_t total = 0;
    size_t k = 0;
    for (size_t i = 0; i < p->nfiles; i++) {
        const p5z_file *f = &p->files[i];
        if (f->role == MP_ROLE_ORIGINAL || (rt && i == rti)) continue;
        if (f->role == MP_ROLE_VOLUME || f->role == MP_ROLE_ZPK_INDEX) {
            if (grown) continue;   // laid out again below
            if (f->role == MP_ROLE_VOLUME) {
                pl.volumes_max++;
                pl.volume_bytes_max += f->size;
                total += f->size;
                continue;
            }
        }
        if (rt && i == xi) {
            pf[k++] = (mp_plan_file){f->path, MP_ROLE_IDX3, idx3_len};
            pf[k++] = (mp_plan_file){MP_RUNTIME_PATH, MP_ROLE_RUNTIME, rt_len};
            total += idx3_len + rt_len;
            continue;
        }
        pf[k++] = (mp_plan_file){f->path, f->role, f->size};
        total += f->size;
    }
    if (grown && zi != SIZE_MAX) {
        if (mp_p5z_zpk(p, &z, e) != 0) goto done;
        mp_zpk_bound b;
        mp_zpk_relayout_bound(z, limit, &b);
        pf[k++] = (mp_plan_file){p->files[zi].path, MP_ROLE_ZPK_INDEX, b.index_max};
        pl.volumes_max = b.volumes_max;
        pl.volume_bytes_max = b.volume_bytes_max;
        total += mp_zpk_stored_bytes(z);
        for (size_t i = 0; i < p->nfiles; i++)   // each volume is read once more, to be checked (step 2)
            if (p->files[i].role == MP_ROLE_VOLUME) total += p->files[i].size;
    }
    pl.files = pf;
    pl.nfiles = k;
    pl.noriginals = man->n;
    for (size_t i = 0; i < man->n; i++) pl.original_path_bytes += strlen(man->v[i].path);
    pl.gen_mtime = newest;
    if (out->plan && out->plan(out->ctx, &pl, e) != 0) goto done;
    if (rt && mp_idx3_build(rows, nrows, &idx3, &idx3_len, e) != 0) goto done;   // after the names are checked

    // 2. A .p5z that grew: each of its volumes read whole against its SHA-256 first. Laying them out again
    // (step 3) copies their chunks without that check, and an image's maxpack.sums hashes what it was given:
    // a damaged chunk would be certified there as good. A damaged volume stops it before anything is copied.
    mp_progress_init(&prog, phase, total, o->progress);
    prog_on = 1;
    for (size_t i = 0; z && i < p->nfiles; i++)
        if (p->files[i].role == MP_ROLE_VOLUME && p5z_read_file(p, i, check_piece, &prog, e) != 0) goto done;

    // Then every record but the originals, in the .p5z's order: the volumes of one that did not grow as they are.
    uint32_t vol = 0;
    int packs = 0, found = 0;
    for (size_t i = 0; i < p->nfiles; i++) {
        const p5z_file *f = &p->files[i];
        int role = f->role;
        if (role == MP_ROLE_ORIGINAL || (grown && (role == MP_ROLE_VOLUME || role == MP_ROLE_ZPK_INDEX)) ||
            (rt && i == rti))
            continue;
        int64_t mtime = f->mtime ? f->mtime : newest;
        if (role == MP_ROLE_VOLUME) {
            if (!packs++ && out->packs_begin && out->packs_begin(out->ctx, e) != 0) goto done;
            if (copy_volume(p, i, vol++, &vols, &prog, e) != 0) goto done;
            continue;
        }
        if (rt && i == xi) {   // 4. with a runtime: ampr_emu.index made again, and the runtime after it
            int64_t rtm = rt_mtime ? rt_mtime : newest;
            if (put_made(out, f->path, MP_ROLE_IDX3, idx3, idx3_len, mtime, &prog, e) != 0 ||
                put_made(out, MP_RUNTIME_PATH, MP_ROLE_RUNTIME, rt, rt_len, rtm, &prog, e) != 0)
                goto done;
            r->bytes += idx3_len + rt_len;
            continue;
        }
        if (copy_record(p, i, out, mtime, &prog, i == rti ? &found : NULL, e) != 0) goto done;
        r->bytes += f->size;
    }

    // 3. A .p5z that grew: its volumes laid out again, as pack --folder lays them out, with the ampr_zstd.index
    // that goes with them (its archive_id that of a fresh pack).
    uint8_t aid[16];
    if (z) {
        if (!packs++ && out->packs_begin && out->packs_begin(out->ctx, e) != 0) goto done;
        if (mp_zpk_relayout(z, limit, &vols, &prog, &zidx, &zidx_len, aid, e) != 0) goto done;
        int64_t zt = p->files[zi].mtime ? p->files[zi].mtime : newest;
        if (mp_pack_put_buffer(out, p->files[zi].path, MP_ROLE_ZPK_INDEX, zidx, zidx_len, zt, e) != 0) goto done;
        r->bytes += zidx_len;
        r->relaid = 1;
    }
    r->bytes += vc.bytes;
    r->runtime_without_zstd = rt ? !has_marker(rt, rt_len) : !found;

    // 5. The manifest: with a runtime, the dump's own when it was loose is replaced now.
    mp_pack_manifest m = *man;
    if (rt || z) {
        if (!(mv = malloc((man->n ? man->n : 1) * sizeof *mv))) goto oom;
        if (man->n) memcpy(mv, man->v, man->n * sizeof *mv);
        for (size_t i = 0; rt && i < man->n; i++)
            if (ieq(mv[i].path, MP_RUNTIME_PATH) && !(mv[i].flags & (MP_MANIFEST_PACKED | MP_MANIFEST_REPLACED)))
                mv[i].flags |= MP_MANIFEST_REPLACED;
        m.v = mv;
        if (z) memcpy(m.archive_id, aid, 16);   // the packs laid out again carry a new one
    }
    for (size_t i = 0; i < m.n; i++)
        if (!(m.v[i].flags & MP_MANIFEST_REPLACED)) r->original_bytes += m.v[i].size;
    if (mp_cancel_check(e) != 0) goto done;
    if (o->progress) fprintf(stderr, "\r%s: 100.0 %%\n", phase);
    if (out->finish(out->ctx, &m, e) != 0) goto done;
    rc = 0;
    goto done;
oom:
    mp_err_set(e, "out of memory");
done:
    if (prog_on) mp_progress_free(&prog);
    mp_zpk_close(z);
    free(rt);
    free(idx3);
    free(zidx);
    free(rows);
    free(pf);
    free(mv);
    return rc;
}

int mp_unpack_original(mp_p5z *p, const char *out_dir, unsigned threads, int progress, mp_err *e) {
    (void)threads;
    if (prepare_out(out_dir, e) != 0) return -1;
    mp_zpk *z = NULL;
    int has_packs = 0;
    for (size_t i = 0; i < p->man.n; i++) has_packs |= (p->man.v[i].flags & MP_MANIFEST_PACKED) != 0;
    if (has_packs && mp_p5z_zpk(p, &z, e) != 0) return -1;
    uint64_t total = 0;
    for (size_t i = 0; i < p->man.n; i++) total += p->man.v[i].size;
    mp_progress prog;
    mp_progress_init(&prog, "Rebuilding the original", total, progress);
    uint8_t *buf = malloc(PIECE);
    int rc = buf ? 0 : -1;
    if (!buf) mp_err_set(e, "out of memory");
    size_t zi = 0;   // the manifest and the packs are in a different order: lookup by path
    for (size_t i = 0; i < p->man.n && !rc; i++) {
        const mp_manifest_entry *m = &p->man.v[i];
        if (mp_cancel_check(e) != 0) {
            rc = -1;
            break;
        }
        if (!(m->flags & MP_MANIFEST_PACKED)) {
            rc = write_stored(p, p->man_file[i], out_dir, m->path, m->mtime, &prog, e);
            continue;
        }
        long found = mp_zpk_find(z, m->path);   // binary search: O(log n) per file
        zi = found < 0 ? mp_zpk_count(z) : (size_t)found;
        if (zi == mp_zpk_count(z) || mp_zpk_size(z, zi) != m->size) {
            mp_err_set(e, "%s is not in the .p5z's packs", m->path);
            rc = -1;
            break;
        }
        char *path = out_path(out_dir, m->path, e);
        mp_wfile *w = NULL;
        if (!path || mp_wfile_create(path, &w, e) != 0) {
            free(path);
            rc = -1;
            break;
        }
        mp_sha256 s;
        mp_sha256_init(&s);
        for (uint64_t off = 0; !rc && off < m->size; off += PIECE) {
            size_t k = m->size - off < PIECE ? (size_t)(m->size - off) : PIECE;
            rc = mp_cancel_check(e);
            if (!rc) rc = mp_zpk_read_file(z, zi, off, buf, k, e);
            if (!rc) rc = mp_wfile_write(w, buf, k, e);
            if (!rc) mp_sha256_update(&s, buf, k);
            mp_progress_add(&prog, k);
            mp_progress_maybe_print(&prog);
        }
        if (mp_wfile_close(w, e) != 0) rc = -1;
        uint8_t d[32];
        mp_sha256_final(&s, d);
        if (!rc && memcmp(d, m->sha, 32) != 0) {
            mp_err_set(e, "%s: the SHA-256 does not match the original dump's", m->path);
            rc = -1;
        }
        if (!rc) rc = mp_set_mtime(path, m->mtime, e);
        free(path);
    }
    if (!rc) rc = mp_cancel_check(e);
    if (!rc && progress) fprintf(stderr, "\rRebuilding the original: 100.0 %%\n");
    mp_progress_free(&prog);
    free(buf);
    mp_zpk_close(z);
    return rc;
}
