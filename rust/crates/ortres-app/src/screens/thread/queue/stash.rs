//! Prompts set aside for later, from `ComposerStashMenu.tsx` and `promptStashStore.ts`. One list
//! for every thread, kept in a file beside the preferences so that it survives a restart.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::*;
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::state::plain_words;
use super::strings as copy;
use crate::live::Live;
use crate::screens::thread::attachments::intake::image_format;
use crate::screens::thread::composer::draft::{DraftAttachment, Notice};
use crate::screens::thread::composer::state::{BoxId, Composer, now_ms};

const SNIPPET_MAX_CHARS: usize = 90;
const FILE: &str = "prompt-stash.json";
/// `MAX_STASH_ENTRIES`
pub const MAX_ENTRIES: usize = 20;
/// `MAX_STASH_ENTRY_ATTACHMENT_CHARS`: a file over it is named and left out.
const MAX_ATTACHMENT_CHARS: usize = 2_700_000;

#[derive(Clone)]
pub struct Stashed {
    pub id: u64,
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
    contexts: Vec<Value>,
    fresh_session: bool,
    /// Milliseconds since 1970.
    pub at: i64,
    /// Files that were too large to keep.
    pub dropped: Vec<String>,
}

/// The newest first.
#[derive(Default)]
pub struct Stash {
    pub entries: Vec<Stashed>,
    last_id: u64,
    /// `None` keeps the list in memory only.
    path: Option<PathBuf>,
    /// A file that could not be read is left alone.
    unreadable: bool,
}

impl Global for Stash {}

/// Reads the list once.
pub fn ensure(cx: &mut App) {
    if !cx.has_global::<Stash>() {
        let path = Live::get(cx).and_then(|live| live.preferences().beside(FILE));
        cx.set_global(Stash::load(path));
    }
}

impl Stash {
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut stash = Self {
            path,
            ..Self::default()
        };
        let Some(path) = &stash.path else {
            return stash;
        };
        let held = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<Value>(&text).ok(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return stash,
            Err(_) => None,
        };
        let Some(entries) = held.as_ref().and_then(|held| held["entries"].as_array()) else {
            stash.unreadable = true;
            return stash;
        };
        stash.entries = entries.iter().filter_map(entry_from).collect();
        stash.last_id = stash.entries.iter().map(|held| held.id).max().unwrap_or(0);
        stash
    }

    fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if self.unreadable {
            return Err("The stash file could not be read.".to_owned());
        }
        let entries: Vec<Value> = self.entries.iter().map(entry_value).collect();
        write_file_string_atomically(path, &json!({ "entries": entries }).to_string())
            .map_err(|error| error.to_string())
    }

    /// Puts an entry at the front; `true` when the oldest one had to go. Nothing changes when
    /// it cannot be saved.
    pub fn push(&mut self, mut entry: Stashed) -> Result<bool, String> {
        entry.id = self.last_id + 1;
        limit_files(&mut entry);
        self.entries.insert(0, entry);
        let evicted = (self.entries.len() > MAX_ENTRIES)
            .then(|| self.entries.pop())
            .flatten();
        if let Err(error) = self.save() {
            self.entries.remove(0);
            self.entries.extend(evicted);
            return Err(error);
        }
        self.last_id += 1;
        Ok(evicted.is_some())
    }

    /// Takes an entry out. The second value says why it may come back after a restart.
    pub fn take(&mut self, index: usize) -> Option<(Stashed, Result<(), String>)> {
        if index >= self.entries.len() {
            return None;
        }
        let entry = self.entries.remove(index);
        let saved = self.save();
        Some((entry, saved))
    }

    fn put_back(&mut self, index: usize, entry: Stashed) {
        self.entries.insert(index.min(self.entries.len()), entry);
        // The entry is on screen again; a failure only means the file still has it.
        let _ = self.save();
    }
}

fn limit_files(entry: &mut Stashed) {
    let mut used = 0;
    let dropped = &mut entry.dropped;
    entry.attachments.retain(|held| {
        let chars = held.bytes.len().div_ceil(3) * 4;
        if used + chars > MAX_ATTACHMENT_CHARS {
            dropped.push(held.name.clone());
            return false;
        }
        used += chars;
        true
    });
}

fn entry_value(entry: &Stashed) -> Value {
    let files: Vec<Value> = entry
        .attachments
        .iter()
        .map(|held| {
            json!({
                "image": held.is_image,
                "name": held.name,
                "mimeType": held.mime_type,
                "pastedText": held.pasted_text,
                "data": encode_base64(&held.bytes),
            })
        })
        .collect();
    json!({
        "id": entry.id,
        "at": entry.at,
        "text": entry.text,
        "freshSession": entry.fresh_session,
        "contexts": entry.contexts,
        "dropped": entry.dropped,
        "files": files,
    })
}

