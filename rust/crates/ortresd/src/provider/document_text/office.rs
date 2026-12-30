//! `document` of `apps/server/src/provider/documentTextWorker.ts` for Word, Excel, PowerPoint and
//! OpenDocument files, and the walks over paragraphs and tables that EPUB shares.

use std::collections::HashMap;

use ortres_shared::js_text::js_trim;

use super::output::{MAX_OUTPUT, Output, Stop};
use super::package::{Package, Relations, beside, folder_of, relations_of, resolve};
use super::tree::{Child, Node, cell_value, has_cell_text, repeat_count, spaces, to_number};

const MAX_ROWS: usize = 10_000;
const MAX_COLUMNS: usize = 512;
/// A notes page also holds the slide image, slide number, date, header and footer placeholders.
const NOTES_PAGE_PLACEHOLDERS: [&str; 5] = ["sldImg", "sldNum", "dt", "hdr", "ftr"];
const RELATIONSHIPS: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];

pub fn word(package: &mut Package, out: &mut Output) -> Result<(), Stop> {
    let main = package.main_part("word/document.xml", out)?;
    paragraphs(&package.read(&main, out)?, out)
}

pub fn open_text(package: &mut Package, out: &mut Output) -> Result<(), Stop> {
    paragraphs(&package.read("content.xml", out)?, out)
}

pub fn open_spreadsheet(package: &mut Package, out: &mut Output) -> Result<(), Stop> {
    let content = package.read("content.xml", out)?;
    for sheet in content.all(&["table"]) {
        let name = sheet.attribute("name").unwrap_or("Untitled");
        out.push(&format!("\n\n## Sheet: {name}\n"))?;
        table(sheet, out)?;
    }
    Ok(())
}

pub fn open_presentation(package: &mut Package, out: &mut Output) -> Result<(), Stop> {
    let content = package.read("content.xml", out)?;
    for (index, page) in content.all(&["page"]).into_iter().enumerate() {
        out.push(&format!("\n\n## Slide {}\n", index + 1))?;
        let is_notes = |child: &Child| matches!(child, Child::Node(node) if node.name == "notes");
        let notes = page.children.iter().position(is_notes);
        for (at, child) in page.children.iter().enumerate() {
            if Some(at) != notes {
                paragraphs_of(child, out)?;
            }
        }
        if let Some(Child::Node(notes)) = notes.and_then(|at| page.children.get(at))
            && has_cell_text(notes)
        {
            out.push("\nNotes:\n")?;
            paragraphs(notes, out)?;
        }
    }
    Ok(())
}

pub fn workbook(package: &mut Package, out: &mut Output) -> Result<(), Stop> {
    let path = package.main_part("xl/workbook.xml", out)?;
    let folder = folder_of(&path);
    let workbook = package.read(&path, out)?;
    let relations = Relations::new(package.relations(&relations_of(&path), out)?);
    let part_path = |part: &str| {
        let kind = format!("/{part}");
        let mut listed = relations.list.iter();
        let relation = listed.find(|relation| relation.kind.ends_with(&kind));
        let target = relation.map(|relation| relation.target.as_str());
        match target.filter(|target| !target.is_empty()) {
            Some(target) => resolve(folder, target),
            None => resolve(folder, &format!("{part}.xml")),
        }
    };
    let from_1904 = workbook
        .first("workbookPr")
        .and_then(|properties| properties.attribute("date1904"))
        .is_some_and(|value| value == "1" || value == "true");

    let styles_path = part_path("styles");
    let styles = if package.files.has(&styles_path) {
        package.read(&styles_path, out)?
    } else {
        Node::empty()
    };
    let custom = styles.all(&["numFmt"]).into_iter();
    let custom =
        custom.map(|format| (format.attribute("numFmtId"), format.attribute("formatCode")));
    let cell_formats = styles.first("cellXfs");
    let formats = Formats {
        ids: cell_formats
            .into_iter()
            .flat_map(|formats| formats.nodes())
            .map(|format| format.attribute("numFmtId"))
            .collect(),
        custom: custom.collect(),
        date_system: if from_1904 { "1904" } else { "1900" },
    };

    let strings_path = part_path("sharedStrings");
    let strings = if package.files.has(&strings_path) {
        package.read(&strings_path, out)?
    } else {
        Node::empty()
    };
    let strings = strings.all(&["si"]).into_iter();
    let strings: Vec<_> = strings.map(|text| (text, has_cell_text(text))).collect();

    for sheet in workbook.all(&["sheet"]) {
        // JavaScript writes a missing name so.
        let name = sheet.attribute("name").unwrap_or("undefined");
        out.push(&format!("\n## Sheet: {name}\n"))?;
        let id = sheet.attribute("r:id").or_else(|| sheet.attribute("id"));
        let Some(target) = relations.target(id) else {
            package.skip(&format!("sheet relationship {name}"));
            continue;
        };
        let sheet = package.read(&resolve(folder, target), out)?;
        worksheet(&sheet, &strings, &formats, out)?;
    }
    Ok(())
}

