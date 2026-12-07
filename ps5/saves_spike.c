/* SPIKE, not for release: can MaxPack read, mount and create PS5 savedata on this firmware?
 * GET /api/saves_spike?step=N[&uid=<hex>&tid=<TITLEID>&dir=<name>&elev=1] runs one step and answers a JSON log.
 * Everything it writes goes under /data/maxpack/spike/ (and its own mount point under /mnt/pfs); the user's
 * savedata folder and savedata.db are only read (the db through a copy).
 *
 * The mount and create sequence (sealed key at 0x800 unwrapped by /dev/pfsmgr ioctl 0xC0845302,
 * sceFsMountSaveData with budget "system", sceFsCreatePprPfsSaveDataImage with flags[1]=2) follows
 * n0llptr's Playstation-5-Save-Mounter mounter_payload/main.c (GPL-3.0). */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>
#include "mp_hash.h"
#include "sqlite3.h"

#include <ps5/kernel.h>

typedef struct { int block_size; uint8_t flags[2]; } create_opt;
typedef struct { uint8_t reserved; const char *budgetid; } mount_opt;
typedef struct { uint8_t dummy; } umount_opt;
int sceFsInitCreatePfsSaveDataOpt(create_opt *opt);
int sceFsCreatePprPfsSaveDataImage(create_opt *opt, const char *path, int x, uint64_t size, uint8_t *key);
int sceFsInitMountSaveDataOpt(mount_opt *opt);
int sceFsMountSaveData(mount_opt *opt, const char *path, const char *mount, uint8_t *key);
int sceFsInitUmountSaveDataOpt(umount_opt *opt);
int sceFsUmountSaveData(umount_opt *opt, const char *mount, int handle, int ignore);
int sceFsUfsAllocateSaveData(int fd, uint64_t size, uint64_t flags, int ext);
int sceUserServiceGetLoginUserIdList(int *list);
int sceUserServiceGetUserName(int user, char *name, size_t size);
int sceRegMgrGetStr(int key, char *buf, int size);
int sceRegMgrGetBin(int key, void *buf, int size);

#define SPIKE "/data/maxpack/spike"
#define MNT "/mnt/pfs/maxpack_spike"
#define BLOB_BYTES 0x8000

/* ── the JSON answer ───────────────────────────────────────────── */
static char *g_out;
static size_t g_cap, g_len;
static int g_lines, g_full;

static void put_raw(const char *s) {
    size_t n = strlen(s);
    if (g_len + n + 1 < g_cap) {
        memcpy(g_out + g_len, s, n);
        g_len += n;
        g_out[g_len] = 0;
    } else {
        g_full = 1;
    }
}

static void put_str(const char *s) {
    char b[8];
    put_raw("\"");
    for (; *s; s++) {
        unsigned char c = (unsigned char)*s;
        if (c == '"' || c == '\\') { b[0] = '\\'; b[1] = (char)c; b[2] = 0; }
        else if (c < 0x20) snprintf(b, sizeof b, "\\u%04x", c);
        else { b[0] = (char)c; b[1] = 0; }
        put_raw(b);
    }
    put_raw("\"");
}

/* One line of the log. */
static void say(const char *fmt, ...) {
    char line[1024];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    if (g_lines++) put_raw(",");
    put_str(line);
}

static void hex(const uint8_t *p, size_t n, char *out, size_t cap) {
    size_t i = 0;
    for (; i < n && i * 2 + 2 < cap; i++) snprintf(out + i * 2, 3, "%02x", p[i]);
    out[i * 2] = 0;
}

/* ── privileges ────────────────────────────────────────────────── */
static uint64_t g_old_authid;
static uint8_t g_old_caps[16];
static int g_elevated;

static void elevate(void) {
    int pid = getpid();
    g_old_authid = kernel_get_ucred_authid(pid);
    kernel_get_ucred_caps(pid, g_old_caps);
    uint8_t caps[16];
    memcpy(caps, g_old_caps, 16);
    caps[7] |= 0x40;
    int a = kernel_set_ucred_authid(pid, 0x4800000000000010ULL);
    int c = kernel_set_ucred_caps(pid, caps);
    g_elevated = 1;
    say("elevate: authid %016llx -> 4800000000000010 (%d), caps[7] |= 0x40 (%d)",
        (unsigned long long)g_old_authid, a, c);
}

