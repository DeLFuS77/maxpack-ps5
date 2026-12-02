// SPDX-License-Identifier: GPL-3.0-or-later
// What the .exfat and .ffpkg writers and name rules share: an image's file name, the plan an image takes, and
// the message of the names it refuses. Built by MaxPack for the console too: no global state and no OS call
// outside mp_platform.h.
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
