// SPDX-License-Identifier: GPL-3.0-or-later
// A MaxPack image into another kind (an .exfat, an .ffpkg or an .ffpfs into another of these) with nothing
// compressed again: its files and volumes copied as they are, each one hashed on the way and checked against the
// image's maxpack.sums, so a file damaged in the source is never vouched for by the new image's. The PC's only
// (mp_cancel_check, mp_progress); see mp_maximg.h.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_exfat.h"
#include "mp_exfat_fmt.h"
#include "mp_hash.h"
#include "mp_maximg.h"
#include "mp_parallel.h"
#include "mp_sums.h"
#include "mp_zpk.h"

#define PIECE (4u << 20)

// The role a stored file of maxpack.sums has for a packing output, by its path.
static int role_of(const mp_sums_stored *s) {
    if (s->kind == MP_SUMS_VOLUME) return MP_ROLE_VOLUME;
    if (!strcmp(s->path, "ampr_emu.index")) return MP_ROLE_IDX3;
    if (!strcmp(s->path, "ampr_zstd.index")) return MP_ROLE_ZPK_INDEX;
    if (!strcmp(s->path, MP_RUNTIME_PATH)) return MP_ROLE_RUNTIME;
    return MP_ROLE_LOOSE;
}

// The number of a volume named as the packs name them (ampr_zstd-%03u.pak), or -1.
static long volume_number(const char *path) {
    unsigned n = 0;
    char tail = 0;
    char name[32];
    if (sscanf(path, "ampr_zstd-%u.pak%c", &n, &tail) != 1 || n >= MP_ZPK_MAX_VOLUMES) return -1;
    snprintf(name, sizeof name, "ampr_zstd-%03u.pak", n);
    return strcmp(name, path) ? -1 : (long)n;
}

typedef struct {
    const mp_sums *sums;
    size_t i;
} rec_ref;

static int by_path(const void *a, const void *b) {
    const rec_ref *x = a, *y = b;
    return strcmp(x->sums->stored[x->i].path, y->sums->stored[y->i].path);
}

typedef struct {
    mp_source *src;
    const mp_sums *sums;
    mp_pack_out *out;
    mp_progress *prog;
    uint8_t *buf;   // PIECE
    const char *path;
} copier;

static int mismatch(const char *path, mp_err *e) {
    mp_err_set(e, "the source image does not match its maxpack.sums: %s: verify it", path);
    return MP_VERIFY_INVALID;
}

// Stored record s of the source, found and of its size: its index there, or MP_VERIFY_INVALID.
static int find_record(copier *c, const mp_sums_stored *s, size_t *at, mp_err *e) {
    long i = mp_source_find(c->src, s->path);
    if (i < 0 || mp_source_entry(c->src, (size_t)i)->size != s->size) return mismatch(s->path, e);
    *at = (size_t)i;
    return 0;
}

// Bytes [from, size) of file i of the source into write (a file's or a volume's), hashed into h.
static int pour(copier *c, size_t i, uint64_t from, uint64_t size, int volume, mp_sha256 *h, mp_err *e) {
    for (uint64_t off = from; off < size; off += PIECE) {
        size_t k = size - off < PIECE ? (size_t)(size - off) : PIECE;
        if (mp_cancel_check(e) != 0) return -1;
        mp_err re = {{0}};
        if (mp_source_read(c->src, i, off, c->buf, k, &re) != 0) {
            mp_err_set(e, "the source image does not match its maxpack.sums: %s: verify it (%s)", c->path, re.msg);
            return MP_VERIFY_INVALID;
        }
        mp_sha256_update(h, c->buf, k);
        int rc = volume ? c->out->zpk.vol_write(c->out->zpk.ctx, c->buf, k, e)
                        : c->out->file_write(c->out->ctx, c->buf, k, e);
        if (rc != 0) return -1;
        mp_progress_add(c->prog, k);
        mp_progress_maybe_print(c->prog);
    }
    return 0;
}

