/* The console's verify of a .p5z and of an image (.exfat, .ffpkg, .ffpfs, .ffpfsc) for src/verify.rs and
 * src/receive.rs: the MaxPack engine's quick verify (mp_p5z_verify_quick, `maxpack verify --quick`; of an image,
 * mp_exfat_verify_quick, mp_ffpkg_verify_quick, mp_ffpfs_verify_quick, mp_ffpfsc_verify_quick), its report as JSON,
 * and its own full verify (mp_verify_p5z, what `maxpack verify` runs on the PC; of an image, mp_verify_exfat,
 * mp_verify_ffpkg, mp_verify_ffpfs, mp_verify_ffpfsc) with the engine's progress hook and cancel flag. Each kind has
 * its own entry points, and nothing here chooses by what the file holds. It also serves the check of a whole image:
 * its SHA-256, with the engine's SHA (mp_sha256_*). C does the calls so Rust
 * never mirrors the layout of mp_err, mp_qv_report, mp_verify_result, mp_progress_hook or mp_sha256. */
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_exfat.h"
#include "mp_ffpfs.h"
#include "mp_ffpkg.h"
#include "mp_hash.h"
#include "mp_pack.h"
#include "mp_parallel.h"
#include "mp_verify_quick.h"

typedef void (*maxpack_quick_progress)(void *ctx, uint64_t done, uint64_t total);
typedef int (*maxpack_quick_cancel)(void *ctx);

/* The length of s, at most max (a fixed buffer that may fill without a NUL). */
static size_t blen(const char *s, size_t max) {
    size_t n = 0;
    while (n < max && s[n]) n++;
    return n;
}

/* n bytes of src as lowercase hex at dst (2n characters and a NUL); the characters written. */
static size_t hex(char *dst, const uint8_t *src, size_t n) {
    static const char d[] = "0123456789abcdef";
    for (size_t i = 0; i < n; i++) {
        dst[2 * i] = d[src[i] >> 4];
        dst[2 * i + 1] = d[src[i] & 15];
    }
    dst[2 * n] = 0;
    return 2 * n;
}

/* A quick verify's outcome as JSON (src/verify.rs reads it: maxpack_logic::verify::parse_quick):
 * {"result":0,"ok":true|false,"bytes":N,"total":N,"nbad":N,"nlisted":N,"version":N,"volumes":N,"files":N,
 *  "bad":[{"kind":1|2,"volume":N,"path_hex":"...","expected":"<64 hex>","found":"<64 hex>"|"","why":"..."}]}
 * when it checked; {"result":-1,"error_hex":"..."} when it could not (the engine's message); {"result":-2} when
 * cancel said stop; {"result":-3} for an image without maxpack.sums (MP_QV_NOT_MAXPACK). Paths
 * and the message are hex, so any bytes in them survive. r is freed. malloc'd (maxpack_verify_free), NULL when out
 * of memory. */
static char *quick_json(int rc, mp_qv_report *r, const mp_err *e) {
    size_t listed = rc == MP_QV_CHECKED && r->bad ? r->nlisted : 0;
    size_t cap = 512 + 2 * sizeof e->msg + listed * (2 * sizeof r->bad[0].path + 4 * sizeof r->bad[0].expected + 192);
    char *out = malloc(cap);
    if (!out) {
        mp_qv_report_free(r);
        return NULL;
    }
    size_t len = 0;
    if (rc == MP_QV_CANCELLED) {
        snprintf(out, cap, "{\"result\":-2}");
    } else if (rc == MP_QV_NOT_MAXPACK) {
        snprintf(out, cap, "{\"result\":-3}");
    } else if (rc != MP_QV_CHECKED) {
        len += (size_t)snprintf(out, cap, "{\"result\":-1,\"error_hex\":\"");
        len += hex(out + len, (const uint8_t *)e->msg, blen(e->msg, sizeof e->msg));
        snprintf(out + len, cap - len, "\"}");
    } else {
        len += (size_t)snprintf(out, cap,
                                "{\"result\":0,\"ok\":%s,\"bytes\":%llu,\"total\":%llu,\"nbad\":%llu,\"nlisted\":%llu,"
                                "\"version\":%u,\"volumes\":%u,\"files\":%u,\"bad\":[",
                                r->ok ? "true" : "false", (unsigned long long)r->bytes, (unsigned long long)r->total,
                                (unsigned long long)r->nbad, (unsigned long long)listed, (unsigned)r->version,
                                (unsigned)r->volumes, (unsigned)r->files);
        for (size_t i = 0; i < listed; i++) {
            const mp_qv_bad *b = &r->bad[i];
            len += (size_t)snprintf(out + len, cap - len, "%s{\"kind\":%d,\"volume\":%u,\"path_hex\":\"", i ? "," : "",
                                    b->kind, (unsigned)b->volume);
            len += hex(out + len, (const uint8_t *)b->path, blen(b->path, sizeof b->path));
            len += (size_t)snprintf(out + len, cap - len, "\",\"expected\":\"");
            len += hex(out + len, b->expected, sizeof b->expected);
            len += (size_t)snprintf(out + len, cap - len, "\",\"found\":\"");
            if (b->has_found) len += hex(out + len, b->found, sizeof b->found);
            len += (size_t)snprintf(out + len, cap - len, "\",\"why\":\"");
            /* The engine's own words ("sha256", "header", "data", "read"): only letters, digits and _ go in. */
            for (size_t k = 0; k < sizeof b->why && b->why[k]; k++) {
                char c = b->why[k];
                if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_') out[len++] = c;
            }
            len += (size_t)snprintf(out + len, cap - len, "\"}");
        }
        snprintf(out + len, cap - len, "]}");
    }
    mp_qv_report_free(r);
    return out;
}

