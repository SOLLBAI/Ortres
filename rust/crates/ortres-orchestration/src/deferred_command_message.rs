//! Port of `apps/server/src/orchestration-v2/deferredCommandMessage.ts`.

/// SQLite's trim needs the characters JavaScript's String.prototype.trim removes spelled out.
pub const JAVASCRIPT_TRIM_WHITESPACE: &str = " \t\n\r\u{b}\u{c}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

/// TS `text` (module-private): `json_extract(payload_json, '$.text')`.
#[allow(non_upper_case_globals, dead_code)]
const text: &str = "json_extract(payload_json, '$.text')";

/// TS `whitespace` (module-private): `'${JAVASCRIPT_TRIM_WHITESPACE}'`.
#[allow(non_upper_case_globals, dead_code)]
const whitespace: &str = "' \t\n\r\u{b}\u{c}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}'";

/// A user message that may be a slash command, whose turns defer context to the next one. The
/// partial index on it is only used when the read spells this text the same way.
/// `DEFERRED_COMMAND_MESSAGE_CONDITION`.
pub const DEFERRED_COMMAND_MESSAGE_CONDITION: &str = "role = 'user' AND trim(json_extract(payload_json, '$.text'), ' \t\n\r\u{b}\u{c}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}') GLOB '/*'";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_trim_whitespace_spells_out_the_trim_characters() {
        let code_points: Vec<u32> = JAVASCRIPT_TRIM_WHITESPACE
            .chars()
            .map(|ch| ch as u32)
            .collect();
        assert_eq!(
            code_points,
            vec![
                0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003,
                0x2004, 0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f,
                0x205f, 0x3000, 0xfeff,
            ]
        );
    }

    #[test]
    fn deferred_command_condition_matches_the_composed_sql_text() {
        assert_eq!(whitespace, format!("'{JAVASCRIPT_TRIM_WHITESPACE}'"));
        assert_eq!(
            DEFERRED_COMMAND_MESSAGE_CONDITION,
            format!("role = 'user' AND trim({text}, {whitespace}) GLOB '/*'")
        );
    }
}
