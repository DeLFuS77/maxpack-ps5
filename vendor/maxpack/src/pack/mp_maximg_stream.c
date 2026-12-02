// SPDX-License-Identifier: GPL-3.0-or-later
// Files and volumes written forward into an image, each one contiguous from the next free unit (see mp_maximg.h):
// the part of a packing output the .exfat and .ffpfs writers share. Built by MaxPack for the console too: no global
// state and no OS call outside mp_platform.h.
#include "mp_maximg.h"
#include "mp_zpk.h"

enum { CUR_NONE, CUR_FILE, CUR_SKIP, CUR_VOLUME };

static uint64_t units_of(const mp_maximg_stream *s, uint64_t bytes) {
    uint64_t u = bytes / s->unit + (bytes % s->unit != 0);
    return u || !s->empty_unit ? u : 1;
}

uint64_t mp_maximg_stream_at(const mp_maximg_stream *s, uint64_t u) { return s->base + (u - s->base_unit) * s->unit; }

// The file cut longer up to where unit u starts.
static int start_at(mp_maximg_stream *s, uint64_t u, mp_err *e) {
    uint64_t at = mp_maximg_stream_at(s, u);
    return mp_wfile_size(s->f) < at ? mp_wfile_truncate(s->f, at, e) : 0;
}

int mp_maximg_stream_ready(const mp_maximg_stream *s, mp_err *e) {
    if (!s->f) {
        mp_err_set(e, "the image is not planned");
        return -1;
    }
    if (s->cur != CUR_NONE) {
        mp_err_set(e, "a file of the image is not finished");
        return -1;
    }
    return 0;
}

void mp_maximg_stream_skip(mp_maximg_stream *s) { s->cur = CUR_SKIP; }

int mp_maximg_stream_begin(mp_maximg_stream *s, const char *path, uint64_t size, uint64_t *first, mp_err *e) {
    int unit = size || s->empty_unit;
    if (unit && start_at(s, s->next, e) != 0) return -1;
    *first = unit ? s->next : 0;
    s->path = path;
    s->size = size;
    s->got = 0;
    mp_sha256_init(&s->sha);
    s->cur = CUR_FILE;
    return 0;
}

int mp_maximg_stream_write(mp_maximg_stream *s, const void *p, size_t n, mp_err *e) {
    if (s->cur == CUR_SKIP) return 0;
    if (s->cur != CUR_FILE) {
        mp_err_set(e, "no file of the image is open");
        return -1;
    }
    if (n > s->size - s->got) {
        mp_err_set(e, "%s has more bytes than its size (%llu)", s->path, (unsigned long long)s->size);
        return -1;
    }
    mp_sha256_update(&s->sha, p, n);
    if (mp_wfile_write(s->f, p, n, e) != 0) return -1;
    s->got += n;
    return 0;
}

int mp_maximg_stream_end(mp_maximg_stream *s, uint8_t sha[32], mp_err *e) {
    if (s->cur == CUR_SKIP) {
        s->cur = CUR_NONE;
        return 1;
    }
    if (s->cur != CUR_FILE) {
        mp_err_set(e, "no file of the image is open");
        return -1;
    }
    if (s->got != s->size) {
        mp_err_set(e, "%s: %llu bytes of %llu", s->path, (unsigned long long)s->got, (unsigned long long)s->size);
        return -1;
    }
    mp_sha256_final(&s->sha, sha);
    s->next += units_of(s, s->size);
    s->cur = CUR_NONE;
    return 0;
}

int mp_maximg_stream_vol_begin(mp_maximg_stream *s, uint32_t vol, uint64_t *first, mp_err *e) {
    if (mp_maximg_stream_ready(s, e) != 0) return -1;
    if (vol >= s->volumes_max) {
        mp_err_set(e, "the packs have more volumes than planned (%u)", s->volumes_max);
        return -1;
    }
    if (vol != s->nvol) {
        mp_err_set(e, "volume %u comes after %u volumes", vol, s->nvol);
        return -1;
    }
    if (mp_maximg_volumes_room(&s->volume_bytes, s->volume_bytes_max, MP_ZPK_VOL_HEADER, e) != 0) return -1;
    *first = s->next;
    s->got = MP_ZPK_VOL_HEADER;
    // the header is fixed up at the end: room for it, and the SHA-256 is of what follows it
    if (mp_wfile_truncate(s->f, mp_maximg_stream_at(s, s->next) + MP_ZPK_VOL_HEADER, e) != 0) return -1;
    mp_sha256_init(&s->sha);
    s->cur = CUR_VOLUME;
    return 0;
}

int mp_maximg_stream_vol_write(mp_maximg_stream *s, const void *p, size_t n, mp_err *e) {
    if (s->cur != CUR_VOLUME) {
        mp_err_set(e, "no volume of the image is open");
        return -1;
    }
    if (mp_maximg_volumes_room(&s->volume_bytes, s->volume_bytes_max, n, e) != 0) return -1;
    mp_sha256_update(&s->sha, p, n);
    if (mp_wfile_write(s->f, p, n, e) != 0) return -1;
    s->got += n;
    return 0;
}

int mp_maximg_stream_vol_end(mp_maximg_stream *s, uint32_t vol, uint8_t sha[32], uint64_t *size, mp_err *e) {
    if (s->cur != CUR_VOLUME || vol != s->nvol) {
        mp_err_set(e, "volume %u of the image is not open", vol);
        return -1;
    }
    mp_sha256_final(&s->sha, sha);
    *size = s->got;
    s->next += units_of(s, s->got);
    s->nvol++;
    s->cur = CUR_NONE;
    return 0;
}
