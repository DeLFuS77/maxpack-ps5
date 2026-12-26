/* src/pkginstall.rs's side: the console's own installer (libSceAppInstUtil) asked to install a .pkg that is on a drive.
 * What is known of the calls (their NIDs, the structures and their sizes) was read from the public source of
 * ShadowMountPlus (GPL-3.0) as facts of the system's interface; the code here is this project's own. NOT tried on a
 * console yet: every call is looked up by its NID when it is first needed, and one that is not found is an error the
 * page shows, never a guess. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/types.h>
#include <unistd.h>
#include <dlfcn.h>
#include <ps5/kernel.h>

/* ps5/cheats.c: the payload's lock around its credential swaps and kernel memory calls. */
void mp_kernel_lock(void);
void mp_kernel_unlock(void);

int kernel_dynlib_handle(pid_t pid, const char *basename, uint32_t *handle);
intptr_t kernel_dynlib_resolve(pid_t pid, uint32_t handle, const char *nid);

typedef struct {
    const char *uri, *ex_uri, *scenario, *content_id, *name, *icon;
    uint64_t reserved[8];
} pkg_meta;
typedef struct {
    char content_id[48];
    int type, platform;   /* type: 0 a game, 1 additional content (DLC), 2 an update */
} pkg_info;
typedef struct {
    char languages[30][8];
    char scenarios[64][3];
    char content_ids[64][48];
    unsigned char reserved[6488];
} pkg_playgo;
typedef struct {
    char status[16], source[8];
    float remaining_seconds;
    uint64_t downloaded, initial_chunk, total;
    uint32_t promotion;
    unsigned char reserved[100];
    struct {
        int32_t code, version;
        char description[512], type[9];
    } error;
    char patch_version[12];
    int32_t local_copy_percent;
    unsigned char copy_only;
} pkg_status;

_Static_assert(sizeof(pkg_meta) == 0x70, "pkg_meta");
_Static_assert(sizeof(pkg_info) == 0x38, "pkg_info");
_Static_assert(sizeof(pkg_playgo) == 0x2708, "pkg_playgo");
_Static_assert(sizeof(pkg_status) == 0x2c8, "pkg_status");
_Static_assert(__builtin_offsetof(pkg_status, error) == 0xa0, "pkg_status.error");
_Static_assert(__builtin_offsetof(pkg_status, local_copy_percent) == 0x2c0, "pkg_status.local_copy_percent");

typedef int (*install_fn)(pkg_meta *, pkg_info *, pkg_playgo *);
typedef int (*status_fn)(const char *content_id, pkg_status *out);
typedef int (*addcont_fn)(const char *content_id, int *installed);

/* sceAppInstUtilInstallByPackage, ...GetInstallStatus, ...GetPatchInstallStatus, ...GetAddcontInstalledStatus */
static void *find(const char *nid, const char *name) {
    uint32_t h = 0;
    if (kernel_dynlib_handle(-1, "libSceAppInstUtil.sprx", &h) == 0) {
        intptr_t a = kernel_dynlib_resolve(-1, h, nid);
        if (a != 0)
            return (void *)a;
    }
    void *lib = dlopen("/system/common/lib/libSceAppInstUtil.sprx", RTLD_LAZY);
    void *f = lib ? dlsym(lib, nid) : NULL;
    if (!f)
        f = dlsym(RTLD_DEFAULT, nid);
    if (!f)
        f = dlsym(RTLD_DEFAULT, name);
    return f;
}

#define AUTHID 0x4800000000000006ULL

/* The package at `path`, a file on a drive, handed to the console's installer. `title` is a name for it. On 0 the
 * task was accepted: `content_id` (48 bytes) and `type` (0 game, 1 DLC, 2 update) say what it is. A negative value is
 * -1 when the call is not found, else the system's code (it is negative as an int too, so a code of the system is
 * returned as it is and 0x80... values are never mistaken for 0). */
