#![allow(dead_code)]

//! Port of `apps/server/src/vcs/gitIndexStat.ts`.
//!
//! Reads and rewrites SHA-1 Git index files (versions 2 and 3) without shelling out to Git.

use std::collections::HashSet;

/// What Git compares in an index entry's stat data. Numbers are already truncated to 32 bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntryStat {
    pub ctime_seconds: u32,
    pub ctime_nanoseconds: u32,
    pub mtime_seconds: u32,
    pub mtime_nanoseconds: u32,
    pub dev: u32,
    pub ino: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u32,
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIndexEntry {
    pub offset: usize,
    pub path: String,
}

pub struct ParsedIndex {
    pub bytes: Vec<u8>,
    pub entries: Vec<ParsedIndexEntry>,
}

pub const ENTRY_FIXED_BYTES: usize = 62;
pub const SHA1_BYTES: usize = 20;
pub const MODE_TYPE_MASK: u32 = 0o170000;
pub const MODE_REGULAR: u32 = 0o100000;
pub const MODE_SYMLINK: u32 = 0o120000;
pub const MODE_GITLINK: u32 = 0o160000;
pub const FLAG_ASSUME_VALID: u16 = 0x8000;
pub const FLAG_EXTENDED: u16 = 0x4000;
pub const FLAG_STAGE: u16 = 0x3000;
pub const FLAG_NAME_LENGTH: u16 = 0x0fff;
pub const EXTENDED_SKIP_WORKTREE: u16 = 0x4000;
pub const UNSAFE_EXTENSIONS: [&str; 4] = ["link", "FSMN", "sdir", "UNTR"];

pub fn decoder(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    let value: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_be_bytes(value))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    let value: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_be_bytes(value))
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) -> Option<()> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get_mut(offset..end)?;
    slice.copy_from_slice(&value.to_be_bytes());
    Some(())
}