// A stored file that is not a volume, as it is, with its role and its date in maxpack.sums.
static int copy_file(copier *c, const mp_sums_stored *s, mp_err *e) {
    size_t i = 0;
    int rc = find_record(c, s, &i, e);
    if (rc != 0) return rc;
    c->path = s->path;
    mp_sha256 h;
    mp_sha256_init(&h);
    if (c->out->file_begin(c->out->ctx, s->path, role_of(s), s->size, s->mtime, e) != 0) return -1;
    if ((rc = pour(c, i, 0, s->size, 0, &h, e)) != 0) return rc;
    uint8_t d[32];
    mp_sha256_final(&h, d);
    if (memcmp(d, s->sha, 32) != 0) return mismatch(s->path, e);
    return c->out->file_end(c->out->ctx, d, e);
}

// A volume: its bytes from 64 on through the output's packs, checked against maxpack.sums; its header, checked
// by its fields, into hdr for vol_header once every volume is in.
static int copy_volume(copier *c, const mp_sums_stored *s, uint32_t vol, uint32_t nvol, uint8_t hdr[64],
                       mp_err *e) {
    size_t i = 0;
    int rc = find_record(c, s, &i, e);
    if (rc != 0) return rc;
    c->path = s->path;
    mp_err re = {{0}};
    if (s->size < MP_ZPK_VOL_HEADER || mp_source_read(c->src, i, 0, hdr, MP_ZPK_VOL_HEADER, &re) != 0 ||
        !mp_maximg_vol_header_ok(hdr, vol, nvol, c->sums->man.archive_id, s->size))
        return mismatch(s->path, e);
    mp_progress_add(c->prog, MP_ZPK_VOL_HEADER);
    mp_sha256 h;
    mp_sha256_init(&h);
    if (c->out->zpk.vol_begin(c->out->zpk.ctx, vol, e) != 0) return -1;
    if ((rc = pour(c, i, MP_ZPK_VOL_HEADER, s->size, 1, &h, e)) != 0) return rc;
    uint8_t d[32];
    mp_sha256_final(&h, d);
    if (memcmp(d, s->sha, 32) != 0) return mismatch(s->path, e);
    return c->out->zpk.vol_end(c->out->zpk.ctx, vol, e);
}

