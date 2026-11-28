//! Mounted `.exfat` images: the mount record, when a mount is reused, released or detached, the LVD
//! profile of an image and the mounts other tools hold. Pure rules, tested on the PC; the payload
//! does the real mounting on top of them. The bases of other tools' mounts are read, never written.
use crate::images::{fnv1a32, MOUNT_BASE};
use crate::mounter::display_name;
use crate::titles::valid_tid;
use std::collections::HashSet;

/// Where the records of our mounts live, one file per mount name.
pub const STATE_DIR: &str = "/data/maxpack/image-mounts";
/// LVD flags of a read-only single-image attach: SMP BASE | SINGLE_SAVE_PROFILE | RO_VARIANT.
pub const LVD_FLAGS_SINGLE_RO: u16 = 0x1c;
pub const LVD_TYPE_SINGLE: u16 = 0;
pub const LVD_TYPE_SAVE_DATA: u16 = 5;
pub const SECONDARY_UNIT: u32 = 0x10000;

const APP_DIR: &str = "/system_ex/app/";
const ABOVE: &str = "<above>:";

/// The record of a mount: `<unit>\n<image path>`.
pub fn record_text(unit: i32, image: &str) -> String {
    format!("{unit}\n{image}")
}

/// Reads a record back (one trailing `\n` is accepted): a decimal unit in 0..=i32::MAX, a line
/// break and an absolute image path with no line break or NUL.
pub fn parse_record(text: &str) -> Option<(i32, String)> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let (unit, image) = text.split_once('\n')?;
    if unit.is_empty() || !unit.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let unit: i32 = unit.parse().ok()?;
    if !image.starts_with('/') || image.contains(['\n', '\0']) {
        return None;
    }
    Some((unit, image.to_string()))
}

