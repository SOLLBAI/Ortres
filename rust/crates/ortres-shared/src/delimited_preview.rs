use crate::image::{GENERIC_MIME_TYPES, base_mime_type};

pub fn file_preview_delimiter(name: &str, mime_type: Option<&str>) -> Option<char> {
    if let Some(m) = mime_type {
        let base = base_mime_type(m);
        // Some("") behaves like None per spec (mime empty -> fall through)
        if !base.is_empty() {
            if base == "text/csv" {
                return Some(',');
            }
            if base == "text/tab-separated-values" {
                return Some('\t');
            }
            if base != "text/plain" && !GENERIC_MIME_TYPES.contains(&base.as_str()) {
                return None;
            }
        }
    }
    if name.len() >= 4 {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".csv") {
            return Some(',');
        }
        if lower.ends_with(".tsv") {
            return Some('\t');
        }
    }
    None
}

pub fn csv_preview_delimiter(text: &str) -> char {
    // Port exactly from delimitedPreview.ts csvPreviewDelimiter
    // Work in UTF-16 code units like JS
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = if !units.is_empty() && units[0] == 0xFEFF {
        1
    } else {
        0
    };
    let mut commas = [0usize, 0usize];
    let mut semicolons = [0usize, 0usize];
    let mut record: usize = 0;
    let mut second = false;
    let mut quoted = false;
    let mut field_start = true;
    let mut i = start;
    while i < units.len() {
        let ch = units[i];
        // Port of TS: only skip second/field_start update when quoted and char != '"'
        if quoted {
            if ch != 0x22 {
                i += 1;
                continue;
            }
            if i + 1 < units.len() && units[i + 1] == 0x22 {
                i += 1; // TS does index++ then falls through; our loop will do i+=1 again below, so advance one extra here and fall through with extra i handling
            // To match TS exactly: escaped quote does not count as delimiter, but still updates field_start.
            // TS: index++ (skip second quote) then continue outer loop increment? Actually TS: if next is ", index++ then continue? No, TS has `if (text[index+1]==='"') index++; else quoted=false;` then NO continue - fall through to second/field_start update.
            // So for escaped, we consumed two quotes, need to update second/field_start based on the first quote char? TS sets field_start = char === "," || ";" ; char is '"', so false. We need same.
            // So after handling escaped, set i to point to second quote's position then let fall-through logic handle, then increment.
            } else {
                quoted = false;
            }
        } else if ch == 0x22 && field_start {
            quoted = true;
        } else if ch == 0x0A || ch == 0x0D {
            if record == 1 {
                break;
            }
            if ch == 0x0D && i + 1 < units.len() && units[i + 1] == 0x0A {
                i += 1;
            }
            record = 1;
            field_start = true;
            i += 1;
            continue;
        } else if ch == 0x2C {
            commas[record] += 1;
        } else if ch == 0x3B {
            semicolons[record] += 1;
        }
        if record == 1 {
            second = true;
        }
        field_start = ch == 0x2C || ch == 0x3B;
        i += 1;
    }
    if semicolons[0] <= commas[0] {
        return ',';
    }
    if !second {
        return ';';
    }
    let consistent_commas = commas[0] > 0 && commas[1] == commas[0];
    if semicolons[1] == semicolons[0] && !consistent_commas {
        ';'
    } else {
        ','
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelimitedPreviewLimits {
    pub max_rows: usize,
    pub max_columns: usize,
    /// In UTF-16 code units, as JavaScript's `string.length`.
    pub max_cell_length: usize,
    /// `limits.detectCsv !== false`.
    pub detect_csv: bool,
}

impl Default for DelimitedPreviewLimits {
    fn default() -> Self {
        Self {
            max_rows: 100,
            max_columns: 30,
            max_cell_length: 2000,
            detect_csv: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelimitedPreview {
    pub rows: Vec<Vec<String>>,
    pub truncated: bool,
}

pub fn parse_delimited_preview(
    text: &str,
    mut delimiter: char,
    limits: &DelimitedPreviewLimits,
) -> DelimitedPreview {
    if delimiter == ',' && limits.detect_csv {
        delimiter = csv_preview_delimiter(text);
    }
    // Work in UTF-16 code units exactly like TS
    let units: Vec<u16> = text.encode_utf16().collect();
    let delim_u16 = delimiter as u16; // ',' ';' '\t' are all < 0x80
    let row_start_init = if !units.is_empty() && units[0] == 0xFEFF {
        1
    } else {
        0
    };
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell: Vec<u16> = Vec::new();
    let mut quoted = false;
    let mut truncated = false;
    let mut row_start = row_start_init;

    let mut index = row_start;
    while index < units.len() {
        let ch = units[index];
        // '"' = 0x22
        if ch == 0x22 {
            if quoted && index + 1 < units.len() && units[index + 1] == 0x22 {
                if cell.len() <= limits.max_cell_length {
                    cell.push(0x22);
                } else {
                    truncated = true;
                }
                index += 2;
                continue;
            }
            if quoted || cell.is_empty() {
                quoted = !quoted;
                index += 1;
                continue;
            }
        }
        let is_delim = !quoted && ch == delim_u16;
        let is_nl = !quoted && (ch == 0x0A || ch == 0x0D);
        if is_delim || is_nl {
            // endCell
            if cell.len() > limits.max_cell_length {
                let mut end = limits.max_cell_length;
                if end > 0 {
                    let before = cell[end - 1];
                    let after = if end < cell.len() { cell[end] } else { 0 };
                    if (0xD800..=0xDBFF).contains(&before) && (0xDC00..=0xDFFF).contains(&after) {
                        end -= 1;
                    }
                }
                cell.truncate(end);
                truncated = true;
            }
            if row.len() < limits.max_columns {
                row.push(String::from_utf16_lossy(&cell));
            } else {
                truncated = true;
            }
            cell.clear();

            if !is_delim {
                rows.push(std::mem::take(&mut row));
                // handle \r\n
                if ch == 0x0D && index + 1 < units.len() && units[index + 1] == 0x0A {
                    index += 1;
                }
                row_start = index + 1;
                if rows.len() == limits.max_rows {
                    let final_truncated = truncated || index < units.len().saturating_sub(1);
                    return DelimitedPreview {
                        rows,
                        truncated: final_truncated,
                    };
                }
            }
            index += 1;
        } else if cell.len() <= limits.max_cell_length {
            cell.push(ch);
            index += 1;
        } else {
            truncated = true;
            index += 1;
        }
    }

    if row_start < units.len() {
        // endCell
        if cell.len() > limits.max_cell_length {
            let mut end = limits.max_cell_length;
            if end > 0 {
                let before = if end > 0 && end - 1 < cell.len() {
                    cell[end - 1]
                } else {
                    0
                };
                let after = if end < cell.len() { cell[end] } else { 0 };
                if (0xD800..=0xDBFF).contains(&before) && (0xDC00..=0xDFFF).contains(&after) {
                    end -= 1;
                }
            }
            cell.truncate(end);
            truncated = true;
        }
        if row.len() < limits.max_columns {
            row.push(String::from_utf16_lossy(&cell));
        } else {
            truncated = true;
        }
        rows.push(row);
    }

    DelimitedPreview {
        rows,
        truncated: truncated || quoted,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn delimited_file_preview_delimiter() {
        // 1
        assert_eq!(file_preview_delimiter("a.csv", None), Some(','));
        assert_eq!(file_preview_delimiter("a.TSV", None), Some('\t'));
        assert_eq!(file_preview_delimiter("a.txt", None), None);
        // 2
        assert_eq!(file_preview_delimiter("a.csv", Some("text/csv")), Some(','));
        assert_eq!(
            file_preview_delimiter("a.txt", Some("text/tab-separated-values; x")),
            Some('\t')
        );
        // 3
        assert_eq!(
            file_preview_delimiter("a.csv", Some("application/json")),
            None
        );
        assert_eq!(
            file_preview_delimiter("a.csv", Some("text/plain")),
            Some(',')
        );
        assert_eq!(file_preview_delimiter("a.csv", Some("")), Some(','));
        assert_eq!(
            file_preview_delimiter("a.csv", Some("application/octet-stream")),
            Some(',')
        );
    }

    #[test]
    fn delimited_csv_preview_delimiter() {
        // 4
        assert_eq!(csv_preview_delimiter("a;b;c\n1;2;3"), ';');
        assert_eq!(csv_preview_delimiter("a;b;c"), ';');
        assert_eq!(csv_preview_delimiter("\u{feff}a;b\n1;2"), ';');
        // 5
        assert_eq!(csv_preview_delimiter("a,b;c\n1,2;3"), ',');
        assert_eq!(csv_preview_delimiter("a;b\n1;2;3"), ',');
        assert_eq!(csv_preview_delimiter("a,b\n1;2"), ',');
        assert_eq!(csv_preview_delimiter("\"x;y\",b\n1,2"), ',');
        assert_eq!(csv_preview_delimiter("a;b,c\n1;2,3"), ',');
        // regression from review: a;b \n "x" must be comma (opening quote falls through to set second)
        assert_eq!(csv_preview_delimiter("a;b\n\"x\""), ',');
        // escaped and closing quotes also must set second
        assert_eq!(csv_preview_delimiter("a;b\n\"x\"\"y\""), ',');
        assert_eq!(csv_preview_delimiter("a;b\nx\"y"), ',');
    }

    fn d() -> DelimitedPreviewLimits {
        DelimitedPreviewLimits::default()
    }

    #[test]
    fn delimited_parse() {
        // 6
        let r = parse_delimited_preview("a,b,c\n1,2,3\r\n4,5,6", ',', &d());
        assert_eq!(
            r.rows,
            vec![
                vec!["a", "b", "c"],
                vec!["1", "2", "3"],
                vec!["4", "5", "6"]
            ]
        );
        assert!(!r.truncated);

        // 7
        let text = "\u{feff}name,\"quoted, comma\",\"he said \"\"hi\"\"\"\nx,y,z\n";
        let r = parse_delimited_preview(text, ',', &d());
        assert_eq!(
            r.rows,
            vec![
                vec!["name", "quoted, comma", "he said \"hi\""],
                vec!["x", "y", "z"]
            ]
        );
        assert!(!r.truncated);

        // 8
        let r = parse_delimited_preview("a;b\n1;2", ',', &d());
        assert_eq!(r.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        assert!(!r.truncated);

        // 9
        let limits_no_detect = DelimitedPreviewLimits {
            detect_csv: false,
            ..d()
        };
        let r = parse_delimited_preview("a;b\n1;2", ',', &limits_no_detect);
        assert_eq!(r.rows, vec![vec!["a;b"], vec!["1;2"]]);
        assert!(!r.truncated);

        // 10
        let r = parse_delimited_preview("a\tb\n1\t2\n", '\t', &d());
        assert_eq!(r.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        assert!(!r.truncated);

        // 11
        let limits_small = DelimitedPreviewLimits {
            max_rows: 2,
            max_columns: 2,
            max_cell_length: 3,
            detect_csv: true,
        };
        let r = parse_delimited_preview("abcdef,gh,ij\n1,2\n3,4\n5,6", ',', &limits_small);
        assert_eq!(r.rows, vec![vec!["abc", "gh"], vec!["1", "2"]]);
        assert!(r.truncated);

        // 12
        let r = parse_delimited_preview("ab,\"unterminated", ',', &d());
        assert_eq!(r.rows, vec![vec!["ab", "unterminated"]]);
        assert!(r.truncated);

        // 13
        let r = parse_delimited_preview("x\"y\",z", ',', &d());
        assert_eq!(r.rows, vec![vec!["x\"y\"", "z"]]);
        assert!(!r.truncated);

        // 14
        let r = parse_delimited_preview("", ',', &d());
        assert_eq!(r.rows, Vec::<Vec<String>>::new());
        assert!(!r.truncated);

        // 15
        let r = parse_delimited_preview("a,b\n\n", ',', &d());
        assert_eq!(r.rows, vec![vec!["a", "b"], vec![""]]);
        assert!(!r.truncated);

        // 16
        let limits_5_5_2 = DelimitedPreviewLimits {
            max_rows: 5,
            max_columns: 5,
            max_cell_length: 2,
            detect_csv: true,
        };
        let r = parse_delimited_preview("\"a\"\"\"\"b\",c", ',', &limits_5_5_2);
        assert_eq!(r.rows, vec![vec!["a\"", "c"]]);
        assert!(r.truncated);

        // 17 - emoji is two units and not split
        let r = parse_delimited_preview("ab😀cd,e", ',', &limits_5_5_2);
        // max_cell_length 2 with special surrogate handling? Let's check:
        // cell "ab😀cd" as utf16 units: a(1), b(1), D83D(1), DE00(1), c(1), d(1) = 6 units, trimmed to 2? wait limit 3 per issue 17 uses {5,5,3}
        // Actually issue 17 uses {5,5,3,true}: max_cell 3. Let's redo with correct limit.
        let _ = r;
        let limits_5_5_3 = DelimitedPreviewLimits {
            max_rows: 5,
            max_columns: 5,
            max_cell_length: 3,
            detect_csv: true,
        };
        let r = parse_delimited_preview("ab😀cd,e", ',', &limits_5_5_3);
        assert_eq!(r.rows, vec![vec!["ab", "e"]]);
        assert!(r.truncated);

        // 18
        let limits_1 = DelimitedPreviewLimits {
            max_rows: 1,
            max_columns: 5,
            max_cell_length: 5,
            detect_csv: true,
        };
        let r = parse_delimited_preview("a,b\n1,2", ',', &limits_1);
        assert_eq!(r.rows, vec![vec!["a", "b"]]);
        assert!(r.truncated);

        // 19
        let r = parse_delimited_preview("a,b\n", ',', &limits_1);
        assert_eq!(r.rows, vec![vec!["a", "b"]]);
        assert!(!r.truncated);
    }
}
