// SPDX-License-Identifier: GPL-3.0-or-later
// The geometry of a MaxPack .exfat image, the rule for its file name and the check of its layout
// (docs/exfat-image.md). MaxPack for the console builds this file too: no global state and no OS call
// outside mp_platform.h. Written from Microsoft's published exFAT specification.
#include "mp_exfat.h"

#include <stdlib.h>
#include <string.h>

#include "mp_exfat_fmt.h"
#include "mp_platform.h"

#define SECTOR 512u
#define BOOT_REGION (12u * SECTOR)     // one boot region: the boot sector and 11 more
#define FAT_OFFSET 128u                // sectors
#define CLUSTER_SECTORS (MP_EXFAT_CLUSTER / SECTOR)
#define CLUSTERS_MAX 0xFFFFFFF5u

static uint16_t rd16(const uint8_t *p) { return (uint16_t)(p[0] | p[1] << 8); }
static uint32_t rd32(const uint8_t *p) {
    return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}
static uint64_t rd64(const uint8_t *p) { return (uint64_t)rd32(p) | (uint64_t)rd32(p + 4) << 32; }

void mp_exfat_geometry(uint64_t clusters, mp_exfat_geom *g) {
    // the least b with b * per >= clusters + b, that is b * (per - 1) >= clusters
    const uint64_t per = (uint64_t)MP_EXFAT_CLUSTER * 8;
    uint64_t b = clusters / (per - 1) + (clusters % (per - 1) != 0);
    if (b == 0) b = 1;
    uint64_t count = clusters + b;
    uint64_t fat_bytes = (count + 2) * 4;
    uint64_t sectors = fat_bytes / SECTOR + (fat_bytes % SECTOR != 0);
    sectors = (sectors + FAT_OFFSET - 1) / FAT_OFFSET * FAT_OFFSET;
    // past what a volume can have the values only have to be too large: they saturate
    if (sectors > UINT32_MAX - FAT_OFFSET) sectors = (UINT32_MAX - FAT_OFFSET) / FAT_OFFSET * FAT_OFFSET;
    g->bitmap_clusters = b > UINT32_MAX ? UINT32_MAX : (uint32_t)b;
    g->count_max = count;
    g->fat_sectors = (uint32_t)sectors;
    g->heap_sector = FAT_OFFSET + (uint32_t)sectors;
}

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

int mp_exfat_image_name_ok(const char *path) {
    if (!path) return 0;
    const char *base = path;
    for (const char *p = path; *p; p++)
        if (*p == '/' || *p == '\\') base = p + 1;
    size_t n = strlen(base);
    if (ends_with(base, n, ".maxpack-tmp", 0)) n -= strlen(".maxpack-tmp");   // the window's temporary name
    if (!ends_with(base, n, ".exfat", 1)) return 0;
    n -= strlen(".exfat");
    return n >= 1 && n <= MP_EXFAT_STEM_MAX;
}

static int bad(mp_err *e, const char *path, const char *why) {
    mp_err_set(e, "%s: invalid exFAT layout (%s)", path, why);
    return -1;
}

static int read_exact(mp_file *f, void *buf, size_t n, uint64_t off, const char *path, mp_err *e) {
    size_t got = 0;
    if (mp_file_pread(f, buf, n, off, &got, e) != 0) return -1;
    if (got != n) return bad(e, path, "the file is cut short");
    return 0;
}