struct Formats<'a> {
    /// The number format of each cell format.
    ids: Vec<Option<&'a str>>,
    custom: HashMap<Option<&'a str>, Option<&'a str>>,
    date_system: &'static str,
}

/// The shared strings, and whether each has a text.
type Strings<'a> = [(&'a Node<'a>, bool)];

fn worksheet(
    sheet: &Node,
    strings: &Strings,
    formats: &Formats,
    out: &mut Output,
) -> Result<(), Stop> {
    let mut rows = 0;
    for row in sheet.all(&["row"]) {
        out.check_time()?;
        let mut cells: Vec<Option<&Node>> = Vec::new();
        let mut next_column = 0_usize;
        let mut truncated = false;
        for cell in row.nodes().filter(|node| node.name == "c") {
            let column = column_of(cell).unwrap_or(next_column);
            next_column = column.saturating_add(1);
            if !is_populated(cell, strings) {
                continue;
            }
            if column >= MAX_COLUMNS {
                truncated = true;
                continue;
            }
            if cells.len() <= column {
                cells.resize(column + 1, None);
            }
            cells[column] = Some(cell);
        }
        if cells.is_empty() && !truncated {
            continue;
        }
        rows += 1;
        if rows > MAX_ROWS {
            return Err(Stop::Truncated);
        }
        for (column, cell) in cells.into_iter().enumerate() {
            if column > 0 {
                out.push("\t")?;
            }
            if let Some(cell) = cell {
                worksheet_cell(cell, strings, formats, out)?;
            }
        }
        out.push("\n")?;
        if truncated {
            return Err(Stop::Truncated);
        }
    }
    Ok(())
}

/// The column that a cell reference such as `AB12` names, from 0.
fn column_of(cell: &Node) -> Option<usize> {
    let letters = cell.attribute("r")?.bytes();
    let mut letters = letters.take_while(u8::is_ascii_uppercase).peekable();
    letters.peek()?;
    let column = letters.fold(0_usize, |column, letter| {
        let letter = usize::from(letter - b'A') + 1;
        column.saturating_mul(26).saturating_add(letter)
    });
    Some(column - 1)
}

/// `list[Number(index)]`
fn at_index<'l, T>(list: &'l [T], index: &str) -> Option<&'l T> {
    let index = to_number(index);
    let whole = index.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&index);
    if whole {
        list.get(index as usize)
    } else {
        None
    }
}

fn is_populated(cell: &Node, strings: &Strings) -> bool {
    let value = cell.first("v");
    match cell.attribute("t") {
        Some("s") => {
            let index = value.and_then(Node::first_text).map_or("", js_trim);
            !index.is_empty() && at_index(strings, index).is_some_and(|(_, has_text)| *has_text)
        }
        Some("inlineStr") => has_cell_text(cell),
        _ => value.is_some_and(has_cell_text) || cell.all(&["f"]).into_iter().any(has_cell_text),
    }
}

