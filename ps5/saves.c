/* src/saves.rs's side of a save image and of savedata.db (DESIGN.md "Saves").
 * Only ever called on a COPY of a save image (made by src/saves.rs under /data/maxpack/saves/.work/) and on a copy of
 * savedata.db: the user's own savedata folders are never mounted or written here.
 *
 * The mount sequence (the sealed key at 0x800 unwrapped by /dev/pfsmgr ioctl 0xC0845302, sceFsMountSaveData with the
 * budget "system") follows n0llptr's Playstation-5-Save-Mounter, mounter_payload/main.c (GPL-3.0; THIRD_PARTY_NOTICES).
 * Checked on 13.60: a PS5 save mounts with the payload's own credentials; a PS4 one needs more (mp_saves_mount_key). */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>
#include "sqlite3.h"
#include <ps5/kernel.h>

/* ps5/cheats.c: the payload's lock around its credential swaps and kernel memory calls. */
void mp_kernel_lock(void);
void mp_kernel_unlock(void);

typedef struct { uint8_t reserved; const char *budgetid; } mount_opt;
typedef struct { uint8_t dummy; } umount_opt;
int sceFsInitMountSaveDataOpt(mount_opt *opt);
int sceFsMountSaveData(mount_opt *opt, const char *path, const char *mount, uint8_t *key);
int sceFsInitUmountSaveDataOpt(umount_opt *opt);
int sceFsUmountSaveData(umount_opt *opt, const char *mount, int handle, int ignore);

/* Unmounts `mnt` (forced if the plain unmount fails) and removes the directory. 0, or the system's negative code. */
int mp_saves_umount(const char *mnt) {
    umount_opt o;
    memset(&o, 0, sizeof o);
    sceFsInitUmountSaveDataOpt(&o);
    int r = sceFsUmountSaveData(&o, mnt, 0, 0);
    if (r < 0)
        r = sceFsUmountSaveData(&o, mnt, 0, 1);
    rmdir(mnt);
    return r < 0 ? r : 0;
}

/* Mounts the save image `img` at `mnt` (made if missing; whatever was left mounted there is taken down first). The
 * sealed key is read from `keyfile` at its start when given (a PS4 save: `<name>.bin` beside its image), else from the
 * image at 0x800 (a PS5 save). 0 on success; -errno for the file or the key, or the system's negative code. */
static int mount_once(const char *img, const char *keyfile, const char *mnt);

/* As mount_once; a PS4 save (keyfile) that does not mount with the payload's own credentials is tried once more with
 * the ones n0llptr's mounter takes (authid 0x4800000000000010, every capability), put back right after. `first` gets
 * the first try's code (0 when it mounted). */
int mp_saves_mount_key(const char *img, const char *keyfile, const char *mnt, int *first) {
    int r = mount_once(img, keyfile, mnt);
    if (first)
        *first = r;
    if (r == 0 || !keyfile)
        return r;
    pid_t pid = getpid();
    mp_kernel_lock();
    uint64_t authid = kernel_get_ucred_authid(pid);
    uint8_t caps[16], all[16];
    kernel_get_ucred_caps(pid, caps);
    memset(all, 0xff, sizeof all);
    kernel_set_ucred_authid(pid, 0x4800000000000010ULL);
    kernel_set_ucred_caps(pid, all);
    r = mount_once(img, keyfile, mnt);
    kernel_set_ucred_authid(pid, authid);
    kernel_set_ucred_caps(pid, caps);
    mp_kernel_unlock();
    return r;
}

static int mount_once(const char *img, const char *keyfile, const char *mnt) {
    uint8_t *data = calloc(1, 0x100);
    if (!data)
        return -ENOMEM;
    int fd = open(keyfile ? keyfile : img, O_RDONLY);
    if (fd < 0) {
        int e = errno;
        free(data);
        return -e;
    }
    ssize_t n = pread(fd, data, 0x60, keyfile ? 0 : 0x800);
    int e = errno;
    close(fd);
    if (n != 0x60) {
        free(data);
        return n < 0 ? -e : -EIO;
    }
    int pm = open("/dev/pfsmgr", O_RDWR);
    if (pm < 0) {
        e = errno;
        free(data);
        return -e;
    }
    int ir = ioctl(pm, 0xC0845302, data);
    e = errno;
    close(pm);
    if (ir < 0) {
        free(data);
        return -e;
    }
    uint8_t key[32];
    memcpy(key, data + 0x60, sizeof key);
    free(data);

    char parent[256];
    snprintf(parent, sizeof parent, "%s", mnt);
    char *slash = strrchr(parent, '/');
    if (slash && slash != parent) {
        *slash = '\0';
        mkdir(parent, 0777);
    }
    umount_opt u;
    memset(&u, 0, sizeof u);
    sceFsInitUmountSaveDataOpt(&u);
    sceFsUmountSaveData(&u, mnt, 0, 1);
    mkdir(mnt, 0777);
    mount_opt o;
    memset(&o, 0, sizeof o);
    sceFsInitMountSaveDataOpt(&o);
    o.budgetid = "system";
    int r = sceFsMountSaveData(&o, img, mnt, key);
    memset(key, 0, sizeof key);
    if (r < 0) {
        rmdir(mnt);
        return r;
    }
    return 0;
}

/* A PS5 save image: its key is in it. */
int mp_saves_mount(const char *img, const char *mnt) {
    return mp_saves_mount_key(img, NULL, mnt, NULL);
}