int mp_maximg_copy(const char *src, mp_pack_out *out, const mp_maximg_copy_opts *o, mp_maximg_copy_result *r,
                   mp_err *e) {
    memset(r, 0, sizeof *r);
    const char *phase = o && o->phase ? o->phase : "Copying into the image";
    int progress = o ? o->progress : 0;
    mp_source *s = NULL;
    mp_sums sums;
    memset(&sums, 0, sizeof sums);
    if (mp_maximg_open(src, mp_maximg_kind_of(src), &s, e) != 0) return MP_VERIFY_INVALID;
    mp_err se = {{0}};
    int got = mp_sums_read(s, &sums, &se);
    if (got != 0) {
        if (got > 0)
            mp_err_set(e, "%s was not made by MaxPack (it has no %s)", src, MP_EXFAT_SUMS);
        else if (strstr(se.msg, MP_EXFAT_SUMS))
            mp_err_set(e, "%s", se.msg);
        else
            mp_err_set(e, "%s is unusable: %s", MP_EXFAT_SUMS, se.msg);
        mp_sums_free(&sums);
        mp_source_close(s);
        return got > 0 ? MP_VERIFY_NOT_MAXPACK : MP_VERIFY_INVALID;
    }
    int rc = -1;
    rec_ref *files = NULL;
    size_t nfiles = 0;
    long *vol_rec = NULL;           // the record of volume k
    uint8_t (*hdr)[64] = NULL;      // the header of volume k
    mp_plan_file *pf = NULL;
    mp_progress prog;
    int prog_on = 0;
    copier c;
    memset(&c, 0, sizeof c);

    // 1. The plan: every record of maxpack.sums at its size; the volumes numbered 0 to nvol - 1.
    uint32_t nvol = 0;
    int64_t newest = 0, vol_mtime = 0;
    uint64_t total = 0;
    for (size_t i = 0; i < sums.nstored; i++) {
        nvol += sums.stored[i].kind == MP_SUMS_VOLUME;
        total += sums.stored[i].size;
        if (sums.stored[i].mtime > newest) newest = sums.stored[i].mtime;
    }
    if (!(files = malloc((sums.nstored ? sums.nstored : 1) * sizeof *files)) ||
        !(pf = malloc((sums.nstored ? sums.nstored : 1) * sizeof *pf)) ||
        !(vol_rec = malloc((nvol ? nvol : 1) * sizeof *vol_rec)) || !(hdr = malloc((nvol ? nvol : 1) * 64)) ||
        !(c.buf = malloc(PIECE)))
        goto oom;
    for (uint32_t k = 0; k < nvol; k++) vol_rec[k] = -1;
    mp_pack_plan pl;
    memset(&pl, 0, sizeof pl);
    for (size_t i = 0; i < sums.nstored; i++) {
        const mp_sums_stored *st = &sums.stored[i];
        if (st->kind != MP_SUMS_VOLUME) {
            files[nfiles++] = (rec_ref){&sums, i};
            continue;
        }
        long k = volume_number(st->path);
        if (k < 0 || (uint32_t)k >= nvol || vol_rec[k] >= 0) {
            mp_err_set(e, "%s is unusable: its volumes are not numbered from 0 (%s)", MP_EXFAT_SUMS, st->path);
            rc = MP_VERIFY_INVALID;
            goto done;
        }
        vol_rec[k] = (long)i;
        pl.volume_bytes_max += st->size;
        vol_mtime = st->mtime;   // every volume carries the date the writer gave its generated files
    }
    qsort(files, nfiles, sizeof *files, by_path);
    for (size_t k = 0; k < nfiles; k++) {
        const mp_sums_stored *st = &sums.stored[files[k].i];
        pf[k] = (mp_plan_file){st->path, role_of(st), st->size};
    }
    pl.files = pf;
    pl.nfiles = nfiles;
    pl.volumes_max = nvol;
    pl.noriginals = sums.man.n;
    for (size_t i = 0; i < sums.man.n; i++) {
        pl.original_path_bytes += strlen(sums.man.v[i].path);
        if (!(sums.man.v[i].flags & MP_MANIFEST_REPLACED)) r->original_bytes += sums.man.v[i].size;
    }
    pl.gen_mtime = nvol ? vol_mtime : newest;
    if (out->plan && out->plan(out->ctx, &pl, e) != 0) goto done;

    // 2. Every file but the volumes, in path order; 3. the volumes; 4. their headers; 5. the manifest.
    c.src = s;
    c.sums = &sums;
    c.out = out;
    c.prog = &prog;
    mp_progress_init(&prog, phase, total, progress);
    prog_on = 1;
    for (size_t k = 0; k < nfiles; k++)
        if ((rc = copy_file(&c, &sums.stored[files[k].i], e)) != 0) goto done;
    rc = -1;
    if (nvol && out->packs_begin && out->packs_begin(out->ctx, e) != 0) goto done;
    for (uint32_t k = 0; k < nvol; k++)
        if ((rc = copy_volume(&c, &sums.stored[vol_rec[k]], k, nvol, hdr[k], e)) != 0) goto done;
    rc = -1;
    for (uint32_t k = 0; k < nvol; k++)
        if (out->zpk.vol_header(out->zpk.ctx, k, hdr[k], e) != 0) goto done;
    if (mp_cancel_check(e) != 0) goto done;
    if (progress) fprintf(stderr, "\r%s: 100.0 %%\n", phase);
    if (out->finish(out->ctx, &sums.man, e) != 0) goto done;
    r->bytes = total;
    rc = 0;
    goto done;
oom:
    mp_err_set(e, "out of memory");
    rc = -1;
done:
    if (prog_on) mp_progress_free(&prog);
    free(c.buf);
    free(files);
    free(pf);
    free(vol_rec);
    free(hdr);
    mp_sums_free(&sums);
    mp_source_close(s);
    return rc;
}
