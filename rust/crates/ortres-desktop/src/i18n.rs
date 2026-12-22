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

    /// As [`Self::t`], filling `{name}` placeholders.
    pub fn with(&self, message: &str, vars: &[(&str, &str)]) -> String {
        translate(&self.catalog, message, None, vars)
    }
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
