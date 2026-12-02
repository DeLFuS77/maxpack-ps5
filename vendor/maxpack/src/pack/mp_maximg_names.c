// SPDX-License-Identifier: GPL-3.0-or-later
// What the image writers (.exfat, .ffpkg, .ffpfs) and name rules share: an image's file name, the plan an image
// takes, the names and the game it must have, the message of the names it refuses, its maxpack.sums and its
// read-back. Built by MaxPack for the console too: no global state and no OS call outside mp_platform.h.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_maximg.h"

static int ends_with(const char *s, size_t n, const char *suffix, int fold) {
    size_t k = strlen(suffix);
    if (n < k) return 0;
    for (size_t i = 0; i < k; i++) {
        int a = (unsigned char)s[n - k + i], b = (unsigned char)suffix[i];
        if (fold && a >= 'A' && a <= 'Z') a += 32;
        if (a != b) return 0;
    }
    return 1;
}

int mp_maximg_name_ok(const char *path, const char *ext, size_t stem_max) {
    if (!path) return 0;
    const char *base = path;
    for (const char *p = path; *p; p++)
        if (*p == '/' || *p == '\\') base = p + 1;
    size_t n = strlen(base);
    if (ends_with(base, n, ".maxpack-tmp", 0)) n -= strlen(".maxpack-tmp");   // the window's temporary name
    if (!ends_with(base, n, ext, 1)) return 0;
    n -= strlen(ext);
    return n >= 1 && n <= stem_max;
}

int mp_maximg_plan_ok(const mp_pack_plan *p, mp_err *e) {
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
    return 0;
}

static int cmp_bad(const void *a, const void *b) {
    return strcmp(((const mp_exfat_bad *)a)->path, ((const mp_exfat_bad *)b)->path);
}

int mp_maximg_refuse_names(mp_exfat_bad *bad, size_t nbad, const char *kind, mp_err *e) {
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
    mp_err_set(e, "%zu name%s %s image cannot hold: %s%s", nbad, nbad == 1 ? "" : "s", kind, list, more);
    return -1;
}

int mp_maximg_check_names(const mp_pack_plan *p, mp_maximg_names_fn check, const char *kind, mp_err *e) {
    size_t n = p->nfiles + p->volumes_max;
    const char **paths = malloc((n ? n : 1) * sizeof *paths);
    char (*vols)[24] = malloc((p->volumes_max ? p->volumes_max : 1) * sizeof *vols);
    int rc = -1;
    if (!paths || !vols) {
        mp_err_set(e, "out of memory");
        goto done;
    }
    for (size_t i = 0; i < p->nfiles; i++) paths[i] = p->files[i].path;
    for (uint32_t v = 0; v < p->volumes_max; v++) {
        snprintf(vols[v], sizeof vols[v], "ampr_zstd-%03u.pak", v);
        paths[p->nfiles + v] = vols[v];
    }
    mp_exfat_bad *bad = NULL;
    size_t nbad = 0;
    if (check(paths, n, &bad, &nbad, e) != 0) goto done;
    rc = nbad ? (mp_maximg_refuse_names(bad, nbad, kind, e), 1) : 0;
    mp_exfat_bad_free(bad, nbad);
done:
    free(paths);
    free(vols);
    return rc;
}

static int same_name(const char *a, const char *b, int fold) {
    if (!fold) return strcmp(a, b) == 0;
    for (;; a++, b++) {
        int x = (unsigned char)*a, y = (unsigned char)*b;
        if (x >= 'A' && x <= 'Z') x += 32;
        if (y >= 'A' && y <= 'Z') y += 32;
        if (x != y) return 0;
        if (!x) return 1;
    }
}

int mp_maximg_check_game(const mp_pack_plan *p, int fold, mp_err *e) {
    int eboot = 0, param = 0;
    for (size_t i = 0; i < p->nfiles; i++) {
        eboot |= same_name(p->files[i].path, "eboot.bin", fold);
        param |= same_name(p->files[i].path, "sce_sys/param.json", fold);
    }
    if (eboot && param) return 0;
    if (!eboot && !param)
        mp_err_set(e, "not a game: it has neither eboot.bin nor sce_sys/param.json");
    else
        mp_err_set(e, "not a game: it has no %s", eboot ? "sce_sys/param.json" : "eboot.bin");
    return -1;
}

