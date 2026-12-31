//! `apps/server/src/vcs/gitIndexStat.ts`: rewriting the stat data of a Git index.

use std::collections::HashSet;

use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};

/// What Git compares in an index entry's stat data. Numbers are already truncated to 32 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Executable,
    Symlink,
    Directory,
    Other,
}

pub struct IndexEntry {
    offset: usize,
    pub path: String,
}

pub struct ParsedIndex {
    bytes: Vec<u8>,
    pub entries: Vec<IndexEntry>,
}

const ENTRY_FIXED_BYTES: usize = 62;
const SHA1_BYTES: usize = 20;
const MODE_TYPE_MASK: u32 = 0o170_000;
#[cfg(unix)]
const MODE_DIRECTORY: u32 = 0o040_000;
const MODE_REGULAR: u32 = 0o100_000;
const MODE_SYMLINK: u32 = 0o120_000;
const MODE_GITLINK: u32 = 0o160_000;
const FLAG_ASSUME_VALID: u16 = 0x8000;
const FLAG_EXTENDED: u16 = 0x4000;
const FLAG_STAGE: u16 = 0x3000;
const FLAG_NAME_LENGTH: u16 = 0x0fff;
const EXTENDED_SKIP_WORKTREE: u16 = 0x4000;
/// Extensions that let Git trust an entry without checking the file, or that point at another
/// index.
const UNSAFE_EXTENSIONS: [&[u8]; 4] = [b"link", b"FSMN", b"sdir", b"UNTR"];

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let field = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes(field.try_into().ok()?))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let field = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes(field.try_into().ok()?))
}

/// Reads a SHA-1 index that Ortres wrote itself (versions 2 and 3). Anything else, including
/// conflicts, sparse entries, split indexes and fsmonitor data, is `None` so callers use Git.
pub fn parse_index(bytes: Vec<u8>) -> Option<ParsedIndex> {
    if bytes.len() < 12 + SHA1_BYTES || !bytes.starts_with(b"DIRC") {
        return None;
    }
    let version = u32_at(&bytes, 4)?;
    if version != 2 && version != 3 {
        return None;
    }
    let end = bytes.len() - SHA1_BYTES;
    if digest(&SHA1_FOR_LEGACY_USE_ONLY, &bytes[..end]).as_ref() != &bytes[end..] {
        return None;
    }
    let count = u32_at(&bytes, 8)?;
    let mut entries = Vec::new();
    let mut offset = 12;
    for _ in 0..count {
        if offset + ENTRY_FIXED_BYTES > end {
            return None;
        }
        let flags = u16_at(&bytes, offset + 60)?;
        if flags & (FLAG_ASSUME_VALID | FLAG_STAGE) != 0 {
            return None;
        }
        let mut name_start = offset + ENTRY_FIXED_BYTES;
        if flags & FLAG_EXTENDED != 0 {
            if version < 3 || u16_at(&bytes, name_start)? & EXTENDED_SKIP_WORKTREE != 0 {
                return None;
            }
            name_start += 2;
        }
        let name_length = flags & FLAG_NAME_LENGTH;
        let name_end = if name_length < FLAG_NAME_LENGTH {
            name_start + usize::from(name_length)
        } else {
            name_start
                + bytes
                    .get(name_start..)?
                    .iter()
                    .position(|&byte| byte == 0)?
        };
        if bytes.get(name_end) != Some(&0) {
            return None;
        }
        let path = String::from_utf8_lossy(bytes.get(name_start..name_end)?).into_owned();
        entries.push(IndexEntry { offset, path });
        // Entries are NUL-padded to a multiple of eight bytes, with at least one NUL.
        offset += (name_end - offset + 8) & !7;
    }

    // Extensions follow the entries as a 4-byte signature and a 4-byte length.
    while offset < end {
        if offset + 8 > end {
            return None;
        }
        if UNSAFE_EXTENSIONS.contains(&&bytes[offset..offset + 4]) {
            return None;
        }
        let length = usize::try_from(u32_at(&bytes, offset + 4)?).ok()?;
        offset = offset.checked_add(8)?.checked_add(length)?;
    }
    (offset == end).then_some(ParsedIndex { bytes, entries })
}

