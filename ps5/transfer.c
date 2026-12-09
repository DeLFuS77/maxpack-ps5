/* src/transfer.rs's side of "transfer a save to another console" (DESIGN.md "Transfer to another console").
 * Step 1: derive a Data Transfer session key pair from the console's own secure path.
 *
 * A retail PS5's "Data Transfer" (Settings > System > System Software > Data Transfer) opens each TCP channel with a
 * 64-byte exchange (16 random bytes per side) and keys it with a pair the console's /dev/ncdt device derives. A PC
 * posing as the source console cannot derive those keys itself; this jailbroken console does it with ioctl
 * 0xC04C4E03, run with the credentials of SceShellCore, the process Sony's own Data Transfer runs as.
 *
 * The /dev/ncdt ioctl, its 0x4C-byte buffer layout and the SceShellCore-credentials requirement were learned from
 * earthonion's GarlicTransfer (garlic-worker, GPL-3.0; THIRD_PARTY_NOTICES). This is MaxPack's own implementation of
 * those interoperability facts; no code was copied. */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/sysctl.h>
#include <unistd.h>
#include <ps5/kernel.h>

/* FreeBSD kinfo_proc layout (the fields GarlicTransfer scans too): ki_structsize (u32) at 0, ki_pid (i32) at 0x48,
 * ki_comm (a NUL-terminated name) at 0x1bf. */
#define KI_STRUCTSIZE 0x000
#define KI_PID        0x048
#define KI_COMM       0x1bf

/* The pid of SceShellCore, or -1. Enumerates every process with sysctl KERN_PROC and matches ki_comm exactly
 * ("SceShellCore" plus its NUL, 13 bytes). */
int mp_transfer_shellcore_pid(void) {
    int mib[3] = { CTL_KERN, KERN_PROC, KERN_PROC_PROC };
    size_t len = 0;
    if (sysctl(mib, 3, NULL, &len, NULL, 0) != 0)
        return -1;
    len += len / 8 + 0x1000; /* slack for processes that start between the two calls */
    uint8_t *buf = malloc(len);
    if (!buf)
        return -1;
    if (sysctl(mib, 3, buf, &len, NULL, 0) != 0) {
        free(buf);
        return -1;
    }
    int found = -1;
    for (size_t off = 0; off + KI_COMM + 16 <= len;) {
        uint32_t size;
        memcpy(&size, buf + off + KI_STRUCTSIZE, sizeof size);
        if (size < KI_COMM + 16 || off + size > len)
            break;
        if (memcmp(buf + off + KI_COMM, "SceShellCore", 13) == 0)
            memcpy(&found, buf + off + KI_PID, sizeof found);
        off += size;
    }
    free(buf);
    return found;
}

/* Derives a Data Transfer session key pair. `in` is 32 bytes (the two 16-byte handshake values, client then server);
 * `out` gets 40 bytes (key1 16, key2 16, nonce1 4, nonce2 4) on success. The /dev/ncdt ioctl runs with SceShellCore's
 * credentials (authid, caps, attrs), which are put back right after. A JSON diagnosis is written to `diag` (the
 * SceShellCore pid, the device fd, the ioctl's result and errno, the device's status word, and whether it succeeded).
 * 0 on success; -errno when the device will not open, else -1. */
int mp_transfer_derive(const uint8_t *in, uint8_t *out, char *diag, size_t cap) {
    int pid_sc = mp_transfer_shellcore_pid();
    if (pid_sc < 0) {
        snprintf(diag, cap, "{\"shellcore_pid\":-1,\"ok\":false}");
        return -ESRCH;
    }
    pid_t self = getpid();
    uint64_t authid0 = kernel_get_ucred_authid(self);
    uint8_t caps0[16], attrs0[32], caps[16], attrs[32];
    kernel_get_ucred_caps(self, caps0);
    kernel_get_ucred_attrs(self, attrs0);
    kernel_get_ucred_caps(pid_sc, caps);
    kernel_get_ucred_attrs(pid_sc, attrs);
    uint64_t authid_sc = kernel_get_ucred_authid(pid_sc);
    kernel_set_ucred_authid(self, authid_sc);
    kernel_set_ucred_caps(self, caps);
    kernel_set_ucred_attrs(self, attrs);

    uint8_t req[0x4c];
    memset(req, 0, sizeof req);
    memcpy(req, in, 32);
    int fd = open("/dev/ncdt", O_RDWR);
    int open_errno = errno;
    int code = fd < 0 ? -1 : ioctl(fd, 0xC04C4E03, req);
    int io_errno = errno;
    if (fd >= 0)
        close(fd);
    uint32_t status = 1;
    memcpy(&status, req + 0x48, sizeof status);

    kernel_set_ucred_authid(self, authid0);
    kernel_set_ucred_caps(self, caps0);
    kernel_set_ucred_attrs(self, attrs0);

    int ok = fd >= 0 && code == 0 && status == 0;
    if (ok)
        memcpy(out, req + 0x20, 40);
    memset(req, 0, sizeof req);
    snprintf(diag, cap,
        "{\"shellcore_pid\":%d,\"ncdt_fd\":%d,\"open_errno\":%d,\"ioctl\":%d,\"ioctl_errno\":%d,"
        "\"status\":%u,\"ok\":%s}",
        pid_sc, fd, fd < 0 ? open_errno : 0, code, io_errno, (unsigned)status, ok ? "true" : "false");
    return ok ? 0 : (fd < 0 ? -open_errno : -1);
}
