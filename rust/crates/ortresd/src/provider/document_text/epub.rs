//! `document` of `apps/server/src/provider/documentTextWorker.ts` for EPUB: its chapters in reading
//! order.

use std::collections::HashMap;

use ortres_shared::media_preview::decode_uri_component;

use super::office::paragraphs;
use super::output::{Output, Stop};
use super::package::{Package, beside, folder_of};

/// The names that XHTML declares and XML does not know.
/// `apps/server/scripts/rust-document-text-tables.ts` writes them.
pub fn entities() -> Result<HashMap<String, String>, Stop> {
    serde_json::from_str(include_str!("entities.json"))
        .map_err(|_| Stop::Rejected("Unreadable entities"))
}

pub fn chapters(package: &mut Package, out: &mut Output) -> Result<(), Stop> {
    let container = package.read("META-INF/container.xml", out)?;
    let root_file = container.first("rootfile");
    let root_file = root_file.and_then(|file| file.attribute("full-path"));
    let Some(root_file) = root_file.filter(|path| !path.is_empty()) else {
        if package.skipped.is_empty() {
            package.skip("EPUB package");
        }
        return Ok(());
    };
    let decoded = decode_uri_component(root_file);
    let decoded = decoded.filter(|path| package.files.has_exactly(path));
    let root_file = decoded.as_deref().unwrap_or(root_file);

    let book = package.read(root_file, out)?;
    let items = book.all(&["item"]).into_iter();
    let items: HashMap<_, _> = items
        .map(|item| (item.attribute("id"), item.attribute("href")))
        .collect();
    for (index, item) in book.all(&["itemref"]).into_iter().enumerate() {
        let index = index + 1;
        out.push(&format!("\n\n## Chapter {index}\n"))?;
        let href = items.get(&item.attribute("idref")).copied().flatten();
        let path = href.filter(|href| !href.is_empty()).and_then(|href| {
            let path = href.split(['?', '#']).next()?;
            decode_uri_component(path)
        });
        let Some(path) = path else {
            package.skip(&format!("chapter {index}"));
            continue;
        };
        let chapter = beside(folder_of(root_file), &path);
        paragraphs(&package.read(&chapter, out)?, out)?;
    }
    Ok(())
}