int mp_exfat_check_layout(const char *path, mp_exfat_layout *l, mp_err *e) {
    memset(l, 0, sizeof *l);
    mp_file *f = NULL;
    uint8_t *b = NULL, *root = NULL, *up = NULL;
    int rc = -1;
    uint64_t size = 0;
    if (mp_file_open_read(path, &f, e) != 0) return -1;
    if (mp_file_size(f, &size, e) != 0) goto done;
    b = malloc(2 * BOOT_REGION);
    root = malloc(MP_EXFAT_CLUSTER);
    up = malloc(MP_EXFAT_UPCASE_LEN);
    if (!b || !root || !up) {
        mp_err_set(e, "out of memory");
        goto done;
    }
    if (size < 2 * BOOT_REGION) {
        bad(e, path, "the file is cut short");
        goto done;
    }
    if (read_exact(f, b, 2 * BOOT_REGION, 0, path, e) != 0) goto done;

    // the boot sector
    uint64_t vol_len = rd64(b + 72);
    uint32_t fat_off = rd32(b + 80), fat_len = rd32(b + 84), heap = rd32(b + 88), count = rd32(b + 92),
             rootc = rd32(b + 96);
    const char *why = NULL;
    if (b[0] != 0xEB || b[1] != 0x76 || b[2] != 0x90 || memcmp(b + 3, "EXFAT   ", 8) != 0 || b[510] != 0x55 ||
        b[511] != 0xAA)
        why = "signature";
    else if (rd64(b + 64) != 0)
        why = "partition offset";
    else if (b[108] != 9 || b[109] != 7)
        why = "sector or cluster size";
    else if (b[110] != 1)
        why = "FAT count";
    else if (fat_off != FAT_OFFSET)
        why = "FAT offset";
    else if (fat_len == 0 || fat_len % FAT_OFFSET != 0)
        why = "FAT length";
    else if ((uint64_t)heap != (uint64_t)FAT_OFFSET + fat_len)
        why = "cluster heap offset";
    else if (vol_len > UINT64_MAX / SECTOR || vol_len * SECTOR != size)
        why = "volume length";
    else if (size % MP_EXFAT_CLUSTER != 0)
        why = "size";
    else if (rd16(b + 106) != 0)
        why = "volume flags";
    else if (count == 0 || count > CLUSTERS_MAX || (uint64_t)heap + (uint64_t)count * CLUSTER_SECTORS != vol_len ||
             (uint64_t)fat_len * SECTOR < ((uint64_t)count + 2) * 4)
        why = "cluster count";
    else if (rootc < 2 || rootc > count + 1u)
        why = "root cluster";
    if (why) {
        bad(e, path, why);
        goto done;
    }
    uint32_t sum = mp_exfat_boot_checksum(b, 11 * SECTOR);
    for (unsigned i = 0; i < SECTOR / 4; i++)
        if (rd32(b + 11 * SECTOR + 4 * i) != sum) {
            bad(e, path, "boot checksum");
            goto done;
        }
    if (memcmp(b, b + BOOT_REGION, BOOT_REGION) != 0) {
        bad(e, path, "backup boot region");
        goto done;
    }

    // the root's first cluster: the label, the bitmap and the up-case table
    uint64_t heap_off = (uint64_t)heap * SECTOR;
    if (read_exact(f, root, MP_EXFAT_CLUSTER, heap_off + ((uint64_t)rootc - 2) * MP_EXFAT_CLUSTER, path, e) != 0)
        goto done;
    uint32_t bm_first = 0, up_first = 0, up_sum = 0;
    uint64_t bm_len = 0, up_len = 0;
    int have_bm = 0, have_up = 0;
    for (size_t i = 0; i + 32 <= MP_EXFAT_CLUSTER && root[i]; i += 32) {
        const uint8_t *d = root + i;
        if (d[0] == 0x83 && d[1] <= 11) {
            for (unsigned k = 0; k < d[1]; k++) {
                uint16_t u = rd16(d + 2 + 2 * k);
                l->label[k] = u >= 0x20 && u < 0x7F ? (char)u : '?';
            }
            l->label[d[1]] = 0;
        } else if (d[0] == 0x81 && !(d[1] & 1) && !have_bm) {
            have_bm = 1;
            bm_first = rd32(d + 20);
            bm_len = rd64(d + 24);
        } else if (d[0] == 0x82 && !have_up) {
            have_up = 1;
            up_sum = rd32(d + 4);
            up_first = rd32(d + 20);
            up_len = rd64(d + 24);
        }
    }
    uint64_t bm_want = ((uint64_t)count + 7) / 8;
    uint64_t bm_clusters = (bm_len + MP_EXFAT_CLUSTER - 1) / MP_EXFAT_CLUSTER;
    if (!have_bm || bm_len != bm_want || bm_first < 2 || (uint64_t)bm_first + bm_clusters - 1 > (uint64_t)count + 1) {
        bad(e, path, "allocation bitmap");
        goto done;
    }
    if (!have_up || up_len != MP_EXFAT_UPCASE_LEN || up_sum != MP_EXFAT_UPCASE_SUM || up_first < 2 ||
        up_first > count + 1u) {
        bad(e, path, "up-case table");
        goto done;
    }
    if (read_exact(f, up, MP_EXFAT_UPCASE_LEN, heap_off + ((uint64_t)up_first - 2) * MP_EXFAT_CLUSTER, path, e) != 0)
        goto done;
    if (memcmp(up, mp_exfat_upcase_table(), MP_EXFAT_UPCASE_LEN) != 0 ||
        mp_exfat_table_checksum(up, MP_EXFAT_UPCASE_LEN) != MP_EXFAT_UPCASE_SUM) {
        bad(e, path, "up-case table");
        goto done;
    }
    l->size = size;
    l->cluster_count = count;
    l->bitmap_len = bm_len;
    l->fat_sectors = fat_len;
    l->heap_sector = heap;
    l->bitmap_cluster = bm_first;
    l->upcase_cluster = up_first;
    l->root_cluster = rootc;
    rc = 0;
done:
    if (rc != 0) memset(l, 0, sizeof *l);
    free(b);
    free(root);
    free(up);
    mp_file_close(f);
    return rc;
}
