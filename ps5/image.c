/* The console's read of a game image for src/image/probe.rs, without mounting it, of the four kinds MaxPack plays:
 * an .exfat (exFAT), an .ffpkg (UFS2), an .ffpfs (PFS) and an .ffpfsc (a PFS container holding one exFAT, UFS2 or
 * PFS image). The MaxPack engine's reader (mp_source_open, vendor/maxpack src/core/mp_source.h) lists the image's
 * files (for a container, those of the image inside it) and reads one of them, so the scan learns the game folder,
 * its param.json and how it is packed before anything is attached. C does the calls so Rust never mirrors the layout of mp_err or mp_entry. Each function is one call
 * of the engine's public reader; there is no global state, and a handle is used by one thread at a time. */
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

#include "mp_source.h"

typedef struct mp_source maxpack_image;

/* The engine's reason in err, NUL-terminated and cut to errlen. */
static void set_err(char *err, size_t errlen, const char *msg) {
    if (err && errlen) snprintf(err, errlen, "%s", msg && msg[0] ? msg : "the engine gave no reason");
}

/* Opens the image at path (mp_source_open: its kind by its signature, then its whole file list: the engine's exFAT
 * reader for an .exfat, its UFS2 reader for an .ffpkg, its PFS reader for an .ffpfs, and for an .ffpfsc its PFS
 * reader, then the reader of the image inside), or NULL with the engine's reason in err. The caller has checked the
 * image first, an .exfat's boot sector (maxpack_logic::images::boot_check), an .ffpkg's UFS2 superblock
 * (maxpack_logic::images::ufs2_check) or the PFS header of an .ffpfs or .ffpfsc (maxpack_logic::images::pfs_check),
 * so a renamed package is never decrypted and a huge FAT never loaded. */
maxpack_image *maxpack_image_open(const char *path, char *err, size_t errlen) {
    mp_source *s = NULL;
    mp_err e = {{0}};
    if (mp_source_open(path, &s, &e) != 0) {
        set_err(err, errlen, e.msg);
        return NULL;
    }
    return s;
}

/* What the engine read it as (mp_source_kind_name): "exfat" for an exFAT image, "ufs2" for a UFS2 one, "pfs" for a
 * PFS one and "pfsc" for a PFS container holding another image. */
const char *maxpack_image_kind(const maxpack_image *im) { return mp_source_kind_name(im); }

/* For a container ("pfsc"), the kind of the image inside it that holds the files (mp_source_inner_name: "exfat",
 * "ufs2" or "pfs", the innermost when they nest); "" for any other image. */
const char *maxpack_image_inner(const maxpack_image *im) {
    const char *inner = mp_source_inner_name(im);
    return inner ? inner : "";
}

/* How many PFS containers wrap the image whose files these are (mp_source_levels): 0 for an image that is not a
 * container, else 1 or more. */
int maxpack_image_levels(const maxpack_image *im) { return mp_source_levels(im); }

/* The number of files (folders are not entries). */
size_t maxpack_image_count(const maxpack_image *im) { return mp_source_count(im); }

/* File i's path, UTF-8 and relative to the image root ('/' between folders, no leading slash), with its size
 * in *size; the files are in strcmp order of their paths. NULL (and 0) when i is out of range. The path lives
 * as long as the handle. */
const char *maxpack_image_entry(const maxpack_image *im, size_t i, uint64_t *size) {
    const mp_entry *en = mp_source_entry(im, i);
    if (size) *size = en ? en->size : 0;
    return en ? en->path : NULL;
}

/* The first len bytes of file i (at most its size) into buf: 0, or -1 with the engine's reason in err. */
int maxpack_image_read(maxpack_image *im, size_t i, void *buf, size_t len, char *err, size_t errlen) {
    mp_err e = {{0}};
    if (mp_source_read(im, i, 0, buf, len, &e) != 0) {
        set_err(err, errlen, e.msg);
        return -1;
    }
    return 0;
}

/* Closes the image and frees its file list; NULL does nothing. */
void maxpack_image_close(maxpack_image *im) { mp_source_close(im); }
