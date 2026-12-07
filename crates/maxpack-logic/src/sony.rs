//! Installed games of the console (Sony's own installs, and FPKGs installed through the system):
//! MaxPack never registers, mounts or uninstalls a title id one of them uses (design: never touch
//! the installed games).

/// What a look (`lstat`) at a path says.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Look {
    /// ENOENT or ENOTDIR: nothing there.
    Absent,
    /// Something is there.
    Present,
    /// Any other error (a drive that answers badly): it may be there.
    Unknown,
}

/// The paths that show a real install of title `tid`: `/user/app/<TID>/app.pkg` (MaxPack and the
/// other mounters only stage `sce_sys` there) and the copy on an M.2 or USB extended drive,
/// `/mnt/ext0/user/app/<TID>` and `/mnt/ext1/user/app/<TID>`.
pub fn install_paths(tid: &str) -> [String; 3] {
    [format!("/user/app/{tid}/app.pkg"), format!("/mnt/ext0/user/app/{tid}"), format!("/mnt/ext1/user/app/{tid}")]
}

/// The first of `install_paths` that shows an installed copy: present, or unknown (an error other
/// than ENOENT/ENOTDIR protects). None when every one is absent.
pub fn installed_copy(tid: &str, mut look: impl FnMut(&str) -> Look) -> Option<String> {
    install_paths(tid).into_iter().find(|p| look(p) != Look::Absent)
}

/// The titles a scan pass staged, looked at again right before sceAppInstUtilAppInstallAll (which registers every
/// folder of /user/app): those still clear go on, in their order; those an install of the console started on since
/// they were staged (its Package Installer, say) step aside, each with the path that shows its installed copy.
pub fn split_staged(tids: &[String], mut look: impl FnMut(&str) -> Look) -> (Vec<String>, Vec<(String, String)>) {
    let (mut go, mut aside) = (Vec::new(), Vec::new());
    for tid in tids {
        match installed_copy(tid, &mut look) {
            Some(p) => aside.push((tid.clone(), p)),
            None => go.push(tid.clone()),
        }
    }
    (go, aside)
}

/// What MaxPack's staging writes into `/user/app/<TID>` (src/register.rs `register`), and takes back out when an
/// install of that title started before the pass's sceAppInstUtilAppInstallAll: never an installer's own file.
pub fn staged_paths(tid: &str) -> [String; 2] {
    [format!("/user/app/{tid}/sce_sys"), format!("/user/app/{tid}/icon0.png")]
}

/// A mount's source (statfs f_mntfromname, read as lossy UTF-8) is `want`, or a prefix of it that statfs cut short
/// (`cut`); a cut inside a character of several bytes leaves U+FFFD at the end, which is not compared.
pub fn mount_from_is(from: &str, cut: bool, want: &str) -> bool {
    let head = if cut { from.trim_end_matches('\u{FFFD}') } else { from };
    from == want || (cut && !head.is_empty() && want.starts_with(head))
}

