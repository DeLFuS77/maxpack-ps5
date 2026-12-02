// SPDX-License-Identifier: GPL-3.0-or-later
// The list of refused names and the tree of paths the image writers' name checks share.
#include "mp_name_tree.h"

#include <stdlib.h>
#include <string.h>

int mp_nt_bad_add(mp_nt_bad *b, const char *src, size_t plen, const char *why) {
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

static int cmp_bad(const void *a, const void *b) {
    return strcmp(((const mp_exfat_bad *)a)->path, ((const mp_exfat_bad *)b)->path);
}

void mp_nt_bad_take(mp_nt_bad *b, mp_exfat_bad **bad, size_t *nbad) {
    if (b->n) qsort(b->v, b->n, sizeof *b->v, cmp_bad);
    *bad = b->n ? b->v : NULL;
    *nbad = b->n;
    if (!b->n) free(b->v);
    b->v = NULL;
    b->n = b->cap = 0;
}

static int cmp_paths(const void *a, const void *b) {
    return strcmp(*(const char *const *)a, *(const char *const *)b);
}

void mp_nt_sort_paths(const char **paths, size_t n) {
    if (n) qsort(paths, n, sizeof *paths, cmp_paths);
}

int mp_nt_build(const char *const *paths, size_t n, mp_nt_node **nodes_out, size_t *nn_out) {
    mp_nt_node *nodes = NULL;
    size_t nn = 0, ncap = 0;
    *nodes_out = NULL;
    *nn_out = 0;
    // A folder's paths are next to each other in strcmp order, so the folders of the previous
    // path that this one shares are found on a stack.
    uint32_t stack[MP_NT_MAX_DEPTH + 1];
    size_t stack_len = 0;
    for (size_t gi = 0; gi < n; gi++) {
        const char *p = paths[gi];
        size_t len = strlen(p);
        size_t cs[MP_NT_MAX_DEPTH + 2], ce[MP_NT_MAX_DEPTH + 2], m = 0, st = 0;
        for (size_t i = 0; i <= len; i++) {
            if (i < len && p[i] != '/') continue;
            cs[m] = st;
            ce[m] = i;
            m++;
            st = i + 1;
        }
        size_t k = 0;
        while (k < stack_len && k + 1 < m) {
            const mp_nt_node *sn = &nodes[stack[k] - 1];
            if (sn->nlen == ce[k] - cs[k] && memcmp(mp_nt_name(sn), p + cs[k], sn->nlen) == 0)
                k++;
            else
                break;
        }
        stack_len = k;
        for (size_t d = k; d < m; d++) {
            if (nn == ncap) {
                size_t nc = ncap ? ncap * 2 : 64;
                mp_nt_node *nv = (mp_nt_node *)realloc(nodes, nc * sizeof *nv);
                if (!nv) {
                    free(nodes);
                    return -1;
                }
                nodes = nv;
                ncap = nc;
            }
            mp_nt_node *nd = &nodes[nn];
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
    *nodes_out = nodes;
    *nn_out = nn;
    return 0;
}

size_t mp_nt_level(mp_nt_node *nodes, size_t nn, uint32_t depth, mp_nt_node **cand) {
    size_t nc = 0;
    for (size_t i = 0; i < nn; i++) {
        mp_nt_node *nd = &nodes[i];
        if (nd->depth != depth || nd->dead) continue;
        if (nd->parent && nodes[nd->parent - 1].dead) {
            nd->dead = 1;
            continue;
        }
        cand[nc++] = nd;
    }
    return nc;
}

void mp_nt_free(mp_nt_node *nodes, size_t nn) {
    if (!nodes) return;
    for (size_t i = 0; i < nn; i++) free(nodes[i].key);
    free(nodes);
}
