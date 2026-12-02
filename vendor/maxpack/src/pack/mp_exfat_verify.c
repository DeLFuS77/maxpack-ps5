// SPDX-License-Identifier: GPL-3.0-or-later
// The quick verify of a MaxPack .exfat (see mp_exfat.h): the layout, then the core every MaxPack image shares
// (mp_maximg_verify_source: every file maxpack.sums lists read once and hashed, then the files it does not
// list). MaxPack for the console builds this file too: no global state (not mp_cancel_check, not mp_parallel)
// and no OS call outside mp_platform.h.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "mp_exfat.h"
#include "mp_exfat_fmt.h"
#include "mp_maximg.h"
#include "mp_source_impl.h"
#include "mp_sums.h"

int mp_exfat_verify_quick(const char *path, const mp_qv_progress *progress, const mp_qv_cancel *cancel,
                          mp_qv_report *report, mp_err *e) {
    memset(report, 0, sizeof *report);
    mp_exfat_layout l;
    if (mp_exfat_check_layout(path, &l, e) != 0) {
        // a layout MaxPack does not write is no damage when the image is another tool's: it has no maxpack.sums
        mp_source *o = NULL;
        mp_err oe = {{0}};
        int foreign = mp_exfat_open(path, &o, &oe) == 0 && mp_source_find(o, MP_EXFAT_SUMS) < 0;
        if (o) mp_source_close(o);
        if (!foreign) return MP_QV_ERROR;
        mp_err_set(e, "%s cannot be verified: it was not made by MaxPack (it has no %s)", path, MP_EXFAT_SUMS);
        return MP_QV_NOT_MAXPACK;
    }
    mp_source *src = NULL;
    if (mp_exfat_open(path, &src, e) != 0) return MP_QV_ERROR;
    int rc = mp_maximg_verify_source(src, path, progress, cancel, report, e);
    mp_source_close(src);
    return rc;
}
