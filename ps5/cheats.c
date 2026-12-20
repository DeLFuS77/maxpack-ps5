/* src/cheats.rs's side: read and write a running game's memory (DESIGN.md "Live cheats").
 *
 * The game is never attached or stopped: the virtual address is turned into a physical one by walking the game's
 * page tables (vmspace -> pmap -> 4 levels, large pages too), and the bytes are copied through the kernel's direct
 * map. Page protection plays no part, so this reaches code as well as data. The walk follows kernel_proc_getpaddr in
 * the ps5-payload-sdk's crt/kernel_procio.c (John Tornblom, idlesauce, sleirsgoevy; GPL-3.0; THIRD_PARTY_NOTICES).
 * The SDK's kernel_proc_copyin is not used: it tries mdbg first, whose writes report success without writing on
 * firmware 8.40 and later, and its last chunk can run past the buffer.
 *
 * Every kernel memory call of the payload that can race goes through mp_kernel_lock (the SDK's kernel R/W is not
 * thread-safe, sdk issue #93); ps5/saves.c takes it around its credential swaps too. */
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <ps5/kernel.h>
#include <ps5/mdbg.h>

/* Set by the SDK's crt at start-up (crt/kernel.c); not in its header. */
extern unsigned long KERNEL_ADDRESS_DMAP_BASE;

static pthread_mutex_t kernel_lock = PTHREAD_MUTEX_INITIALIZER;

void mp_kernel_lock(void) {
    pthread_mutex_lock(&kernel_lock);
}

void mp_kernel_unlock(void) {
    pthread_mutex_unlock(&kernel_lock);
}

#define PG_V 0x01ul
#define PG_PS 0x80ul
#define PG_FRAME 0xffffffffff000ul

/* The physical address of `vaddr` in `pid`, and how many bytes from it stay in the same page. 0, or -1. */
static int paddr_of(pid_t pid, uint64_t vaddr, uint64_t *paddr, uint64_t *plen) {
    intptr_t proc = kernel_get_proc(pid);
    uint64_t vmspace, pml4u, cr3;
    if (!proc || !KERNEL_OFFSET_VMSPACE_VM_PMAP || !KERNEL_ADDRESS_DMAP_BASE)
        return -1;
    if (kernel_copyout(proc + KERNEL_OFFSET_PROC_P_VMSPACE, &vmspace, sizeof vmspace) ||
        kernel_copyout(vmspace + KERNEL_OFFSET_VMSPACE_VM_PMAP + 0x20, &pml4u, sizeof pml4u) ||
        kernel_copyout(vmspace + KERNEL_OFFSET_VMSPACE_VM_PMAP + 0x28, &cr3, sizeof cr3))
        return -1;
    uint64_t pte = cr3;
    for (int bit = 39; bit >= 12; bit -= 9) {
        uint64_t index = (vaddr >> bit) & 0x1ff;
        pte &= PG_FRAME;
        /* pml4u - cr3 is the direct map's offset of the page tables (the SDK's walk). */
        if (kernel_copyout((intptr_t)(pml4u - cr3 + pte + index * 8), &pte, sizeof pte))
            return -1;
        if (!(pte & PG_V))
            return -1;
        if ((pte & PG_PS) || bit == 12) {
            uint64_t span = 1ul << bit;
            *paddr = (pte & ((1ul << 52) - span)) | (vaddr & (span - 1));
            *plen = span - (vaddr & (span - 1));
            return 0;
        }
    }
    return -1;
}

/* Copies `len` bytes between the game's `addr` and `buf`, page by page. 0, or -1 at the first page not mapped. */
static int copy_locked(pid_t pid, uint64_t addr, void *buf, size_t len, int write) {
    for (size_t i = 0; i < len;) {
        uint64_t paddr, plen;
        if (paddr_of(pid, addr + i, &paddr, &plen))
            return -1;
        size_t n = len - i < plen ? len - i : (size_t)plen;
        intptr_t k = (intptr_t)(KERNEL_ADDRESS_DMAP_BASE + paddr);
        int r = write ? kernel_copyin((uint8_t *)buf + i, k, n) : kernel_copyout(k, (uint8_t *)buf + i, n);
        if (r)
            return -1;
        i += n;
    }
    return 0;
}

/* Reads `len` bytes at the game's `addr`. 0, or -1. */
int mp_proc_read(int pid, uint64_t addr, void *buf, size_t len) {
    mp_kernel_lock();
    int r = copy_locked(pid, addr, buf, len, 0);
    mp_kernel_unlock();
    return r;
}

/* Writes `len` bytes at the game's `addr`. 0, or -1 (nothing past the first page that is not mapped). */
int mp_proc_write(int pid, uint64_t addr, const void *buf, size_t len) {
    mp_kernel_lock();
    int r = copy_locked(pid, addr, (void *)buf, len, 1);
    mp_kernel_unlock();
    return r;
}

/* The same read through mdbg, for the probe's comparison only. 0, or the SDK's code. */
int mp_proc_read_mdbg(int pid, uint64_t addr, void *buf, size_t len) {
    mp_kernel_lock();
    int r = mdbg_copyout(pid, addr, buf, len);
    mp_kernel_unlock();
    return r;
}

/* The load address of module `name` (e.g. "eboot.bin") in `pid`, or 0. A JSON object with what was tried goes to
 * `out` (handle, its map base and entry, and the same for handle 0, the main module). */