fn worksheet_cell(
    cell: &Node,
    strings: &Strings,
    formats: &Formats,
    out: &mut Output,
) -> Result<(), Stop> {
    let value = cell.first("v");
    let raw = value.and_then(Node::first_text).unwrap_or_default();
    let trimmed = js_trim(raw);
    let kind = cell.attribute("t");
    match kind {
        Some("s") => {
            if let Some((shared, _)) = at_index(strings, raw) {
                in_cell(out, |out| escaped_text(shared, out))?;
            }
            return Ok(());
        }
        Some("inlineStr") => return in_cell(out, |out| escaped_text(cell, out)),
        Some("b") if trimmed == "0" => return in_cell(out, |out| out.push("false")),
        Some("b") if trimmed == "1" => return in_cell(out, |out| out.push("true")),
        _ => {}
    }
    if let Some(value) = value.filter(|value| has_cell_text(value)) {
        in_cell(out, |out| escaped_text(value, out))?;
    } else {
        for formula in cell.all(&["f"]) {
            in_cell(out, |out| text(formula, out))?;
        }
    }
    let format = at_index(&formats.ids, cell.attribute("s").unwrap_or("0"));
    let id = format.copied().flatten().unwrap_or_default();
    if !matches!(kind, None | Some("n")) || trimmed.is_empty() || id.is_empty() || id == "0" {
        return Ok(());
    }
    let code = formats.custom.get(&Some(id)).copied().flatten();
    let code = code.filter(|code| !code.is_empty());
    let code = code.map_or(String::new(), |code| format!("; format={code}"));
    out.push(&format!(
        " [Excel numFmtId={id}{code}; date system {}]",
        formats.date_system
    ))
}

pub fn presentation(package: &mut Package, out: &mut Output) -> Result<(), Stop> {
    let path = package.main_part("ppt/presentation.xml", out)?;
    let folder = folder_of(&path);
    let relations = Relations::new(package.relations(&relations_of(&path), out)?);
    let root = package.read(&path, out)?;
    let Some(presentation) = root.nodes().next() else {
        return Ok(());
    };
    let Some(list) = presentation.nodes().find(|node| node.name == "sldIdLst") else {
        return Ok(());
    };
    let slides = list.nodes().filter(|node| node.name == "sldId");
    for (index, slide) in slides.enumerate() {
        let index = index + 1;
        out.push(&format!("\n\n## Slide {index}\n"))?;
        let id = slide_relation(slide, &[list, presentation]);
        let Some(target) = relations.target(id) else {
            package.skip(&format!("slide relationship {index}"));
            continue;
        };
        let name = resolve(folder, target);
        paragraphs(&package.read(&name, out)?, out)?;
        let slide_relations = relations_of(&name);
        if !package.files.has(&slide_relations) {
            continue;
        }
        for relation in package.relations(&slide_relations, out)? {
            if !relation.kind.ends_with("/notesSlide") || relation.target.is_empty() {
                continue;
            }
            let notes = match relation.target.strip_prefix('/') {
                Some(target) => target.to_owned(),
                None => beside(folder_of(&name), &relation.target),
            };
            let mut notes = package.read(&notes, out)?;
            remove_placeholders(&mut notes);
            if has_cell_text(&notes) {
                out.push("Notes:\n")?;
                paragraphs(&notes, out)?;
            }
        }
    }
    Ok(())
}

/// The id of the relation from a slide of the list, whatever prefix the file has for relations.
fn slide_relation<'a>(slide: &'a Node, parents: &[&Node]) -> Option<&'a str> {
    for (name, value) in slide.attributes() {
        let Some(prefix) = name.strip_suffix(":id") else {
            continue;
        };
        let binding = format!("xmlns:{prefix}");
        let mut parents = parents.iter();
        let namespace = slide.attribute(&binding);
        let namespace = namespace.or_else(|| parents.find_map(|node| node.attribute(&binding)));
        if namespace.is_some_and(|namespace| RELATIONSHIPS.contains(&namespace)) {
            return Some(value);
        }
    }
    slide.attribute("r:id").or_else(|| slide.attribute("id"))
}

