//! Embeds the catalogs of the web app and of its desktop shell, which holds the words of the tray
//! menu, compressed, so an installed app needs no files beside it.
//! English is the source text and needs none.

use std::fmt::Write as _;
use std::path::PathBuf;

/// One catalog with the entries of both. Their keys are hashes of the source text, so equal keys
/// mean equal text; the web app's come last, and win.
fn merged(shell: &str, web: &str) -> Option<String> {
    let entries = |text: &str| {
        let inner = text.trim().strip_prefix('{')?.strip_suffix('}')?.trim();
        Some(inner.to_owned())
    };
    let parts = [entries(shell)?, entries(web)?];
    let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    Some(format!("{{{}}}", parts.join(",")))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    let catalogs = manifest.join("../../../apps/web/src/i18n/translations");
    let shell_catalogs = manifest.join("../../../apps/desktop/src/i18n/translations");
    println!("cargo::rerun-if-changed={}", catalogs.display());
    println!("cargo::rerun-if-changed={}", shell_catalogs.display());
    let mut table = String::from("static CATALOGS: &[(&str, &[u8])] = &[\n");
    if catalogs.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&catalogs)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?;
        files.sort();
        for file in files {
            let Some(locale) = file.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if locale == "en" || file.extension().is_none_or(|kind| kind != "json") {
                continue;
            }
            let web = std::fs::read_to_string(&file)?;
            let shell = shell_catalogs.join(format!("{locale}.json"));
            let text = if shell.is_file() {
                merged(&std::fs::read_to_string(&shell)?, &web)
                    .ok_or_else(|| format!("{locale}.json is not one JSON object"))?
            } else {
                web
            };
            let packed = miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 9);
            let name = format!("{locale}.deflate");
            std::fs::write(out.join(&name), packed)?;
            writeln!(
                table,
                "    ({locale:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{name}\"))),"
            )?;
        }
    } else if std::env::var("PROFILE")? == "release" {
        return Err(format!("no translation catalogs at {}", catalogs.display()).into());
    } else {
        println!("cargo::warning=no translation catalogs; this build speaks English only");
    }
    table.push_str("];\n");
    std::fs::write(out.join("catalogs.rs"), table)?;
    Ok(())
}