static int cmp_stored_path(const void *key, const void *rec) {
    return strcmp((const char *)key, ((const mp_sums_stored *)rec)->path);
}

int mp_maximg_plan_checks(int *planned, const mp_pack_plan *p, mp_maximg_names_fn check, const char *kind, int fold,
                          const char **code, mp_err *e) {
    if (*planned) {
        mp_err_set(e, "the image is planned already");
        return -1;
    }
    *planned = 1;
    if (mp_maximg_plan_ok(p, e) != 0) return -1;
    int r = mp_maximg_check_names(p, check, kind, e);
    if (r != 0) {
        if (r > 0) *code = "bad_names";
        return -1;
    }
    if (mp_maximg_check_game(p, fold, e) != 0) {
        *code = "not_a_game";
        return -1;
    }
    return 0;
}

int mp_maximg_sums_text(const mp_pack_manifest *m, const mp_sums_stored *st, size_t nfiles, size_t nvol,
                        char **text, size_t *len, mp_err *e) {
    *text = NULL;
    *len = 0;
    // every loose original is in the image with its bytes
    for (size_t i = 0; i < m->n; i++) {
        const mp_manifest_entry *o = &m->v[i];
        if (o->flags & (MP_MANIFEST_PACKED | MP_MANIFEST_REPLACED)) continue;
        const mp_sums_stored *f = o->path && nfiles ? bsearch(o->path, st, nfiles, sizeof *st, cmp_stored_path) : NULL;
        if (!f || f->size != o->size || memcmp(f->sha, o->sha, 32) != 0) {
            mp_err_set(e, "the image lacks the loose file %s", o->path ? o->path : "");
            return -1;
        }
    }
    mp_sums s;
    memset(&s, 0, sizeof s);
    s.man = *m;
    if (!nvol) {   // an image without packs: level 0 and an archive_id of zeros, whatever the manifest says
        s.man.level = 0;
        memset(s.man.archive_id, 0, sizeof s.man.archive_id);
    }
    s.stored = (mp_sums_stored *)st;
    s.nstored = nfiles + nvol;
    return mp_sums_write(&s, text, len, e);
}

int mp_maximg_read_back(const char *path, int (*layout)(const char *path, mp_err *e),
                        int (*quick)(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                                     mp_qv_report *report, mp_err *e),
                        const mp_qv_progress *progress, const mp_qv_cancel *cancel, const char **code, mp_err *e) {
    mp_err ve = {{0}};
    int vr = layout(path, &ve);
    if (vr == 0 && quick) {
        mp_qv_report rep;
        vr = quick(path, progress, cancel, &rep, &ve);
        if (vr == MP_QV_CHECKED && !rep.ok && rep.nlisted) {
            char buf[600];
            snprintf(buf, sizeof buf, "%s: %s%s", rep.bad[0].path, rep.bad[0].why, rep.nbad > 1 ? " and more" : "");
            snprintf(ve.msg, sizeof ve.msg, "%s", buf);
        }
        int cancelled = vr == MP_QV_CANCELLED;
        vr = vr == MP_QV_CHECKED && rep.ok ? 0 : -1;
        mp_qv_report_free(&rep);
        if (cancelled) {   // a cancel, as any pack's: no image, and no word that it was bad
            mp_err_set(e, "cancelled");
            return -1;
        }
    }
    if (vr != 0) {
        mp_err_set(e, "the image does not read back as it was written: %s: %s", path,
                   ve.msg[0] ? ve.msg : "it does not match maxpack.sums");
        *code = "verify_failed";
        return -1;
    }
    return 0;
}

int mp_maximg_volumes_room(uint64_t *used, uint64_t max, uint64_t n, mp_err *e) {
    if (n > max - *used) {
        mp_err_set(e, "the volumes are larger than planned (%llu bytes at most)", (unsigned long long)max);
        return -1;
    }
    *used += n;
    return 0;
}
