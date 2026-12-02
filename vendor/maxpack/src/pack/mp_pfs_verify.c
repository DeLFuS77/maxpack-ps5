// SPDX-License-Identifier: GPL-3.0-or-later
// The quick verify of a MaxPack .ffpfs and .ffpfsc (see mp_ffpfs.h): the layout of each, then the core every MaxPack
// image shares (mp_maximg_verify_laid_out: every file maxpack.sums lists read once through the PFS reader and
// hashed, then the files it does not list). MaxPack for the console builds this file too: no global state (not
// mp_cancel_check, not mp_parallel) and no OS call outside mp_platform.h.
#include "mp_ffpfs.h"
#include "mp_maximg.h"

static int ffpfs_layout(const char *path, mp_err *e) {
    mp_pfs_layout l;
    return mp_ffpfs_check_layout(path, &l, e);
}

static int ffpfsc_layout(const char *path, mp_err *e) {
    mp_ffpfsc_layout l;
    return mp_ffpfsc_check_layout(path, &l, e);
}

int mp_ffpfs_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                          mp_qv_report *report, mp_err *e) {
    return mp_maximg_verify_laid_out(path, MP_MAXIMG_FFPFS, ffpfs_layout, progress, cancel, report, e);
}

int mp_ffpfsc_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                           mp_qv_report *report, mp_err *e) {
    return mp_maximg_verify_laid_out(path, MP_MAXIMG_FFPFSC, ffpfsc_layout, progress, cancel, report, e);
}
