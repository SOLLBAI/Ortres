use core::prelude::v1::test;

use super::prepare::{Kind, Source, classify, format_attachment_size, prepare};

#[test]
fn the_name_decides_what_a_file_is() {
    assert_eq!(classify("a.PNG"), Kind::Image("image/png"));
    assert_eq!(classify("a.svg"), Kind::File("image/svg+xml".to_owned()));
    assert_eq!(classify("a.bmp"), Kind::UnsupportedImage);
    assert_eq!(
        classify("a.unknown"),
        Kind::File("application/octet-stream".to_owned())
    );
}

#[test]
fn sizes_read_as_in_the_web_app() {
    assert_eq!(format_attachment_size(1), "1 KB");
    assert_eq!(format_attachment_size(1025), "2 KB");
    assert_eq!(format_attachment_size(1_572_864), "1.5 MB");
}

#[test]
fn a_file_over_the_limit_or_an_empty_one_is_refused() {
    let folder = std::env::temp_dir().join(format!("ortres-app-attach-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        Source::Path(path)
    };
    let ready = prepare(write("a.log", b"four"), Some(4)).unwrap();
    assert!(!ready.is_image && ready.bytes == b"four");
    assert_eq!(
        prepare(write("b.log", b"fives"), Some(4)).unwrap_err(),
        "'b.log' exceeds the 4 bytes attachment limit."
    );
    assert_eq!(
        prepare(write("c.log", b""), Some(4)).unwrap_err(),
        "'c.log' is empty or could not be read."
    );
    // A server without file attachments still takes images.
    assert!(prepare(write("d.log", b"x"), None).is_err());
    assert!(prepare(write("d.png", b"x"), None).unwrap().is_image);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_clipboard_image_over_ten_megabytes_is_refused() {
    let image = |size| Source::Image {
        mime_type: "image/png",
        bytes: vec![0; size],
    };
    assert!(prepare(image(10 * 1024 * 1024), None).is_ok());
    assert!(prepare(image(10 * 1024 * 1024 + 1), None).is_err());
}
