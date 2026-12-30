//! Form data: a guest's message, and the files for a page of the server's browser. It reads what
//! Effect's multipart parser reads under the limits of each, and stops a form with too many parts
//! or bytes before it reaches the disk.

use std::sync::LazyLock;

use axum::body::BodyDataStream;
use futures::StreamExt as _;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use tempfile::TempDir;
use tokio::fs::File;
use tokio::io::AsyncWriteExt as _;

use crate::guest_attachments::GuestUpload;
use crate::guest_share_service::GuestShareAccessError;

pub(in crate::http_without_node) struct Limits {
    pub parts: usize,
    /// With the part's headers.
    pub part_bytes: usize,
    pub total_bytes: usize,
}

const GUEST_LIMITS: Limits = Limits {
    parts: 4 + 4,
    part_bytes: 10 * 1024 * 1024,
    total_bytes: 10 * 1024 * 1024 + 64 * 1024,
};
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 101;
/// RFC 2046. It also bounds what looking for the boundary costs.
const MAX_BOUNDARY_BYTES: usize = 70;
const LINE_END: &[u8] = b"\r\n";
const HEAD_END: &[u8] = b"\r\n\r\n";

type Read<T> = Result<T, GuestShareAccessError>;

/// What a form says of the message, before it is decoded.
#[derive(Default)]
pub(super) struct Form {
    pub share_id: Held,
    pub text: Held,
    pub uploads: Vec<GuestUpload>,
    /// Where the uploads are. Dropping it deletes them.
    folder: Option<TempDir>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum Held {
    #[default]
    Nothing,
    Text(String),
    /// More than one value, or a file.
    Other,
}

impl Held {
    fn add(&mut self, value: String) {
        *self = match self {
            Self::Nothing => Self::Text(value),
            Self::Text(_) | Self::Other => Self::Other,
        };
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PartHead {
    key: String,
    /// `None` for a field.
    file: Option<FileHead>,
}

#[derive(Debug, PartialEq, Eq)]
struct FileHead {
    name: String,
    content_type: String,
}

enum Piece {
    Field(String, String),
    File(String, FileHead),
    /// Of the file before it.
    Bytes(Vec<u8>),
}

enum State {
    /// Text before the first boundary.
    Preamble,
    /// Right after a boundary.
    Start,
    Head(Vec<u8>),
    Field(String, Vec<u8>),
    File,
    Done,
}

struct Parser {
    limits: Limits,
    delimiter: Vec<u8>,
    /// What can be the beginning of a delimiter.
    pending: Vec<u8>,
    state: State,
    parts: usize,
    part_bytes: usize,
    total_bytes: usize,
}

fn position(bytes: &[u8], wanted: &[u8]) -> Option<usize> {
    bytes.windows(wanted.len()).position(|part| part == wanted)
}

impl Parser {
    fn new(boundary: &str, limits: Limits) -> Self {
        Self {
            limits,
            delimiter: format!("\r\n--{boundary}").into_bytes(),
            // The first boundary has no line before it.
            pending: LINE_END.to_vec(),
            state: State::Preamble,
            parts: 0,
            part_bytes: 0,
            total_bytes: 0,
        }
    }

    fn write(&mut self, chunk: &[u8]) -> Read<Vec<Piece>> {
        self.total_bytes += chunk.len();
        if self.total_bytes > self.limits.total_bytes {
            return Err(GuestShareAccessError::TooLarge);
        }
        let mut pieces = Vec::new();
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend(chunk);
        let mut rest = bytes.as_slice();
        while let Some(at) = position(rest, &self.delimiter) {
            self.take(&rest[..at], &mut pieces)?;
            self.end_part(&mut pieces)?;
            rest = &rest[at + self.delimiter.len()..];
        }
        // Two bytes after a boundary say whether it is the last one.
        let ready = rest.len().saturating_sub(self.delimiter.len() - 1);
        let ready = if ready < 2 { 0 } else { ready };
        self.take(&rest[..ready], &mut pieces)?;
        self.pending = rest[ready..].to_vec();
        Ok(pieces)
    }

    fn end(&mut self) -> Read<()> {
        let pending = std::mem::take(&mut self.pending);
        self.take(&pending, &mut Vec::new())?;
        if matches!(self.state, State::Done) {
            return Ok(());
        }
        Err(GuestShareAccessError::Rejected)
    }

    /// Bytes that hold no delimiter.
    fn take(&mut self, bytes: &[u8], pieces: &mut Vec<Piece>) -> Read<()> {
        if bytes.is_empty() || matches!(self.state, State::Preamble | State::Done) {
            return Ok(());
        }
        let mut content = bytes;
        if matches!(self.state, State::Start) {
            if bytes.starts_with(b"--") {
                self.state = State::Done;
                return Ok(());
            }
            self.parts += 1;
            if self.parts > self.limits.parts {
                return Err(GuestShareAccessError::TooManyFiles);
            }
            self.part_bytes = 0;
            self.state = State::Head(Vec::new());
            // The line end after the boundary.
            content = bytes.get(2..).unwrap_or_default();
        }
        self.part_bytes += bytes.len();
        if self.part_bytes > self.limits.part_bytes {
            return Err(GuestShareAccessError::TooLarge);
        }
        match &mut self.state {
            State::Head(head) => {
                let looked_at = head.len().saturating_sub(HEAD_END.len() - 1);
                head.extend(content);
                let end = position(&head[looked_at..], HEAD_END).map(|at| at + looked_at);
                if end.unwrap_or(head.len()) > MAX_HEAD_BYTES {
                    return Err(GuestShareAccessError::Rejected);
                }
                if let Some(end) = end {
                    let content = head.split_off(end + HEAD_END.len());
                    let head = part_head(&head[..end]).ok_or(GuestShareAccessError::Rejected)?;
                    self.state = match head.file {
                        Some(file) => {
                            pieces.push(Piece::File(head.key, file));
                            pieces.push(Piece::Bytes(content));
                            State::File
                        }
                        None => State::Field(head.key, content),
                    };
                }
            }
            State::Field(_, value) => value.extend(content),
            State::File => pieces.push(Piece::Bytes(content.to_vec())),
            State::Preamble | State::Start | State::Done => {}
        }
        Ok(())
    }

    fn end_part(&mut self, pieces: &mut Vec<Piece>) -> Read<()> {
        match std::mem::replace(&mut self.state, State::Start) {
            State::Head(_) => return Err(GuestShareAccessError::Rejected),
            State::Field(key, value) => {
                let value = String::from_utf8_lossy(&value);
                let value = value.strip_prefix('\u{FEFF}').unwrap_or(&value);
                pieces.push(Piece::Field(key, value.to_owned()));
            }
            State::Done => self.state = State::Done,
            State::Preamble | State::Start | State::File => {}
        }
        Ok(())
    }
}

/// A header of a part: Effect's parser reads none of one that is there twice.
#[derive(Default)]
enum Header {
    #[default]
    Missing,
    Once(String),
    Repeated,
}

impl Header {
    fn add(&mut self, value: String) {
        *self = match self {
            Self::Missing => Self::Once(value),
            Self::Once(_) | Self::Repeated => Self::Repeated,
        };
    }
}

fn part_head(head: &[u8]) -> Option<PartHead> {
    let head_text = String::from_utf8_lossy(head);
    let (mut disposition, mut content_type) = (Header::default(), Header::default());
    for (index, line) in head_text.split("\r\n").enumerate() {
        let (name, value) = line.split_once(':')?;
        let is_name = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte);
        let is_value = |c: char| c == '\t' || !c.is_ascii_control();
        if index >= MAX_HEADERS
            || name.is_empty()
            || !name.bytes().all(is_name)
            || !value.chars().all(is_value)
        {
            return None;
        }
        let value = value.trim_start_matches([' ', '\t']).to_owned();
        match name.to_ascii_lowercase().as_str() {
            "content-disposition" => disposition.add(value),
            "content-type" => content_type.add(value),
            _ => {}
        }
    }
    let Disposition { key, file_name } = match disposition {
        Header::Missing => Disposition::default(),
        Header::Once(value) => read_disposition(&value)?,
        Header::Repeated => return None,
    };
    let content_type = match content_type {
        Header::Once(value) => media_type(&value).map(|(kind, _)| kind),
        Header::Missing | Header::Repeated => None,
    };
    let is_file =
        file_name.is_some() || content_type.as_deref() == Some("application/octet-stream");
    let file = is_file.then(|| FileHead {
        name: file_name.unwrap_or_else(|| key.clone()),
        content_type: content_type.unwrap_or_else(|| "application/octet-stream".to_owned()),
    });
    Some(PartHead { key, file })
}

type Pattern = LazyLock<Option<Regex>>;

static TYPE_PARAMETER: Pattern = LazyLock::new(|| parameter(" *", "", " *"));
static DISPOSITION_PARAMETER: Pattern =
    LazyLock::new(|| parameter(r"[ \t]*", r"[ \t]*", r"[ \t]*"));
static EXTENDED_VALUE: Pattern = LazyLock::new(|| {
    Regex::new(r"(?i)^(utf-8|iso-8859-1)'[a-z0-9-]*'((?:%[0-9a-f]{2}|[!#$&+.^_`|~a-z0-9-])*)$").ok()
});

fn parameter(before: &str, around_equals: &str, after: &str) -> Option<Regex> {
    let token = r"[!#$%&'*+.^A-Za-z0-9_`|~-]+";
    let quoted = r#""(?:[\t\x20\x21\x23-\x5b\x5d-\x7e\x{80}-\x{10ffff}]|\\[\t\x20-\x{10ffff}])*""#;
    let name = format!("^;{before}({token}){around_equals}={around_equals}");
    Regex::new(&format!("{name}({quoted}|{token}){after}")).ok()
}

/// The parameters after a header's value, quotes and all. `None` when anything else is there.
fn parameters(mut rest: &str, pattern: &Pattern) -> Option<Vec<(String, String)>> {
    let pattern = LazyLock::force(pattern).as_ref()?;
    let mut found = Vec::new();
    while !rest.is_empty() {
        let next = pattern.captures(rest)?;
        found.push((next[1].to_ascii_lowercase(), next[2].to_owned()));
        rest = &rest[next[0].len()..];
    }
    Some(found)
}

fn unquoted(value: &str) -> Option<&str> {
    value.strip_prefix('"')?.strip_suffix('"')
}

fn is_token(text: &str) -> bool {
    let is_token = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+.^_|~-".contains(&byte);
    !text.is_empty() && text.bytes().all(is_token)
}

fn head_of(header: &str) -> (String, &str) {
    let (value, rest) = header.split_at(header.find(';').unwrap_or(header.len()));
    (js_trim(value).to_ascii_lowercase(), rest)
}

/// A `Content-Type` and its parameters.
fn media_type(header: &str) -> Option<(String, Vec<(String, String)>)> {
    let (value, rest) = head_of(header);
    let (kind, subtype) = value.split_once('/')?;
    if !is_token(kind) || !is_token(subtype) {
        return None;
    }
    let mut parameters = parameters(rest, &TYPE_PARAMETER)?;
    for (_, value) in &mut parameters {
        if let Some(quoted) = unquoted(value) {
            let mut plain = String::with_capacity(quoted.len());
            let mut characters = quoted.chars();
            while let Some(character) = characters.next() {
                let escaped = if character == '\\' {
                    characters.next()
                } else {
                    None
                };
                plain.push(escaped.unwrap_or(character));
            }
            *value = plain;
        }
    }
    Some((value, parameters))
}

#[derive(Default)]
struct Disposition {
    key: String,
    file_name: Option<String>,
}

fn read_disposition(header: &str) -> Option<Disposition> {
    let (kind, rest) = head_of(header);
    if !is_token(&kind) {
        return None;
    }
    let (mut key, mut file_name, mut extended) = (None, None, None);
    let mut names = Vec::new();
    for (name, value) in parameters(rest, &DISPOSITION_PARAMETER)? {
        if names.contains(&name) {
            return None;
        }
        // Escapes stay, as a path can have a backslash that is none.
        let value = unquoted(&value).unwrap_or(&value).to_owned();
        match name.as_str() {
            "name" => key = Some(value),
            "filename" => file_name = Some(value),
            "filename*" => extended = Some(value),
            _ => {}
        }
        names.push(name);
    }
    if kind == "form-data" && key.is_none() {
        return None;
    }
    if let Some(extended) = extended {
        file_name = Some(extended_value(&extended)?);
    }
    Some(Disposition {
        key: key.unwrap_or_default(),
        file_name,
    })
}

/// RFC 8187.
fn extended_value(value: &str) -> Option<String> {
    let found = EXTENDED_VALUE.as_ref()?.captures(value)?;
    let mut pieces = found[2].split('%');
    let mut bytes = pieces.next()?.as_bytes().to_vec();
    for piece in pieces {
        bytes.extend(hex::decode(piece.get(..2)?).ok()?);
        bytes.extend(piece.get(2..)?.as_bytes());
    }
    if found[1].eq_ignore_ascii_case("utf-8") {
        return String::from_utf8(bytes).ok();
    }
    Some(bytes.into_iter().map(char::from).collect())
}

fn boundary_of(content_type: &str) -> Option<String> {
    let (_, parameters) = media_type(content_type)?;
    let mut named = parameters.into_iter();
    let (_, boundary) = named.rfind(|(name, _)| name == "boundary")?;
    (boundary.len() <= MAX_BOUNDARY_BYTES).then_some(boundary)
}

/// Node calls a file that it cannot store too large.
fn unstored<E>(_error: E) -> GuestShareAccessError {
    GuestShareAccessError::TooLarge
}

/// The next upload of the form, on the disk.
async fn store(form: &mut Form, head: FileHead) -> Read<File> {
    let folder = match form.folder.take() {
        Some(folder) => folder,
        None => tempfile::tempdir().map_err(unstored)?,
    };
    let path = folder.path().join(form.uploads.len().to_string());
    form.folder = Some(folder);
    let file = File::create(&path).await.map_err(unstored)?;
    form.uploads.push(GuestUpload {
        name: head.name,
        content_type: head.content_type,
        path: path.to_str().ok_or_else(|| unstored(()))?.to_owned(),
    });
    Ok(file)
}

pub(super) async fn read(content_type: &str, body: &mut BodyDataStream) -> Read<Form> {
    let boundary = boundary_of(content_type).ok_or(GuestShareAccessError::Rejected)?;
    let mut parser = Parser::new(&boundary, GUEST_LIMITS);
    let mut form = Form::default();
    let mut open: Option<File> = None;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| GuestShareAccessError::Rejected)?;
        for piece in parser.write(&chunk)? {
            if !matches!(piece, Piece::Bytes(_))
                && let Some(mut stored) = open.take()
            {
                stored.flush().await.map_err(unstored)?;
            }
            match piece {
                Piece::Field(key, value) => match key.as_str() {
                    "shareId" => form.share_id.add(value),
                    "text" => form.text.add(value),
                    _ => {}
                },
                // A file input that nobody used sends one without a name.
                Piece::File(_, head) if head.name.is_empty() => {}
                Piece::File(key, head) => match key.as_str() {
                    "shareId" => form.share_id = Held::Other,
                    "text" => form.text = Held::Other,
                    "file" => open = Some(store(&mut form, head).await?),
                    _ => {}
                },
                Piece::Bytes(bytes) => {
                    if let Some(open) = &mut open {
                        open.write_all(&bytes).await.map_err(unstored)?;
                    }
                }
            }
        }
    }
    parser.end()?;
    if let Some(mut stored) = open.take() {
        stored.flush().await.map_err(unstored)?;
    }
    Ok(form)
}

pub(in crate::http_without_node) struct SentFile {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Every file of a form, whatever its field. A form that breaks a limit is `TooLarge` or
/// `TooManyFiles`, and one that cannot be read is `Rejected`.
pub(in crate::http_without_node) async fn read_files(
    content_type: &str,
    body: &mut BodyDataStream,
    limits: Limits,
) -> Read<Vec<SentFile>> {
    let boundary = boundary_of(content_type).ok_or(GuestShareAccessError::Rejected)?;
    let mut parser = Parser::new(&boundary, limits);
    let mut files: Vec<SentFile> = Vec::new();
    let mut is_kept = false;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| GuestShareAccessError::Rejected)?;
        for piece in parser.write(&chunk)? {
            match piece {
                Piece::Field(..) => {}
                Piece::File(_, head) => {
                    is_kept = !head.name.is_empty();
                    if is_kept {
                        files.push(SentFile {
                            name: head.name,
                            content_type: head.content_type,
                            bytes: Vec::new(),
                        });
                    }
                }
                Piece::Bytes(bytes) => {
                    if let Some(file) = files.last_mut().filter(|_| is_kept) {
                        file.bytes.extend(bytes);
                    }
                }
            }
        }
    }
    parser.end()?;
    Ok(files)
}