fn remove_placeholders(node: &mut Node) {
    node.children.retain(|child| match child {
        Child::Node(shape) if shape.name == "sp" => {
            let kind = shape.first("ph").and_then(|node| node.attribute("type"));
            !NOTES_PAGE_PLACEHOLDERS.contains(&kind.unwrap_or_default())
        }
        _ => true,
    });
    for child in &mut node.children {
        if let Child::Node(node) = child {
            remove_placeholders(node);
        }
    }
}

fn is_line_break(node: &Node) -> bool {
    ["br", "line-break", "cr"].contains(&node.name)
}

/// The text within a paragraph.
fn text(node: &Node, out: &mut Output) -> Result<(), Stop> {
    if node.is_hidden() {
        return Ok(());
    }
    match node.name {
        // Word text boxes hold their own paragraphs inside the anchoring paragraph.
        "txbxContent" => return paragraphs(node, out),
        "tab" | "ptab" | "cell" => return out.push("\t"),
        "noBreakHyphen" => return out.push("\u{2011}"),
        _ if is_line_break(node) => return out.push("\n"),
        _ => {}
    }
    if let Some(count) = node.space_count {
        return out.push_units(spaces(count));
    }
    for child in &node.children {
        match child {
            Child::Text(part) => out.push(part)?,
            Child::Node(node) => text(node, out)?,
        }
    }
    Ok(())
}

/// The text of a SpreadsheetML string, whose `t` and `v` values can hold escaped characters.
fn escaped_text(node: &Node, out: &mut Output) -> Result<(), Stop> {
    if node.is_hidden() {
        return Ok(());
    }
    if node.name != "t" && node.name != "v" {
        return node.nodes().try_for_each(|node| escaped_text(node, out));
    }
    let mut value = String::new();
    for child in &node.children {
        if let Child::Text(part) = child {
            value.push_str(part);
        }
    }
    out.push_units(unescape(&value))
}

/// ST_Xstring: `_xHHHH_` is one UTF-16 code unit, and an escaped lead underscore
/// (`_x005F_xHHHH_`) keeps the literal `_xHHHH_`. Decoded in one pass, as far as it can count.
fn unescape(text: &str) -> Vec<u16> {
    let mut units = Vec::new();
    let mut rest = text;
    while units.len() < MAX_OUTPUT
        && let Some(char) = rest.chars().next()
    {
        if let Some(unit) = escaped_unit(rest) {
            // An escaped underscore can be the first one of a literal.
            let literal = &rest[ESCAPE_LENGTH - 1..];
            if unit == u16::from(b'_') && escaped_unit(literal).is_some() {
                units.extend(literal[..ESCAPE_LENGTH].encode_utf16());
                rest = &literal[ESCAPE_LENGTH..];
            } else {
                units.push(unit);
                rest = &rest[ESCAPE_LENGTH..];
            }
        } else {
            units.extend(char.encode_utf16(&mut [0; 2]).iter());
            rest = &rest[char.len_utf8()..];
        }
    }
    units
}

const ESCAPE_LENGTH: usize = "_xHHHH_".len();

/// The unit that an escape at the start of a text stands for.
fn escaped_unit(text: &str) -> Option<u16> {
    let digits = text.strip_prefix("_x")?.get(..4)?;
    let valid = digits.bytes().all(|byte| byte.is_ascii_hexdigit());
    if valid && text[ESCAPE_LENGTH - 1..].starts_with('_') {
        u16::from_str_radix(digits, 16).ok()
    } else {
        None
    }
}