static void restore(void) {
    if (!g_elevated) return;
    int pid = getpid();
    int a = kernel_set_ucred_authid(pid, g_old_authid);
    int c = kernel_set_ucred_caps(pid, g_old_caps);
    g_elevated = 0;
    say("restore: authid back to %016llx (%d), caps (%d)", (unsigned long long)g_old_authid, a, c);
}

/* ── files ─────────────────────────────────────────────────────── */
static int copy_file(const char *src, const char *dst, mode_t mode) {
    int s = open(src, O_RDONLY);
    if (s < 0) return -errno;
    int d = open(dst, O_CREAT | O_WRONLY | O_TRUNC, mode ? mode : 0644);
    if (d < 0) { int e = errno; close(s); return -e; }
    static char buf[1 << 20];
    int rc = 0;
    ssize_t n;
    while ((n = read(s, buf, sizeof buf)) > 0) {
        for (ssize_t off = 0; off < n;) {
            ssize_t w = write(d, buf + off, (size_t)(n - off));
            if (w <= 0) { rc = -(errno ? errno : EIO); goto done; }
            off += w;
        }
    }
    if (n < 0) rc = -errno;
done:
    if (fsync(d) < 0 && !rc) rc = -errno;
    close(s);
    close(d);
    if (!rc && mode) chmod(dst, mode);
    return rc;
}

static int sha_file(const char *path, char out[65]) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -errno;
    static char buf[1 << 20];
    mp_sha256 h;
    mp_sha256_init(&h);
    ssize_t n;
    while ((n = read(fd, buf, sizeof buf)) > 0) mp_sha256_update(&h, buf, (size_t)n);
    int e = n < 0 ? -errno : 0;
    close(fd);
    uint8_t d[32];
    mp_sha256_final(&h, d);
    mp_sha256_hex(d, out);
    return e;
}

/* Remove a tree we made under SPIKE (never anything else). */
static void wipe(const char *path) {
    if (strncmp(path, SPIKE "/", sizeof(SPIKE)) != 0) return;
    struct stat st;
    if (lstat(path, &st) < 0) return;
    if (!S_ISDIR(st.st_mode)) { unlink(path); return; }
    DIR *d = opendir(path);
    if (!d) return;
    struct dirent *e;
    char p[1024];
    while ((e = readdir(d))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        snprintf(p, sizeof p, "%s/%s", path, e->d_name);
        wipe(p);
    }
    closedir(d);
    rmdir(path);
}

/* Walk `root`: log each entry (path, size, mode, uid, gid, SHA-256) and, with `copy_to`, copy it there.
 * Returns the number of files, or -1 if one could not be read or copied. */
static int walk(const char *root, const char *rel, const char *copy_to, int quiet, int *bad) {
    char dir[1024];
    snprintf(dir, sizeof dir, "%s%s%s", root, *rel ? "/" : "", rel);
    DIR *d = opendir(dir);
    if (!d) { say("opendir %s: errno %d", dir, errno); return -1; }
    int files = 0;
    struct dirent *e;
    while ((e = readdir(d))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        char r[1024], full[2048], dst[2048];
        snprintf(r, sizeof r, "%s%s%s", rel, *rel ? "/" : "", e->d_name);
        snprintf(full, sizeof full, "%s/%s", root, r);
        struct stat st;
        if (lstat(full, &st) < 0) { say("lstat %s: errno %d", r, errno); (*bad)++; continue; }
        if (copy_to) snprintf(dst, sizeof dst, "%s/%s", copy_to, r);
        if (S_ISDIR(st.st_mode)) {
            if (!quiet) say("dir  %s mode %o uid %u gid %u", r, st.st_mode & 07777, st.st_uid, st.st_gid);
            if (copy_to) mkdir(dst, st.st_mode & 07777);
            int n = walk(root, r, copy_to, quiet, bad);
            if (n > 0) files += n;
            continue;
        }
        char sha[65] = "";
        int hr = sha_file(full, sha);
        if (hr < 0) (*bad)++;
        if (!quiet || hr < 0)
            say("file %s size %lld mode %o uid %u gid %u sha256 %s%s", r, (long long)st.st_size,
                st.st_mode & 07777, st.st_uid, st.st_gid, hr < 0 ? "?" : sha, hr < 0 ? " (read error)" : "");
        if (copy_to) {
            int cr = copy_file(full, dst, st.st_mode & 07777);
            if (cr < 0) { say("copy %s: errno %d", r, -cr); (*bad)++; }
        }
        files++;
    }
    closedir(d);
    return files;
}