/* The engine's quick verify of the .p5z at p5z, as quick_json says. progress (NULL: none) gets the bytes read after
 * each piece (4 MiB at most) and once at the end; cancel (NULL: never) is asked before each piece; both get ctx. It
 * uses no global of the engine: no cancel flag, no progress hook. malloc'd (maxpack_verify_free), NULL when out of
 * memory. */
char *maxpack_verify_quick(const char *p5z, maxpack_quick_progress progress, maxpack_quick_cancel cancel, void *ctx) {
    mp_qv_progress pr = {progress, ctx};
    mp_qv_cancel ca = {cancel, ctx};
    mp_qv_report r;
    mp_err e = {{0}};
    int rc = mp_p5z_verify_quick(p5z, progress ? &pr : NULL, cancel ? &ca : NULL, &r, &e);
    return quick_json(rc, &r, &e);
}

typedef int (*quick_fn)(const char *, const mp_qv_progress *, const mp_qv_cancel *, mp_qv_report *, mp_err *);

/* An image's quick verify by its kind's engine entry point (fn), as quick_json says: each file maxpack.sums lists
 * against its SHA-256, read without mounting the image, then the files it does not list; {"result":-3} for an image
 * without maxpack.sums. progress, cancel and ctx as maxpack_verify_quick's; no global of the engine. */
static char *quick_image(quick_fn fn, const char *path, maxpack_quick_progress progress, maxpack_quick_cancel cancel,
                         void *ctx) {
    mp_qv_progress pr = {progress, ctx};
    mp_qv_cancel ca = {cancel, ctx};
    mp_qv_report r;
    mp_err e = {{0}};
    int rc = fn(path, progress ? &pr : NULL, cancel ? &ca : NULL, &r, &e);
    return quick_json(rc, &r, &e);
}

/* The quick verify of the .exfat at path (mp_exfat_verify_quick, through the engine's exFAT reader). */
char *maxpack_verify_quick_exfat(const char *path, maxpack_quick_progress progress, maxpack_quick_cancel cancel,
                                 void *ctx) {
    return quick_image(mp_exfat_verify_quick, path, progress, cancel, ctx);
}

/* The quick verify of the .ffpkg at path (mp_ffpkg_verify_quick, through the engine's UFS2 reader). */
char *maxpack_verify_quick_ffpkg(const char *path, maxpack_quick_progress progress, maxpack_quick_cancel cancel,
                                 void *ctx) {
    return quick_image(mp_ffpkg_verify_quick, path, progress, cancel, ctx);
}

/* The quick verify of the .ffpfs at path (mp_ffpfs_verify_quick, through the engine's PFS reader). */
char *maxpack_verify_quick_ffpfs(const char *path, maxpack_quick_progress progress, maxpack_quick_cancel cancel,
                                 void *ctx) {
    return quick_image(mp_ffpfs_verify_quick, path, progress, cancel, ctx);
}

/* The quick verify of the .ffpfsc at path (mp_ffpfsc_verify_quick: the PFS reader through the container, then the
 * image inside it). */
char *maxpack_verify_quick_ffpfsc(const char *path, maxpack_quick_progress progress, maxpack_quick_cancel cancel,
                                  void *ctx) {
    return quick_image(mp_ffpfsc_verify_quick, path, progress, cancel, ctx);
}

void maxpack_verify_free(char *p) { free(p); }

/* The pieces maxpack_sha256_file reads, as the quick verify's. */
#define SHA_PIECE ((size_t)4 << 20)

