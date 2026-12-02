// SPDX-License-Identifier: GPL-3.0-or-later
// The name rule and the layout check of a MaxPack .ffpkg image (docs/ffpkg-image.md). Built by MaxPack for the
// console too: no global state and no OS call outside mp_platform.h.
//
// The superblock checks port those of validate_sblock in FreeBSD's sys/ufs/ffs/ffs_subr.c (releng/14.3, the
// UFS2 path without UFS_ALTSBLK, UFS_NOCSUM or UFS_NOWARNFAIL, so its warnings fail too), and the cylinder-group
// offsets those of initcg in sbin/newfs/mkfs.c; both are BSD-licensed (see THIRD_PARTY_NOTICES).
#include <stdlib.h>
#include <string.h>

#include "mp_ffpkg.h"
#include "mp_maximg.h"
#include "mp_platform.h"
#include "mp_ufs2_fmt.h"

#define BS ((uint64_t)MP_UFS2_BSIZE)
#define SBSIZE 8192u          // SBLOCKSIZE: the bytes of a superblock MaxPack writes and compares
#define FS_SIZEOF 1376u       // sizeof(struct fs)
#define CG_SIZEOF 168u        // sizeof(struct cg)
#define DEV_BSIZE 512u
#define CG_MAGIC 0x090255u
#define MAXPHYS (1u << 20)

// struct fs, by byte offset
#define FS_SBLKNO 8
#define FS_CBLKNO 12
#define FS_IBLKNO 16
#define FS_DBLKNO 20
#define FS_OLD_CGOFFSET 24
#define FS_OLD_CGMASK 28
#define FS_NCG 44
#define FS_BSIZE 48
#define FS_FSIZE 52
#define FS_FRAG 56
#define FS_MINFREE 60
#define FS_BMASK 72
#define FS_FMASK 76
#define FS_BSHIFT 80
#define FS_FSHIFT 84
#define FS_MAXCONTIG 88
#define FS_FRAGSHIFT 96
#define FS_FSBTODB 100
#define FS_SBSIZE 104
#define FS_NINDIR 116
#define FS_INOPB 120
#define FS_ID 144
#define FS_CSSIZE 156
#define FS_CGSIZE 160
#define FS_OLD_CPG 180
#define FS_IPG 184
#define FS_FPG 188
#define FS_CLEAN 209
#define FS_VOLNAME 680
#define FS_MAXBSIZE 860
#define FS_METASPACE 880
#define FS_ACTUALLOC 992
#define FS_SBLOCKLOC 1000
#define FS_CSTOTAL 1008       // cs_ndir, cs_nbfree, cs_nifree, cs_nffree (int64)
#define FS_TIME 1072
#define FS_SIZE 1080
#define FS_DSIZE 1088
#define FS_CSADDR 1096
#define FS_METACKHASH 1308
#define FS_FLAGS 1312
#define FS_CONTIGSUMSIZE 1316
#define FS_MAXSYMLINKLEN 1320
#define FS_MAXFILESIZE 1328
#define FS_QBMASK 1336
#define FS_QFMASK 1344
#define FS_MAGIC 1372

// struct cg, by byte offset
#define CG_MAGIC_AT 4
#define CG_CGX 12
#define CG_NDBLK 20
#define CG_CS 24              // cs_ndir, cs_nbfree, cs_nifree, cs_nffree (int32)
#define CG_IUSEDOFF 92
#define CG_FREEOFF 96
#define CG_NEXTFREEOFF 100
#define CG_CLUSTERSUMOFF 104
#define CG_CLUSTEROFF 108
#define CG_NCLUSTERBLKS 112
#define CG_NIBLK 116
#define CG_INITEDIBLK 120

static uint32_t rd32(const uint8_t *p) {
    return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}
static uint64_t rd64(const uint8_t *p) { return (uint64_t)rd32(p) | (uint64_t)rd32(p + 4) << 32; }
static int32_t s32(const uint8_t *p) { return (int32_t)rd32(p); }
static int64_t s64(const uint8_t *p) { return (int64_t)rd64(p); }

int mp_ffpkg_image_name_ok(const char *path) { return mp_maximg_name_ok(path, ".ffpkg", MP_FFPKG_STEM_MAX); }

static int bad(mp_err *e, const char *path, const char *why) {
    mp_err_set(e, "%s: invalid UFS2 layout (%s)", path, why);
    return -1;
}