/* Compare every file under `a` with the same path under `b`. Returns the mismatches. */
static int compare(const char *a, const char *b, const char *rel) {
    char dir[1024];
    snprintf(dir, sizeof dir, "%s%s%s", a, *rel ? "/" : "", rel);
    DIR *d = opendir(dir);
    if (!d) { say("compare: opendir %s: errno %d", dir, errno); return 1; }
    int bad = 0;
    struct dirent *e;
    while ((e = readdir(d))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        char r[1024], pa[2048], pb[2048];
        snprintf(r, sizeof r, "%s%s%s", rel, *rel ? "/" : "", e->d_name);
        snprintf(pa, sizeof pa, "%s/%s", a, r);
        snprintf(pb, sizeof pb, "%s/%s", b, r);
        struct stat st;
        if (lstat(pa, &st) < 0) continue;
        if (S_ISDIR(st.st_mode)) { bad += compare(a, b, r); continue; }
        char ha[65] = "", hb[65] = "";
        if (sha_file(pa, ha) < 0 || sha_file(pb, hb) < 0 || strcmp(ha, hb)) {
            say("differs: %s", r);
            bad++;
        }
    }
    closedir(d);
    return bad;
}

/* ── param.sfo ─────────────────────────────────────────────────── */
static void log_sfo(const char *what, const uint8_t *b, size_t n) {
    if (n < 20 || memcmp(b, "\0PSF", 4)) { say("%s: not an SFO (%zu bytes)", what, n); return; }
    uint32_t keys, data, count;
    memcpy(&keys, b + 8, 4);
    memcpy(&data, b + 12, 4);
    memcpy(&count, b + 16, 4);
    say("%s: %u entries, %zu bytes", what, count, n);
    if (count > 256) return;
    for (uint32_t i = 0; i < count; i++) {
        const uint8_t *e = b + 20 + i * 16;
        if ((size_t)(e - b) + 16 > n) break;
        uint16_t koff, fmt;
        uint32_t len, cap, off;
        memcpy(&koff, e, 2);
        memcpy(&fmt, e + 2, 2);
        memcpy(&len, e + 4, 4);
        memcpy(&cap, e + 8, 4);
        memcpy(&off, e + 12, 4);
        if ((size_t)keys + koff >= n || (size_t)data + off + len > n) { say("%s: entry %u out of range", what, i); break; }
        const char *key = (const char *)b + keys + koff;
        const uint8_t *v = b + data + off;
        char val[300];
        if (fmt == 0x0204 || fmt == 0x0004) {
            size_t m = len < sizeof val - 1 ? len : sizeof val - 1;
            memcpy(val, v, m);
            val[m] = 0;
        } else {
            hex(v, len < 64 ? len : 64, val, sizeof val);
        }
        say("  %.32s fmt %04x len %u cap %u = %s", key, fmt, len, cap, val);
    }
}

static int read_all(const char *path, uint8_t *buf, size_t cap) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -errno;
    ssize_t n = read(fd, buf, cap);
    int e = errno;
    close(fd);
    return n < 0 ? -e : (int)n;
}

/* The PS5PARAM blob of an image through the pfs param ioctl. Which node answers is not known for 13.60,
 * so every node and both command pairs are tried and logged. Returns the read command that worked, or 0. */
typedef struct { const char *path; void *buf; uint32_t size; uint32_t pad; uint64_t *out; } param_arg;
static const char *g_param_devs[] = {"/dev/pfsctldev", "/dev/pfsctl", "/dev/pfsmgr", "/dev/devpfs.ctl", "/dev/pfs", NULL};

