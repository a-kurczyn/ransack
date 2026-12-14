//! Tells whether a folder is on a spinning disk, where parallel reads are
//! slower than one at a time.

use std::path::{Path, PathBuf};

/// False when it cannot be told, as for network shares.
pub fn is_rotational(path: &Path) -> bool {
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    mount_source(&mounts, &path)
        .filter(|source| source.starts_with("/dev/"))
        // Follows /dev/mapper and /dev/disk/by-* links to the device itself.
        .and_then(|source| Path::new(&source).canonicalize().ok())
        .is_some_and(|device| {
            device
                .file_name()
                .is_some_and(|name| rotational(Path::new("/sys/class/block"), Path::new(name)))
        })
}

/// The kernel writes spaces and the like as octal escapes.
fn unescape(field: &str) -> String {
    field
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// Source of the filesystem holding `path`, from the text of `mountinfo`.
fn mount_source(mountinfo: &str, path: &Path) -> Option<String> {
    mountinfo
        .lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mount_point = PathBuf::from(unescape(before.split(' ').nth(4)?));
            let source = unescape(after.split(' ').nth(1)?);
            path.starts_with(&mount_point)
                .then_some((mount_point.components().count(), source))
        })
        // The deepest mount point wins, and the latest of equals.
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, source)| source)
}

/// Reads `queue/rotational` for a block device or, for a partition, its disk.
fn rotational(class: &Path, name: &Path) -> bool {
    let Ok(device) = class.join(name).canonicalize() else {
        return false;
    };
    [Some(device.as_path()), device.parent()]
        .into_iter()
        .flatten()
        .find_map(|dir| std::fs::read_to_string(dir.join("queue/rotational")).ok())
        .is_some_and(|flag| flag.trim() == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "\
25 1 0:30 /root / rw shared:1 - btrfs /dev/nvme0n1p3 rw
40 25 259:1 / /mnt/DATA rw - xfs /dev/nvme1n1p1 rw
41 25 8:2 / /mnt/My\\040Disk rw master:2 - fuseblk /dev/sda2 rw
42 25 0:55 / /mnt/nas rw - cifs //nas/share rw
";

    #[test]
    fn deepest_mount_holds_the_path() {
        let source = |p: &str| mount_source(MOUNTS, Path::new(p)).unwrap();
        assert_eq!(source("/home/x"), "/dev/nvme0n1p3");
        assert_eq!(source("/mnt/DATA/a"), "/dev/nvme1n1p1");
        assert_eq!(source("/mnt/DATAX"), "/dev/nvme0n1p3");
        assert_eq!(source("/mnt/My Disk/a"), "/dev/sda2");
        assert_eq!(source("/mnt/nas"), "//nas/share");
    }

    #[test]
    fn partitions_take_their_disks_flag() {
        let sys = tempfile::tempdir().unwrap();
        let class = sys.path().join("class");
        std::fs::create_dir(&class).unwrap();
        for (disk, flag) in [("sda", "1\n"), ("sdb", "0\n")] {
            let dir = sys.path().join("devices").join(disk);
            std::fs::create_dir_all(dir.join("queue")).unwrap();
            std::fs::create_dir(dir.join(format!("{disk}1"))).unwrap();
            std::fs::write(dir.join("queue/rotational"), flag).unwrap();
            for name in [disk.to_owned(), format!("{disk}1")] {
                let target = if name == disk {
                    dir.clone()
                } else {
                    dir.join(&name)
                };
                std::os::unix::fs::symlink(target, class.join(name)).unwrap();
            }
        }
        let check = |name: &str| rotational(&class, Path::new(name));
        assert!(check("sda") && check("sda1"));
        assert!(!check("sdb1") && !check("missing"));
    }
}