/* Appends `s` to out as a JSON string. 0, or -1 when out is full. */
static int put(char *out, size_t cap, size_t *len, const char *s, int quote) {
    char b[8];
    if (quote && *len + 1 < cap)
        out[(*len)++] = '"';
    for (; *s; s++) {
        unsigned char c = (unsigned char)*s;
        const char *piece = b;
        if (quote && (c == '"' || c == '\\')) { b[0] = '\\'; b[1] = (char)c; b[2] = 0; }
        else if (quote && c < 0x20) snprintf(b, sizeof b, "\\u%04x", c);
        else { b[0] = (char)c; b[1] = 0; }
        size_t n = strlen(piece);
        if (*len + n + 2 >= cap)
            return -1;
        memcpy(out + *len, piece, n);
        *len += n;
    }
    if (quote) {
        if (*len + 2 >= cap)
            return -1;
        out[(*len)++] = '"';
    }
    out[*len] = 0;
    return 0;
}

/* Every row of savedata's `savedata` table in the copy `db_copy` (opened read-only; its copied -wal is read too), as a JSON array of
 * objects: integers as numbers, text as strings, NULL and blobs left out. The number of rows, or -1 (message in out
 * when it fits), or -2 when out is too small. */
int mp_saves_db_rows(const char *db_copy, char *out, size_t cap) {
    if (cap < 64)
        return -2;
    out[0] = 0;
    sqlite3 *db = NULL;
    sqlite3_stmt *st = NULL;
    if (sqlite3_open_v2(db_copy, &db, SQLITE_OPEN_READONLY, NULL) != SQLITE_OK ||
        sqlite3_prepare_v2(db, "SELECT * FROM savedata ORDER BY title_id, dir_name", -1, &st, NULL) != SQLITE_OK) {
        snprintf(out, cap, "%s", db ? sqlite3_errmsg(db) : "out of memory");
        sqlite3_finalize(st);
        sqlite3_close(db);
        return -1;
    }
    size_t len = 0;
    int rows = 0, full = 0, rc;
    full |= put(out, cap, &len, "[", 0);
    while (!full && (rc = sqlite3_step(st)) == SQLITE_ROW) {
        full |= put(out, cap, &len, rows ? ",{" : "{", 0);
        int first = 1;
        for (int c = 0; c < sqlite3_column_count(st) && !full; c++) {
            int t = sqlite3_column_type(st, c);
            if (t != SQLITE_INTEGER && t != SQLITE_TEXT)
                continue;
            if (!first)
                full |= put(out, cap, &len, ",", 0);
            first = 0;
            full |= put(out, cap, &len, sqlite3_column_name(st, c), 1);
            full |= put(out, cap, &len, ":", 0);
            if (t == SQLITE_INTEGER) {
                char num[32];
                snprintf(num, sizeof num, "%lld", (long long)sqlite3_column_int64(st, c));
                full |= put(out, cap, &len, num, 0);
            } else {
                full |= put(out, cap, &len, (const char *)sqlite3_column_text(st, c), 1);
            }
        }
        full |= put(out, cap, &len, "}", 0);
        rows++;
    }
    full |= put(out, cap, &len, "]", 0);
    sqlite3_finalize(st);
    sqlite3_close(db);
    return full ? -2 : rows;
}

/* Diagnosis of a save that does not mount (GET /api/saves/probe): for the image `img` and its sealed key (from
 * `keyfile`, or 0x800 of the image), the unwrap's result and the mount's code with the payload's credentials and with
 * more, as a JSON object in out. 0, or -1 when out is too small. */
int mp_saves_probe(const char *img, const char *keyfile, const char *mnt, char *out, size_t cap) {
    uint8_t *data = calloc(1, 0x100);
    if (!data)
        return -1;
    int fd = open(keyfile ? keyfile : img, O_RDONLY);
    ssize_t n = fd < 0 ? -1 : pread(fd, data, 0x60, keyfile ? 0 : 0x800);
    int read_errno = errno;
    if (fd >= 0)
        close(fd);
    uint8_t before[0x60];
    memcpy(before, data, sizeof before);
    int pm = open("/dev/pfsmgr", O_RDWR);
    int ir = pm < 0 ? -1 : ioctl(pm, 0xC0845302, data);
    int io_errno = errno;
    if (pm >= 0)
        close(pm);
    int key_zero = 1, changed = 0;
    for (int i = 0; i < 32; i++)
        key_zero &= data[0x60 + i] == 0;
    for (int i = 0; i < 0x60; i++)
        changed |= data[i] != before[i];
    free(data);
    int own = mount_once(img, keyfile, mnt);
    if (own == 0)
        mp_saves_umount(mnt);
    pid_t pid = getpid();
    mp_kernel_lock();
    uint64_t authid = kernel_get_ucred_authid(pid);
    uint8_t caps[16], all[16];
    kernel_get_ucred_caps(pid, caps);
    memset(all, 0xff, sizeof all);
    int sa = kernel_set_ucred_authid(pid, 0x4800000000000010ULL);
    int sc = kernel_set_ucred_caps(pid, all);
    int more = mount_once(img, keyfile, mnt);
    if (more == 0)
        mp_saves_umount(mnt);
    kernel_set_ucred_authid(pid, authid);
    kernel_set_ucred_caps(pid, caps);
    mp_kernel_unlock();
    int w = snprintf(out, cap,
        "{\"read\":%zd,\"read_errno\":%d,\"key_version\":%u,\"pfsmgr_fd\":%d,\"ioctl\":%d,\"ioctl_errno\":%d,"
        "\"key_zero\":%d,\"buffer_changed\":%d,\"authid\":\"%016llx\",\"mount_own\":\"0x%08x\",\"elevate\":[%d,%d],"
        "\"mount_more\":\"0x%08x\"}",
        n, read_errno, (unsigned)before[8], pm, ir, io_errno, key_zero, changed, (unsigned long long)authid,
        (unsigned)own, sa, sc, (unsigned)more);
    return w < 0 || (size_t)w >= cap ? -1 : 0;
}