static unsigned param_io(const char *img, uint8_t *blob, unsigned only_cmd, int write, char *dev_out, size_t dev_cap) {
    static const unsigned reads[] = {0xC0189111u, 0xC0209116u}, writes[] = {0x80189112u, 0x80209118u};
    for (int di = 0; g_param_devs[di]; di++) {
        int fd = open(g_param_devs[di], O_RDONLY);
        if (fd < 0) fd = open(g_param_devs[di], O_RDWR);
        if (fd < 0) { say("param: open %s: errno %d", g_param_devs[di], errno); continue; }
        for (int ci = 0; ci < 2; ci++) {
            unsigned cmd = write ? writes[ci] : reads[ci];
            if (only_cmd && (write ? writes[ci] : reads[ci]) != only_cmd) continue;
            uint64_t out = 0;
            param_arg a = {img, blob, BLOB_BYTES, 0, &out};
            if (!write) memset(blob, 0, BLOB_BYTES);
            errno = 0;
            int r = ioctl(fd, cmd, &a);
            int ok = r == 0 && (write || !memcmp(blob, "PS5PARAM", 8));
            say("param: %s %08x -> %d errno %d out %llu%s", g_param_devs[di], cmd, r, errno,
                (unsigned long long)out, ok ? " (ok)" : "");
            if (ok) {
                close(fd);
                snprintf(dev_out, dev_cap, "%s", g_param_devs[di]);
                return cmd;
            }
        }
        close(fd);
    }
    return 0;
}

/* ── mount ─────────────────────────────────────────────────────── */
static int unwrap_key(const char *img, uint8_t key[32]) {
    uint8_t *data = calloc(1, 0x100);
    if (!data) return -ENOMEM;
    int fd = open(img, O_RDONLY);
    if (fd < 0) { int e = errno; free(data); say("open %s: errno %d", img, e); return -e; }
    ssize_t r = pread(fd, data, 0x60, 0x800);
    close(fd);
    char h[40];
    hex(data, 16, h, sizeof h);
    say("sealed key at 0x800: %zd bytes, starts %s", r, h);
    if (r != 0x60) { free(data); return -EIO; }
    int pm = open("/dev/pfsmgr", O_RDWR);
    if (pm < 0) { int e = errno; free(data); say("open /dev/pfsmgr: errno %d", e); return -e; }
    int ir = ioctl(pm, 0xC0845302, data);
    int e = errno;
    close(pm);
    say("pfsmgr unwrap 0xC0845302 -> %d errno %d", ir, ir < 0 ? e : 0);
    if (ir < 0) { free(data); return -e; }
    memcpy(key, data + 0x60, 32);
    free(data);
    return 0;
}

static int mount_img(const char *img, uint8_t key[32]) {
    mkdir("/mnt/pfs", 0777);
    umount_opt u;
    memset(&u, 0, sizeof u);
    sceFsInitUmountSaveDataOpt(&u);
    if (sceFsUmountSaveData(&u, MNT, 0, 1) >= 0) say("a mount left at " MNT " was taken down");
    mkdir(MNT, 0777);
    mount_opt o;
    memset(&o, 0, sizeof o);
    int ir = sceFsInitMountSaveDataOpt(&o);
    o.budgetid = "system";
    int r = sceFsMountSaveData(&o, img, MNT, key);
    say("sceFsMountSaveData(%s) -> 0x%08x (init 0x%08x)", img, r, ir);
    if (r < 0) rmdir(MNT);
    return r;
}

static void umount_img(void) {
    umount_opt o;
    memset(&o, 0, sizeof o);
    sceFsInitUmountSaveDataOpt(&o);
    int r = sceFsUmountSaveData(&o, MNT, 0, 0);
    say("sceFsUmountSaveData -> 0x%08x", r);
    if (r < 0) {
        r = sceFsUmountSaveData(&o, MNT, 0, 1);
        say("sceFsUmountSaveData (forced) -> 0x%08x", r);
    }
    rmdir(MNT);
}

/* ── the steps ─────────────────────────────────────────────────── */
static int step_privileges(void) {
    int pid = getpid();
    uint8_t caps[16];
    char h[40];
    kernel_get_ucred_caps(pid, caps);
    hex(caps, 16, h, sizeof h);
    say("pid %d uid %d euid %d authid %016llx caps %s", pid, getuid(), geteuid(),
        (unsigned long long)kernel_get_ucred_authid(pid), h);
    return 1;
}

static int step_users(void) {
    int ids[4] = {-1, -1, -1, -1};
    int r = sceUserServiceGetLoginUserIdList(ids);
    say("sceUserServiceGetLoginUserIdList -> 0x%08x", r);
    for (int i = 0; i < 4; i++) {
        if (ids[i] == -1) continue;
        char name[32] = "";
        sceUserServiceGetUserName(ids[i], name, sizeof name);
        say("logged in: %x %s", ids[i], name);
    }
    int found = 0;
    for (int i = 0; i < 16; i++) {
        char name[32] = "";
        int rs = sceRegMgrGetStr(0x7800000 + i * 0x10000, name, 17);
        if (rs < 0 || !name[0]) continue;
        uint64_t aid = 0;
        int rb = sceRegMgrGetBin(0x7800300 + i * 0x10000, &aid, 8);
        say("profile %d: %s account_id %016llx (%d)", i, name, (unsigned long long)aid, rb);
        found++;
    }
    say("%d profiles in the registry", found);
    return r >= 0 && found > 0;
}

