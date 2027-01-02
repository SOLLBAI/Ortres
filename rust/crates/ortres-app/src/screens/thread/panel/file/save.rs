//! When the text of an edited file is written: a moment after the last key, one write at a time
//! (`apps/web/src/components/files/fileSaveCoordinator.ts`).

/// The state of the writes of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saves {
    /// The newest text that the server does not have yet.
    unsaved: Option<String>,
    writing: Option<String>,
    pub failed: bool,
}

impl Saves {
    pub fn edited(&mut self, text: String) {
        self.unsaved = Some(text);
    }

    pub fn is_dirty(&self) -> bool {
        self.writing.is_some() || self.unsaved.is_some()
    }

    pub fn is_writing(&self) -> bool {
        self.writing.is_some()
    }

    /// The text to write now. `None` while another write runs or nothing changed.
    pub fn start(&mut self) -> Option<String> {
        if self.writing.is_some() {
            return None;
        }
        let text = self.unsaved.take()?;
        self.writing = Some(text.clone());
        self.failed = false;
        Some(text)
    }

    /// A write was refused because the file changed on disk. The text stays unsaved.
    pub fn ended_conflict(&mut self, text: String) {
        self.writing = None;
        self.failed = false;
        self.unsaved = Some(text);
    }

    /// A write of `text` ended. A failed text stays unsaved unless a newer one took its place.
    pub fn ended(&mut self, text: String, written: bool) {
        self.writing = None;
        self.failed = !written;
        if !written {
            self.unsaved.get_or_insert(text);
        }
    }

    /// What must still be written when the file is closed.
    pub fn close(&mut self) -> Option<String> {
        // A write under way may still fail, and nobody is left to hear it.
        self.unsaved.take().or_else(|| self.writing.take())
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn writes_one_text_at_a_time_and_ends_on_the_newest() {
        let mut saves = Saves::default();
        assert_eq!(saves.start(), None);
        saves.edited("one".into());
        assert_eq!(saves.start().as_deref(), Some("one"));
        saves.edited("two".into());
        saves.edited("three".into());
        assert_eq!(saves.start(), None);
        saves.ended("one".into(), true);
        assert!(saves.is_dirty());
        assert_eq!(saves.start().as_deref(), Some("three"));
        saves.ended("three".into(), true);
        assert!(!saves.is_dirty());
    }

    #[test]
    fn a_failed_write_loses_nothing() {
        let mut saves = Saves::default();
        saves.edited("one".into());
        saves.start();
        saves.ended("one".into(), false);
        assert!(saves.failed);
        assert_eq!(saves.close().as_deref(), Some("one"));
        saves.edited("one".into());
        saves.start();
        saves.edited("two".into());
        saves.ended("one".into(), false);
        assert_eq!(saves.close().as_deref(), Some("two"));
    }
}
