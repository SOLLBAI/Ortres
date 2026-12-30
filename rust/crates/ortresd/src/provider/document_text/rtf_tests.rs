use pretty_assertions::assert_eq;

use super::*;

/// The files of `office_tests.rs` hold the texts that Node gives for RTF.
#[test]
fn every_code_page_has_its_table() {
    let mut decoders = Decoders::default();
    let fonts = (0..=255).filter_map(|charset| code_pages::of_font(f64::from(charset)));
    let numbers = (0..=65_001).filter_map(|number| code_pages::of_number(f64::from(number)));
    for page in fonts.chain(numbers) {
        let (bytes, expected) = match page {
            "shift_jis" => (&b"\x82\xa0"[..], "あ"),
            "gbk" => (&b"\xc4\xe3"[..], "你"),
            "euc-kr" => (&b"\xbe\xc8"[..], "안"),
            "big5" => (&b"\xa7\x41"[..], "你"),
            "utf-8" => (&b"\xe2\x9c\x93"[..], "✓"),
            "macintosh" => (&b"\x8e"[..], "é"),
            "ibm866" => (&b"\x8f"[..], "П"),
            "windows-1251" => (&b"\xcf"[..], "П"),
            "windows-1253" => (&b"\xe1"[..], "α"),
            "windows-1255" => (&b"\xe0"[..], "א"),
            "windows-1256" => (&b"\xc7"[..], "ا"),
            "windows-874" => (&b"\xa1"[..], "ก"),
            _ => (&b"\xc9"[..], "É"),
        };
        assert_eq!(decoders.decode(page, bytes), expected, "{page}");
    }
}
