//! `extractDocumentText` of `apps/server/src/provider/documentTextWorker.ts` for a notebook.

use ortres_provider::codex_stderr::strip_vt_control_characters;
use ortres_provider::provider_opencode::server_v2_open_code2_schema::parse_json;
use ortres_shared::js_text::{js_trim, js_trim_end};
use regex::Regex;
use serde_json::Value;

/// In UTF-16 units, as every count here.
const MAX_OUTPUT: usize = 1_000_000;
const MAX_CELLS: usize = 10_000;
const TRUNCATED: &str = "\n\n[Extracted text truncated at document extraction limits.]";

/// A limit is reached: the text ends here.
struct Truncation;

struct Text {
    result: String,
    remaining: usize,
}

impl Text {
    /// Counts what it leaves out too, so that text without content also ends.
    fn push(&mut self, part: &str) -> Result<(), Truncation> {
        for char in part.chars() {
            let units = char.len_utf16();
            if units > self.remaining {
                self.remaining = 0;
                break;
            }
            self.remaining -= units;
            if char != '\0' {
                self.result.push(char);
            }
        }
        if self.remaining == 0 {
            Err(Truncation)
        } else {
            Ok(())
        }
    }

    fn push_lines(&mut self, value: &Value) -> Result<(), Truncation> {
        lines(value).try_for_each(|line| self.push(line))
    }

    fn push_cells(&mut self, cells: &[Value]) -> Result<(), Truncation> {
        for (index, cell) in cells.iter().enumerate() {
            if index >= MAX_CELLS {
                return Err(Truncation);
            }
            if !(cell.is_object() || cell.is_array()) {
                continue;
            }
            let kind = cell["cell_type"].as_str();
            let kind = kind.filter(|kind| ["code", "raw"].contains(kind));
            let kind = kind.unwrap_or("markdown");
            self.push(&format!("## Cell {} ({kind})\n", index + 1))?;
            self.push_lines(&cell["source"])?;
            if let Some(outputs) = cell["outputs"].as_array() {
                self.push("\nOutput:\n")?;
                for output in outputs {
                    if output.is_object() || output.is_array() {
                        self.push_output(output)?;
                        self.push("\n")?;
                    }
                }
            }
            self.push("\n\n")?;
        }
        Ok(())
    }

    fn push_output(&mut self, output: &Value) -> Result<(), Truncation> {
        if let Some(text) = output.get("text") {
            let text = plain(text);
            return if output["output_type"] == "stream" {
                self.push(&collapse_redraws(text))
            } else {
                self.push(&text)
            };
        }
        if let Some(text) = output["data"].get("text/plain") {
            return self.push(&plain(text));
        }
        if output["output_type"] != "error" {
            return Ok(());
        }
        self.push_lines(&output["ename"])?;
        if let Some(value) = output.get("evalue") {
            self.push(": ")?;
            self.push_lines(value)?;
        }
        self.push("\n")?;
        for line in lines(&output["traceback"]) {
            self.push(&strip_vt_control_characters(line))?;
            self.push("\n")?;
        }
        Ok(())
    }
}

/// A text, or the texts of a list.
fn lines(value: &Value) -> impl Iterator<Item = &str> {
    let listed = value.as_array().into_iter().flatten();
    value
        .as_str()
        .into_iter()
        .chain(listed.filter_map(Value::as_str))
}

/// The fragments can split an escape sequence or a CRLF pair.
fn plain(value: &Value) -> String {
    strip_vt_control_characters(&lines(value).collect::<String>())
}

/// `terminalOutputCollapseRedraws`: what a terminal shows of lines that a carriage return redrew.
fn collapse_redraws(text: String) -> String {
    let unbroken = text.replace("\r\n", "\n");
    if !unbroken.contains('\r') {
        return text;
    }
    let shown: Vec<String> = unbroken.split('\n').map(last_frame).collect();
    shown.join("\n")
}

fn last_frame(line: &str) -> String {
    let mut row: Vec<u16> = Vec::new();
    for frame in line.rsplit('\r') {
        let frame: Vec<u16> = frame.encode_utf16().collect();
        let mut rest = frame.into_iter().skip(row.len()).peekable();
        // A cut through a surrogate pair blanks the glyph's other half, as a terminal does.
        if rest
            .next_if(|unit| (0xdc00..=0xdfff).contains(unit))
            .is_some()
        {
            row.push(u16::from(b' '));
        }
        row.extend(rest);
    }
    String::from_utf16_lossy(&row)
}

/// Why there is no text goes to the log at most, without what the notebook holds.
pub fn extract(source: &str) -> Result<String, &'static str> {
    let book = parse_json(source).map_err(|_| "Invalid notebook")?;
    let cells = book["cells"].as_array().ok_or("Invalid notebook")?;
    let mut text = Text {
        result: String::new(),
        remaining: MAX_OUTPUT,
    };
    let truncated = text.push_cells(cells).is_err();
    let blank_lines =
        Regex::new(r"\n(?:[ \t]*\n){2,}").map_err(|_| "The blank lines cannot be found")?;
    let result = blank_lines.replace_all(&text.result, "\n\n");
    let result = js_trim(&result);
    match (truncated, result.is_empty()) {
        (true, _) => Ok(format!("{}{TRUNCATED}", js_trim_end(result))),
        (false, true) => Err("No text extracted"),
        (false, false) => Ok(result.to_owned()),
    }
}

#[cfg(test)]
#[path = "document_text_notebook_tests.rs"]
mod tests;