static int64_t ilog2(int64_t v) {   // ILOG2 of ffs_subr.c: fls(v) - 1
    int64_t r = -1;
    for (; v > 0; v >>= 1) r++;
    return r;
}
static int pow2(int64_t v) { return v > 0 && (v & (v - 1)) == 0; }

// validate_sblock (ffs_subr.c, releng/14.3) for a UFS2 superblock read at its standard place: the name of the
// first field that fails, or NULL.
static const char *validate_sblock(const uint8_t *sb) {
#define CHK(cond, what) \
    if (cond) return "superblock: " what
    const int64_t sectorsize = DEV_BSIZE;
    int64_t bsize = s32(sb + FS_BSIZE), fsize = s32(sb + FS_FSIZE), frag = s32(sb + FS_FRAG);
    int64_t fpg = s32(sb + FS_FPG), ipg = rd32(sb + FS_IPG), ncg = rd32(sb + FS_NCG), inopb = rd32(sb + FS_INOPB);
    int64_t nifree = s64(sb + FS_CSTOTAL + 16), ndir = s64(sb + FS_CSTOTAL), sbsize = s32(sb + FS_SBSIZE);
    int64_t actual = s64(sb + FS_ACTUALLOC), maxbsize = s32(sb + FS_MAXBSIZE);
    int64_t cgoffset = s32(sb + FS_OLD_CGOFFSET), cgmask = s32(sb + FS_OLD_CGMASK);
    int64_t contigsumsize = s32(sb + FS_CONTIGSUMSIZE), maxcontig = s32(sb + FS_MAXCONTIG);
    CHK(actual != MP_UFS2_SBLOCK && actual != 0, "fs_sblockactualloc");
    CHK(s64(sb + FS_SBLOCKLOC) != MP_UFS2_SBLOCK, "fs_sblockloc");
    CHK(s32(sb + FS_MAXSYMLINKLEN) != (12 + 3) * 8, "fs_maxsymlinklen");
    CHK(s32(sb + FS_NINDIR) != bsize / 8, "fs_nindir");
    CHK(inopb != bsize / 256, "fs_inopb");
    CHK(bsize < 4096, "fs_bsize");
    CHK(bsize > 65536, "fs_bsize");
    CHK(bsize < (FS_SIZEOF + DEV_BSIZE - 1) / DEV_BSIZE * DEV_BSIZE, "fs_bsize");
    CHK(!pow2(bsize), "fs_bsize");
    CHK(frag < 1, "fs_frag");
    CHK(frag > 8, "fs_frag");
    CHK(fsize <= 0 || frag != bsize / fsize, "fs_frag");
    CHK(fsize < sectorsize, "fs_fsize");
    CHK(fsize * frag != bsize, "fs_fsize");
    CHK(!pow2(fsize), "fs_fsize");
    CHK(fpg < 3 * frag, "fs_fpg");
    CHK(ncg < 1, "fs_ncg");
    CHK(ipg < inopb, "fs_ipg");
    CHK((uint64_t)ipg * (uint64_t)ncg > (1ull << 32) - (uint64_t)inopb, "fs_ipg");
    CHK(nifree < 0, "fs_cstotal.cs_nifree");
    CHK(nifree > ipg * ncg, "fs_cstotal.cs_nifree");
    CHK(ndir < 0, "fs_cstotal.cs_ndir");
    CHK(ndir > ipg * ncg - nifree, "fs_cstotal.cs_ndir");
    CHK(sbsize > (int64_t)SBSIZE, "fs_sbsize");
    CHK(sbsize < (int64_t)FS_SIZEOF, "fs_sbsize");
    if (maxbsize == 0) maxbsize = bsize;   // its fix for misconfigured file systems
    CHK(maxbsize < bsize, "fs_maxbsize");
    CHK(!pow2(maxbsize), "fs_maxbsize");
    CHK(maxbsize > 16 * bsize, "fs_maxbsize");
    CHK(s32(sb + FS_BMASK) != (int32_t)~(bsize - 1), "fs_bmask");
    CHK(s32(sb + FS_FMASK) != (int32_t)~(fsize - 1), "fs_fmask");
    CHK(s64(sb + FS_QBMASK) != ~(int64_t)s32(sb + FS_BMASK), "fs_qbmask");
    CHK(s64(sb + FS_QFMASK) != ~(int64_t)s32(sb + FS_FMASK), "fs_qfmask");
    CHK(s32(sb + FS_BSHIFT) != ilog2(bsize), "fs_bshift");
    CHK(s32(sb + FS_FSHIFT) != ilog2(fsize), "fs_fshift");
    CHK(s32(sb + FS_FRAGSHIFT) != ilog2(frag), "fs_fragshift");
    CHK(s32(sb + FS_FSBTODB) != ilog2(fsize / sectorsize), "fs_fsbtodb");
    CHK(cgoffset < 0, "fs_old_cgoffset");
    CHK(cgoffset > 0 && ~cgmask < 0, "fs_old_cgoffset");
    CHK(cgoffset * ~cgmask > fpg, "fs_old_cgoffset");
    int64_t old_cpg = s32(sb + FS_OLD_CPG);
    int64_t cgsize_need = CG_SIZEOF + old_cpg * 4 + old_cpg * 2 + (ipg + 7) / 8 + (fpg + 7) / 8 + 4 +
                          (contigsumsize <= 0 ? 0 : contigsumsize * 4 + ((fpg / frag) + 7) / 8);
    CHK(cgsize_need > bsize, "CGSIZE");
    CHK(sbsize % sectorsize != 0, "fs_sbsize");
    CHK(ipg % inopb != 0, "fs_ipg");
    int64_t sblkno = s32(sb + FS_SBLKNO), cblkno = s32(sb + FS_CBLKNO), iblkno = s32(sb + FS_IBLKNO);
    int64_t dblkno = s32(sb + FS_DBLKNO), cgsize = s32(sb + FS_CGSIZE);
    CHK(sblkno != ((MP_UFS2_SBLOCK + SBSIZE + fsize - 1) / fsize + frag - 1) / frag * frag, "fs_sblkno");
    CHK(cblkno != sblkno + ((SBSIZE + fsize - 1) / fsize + frag - 1) / frag * frag, "fs_cblkno");
    CHK(iblkno != cblkno + frag, "fs_iblkno");
    CHK(dblkno != iblkno + ipg / (inopb * frag), "fs_dblkno");
    CHK(cgsize > bsize, "fs_cgsize");
    CHK(cgsize < fsize, "fs_cgsize");
    CHK(cgsize % fsize != 0, "fs_cgsize");
    int64_t metaspace = s64(sb + FS_METASPACE);
    CHK(metaspace < 0, "fs_metaspace");
    CHK(metaspace > fpg / 2, "fs_metaspace");
    CHK(s32(sb + FS_MINFREE) > 99, "fs_minfree");
    uint64_t maxfilesize = (uint64_t)bsize * 12 - 1, sizepb = (uint64_t)bsize;
    for (int i = 0; i < 3; i++) {
        sizepb *= (uint64_t)(bsize / 8);
        maxfilesize += sizepb;
    }
    CHK(rd64(sb + FS_MAXFILESIZE) > maxfilesize, "fs_maxfilesize");
    int64_t size = s64(sb + FS_SIZE), csaddr = s64(sb + FS_CSADDR), cssize = s32(sb + FS_CSSIZE);
    CHK(size < 8 * frag, "fs_size");
    CHK(size <= (ncg - 1) * fpg, "fs_size");
    CHK(size > ncg * fpg, "fs_size");
    CHK(csaddr < 0, "fs_csaddr");
    CHK(cssize != (ncg * 16 + fsize - 1) / fsize * fsize, "fs_cssize");
    int64_t csend = csaddr + (cssize + fsize - 1) / fsize;
    CHK(csend > size, "fs_csaddr");
    CHK(csaddr < (csaddr / fpg) * fpg + dblkno, "fs_csaddr");
    CHK(csend / fpg > csaddr / fpg, "fs_csaddr");
    CHK(maxcontig < 0, "fs_maxcontig");
    CHK(maxcontig > (256 > MAXPHYS / bsize ? 256 : MAXPHYS / bsize), "fs_maxcontig");
    CHK(maxcontig == 0 && contigsumsize != 0, "fs_contigsumsize");
    CHK(maxcontig > 1 && contigsumsize != (maxcontig < 16 ? maxcontig : 16), "fs_contigsumsize");
    return NULL;
#undef CHK
}

