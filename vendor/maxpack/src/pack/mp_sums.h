// SPDX-License-Identifier: GPL-3.0-or-later
// maxpack.sums: the file inside every MaxPack .exfat image that lists the SHA-256 of each stored file and
// of each file of the original dump. Its format is in docs/exfat-image.md. MaxPack for the console reads
// it too, so this code has no global state and no OS call outside mp_platform.h.
#ifndef MP_SUMS_H
#define MP_SUMS_H

#include <stddef.h>
#include <stdint.h>

#include "mp_pack.h"
#include "mp_source.h"

#define MP_SUMS_VERSION 1
#define MP_SUMS_MAX (256u << 20)   // a reader refuses a bigger file

enum { MP_SUMS_FILE = 0, MP_SUMS_VOLUME = 1 };

typedef struct {
    char *path;
    uint64_t size;
    int64_t mtime;      // Unix seconds as given to the image writer (before the exFAT clamp)
    uint8_t sha[32];    // MP_SUMS_VOLUME: of the bytes from 64 on (the header is checked by its fields)
    int kind;           // MP_SUMS_FILE or MP_SUMS_VOLUME
} mp_sums_stored;

typedef struct {
    mp_pack_manifest man;   // the originals in man.v (flags 0 = loose), with title, level and archive_id
    mp_sums_stored *stored; // every file of the image but maxpack.sums
    size_t nstored;
} mp_sums;

// The text of s, in a buffer from malloc. It sorts copies, never its input (s may point at paths the
// caller owns). Control characters of the title go out as spaces. -1 if a path has a TAB, LF or CR, is
// empty or repeats, a flag is unknown, or the text would pass MP_SUMS_MAX.
int mp_sums_write(const mp_sums *s, char **out, size_t *len, mp_err *e);
// Reads n bytes of text. 0 and out filled (free it with mp_sums_free); else -1 with the reason in e
// ("a newer MaxPack wrote it", "damaged", "cut short"), out empty. Refuses n over MP_SUMS_MAX unread.
int mp_sums_parse(const char *p, size_t n, mp_sums *out, mp_err *e);
void mp_sums_free(mp_sums *s);
// The index of the stored record with that path, or -1.
long mp_sums_find(const mp_sums *s, const char *path);
// The most bytes mp_sums_write gives for that many records with that many path bytes.
uint64_t mp_sums_size_max(size_t nstored, uint64_t stored_path_bytes, size_t noriginals,
                          uint64_t original_path_bytes);
// Reads maxpack.sums out of an image. 0 and out filled; 1 when the image has none; -1 when it cannot
// be read or is damaged.
int mp_sums_read(mp_source *img, mp_sums *out, mp_err *e);

#endif
