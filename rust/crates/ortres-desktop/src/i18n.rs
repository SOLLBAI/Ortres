//! The window's language. The catalogs are the web app's, embedded by `build.rs`; only the
//! chosen one is unpacked.

use ortres_i18n::locales::resolve_app_locale_selection;
use ortres_i18n::{Catalog, CatalogError, translate};

include!(concat!(env!("OUT_DIR"), "/catalogs.rs"));

#[derive(Debug, thiserror::Error)]
pub enum LanguageError {
    #[error("Could not load the translations: {0}")]
    Catalog(#[from] CatalogError),
    #[error("Could not load the translations: the embedded file is damaged")]
    Damaged,
}

/// Marks a source string kept in a table and translated where it is drawn, like the web app's
/// `msg()`. It is how the catalog test finds such strings.
pub const fn msg(source: &'static str) -> &'static str {
    source
}

/// The languages the system asks for, most wanted first.
pub fn system_locales() -> Vec<String> {
    sys_locale::get_locales().collect()
}

pub struct I18n {
    catalog: Catalog,
    locale: String,
}

impl Default for I18n {
    fn default() -> Self {
        Self {
            catalog: Catalog::empty(),
            locale: ortres_i18n::locales::DEFAULT_LOCALE.to_owned(),
        }
    }
}

impl I18n {
    /// Follows the `language` setting; `system` takes the first system locale we speak.
    pub fn set_language(
        &mut self,
        language: &str,
        system_locales: &[String],
    ) -> Result<(), LanguageError> {
        let system: Vec<&str> = system_locales.iter().map(String::as_str).collect();
        let locale = resolve_app_locale_selection(language, &system).catalog_locale;
        if locale == self.locale {
            return Ok(());
        }
        self.catalog = load(&locale)?;
        self.locale = locale;
        Ok(())
    }

    /// The catalog in use, such as `de`.
    pub fn locale(&self) -> &str {
        &self.locale
    }

    /// `message` in the current language, or itself when it has no translation.
    pub fn t(&self, message: &str) -> String {
        self.with(message, &[])
    }

    /// As [`Self::t`], for a word the web app translates by where it is used.
    pub fn in_context(&self, context: &str, message: &str) -> String {
        translate(&self.catalog, message, Some(context), &[])
    }

    /// [`Self::in_context`], filling `{name}` placeholders.
    pub fn in_context_with(&self, context: &str, message: &str, vars: &[(&str, &str)]) -> String {
        translate(&self.catalog, message, Some(context), vars)
    }

    /// A message holding one `{count, plural, ...}`, in the form this language uses for `count`.
    pub fn plural(&self, message: &str, count: u64) -> String {
        let template = translate(&self.catalog, message, None, &[]);
        let form = plural_form(&self.locale, count);
        let chosen = plural_branch(&template, form).unwrap_or(template);
        translate(
            &Catalog::empty(),
            &chosen,
            None,
            &[("count", &count.to_string())],
        )
    }

    /// As [`Self::t`], filling `{name}` placeholders.
    pub fn with(&self, message: &str, vars: &[(&str, &str)]) -> String {
        translate(&self.catalog, message, None, vars)
    }
}

/// The CLDR category of a whole number in the languages the catalogs hold.
fn plural_form(locale: &str, count: u64) -> &'static str {
    match locale {
        "ja" | "ko" | "zh" => "other",
        "fr" | "pt-BR" if count < 2 => "one",
        "fr" | "pt-BR" => "other",
        "ru" => match (count % 10, count % 100) {
            (1, tens) if tens != 11 => "one",
            (2..=4, tens) if !(12..=14).contains(&tens) => "few",
            _ => "many",
        },
        _ if count == 1 => "one",
        _ => "other",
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

/// English, and a locale this build holds no catalog for, translate nothing.
fn load(locale: &str) -> Result<Catalog, LanguageError> {
    let Some((_, packed)) = CATALOGS.iter().find(|(name, _)| *name == locale) else {
        return Ok(Catalog::empty());
    };
    let bytes =
        miniz_oxide::inflate::decompress_to_vec(packed).map_err(|_| LanguageError::Damaged)?;
    let text = String::from_utf8(bytes).map_err(|_| LanguageError::Damaged)?;
    Ok(Catalog::parse(&text)?)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests;
