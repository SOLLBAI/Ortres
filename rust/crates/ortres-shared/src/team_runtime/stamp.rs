//! The time and the new ids of one change, given from outside so the rules stay repeatable.

use super::state::Message;

pub struct Stamp<'a> {
    pub at: &'a str,
    pub ids: &'a mut dyn FnMut() -> String,
}

impl Stamp<'_> {
    pub fn id(&mut self) -> String {
        (self.ids)()
    }

    pub fn note(&mut self, text: String) -> Message {
        Message::note(self.id(), text, self.at)
    }
}
