use pretty_assertions::assert_eq;

use super::*;

fn read(source: &str) -> Read<Vec<Event<'_>>> {
    let mut reader = Reader::new(source, None);
    let mut events = Vec::new();
    while let Some(event) = reader.next_event()? {
        events.push(event);
    }
    Ok(events)
}

fn start<'a>(name: &'a str, attributes: &[(&'a str, &str)]) -> Event<'a> {
    let attributes = attributes.iter();
    Event::Start {
        name,
        attributes: attributes
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect(),
    }
}

/// The files of `office_tests.rs` hold what Node makes of more documents.
#[test]
fn gives_start_text_and_end() {
    let source = "<?xml version='1.0'?>\r\n<w:p w:a='1 &amp;\t2' b=\"'\"><t/>x&#65;<!--y-->z</w:p>";
    let events = vec![
        Event::Text("\n".to_owned()),
        start("w:p", &[("w:a", "1 & 2"), ("b", "'")]),
        start("t", &[]),
        Event::End,
        Event::Text("xA".to_owned()),
        Event::Text("z".to_owned()),
        Event::End,
    ];
    assert_eq!(read(source), Ok(events));
}

#[test]
fn a_document_type_declares_nothing() {
    assert_eq!(
        read("<!DOCTYPE d [<!ENTITY e 'f'>]><d>a</d>"),
        Ok(vec![
            start("d", &[]),
            Event::Text("a".to_owned()),
            Event::End
        ])
    );
    let used = read("<!DOCTYPE d [<!ENTITY e 'f'>]><d>&e;</d>");
    assert_eq!(used, Err(XmlError::Invalid));
}

#[test]
fn reads_any_depth_without_recursion() {
    let source = "<a>".repeat(100_000) + &"</a>".repeat(100_000);
    assert_eq!(read(&source).map(|events| events.len()), Ok(200_000));
}

#[test]
fn a_document_cut_anywhere_is_invalid() {
    let source = "<?xml version='1.1'?><!DOCTYPE é [<!--a--><?b?>]><é c='&lt;'>d<![CDATA[e]]></é>";
    assert!(read(source).is_ok());
    for (end, _) in source.char_indices() {
        assert_eq!(read(&source[..end]), Err(XmlError::Invalid), "{end}");
    }
}