uint64_t mp_proc_module_base(int pid, const char *name, char *out, size_t cap) {
    uint32_t handle = 0;
    mp_kernel_lock();
    int rc = kernel_dynlib_handle(pid, name, &handle);
    uint64_t base = rc == 0 ? (uint64_t)kernel_dynlib_mapbase_addr(pid, handle) : 0;
    uint64_t entry = rc == 0 ? (uint64_t)kernel_dynlib_entry_addr(pid, handle) : 0;
    uint64_t base0 = (uint64_t)kernel_dynlib_mapbase_addr(pid, 0);
    uint64_t entry0 = (uint64_t)kernel_dynlib_entry_addr(pid, 0);
    mp_kernel_unlock();
    if (out && cap)
        snprintf(out, cap,
                 "{\"handle_rc\":%d,\"handle\":%u,\"mapbase\":\"0x%llx\",\"entry\":\"0x%llx\","
                 "\"mapbase0\":\"0x%llx\",\"entry0\":\"0x%llx\"}",
                 rc, handle, (unsigned long long)base, (unsigned long long)entry, (unsigned long long)base0,
                 (unsigned long long)entry0);
    return base;
}

/* The value finder's side (src/finder.rs): the game's memory that a program can write, as runs of pages. */

#define PG_RW 0x02ul
#define PG_U 0x04ul
#define PG_PWT 0x08ul
#define PG_PCD 0x10ul
/* No RAM of the console lies above this: a mapping past it is a device's, never read. */
#define PADDR_MAX (32ul << 30)

/* One run: `len` bytes from the game's `vaddr`, at physical `paddr` (contiguous in both). */
struct mp_run {
    uint64_t vaddr, paddr, len;
};

struct runs {
    struct mp_run *out;
    size_t cap, n;
};

static void add_run(struct runs *r, uint64_t vaddr, uint64_t paddr, uint64_t len) {
    if (r->n && r->n <= r->cap) {
        struct mp_run *last = &r->out[r->n - 1];
        if (last->vaddr + last->len == vaddr && last->paddr + last->len == paddr) {
            last->len += len;
            return;
        }
    }
    if (r->n < r->cap)
        r->out[r->n] = (struct mp_run){vaddr, paddr, len};
    r->n++;
}

/* Reads one page-table page (512 entries) at physical `frame` through the page tables' direct map. 0, or -1. */
static int table(uint64_t dmap, uint64_t frame, uint64_t *t) {
    mp_kernel_lock();
    int r = kernel_copyout((intptr_t)(dmap + (frame & PG_FRAME)), t, 4096);
    mp_kernel_unlock();
    return r ? -1 : 0;
}

static void walk(struct runs *r, uint64_t dmap, uint64_t frame, int bit, uint64_t va) {
    uint64_t t[512];
    if (table(dmap, frame, t))
        return;
    for (int i = 0; i < 512; i++) {
        uint64_t e = t[i], v = va | ((uint64_t)i << bit);
        /* Present, reachable from user mode and writable at every level; cached (a device's memory is not). */
        if ((e & (PG_V | PG_U | PG_RW)) != (PG_V | PG_U | PG_RW) || (e & (PG_PWT | PG_PCD)))
            continue;
        if (bit == 12 || (bit < 39 && (e & PG_PS))) {
            uint64_t span = 1ul << bit, pa = e & ((1ul << 52) - span);
            if (pa + span <= PADDR_MAX)
                add_run(r, v, pa, span);
        } else {
            walk(r, dmap, e, bit - 9, v);
        }
    }
}

/* The game's writable memory as runs, in address order: up to `cap` in `out`, and how many there are in `*n` (more
 * than `cap`: call again with room for them). Only the lower half (user space) is walked. 0, or -1. */
int mp_proc_runs(int pid, struct mp_run *out, size_t cap, size_t *n) {
    uint64_t vmspace, pml4u, cr3;
    mp_kernel_lock();
    intptr_t proc = kernel_get_proc(pid);
    int bad = !proc || !KERNEL_OFFSET_VMSPACE_VM_PMAP ||
              kernel_copyout(proc + KERNEL_OFFSET_PROC_P_VMSPACE, &vmspace, sizeof vmspace) ||
              kernel_copyout(vmspace + KERNEL_OFFSET_VMSPACE_VM_PMAP + 0x20, &pml4u, sizeof pml4u) ||
              kernel_copyout(vmspace + KERNEL_OFFSET_VMSPACE_VM_PMAP + 0x28, &cr3, sizeof cr3);
    mp_kernel_unlock();
    if (bad)
        return -1;
    uint64_t dmap = pml4u - cr3, top[512];
    if (table(dmap, cr3, top))
        return -1;
    struct runs r = {out, cap, 0};
    for (int i = 0; i < 256; i++) {
        uint64_t e = top[i];
        if ((e & (PG_V | PG_U | PG_RW)) == (PG_V | PG_U | PG_RW))
            walk(&r, dmap, e, 30, (uint64_t)i << 39);
    }
    *n = r.n;
    return 0;
}

/* Reads `len` bytes of RAM at physical `paddr` (from mp_proc_runs). 0, or -1. */
int mp_phys_read(uint64_t paddr, void *buf, size_t len) {
    if (!KERNEL_ADDRESS_DMAP_BASE || paddr + len > PADDR_MAX)
        return -1;
    mp_kernel_lock();
    int r = kernel_copyout((intptr_t)(KERNEL_ADDRESS_DMAP_BASE + paddr), buf, len);
    mp_kernel_unlock();
    return r ? -1 : 0;
}
