// SPDX-License-Identifier: GPL-3.0-or-later
// The quick verify of a MaxPack .ffpkg (see mp_ffpkg.h): the layout, then the core every MaxPack image shares
// (mp_maximg_verify_laid_out: every file maxpack.sums lists read once and hashed, then the files it does not
// list). MaxPack for the console builds this file too: no global state (not mp_cancel_check, not mp_parallel)
// and no OS call outside mp_platform.h.
#include "mp_ffpkg.h"
#include "mp_maximg.h"

static int layout_of(const char *path, mp_err *e) {
    mp_ffpkg_layout l;
    return mp_ffpkg_check_layout(path, &l, e);
}

int mp_ffpkg_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                          mp_qv_report *report, mp_err *e) {
    return mp_maximg_verify_laid_out(path, MP_MAXIMG_FFPKG, layout_of, progress, cancel, report, e);
}
