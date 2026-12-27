//! What Node's `lstat` tells of a file and the standard library does not.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle as _;

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};

/// Which file a handle is open on, and when that file last changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileChange {
    /// The serial number of the volume, `dev` in Node.
    pub volume: u32,
    /// The file on that volume, `ino` in Node.
    pub index: u64,
    /// 100-nanosecond ticks since 1601, `ctime` in Node. Setting the other times moves it too.
    pub change_time: i64,
}

/// `file` needs no more access than to read attributes.
#[allow(unsafe_code)]
pub fn file_change(file: &File) -> io::Result<FileChange> {
    let mut identity = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrow of `file` keeps the handle open, and `identity` is writable for the call.
    let done = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut identity) };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut times = FILE_BASIC_INFO::default();
    let size = u32::try_from(size_of::<FILE_BASIC_INFO>()).map_err(io::Error::other)?;
    // SAFETY: as above, and `size` is that of `times`, the structure FileBasicInfo asks for.
    let done = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut times).cast(),
            size,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FileChange {
        volume: identity.dwVolumeSerialNumber,
        index: (u64::from(identity.nFileIndexHigh) << 32) | u64::from(identity.nFileIndexLow),
        change_time: times.ChangeTime,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs::FileTimes;
    use std::io::Write as _;

    use super::*;

    #[test]
    fn a_rewritten_file_has_another_change_time_when_its_own_time_is_put_back() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"first").unwrap();
        let time = file.metadata().unwrap().modified().unwrap();
        let before = file_change(&file).unwrap();
        assert_eq!(file_change(&file).unwrap(), before);

        // The clock of the file system has to move on first, which it does in steps.
        let started = std::time::Instant::now();
        let mut after = before;
        while after == before && started.elapsed().as_secs() < 5 {
            file.write_all(b"other").unwrap();
            file.set_times(FileTimes::new().set_modified(time)).unwrap();
            after = file_change(&file).unwrap();
        }

        assert!(after.change_time > before.change_time);
        assert_eq!((after.volume, after.index), (before.volume, before.index));
        assert_eq!(file.metadata().unwrap().modified().unwrap(), time);
        let other = file_change(&tempfile::tempfile().unwrap()).unwrap();
        assert_ne!(other.index, before.index);
    }
}
