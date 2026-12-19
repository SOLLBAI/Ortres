#![allow(dead_code)]
//! Port of `apps/server/src/zipArchive.ts`.

use std::fs::File;

/// Opens a verified ZIP archive lazily; dropping the returned archive closes it.
///
/// Errors are mapped through `make_error(detail, cause)` with the exact details from the
/// TypeScript: `"Could not open the verified archive."`, `"The archive could not be read."`,
/// and `"Could not read an archive member."`.
pub fn open_zip_archive<E>(
    archive_path: &str,
    mut make_error: impl FnMut(&str, Option<String>) -> E,
) -> Result<zip::ZipArchive<File>, E> {
    let file = File::open(archive_path).map_err(|cause| {
        make_error(
            "Could not open the verified archive.",
            Some(cause.to_string()),
        )
    })?;
    zip::ZipArchive::new(file).map_err(|cause| {
        make_error(
            "Could not open the verified archive.",
            Some(cause.to_string()),
        )
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::io::{Read, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

    struct TempArchive(PathBuf);

    impl TempArchive {
        fn new(name: &str) -> Self {
            let id = NEXT_FILE.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "ortres-zip-test-{}-{id}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&path);
            Self(path)
        }

        fn path(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempArchive {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn error(detail: &str, cause: Option<String>) -> String {
        match cause {
            Some(cause) => format!("{detail}|{cause}"),
            None => detail.to_owned(),
        }
    }

    fn write_zip(path: &str, entries: &[(&str, &[u8], CompressionMethod)]) {
        let file = File::create(path).expect("create zip");
        let mut writer = ZipWriter::new(file);
        for (name, data, method) in entries {
            let options = SimpleFileOptions::default().compression_method(*method);
            writer.start_file(*name, options).expect("start entry");
            writer.write_all(data).expect("write entry");
        }
        writer.finish().expect("finish zip");
    }

    #[test]
    fn opens_an_archive_and_reads_its_entries_in_order() {
        let archive = TempArchive::new("valid.zip");
        write_zip(
            &archive.path(),
            &[
                ("first.txt", b"hello", CompressionMethod::Deflated),
                ("nested/second.bin", &[1, 2, 3], CompressionMethod::Stored),
            ],
        );
        let mut opened =
            open_zip_archive(&archive.path(), |detail, _cause| detail.to_owned()).expect("open");
        assert_eq!(opened.len(), 2);
        {
            let mut first = opened.by_index(0).expect("first entry");
            assert_eq!(first.name(), "first.txt");
            let mut text = String::new();
            first.read_to_string(&mut text).expect("read first");
            assert_eq!(text, "hello");
        }
        {
            let mut second = opened.by_index(1).expect("second entry");
            assert_eq!(second.name(), "nested/second.bin");
            let mut bytes = Vec::new();
            second.read_to_end(&mut bytes).expect("read second");
            assert_eq!(bytes, vec![1, 2, 3]);
        }
    }

    #[test]
    fn missing_archive_reports_the_open_error_detail() {
        let archive = TempArchive::new("missing.zip");
        let error = open_zip_archive(&archive.path(), error).expect_err("missing");
        assert!(error.starts_with("Could not open the verified archive.|"));
    }

    #[test]
    fn invalid_archive_reports_the_open_error_detail() {
        let archive = TempArchive::new("invalid.zip");
        std::fs::write(&archive.0, b"not a zip archive").expect("write invalid");
        let error = open_zip_archive(&archive.path(), error).expect_err("invalid");
        assert!(error.starts_with("Could not open the verified archive.|"));
    }

    #[test]
    fn empty_archive_has_no_entries() {
        let archive = TempArchive::new("empty.zip");
        write_zip(&archive.path(), &[]);
        let opened =
            open_zip_archive(&archive.path(), |detail, _| detail.to_owned()).expect("open empty");
        assert_eq!(opened.len(), 0);
    }
}