static int sql_rows(sqlite3 *db, const char *sql, const char *arg) {
    sqlite3_stmt *st = NULL;
    int rc = sqlite3_prepare_v2(db, sql, -1, &st, NULL);
    if (rc != SQLITE_OK) { say("sql: %s: %s", sql, sqlite3_errmsg(db)); return -1; }
    if (arg) sqlite3_bind_text(st, 1, arg, -1, SQLITE_TRANSIENT);
    int rows = 0;
    while ((rc = sqlite3_step(st)) == SQLITE_ROW) {
        char line[1000] = "";
        size_t l = 0;
        for (int c = 0; c < sqlite3_column_count(st) && l < sizeof line - 80; c++) {
            const char *n = sqlite3_column_name(st, c);
            int t = sqlite3_column_type(st, c);
            if (t == SQLITE_INTEGER)
                l += snprintf(line + l, sizeof line - l, "%s=%lld ", n, (long long)sqlite3_column_int64(st, c));
            else if (t == SQLITE_TEXT)
                l += snprintf(line + l, sizeof line - l, "%s='%.60s' ", n, (const char *)sqlite3_column_text(st, c));
            else if (t == SQLITE_BLOB)
                l += snprintf(line + l, sizeof line - l, "%s=<blob %d> ", n, sqlite3_column_bytes(st, c));
            else
                l += snprintf(line + l, sizeof line - l, "%s=null ", n);
        }
        say("row: %s", line);
        rows++;
    }
    sqlite3_finalize(st);
    return rows;
}

static int step_db(const char *uid, const char *tid) {
    char src[256], dst[256];
    static const char *ext[] = {"", "-wal", "-shm", "-journal"};
    for (int i = 0; i < 4; i++) {
        snprintf(src, sizeof src, "/system_data/savedata_prospero/%s/db/user/savedata.db%s", uid, ext[i]);
        snprintf(dst, sizeof dst, SPIKE "/savedata.db%s", ext[i]);
        unlink(dst);
        struct stat st;
        if (stat(src, &st) < 0) { if (!i) say("stat %s: errno %d", src, errno); continue; }
        int r = copy_file(src, dst, 0644);
        say("copy %s (%lld bytes) -> %d", src, (long long)st.st_size, r);
        if (r < 0 && !i) return 0;
    }
    sqlite3 *db = NULL;
    int rc = sqlite3_open_v2("file:" SPIKE "/savedata.db?immutable=1", &db, SQLITE_OPEN_READONLY | SQLITE_OPEN_URI, NULL);
    if (rc != SQLITE_OK) { say("open copy: %s", db ? sqlite3_errmsg(db) : "?"); sqlite3_close(db); return 0; }
    sql_rows(db, "SELECT type, name FROM sqlite_master", NULL);
    int cols = sql_rows(db, "SELECT name, type FROM pragma_table_info('savedata')", NULL);
    int n = sql_rows(db, "SELECT * FROM savedata WHERE title_id = ?1", tid);
    say("%d rows for %s", n, tid);
    sql_rows(db, "SELECT title_id, dir_name, is_broken FROM savedata WHERE is_broken != 0", NULL);
    sqlite3_close(db);
    return cols > 0;
}

static void image_path(char *out, size_t cap, const char *uid, const char *tid, const char *dir) {
    snprintf(out, cap, "/user/home/%s/savedata_prospero/%s/sdimg_%s", uid, tid, dir);
}

/* Steps 5 and 6 work on what step 4 left (test.img, files/): only for the same save. */
static void mark_source(const char *uid, const char *tid, const char *dir) {
    int fd = open(SPIKE "/test.src", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd >= 0) { char t[160]; int n = snprintf(t, sizeof t, "%s %s %s", uid, tid, dir); (void)!write(fd, t, (size_t)n); close(fd); }
}

