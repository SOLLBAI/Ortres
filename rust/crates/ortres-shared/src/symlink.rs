#![allow(dead_code)]

//! Symlink resolution for atomic writers, ported from
//! `packages/shared/src/symlink.ts`.

use std::path::{Component, Path, PathBuf};

pub const MAX_SYMLINK_HOPS: usize = 40;

pub fn is_not_found(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
}

pub fn is_not_a_symlink(error: &std::io::Error) -> bool {
    if is_not_found(error) {
        return true;
    }
    if error.kind() == std::io::ErrorKind::InvalidInput {
        return true;
    }
    if error
        .raw_os_error()
        .is_some_and(|code| code == 22 || code == 4390)
    {
        return true;
    }
    let msg = error.to_string().to_ascii_lowercase();
    msg.contains("reparse point") || msg.contains("not a reparse")
}

fn lexical_normalize(path: PathBuf) -> PathBuf {
    let mut components: Vec<Component> = Vec::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(_) => {
                has_root = true;
                components.clear();
                components.push(comp);
            }
            Component::RootDir => {
                has_root = true;
                components.push(comp);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = components.last() {
                    match last {
                        Component::ParentDir => {
                            components.push(comp);
                        }
                        Component::RootDir | Component::Prefix(_) => {}
                        _ => {
                            components.pop();
                        }
                    }
                } else {
                    components.push(comp);
                }
            }
            Component::Normal(_) => {
                components.push(comp);
            }
        }
    }
    if components.is_empty() {
        if has_root {
            PathBuf::from("/")
        } else {
            PathBuf::from(".")
        }
    } else {
        components.iter().collect()
    }
}

fn resolve_against(base: &Path, target: &Path) -> PathBuf {
    if target.is_absolute() {
        lexical_normalize(target.to_path_buf())
    } else {
        lexical_normalize(base.join(target))
    }
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        lexical_normalize(path.to_path_buf())
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        lexical_normalize(cwd.join(path))
    }
}

/// Resolves symlink chains for atomic write targets.
///
/// Mirrors `resolveSymlinkTarget` in TypeScript: follows at most
/// `MAX_SYMLINK_HOPS` links, returns the terminal path when `read_link`
/// reports "not a symlink". Fails on cycles / too many hops or unreadable
/// links rather than returning a link that a rename would replace.
pub fn resolve_symlink_target(file_path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let mut current = absolute_path(file_path.as_ref());

    for _hop in 0..=MAX_SYMLINK_HOPS {
        let link = match std::fs::read_link(&current) {
            Ok(target) => target,
            Err(err) if is_not_a_symlink(&err) => {
                return Ok(current);
            }
            Err(err) => {
                return Err(err);
            }
        };

        let parent = current.parent().unwrap_or_else(|| Path::new("/"));
        let link_directory = match std::fs::canonicalize(parent) {
            Ok(real) => real,
            Err(err) if is_not_found(&err) => parent.to_path_buf(),
            Err(err) => return Err(err),
        };

        current = resolve_against(&link_directory, &link);
    }

    Err(std::io::Error::other("Too many levels of symbolic links"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_dir() -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("ortres-symlink-test-{}-{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn max_hops_constant() {
        assert_eq!(MAX_SYMLINK_HOPS, 40);
    }

    #[test]
    fn is_not_found_detection() {
        let err = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        assert!(is_not_found(&err));
        assert!(is_not_a_symlink(&err));
    }

    #[test]
    fn is_not_a_symlink_einval() {
        let err = std::io::Error::from_raw_os_error(22);
        assert!(is_not_a_symlink(&err));
    }

    #[test]
    fn resolves_non_symlink() {
        let dir = make_temp_dir();
        let file = dir.join("plain.txt");
        fs::write(&file, b"hello").unwrap();
        let resolved = resolve_symlink_target(&file).unwrap();
        assert!(resolved.ends_with("plain.txt"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn preserves_windows_drive_and_unc_prefixes() {
        assert_eq!(
            lexical_normalize(PathBuf::from(r"C:\Users\dev\..\project\a.txt")),
            PathBuf::from(r"C:\Users\project\a.txt")
        );
        assert_eq!(
            lexical_normalize(PathBuf::from(r"C:\a\..\..\b.txt")),
            PathBuf::from(r"C:\b.txt")
        );
        assert_eq!(
            lexical_normalize(PathBuf::from(r"\\server\share\dir\..\a.txt")),
            PathBuf::from(r"\\server\share\a.txt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolves_single_symlink() {
        let dir = make_temp_dir();
        let target = dir.join("target.txt");
        fs::write(&target, b"data").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let resolved = resolve_symlink_target(&link).unwrap();
        let expected = fs::canonicalize(&target).unwrap();
        assert_eq!(resolved, expected);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn resolves_relative_symlink_via_real_parent() {
        let dir = make_temp_dir();
        let real_dir = dir.join("real");
        fs::create_dir(&real_dir).unwrap();
        let target = real_dir.join("t.txt");
        fs::write(&target, b"x").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink("real/t.txt", &link).unwrap();
        let resolved = resolve_symlink_target(&link).unwrap();
        assert!(resolved.ends_with("t.txt"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_too_many_hops() {
        let dir = make_temp_dir();
        let a = dir.join("a");
        let b = dir.join("b");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        let err = resolve_symlink_target(&a).unwrap_err();
        assert_eq!(err.to_string(), "Too many levels of symbolic links");
        let _ = fs::remove_dir_all(&dir);
    }
}