/* The SHA-256 of the whole file at path, which must be exactly size bytes, read in 4 MiB pieces with the engine's
 * SHA (mp_sha256_*). Returns 0 with 64 lowercase hex digits and a NUL in hex; -1 with the reason in err (open, read,
 * another size, out of memory); -2 when cancel said stop. progress and cancel as maxpack_verify_quick's. No engine global. */
int maxpack_sha256_file(const char *path, uint64_t size, maxpack_quick_progress progress, maxpack_quick_cancel cancel,
                        void *ctx, char hex[65], char *err, size_t errlen) {
    if (hex) hex[0] = 0;
    if (err && errlen) err[0] = 0;
    FILE *f = fopen(path, "rb");
    if (!f) {
        if (err && errlen) snprintf(err, errlen, "cannot open %s: %s", path, strerror(errno));
        return -1;
    }
    /* The stream's buffer is a piece long, and ours, so every libc takes its size (with NULL the size is only a hint,
     * which some ignore): each refill is one 4 MiB read of the disk, whatever the libc's default buffer. Should
     * setvbuf fail, the stream's own buffer still reads the same bytes. sbuf outlives the stream (freed after fclose). */
    char *sbuf = malloc(SHA_PIECE);
    uint8_t *buf = malloc(SHA_PIECE);
    if (!sbuf || !buf) {
        fclose(f);
        free(sbuf);
        free(buf);
        if (err && errlen) snprintf(err, errlen, "out of memory");
        return -1;
    }
    (void)setvbuf(f, sbuf, _IOFBF, SHA_PIECE);
    mp_sha256 s;
    mp_sha256_init(&s);
    uint64_t done = 0;
    int rc = 0;
    /* Until EOF: a file longer than size is read whole too, and said so below. */
    for (;;) {
        if (cancel && cancel(ctx)) {
            rc = -2;
            break;
        }
        size_t n = fread(buf, 1, SHA_PIECE, f);
        if (n) {
            mp_sha256_update(&s, buf, n);
            done += n;
            if (progress) progress(ctx, done, size);
        }
        if (n < SHA_PIECE) {
            if (ferror(f)) {
                if (err && errlen) snprintf(err, errlen, "cannot read %s: %s", path, strerror(errno));
                rc = -1;
            }
            break;
        }
    }
    free(buf);
    fclose(f);
    free(sbuf);
    if (rc != 0) return rc;
    if (done != size) {
        if (err && errlen) snprintf(err, errlen, "the file is %llu bytes, not %llu", (unsigned long long)done,
                                    (unsigned long long)size);
        return -1;
    }
    if (progress) progress(ctx, done, size);
    uint8_t d[32];
    mp_sha256_final(&s, d);
    if (hex) mp_sha256_hex(d, hex);
    return 0;
}

/* mp_sha256_accel: 1 when the engine's SHA-256 runs on the CPU's SHA instructions, 0 on its portable code. */
int maxpack_sha256_accel(void) { return mp_sha256_accel(); }

/* What mp_verify_result counts (its own struct, not the engine's). files_skipped: an image's
 * replaced originals, which only a .p5z keeps (0 for a .p5z). */
typedef struct {
    uint64_t files_ok, files_bad, bytes_checked;
    uint64_t files_skipped;
} maxpack_verify_counts;

typedef void (*maxpack_verify_progress)(void *ctx, const char *phase, uint64_t done, uint64_t total);

static void set_err(char *err, size_t errlen, const char *msg) {
    if (err && errlen) snprintf(err, errlen, "%s", msg && msg[0] ? msg : "the engine gave no reason");
}

/* The engine's full verify of the file at path, by which: 0 mp_verify_p5z, 1 mp_verify_exfat, 2 mp_verify_ffpkg,
 * 3 mp_verify_ffpfs, 4 mp_verify_ffpfsc. 0
 * (counts filled), or -1 with the engine's reason in err, whatever the engine's own code (an image without
 * maxpack.sums, one it cannot read, a cancel). The callers say the rest. */