int mp_pkg_begin(const char *path, const char *title, char *content_id, int *type) {
    static install_fn fn;
    if (!fn)
        fn = (install_fn)find("tDtjgaXYmuo", "sceAppInstUtilInstallByPackage");
    if (!fn)
        return -1;
    /* the installer reads /data as /user/data */
    char uri[1100];
    if (strncmp(path, "/data/", 6) == 0)
        snprintf(uri, sizeof uri, "/user%s", path);
    else
        snprintf(uri, sizeof uri, "%s", path);
    pkg_meta meta;
    memset(&meta, 0, sizeof meta);
    meta.uri = uri;
    meta.ex_uri = "";
    meta.scenario = "";
    meta.content_id = "";
    meta.name = title;
    meta.icon = "";
    static pkg_info info;
    static pkg_playgo playgo;
    memset(&info, 0, sizeof info);
    memset(&playgo, 0, sizeof playgo);
    pid_t pid = getpid();
    mp_kernel_lock();
    uint64_t authid = kernel_get_ucred_authid(pid);
    kernel_set_ucred_authid(pid, AUTHID);
    int rc = fn(&meta, &info, &playgo);
    kernel_set_ucred_authid(pid, authid);
    mp_kernel_unlock();
    if (rc == 0) {
        memcpy(content_id, info.content_id, 48);
        content_id[47] = 0;
        *type = info.type;
    }
    return rc;
}

/* How the install of `content_id` of `type` is going: 0 with `state` (text of up to 15 characters: the installer's own
 * word, "pending" for a DLC the system does not list yet, "installed" for a DLC that is), `done` and `total` bytes,
 * `copy` the installer's own local copy percent (as it says it, which may stay 0), `copy_only` its flag, `code` the installer's error code (0: none); else -1 when the call is not found, or
 * the system's code. */
int mp_pkg_status(const char *content_id, int type, char *state, uint64_t *done, uint64_t *total, int *copy, int *code,
                  int *copy_only) {
    memset(state, 0, 16);
    *done = *total = 0;
    *copy = 0;
    *code = 0;
    *copy_only = 0;
    pid_t pid = getpid();
    if (type == 1) {
        static addcont_fn add;
        if (!add)
            add = (addcont_fn)find("WZ3eQ1DV7l0", "sceAppInstUtilGetAddcontInstalledStatus");
        if (!add)
            return -1;
        int n = 0;
        mp_kernel_lock();
        uint64_t authid = kernel_get_ucred_authid(pid);
        kernel_set_ucred_authid(pid, AUTHID);
        int rc = add(content_id, &n);
        kernel_set_ucred_authid(pid, authid);
        mp_kernel_unlock();
        if (rc == 0 && n == 4)
            strcpy(state, "installed");
        else if (rc == 0 || (uint32_t)rc == 0x80E90004u)
            strcpy(state, "pending");
        else
            return rc;
        return 0;
    }
    static status_fn base, patch;
    if (!base)
        base = (status_fn)find("1wsyLPfjnmg", "sceAppInstUtilGetInstallStatus");
    if (!patch)
        patch = (status_fn)find("o3QWhMp98nA", "sceAppInstUtilGetPatchInstallStatus");
    status_fn fn = type == 2 ? patch : base;
    if (!fn)
        return -1;
    pkg_status st;
    memset(&st, 0, sizeof st);
    mp_kernel_lock();
    uint64_t authid = kernel_get_ucred_authid(pid);
    kernel_set_ucred_authid(pid, AUTHID);
    int rc = fn(content_id, &st);
    kernel_set_ucred_authid(pid, authid);
    mp_kernel_unlock();
    if (rc != 0)
        return rc;
    memcpy(state, st.status, 15);
    *done = st.downloaded;
    *total = st.total;
    /* the raw fields: what a "whole" copy is is decided in maxpack_logic::pkginstall (the field may stay 0 for a local install) */
    *copy = st.local_copy_percent;
    *copy_only = st.copy_only;
    *code = st.error.code;
    return 0;
}