/// The unit of a `/dev/lvd<digits>` source.
pub fn unit_of(from: &str) -> Option<i32> {
    let digits = from.strip_prefix("/dev/lvd")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// What is at our mount point: nothing, a live mount (its `f_mntfromname`) or one whose drive is
/// gone (statfs fails).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Live {
    Absent,
    Mounted(String),
    Dead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountAction {
    Reuse,
    Mount,
    ReleaseOther,
    ReleaseDead,
}

/// A live mount is reused only when it is the recorded unit holding this very image; anything
/// else at our mount point is released first.
pub fn decide(live: &Live, record: Option<&(i32, String)>, image: &str) -> MountAction {
    match live {
        Live::Dead => MountAction::ReleaseDead,
        Live::Absent => MountAction::Mount,
        Live::Mounted(from) => match record {
            Some((unit, img)) if unit_of(from) == Some(*unit) && img == image => MountAction::Reuse,
            _ => MountAction::ReleaseOther,
        },
    }
}

/// The unit to detach after unmounting. A live mount's own unit wins; with nothing mounted the
/// record is from before a reboot and its number may be another device's now; a dead mount was
/// attached this boot, so its recorded unit is ours.
pub fn unit_to_detach(live: &Live, record: Option<i32>) -> Option<i32> {
    match live {
        Live::Mounted(from) => unit_of(from),
        Live::Absent => None,
        Live::Dead => record,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LvdProfile {
    pub sector: u32,
    pub secondary: u32,
    pub image_type: u16,
    pub flags: u16,
}

fn under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// The LVD attach profile of an exFAT image: sector 512 or the backing filesystem's block size
/// when that is 1..=511; secondary unit 0x10000 unless the sector does not divide it; type 5
/// under `/data` or `/user`, else 0.
pub fn exfat_profile(image: &str, backing_bsize: u64) -> LvdProfile {
    let sector = if (1..512).contains(&backing_bsize) { backing_bsize as u32 } else { 512 };
    let secondary = if SECONDARY_UNIT % sector == 0 { SECONDARY_UNIT } else { sector };
    let save = under(image, "/data") || under(image, "/user");
    LvdProfile {
        sector,
        secondary,
        image_type: if save { LVD_TYPE_SAVE_DATA } else { LVD_TYPE_SINGLE },
        flags: LVD_FLAGS_SINGLE_RO,
    }
}

/// The title ids registered on a mount: every `/system_ex/app/<TID>` whose source is `mp` or lies
/// inside it (a leading `<above>:` is ignored). Sorted, once each.
pub fn titles_on(mp: &str, table: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = table
        .iter()
        .filter_map(|(on, from)| {
            let tid = on.strip_prefix(APP_DIR)?;
            let from = from.strip_prefix(ABOVE).unwrap_or(from);
            let inside = from == mp || under(from, mp);
            (valid_tid(tid) && inside).then(|| tid.to_string())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The mount points of ours to release: not kept, and with no running title on them. Sorted.
pub fn release_list(
    ours: &[(String, String)],
    keep: &HashSet<String>,
    table: &[(String, String)],
    running: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = ours
        .iter()
        .filter(|(mp, _)| !keep.contains(mp) && !titles_on(mp, table).iter().any(|t| running.contains(t)))
        .map(|(mp, _)| mp.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Where other tools mount images, and who they are.
fn foreign_bases() -> [(&'static str, &'static str); 3] {
    let shadow = display_name("shadowmountplus.elf");
    let kraken = display_name("kraken-mount.elf");
    [("/mnt/shadowmnt", shadow), ("/mnt/shadowmnt/pfsc", shadow), ("/mnt/krakenmount", kraken)]
}

/// The tool holding `image` mounted: a device mount directly in another tool's base whose name
/// ends in `_<fnv1a32 of the image path>`. Our own base never counts.
pub fn foreign_mount(image: &str, table: &[(String, String)]) -> Option<&'static str> {
    debug_assert!(!foreign_bases().iter().any(|(b, _)| *b == MOUNT_BASE));
    let suffix = format!("_{:08x}", fnv1a32(image.as_bytes()));
    table.iter().find_map(|(on, from)| {
        if !(from.starts_with("/dev/lvd") || from.starts_with("/dev/md")) {
            return None;
        }
        let (dir, name) = on.rsplit_once('/')?;
        let (_, tool) = foreign_bases().into_iter().find(|(b, _)| *b == dir)?;
        name.ends_with(&suffix).then_some(tool)
    })
}

/// The first image on `drive` that another tool holds, with the tool.
pub fn foreign_on_drive<'a>(drive: &str, images: &'a [String], table: &[(String, String)]) -> Option<(&'a str, &'static str)> {
    images.iter().filter(|i| under(i, drive)).find_map(|i| foreign_mount(i, table).map(|t| (i.as_str(), t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: &str = "/mnt/usb0/homebrew/Copper Vale [PPSA01234].exfat";

    fn t(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test] fn hash_of_the_fixture() { assert_eq!(format!("{:08x}", fnv1a32(IMG.as_bytes())), "566e046e"); }
    #[test] fn record_format() {
        let text = record_text(3, IMG);
        assert_eq!(text, format!("3\n{IMG}"));
        assert_eq!(parse_record(&text), Some((3, IMG.to_string())));
        assert_eq!(parse_record(&format!("{text}\n")), Some((3, IMG.to_string())));
        for bad in ["", "3", "3\n", "-1\n/a.exfat", "+3\n/a.exfat", " 3\n/a.exfat", "x\n/a.exfat", "3\nrel.exfat",
                    "3\n/a\nb.exfat", "3\n/a\0b.exfat", "99999999999\n/a.exfat"] { assert_eq!(parse_record(bad), None, "{bad:?}"); }
    }
    #[test] fn units() {
        assert_eq!((unit_of("/dev/lvd7"), unit_of("/dev/lvd12")), (Some(7), Some(12)));
        for f in ["/dev/lvd", "/dev/lvdx", "/dev/lvd7p1", "/dev/md3", "/mnt/usb0/a", ""] { assert_eq!(unit_of(f), None, "{f}"); }
    }
    #[test] fn mount_decisions() {
        let (rec, m) = ((7, IMG.to_string()), |f: &str| Live::Mounted(f.into()));
        assert_eq!(decide(&m("/dev/lvd7"), Some(&rec), IMG), MountAction::Reuse);
        assert_eq!(decide(&m("/dev/lvd8"), Some(&rec), IMG), MountAction::ReleaseOther);
        assert_eq!(decide(&m("/dev/lvd7"), Some(&(7, "/mnt/usb0/other.exfat".into())), IMG), MountAction::ReleaseOther);
        assert_eq!(decide(&m("/dev/lvd7"), None, IMG), MountAction::ReleaseOther);
        assert_eq!(decide(&m("/dev/md2"), Some(&rec), IMG), MountAction::ReleaseOther);
        assert_eq!((decide(&Live::Absent, Some(&rec), IMG), decide(&Live::Absent, None, IMG)), (MountAction::Mount, MountAction::Mount));
        assert_eq!(decide(&Live::Dead, Some(&rec), IMG), MountAction::ReleaseDead);
    }
    #[test] fn detach_units() {
        assert_eq!(unit_to_detach(&Live::Mounted("/dev/lvd7".into()), Some(3)), Some(7)); // the live mount's unit wins
        assert_eq!(unit_to_detach(&Live::Absent, Some(3)), None);                          // a record from before a reboot
        assert_eq!(unit_to_detach(&Live::Dead, Some(3)), Some(3));                         // the drive went: attached this boot
        assert_eq!(unit_to_detach(&Live::Dead, None), None);
        assert_eq!(unit_to_detach(&Live::Mounted("/dev/md1".into()), Some(3)), None);
    }
    #[test] fn profiles() {
        let p = exfat_profile;
        assert_eq!(p("/data/homebrew/a.exfat", 32768), LvdProfile { sector: 512, secondary: 0x10000, image_type: 5, flags: 0x1c });
        assert_eq!(p("/mnt/usb0/homebrew/a.exfat", 65536), LvdProfile { sector: 512, secondary: 0x10000, image_type: 0, flags: 0x1c });
        assert_eq!([p("/user/data/a.exfat", 0), p("/mnt/ext1/a.exfat", 0), p("/database/a.exfat", 0)].map(|x| x.image_type), [5, 0, 0]);
        assert_eq!([p("/data/a.exfat", 0), p("/data/a.exfat", 256), p("/data/a.exfat", 384)].map(|x| (x.sector, x.secondary)),
                   [(512, 0x10000), (256, 0x10000), (384, 384)]);
    }
    #[test] fn titles_on_mount() {
        let mp = "/mnt/maxpack/CopperValePPSA01234_566e046e";
        let table = t(&[("/system_ex/app/PPSA01234", mp), ("/system_ex/app/TEST00001", &format!("<above>:{mp}/sub")),
            ("/system_ex/app/TEST00002", &format!("{mp}x")), ("/system_ex/app/NPXS20001", mp), (mp, "/dev/lvd3")]);
        assert_eq!(titles_on(mp, &table), ["PPSA01234", "TEST00001"]);
    }
    #[test] fn what_is_released() {
        let (a, b, c) = ("/mnt/maxpack/A_00000001", "/mnt/maxpack/B_00000002", "/mnt/maxpack/C_00000003");
        let ours = t(&[(a, "/data/homebrew/A.exfat"), (b, "/mnt/usb0/B.exfat"), (c, "/mnt/usb0/C.exfat")]);
        let table = t(&[("/system_ex/app/TEST00001", b)]);
        let keep: HashSet<String> = [a.to_string()].into();
        assert_eq!(release_list(&ours, &keep, &table, &["TEST00001".into()]), [c]);   // a running title's mount stays
        assert_eq!(release_list(&ours, &keep, &table, &[]), [b, c]);
        assert!(release_list(&ours, &[a, b, c].map(String::from).into(), &table, &[]).is_empty());
    }
    #[test] fn foreign_mounts() {
        let one = |on: String, from: &str| foreign_mount(IMG, &[(on, from.to_string())]);
        let h = "566e046e";
        assert_eq!(one(format!("/mnt/shadowmnt/Copper Vale [PPSA01234]_{h}"), "/dev/lvd2"), Some("ShadowMount+"));
        assert_eq!(one(format!("/mnt/shadowmnt/pfsc/x_{h}"), "/dev/lvd2"), Some("ShadowMount+"));
        assert_eq!(one(format!("/mnt/shadowmnt/x_{h}"), "/dev/md0"), Some("ShadowMount+"));
        assert_eq!(one(format!("/mnt/krakenmount/CopperValePPSA01234_{h}"), "/dev/lvd4"), Some("Kraken Mount"));
        assert_eq!(one(format!("/mnt/maxpack/CopperValePPSA01234_{h}"), "/dev/lvd4"), None);  // ours
        assert_eq!(one("/mnt/shadowmnt/x_5f0697f7".into(), "/dev/lvd2"), None);              // another image
        assert_eq!(one(format!("/mnt/shadowmnt/x_{h}"), "/mnt/usb0/x"), None);               // not a device
        assert_eq!(one(format!("/mnt/shadowmnt/a/x_{h}"), "/dev/lvd2"), None);               // not directly in a base
        assert_eq!(one(format!("/mnt/shadowmnt/x_{h}x"), "/dev/lvd2"), None);
    }
    #[test] fn foreign_by_drive() {
        let imgs = ["/mnt/usb0/homebrew/a.exfat".to_string(), IMG.replace("usb0", "usb1")];   // the second's fnv1a32: 5f0697f7
        let table = t(&[("/mnt/shadowmnt/x_5f0697f7", "/dev/lvd2")]);
        assert_eq!(foreign_on_drive("/mnt/usb0", &imgs, &table), None);
        assert_eq!(foreign_on_drive("/mnt/usb1", &imgs, &table), Some((imgs[1].as_str(), "ShadowMount+")));
        assert_eq!(foreign_on_drive("/mnt/usb", &imgs, &table), None);
    }
}
