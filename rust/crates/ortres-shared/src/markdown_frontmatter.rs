fn closing_end(chars: &[char], at: usize) -> Option<usize> {
    let marker = matches!(
        (chars.get(at), chars.get(at + 1), chars.get(at + 2)),
        (Some('-'), Some('-'), Some('-')) | (Some('.'), Some('.'), Some('.'))
    );
    if !marker {
        return None;
    }
    let mut end = at + 3;
    while matches!(chars.get(end), Some(' ') | Some('\t')) {
        end += 1;
    }
    match chars.get(end) {
        None | Some('\r') | Some('\n') => Some(end),
        Some(_) => None,
    }
}

/// Blanks a leading YAML frontmatter block so previews skip it; line breaks stay and every other
/// character becomes one space per UTF-16 unit (like JS `/[^\r\n]/g` without the `u` flag).
pub fn mask_markdown_frontmatter(markdown: &str) -> String {
    let chars: Vec<char> = markdown.chars().collect();
    let mut opening = usize::from(chars.first() == Some(&'\u{feff}'));
    if !matches!(
        (
            chars.get(opening),
            chars.get(opening + 1),
            chars.get(opening + 2)
        ),
        (Some('-'), Some('-'), Some('-'))
    ) {
        return markdown.to_owned();
    }
    opening += 3;
    while matches!(chars.get(opening), Some(' ') | Some('\t')) {
        opening += 1;
    }
    let after_line_break = match chars.get(opening) {
        Some('\r') if chars.get(opening + 1) == Some(&'\n') => opening + 2,
        Some('\r' | '\n') => opening + 1,
        _ => return markdown.to_owned(),
    };
    let mut closing = closing_end(&chars, after_line_break);
    if closing.is_none() {
        let mut at = after_line_break;
        while at < chars.len() {
            if matches!(chars[at], '\r' | '\n')
                && let Some(end) = closing_end(&chars, at + 1)
            {
                closing = Some(end);
                break;
            }
            at += 1;
        }
    }
    let Some(end) = closing else {
        return markdown.to_owned();
    };
    let mut output = String::new();
    for &character in chars.get(..end).unwrap_or(&[]) {
        if matches!(character, '\r' | '\n') {
            output.push(character);
        } else {
            for _ in 0..character.len_utf16() {
                output.push(' ');
            }
        }
    }
    for &character in chars.get(end..).unwrap_or(&[]) {
        output.push(character);
    }
    output
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn masks_leading_frontmatter() {
        let cases: &[(&str, &str)] = &[
            ("---\ntitle: x\n---\n# Body", "   \n        \n   \n# Body"),
            (
                "\u{feff}---\r\na: 1\r\n...\r\nrest",
                "    \r\n    \r\n   \r\nrest",
            ),
            ("---\n---\nbody", "   \n   \nbody"),
            ("--- \nx\n---  ", "    \n \n     "),
            ("text\n---\nx\n---\n", "text\n---\nx\n---\n"),
            ("---\nunclosed\nbody", "---\nunclosed\nbody"),
            ("----\nx\n----\n", "----\nx\n----\n"),
            ("---\nx: é\n---", "   \n    \n   "),
            ("---\r\nx\r---\rrest", "   \r\n \r   \rrest"),
            ("---\n😀\n---", "   \n  \n   "),
            ("---\n---x\n...\nrest", "   \n    \n   \nrest"),
        ];
        for (input, output) in cases {
            assert_eq!(mask_markdown_frontmatter(input), *output, "input={input:?}");
        }
    }
}