fn kind_of(mode: u32) -> Kind {
    match mode & MODE_TYPE_MASK {
        MODE_REGULAR if mode & 0o111 != 0 => Kind::Executable,
        MODE_REGULAR => Kind::File,
        MODE_SYMLINK => Kind::Symlink,
        MODE_GITLINK => Kind::Directory,
        _ => Kind::Other,
    }
}

/// A copy of the index with each entry's stat data replaced by `stats[i]`, so Git trusts files it
/// did not write itself. With `verify`, an entry whose recorded mtime, size or type differs from
/// its file makes the result `None`: the files no longer match what Git checked out. A missing
/// stat (an uninitialized submodule folder) keeps the entry's recorded data.
pub fn restat_index(
    parsed: &ParsedIndex,
    stats: &[Option<IndexEntryStat>],
    verify: bool,
) -> Option<Vec<u8>> {
    let mut bytes = parsed.bytes.clone();
    // Two tracked paths on one file, as on a case-insensitive volume, cannot both match.
    let mut files = HashSet::new();
    for (index, entry) in parsed.entries.iter().enumerate() {
        let offset = entry.offset;
        let kind = kind_of(u32_at(&bytes, offset + 24)?);
        let Some(stat) = stats.get(index).copied().flatten() else {
            if kind != Kind::Directory {
                return None;
            }
            continue;
        };
        if stat.kind != kind {
            return None;
        }
        if kind != Kind::Directory && !files.insert((stat.dev, stat.ino)) {
            return None;
        }
        if verify
            && kind != Kind::Directory
            && (u32_at(&bytes, offset + 8)? != stat.mtime_seconds
                || u32_at(&bytes, offset + 12)? != stat.mtime_nanoseconds
                || u32_at(&bytes, offset + 36)? != stat.size)
        {
            return None;
        }
        for (field, value) in [
            (0, stat.ctime_seconds),
            (4, stat.ctime_nanoseconds),
            (8, stat.mtime_seconds),
            (12, stat.mtime_nanoseconds),
            (16, stat.dev),
            (20, stat.ino),
            (28, stat.uid),
            (32, stat.gid),
            (36, stat.size),
        ] {
            bytes
                .get_mut(offset + field..offset + field + 4)?
                .copy_from_slice(&value.to_be_bytes());
        }
    }
    let end = bytes.len() - SHA1_BYTES;
    let checksum = digest(&SHA1_FOR_LEGACY_USE_ONLY, &bytes[..end]);
    bytes[end..].copy_from_slice(checksum.as_ref());
    Some(bytes)
}

/// Converts an `lstat` result the way Git does: each field truncated to 32 bits.
#[cfg(unix)]
pub fn index_entry_stat(stat: &std::fs::Metadata) -> IndexEntryStat {
    use std::os::unix::fs::MetadataExt;

    // Truncation to 32 bits is Git's own.
    let low = |value: u64| value as u32;
    let kind = match stat.mode() & MODE_TYPE_MASK {
        MODE_REGULAR if stat.mode() & 0o111 != 0 => Kind::Executable,
        MODE_REGULAR => Kind::File,
        MODE_SYMLINK => Kind::Symlink,
        MODE_DIRECTORY => Kind::Directory,
        _ => Kind::Other,
    };
    IndexEntryStat {
        ctime_seconds: low(stat.ctime() as u64),
        ctime_nanoseconds: low(stat.ctime_nsec() as u64),
        mtime_seconds: low(stat.mtime() as u64),
        mtime_nanoseconds: low(stat.mtime_nsec() as u64),
        dev: low(stat.dev()),
        ino: low(stat.ino()),
        uid: stat.uid(),
        gid: stat.gid(),
        size: low(stat.size()),
        kind,
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "index_stat_tests.rs"]
mod tests;
