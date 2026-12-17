const TRIAGE_PROMPT_FILE_NAME: &str = "triage-playbook.md";

fn playbook_link_start() -> String {
    format!("[{TRIAGE_PROMPT_FILE_NAME}](")
}

/// A draft is a triage draft while its message still links the playbook file.
pub fn is_triage_prompt(prompt: &str) -> bool {
    prompt.contains(&playbook_link_start())
}

/// `serializeComposerFileLink` encodes `)` and whitespace, so the first `)` closes the link.
fn playbook_link_end(text: &str, start: usize) -> Option<usize> {
    let search_from = start.checked_add(playbook_link_start().len())?;
    let rest = text.get(search_from..)?;
    rest.find(')').map(|relative| search_from + relative + 1)
}

/// Moves a triage draft to the session another machine prepared: each playbook
/// link in `prompt` becomes the link in `prepared_prompt`, and the rest of the
/// text stays. A prompt without the link comes back unchanged.
pub fn replace_triage_playbook_link(prompt: &str, prepared_prompt: &str) -> String {
    let link_start = playbook_link_start();
    let Some(prepared_start) = prepared_prompt.find(&link_start) else {
        return prompt.to_owned();
    };
    let Some(prepared_end) = playbook_link_end(prepared_prompt, prepared_start) else {
        return prompt.to_owned();
    };
    let Some(link) = prepared_prompt.get(prepared_start..prepared_end) else {
        return prompt.to_owned();
    };
    let mut next = String::new();
    let mut cursor = 0usize;
    loop {
        let start = prompt
            .get(cursor..)
            .and_then(|rest| rest.find(&link_start))
            .map(|relative| cursor + relative);
        let end = start.and_then(|start| playbook_link_end(prompt, start));
        let (Some(start), Some(end)) = (start, end) else {
            if let Some(rest) = prompt.get(cursor..) {
                next.push_str(rest);
            }
            return next;
        };
        if let Some(before) = prompt.get(cursor..start) {
            next.push_str(before);
        }
        next.push_str(link);
        cursor = end;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const LINK: &str = "[triage-playbook.md](/home/u/.t3/a%20b/triage-playbook.md)";
    const LINK2: &str = "[triage-playbook.md](C:/x/triage-playbook.md)";

    #[test]
    fn detects_triage_prompts() {
        assert!(is_triage_prompt(&format!("see {LINK}")));
        assert!(!is_triage_prompt("triage-playbook.md"));
        assert!(!is_triage_prompt("[triage-playbook.md] (x)"));
    }

    #[test]
    fn swaps_triage_playbook_links() {
        assert_eq!(
            replace_triage_playbook_link(&format!("Follow {LINK} now"), &format!("Use {LINK2}.")),
            format!("Follow {LINK2} now")
        );
        assert_eq!(
            replace_triage_playbook_link(&format!("{LINK} and {LINK}"), LINK2),
            format!("{LINK2} and {LINK2}")
        );
        assert_eq!(replace_triage_playbook_link("no link", LINK2), "no link");
        assert_eq!(
            replace_triage_playbook_link(&format!("Follow {LINK}"), "no link here"),
            format!("Follow {LINK}")
        );
        assert_eq!(
            replace_triage_playbook_link("Follow [triage-playbook.md](unclosed", LINK2),
            "Follow [triage-playbook.md](unclosed"
        );
        assert_eq!(
            replace_triage_playbook_link(
                &format!("Follow {LINK}"),
                "[triage-playbook.md](unclosed"
            ),
            format!("Follow {LINK}")
        );
        assert_eq!(
            replace_triage_playbook_link(&format!("é {LINK} ü"), LINK2),
            format!("é {LINK2} ü")
        );
    }
}