static int read_exact(mp_file *f, void *buf, size_t n, uint64_t off, const char *path, mp_err *e) {
    size_t got = 0;
    if (mp_file_pread(f, buf, n, off, &got, e) != 0) return -1;
    if (got != n) return bad(e, path, "the file is cut short");
    return 0;
}

static uint64_t popcount_bits(const uint8_t *map, uint64_t n) {
    uint64_t c = 0;
    for (uint64_t i = 0; i < n; i++) c += (map[i >> 3] >> (i & 7)) & 1;
    return c;
}

int mp_ffpkg_check_layout(const char *path, mp_ffpkg_layout *l, mp_err *e) {
    memset(l, 0, sizeof *l);
    mp_file *f = NULL;
    uint8_t *sb = NULL, *cp = NULL, *cg = NULL, *cs = NULL;
    char what[64];
    int rc = -1;
    uint64_t size = 0;
    if (mp_file_open_read(path, &f, e) != 0) return -1;
    sb = malloc(SBSIZE);
    cp = malloc(SBSIZE);
    cg = malloc(BS);
    if (!sb || !cp || !cg) {
        mp_err_set(e, "out of memory");
        goto done;
    }
    if (mp_file_size(f, &size, e) != 0 || read_exact(f, sb, SBSIZE, MP_UFS2_SBLOCK, path, e) != 0) goto done;

    // 1. The superblock MaxPack writes, and what FreeBSD checks of any.
    const char *why = NULL;
    if (rd32(sb + FS_MAGIC) != MP_UFS2_MAGIC) why = "superblock: fs_magic";
    else if (s64(sb + FS_SBLOCKLOC) != MP_UFS2_SBLOCK) why = "superblock: fs_sblockloc";
    else if (s32(sb + FS_BSIZE) != (int32_t)BS || s32(sb + FS_FSIZE) != (int32_t)BS) why = "superblock: fs_bsize";
    else if (s32(sb + FS_FRAG) != 1) why = "superblock: fs_frag";
    else if (s32(sb + FS_FLAGS) != 0) why = "superblock: fs_flags";
    else if (rd32(sb + FS_METACKHASH) != 0) why = "superblock: fs_metackhash";
    else if (sb[FS_CLEAN] != 1) why = "superblock: fs_clean";
    if (!why) why = validate_sblock(sb);
    if (why) {
        bad(e, path, why);
        goto done;
    }
    uint64_t fs_size = rd64(sb + FS_SIZE);
    uint32_t ncg = rd32(sb + FS_NCG), fpg = rd32(sb + FS_FPG), ipg = rd32(sb + FS_IPG);
    uint32_t dblkno = rd32(sb + FS_DBLKNO), cssize = rd32(sb + FS_CSSIZE);
    if (fs_size > UINT64_MAX / BS || fs_size * BS != size) why = "superblock: fs_size is not the file's size";
    else if (rd32(sb + FS_SBLKNO) != 2 || rd32(sb + FS_CBLKNO) != 3 || rd32(sb + FS_IBLKNO) != 4)
        why = "superblock: fs_sblkno";
    else if (ipg != ((fpg + 1u) / 2u + 255u) / 256u * 256u) why = "superblock: fs_ipg";
    else if (dblkno != 4 + ipg / 256) why = "superblock: fs_dblkno";
    else if (s32(sb + FS_CGSIZE) != (int32_t)BS) why = "superblock: fs_cgsize";
    else if (fs_size % fpg != 0 && fs_size % fpg <= dblkno) why = "superblock: the last cylinder group";
    else if (rd64(sb + FS_CSADDR) != dblkno) why = "superblock: fs_csaddr";
    if (why) {
        bad(e, path, why);
        goto done;
    }
    l->size = size;
    l->fs_size = fs_size;
    l->dsize = rd64(sb + FS_DSIZE);
    l->csaddr = rd64(sb + FS_CSADDR);
    l->ndir = rd64(sb + FS_CSTOTAL);
    l->nbfree = rd64(sb + FS_CSTOTAL + 8);
    l->nifree = rd64(sb + FS_CSTOTAL + 16);
    l->ncg = ncg;
    l->fpg = fpg;
    l->ipg = ipg;
    l->sblkno = rd32(sb + FS_SBLKNO);
    l->cblkno = rd32(sb + FS_CBLKNO);
    l->iblkno = rd32(sb + FS_IBLKNO);
    l->dblkno = dblkno;
    l->cssize = cssize;
    l->id[0] = rd32(sb + FS_ID);
    l->id[1] = rd32(sb + FS_ID + 4);
    l->time = s64(sb + FS_TIME);
    memcpy(l->volname, sb + FS_VOLNAME, sizeof l->volname - 1);
    l->volname[sizeof l->volname - 1] = 0;

    // 2. Every cylinder group: its header as initcg lays it out, and its free count against its map and the
    // summary.
    if (!(cs = malloc(cssize))) {
        mp_err_set(e, "out of memory");
        goto done;
    }
    if (read_exact(f, cs, cssize, l->csaddr * BS, path, e) != 0) goto done;
    uint32_t freeoff = CG_SIZEOF + (ipg + 7) / 8, nextfree = freeoff + (fpg + 7) / 8;
    uint32_t sumoff = (nextfree + 3) / 4 * 4 - 4, clusteroff = sumoff + (16 + 1) * 4;
    uint32_t endoff = clusteroff + (fpg + 7) / 8;
    int64_t tot[4] = {0, 0, 0, 0};
    for (uint32_t c = 0; c < ncg; c++) {
        uint64_t base = (uint64_t)c * fpg, ndblk = fs_size - base < fpg ? fs_size - base : fpg;
        if (read_exact(f, cg, BS, (base + 3) * BS, path, e) != 0) goto done;
        why = NULL;
        if (rd32(cg + CG_MAGIC_AT) != CG_MAGIC) why = "magic";
        else if (rd32(cg + CG_CGX) != c) why = "cg_cgx";
        else if (rd32(cg + CG_NDBLK) != ndblk) why = "cg_ndblk";
        else if (rd32(cg + CG_NIBLK) != ipg) why = "cg_niblk";
        else if (rd32(cg + CG_INITEDIBLK) > ipg) why = "cg_initediblk";
        else if (rd32(cg + CG_IUSEDOFF) != CG_SIZEOF || rd32(cg + CG_FREEOFF) != freeoff ||
                 rd32(cg + CG_CLUSTERSUMOFF) != sumoff || rd32(cg + CG_CLUSTEROFF) != clusteroff ||
                 rd32(cg + CG_NEXTFREEOFF) != endoff)
            why = "its maps' offsets";
        else if (rd32(cg + CG_NCLUSTERBLKS) != ndblk) why = "cg_nclusterblks";
        else if (popcount_bits(cg + freeoff, ndblk) != rd32(cg + CG_CS + 4)) why = "its free blocks";
        else if (rd32(cg + CG_CS + 12) != 0) why = "its free frags";
        if (why) {
            snprintf(what, sizeof what, "cylinder group %u: %s", c, why);
            bad(e, path, what);
            goto done;
        }
        if (memcmp(cg + CG_CS, cs + 16ull * c, 16) != 0) {
            snprintf(what, sizeof what, "summary: cylinder group %u", c);
            bad(e, path, what);
            goto done;
        }
        for (int k = 0; k < 4; k++) tot[k] += s32(cg + CG_CS + 4 * k);
    }
    // fs_cstotal: cs_ndir, cs_nbfree, cs_nifree, cs_nffree
    for (int k = 0; k < 4; k++)
        if (s64(sb + FS_CSTOTAL + 8 * k) != tot[k]) {
            bad(e, path, "summary: fs_cstotal");
            goto done;
        }

    // 3. Every copy of the superblock: the primary but for fs_sblockactualloc, its own byte offset.
    for (uint32_t c = 0; c < ncg; c++) {
        uint64_t at = ((uint64_t)c * fpg + 2) * BS;
        if (read_exact(f, cp, SBSIZE, at, path, e) != 0) goto done;
        if (rd64(cp + FS_ACTUALLOC) != at || memcmp(cp, sb, FS_ACTUALLOC) != 0 ||
            memcmp(cp + FS_ACTUALLOC + 8, sb + FS_ACTUALLOC + 8, SBSIZE - FS_ACTUALLOC - 8) != 0) {
            snprintf(what, sizeof what, "backup superblock %u", c);
            bad(e, path, what);
            goto done;
        }
    }
    rc = 0;
done:
    if (rc != 0) memset(l, 0, sizeof *l);
    free(sb);
    free(cp);
    free(cg);
    free(cs);
    mp_file_close(f);
    return rc;
}
