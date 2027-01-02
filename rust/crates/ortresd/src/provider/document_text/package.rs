//! The XML parts of a document that is a ZIP archive.

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::time::Instant;

use ortres_paths::normalize_posix_path;
use zip::{CompressionMethod, ZipArchive};

use super::output::{MAX_OUTPUT, Output, Stop};
use super::tree::{self, Node};

const MAX_EXPANDED: u64 = 32 * 1024 * 1024;
const MAX_ENTRIES: u64 = 2048;
const END_RECORD: [u8; 4] = [0x50, 0x4b, 5, 6];
const END_RECORD_LENGTH: usize = 22;
const ZIP64_LOCATOR: [u8; 4] = [0x50, 0x4b, 6, 7];
const ZIP64_LOCATOR_LENGTH: usize = 20;

/// Searching a crafted archive for its directory can take the `zip` crate hours, but it stops at
/// the first error of its reader.
struct Timed<'a> {
    archive: Cursor<&'a [u8]>,
    deadline: Instant,
}

impl Read for Timed<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if Instant::now() < self.deadline {
            self.archive.read(buffer)
        } else {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
}

impl Seek for Timed<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.archive.seek(position)
    }
}

/// The decoded parts of an archive that hold XML.
pub struct Files {
    parts: HashMap<String, String>,
    folded: HashMap<String, String>,
}

impl Files {
    pub fn read(archive: &[u8], deadline: Instant) -> Result<Self, Stop> {
        if entry_count(archive)? > MAX_ENTRIES {
            return Err(Stop::Truncated);
        }
        let invalid = |reason| {
            if Instant::now() < deadline {
                Stop::Rejected(reason)
            } else {
                Stop::TimedOut
            }
        };
        let reader = Timed {
            archive: Cursor::new(archive),
            deadline,
        };
        let mut archive = ZipArchive::new(reader).map_err(|_| invalid("Invalid archive"))?;
        if archive.len() as u64 > MAX_ENTRIES {
            return Err(Stop::Truncated);
        }
        // The crate finds an archive that other bytes precede; yauzl does not.
        if archive.offset() != 0 {
            return Err(Stop::Rejected("Invalid archive"));
        }
        let mut files = Self {
            parts: HashMap::new(),
            folded: HashMap::new(),
        };
        let mut expanded = 0;
        for index in 0..archive.len() {
            // Raw, since Node ignores the checksum that the crate would compare.
            let entry = archive.by_index_raw(index);
            let entry = entry.map_err(|_| invalid("Invalid archive entry"))?;
            let name = entry.name().to_owned();
            let size = entry.size();
            let compressed = entry.compressed_size();
            let method = entry.compression();
            if !is_valid_name(&name) || method == CompressionMethod::Stored && size != compressed {
                return Err(Stop::Rejected("Invalid archive entry"));
            }
            if entry.encrypted() {
                return Err(Stop::Rejected("Encrypted archive"));
            }
            if !holds_xml(&name) {
                continue;
            }
            expanded += size.min(MAX_EXPANDED + 1);
            if size > compressed.saturating_mul(200).max(1024) || expanded > MAX_EXPANDED {
                return Err(Stop::Truncated);
            }
            let mut data = Vec::new();
            // One more byte shows that an entry holds more than it says.
            let read = match method {
                CompressionMethod::Stored => entry.take(size + 1).read_to_end(&mut data),
                CompressionMethod::Deflated => flate2::read::DeflateDecoder::new(entry)
                    .take(size + 1)
                    .read_to_end(&mut data),
                _ => return Err(Stop::Rejected("Unsupported compression")),
            };
            if read.is_err() || data.len() as u64 != size {
                return Err(invalid("Invalid archive entry"));
            }
            let folded = files.folded.entry(name.to_ascii_lowercase());
            folded.or_insert_with(|| name.clone());
            files.parts.insert(name, decode(&data));
        }
        Ok(files)
    }

    /// By the exact name.
    pub fn has_exactly(&self, name: &str) -> bool {
        self.parts.contains_key(name)
    }