fn in_cell(
    out: &mut Output,
    write: impl FnOnce(&mut Output) -> Result<(), Stop>,
) -> Result<(), Stop> {
    out.start_cell();
    write(out)?;
    out.end_cell();
    Ok(())
}

pub fn paragraphs(node: &Node, out: &mut Output) -> Result<(), Stop> {
    if node.is_hidden() {
        return Ok(());
    }
    node.children
        .iter()
        .try_for_each(|child| paragraphs_of(child, out))
}

fn paragraphs_of(child: &Child, out: &mut Output) -> Result<(), Stop> {
    let node = match child {
        Child::Text(text) => return out.push(text),
        Child::Node(node) => node,
    };
    if is_line_break(node) {
        return out.push("\n");
    }
    match node.name {
        "tbl" | "table" => table(node, out),
        "p" | "h" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            out.check_time()?;
            let marks = heading_level(node)?;
            if let Some(marks) = marks {
                out.push(&format!("{} ", "#".repeat(marks)))?;
            }
            text(node, out)?;
            out.push("\n")
        }
        "li" | "div" | "section" => {
            paragraphs(node, out)?;
            out.push("\n")
        }
        _ => paragraphs(node, out),
    }
}

/// How many marks stand before a heading; `None` for any other paragraph.
fn heading_level(node: &Node) -> Result<Option<usize>, Stop> {
    if node.name == "h" {
        let level = to_number(node.attribute("outline-level").unwrap_or_default());
        let level = if level.is_nan() || level == 0.0 {
            1.0
        } else {
            level
        };
        let marks = level.min(6.0).trunc();
        return if marks < 0.0 {
            Err(Stop::Rejected("Invalid heading level"))
        } else {
            Ok(Some(marks as usize))
        };
    }
    let level = match node.name.strip_prefix('h') {
        Some(level) => level,
        None => {
            let style = node.first_outside("pStyle", &["pPrChange", "txbxContent"]);
            let style = style.and_then(|style| style.attribute("val"));
            let style = style.unwrap_or_default();
            match style.split_at_checked("heading".len()) {
                Some((name, level)) if name.eq_ignore_ascii_case("heading") => level,
                _ => "",
            }
        }
    };
    Ok(match level.as_bytes() {
        [level @ b'1'..=b'6'] => Some(usize::from(level - b'0')),
        _ => None,
    })
}

fn table(node: &Node, out: &mut Output) -> Result<(), Stop> {
    let mut row_count = 0;
    for row in node.all(&["tr", "table-row"]) {
        // Word nests a cell inside w:sdt when a content control wraps the whole cell.
        let mut cells = row.all(&["tc", "table-cell", "covered-table-cell", "td", "th"]);
        // ODS writers pad sheets with repeated empty rows and trailing cells.
        while cells.last().is_some_and(|cell| !has_cell_text(cell)) {
            cells.pop();
        }
        if cells.is_empty() {
            continue;
        }
        for _ in 0..repeat_count(row.attribute("number-rows-repeated"))? {
            row_count += 1;
            if row_count > MAX_ROWS {
                return Err(Stop::Truncated);
            }
            table_row(&cells, out)?;
        }
    }
    Ok(())
}

fn table_row(cells: &[&Node], out: &mut Output) -> Result<(), Stop> {
    let mut column = 0;
    for cell in cells {
        for _ in 0..repeat_count(cell.attribute("number-columns-repeated"))? {
            out.check_time()?;
            if column >= MAX_COLUMNS {
                return Err(Stop::Truncated);
            }
            if column > 0 {
                out.push("\t")?;
            }
            column += 1;
            // LibreOffice hides the contents a merge covers; the cell still holds its column.
            if cell.name == "covered-table-cell" {
                continue;
            }
            in_cell(out, |out| {
                paragraphs(cell, out)?;
                out.push_fallback(&cell_value(cell))
            })?;
        }
    }
    out.push("\n")
}

#[cfg(test)]
#[path = "office_tests.rs"]
mod tests;
