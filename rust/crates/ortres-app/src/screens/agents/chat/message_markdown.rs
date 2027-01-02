use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use gpui_kit::base::text::{MarkdownExtensions, TextView, TextViewState};
use gpui_kit::*;

use super::mermaid::WorkflowBlock;
use crate::ui::markdown::{MarkdownOptions, chat_markdown, markdown_extensions};

const RETAINED_MESSAGES: usize = 96;

#[derive(Clone, Default)]
pub(in crate::screens::agents) struct Cache(Rc<RefCell<VecDeque<Message>>>);

struct Message {
    key: SharedString,
    source: String,
    state: Entity<TextViewState>,
    extensions: MarkdownExtensions,
}

impl Cache {
    pub(super) fn view(
        &self,
        key: SharedString,
        source: String,
        team: bool,
        options: MarkdownOptions,
        cx: &mut App,
    ) -> TextView {
        let mut recent = self.0.borrow_mut();
        let found = recent.iter().position(|message| message.key == key);
        let mut message = found.and_then(|at| recent.remove(at)).unwrap_or_else(|| {
            let extensions = markdown_extensions(options.clone());
            let extensions = if team {
                extensions.plugin(WorkflowBlock {
                    message: key.clone(),
                })
            } else {
                extensions
            };
            Message {
                key,
                state: cx.new(|cx| TextViewState::markdown(&source, cx)),
                source: source.clone(),
                extensions,
            }
        });
        if message.source != source {
            message
                .state
                .update(cx, |state, cx| state.set_text(&source, cx));
            message.source = source;
        }
        let view = chat_markdown(
            TextView::new(&message.state),
            message.extensions.clone(),
            options,
        );
        // Keep parsed messages warm when Tasks or Workflow replaces the chat view.
        recent.push_front(message);
        recent.truncate(RETAINED_MESSAGES);
        view
    }
}
