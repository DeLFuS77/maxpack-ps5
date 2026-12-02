// SPDX-License-Identifier: GPL-3.0-or-later
// What the name checks of the image writers (mp_exfat_check_names, mp_ufs2_check_names,
// mp_pfs_check_names) share: the list of refused names, and the tree of folders and files that
// their paths imply, walked one folder level at a time. Internal to src/core.
// No global state and no OS call outside mp_platform.h.
#ifndef MP_NAME_TREE_H
#define MP_NAME_TREE_H

#include <stddef.h>
#include <stdint.h>

#include "mp_exfat_fmt.h"

#define MP_NT_MAX_DEPTH 64u  // the most folder levels a path given to mp_nt_build may have

typedef struct {
    const char *src;  // the input path this node comes from
    size_t plen;      // the node's path is src[0..plen)
    size_t nlen;      // the node's name is the last nlen bytes of that
    uint32_t parent;  // index + 1 of the parent folder, 0 for the root
    uint32_t depth;   // 1 for the root's children
    int dir;
    int dead;         // refused, or under a refused folder
    uint32_t nkey;    // a format's own sort key of the name (exFAT's up-cased UTF-16); 0, NULL
    uint16_t *key;    //   when the format has none; freed by mp_nt_free
} mp_nt_node;

static inline const char *mp_nt_name(const mp_nt_node *n) { return n->src + n->plen - n->nlen; }

typedef struct {
    mp_exfat_bad *v;
    size_t n, cap;
} mp_nt_bad;

// Lists src[0..plen) with the static code why; src NULL lists the root as "/". 0, or -1 when out
// of memory.
int mp_nt_bad_add(mp_nt_bad *b, const char *src, size_t plen, const char *why);
// Hands the list over in strcmp order of path (*bad NULL when empty); b is empty after.
void mp_nt_bad_take(mp_nt_bad *b, mp_exfat_bad **bad, size_t *nbad);

// Sorts paths in strcmp order.
void mp_nt_sort_paths(const char **paths, size_t n);

// The nodes of the folders and files of paths (in strcmp order, each of at most
// MP_NT_MAX_DEPTH + 1 non-empty names): one node per folder however many paths it holds, one per
// path. The nodes point into the paths. 0, or -1 when out of memory (*nodes NULL).
int mp_nt_build(const char *const *paths, size_t n, mp_nt_node **nodes, size_t *nn);

// The nodes of one depth that are not dead into cand; a node whose parent is dead is marked dead
// and left out. Returns how many.
size_t mp_nt_level(mp_nt_node *nodes, size_t nn, uint32_t depth, mp_nt_node **cand);

void mp_nt_free(mp_nt_node *nodes, size_t nn);  // nodes may be NULL

#endif