    /// OPC part names compare case-insensitively for ASCII letters; exact names win.
    fn part(&self, name: &str) -> Option<&str> {
        let exact = self.parts.get(name).or_else(|| {
            let exact = self.folded.get(&name.to_ascii_lowercase())?;
            self.parts.get(exact)
        });
        exact.map(String::as_str)
    }

    pub fn has(&self, name: &str) -> bool {
        self.part(name).is_some()
    }
}

/// How many entries the archive says it has. The end record is the last thing in it.
fn entry_count(archive: &[u8]) -> Result<u64, Stop> {
    const INVALID: Stop = Stop::Rejected("Invalid archive");
    let last = archive
        .len()
        .checked_sub(END_RECORD_LENGTH)
        .ok_or(INVALID)?;
    let first = last.saturating_sub(usize::from(u16::MAX));
    let at = (first..=last).rev();
    let mut at = at.filter(|at| archive[*at..].starts_with(&END_RECORD));
    let at = at.next().ok_or(INVALID)?;
    let record = &archive[at..];
    let comment = u16::from_le_bytes([record[20], record[21]]);
    if usize::from(comment) != record.len() - END_RECORD_LENGTH {
        return Err(INVALID);
    }
    let locator = at.checked_sub(ZIP64_LOCATOR_LENGTH);
    let locator = locator.map(|start| &archive[start..at]);
    let Some(locator) = locator.filter(|locator| locator.starts_with(&ZIP64_LOCATOR)) else {
        return Ok(u64::from(u16::from_le_bytes([record[10], record[11]])));
    };
    let record = read_u64(locator, 8).and_then(|start| usize::try_from(start).ok());
    let count = record.and_then(|start| read_u64(archive, start.checked_add(32)?));
    count.ok_or(INVALID)
}

fn read_u64(bytes: &[u8], at: usize) -> Option<u64> {
    let bytes = bytes.get(at..)?.first_chunk()?;
    Some(u64::from_le_bytes(*bytes))
}

fn is_valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let has_drive =
        bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':');
    !(has_drive
        || name.starts_with('/')
        || name.contains('\\')
        || name.split('/').any(|part| part == ".."))
}

