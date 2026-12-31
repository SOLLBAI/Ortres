//! Authenticode, asked of Windows PowerShell as the Electron app's updater does: Rust reaches
//! `WinVerifyTrust` only through `unsafe`.

use serde::Deserialize;

use super::UpdateError;

pub const FILE_ENV: &str = "ORTRES_SIGNED_FILE";
pub const SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
    [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
    $signature = Get-AuthenticodeSignature -LiteralPath $env:ORTRES_SIGNED_FILE; \
    [pscustomobject]@{ status = [int]$signature.Status; \
    subject = [string]$signature.SignerCertificate.Subject } | ConvertTo-Json -Compress";

/// `[System.Management.Automation.SignatureStatus]::Valid`.
const VALID: i64 = 0;

#[derive(Deserialize)]
struct Answer {
    status: i64,
    subject: String,
}

/// The common name on the certificate of a valid signature, from what [`SCRIPT`] printed.
pub fn publisher(answer: &str) -> Result<String, UpdateError> {
    let answer: Answer = serde_json::from_str(answer.trim_start_matches('\u{feff}').trim())
        .map_err(|_| UpdateError::Signature("Windows gave no answer".to_owned()))?;
    if answer.status != VALID {
        return Err(UpdateError::Signature(format!(
            "it is not valid (status {})",
            answer.status
        )));
    }
    common_name(&answer.subject)
        .ok_or_else(|| UpdateError::Signature("it names no publisher".to_owned()))
}

/// The first `CN` of a name such as `CN="Example, Inc.", O=Example`.
fn common_name(subject: &str) -> Option<String> {
    let mut rest = subject;
    loop {
        let (key, after) = rest.split_once('=')?;
        let (value, next) = attribute_value(after.trim_start());
        if key.trim().eq_ignore_ascii_case("CN") {
            return Some(value).filter(|value| !value.is_empty());
        }
        rest = next;
    }
}

/// One value, where quotes keep a comma and a doubled quote is a quote, and what follows it.
fn attribute_value(text: &str) -> (String, &str) {
    let Some(quoted) = text.strip_prefix('"') else {
        let (value, rest) = text.split_once(',').unwrap_or((text, ""));
        return (value.trim().to_owned(), rest);
    };
    let mut value = String::new();
    let mut characters = quoted.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if character != '"' {
            value.push(character);
        } else if characters.next_if(|(_, next)| *next == '"').is_some() {
            value.push('"');
        } else {
            let rest = quoted[index + 1..].trim_start();
            return (value, rest.strip_prefix(',').unwrap_or(rest));
        }
    }
    (value, "")
}
