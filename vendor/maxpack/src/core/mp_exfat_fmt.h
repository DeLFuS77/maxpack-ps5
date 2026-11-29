// SPDX-License-Identifier: GPL-3.0-or-later
// exFAT format primitives the image writer and the console's reader share: the standard up-case
// table, the name hash, the checksums, the timestamps and the rules for the names an image refuses.
// No global state beyond the table expanded once, and no OS call outside mp_platform.h.
#ifndef MP_EXFAT_FMT_H
#define MP_EXFAT_FMT_H

#include <stddef.h>
#include <stdint.h>

#include "mp_err.h"

#define MP_EXFAT_UPCASE_LEN 5836u        // bytes of the standard up-case table (2918 little-endian units)
#define MP_EXFAT_UPCASE_SUM 0xE619D30Du  // its TableChecksum
#define MP_EXFAT_SUMS "maxpack.sums"     // the reserved file at the root of every image

// The standard up-case table, MP_EXFAT_UPCASE_LEN bytes, in its compressed on-disk form.
const uint8_t *mp_exfat_upcase_table(void);
// Upper case of one UTF-16 unit as that table defines it (the table expanded once).
uint16_t mp_exfat_upcase(uint16_t u);

// TableChecksum of the up-case table (32 bits: rotate right, add the byte).
uint32_t mp_exfat_table_checksum(const uint8_t *t, size_t n);
// NameHash of a name: over each up-cased unit, low byte then high byte.
uint16_t mp_exfat_name_hash(const uint16_t *units, size_t n);
// SetChecksum of a directory entry set of n bytes (16 bits), skipping bytes 2 and 3.
uint16_t mp_exfat_set_checksum(const uint8_t *set, size_t n);
// Boot checksum of the first 11 sectors (n = 11 * 512), skipping bytes 106, 107 and 112.
uint32_t mp_exfat_boot_checksum(const uint8_t *sectors, size_t n);

// Unix seconds (UTC) to the exFAT timestamp (date and time as one 32-bit field) and the 10 ms
// increment (100 for an odd second, else 0). Clamped to 1980-01-01 00:00:00 ... 2107-12-31 23:59:59.
void mp_exfat_time(int64_t unix_seconds, uint32_t *ts, uint8_t *ms10);

// UTF-8 to UTF-16 units. 0, or -1 for invalid UTF-8 (truncated, overlong, a surrogate, above
// U+10FFFF) or a name of more than 255 units. *n is the number of units written.
int mp_exfat_utf16(const char *name, size_t len, uint16_t out[255], size_t *n);

// A path (or folder) an image cannot hold. why is one of the static codes: "forbidden_char",
// "not_utf8", "too_long", "not_nfc", "replacement_char", "case_clash", "too_deep", "path_too_long",
// "file_and_folder", "folder_too_big", "reserved", "empty".
typedef struct {
    char *path;
    const char *why;
} mp_exfat_bad;

// Checks the names of the files in paths (UTF-8, '/' separated, relative; the folders are derived)
// all at once. 0 when it checked: *bad is an array of *nbad entries in strcmp order of path (NULL
// when there are none), to free with mp_exfat_bad_free; -1 when out of memory. A folder that cannot
// be held is listed by its own path (the root as "/"), and what is under it is not listed again.
int mp_exfat_check_names(const char *const *paths, size_t n, mp_exfat_bad **bad, size_t *nbad,
                         mp_err *e);
void mp_exfat_bad_free(mp_exfat_bad *bad, size_t n);

// 1 when the file starts like an exFAT volume (bytes 3-10 are "EXFAT   "), else 0.
int mp_exfat_is_image(const char *path);

#endif