static int same_source(const char *uid, const char *tid, const char *dir) {
    char want[160], have[160] = "";
    snprintf(want, sizeof want, "%s %s %s", uid, tid, dir);
    int fd = open(SPIKE "/test.src", O_RDONLY);
    if (fd >= 0) { (void)!read(fd, have, sizeof have - 1); close(fd); }
    if (strcmp(want, have)) { say("step 4 copied '%s', not '%s': run step 4 for this save first", have, want); return 0; }
    return 1;
}

static int step_mount_copy(const char *uid, const char *tid, const char *dir) {
    char img[512];
    image_path(img, sizeof img, uid, tid, dir);
    struct stat st;
    if (stat(img, &st) < 0) { say("stat %s: errno %d", img, errno); return 0; }
    unlink(SPIKE "/test.src");
    char sha[65] = "";
    sha_file(img, sha);
    say("original %s: %lld bytes, sha256 %s", img, (long long)st.st_size, sha);
    int r = copy_file(img, SPIKE "/test.img", 0644);
    say("copy to " SPIKE "/test.img -> %d", r);
    if (r < 0) return 0;
    uint8_t key[32];
    if (unwrap_key(SPIKE "/test.img", key) < 0) return 0;
    if (mount_img(SPIKE "/test.img", key) < 0) return 0;
    wipe(SPIKE "/files");
    mkdir(SPIKE "/files", 0755);
    int bad = 0;
    int files = walk(MNT, "", SPIKE "/files", 0, &bad);
    umount_img();
    sha_file(img, sha);
    say("original after: sha256 %s (must be the same as before)", sha);
    say("%d files, %d problems", files, bad);
    if (files > 0 && !bad) mark_source(uid, tid, dir);
    return files > 0 && !bad;
}

static int step_param(const char *uid, const char *tid, const char *dir) {
    if (!same_source(uid, tid, dir)) return 0;
    unlink(SPIKE "/ps5param.bin");
    unlink(SPIKE "/ps5param.cmd");
    static uint8_t blob[BLOB_BYTES];
    char path[512], dev[64] = "";
    unsigned cmd = param_io(SPIKE "/test.img", blob, 0, 0, dev, sizeof dev);
    int ok = 0;
    if (cmd) {
        uint32_t ver, sz, off;
        memcpy(&ver, blob + 8, 4);
        memcpy(&sz, blob + 12, 4);
        memcpy(&off, blob + 16, 4);
        say("PS5PARAM via %s %08x: version %u, sfo %u bytes at %u", dev, cmd, ver, sz, off);
        if (off < BLOB_BYTES && sz <= BLOB_BYTES - off) {
            log_sfo("real sfo (PS5PARAM)", blob + off, sz);
            int fd = open(SPIKE "/ps5param.bin", O_CREAT | O_WRONLY | O_TRUNC, 0644);
            if (fd >= 0) { (void)!write(fd, blob, BLOB_BYTES); close(fd); }
            snprintf(path, sizeof path, SPIKE "/ps5param.cmd");
            fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
            if (fd >= 0) { char t[96]; int n = snprintf(t, sizeof t, "%s %08x\n", dev, cmd); (void)!write(fd, t, (size_t)n); close(fd); }
            ok = 1;
        }
    }
    static uint8_t sfo[BLOB_BYTES];
    int n = read_all(SPIKE "/files/sce_sys/param.sfo", sfo, sizeof sfo);
    if (n > 0) log_sfo("sce_sys/param.sfo inside", sfo, (size_t)n); else say("inside param.sfo: %d", n);
    snprintf(path, sizeof path, "/user/home/%s/savedata_prospero_meta/user/%s/%s.sfo", uid, tid, dir);
    n = read_all(path, sfo, sizeof sfo);
    if (n > 0) log_sfo("meta .sfo", sfo, (size_t)n); else say("meta %s: %d", path, n);
    return ok;
}

