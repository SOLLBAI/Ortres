//! The message shapes of the sentences ported from `ortres-desktop`: `{name}` placeholders and
//! `{count, plural, ...}`. The app speaks English only, so nothing is translated.

/// Marks a source string kept in a table.
pub const fn msg(source: &'static str) -> &'static str {
    source
}

#[derive(Clone, Copy, Default)]
pub struct I18n;

impl I18n {
    pub fn t(&self, message: &str) -> String {
        message.to_owned()
    }

    /// As [`Self::t`], for a word that other languages translate by where it is used.
    pub fn in_context(&self, _context: &str, message: &str) -> String {
        message.to_owned()
    }

    /// Fills `{name}` placeholders. What a value holds is never read as a placeholder.
    pub fn with(&self, message: &str, vars: &[(&str, &str)]) -> String {
        let mut out = String::with_capacity(message.len() + 16);
        let mut rest = message;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let filled = after.find('}').and_then(|end| {
                let (_, value) = vars.iter().find(|(name, _)| *name == &after[..end])?;
                Some((*value, end))
            });
            rest = match filled {
                Some((value, end)) => {
                    out.push_str(value);
                    &after[end + 1..]
                }
                None => {
                    out.push('{');
                    after
                }
            };
        }
        out.push_str(rest);
        out
    }

    /// A message holding one `{count, plural, ...}`, in its form for `count`.
    pub fn plural(&self, message: &str, count: u64) -> String {
        let form = if count == 1 { "one" } else { "other" };
        let chosen = plural_branch(message, form).unwrap_or_else(|| message.to_owned());
        self.with(&chosen, &[("count", &count.to_string())])
    }
}

/// The text of `{count, plural, ...}` for `form` (else `other`), with what surrounds the block.
fn plural_branch(template: &str, form: &str) -> Option<String> {
    let start = template.find("{count, plural,")?;
    let mut rest = template[start + "{count, plural,".len()..].trim_start();
    let mut chosen = None;
    let mut other = None;
    while !rest.starts_with('}') {
        let (name, after) = rest.split_once('{')?;
        let mut depth = 1;
        let end = after.char_indices().find_map(|(at, c)| {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(at)
        })?;
        let text = &after[..end];
        match name.trim() {
            name if name == form => chosen = Some(text),
            "other" => other = Some(text),
            _ => {}
        }
        rest = after[end + 1..].trim_start();
    }
    let text = chosen.or(other)?;
    Some(format!("{}{text}{}", &template[..start], &rest[1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_placeholders_once() {
        let said = I18n.with(
            "Searched {query} in {target}",
            &[("query", "{target}"), ("target", "src")],
        );
        assert_eq!(said, "Searched {target} in src");
        assert_eq!(I18n.with("a {b", &[]), "a {b");
    }

    #[test]
    fn picks_the_plural_form() {
        let files = "{count, plural, one {Changed {count} file} other {Changed {count} files}}.";
        assert_eq!(I18n.plural(files, 1), "Changed 1 file.");
        assert_eq!(I18n.plural(files, 3), "Changed 3 files.");
    }
}