fn entry_from(value: &Value) -> Option<Stashed> {
    let list = |key: &str| value[key].as_array().cloned().unwrap_or_default();
    let attachments = list("files")
        .iter()
        .filter_map(|file| {
            let word = |key: &str| file[key].as_str().unwrap_or_default().to_owned();
            let bytes = decode_base64(file["data"].as_str()?)?;
            let mime_type = word("mimeType");
            let preview = image_format(&mime_type)
                .map(|format| Arc::new(Image::from_bytes(format, bytes.clone())));
            Some(DraftAttachment {
                id: 0,
                is_image: file["image"] == true,
                name: word("name"),
                mime_type,
                bytes: Arc::new(bytes),
                pasted_text: file["pastedText"] == true,
                preview,
                stored: None,
            })
        })
        .collect();
    Some(Stashed {
        id: value["id"].as_u64()?,
        text: value["text"].as_str()?.to_owned(),
        attachments,
        contexts: list("contexts"),
        fresh_session: value["freshSession"] == true,
        at: value["at"].as_i64().unwrap_or_default(),
        dropped: list("dropped")
            .iter()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect(),
    })
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let held = (0..3).fold(0_u32, |held, at| {
            held << 8 | u32::from(chunk.get(at).copied().unwrap_or(0))
        });
        for at in 0..4 {
            text.push(if at <= chunk.len() {
                char::from(ALPHABET[(held >> (18 - 6 * at) & 63) as usize])
            } else {
                '='
            });
        }
    }
    text
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut held, mut bits) = (0_u32, 0);
    for letter in text.bytes().take_while(|letter| *letter != b'=') {
        let value = ALPHABET.iter().position(|held| *held == letter)?;
        held = (held << 6 | value as u32) & 0x3fff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
        }
    }
    Some(bytes)
}