static int step_create(const char *uid, const char *tid, const char *dir) {
    if (!same_source(uid, tid, dir)) return 0;
    char img[512];
    image_path(img, sizeof img, uid, tid, dir);
    struct stat st;
    if (stat(img, &st) < 0) { say("stat %s: errno %d", img, errno); return 0; }
    uint64_t size = (uint64_t)st.st_size;
    const char *nimg = SPIKE "/new.img";
    unlink(nimg);
    int fd = open(nimg, O_CREAT | O_TRUNC | O_RDWR, 0644);
    if (fd < 0) { say("create new.img: errno %d", errno); return 0; }
    int r = sceFsUfsAllocateSaveData(fd, size, 0, 0);
    say("sceFsUfsAllocateSaveData(%llu) -> 0x%08x", (unsigned long long)size, r);
    if (r < 0 && ftruncate(fd, (off_t)size) < 0) { say("ftruncate: errno %d", errno); close(fd); return 0; }
    close(fd);
    create_opt co;
    memset(&co, 0, sizeof co);
    sceFsInitCreatePfsSaveDataOpt(&co);
    co.flags[1] = 0x02;
    uint8_t ckey[32] = {0};
    r = sceFsCreatePprPfsSaveDataImage(&co, nimg, 0, size, ckey);
    char h[80];
    hex(ckey, 8, h, sizeof h);
    say("sceFsCreatePprPfsSaveDataImage -> 0x%08x (block %d, key starts %s)", r, co.block_size, h);
    if (r < 0) return 0;
    if (mount_img(nimg, ckey) < 0) return 0;
    int bad = 0;
    int files = walk(SPIKE "/files", "", MNT, 1, &bad);
    say("copied %d files into the new image, %d problems", files, bad);
    /* The real SFO, unchanged, into the new image's PS5PARAM: tried while mounted, then unmounted. */
    static uint8_t blob[BLOB_BYTES], back[BLOB_BYTES];
    char line[96] = "", dev[64] = "";
    unsigned rcmd = 0, w = 0;
    int have = 0;
    int pf = open(SPIKE "/ps5param.cmd", O_RDONLY);
    if (pf >= 0) { (void)!read(pf, line, sizeof line - 1); close(pf); sscanf(line, "%63s %x", dev, &rcmd); }
    unsigned wcmd = rcmd == 0xC0189111u ? 0x80189112u : 0x80209118u;
    if (rcmd && read_all(SPIKE "/ps5param.bin", blob, sizeof blob) == BLOB_BYTES) {
        have = 1;
        say("PS5PARAM write while mounted:");
        w = param_io(nimg, blob, wcmd, 1, dev, sizeof dev);
    }
    umount_img();
    if (have) {
        if (!w) {
            say("PS5PARAM write unmounted:");
            w = param_io(nimg, blob, wcmd, 1, dev, sizeof dev);
        }
        unsigned rr = w ? param_io(nimg, back, rcmd, 0, dev, sizeof dev) : 0;
        say("PS5PARAM write %s, read back %s", w ? "ok" : "failed",
            rr ? (memcmp(blob, back, BLOB_BYTES) ? "differs" : "identical") : "failed");
        if (!w || !rr) bad++;
    } else {
        say("no PS5PARAM from step 5: run step 5 first");
        bad++;
    }
    /* Mount the new image the way a stored save is mounted (its own sealed key), and compare. */
    uint8_t key[32];
    if (unwrap_key(nimg, key) < 0) return 0;
    say("unwrapped key %s the key create returned", memcmp(key, ckey, 32) ? "differs from" : "equals");
    if (mount_img(nimg, key) < 0) return 0;
    int diff = compare(SPIKE "/files", MNT, "");
    umount_img();
    say("new image: %d files differ", diff);
    return files > 0 && !bad && !diff;
}

int mp_spike_step(int step, const char *uid, const char *tid, const char *dir, int elev, char *out, size_t cap) {
    g_out = out;
    g_cap = cap;
    g_len = 0;
    g_lines = 0;
    g_full = 0;
    if (cap) out[0] = 0;
    char head[96];
    snprintf(head, sizeof head, "{\"step\":%d,\"log\":[", step);
    put_raw(head);
    mkdir("/data/maxpack", 0755);
    mkdir(SPIKE, 0755);
    if (elev) elevate();
    int ok = 0;
    switch (step) {
    case 1: ok = step_privileges(); break;
    case 2: ok = step_users(); break;
    case 3: ok = step_db(uid, tid); break;
    case 4: ok = step_mount_copy(uid, tid, dir); break;
    case 5: ok = step_param(uid, tid, dir); break;
    case 6: ok = step_create(uid, tid, dir); break;
    default: say("no such step");
    }
    restore();
    put_raw(ok ? "],\"ok\":true}" : "],\"ok\":false}");
    return g_full ? -ENOSPC : 0;
}