static int full(const char *path, int which, unsigned threads, maxpack_verify_progress progress, void *ctx,
                maxpack_verify_counts *counts, char *err, size_t errlen) {
    if (counts) memset(counts, 0, sizeof *counts);
    mp_err e = {{0}};
    if (mp_cancel_check(&e) != 0) {
        set_err(err, errlen, e.msg);
        return -1;
    }
    mp_progress_hook hook = {progress, ctx};
    mp_progress_set_hook(progress ? &hook : NULL);
    mp_verify_result r;
    memset(&r, 0, sizeof r);
    unsigned n = threads ? threads : 1;
    int rc = which == 4   ? mp_verify_ffpfsc(path, n, 0, &r, &e)
             : which == 3 ? mp_verify_ffpfs(path, n, 0, &r, &e)
             : which == 2 ? mp_verify_ffpkg(path, n, 0, &r, &e)
             : which == 1 ? mp_verify_exfat(path, n, 0, &r, &e)
                          : mp_verify_p5z(path, n, 0, &r, &e);
    mp_progress_set_hook(NULL);
    if (counts) {
        counts->files_ok = r.files_ok;
        counts->files_bad = r.files_bad;
        counts->bytes_checked = r.bytes_checked;
        counts->files_skipped = r.files_skipped;
    }
    if (rc != 0) {
        set_err(err, errlen, e.msg);
        return -1;
    }
    return 0;
}

/* Checks every stored and packed file of the .p5z at p5z against the SHA-256 its manifest records, with
 * `threads` threads; progress (NULL: none) gets the engine's reports of the bytes checked, at most every 100 ms
 * and always at the end, from the engine's threads. 0 when it could check (counts says how many files matched
 * and how many did not; the engine lists the failures on stderr only), or -1 with the reason in err ("cancelled"
 * after maxpack_verify_cancel). The engine's progress hook and cancel flag are one per process: nothing else of
 * the engine may run a job meanwhile (src/jobs.rs), and the flag is cleared by maxpack_verify_cancel_reset, not
 * here, so a cancel asked before the call is not lost. */
int maxpack_verify_full(const char *p5z, unsigned threads, maxpack_verify_progress progress, void *ctx,
                        maxpack_verify_counts *counts, char *err, size_t errlen) {
    return full(p5z, 0, threads, progress, ctx, counts, err, errlen);
}

/* The full verify of the .exfat at path (mp_verify_exfat), as maxpack_verify_full: each stored file against
 * maxpack.sums, then each packed original of the dump decoded from the image's packs against its SHA-256. A replaced
 * original, which only a .p5z keeps, is counted in files_skipped (the engine names each on stderr). An image without
 * maxpack.sums (MP_VERIFY_NOT_MAXPACK), or one it cannot read as one MaxPack made (MP_VERIFY_INVALID), is -1 with the
 * engine's reason in err. */
int maxpack_verify_full_exfat(const char *path, unsigned threads, maxpack_verify_progress progress, void *ctx,
                              maxpack_verify_counts *counts, char *err, size_t errlen) {
    return full(path, 1, threads, progress, ctx, counts, err, errlen);
}

/* The full verify of the .ffpkg at path (mp_verify_ffpkg), as maxpack_verify_full_exfat: each stored file against
 * maxpack.sums through the engine's UFS2 reader, then each packed original decoded from the image's packs against its
 * SHA-256; a replaced original is counted in files_skipped. An image without maxpack.sums (MP_VERIFY_NOT_MAXPACK), or
 * one it cannot read as one MaxPack made (MP_VERIFY_INVALID), is -1 with the engine's reason in err. */
int maxpack_verify_full_ffpkg(const char *path, unsigned threads, maxpack_verify_progress progress, void *ctx,
                              maxpack_verify_counts *counts, char *err, size_t errlen) {
    return full(path, 2, threads, progress, ctx, counts, err, errlen);
}

/* The full verify of the .ffpfs at path (mp_verify_ffpfs), as maxpack_verify_full_ffpkg: each stored file against
 * maxpack.sums through the engine's PFS reader, then each packed original decoded from the image's packs; a replaced
 * original is counted in files_skipped. An image without maxpack.sums or one it cannot read as one MaxPack made is -1
 * with the engine's reason in err. */
int maxpack_verify_full_ffpfs(const char *path, unsigned threads, maxpack_verify_progress progress, void *ctx,
                              maxpack_verify_counts *counts, char *err, size_t errlen) {
    return full(path, 3, threads, progress, ctx, counts, err, errlen);
}

/* The full verify of the .ffpfsc at path (mp_verify_ffpfsc), as maxpack_verify_full_ffpfs, through the container to
 * the image inside it. */
int maxpack_verify_full_ffpfsc(const char *path, unsigned threads, maxpack_verify_progress progress, void *ctx,
                               maxpack_verify_counts *counts, char *err, size_t errlen) {
    return full(path, 4, threads, progress, ctx, counts, err, errlen);
}

/* mp_cancel_request: the running verify stops at its next check (-1, "cancelled"). */
void maxpack_verify_cancel(void) { mp_cancel_request(); }

/* mp_cancel_reset, once the verify has returned (or never started): the installer's checks read the same flag. */
void maxpack_verify_cancel_reset(void) { mp_cancel_reset(); }