pub(crate) fn sha1(bytes: &[u8]) -> [u8; SHA1_BYTES] {
    let mut padded = bytes.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&((bytes.len() as u64) * 8).to_be_bytes());

    let mut state = [
        0x67452301u32,
        0xefcdab89u32,
        0x98badcfeu32,
        0x10325476u32,
        0xc3d2e1f0u32,
    ];
    for block in padded.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (index, word) in block.as_chunks::<4>().0.iter().enumerate() {
            words[index] = u32::from_be_bytes(*word);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        for (index, word) in words.iter().enumerate() {
            let (mixed, constant) = if index < 20 {
                ((b & c) | (!b & d), 0x5a827999u32)
            } else if index < 40 {
                (b ^ c ^ d, 0x6ed9eba1u32)
            } else if index < 60 {
                ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32)
            } else {
                (b ^ c ^ d, 0xca62c1d6u32)
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(mixed)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut output = [0u8; SHA1_BYTES];
    for (index, word) in state.iter().enumerate() {
        output[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    output
}

/// Reads a SHA-1 index that T3 wrote itself (versions 2 and 3). Anything else, including
/// conflicts, sparse entries, split indexes and fsmonitor data, returns null so callers use Git.
pub fn parse_index(bytes: &[u8]) -> Option<ParsedIndex> {
    if bytes.len() < 12 + SHA1_BYTES {
        return None;
    }
    if decoder(bytes.get(0..4)?) != "DIRC" {
        return None;
    }
    let version = read_u32(bytes, 4)?;
    if version != 2 && version != 3 {
        return None;
    }
    let trailer_start = bytes.len() - SHA1_BYTES;
    let expected = sha1(bytes.get(0..trailer_start)?);
    if expected.as_slice() != bytes.get(trailer_start..)? {
        return None;
    }

    let count = read_u32(bytes, 8)? as usize;
    let mut entries = Vec::new();
    let mut offset = 12usize;
    for _ in 0..count {
        if offset.checked_add(ENTRY_FIXED_BYTES)? > trailer_start {
            return None;
        }
        let flags = read_u16(bytes, offset + 60)?;
        if flags & (FLAG_ASSUME_VALID | FLAG_STAGE) != 0 {
            return None;
        }
        let mut name_start = offset + ENTRY_FIXED_BYTES;
        if flags & FLAG_EXTENDED != 0 {
            if version < 3 {
                return None;
            }
            if read_u16(bytes, name_start)? & EXTENDED_SKIP_WORKTREE != 0 {
                return None;
            }
            name_start += 2;
        }
        let name_length = flags & FLAG_NAME_LENGTH;
        let name_end = if name_length < FLAG_NAME_LENGTH {
            name_start.checked_add(name_length as usize)?
        } else {
            let relative = bytes
                .get(name_start..)?
                .iter()
                .position(|byte| *byte == 0)?;
            name_start + relative
        };
        if bytes.get(name_end) != Some(&0) {
            return None;
        }
        entries.push(ParsedIndexEntry {
            offset,
            path: decoder(bytes.get(name_start..name_end)?),
        });
        // Entries are NUL-padded to a multiple of eight bytes, with at least one NUL.
        let entry_bytes = (name_end - offset + 8) & !7usize;
        offset += entry_bytes;
    }

    // Extensions follow the entries as a 4-byte signature and a 4-byte length.
    while offset < trailer_start {
        if offset.checked_add(8)? > trailer_start {
            return None;
        }
        let signature = decoder(bytes.get(offset..offset + 4)?);
        if UNSAFE_EXTENSIONS.contains(&signature.as_str()) {
            return None;
        }
        let extension_length = read_u32(bytes, offset + 4)? as usize;
        offset = offset.checked_add(8)?.checked_add(extension_length)?;
    }
    if offset == trailer_start {
        Some(ParsedIndex {
            bytes: bytes.to_vec(),
            entries,
        })
    } else {
        None
    }
}

pub fn kind_for_mode(mode: u32) -> &'static str {
    match mode & MODE_TYPE_MASK {
        MODE_REGULAR => {
            if mode & 0o111 != 0 {
                "executable"
            } else {
                "file"
            }
        }
        MODE_SYMLINK => "symlink",
        MODE_GITLINK => "directory",
        _ => "other",
    }
}

/// Returns a copy of the index with each entry's stat data replaced by `stats[i]`, so Git trusts
/// files it did not write itself. With `verify`, an entry whose recorded mtime, size or type
/// differs from its file makes the result null: the files no longer match what Git checked out.
/// A missing stat (an uninitialized submodule folder) keeps the entry's recorded data.
pub fn restat_index(
    parsed: &ParsedIndex,
    stats: &[Option<IndexEntryStat>],
    verify: bool,
) -> Option<Vec<u8>> {
    let mut bytes = parsed.bytes.clone();
    if bytes.len() < SHA1_BYTES {
        return None;
    }
    // Two tracked paths on one file, as on a case-insensitive volume, cannot both match.
    let mut files: HashSet<String> = HashSet::new();
    for (index, entry) in parsed.entries.iter().enumerate() {
        let stat = stats.get(index).and_then(Option::as_ref);
        let offset = entry.offset;
        let kind = kind_for_mode(read_u32(&bytes, offset + 24)?);
        let Some(stat) = stat else {
            if kind != "directory" {
                return None;
            }
            continue;
        };
        if stat.kind != kind {
            return None;
        }
        if kind != "directory" {
            let file = format!("{}:{}", stat.dev, stat.ino);
            if !files.insert(file) {
                return None;
            }
        }
        if verify
            && kind != "directory"
            && (read_u32(&bytes, offset + 8)? != stat.mtime_seconds
                || read_u32(&bytes, offset + 12)? != stat.mtime_nanoseconds
                || read_u32(&bytes, offset + 36)? != stat.size)
        {
            return None;
        }
        write_u32(&mut bytes, offset, stat.ctime_seconds)?;
        write_u32(&mut bytes, offset + 4, stat.ctime_nanoseconds)?;
        write_u32(&mut bytes, offset + 8, stat.mtime_seconds)?;
        write_u32(&mut bytes, offset + 12, stat.mtime_nanoseconds)?;
        write_u32(&mut bytes, offset + 16, stat.dev)?;
        write_u32(&mut bytes, offset + 20, stat.ino)?;
        write_u32(&mut bytes, offset + 28, stat.uid)?;
        write_u32(&mut bytes, offset + 32, stat.gid)?;
        write_u32(&mut bytes, offset + 36, stat.size)?;
    }
    let trailer_start = bytes.len() - SHA1_BYTES;
    let digest = sha1(&bytes[..trailer_start]);
    bytes[trailer_start..].copy_from_slice(&digest);
    Some(bytes)
}

pub const U32: i128 = 0xffff_ffff;
pub const BILLION: i128 = 1_000_000_000;

/// Converts a bigint `lstat` result the way Git does: each field truncated to 32 bits.
// The TypeScript function takes one inline object; Rust takes its eight fields directly.
#[allow(clippy::too_many_arguments)]
pub fn index_entry_stat(
    ctime_ns: i128,
    mtime_ns: i128,
    dev: i128,
    ino: i128,
    uid: i128,
    gid: i128,
    size: i128,
    mode: i128,
) -> IndexEntryStat {
    let type_bits = (mode & MODE_TYPE_MASK as i128) as u32;
    let kind = if type_bits == MODE_REGULAR {
        if mode & 0o111 != 0 {
            "executable"
        } else {
            "file"
        }
    } else if type_bits == MODE_SYMLINK {
        "symlink"
    } else if type_bits == 0o040000 {
        "directory"
    } else {
        "other"
    };
    IndexEntryStat {
        ctime_seconds: ((ctime_ns / BILLION) & U32) as u32,
        ctime_nanoseconds: (ctime_ns % BILLION) as u32,
        mtime_seconds: ((mtime_ns / BILLION) & U32) as u32,
        mtime_nanoseconds: (mtime_ns % BILLION) as u32,
        dev: (dev & U32) as u32,
        ino: (ino & U32) as u32,
        uid: (uid & U32) as u32,
        gid: (gid & U32) as u32,
        size: (size & U32) as u32,
        kind,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[cfg(unix)]
    mod unix_fixture {
        use std::fs::{self, File, FileTimes};
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        use std::path::{Path, PathBuf};
        use std::process::Command;
        use std::time::{Duration, SystemTime};

        use tempfile::{Builder, TempDir};

        use super::super::*;

        pub struct CopiedCheckout {
            pub root: TempDir,
            pub repo: PathBuf,
            pub source: PathBuf,
            pub source_index: PathBuf,
            pub copy: PathBuf,
        }

        fn git(cwd: &Path, args: &[&str], index_file: Option<&Path>) -> String {
            let mut command = Command::new("git");
            command
                .args(args)
                .current_dir(cwd)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1");
            if let Some(index_file) = index_file {
                command.env("GIT_INDEX_FILE", index_file);
            }
            let output = command.output().unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout).unwrap()
        }

        pub fn make_copied_checkout() -> CopiedCheckout {
            let root = Builder::new().prefix("git-index-stat-").tempdir().unwrap();
            let repo = root.path().join("repo");
            fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q"], None);
            git(
                &repo,
                &[
                    "config",
                    "filter.probe.clean",
                    "echo read >> ../clean-runs; cat",
                ],
                None,
            );
            fs::write(repo.join(".gitattributes"), "*.txt filter=probe\n").unwrap();
            fs::create_dir(repo.join("nested")).unwrap();
            fs::write(repo.join("a.txt"), "alpha\n").unwrap();
            fs::write(repo.join("nested").join("b.txt"), "beta\n").unwrap();
            let run = repo.join("run.sh");
            fs::write(&run, "#!/bin/sh\n").unwrap();
            let mut permissions = fs::metadata(&run).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&run, permissions).unwrap();
            symlink("a.txt", repo.join("link")).unwrap();
            git(&repo, &["add", "."], None);
            git(
                &repo,
                &[
                    "-c",
                    "user.name=T",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qm",
                    "init",
                ],
                None,
            );
            let tree = git(&repo, &["rev-parse", "HEAD^{tree}"], None)
                .trim()
                .to_owned();
            let source = root.path().join("source");
            let source_index = root.path().join("source.index");
            fs::create_dir(&source).unwrap();
            let work_tree = format!("--work-tree={}", source.display());
            git(
                &repo,
                &[
                    "-c",
                    "index.version=2",
                    &work_tree,
                    "read-tree",
                    "--reset",
                    "-u",
                    &tree,
                ],
                Some(&source_index),
            );
            // Old mtimes keep every entry clear of Git's racy-clean re-read.
            let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
            for name in ["a.txt", "nested/b.txt", "run.sh", ".gitattributes"] {
                let file = File::options().write(true).open(source.join(name)).unwrap();
                file.set_times(
                    FileTimes::new()
                        .set_accessed(old_time)
                        .set_modified(old_time),
                )
                .unwrap();
            }
            git(
                &repo,
                &[
                    "-c",
                    "index.version=2",
                    &work_tree,
                    "update-index",
                    "-q",
                    "--refresh",
                ],
                Some(&source_index),
            );
            let copy = root.path().join("copy");
            let output = Command::new("cp")
                .arg("-a")
                .arg(&source)
                .arg(&copy)
                .output()
                .unwrap();
            assert!(output.status.success());
            // Setup ran the filter itself; only reads after this point count.
            let _ = fs::remove_file(root.path().join("clean-runs"));
            CopiedCheckout {
                root,
                repo,
                source,
                source_index,
                copy,
            }
        }

        pub fn stat_all(root: &Path, paths: &[String]) -> Vec<Option<IndexEntryStat>> {
            paths
                .iter()
                .map(|entry_path| {
                    let metadata = fs::symlink_metadata(root.join(entry_path)).ok()?;
                    let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000
                        + i128::from(metadata.ctime_nsec());
                    let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000
                        + i128::from(metadata.mtime_nsec());
                    Some(index_entry_stat(
                        ctime_ns,
                        mtime_ns,
                        i128::from(metadata.dev()),
                        i128::from(metadata.ino()),
                        i128::from(metadata.uid()),
                        i128::from(metadata.gid()),
                        i128::from(metadata.size()),
                        i128::from(metadata.mode()),
                    ))
                })
                .collect()
        }

        fn git_with_index(cwd: &Path, args: &[&str], index_file: &Path) -> String {
            git(cwd, args, Some(index_file))
        }

        pub fn run_makes_git_trust_copied_files_without_reading_them() {
            let checkout = make_copied_checkout();
            let parsed = parse_index(&fs::read(&checkout.source_index).unwrap()).unwrap();
            let paths: Vec<String> = parsed
                .entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect();
            assert_eq!(
                paths,
                [".gitattributes", "a.txt", "link", "nested/b.txt", "run.sh"]
            );

            let restated = restat_index(&parsed, &stat_all(&checkout.copy, &paths), true).unwrap();
            let copy_index = checkout.root.path().join("copy.index");
            fs::write(&copy_index, &restated).unwrap();
            let work_tree = format!("--work-tree={}", checkout.copy.display());
            let status = git_with_index(
                &checkout.repo,
                &[&work_tree, "status", "--porcelain", "--untracked-files=no"],
                &copy_index,
            );
            assert_eq!(status, "");
            assert!(!checkout.root.path().join("clean-runs").exists());
        }

        pub fn run_rejects_a_copy_whose_file_no_longer_matches_what_git_recorded() {
            let checkout = make_copied_checkout();
            let parsed = parse_index(&fs::read(&checkout.source_index).unwrap()).unwrap();
            let paths: Vec<String> = parsed
                .entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect();
            fs::write(checkout.copy.join("a.txt"), "ALPHA\n").unwrap();
            assert!(restat_index(&parsed, &stat_all(&checkout.copy, &paths), true).is_none());
            assert!(restat_index(&parsed, &stat_all(&checkout.copy, &paths), false).is_some());
        }

        pub fn run_rejects_two_tracked_paths_that_are_one_file() {
            let checkout = make_copied_checkout();
            let parsed = parse_index(&fs::read(&checkout.source_index).unwrap()).unwrap();
            let paths: Vec<String> = parsed
                .entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect();
            fs::remove_file(checkout.copy.join("nested").join("b.txt")).unwrap();
            fs::hard_link(
                checkout.copy.join("a.txt"),
                checkout.copy.join("nested").join("b.txt"),
            )
            .unwrap();
            assert!(restat_index(&parsed, &stat_all(&checkout.copy, &paths), false).is_none());
        }

        pub fn run_leaves_indexes_it_cannot_rewrite_safely_to_git() {
            let checkout = make_copied_checkout();
            let work_tree = format!("--work-tree={}", checkout.source.display());
            git_with_index(
                &checkout.repo,
                &[&work_tree, "update-index", "--index-version", "4"],
                &checkout.source_index,
            );
            assert!(parse_index(&fs::read(&checkout.source_index).unwrap()).is_none());
        }
    }

    #[cfg(unix)]
    mod mirrored_tests {
        use super::unix_fixture;

        pub fn makes_git_trust_copied_files_without_reading_them() {
            unix_fixture::run_makes_git_trust_copied_files_without_reading_them();
        }

        pub fn rejects_a_copy_whose_file_no_longer_matches_what_git_recorded() {
            unix_fixture::run_rejects_a_copy_whose_file_no_longer_matches_what_git_recorded();
        }

        pub fn rejects_two_tracked_paths_that_are_one_file() {
            unix_fixture::run_rejects_two_tracked_paths_that_are_one_file();
        }

        pub fn leaves_indexes_it_cannot_rewrite_safely_to_git() {
            unix_fixture::run_leaves_indexes_it_cannot_rewrite_safely_to_git();
        }
    }

    #[test]
    fn makes_git_trust_copied_files_without_reading_them() {
        #[cfg(unix)]
        mirrored_tests::makes_git_trust_copied_files_without_reading_them();
    }

    #[test]
    fn rejects_a_copy_whose_file_no_longer_matches_what_git_recorded() {
        #[cfg(unix)]
        mirrored_tests::rejects_a_copy_whose_file_no_longer_matches_what_git_recorded();
    }

    #[test]
    fn rejects_two_tracked_paths_that_are_one_file() {
        #[cfg(unix)]
        mirrored_tests::rejects_two_tracked_paths_that_are_one_file();
    }

    #[test]
    fn leaves_indexes_it_cannot_rewrite_safely_to_git() {
        #[cfg(unix)]
        mirrored_tests::leaves_indexes_it_cannot_rewrite_safely_to_git();
    }

    fn synthetic_index(entries: &[(&str, u32)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"DIRC");
        bytes.extend_from_slice(&2u32.to_be_bytes());
        bytes.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (path, mode) in entries {
            let offset = bytes.len();
            bytes.resize(offset + ENTRY_FIXED_BYTES, 0);
            write_u32(&mut bytes, offset + 24, *mode).unwrap();
            let name_length = path.len() as u16;
            bytes[offset + 60..offset + 62].copy_from_slice(&name_length.to_be_bytes());
            bytes.extend_from_slice(path.as_bytes());
            let entry_bytes = (bytes.len() - offset + 8) & !7usize;
            bytes.resize(offset + entry_bytes, 0);
        }
        let digest = sha1(&bytes);
        bytes.extend_from_slice(&digest);
        bytes
    }

    #[test]
    fn parses_and_restats_a_synthetic_index_and_converts_stats() {
        let bytes = synthetic_index(&[("a.txt", 0o100644), ("run.sh", 0o100755)]);
        let parsed = parse_index(&bytes).unwrap();
        assert_eq!(
            parsed
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            ["a.txt", "run.sh"]
        );
        assert_eq!(kind_for_mode(0o100644), "file");
        assert_eq!(kind_for_mode(0o100755), "executable");
        assert_eq!(kind_for_mode(0o120000), "symlink");
        assert_eq!(kind_for_mode(0o160000), "directory");
        assert_eq!(kind_for_mode(0o040000), "other");

        let stat = index_entry_stat(
            1_500_000_000_123_456_789,
            1_500_000_001_000_000_005,
            7,
            11,
            1000,
            1001,
            42,
            0o100755,
        );
        assert_eq!(stat.ctime_seconds, 1_500_000_000);
        assert_eq!(stat.ctime_nanoseconds, 123_456_789);
        assert_eq!(stat.mtime_seconds, 1_500_000_001);
        assert_eq!(stat.mtime_nanoseconds, 5);
        assert_eq!(stat.kind, "executable");

        let directory_stat = index_entry_stat(0, 0, 0, 0, 0, 0, 0, 0o040000);
        assert_eq!(directory_stat.kind, "directory");
        let other_stat = index_entry_stat(0, 0, 0, 0, 0, 0, 0, 0o020000);
        assert_eq!(other_stat.kind, "other");

        let file_stat = IndexEntryStat {
            ctime_seconds: 11,
            ctime_nanoseconds: 22,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 1,
            ino: 2,
            uid: 3,
            gid: 4,
            size: 0,
            kind: "file",
        };
        let exec_stat = IndexEntryStat {
            ctime_seconds: 33,
            ctime_nanoseconds: 44,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 5,
            ino: 6,
            uid: 7,
            gid: 8,
            size: 0,
            kind: "executable",
        };
        assert!(restat_index(&parsed, &[Some(file_stat.clone()), None], false).is_none());
        assert!(
            restat_index(
                &parsed,
                &[Some(exec_stat.clone()), Some(file_stat.clone())],
                false
            )
            .is_none()
        );
        let mut mismatched = file_stat.clone();
        mismatched.mtime_seconds = 1;
        assert!(
            restat_index(&parsed, &[Some(mismatched), Some(exec_stat.clone())], true).is_none()
        );
        let restated = restat_index(&parsed, &[Some(file_stat), Some(exec_stat)], true).unwrap();
        let reparsed = parse_index(&restated).unwrap();
        assert_eq!(reparsed.entries.len(), 2);
        assert_eq!(reparsed.entries[0].offset, parsed.entries[0].offset);
        let first_offset = parsed.entries[0].offset;
        assert_eq!(read_u32(&restated, first_offset), Some(11));
        assert_eq!(read_u32(&restated, first_offset + 4), Some(22));
        assert_eq!(read_u32(&restated, first_offset + 20), Some(2));
        assert_eq!(read_u32(&restated, first_offset + 24), Some(0o100644));

        let mut unsafe_bytes = bytes.clone();
        let mut extension = b"link".to_vec();
        extension.extend_from_slice(&0u32.to_be_bytes());
        unsafe_bytes.truncate(unsafe_bytes.len() - SHA1_BYTES);
        unsafe_bytes.extend_from_slice(&extension);
        let digest = sha1(&unsafe_bytes);
        unsafe_bytes.extend_from_slice(&digest);
        assert!(parse_index(&unsafe_bytes).is_none());
    }
}
