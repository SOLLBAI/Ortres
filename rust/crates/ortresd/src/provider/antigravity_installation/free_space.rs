#![allow(dead_code)]

//! `NodeFSP.statfs(directory)`'s `bavail * bsize`, read with `sysinfo`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use sysinfo::{DiskRefreshKind, Disks};

/// The free bytes of the disk that holds an existing directory, for this user. `None` when they
/// cannot be told.
pub type FreeBytes = Arc<dyn Fn(PathBuf) -> BoxFuture<'static, Option<u64>> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    point: PathBuf,
    total: u64,
    available: u64,
}

/// The parts of a path; the root has none.
fn components(path: &Path, windows: bool) -> Vec<String> {
    let path = path.to_string_lossy();
    if !windows {
        return parts(&path, &['/']);
    }
    let path = path
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\\?\"))
        .unwrap_or(&path)
        .to_lowercase();
    parts(&path, &['\\', '/'])
}

fn parts(path: &str, separators: &[char]) -> Vec<String> {
    path.split(separators)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The disk with the longest mount point that holds `directory`. Of two on one mount point, the
/// later one covers the other.
fn disk_of<'a>(mounts: &'a [Mount], directory: &Path, windows: bool) -> Option<&'a Mount> {
    let directory = components(directory, windows);
    mounts
        .iter()
        .map(|mount| (components(&mount.point, windows), mount))
        .filter(|(point, _)| directory.starts_with(point))
        .max_by_key(|(point, _)| point.len())
        .map(|(_, mount)| mount)
}

/// Whether both are on one file system. `sysinfo` leaves network and memory file systems out on
/// Linux, and a directory on one would else be taken for part of the disk around it. macOS keeps
/// `/Users` on another volume than `/`, with the same free space.
#[cfg(target_os = "linux")]
fn is_same_device(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    matches!(
        (std::fs::metadata(left), std::fs::metadata(right)),
        (Ok(left), Ok(right)) if left.dev() == right.dev()
    )
}

#[cfg(not(target_os = "linux"))]
fn is_same_device(_: &Path, _: &Path) -> bool {
    true
}

/// The disk that holds `directory`, when its free bytes can be told.
fn readable_disk<'a>(
    mounts: &'a [Mount],
    directory: &Path,
    windows: bool,
    is_same_device: impl Fn(&Path, &Path) -> bool,
) -> Option<&'a Mount> {
    disk_of(mounts, directory, windows)
        // A disk that could not be asked reports a size of 0.
        .filter(|disk| disk.total > 0 && is_same_device(directory, &disk.point))
}

/// The free bytes of the disk that holds `directory`.
fn available_on(
    mounts: &[Mount],
    directory: &Path,
    windows: bool,
    is_same_device: impl Fn(&Path, &Path) -> bool,
) -> Option<u64> {
    readable_disk(mounts, directory, windows, is_same_device).map(|disk| disk.available)
}

/// The mount point and the free bytes of the disk that holds an existing directory.
pub fn read_disk(directory: &Path) -> Option<(PathBuf, u64)> {
    let (mounts, directory) = read_mounts(directory)?;
    readable_disk(&mounts, &directory, cfg!(windows), is_same_device)
        .map(|disk| (disk.point.clone(), disk.available))
}

fn read_free_bytes(directory: &Path) -> Option<u64> {
    let (mounts, directory) = read_mounts(directory)?;
    available_on(&mounts, &directory, cfg!(windows), is_same_device)
}

/// Every disk, and `directory` as their mount points are spelled.
fn read_mounts(directory: &Path) -> Option<(Vec<Mount>, PathBuf)> {
    let directory = std::fs::canonicalize(directory).ok()?;
    let disks = Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_storage());
    let mounts: Vec<Mount> = disks
        .list()
        .iter()
        .map(|disk| Mount {
            point: disk.mount_point().to_owned(),
            total: disk.total_space(),
            available: disk.available_space(),
        })
        .collect();
    Some((mounts, directory))
}

/// The reader for this computer. A network drive can be slow, so it runs beside the runtime.
pub fn free_bytes() -> FreeBytes {
    Arc::new(|directory| {
        async move {
            tokio::task::spawn_blocking(move || read_free_bytes(&directory))
                .await
                .ok()
                .flatten()
        }
        .boxed()
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn chosen(points: &[&str], directory: &str, windows: bool) -> Option<PathBuf> {
        let mounts: Vec<Mount> = points
            .iter()
            .map(|point| Mount {
                point: PathBuf::from(point),
                total: 1,
                available: 1,
            })
            .collect();
        disk_of(&mounts, Path::new(directory), windows).map(|mount| mount.point.clone())
    }

    #[test]
    fn takes_the_longest_mount_point_by_whole_components() {
        let points = ["/", "/home", "/home/user/data", "/home/us"];
        for (directory, point) in [
            ("/home/user/.ortres", "/home"),
            ("/home/user/data/versions", "/home/user/data"),
            ("/home/user/database", "/home"),
            ("/home", "/home"),
            ("/homes/user", "/"),
            ("/HOME/user", "/"),
        ] {
            assert_eq!(
                chosen(&points, directory, false),
                Some(PathBuf::from(point)),
                "{directory}"
            );
        }
        assert_eq!(chosen(&["/home"], "/var", false), None);
        assert_eq!(chosen(&[], "/var", false), None);
    }

    #[test]
    fn compares_windows_paths_without_case_or_verbatim_prefix() {
        let points = [r"C:\", r"D:\", r"C:\Mounted\Data", r"\\server\share\"];
        for (directory, point) in [
            (r"\\?\c:\Users\me", r"C:\"),
            (r"d:/tools", r"D:\"),
            (r"C:\mounted\DATA\versions", r"C:\Mounted\Data"),
            (r"C:\mounted\database", r"C:\"),
            (r"\\?\UNC\Server\Share\tools", r"\\server\share\"),
        ] {
            assert_eq!(
                chosen(&points, directory, true),
                Some(PathBuf::from(point)),
                "{directory}"
            );
        }
        assert_eq!(chosen(&points, r"E:\tools", true), None);
    }

    #[test]
    fn the_later_disk_covers_an_earlier_one_on_its_mount_point() {
        let mount = |available| Mount {
            point: PathBuf::from("/"),
            total: 9,
            available,
        };
        assert_eq!(
            disk_of(&[mount(1), mount(2)], Path::new("/tmp"), false),
            Some(&mount(2))
        );
    }

    #[test]
    fn a_disk_of_size_0_or_of_another_device_tells_nothing() {
        let mount = |total| Mount {
            point: PathBuf::from("/"),
            total,
            available: 0,
        };
        let home = Path::new("/home/me");
        assert_eq!(available_on(&[mount(9)], home, false, |_, _| true), Some(0));
        assert_eq!(available_on(&[mount(0)], home, false, |_, _| true), None);
        let network_home = |directory: &Path, point: &Path| directory == point;
        assert_eq!(available_on(&[mount(9)], home, false, network_home), None);
        assert_eq!(available_on(&[], home, false, |_, _| true), None);
    }

    #[tokio::test]
    async fn reads_the_free_space_of_this_computer() {
        let directory = tempfile::tempdir().unwrap();
        let free = free_bytes()(directory.path().to_owned()).await;
        // A temporary folder in memory is on no disk that `sysinfo` lists on Linux.
        if cfg!(target_os = "linux") && free.is_none() {
            eprintln!("SKIPPED: the temporary folder is on no listed disk");
            return;
        }
        assert!(free.unwrap() > 0);
        assert_eq!(free_bytes()(directory.path().join("missing")).await, None);
    }
}