/// The top mount at `/system_ex/app/<TID>` (its statfs `fsid`) is MaxPack's own: that very nullfs or backport overlay
/// this run of MaxPack mounted there (`made`: the fsid and source of each), or a nullfs of a folder in its cache
/// `caches` (a `.pkg`'s or a `.p5z`'s `app0`, which no other tool mounts), also from an earlier run. Only such a mount
/// is taken back once an installed copy of the title shows: another tool's mount of the same game folder (another
/// fsid), or the system's mount of the installed game, stays.
pub fn ours_at_system_ex(fstype: &str, from: &str, cut: bool, fsid: u64, made: &[(u64, String)], caches: &str) -> bool {
    match fstype {
        "nullfs" | "unionfs" if made.iter().any(|(id, m)| *id == fsid && mount_from_is(from, cut, m)) => true,
        "nullfs" => from.strip_prefix(caches).is_some_and(|rest| rest.starts_with('/') && rest.len() > 1),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn tree(entries: &[(&str, Look)]) -> impl FnMut(&str) -> Look {
        let m: HashMap<String, Look> = entries.iter().map(|(p, l)| (p.to_string(), *l)).collect();
        move |p: &str| *m.get(p).unwrap_or(&Look::Absent)
    }

    #[test]
    fn install_paths_of_a_title() {
        assert_eq!(install_paths("PPSA01234"), [
            "/user/app/PPSA01234/app.pkg".to_string(),
            "/mnt/ext0/user/app/PPSA01234".to_string(),
            "/mnt/ext1/user/app/PPSA01234".to_string(),
        ]);
    }

    #[test]
    fn an_installed_copy_protects_the_title() {
        let t = "PPSA01234";
        // Nothing installed: a staged sce_sys of a mounter is not an install.
        assert_eq!(installed_copy(t, tree(&[("/user/app/PPSA01234/sce_sys/param.json", Look::Present)])), None);
        assert_eq!(installed_copy(t, tree(&[])), None);
        // Installed on the internal SSD, on the M.2 drive, on a USB extended drive.
        for p in ["/user/app/PPSA01234/app.pkg", "/mnt/ext0/user/app/PPSA01234", "/mnt/ext1/user/app/PPSA01234"] {
            assert_eq!(installed_copy(t, tree(&[(p, Look::Present)])).as_deref(), Some(p), "{p}");
            // An error other than ENOENT/ENOTDIR protects too.
            assert_eq!(installed_copy(t, tree(&[(p, Look::Unknown)])).as_deref(), Some(p), "{p}");
        }
        // The first one that shows it is named; another title's install does not count.
        let both = [("/mnt/ext1/user/app/PPSA01234", Look::Present), ("/user/app/PPSA01234/app.pkg", Look::Unknown)];
        assert_eq!(installed_copy(t, tree(&both)).as_deref(), Some("/user/app/PPSA01234/app.pkg"));
        assert_eq!(installed_copy(t, tree(&[("/user/app/PPSA01235/app.pkg", Look::Present)])), None);
    }

    #[test]
    fn a_title_installed_after_it_was_staged_leaves_the_batch() {
        // Staged by the pass while nothing was installed; the console's Package Installer started on the second one
        // before sceAppInstUtilAppInstallAll: only the first goes on, the second steps aside with the path that shows it.
        let staged = ["PPSA01234".to_string(), "PPSA05678".to_string()];
        let (go, aside) = split_staged(&staged, tree(&[("/user/app/PPSA05678/app.pkg", Look::Present)]));
        assert_eq!(go, ["PPSA01234".to_string()]);
        assert_eq!(aside, [("PPSA05678".to_string(), "/user/app/PPSA05678/app.pkg".to_string())]);
        // On an M.2 drive, and a drive that answers badly, as installed_copy.
        let (go, aside) = split_staged(&staged, tree(&[("/mnt/ext1/user/app/PPSA01234", Look::Unknown)]));
        assert_eq!(go, ["PPSA05678".to_string()]);
        assert_eq!(aside, [("PPSA01234".to_string(), "/mnt/ext1/user/app/PPSA01234".to_string())]);
        // Nothing installed: the batch as it was, in its order.
        assert_eq!(split_staged(&staged, tree(&[])), (staged.to_vec(), vec![]));
    }

    #[test]
    fn only_what_maxpack_staged_is_taken_back() {
        let t = "PPSA01234";
        assert_eq!(staged_paths(t), ["/user/app/PPSA01234/sce_sys".to_string(), "/user/app/PPSA01234/icon0.png".to_string()]);
        // Never the installer's package, its folder or anything on an extended drive.
        for p in staged_paths(t) {
            for i in install_paths(t) {
                assert!(p != i && !i.starts_with(&format!("{p}/")), "{p} vs {i}");
            }
            assert_ne!(p, "/user/app/PPSA01234");
        }
    }

    #[test]
    fn only_maxpack_s_own_mount_is_taken_back_from_system_ex() {
        const CACHES: &str = "/data/maxpack/caches";
        let ours = |fstype: &str, from: &str, cut: bool, fsid: u64, made: &[(u64, String)]| {
            ours_at_system_ex(fstype, from, cut, fsid, made, CACHES)
        };
        let folder = "/data/homebrew/Copper Vale [PPSA01234]".to_string();
        let backport = "/data/homebrew/backports/PPSA01234".to_string();
        let made = [(7, folder.clone()), (8, backport.clone())];
        // What this run mounted there, that very mount (its fsid): its nullfs of the game folder, its backport overlay.
        assert!(ours("nullfs", &folder, false, 7, &made));
        assert!(ours("unionfs", &backport, false, 8, &made));
        // statfs cut the source short: still that mount.
        assert!(ours("nullfs", "/data/homebrew/Copper Va", true, 7, &made));
        assert!(!ours("nullfs", &format!("{folder}/x"), true, 7, &made));
        // The same folder mounted again since (another loader's mount, another fsid), or this run's fsid with another
        // source: not this run's.
        assert!(!ours("nullfs", &folder, false, 9, &made));
        assert!(!ours("nullfs", &backport, false, 7, &made));
        // A nullfs of MaxPack's cache (a .pkg's or a .p5z's app0), also one an earlier run mounted.
        assert!(ours("nullfs", "/data/maxpack/caches/PPSA01234", false, 1, &[]));
        assert!(!ours("unionfs", "/data/maxpack/caches/PPSA01234", false, 1, &[]));
        assert!(!ours("nullfs", "/data/maxpack/caches/", false, 1, &[]));
        assert!(!ours("nullfs", "/data/maxpack/cachesX/PPSA01234", false, 1, &[]));
        // Another tool's nullfs of the same game folder, which this run did not mount: left alone.
        assert!(!ours("nullfs", &folder, false, 7, &[]));
        // The system's own mount of the installed game (it runs now), even with a recorded fsid and source: left alone.
        assert!(!ours("pfs", "/user/app/PPSA01234/app.pkg", false, 1, &made));
        assert!(!ours("pfs", &folder, false, 7, &made));
        assert!(!ours("nullfs", "/data/othertool/PPSA01234", false, 7, &made));
        assert!(!ours("nullfs", "", true, 7, &made));
    }

    #[test]
    fn a_mount_source_cut_short_by_statfs_still_matches() {
        let want = "/mnt/usb0/homebrew/Copper Vale \u{2122} [PPSA01234]";
        // statfs keeps 88 bytes: a prefix matches only when it says it was cut.
        assert!(mount_from_is("/mnt/usb0/homebrew/Copper", true, want));
        assert!(!mount_from_is("/mnt/usb0/homebrew/Copper", false, want));
        assert!(mount_from_is(want, false, want));
        // Cut inside a character of more than one byte: the lossy text ends in U+FFFD.
        assert!(mount_from_is("/mnt/usb0/homebrew/Copper Vale \u{FFFD}", true, want));
        assert!(!mount_from_is("/mnt/usb0/homebrew/Copper Vale \u{FFFD}", false, want));
        assert!(!mount_from_is("\u{FFFD}", true, want));
        assert!(!mount_from_is("", true, want));
    }

    #[test]
    fn every_path_is_looked_at_in_order() {
        let mut seen = Vec::new();
        assert_eq!(installed_copy("CUSA00001", |p: &str| { seen.push(p.to_string()); Look::Absent }), None);
        assert_eq!(seen, install_paths("CUSA00001").to_vec());
    }
}