fn holds_xml(name: &str) -> bool {
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    let extensions = ["xml", "rels", "xhtml", "html", "htm", "opf", "svg"];
    extension.is_some_and(|extension| {
        let mut extensions = extensions.iter();
        extensions.any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// XML's BOM and initial `<` bytes distinguish both UTF-16 byte orders.
fn decode(data: &[u8]) -> String {
    let unit: fn([u8; 2]) -> u16 = match data {
        [0xff, 0xfe, ..] | [b'<', 0, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] | [0, b'<', ..] => u16::from_be_bytes,
        _ => {
            let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
            return String::from_utf8_lossy(data).into_owned();
        }
    };
    let units = data.as_chunks::<2>().0.iter().map(|pair| unit(*pair));
    let units = units.enumerate();
    let units = units.filter_map(|(at, unit)| (at > 0 || unit != 0xfeff).then_some(unit));
    let mut text: String = char::decode_utf16(units)
        .map(|char| char.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if data.len() % 2 == 1 {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text
}

/// What is read from the archive while its text is written.
pub struct Package<'a> {
    pub files: &'a Files,
    pub extension: &'a str,
    pub entities: Option<&'a HashMap<String, String>>,
    /// Parts without a text, named at the end.
    pub skipped: Vec<String>,
    /// How long `skipped` is, in UTF-16 units.
    pub noted: usize,
    /// A part hit a reading limit; what it gave so far is in the tree.
    pub truncated: bool,
}

impl<'a> Package<'a> {
    pub fn skip(&mut self, name: &str) {
        // Notes past the longest text are never shown, and one part can be named many times.
        if self.noted >= MAX_OUTPUT {
            return;
        }
        let note = format!("\n[Skipped document part: {name} (missing or invalid XML).]\n");
        self.noted += note.encode_utf16().count();
        self.skipped.push(note);
    }

    /// A part that is missing or broken counts as an empty one.
    pub fn read(&mut self, name: &str, out: &Output) -> Result<Node<'a>, Stop> {
        out.check_time()?;
        let files = self.files;
        let part = files.part(name).filter(|part| !part.is_empty());
        let node = part.map(|part| tree::parse(part, self.extension, self.entities));
        match node {
            Some(Ok(parsed)) => {
                self.truncated |= parsed.truncated;
                Ok(parsed.node)
            }
            None | Some(Err(Stop::Rejected(_))) => {
                self.skip(name);
                Ok(Node::empty())
            }
            Some(Err(stop)) => Err(stop),
        }
    }

    /// The relations of a part to others within the package.
    pub fn relations(&mut self, part: &str, out: &Output) -> Result<Vec<Relation>, Stop> {
        let relations = self.read(part, out)?;
        let relations = relations.all(&["Relationship"]).into_iter();
        let inside = relations.filter(|node| node.attribute("TargetMode") != Some("External"));
        let owned = |node: &Node, name| node.attribute(name).map(str::to_owned);
        let relations = inside.map(|node| Relation {
            id: owned(node, "Id"),
            kind: owned(node, "Type").unwrap_or_default(),
            target: owned(node, "Target").unwrap_or_default(),
        });
        Ok(relations.collect())
    }

    /// The package relationship names the main part; Word for the web saves `word/document2.xml`.
    pub fn main_part(&mut self, fallback: &str, out: &Output) -> Result<String, Stop> {
        const PACKAGE: &str = "_rels/.rels";
        if self.files.has(PACKAGE) {
            let relations = self.read(PACKAGE, out)?;
            let relations = relations.all(&["Relationship"]);
            let main = relations.iter().find(|relation| {
                let kind = relation.attribute("Type").unwrap_or_default();
                kind.ends_with("/officeDocument")
                    && relation.attribute("TargetMode") != Some("External")
            });
            let target = main.and_then(|main| main.attribute("Target"));
            if let Some(target) = target.filter(|target| !target.is_empty()) {
                let target = normalize_posix_path(target);
                let target = target.strip_prefix('/').unwrap_or(&target);
                if !target.is_empty() && self.files.has(target) {
                    return Ok(target.to_owned());
                }
            }
        }
        Ok(fallback.to_owned())
    }
}

/// Without an attribute, the text is empty: a relation without a target leads nowhere either.
pub struct Relation {
    id: Option<String>,
    pub kind: String,
    pub target: String,
}

/// Relations by their ids. The last one with an id takes the place of the first.
pub struct Relations {
    pub list: Vec<Relation>,
    by_id: HashMap<Option<String>, usize>,
}

impl Relations {
    pub fn new(relations: Vec<Relation>) -> Self {
        let mut list: Vec<Relation> = Vec::with_capacity(relations.len());
        let mut by_id = HashMap::new();
        for relation in relations {
            let index = *by_id.entry(relation.id.clone()).or_insert(list.len());
            match list.get_mut(index) {
                Some(earlier) => *earlier = relation,
                None => list.push(relation),
            }
        }
        Self { list, by_id }
    }

    pub fn target(&self, id: Option<&str>) -> Option<&str> {
        let index = self.by_id.get(&id.map(str::to_owned))?;
        let target = self.list.get(*index)?.target.as_str();
        (!target.is_empty()).then_some(target)
    }
}

/// Where a package keeps the relations of a part.
pub fn relations_of(part: &str) -> String {
    let (folder, name) = part.rsplit_once('/').unwrap_or(("", part));
    beside(folder, &format!("_rels/{name}.rels"))
}

/// `path.posix.dirname` of a part name, but empty at the top.
pub fn folder_of(part: &str) -> &str {
    part.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// `path.posix.join(folder, target)`
pub fn beside(folder: &str, target: &str) -> String {
    let folder = if folder.is_empty() { "." } else { folder };
    if target.is_empty() {
        normalize_posix_path(folder)
    } else {
        normalize_posix_path(&format!("{folder}/{target}"))
    }
}

/// ``path.posix.resolve(`/${folder}`, target).slice(1)``
pub fn resolve(folder: &str, target: &str) -> String {
    let path = if target.starts_with('/') {
        normalize_posix_path(target)
    } else {
        normalize_posix_path(&format!("/{folder}/{target}"))
    };
    path.trim_matches('/').to_owned()
}