/// `stashEntrySnippet`
pub fn snippet(entry: &Stashed) -> String {
    let words = plain_words(&entry.text);
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if !words.is_empty() {
        let mut kept: String = words.chars().take(SNIPPET_MAX_CHARS).collect();
        if kept.len() < words.len() {
            kept.push('…');
        }
        return kept;
    }
    let count = entry.attachments.len() + entry.dropped.len();
    let images = entry
        .attachments
        .iter()
        .filter(|held| held.is_image)
        .count();
    let noun = match images {
        _ if count == 0 => return copy::EMPTY_PROMPT.to_owned(),
        0 => "file",
        images if images == count => "image",
        _ => "attachment",
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("({count} {noun}{plural})")
}

impl Composer {
    /// Whether the thread's box holds something that can be set aside.
    pub fn can_stash(&self, cx: &App) -> bool {
        self.active_box() == BoxId::Thread
            && self.drafts.get(&BoxId::Thread).is_some_and(|draft| {
                draft.sending.is_none() && draft.preparing.is_empty() && !draft.is_blank(cx)
            })
    }

    /// `false` when nothing was set aside: the box keeps what it holds.
    pub fn stash(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_stash(cx) {
            return false;
        }
        ensure(cx);
        let draft = self.draft(&BoxId::Thread, window, cx);
        let entry = Stashed {
            id: 0,
            text: draft.text(cx).to_string(),
            attachments: draft.attachments.clone(),
            contexts: draft.contexts.clone(),
            fresh_session: draft.fresh_session,
            at: now_ms(),
            dropped: Vec::new(),
        };
        let evicted = match cx.update_global::<Stash, _>(|stash, _| stash.push(entry)) {
            Ok(evicted) => evicted,
            Err(error) => {
                let detail = format!("{error} The composer was left as it was.");
                let notice = Notice::error(copy::STASH_FAILED).detail(detail);
                self.report(notice, window, cx);
                return false;
            }
        };
        let draft = self.draft(&BoxId::Thread, window, cx);
        draft.attachments.clear();
        draft.contexts.clear();
        draft.fresh_session = false;
        draft.notice = None;
        draft.set_text("", window, cx);
        self.edited(&BoxId::Thread, window, cx);
        self.focus(window, cx);
        if evicted {
            let detail = format!(
                "The stash holds {MAX_ENTRIES} prompts; the oldest was removed to make room."
            );
            let notice = Notice::info(copy::STASH_EVICTED).detail(detail);
            self.report(notice, window, cx);
        }
        true
    }

    /// Puts a stashed prompt back. What the box holds is set aside in its place.
    pub fn restore_stashed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_box() != BoxId::Thread {
            return;
        }
        ensure(cx);
        // Taken first: a full stash would push this very entry out to make room.
        let Some((mut entry, saved)) = cx.update_global::<Stash, _>(|stash, _| stash.take(index))
        else {
            return;
        };
        let held = self.drafts.get(&BoxId::Thread);
        if held.is_some_and(|draft| !js_trim(&draft.text(cx)).is_empty() || !draft.has_no_files())
            && !self.stash(window, cx)
        {
            cx.update_global::<Stash, _>(|stash, _| stash.put_back(index, entry));
            return;
        }
        for held in &mut entry.attachments {
            self.next_attachment += 1;
            held.id = self.next_attachment;
        }
        let draft = self.draft(&BoxId::Thread, window, cx);
        draft.set_text(entry.text, window, cx);
        draft.attachments = entry.attachments;
        draft.contexts = entry.contexts;
        draft.fresh_session = entry.fresh_session;
        self.close_popup(window, cx);
        self.edited(&BoxId::Thread, window, cx);
        if !entry.dropped.is_empty() {
            let names = entry.dropped.join(", ");
            let detail =
                format!("{names} exceeded the stash size limit when this prompt was saved.");
            let notice = Notice::info(copy::NOT_RESTORED).detail(detail);
            self.report(notice, window, cx);
        } else if let Err(error) = saved {
            let notice = Notice::info(copy::MAY_REAPPEAR).detail(error);
            self.report(notice, window, cx);
        }
    }

    pub fn delete_stashed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        ensure(cx);
        let taken = cx.update_global::<Stash, _>(|stash, _| stash.take(index));
        if cx.global::<Stash>().entries.is_empty() {
            self.close_popup(window, cx);
        }
        if let Some((_, Err(error))) = taken {
            let notice = Notice::info(copy::MAY_COME_BACK).detail(error);
            self.report(notice, window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn entry(text: &str, files: &[(&str, usize)]) -> Stashed {
        let attachments = files.iter().map(|(name, size)| DraftAttachment {
            id: 1,
            is_image: false,
            name: (*name).to_owned(),
            mime_type: "text/plain".to_owned(),
            bytes: Arc::new(vec![7; *size]),
            pasted_text: true,
            preview: None,
            stored: None,
        });
        Stashed {
            id: 0,
            text: text.to_owned(),
            attachments: attachments.collect(),
            contexts: vec![json!({ "contextId": "c" })],
            fresh_session: true,
            at: 5,
            dropped: Vec::new(),
        }
    }

    #[test]
    fn bytes_come_back_from_their_letters() {
        for bytes in [&b""[..], b"a", b"ab", b"abc", &[0, 255, 254, 253, 1]] {
            assert_eq!(decode_base64(&encode_base64(bytes)).as_deref(), Some(bytes));
        }
        assert_eq!(encode_base64(b"ab"), "YWI=");
    }

    #[test]
    fn a_stash_survives_being_read_again() {
        let folder = std::env::temp_dir().join(format!("ortres-stash-{}", std::process::id()));
        let path = folder.join(FILE);
        let mut stash = Stash::load(Some(path.clone()));
        assert_eq!(
            stash.push(entry("later", &[("a.txt", 4), ("big.bin", 3_000_000)])),
            Ok(false)
        );
        let read = Stash::load(Some(path.clone()));
        let held = &read.entries[0];
        assert_eq!(
            (&*held.text, held.at, held.fresh_session),
            ("later", 5, true)
        );
        assert_eq!(held.attachments.len(), 1);
        assert_eq!(*held.attachments[0].bytes, vec![7; 4]);
        assert!(held.attachments[0].pasted_text);
        assert_eq!(held.dropped, ["big.bin"]);
        assert_eq!(held.contexts, [json!({ "contextId": "c" })]);

        // A file that cannot be read is not written over.
        let _ = std::fs::write(&path, "not json");
        let mut broken = Stash::load(Some(path.clone()));
        assert!(broken.push(entry("new", &[])).is_err());
        assert!(broken.entries.is_empty());
        assert_eq!(
            std::fs::read_to_string(&path).ok().as_deref(),
            Some("not json")
        );
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_full_stash_lets_the_oldest_go() {
        let mut stash = Stash::default();
        for number in 0..MAX_ENTRIES {
            assert_eq!(stash.push(entry(&number.to_string(), &[])), Ok(false));
        }
        assert_eq!(stash.push(entry("one more", &[])), Ok(true));
        assert_eq!(stash.entries.len(), MAX_ENTRIES);
        assert_eq!(stash.entries[0].text, "one more");
        assert_eq!(stash.entries[MAX_ENTRIES - 1].text, "1");
    }
}
