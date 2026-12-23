//! Command output folding: a bounded terminal fold, ported from
//! `packages/shared/src/terminalOutput.ts` (and `applyCommandOutputFrame` from
//! `packages/client-runtime/src/state/commandOutput.ts`).

/// Default command tail, in UTF-16 code units.
pub const TERMINAL_OUTPUT_TAIL_CHARS: usize = 64 * 1024;

const LIVE_LINES: usize = 64;
const MAX_PENDING_ESCAPE: usize = 64;
const MAX_LINE_RUNS: usize = 2_048;
const ESC: char = '\u{1b}';

// Generated from issue #1183's script with `get-east-asian-width` 1.6.0:
// 336 zero-width ranges ([Mark] + [Default_Ignorable_Code_Point]) and 123 wide ranges.
const ZERO_WIDTH: &[(u32, u32)] = &[
    (0xAD, 0xAD),
    (0x300, 0x36F),
    (0x483, 0x489),
    (0x591, 0x5BD),
    (0x5BF, 0x5BF),
    (0x5C1, 0x5C2),
    (0x5C4, 0x5C5),
    (0x5C7, 0x5C7),
    (0x610, 0x61A),
    (0x61C, 0x61C),
    (0x64B, 0x65F),
    (0x670, 0x670),
    (0x6D6, 0x6DC),
    (0x6DF, 0x6E4),
    (0x6E7, 0x6E8),
    (0x6EA, 0x6ED),
    (0x711, 0x711),
    (0x730, 0x74A),
    (0x7A6, 0x7B0),
    (0x7EB, 0x7F3),
    (0x7FD, 0x7FD),
    (0x816, 0x819),
    (0x81B, 0x823),
    (0x825, 0x827),
    (0x829, 0x82D),
    (0x859, 0x85B),
    (0x897, 0x89F),
    (0x8CA, 0x8E1),
    (0x8E3, 0x903),
    (0x93A, 0x93C),
    (0x93E, 0x94F),
    (0x951, 0x957),
    (0x962, 0x963),
    (0x981, 0x983),
    (0x9BC, 0x9BC),
    (0x9BE, 0x9C4),
    (0x9C7, 0x9C8),
    (0x9CB, 0x9CD),
    (0x9D7, 0x9D7),
    (0x9E2, 0x9E3),
    (0x9FE, 0x9FE),
    (0xA01, 0xA03),
    (0xA3C, 0xA3C),
    (0xA3E, 0xA42),
    (0xA47, 0xA48),
    (0xA4B, 0xA4D),
    (0xA51, 0xA51),
    (0xA70, 0xA71),
    (0xA75, 0xA75),
    (0xA81, 0xA83),
    (0xABC, 0xABC),
    (0xABE, 0xAC5),
    (0xAC7, 0xAC9),
    (0xACB, 0xACD),
    (0xAE2, 0xAE3),
    (0xAFA, 0xAFF),
    (0xB01, 0xB03),
    (0xB3C, 0xB3C),
    (0xB3E, 0xB44),
    (0xB47, 0xB48),
    (0xB4B, 0xB4D),
    (0xB55, 0xB57),
    (0xB62, 0xB63),
    (0xB82, 0xB82),
    (0xBBE, 0xBC2),
    (0xBC6, 0xBC8),
    (0xBCA, 0xBCD),
    (0xBD7, 0xBD7),
    (0xC00, 0xC04),
    (0xC3C, 0xC3C),
    (0xC3E, 0xC44),
    (0xC46, 0xC48),
    (0xC4A, 0xC4D),
    (0xC55, 0xC56),
    (0xC62, 0xC63),
    (0xC81, 0xC83),
    (0xCBC, 0xCBC),
    (0xCBE, 0xCC4),
    (0xCC6, 0xCC8),
    (0xCCA, 0xCCD),
    (0xCD5, 0xCD6),
    (0xCE2, 0xCE3),
    (0xCF3, 0xCF3),
    (0xD00, 0xD03),
    (0xD3B, 0xD3C),
    (0xD3E, 0xD44),
    (0xD46, 0xD48),
    (0xD4A, 0xD4D),
    (0xD57, 0xD57),
    (0xD62, 0xD63),
    (0xD81, 0xD83),
    (0xDCA, 0xDCA),
    (0xDCF, 0xDD4),
    (0xDD6, 0xDD6),
    (0xDD8, 0xDDF),
    (0xDF2, 0xDF3),
    (0xE31, 0xE31),
    (0xE34, 0xE3A),
    (0xE47, 0xE4E),
    (0xEB1, 0xEB1),
    (0xEB4, 0xEBC),
    (0xEC8, 0xECE),
    (0xF18, 0xF19),
    (0xF35, 0xF35),
    (0xF37, 0xF37),
    (0xF39, 0xF39),
    (0xF3E, 0xF3F),
    (0xF71, 0xF84),
    (0xF86, 0xF87),
    (0xF8D, 0xF97),
    (0xF99, 0xFBC),
    (0xFC6, 0xFC6),
    (0x102B, 0x103E),
    (0x1056, 0x1059),
    (0x105E, 0x1060),
    (0x1062, 0x1064),
    (0x1067, 0x106D),
    (0x1071, 0x1074),
    (0x1082, 0x108D),
    (0x108F, 0x108F),
    (0x109A, 0x109D),
    (0x115F, 0x1160),
    (0x135D, 0x135F),
    (0x1712, 0x1715),
    (0x1732, 0x1734),
    (0x1752, 0x1753),
    (0x1772, 0x1773),
    (0x17B4, 0x17D3),
    (0x17DD, 0x17DD),
    (0x180B, 0x180F),
    (0x1885, 0x1886),
    (0x18A9, 0x18A9),
    (0x1920, 0x192B),
    (0x1930, 0x193B),
    (0x1A17, 0x1A1B),
    (0x1A55, 0x1A5E),
    (0x1A60, 0x1A7C),
    (0x1A7F, 0x1A7F),
    (0x1AB0, 0x1ADD),
    (0x1AE0, 0x1AEB),
    (0x1B00, 0x1B04),
    (0x1B34, 0x1B44),
    (0x1B6B, 0x1B73),
    (0x1B80, 0x1B82),
    (0x1BA1, 0x1BAD),
    (0x1BE6, 0x1BF3),
    (0x1C24, 0x1C37),
    (0x1CD0, 0x1CD2),
    (0x1CD4, 0x1CE8),
    (0x1CED, 0x1CED),
    (0x1CF4, 0x1CF4),
    (0x1CF7, 0x1CF9),
    (0x1DC0, 0x1DFF),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x206F),
    (0x20D0, 0x20F0),
    (0x2CEF, 0x2CF1),
    (0x2D7F, 0x2D7F),
    (0x2DE0, 0x2DFF),
    (0x302A, 0x302F),
    (0x3099, 0x309A),
    (0x3164, 0x3164),
    (0xA66F, 0xA672),
    (0xA674, 0xA67D),
    (0xA69E, 0xA69F),
    (0xA6F0, 0xA6F1),
    (0xA802, 0xA802),
    (0xA806, 0xA806),
    (0xA80B, 0xA80B),
    (0xA823, 0xA827),
    (0xA82C, 0xA82C),
    (0xA880, 0xA881),
    (0xA8B4, 0xA8C5),
    (0xA8E0, 0xA8F1),
    (0xA8FF, 0xA8FF),
    (0xA926, 0xA92D),
    (0xA947, 0xA953),
    (0xA980, 0xA983),
    (0xA9B3, 0xA9C0),
    (0xA9E5, 0xA9E5),
    (0xAA29, 0xAA36),
    (0xAA43, 0xAA43),
    (0xAA4C, 0xAA4D),
    (0xAA7B, 0xAA7D),
    (0xAAB0, 0xAAB0),
    (0xAAB2, 0xAAB4),
    (0xAAB7, 0xAAB8),
    (0xAABE, 0xAABF),
    (0xAAC1, 0xAAC1),
    (0xAAEB, 0xAAEF),
    (0xAAF5, 0xAAF6),
    (0xABE3, 0xABEA),
    (0xABEC, 0xABED),
    (0xFB1E, 0xFB1E),
    (0xFE00, 0xFE0F),
    (0xFE20, 0xFE2F),
    (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0),
    (0xFFF0, 0xFFF8),
    (0x101FD, 0x101FD),
    (0x102E0, 0x102E0),
    (0x10376, 0x1037A),
    (0x10A01, 0x10A03),
    (0x10A05, 0x10A06),
    (0x10A0C, 0x10A0F),
    (0x10A38, 0x10A3A),
    (0x10A3F, 0x10A3F),
    (0x10AE5, 0x10AE6),
    (0x10D24, 0x10D27),
    (0x10D69, 0x10D6D),
    (0x10EAB, 0x10EAC),
    (0x10EFA, 0x10EFF),
    (0x10F46, 0x10F50),
    (0x10F82, 0x10F85),
    (0x11000, 0x11002),
    (0x11038, 0x11046),
    (0x11070, 0x11070),
    (0x11073, 0x11074),
    (0x1107F, 0x11082),
    (0x110B0, 0x110BA),
    (0x110C2, 0x110C2),
    (0x11100, 0x11102),
    (0x11127, 0x11134),
    (0x11145, 0x11146),
    (0x11173, 0x11173),
    (0x11180, 0x11182),
    (0x111B3, 0x111C0),
    (0x111C9, 0x111CC),
    (0x111CE, 0x111CF),
    (0x1122C, 0x11237),
    (0x1123E, 0x1123E),
    (0x11241, 0x11241),
    (0x112DF, 0x112EA),
    (0x11300, 0x11303),
    (0x1133B, 0x1133C),
    (0x1133E, 0x11344),
    (0x11347, 0x11348),
    (0x1134B, 0x1134D),
    (0x11357, 0x11357),
    (0x11362, 0x11363),
    (0x11366, 0x1136C),
    (0x11370, 0x11374),
    (0x113B8, 0x113C0),
    (0x113C2, 0x113C2),
    (0x113C5, 0x113C5),
    (0x113C7, 0x113CA),
    (0x113CC, 0x113D0),
    (0x113D2, 0x113D2),
    (0x113E1, 0x113E2),
    (0x11435, 0x11446),
    (0x1145E, 0x1145E),
    (0x114B0, 0x114C3),
    (0x115AF, 0x115B5),
    (0x115B8, 0x115C0),
    (0x115DC, 0x115DD),
    (0x11630, 0x11640),
    (0x116AB, 0x116B7),
    (0x1171D, 0x1172B),
    (0x1182C, 0x1183A),
    (0x11930, 0x11935),
    (0x11937, 0x11938),
    (0x1193B, 0x1193E),
    (0x11940, 0x11940),
    (0x11942, 0x11943),
    (0x119D1, 0x119D7),
    (0x119DA, 0x119E0),
    (0x119E4, 0x119E4),
    (0x11A01, 0x11A0A),
    (0x11A33, 0x11A39),
    (0x11A3B, 0x11A3E),
    (0x11A47, 0x11A47),
    (0x11A51, 0x11A5B),
    (0x11A8A, 0x11A99),
    (0x11B60, 0x11B67),
    (0x11C2F, 0x11C36),
    (0x11C38, 0x11C3F),
    (0x11C92, 0x11CA7),
    (0x11CA9, 0x11CB6),
    (0x11D31, 0x11D36),
    (0x11D3A, 0x11D3A),
    (0x11D3C, 0x11D3D),
    (0x11D3F, 0x11D45),
    (0x11D47, 0x11D47),
    (0x11D8A, 0x11D8E),
    (0x11D90, 0x11D91),
    (0x11D93, 0x11D97),
    (0x11EF3, 0x11EF6),
    (0x11F00, 0x11F01),
    (0x11F03, 0x11F03),
    (0x11F34, 0x11F3A),
    (0x11F3E, 0x11F42),
    (0x11F5A, 0x11F5A),
    (0x13440, 0x13440),
    (0x13447, 0x13455),
    (0x1611E, 0x1612F),
    (0x16AF0, 0x16AF4),
    (0x16B30, 0x16B36),
    (0x16F4F, 0x16F4F),
    (0x16F51, 0x16F87),
    (0x16F8F, 0x16F92),
    (0x16FE4, 0x16FE4),
    (0x16FF0, 0x16FF1),
    (0x1BC9D, 0x1BC9E),
    (0x1BCA0, 0x1BCA3),
    (0x1CF00, 0x1CF2D),
    (0x1CF30, 0x1CF46),
    (0x1D165, 0x1D169),
    (0x1D16D, 0x1D182),
    (0x1D185, 0x1D18B),
    (0x1D1AA, 0x1D1AD),
    (0x1D242, 0x1D244),
    (0x1DA00, 0x1DA36),
    (0x1DA3B, 0x1DA6C),
    (0x1DA75, 0x1DA75),
    (0x1DA84, 0x1DA84),
    (0x1DA9B, 0x1DA9F),
    (0x1DAA1, 0x1DAAF),
    (0x1E000, 0x1E006),
    (0x1E008, 0x1E018),
    (0x1E01B, 0x1E021),
    (0x1E023, 0x1E024),
    (0x1E026, 0x1E02A),
    (0x1E08F, 0x1E08F),
    (0x1E130, 0x1E136),
    (0x1E2AE, 0x1E2AE),
    (0x1E2EC, 0x1E2EF),
    (0x1E4EC, 0x1E4EF),
    (0x1E5EE, 0x1E5EF),
    (0x1E6E3, 0x1E6E3),
    (0x1E6E6, 0x1E6E6),
    (0x1E6EE, 0x1E6EF),
    (0x1E6F5, 0x1E6F5),
    (0x1E8D0, 0x1E8D6),
    (0x1E944, 0x1E94A),
    (0xE0000, 0xE0FFF),
];

const WIDE: &[(u32, u32)] = &[
    (0x1100, 0x115F),
    (0x231A, 0x231B),
    (0x2329, 0x232A),
    (0x23E9, 0x23EC),
    (0x23F0, 0x23F0),
    (0x23F3, 0x23F3),
    (0x25FD, 0x25FE),
    (0x2614, 0x2615),
    (0x2630, 0x2637),
    (0x2648, 0x2653),
    (0x267F, 0x267F),
    (0x268A, 0x268F),
    (0x2693, 0x2693),
    (0x26A1, 0x26A1),
    (0x26AA, 0x26AB),
    (0x26BD, 0x26BE),
    (0x26C4, 0x26C5),
    (0x26CE, 0x26CE),
    (0x26D4, 0x26D4),
    (0x26EA, 0x26EA),
    (0x26F2, 0x26F3),
    (0x26F5, 0x26F5),
    (0x26FA, 0x26FA),
    (0x26FD, 0x26FD),
    (0x2705, 0x2705),
    (0x270A, 0x270B),
    (0x2728, 0x2728),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2795, 0x2797),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x2E80, 0x2E99),
    (0x2E9B, 0x2EF3),
    (0x2F00, 0x2FD5),
    (0x2FF0, 0x303E),
    (0x3041, 0x3096),
    (0x3099, 0x30FF),
    (0x3105, 0x312F),
    (0x3131, 0x318E),
    (0x3190, 0x31E5),
    (0x31EF, 0x321E),
    (0x3220, 0x3247),
    (0x3250, 0xA48C),
    (0xA490, 0xA4C6),
    (0xA960, 0xA97C),
    (0xAC00, 0xD7A3),
    (0xF900, 0xFAFF),
    (0xFE10, 0xFE19),
    (0xFE30, 0xFE52),
    (0xFE54, 0xFE66),
    (0xFE68, 0xFE6B),
    (0xFF01, 0xFF60),
    (0xFFE0, 0xFFE6),
    (0x16FE0, 0x16FE4),
    (0x16FF0, 0x16FF6),
    (0x17000, 0x18CD5),
    (0x18CFF, 0x18D1E),
    (0x18D80, 0x18DF2),
    (0x1AFF0, 0x1AFF3),
    (0x1AFF5, 0x1AFFB),
    (0x1AFFD, 0x1AFFE),
    (0x1B000, 0x1B122),
    (0x1B132, 0x1B132),
    (0x1B150, 0x1B152),
    (0x1B155, 0x1B155),
    (0x1B164, 0x1B167),
    (0x1B170, 0x1B2FB),
    (0x1D300, 0x1D356),
    (0x1D360, 0x1D376),
    (0x1F004, 0x1F004),
    (0x1F0CF, 0x1F0CF),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F200, 0x1F202),
    (0x1F210, 0x1F23B),
    (0x1F240, 0x1F248),
    (0x1F250, 0x1F251),
    (0x1F260, 0x1F265),
    (0x1F300, 0x1F320),
    (0x1F32D, 0x1F335),
    (0x1F337, 0x1F37C),
    (0x1F37E, 0x1F393),
    (0x1F3A0, 0x1F3CA),
    (0x1F3CF, 0x1F3D3),
    (0x1F3E0, 0x1F3F0),
    (0x1F3F4, 0x1F3F4),
    (0x1F3F8, 0x1F43E),
    (0x1F440, 0x1F440),
    (0x1F442, 0x1F4FC),
    (0x1F4FF, 0x1F53D),
    (0x1F54B, 0x1F54E),
    (0x1F550, 0x1F567),
    (0x1F57A, 0x1F57A),
    (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A4),
    (0x1F5FB, 0x1F64F),
    (0x1F680, 0x1F6C5),
    (0x1F6CC, 0x1F6CC),
    (0x1F6D0, 0x1F6D2),
    (0x1F6D5, 0x1F6D8),
    (0x1F6DC, 0x1F6DF),
    (0x1F6EB, 0x1F6EC),
    (0x1F6F4, 0x1F6FC),
    (0x1F7E0, 0x1F7EB),
    (0x1F7F0, 0x1F7F0),
    (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1F9FF),
    (0x1FA70, 0x1FA7C),
    (0x1FA80, 0x1FA8A),
    (0x1FA8E, 0x1FAC6),
    (0x1FAC8, 0x1FAC8),
    (0x1FACD, 0x1FADC),
    (0x1FADF, 0x1FAEA),
    (0x1FAEF, 0x1FAF8),
    (0x20000, 0x2FFFD),
    (0x30000, 0x3FFFD),
];

fn in_ranges(ranges: &[(u32, u32)], cp: u32) -> bool {
    ranges
        .binary_search_by(|&(low, high)| {
            if cp < low {
                std::cmp::Ordering::Greater
            } else if cp > high {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn character_width(ch: char) -> usize {
    let cp = ch as u32;
    if in_ranges(ZERO_WIDTH, cp) {
        0
    } else if in_ranges(WIDE, cp) {
        2
    } else {
        1
    }
}

fn text_width(text: &str) -> usize {
    if text.is_ascii() {
        return text.len();
    }
    text.chars().map(character_width).sum()
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The byte index of the character boundary at or after `index` UTF-16 units.
/// An index that falls inside a character moves to the next character, as the Tail rules say.
fn utf16_to_byte(text: &str, index: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        #[cfg(test)]
        tests::WALKED.with(|walked| walked.set(walked.get() + 1));
        if index == units {
            return byte;
        }
        let next = units + ch.len_utf16();
        if index < next {
            return byte + ch.len_utf8();
        }
        units = next;
    }
    text.len()
}

fn sgr(pen: &str) -> String {
    if pen.is_empty() {
        format!("{ESC}[0m")
    } else {
        format!("{ESC}[0;{pen}m")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub pen: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedCursor {
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalScreen {
    pub settled: (String, String),
    pub lines: Vec<Vec<Run>>,
    pub row: usize,
    pub col: usize,
    pub pen: String,
    pub saved: Option<SavedCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOutputState {
    pub text: String,
    pub truncated: bool,
    pub pending: String,
    pub screen: TerminalScreen,
}

pub fn empty_terminal_output() -> TerminalOutputState {
    TerminalOutputState {
        text: String::new(),
        truncated: false,
        pending: String::new(),
        screen: TerminalScreen {
            settled: (String::new(), String::new()),
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            pen: String::new(),
            saved: None,
        },
    }
}

#[derive(Debug, Clone, Default)]
struct Line {
    runs: Vec<Run>,
    width: usize,
    len: usize,
}

impl Line {
    fn from_runs(runs: Vec<Run>) -> Line {
        let width = runs.iter().map(|run| text_width(&run.text)).sum();
        let len = runs.iter().map(|run| utf16_len(&run.text)).sum();
        Line { runs, width, len }
    }
}

fn push_run(runs: &mut Vec<Run>, pen: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.pen == pen
    {
        last.text.push_str(text);
        return;
    }
    runs.push(Run {
        pen: pen.to_string(),
        text: text.to_string(),
    });
}

fn serialize_line(line: &Line) -> String {
    let mut out = String::new();
    let mut current = String::new();
    for run in &line.runs {
        if run.pen != current {
            out.push_str(&sgr(&run.pen));
            current = run.pen.clone();
        }
        out.push_str(&run.text);
    }
    if !current.is_empty() {
        out.push_str(&sgr(""));
    }
    out
}

fn slice_line(line: &Line, start: usize, end: usize) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut col = 0usize;
    let mut base = 0usize;
    let mut base_end = 0usize;
    for run in &line.runs {
        if run.text.is_ascii() {
            let run_end = col + run.text.len();
            if run_end > start && col < end {
                let from = start.saturating_sub(col);
                let to = (end.saturating_sub(col)).min(run.text.len());
                if from <= to {
                    push_run(&mut out, &run.pen, &run.text[from..to]);
                }
            }
            base = run_end.saturating_sub(1);
            base_end = run_end;
            col = run_end;
            continue;
        }
        let mut text = String::new();
        for ch in run.text.chars() {
            let width = character_width(ch);
            if width > 0 {
                base = col;
                base_end = col + width;
            }
            if width == 0 {
                if base >= start && base < end && base_end <= end {
                    text.push(ch);
                }
            } else if col < end && col + width > start {
                // Overwriting either half of a wide glyph clears that glyph's other cell.
                if col >= start && col + width <= end {
                    text.push(ch);
                } else {
                    let cells = end.min(col + width).saturating_sub(start.max(col));
                    for _ in 0..cells {
                        text.push(' ');
                    }
                }
            }
            col += width;
        }
        push_run(&mut out, &run.pen, &text);
    }
    out
}

/// Mutates only lines owned by this feed; returns the removed width.
fn trim_line_start(line: &mut Line, count: usize) -> usize {
    let width_before = line.width;
    let len_before = line.len;
    let mut removed_width = 0usize;
    let mut removed_units = 0usize;
    let mut dropped = 0usize;
    let mut remaining = count;
    while dropped < line.runs.len() {
        let text = line.runs[dropped].text.clone();
        let run_len = utf16_len(&text);
        let mut cut = remaining.min(run_len);
        // A retained tail must start at a complete character, with no detached marks.
        while cut < run_len {
            let byte = utf16_to_byte(&text, cut);
            let units_at_byte = utf16_len(&text[..byte]);
            if units_at_byte > cut {
                cut = units_at_byte;
                continue;
            }
            let Some(ch) = text[byte..].chars().next() else {
                break;
            };
            if character_width(ch) != 0 {
                break;
            }
            cut += ch.len_utf16();
        }
        removed_width += text_width(&text[..utf16_to_byte(&text, cut)]);
        removed_units += cut;
        remaining = remaining.saturating_sub(cut);
        if cut < run_len {
            line.runs[dropped].text = text[utf16_to_byte(&text, cut)..].to_string();
            break;
        }
        dropped += 1;
    }
    if dropped > 0 {
        line.runs.drain(0..dropped);
    }
    line.len = len_before - removed_units;
    line.width = width_before - removed_width;
    removed_width
}

fn write_line(line: &Line, col: usize, text: &str, pen: &str) -> Line {
    let length = line.width;
    if col == length {
        let mut runs = line.runs.clone();
        push_run(&mut runs, pen, text);
        return Line {
            runs,
            width: length + text_width(text),
            len: line.len + utf16_len(text),
        };
    }
    let mut runs: Vec<Run> = Vec::new();
    for run in slice_line(line, 0, col.min(length)) {
        push_run(&mut runs, &run.pen, &run.text);
    }
    if col > length {
        push_run(&mut runs, "", &" ".repeat(col - length));
    }
    push_run(&mut runs, pen, text);
    for run in slice_line(line, col + text_width(text), length) {
        push_run(&mut runs, &run.pen, &run.text);
    }
    Line::from_runs(runs)
}

fn erase_line(line: &Line, col: usize, mode: f64) -> Line {
    let length = line.width;
    if mode == 0.0 {
        return Line::from_runs(slice_line(line, 0, col));
    }
    if mode == 1.0 {
        let mut runs: Vec<Run> = Vec::new();
        push_run(&mut runs, "", &" ".repeat((col + 1).min(length)));
        for run in slice_line(line, col + 1, length) {
            push_run(&mut runs, &run.pen, &run.text);
        }
        return Line::from_runs(runs);
    }
    if mode == 2.0 {
        return Line::default();
    }
    line.clone()
}

#[derive(Debug, Clone, Default)]
struct Attributes {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    inverse: bool,
    fg: String,
    bg: String,
}

fn parse_number_part(part: &str) -> f64 {
    if part.is_empty() {
        0.0
    } else {
        part.parse::<f64>().unwrap_or(f64::NAN)
    }
}

fn parse_pen(pen: &str) -> Attributes {
    let mut attributes = Attributes::default();
    if !pen.is_empty() {
        let params: Vec<f64> = pen.split(';').map(parse_number_part).collect();
        apply_sgr(&mut attributes, &params);
    }
    attributes
}

fn format_pen(attributes: &Attributes) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if attributes.bold {
        parts.push("1");
    }
    if attributes.dim {
        parts.push("2");
    }
    if attributes.italic {
        parts.push("3");
    }
    if attributes.underline {
        parts.push("4");
    }
    if attributes.inverse {
        parts.push("7");
    }
    if attributes.strike {
        parts.push("9");
    }
    if !attributes.fg.is_empty() {
        parts.push(&attributes.fg);
    }
    if !attributes.bg.is_empty() {
        parts.push(&attributes.bg);
    }
    parts.join(";")
}

fn js_to_int32(value: f64) -> i32 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    let truncated = value.trunc();
    let modulo = truncated.rem_euclid(4_294_967_296.0);
    (modulo as u32) as i32
}

fn format_code(value: f64) -> String {
    (value as i64).to_string()
}

/// Reads `5;n` or `2;r;g;b` colors; returns the code and the next parameter index.
fn extended_color(code: i32, params: &[f64], index: usize) -> (Option<String>, usize) {
    let mode = params.get(index + 1).copied();
    if mode == Some(5.0) {
        let value = params.get(index + 2).copied();
        return match value {
            Some(v) if v <= 255.0 => (Some(format!("{code};5;{}", v as i64)), index + 3),
            _ => (None, index + 3),
        };
    }
    if mode == Some(2.0) {
        let red = params.get(index + 2).copied();
        let green = params.get(index + 3).copied();
        let blue = params.get(index + 4).copied();
        let (Some(red), Some(green), Some(blue)) = (red, green, blue) else {
            return (None, index + 5);
        };
        return (
            Some(format!(
                "{code};2;{};{};{}",
                js_to_int32(red) & 255,
                js_to_int32(green) & 255,
                js_to_int32(blue) & 255
            )),
            index + 5,
        );
    }
    (None, index + 2)
}

fn apply_sgr(attributes: &mut Attributes, params: &[f64]) {
    let params: Vec<f64> = if params.is_empty() {
        vec![0.0]
    } else {
        params.to_vec()
    };
    let mut index = 0usize;
    while index < params.len() {
        let code = params[index];
        if code == 0.0 || code.is_nan() {
            *attributes = parse_pen("");
        } else if code == 1.0 {
            attributes.bold = true;
        } else if code == 2.0 {
            attributes.dim = true;
        } else if code == 3.0 {
            attributes.italic = true;
        } else if code == 4.0 {
            attributes.underline = true;
        } else if code == 7.0 {
            attributes.inverse = true;
        } else if code == 9.0 {
            attributes.strike = true;
        } else if code == 22.0 {
            attributes.bold = false;
            attributes.dim = false;
        } else if code == 23.0 {
            attributes.italic = false;
        } else if code == 24.0 {
            attributes.underline = false;
        } else if code == 27.0 {
            attributes.inverse = false;
        } else if code == 29.0 {
            attributes.strike = false;
        } else if (30.0..=37.0).contains(&code) || (90.0..=97.0).contains(&code) {
            attributes.fg = format_code(code);
        } else if (40.0..=47.0).contains(&code) || (100.0..=107.0).contains(&code) {
            attributes.bg = format_code(code);
        } else if code == 39.0 {
            attributes.fg.clear();
        } else if code == 49.0 {
            attributes.bg.clear();
        } else if code == 38.0 || code == 48.0 || code == 58.0 {
            // 58 (underline colour) is consumed but not kept: nothing renders it.
            let (color, next) = extended_color(code as i32, &params, index);
            match (code, color) {
                (38.0, Some(color)) => attributes.fg = color,
                (48.0, Some(color)) => attributes.bg = color,
                _ => {}
            }
            index = next;
            continue;
        }
        index += 1;
    }
}

fn is_string_introducer(ch: char) -> bool {
    matches!(ch, ']' | 'P' | 'X' | '_' | '^')
}

/// Length in UTF-16 units of a complete escape sequence starting at `start` (an ESC),
/// or `None` if it is unfinished.
fn escape_length(chars: &[char], offsets: &[usize], start: usize) -> Option<usize> {
    let esc = offsets[start];
    let next = *chars.get(start + 1)?;
    // A second ESC restarts the sequence.
    if next == ESC {
        return Some(1);
    }
    if next == '[' {
        for (position, ch) in chars.iter().enumerate().skip(start + 2) {
            let code = *ch as u32;
            if (0x40..=0x7e).contains(&code) {
                return Some(offsets[position] - esc + 1);
            }
        }
        return None;
    }
    if is_string_introducer(next) {
        // BEL/ST ends string sequences; also stop at newlines so stray binary introducers
        // cannot hide later output.
        for (position, ch) in chars.iter().enumerate().skip(start + 2) {
            let at = offsets[position] - esc;
            if *ch == '\u{7}' {
                return Some(at + 1);
            }
            if *ch == '\n' {
                return Some(at);
            }
            // Like xterm.js, an ESC that does not start ST ends the string and begins the
            // next sequence.
            if *ch == ESC {
                let after = *chars.get(position + 1)?;
                return Some(if after == '\\' { at + 2 } else { at });
            }
        }
        return None;
    }
    // ECMA-35: any intermediate bytes (0x20-0x2F, e.g. charset designations, DECALN)
    // precede one final byte.
    let mut position = start + 1;
    while position < chars.len() && (0x20..=0x2f).contains(&(chars[position] as u32)) {
        position += 1;
    }
    if position >= chars.len() {
        return None;
    }
    let final_code = chars[position] as u32;
    // After intermediates, a control or ESC is not a final byte; end before it so it is
    // still processed.
    if position > start + 1 && !(0x30..=0x7e).contains(&final_code) {
        return Some(offsets[position] - esc);
    }
    Some(offsets[position] - esc + 1)
}

#[derive(Clone, Copy)]
enum PendingParam {
    Code,
    Mode,
    Count(usize),
}

// Colon color sub-parameters carry an optional color-space id absent from the semicolon form.
fn csi_params(params: &str) -> Vec<f64> {
    let mut numbers: Vec<f64> = Vec::new();
    // After a semicolon-form 38/48/58 the next part is its mode, then that many
    // colour values; tracking them keeps a value from being read as a code.
    let mut pending = PendingParam::Code;
    for part in params.split(';') {
        let mut sub: Vec<f64> = part.split(':').map(parse_number_part).collect();
        let head = sub[0];
        match pending {
            PendingParam::Count(remaining) => {
                numbers.push(head);
                pending = if remaining > 1 {
                    PendingParam::Count(remaining - 1)
                } else {
                    PendingParam::Code
                };
                continue;
            }
            PendingParam::Mode => {
                pending = PendingParam::Code;
                if sub.len() == 1 {
                    numbers.push(head);
                    if head == 5.0 || head == 2.0 {
                        pending = if head == 5.0 {
                            PendingParam::Count(1)
                        } else {
                            PendingParam::Count(3)
                        };
                    }
                    continue;
                }
                // xterm also takes the mode's fields after colons (`38;2:255:0:0`).
                if head == 2.0 && sub.len() >= 5 {
                    sub.remove(1);
                }
                let take = if head == 5.0 {
                    2
                } else if head == 2.0 {
                    4
                } else {
                    1
                };
                numbers.extend_from_slice(&sub[..sub.len().min(take)]);
                continue;
            }
            PendingParam::Code => {}
        }
        if sub.len() == 1 {
            numbers.push(head);
            if head == 38.0 || head == 48.0 || head == 58.0 {
                pending = PendingParam::Mode;
            }
            continue;
        }
        if head != 38.0 && head != 48.0 && head != 58.0 {
            // Other sub-parameters pick a style variant (`4:3` curly underline); keep
            // only the head, except that `4:0` turns underline off.
            numbers.push(if head == 4.0 && sub[1] == 0.0 {
                24.0
            } else {
                head
            });
            continue;
        }
        if sub[1] == 2.0 && sub.len() >= 6 {
            sub.remove(2);
        }
        // The group is one parameter, so fields past its mode's length must not
        // leak out as SGR codes of their own. Indexed colour has no color-space id.
        let take = if sub[1] == 5.0 {
            3
        } else if sub[1] == 2.0 {
            5
        } else {
            2
        };
        numbers.extend_from_slice(&sub[..sub.len().min(take)]);
    }
    numbers
}

fn js_or_one(value: Option<f64>) -> f64 {
    match value {
        Some(number) if number != 0.0 && !number.is_nan() => number,
        _ => 1.0,
    }
}

struct Terminal {
    settled_head: String,
    settled_tail: String,
    settled_head_units: usize,
    settled_tail_units: usize,
    lines: Vec<Line>,
    row: usize,
    col: usize,
    pen: String,
    saved: Option<SavedCursor>,
    /// Output was discarded on purpose (scrollback cleared or window over budget).
    dropped: bool,
    max_chars: usize,
    /// Lines created during this feed, which it may extend in place.
    owned: Vec<bool>,
}

impl Terminal {
    fn new(screen: &TerminalScreen, max_chars: usize) -> Terminal {
        let mut lines: Vec<Line> = screen
            .lines
            .iter()
            .map(|runs| Line::from_runs(runs.clone()))
            .collect();
        if lines.is_empty() {
            lines.push(Line::default());
        }
        let owned = vec![false; lines.len()];
        let settled_head = screen.settled.0.clone();
        let settled_tail = screen.settled.1.clone();
        let settled_head_units = utf16_len(&settled_head);
        let settled_tail_units = utf16_len(&settled_tail);
        Terminal {
            settled_head,
            settled_tail,
            settled_head_units,
            settled_tail_units,
            lines,
            row: screen.row,
            col: screen.col,
            pen: screen.pen.clone(),
            saved: screen.saved,
            dropped: false,
            max_chars,
            owned,
        }
    }

    fn write(&mut self, text: &str) {
        let row = self.row;
        let mut line = std::mem::take(&mut self.lines[row]);
        let length = line.width;
        let width = text_width(text);
        if self.col == length && self.owned[row] {
            let units = line.len;
            push_run(&mut line.runs, &self.pen, text);
            line.width = length + width;
            line.len = units + utf16_len(text);
        } else {
            line = write_line(&line, self.col, text, &self.pen);
            self.owned[row] = true;
        }
        self.col += width;
        if line.runs.len() > MAX_LINE_RUNS {
            // Flatten old runs so later trimming stays cheap.
            let keep = line.runs.len() - MAX_LINE_RUNS / 8;
            let plain: String = line.runs[..keep]
                .iter()
                .map(|run| run.text.as_str())
                .collect();
            let mut runs: Vec<Run> = Vec::with_capacity(line.runs.len() - keep + 1);
            runs.push(Run {
                pen: String::new(),
                text: plain,
            });
            runs.extend(line.runs[keep..].iter().cloned());
            line = Line {
                runs,
                width: line.width,
                len: line.len,
            };
            self.owned[row] = true;
        }
        // The output budget is UTF-16 units; cursor positions are terminal columns.
        let current = line.len;
        if current > self.max_chars {
            let removed = trim_line_start(&mut line, current - self.max_chars);
            self.dropped = true;
            self.col = self.col.saturating_sub(removed);
            if let Some(saved) = &mut self.saved
                && saved.row == row
            {
                saved.col = saved.col.saturating_sub(removed);
            }
        }
        self.lines[row] = line;
    }

    fn newline(&mut self) {
        self.row += 1;
        self.col = 0;
        if self.row == self.lines.len() {
            self.lines.push(Line::default());
            self.owned.push(false);
        }
        while self.lines.len() > LIVE_LINES {
            self.scroll_out();
        }
    }

    fn scroll_out(&mut self) -> usize {
        let line = self.lines.remove(0);
        self.owned.remove(0);
        self.settle(&line);
        self.row = self.row.saturating_sub(1);
        if let Some(saved) = &mut self.saved {
            saved.row = saved.row.saturating_sub(1);
        }
        line.len
    }

    fn settle(&mut self, line: &Line) {
        let serialized = serialize_line(line);
        self.settled_tail_units += utf16_len(&serialized) + 1;
        self.settled_tail.push_str(&serialized);
        self.settled_tail.push('\n');
        if self.settled_head_units + self.settled_tail_units > 2 * self.max_chars {
            let total = self.settled_head_units + self.settled_tail_units;
            let start = total - self.max_chars;
            // The common case: the cut lands in the tail and drops the head entirely.
            if start >= self.settled_head_units {
                let from = start - self.settled_head_units;
                let from_byte = utf16_to_byte(&self.settled_tail, from);
                if let Some(relative) = self.settled_tail[from_byte..].find('\n') {
                    let newline_byte = from_byte + relative;
                    let newline = utf16_len(&self.settled_tail[..newline_byte]);
                    if (self.settled_head_units + newline - start) * 4 < self.max_chars {
                        self.settled_tail = self.settled_tail[newline_byte + 1..].to_string();
                        self.settled_tail_units = utf16_len(&self.settled_tail);
                        self.settled_head.clear();
                        self.settled_head_units = 0;
                        self.dropped = true;
                        return;
                    }
                }
            }
            let parts = vec![self.settled_head.clone(), self.settled_tail.clone()];
            let (parts, _) = terminal_output_tail_parts(&parts, self.max_chars);
            self.settled_head = parts.first().cloned().unwrap_or_default();
            self.settled_tail = parts.get(1).cloned().unwrap_or_default();
            self.settled_head_units = utf16_len(&self.settled_head);
            self.settled_tail_units = utf16_len(&self.settled_tail);
            self.dropped = true;
        }
    }

    fn move_to(&mut self, row: i64, col: i64) {
        let last_row = self.lines.len().saturating_sub(1) as i64;
        self.row = row.max(0).min(last_row) as usize;
        // A huge column (ESC[999999999C) would otherwise pad a line past any string limit.
        self.col = col.max(0).min((2 * TERMINAL_OUTPUT_TAIL_CHARS) as i64) as usize;
    }

    fn csi(&mut self, params: &str, final_code: char) {
        let valid = params
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b';' || byte == b':');
        if !valid || (final_code != 'm' && params.contains(':')) {
            return;
        }
        if final_code == 'm' {
            let mut attributes = parse_pen(&self.pen);
            let numbers = if params.is_empty() {
                Vec::new()
            } else {
                csi_params(params)
            };
            apply_sgr(&mut attributes, &numbers);
            self.pen = format_pen(&attributes);
            return;
        }
        let numbers = if params.is_empty() {
            Vec::new()
        } else {
            csi_params(params)
        };
        let count = js_or_one(numbers.first().copied()).max(1.0) as i64;
        let row = self.row as i64;
        let col = self.col as i64;
        match final_code {
            'A' => self.move_to(row.saturating_sub(count), col),
            'B' => self.move_to(row.saturating_add(count), col),
            'C' => self.move_to(row, col.saturating_add(count)),
            'D' => self.move_to(row, col.saturating_sub(count)),
            'E' => self.move_to(row.saturating_add(count), 0),
            'F' => self.move_to(row.saturating_sub(count), 0),
            'G' => self.move_to(row, count.saturating_sub(1)),
            'H' | 'f' => {
                // Rows count from the top of the window: there is no fixed screen height.
                let column = js_or_one(numbers.get(1).copied()).max(1.0) as i64;
                self.move_to(count.saturating_sub(1), column.saturating_sub(1));
            }
            'K' => {
                let mode = numbers.first().copied().unwrap_or(0.0);
                self.lines[self.row] = erase_line(&self.lines[self.row], self.col, mode);
                self.owned[self.row] = false;
            }
            'J' => {
                let mode = numbers.first().copied().unwrap_or(0.0);
                if mode == 0.0 {
                    self.lines[self.row] = erase_line(&self.lines[self.row], self.col, 0.0);
                    self.lines.truncate(self.row + 1);
                    self.owned.truncate(self.row + 1);
                } else if mode == 1.0 {
                    for line in self.lines.iter_mut().take(self.row) {
                        *line = Line::default();
                    }
                    for flag in self.owned.iter_mut().take(self.row) {
                        *flag = false;
                    }
                    self.lines[self.row] = erase_line(&self.lines[self.row], self.col, 1.0);
                    self.owned[self.row] = false;
                } else if mode == 3.0 {
                    if !self.settled_head.is_empty() || !self.settled_tail.is_empty() {
                        self.dropped = true;
                    }
                    self.settled_head.clear();
                    self.settled_tail.clear();
                    self.settled_head_units = 0;
                    self.settled_tail_units = 0;
                } else if mode == 2.0 {
                    self.lines = vec![Line::default()];
                    self.owned = vec![false];
                    self.row = 0;
                    self.col = 0;
                }
            }
            's' => {
                self.saved = Some(SavedCursor {
                    row: self.row,
                    col: self.col,
                });
            }
            'u' => {
                if let Some(saved) = self.saved {
                    self.move_to(saved.row as i64, saved.col as i64);
                }
            }
            _ => {}
        }
    }

    fn escape(&mut self, sequence: &str) {
        let mut chars = sequence.chars();
        let _ = chars.next();
        if chars.next() == Some('[') {
            let last = sequence.chars().last().unwrap_or(' ');
            let params_end = sequence.len().saturating_sub(last.len_utf8());
            self.csi(&sequence[2..params_end], last);
        } else if sequence == format!("{ESC}7") {
            self.saved = Some(SavedCursor {
                row: self.row,
                col: self.col,
            });
        } else if sequence == format!("{ESC}8") {
            if let Some(saved) = self.saved {
                self.move_to(saved.row as i64, saved.col as i64);
            }
        } else if sequence == format!("{ESC}M") {
            let row = self.row as i64;
            let col = self.col as i64;
            self.move_to(row.saturating_sub(1), col);
        }
    }

    /// Applies `input`; returns the unfinished escape left at its end.
    fn feed(&mut self, input: &str) -> String {
        let chars: Vec<char> = input.chars().collect();
        let mut offsets: Vec<usize> = Vec::with_capacity(chars.len() + 1);
        let mut byte_offsets: Vec<usize> = Vec::with_capacity(chars.len() + 1);
        let mut units = 0usize;
        for (byte, ch) in input.char_indices() {
            offsets.push(units);
            byte_offsets.push(byte);
            units += ch.len_utf16();
        }
        offsets.push(units);
        byte_offsets.push(input.len());
        let total = units;
        let mut printable = 0usize;
        // Where `printable` is in `input`: finding a byte by its UTF-16 offset walks the text.
        let mut printable_byte = 0usize;
        let mut index = 0usize;
        while index < chars.len() {
            let code = chars[index] as u32;
            let at = offsets[index];
            let printable_char =
                code == 0x09 || (code >= 0x20 && code != 0x7f && !(0x80..=0x9f).contains(&code));
            if printable_char {
                index += 1;
                continue;
            }
            if at > printable {
                self.write(&input[printable_byte..byte_offsets[index]]);
            }
            printable = offsets[index + 1];
            printable_byte = byte_offsets[index + 1];
            if code == 0x0a {
                self.newline();
            } else if code == 0x0d {
                self.col = 0;
            } else if code == 0x08 {
                self.col = self.col.saturating_sub(1);
            } else if code == 0x1b {
                match escape_length(&chars, &offsets, index) {
                    None => {
                        let fragment = &input[byte_offsets[index]..];
                        if utf16_len(fragment) <= MAX_PENDING_ESCAPE {
                            return fragment.to_string();
                        }
                        // Retain the introducer and possible ST prefix so long string
                        // payloads stay hidden until termination.
                        let second = chars.get(index + 1).copied();
                        if second.is_some_and(is_string_introducer) {
                            let mut kept: String =
                                chars.iter().skip(index).take(2).copied().collect();
                            if fragment.ends_with(ESC) {
                                kept.push(ESC);
                            }
                            return kept;
                        }
                        return String::new();
                    }
                    Some(length) => {
                        let end = at + length;
                        let start = byte_offsets[index];
                        while index < chars.len() && offsets[index] < end {
                            index += 1;
                        }
                        self.escape(&input[start..byte_offsets[index]]);
                        printable = end;
                        printable_byte = byte_offsets[index];
                        continue;
                    }
                }
            }
            index += 1;
        }
        if total > printable {
            self.write(&input[printable_byte..]);
        }
        String::new()
    }
}

/// The active style at `index` (UTF-16 units) of `text` and where a cut there may safely start.
fn style_at(text: &str, index: usize) -> (usize, String) {
    let index_byte = utf16_to_byte(text, index);
    let line_start = match text[..index_byte].rfind('\n') {
        Some(byte) => utf16_len(&text[..byte + 1]),
        None => 0,
    };
    let mut prefix = String::new();
    let mut cursor = line_start;
    while cursor < index {
        let cursor_byte = utf16_to_byte(text, cursor);
        let Some(relative) = text[cursor_byte..].find("\u{1b}[") else {
            break;
        };
        let found = cursor_byte + relative;
        let found_index = utf16_len(&text[..found]);
        if found_index >= index {
            break;
        }
        let Some(relative_end) = text[found..].find('m') else {
            break;
        };
        let end = found + relative_end;
        let end_index = utf16_len(&text[..end]);
        if end_index >= index {
            return (end_index + 1, text[found..=end].to_string());
        }
        prefix = text[found..=end].to_string();
        cursor = end_index + 1;
    }
    (
        index,
        if prefix == sgr("") {
            String::new()
        } else {
            prefix
        },
    )
}

/// Keeps the last `max_chars`, preferring to start on a fresh line.
pub fn terminal_output_tail(text: &str, max_chars: usize) -> (String, bool) {
    let total = utf16_len(text);
    if total <= max_chars {
        return (text.to_string(), false);
    }
    let mut start = total - max_chars;
    let start_byte = utf16_to_byte(text, start);
    if let Some(relative) = text[start_byte..].find('\n') {
        let newline = utf16_len(&text[..start_byte + relative]);
        // Drop the partial first line unless that would discard most of the tail.
        if (newline - start) * 4 < max_chars {
            let after = utf16_to_byte(text, newline + 1);
            return (text[after..].to_string(), true);
        }
    }
    // Cutting inside a line: never split an escape, and keep the colour in force.
    let (style_start, prefix) = style_at(text, start);
    start = style_start;
    // A start index inside a character moves to the next character (a lone surrogate in TS).
    let start = utf16_to_byte(text, start);
    (format!("{prefix}{}", &text[start..]), true)
}

/// `terminalOutputTail` of the parts' concatenation, kept as parts.
fn terminal_output_tail_parts(parts: &[String], max_chars: usize) -> (Vec<String>, bool) {
    let total: usize = parts.iter().map(|part| utf16_len(part)).sum();
    if total <= max_chars {
        return (parts.to_vec(), false);
    }
    let start = total - max_chars;
    let mut offset = 0usize;
    for (index, part) in parts.iter().enumerate() {
        let part_len = utf16_len(part);
        if offset + part_len > start {
            let from = start.saturating_sub(offset);
            let from_byte = utf16_to_byte(part, from);
            if let Some(relative) = part[from_byte..].find('\n') {
                let newline_byte = from_byte + relative;
                let newline = utf16_len(&part[..newline_byte]);
                if (offset + newline - start) * 4 >= max_chars {
                    break;
                }
                let after = utf16_to_byte(part, newline + 1);
                let mut out = vec![part[after..].to_string()];
                out.extend(parts[index + 1..].iter().cloned());
                return (out, true);
            }
        }
        offset += part_len;
    }
    let joined: String = parts.concat();
    (vec![terminal_output_tail(&joined, max_chars).0], true)
}

pub fn append_terminal_output(
    state: &TerminalOutputState,
    chunk: &str,
    max_chars: usize,
) -> TerminalOutputState {
    let input = format!("{}{}", state.pending, chunk);
    if input.is_empty() {
        return state.clone();
    }
    let mut terminal = Terminal::new(&state.screen, max_chars);
    let pending = terminal.feed(&input);
    let mut truncated = state.truncated;
    let mut window_chars: usize = terminal.lines.iter().map(|line| line.len).sum();
    while window_chars > max_chars && terminal.row > 0 {
        window_chars -= terminal.scroll_out();
    }
    // Lines below a cursor that moved up can't scroll out; they keep only their ends.
    if window_chars > max_chars {
        let mut budget = max_chars as i64;
        for line in terminal.lines.iter().take(terminal.row + 1) {
            budget -= line.len as i64;
        }
        for row in (terminal.row + 1)..terminal.lines.len() {
            let length = terminal.lines[row].len;
            let keep = (length as i64).min(budget).max(0) as usize;
            if keep < length {
                truncated = true;
                let removed = trim_line_start(&mut terminal.lines[row], length - keep);
                if let Some(saved) = &mut terminal.saved
                    && saved.row == row
                {
                    saved.col = saved.col.saturating_sub(removed);
                }
            }
            budget -= terminal.lines[row].len as i64;
        }
    }
    if terminal.dropped {
        truncated = true;
    }
    let settled_input = vec![terminal.settled_head.clone(), terminal.settled_tail.clone()];
    let (settled_parts, settled_truncated) = terminal_output_tail_parts(&settled_input, max_chars);
    let window = terminal
        .lines
        .iter()
        .map(serialize_line)
        .collect::<Vec<_>>()
        .join("\n");
    let mut tail_input = settled_parts.clone();
    tail_input.push(window);
    let (tail_parts, tail_truncated) = terminal_output_tail_parts(&tail_input, max_chars);
    let text = tail_parts.concat();
    TerminalOutputState {
        text,
        truncated: truncated || settled_truncated || tail_truncated,
        pending,
        screen: TerminalScreen {
            settled: (
                settled_parts.first().cloned().unwrap_or_default(),
                settled_parts.get(1).cloned().unwrap_or_default(),
            ),
            lines: terminal
                .lines
                .iter()
                .map(|line| line.runs.clone())
                .collect(),
            row: terminal.row,
            col: terminal.col,
            pen: terminal.pen,
            saved: terminal.saved,
        },
    }
}

/// Rebuilds state from empty, including cursor/style/pending escapes, so later raw chunks
/// fold identically.
pub fn terminal_output_resume_text(state: &TerminalOutputState) -> String {
    let screen = &state.screen;
    let last_row = screen.lines.len().saturating_sub(1);
    // Moves are relative to the last line, and a viewer only holds the lines in `text`.
    let mut reachable = 0usize;
    let mut cursor = 0usize;
    while reachable < LIVE_LINES - 1 {
        let cursor_byte = utf16_to_byte(&state.text, cursor);
        let Some(relative) = state.text[cursor_byte..].find('\n') else {
            break;
        };
        let newline = utf16_len(&state.text[..cursor_byte + relative]);
        reachable += 1;
        cursor = newline + 1;
    }
    let up = |row: usize| -> usize {
        let difference = last_row as i64 - row as i64;
        difference.min(reachable as i64).max(0) as usize
    };
    let go_to = |row: usize, col: usize| {
        let steps = up(row);
        let mut out = String::new();
        if steps > 0 {
            out.push_str(&format!("{ESC}[{steps}A"));
        }
        out.push_str(&format!("{ESC}[{}G", col + 1));
        out
    };
    let mut suffix = String::new();
    if let Some(saved) = screen.saved {
        suffix.push_str(&go_to(saved.row, saved.col));
        suffix.push_str(&format!("{ESC}7"));
        let steps = up(saved.row);
        if steps > 0 {
            suffix.push_str(&format!("{ESC}[{steps}B"));
        }
    }
    let row_width = screen
        .lines
        .get(screen.row)
        .map(|runs| runs.iter().map(|run| text_width(&run.text)).sum::<usize>())
        .unwrap_or(0);
    if screen.saved.is_some() || screen.row < last_row || screen.col != row_width {
        suffix.push_str(&go_to(screen.row, screen.col));
    }
    if !screen.pen.is_empty() {
        suffix.push_str(&sgr(&screen.pen));
    }
    format!("{}{}{}", state.text, suffix, state.pending)
}

/// `normalizeTerminalOutput` → `(text, truncated)`.
pub fn normalize_terminal_output(text: &str, max_chars: usize) -> (String, bool) {
    let state = append_terminal_output(&empty_terminal_output(), text, max_chars);
    (state.text, state.truncated)
}

/// `terminalOutputPlainText`: removes every SGR escape (`ESC [ [0-9;:]* m`).
pub fn terminal_output_plain_text(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut last = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'[') {
            let mut cursor = index + 2;
            while cursor < bytes.len()
                && (bytes[cursor].is_ascii_digit()
                    || bytes[cursor] == b';'
                    || bytes[cursor] == b':')
            {
                cursor += 1;
            }
            if cursor < bytes.len() && bytes[cursor] == b'm' {
                out.push_str(&text[last..index]);
                index = cursor + 1;
                last = index;
                continue;
            }
        }
        index += 1;
    }
    out.push_str(&text[last..]);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOutputFrameKind {
    Replace,
    Append,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutputFrame {
    pub kind: CommandOutputFrameKind,
    pub text: String,
    pub truncated: bool,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutputView {
    pub output: TerminalOutputState,
    pub running: bool,
}

pub fn empty_command_output() -> CommandOutputView {
    CommandOutputView {
        output: empty_terminal_output(),
        running: true,
    }
}

pub fn apply_command_output_frame(
    view: &CommandOutputView,
    frame: &CommandOutputFrame,
) -> CommandOutputView {
    let base = if frame.kind == CommandOutputFrameKind::Replace {
        empty_terminal_output()
    } else {
        view.output.clone()
    };
    let base = TerminalOutputState {
        truncated: base.truncated || frame.truncated,
        ..base
    };
    CommandOutputView {
        output: append_terminal_output(&base, &frame.text, TERMINAL_OUTPUT_TAIL_CHARS),
        running: frame.running,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// How many characters `utf16_to_byte` went past.
        pub static WALKED: Cell<usize> = const { Cell::new(0) };
    }

    fn feed(chunks: &[&str], max_chars: usize) -> TerminalOutputState {
        chunks.iter().fold(empty_terminal_output(), |state, chunk| {
            append_terminal_output(&state, chunk, max_chars)
        })
    }

    fn feed_tail(chunks: &[&str]) -> TerminalOutputState {
        feed(chunks, TERMINAL_OUTPUT_TAIL_CHARS)
    }

    /// Character-boundary cut positions strictly inside `input`, in UTF-16 units.
    fn cuts(input: &str) -> Vec<usize> {
        let total = utf16_len(input);
        let mut units = 0usize;
        let mut cuts = Vec::new();
        for ch in input.chars() {
            units += ch.len_utf16();
            if units > 0 && units < total {
                cuts.push(units);
            }
        }
        cuts
    }

    fn part(input: &str, start: usize, end: usize) -> &str {
        &input[utf16_to_byte(input, start)..utf16_to_byte(input, end)]
    }

    fn plain(text: &str) -> String {
        terminal_output_plain_text(text)
    }

    #[test]
    fn keeps_only_the_latest_frame_of_a_carriage_return_progress_bar() {
        assert_eq!(
            feed_tail(&["[1/3]", "\r[2/3]", "\r[3/3] done\nnext"]).text,
            "[3/3] done\nnext"
        );
    }

    #[test]
    fn overwrites_unicode_at_terminal_columns() {
        let cases: &[(&str, &str)] = &[
            ("😀\u{1b}[1Gx", "x "),
            ("界a\u{1b}[3GZ", "界Z"),
            ("e\u{301}a\u{1b}[2GZ", "e\u{301}Z"),
            ("𐐀a\u{1b}[2GZ", "𐐀Z"),
            ("界a\u{8}Z", "界Z"),
            ("界a\u{1b}[2GZ", " Za"),
            ("a界b\rXY", "XY b"),
            ("e\u{301}a\rZ", "Za"),
            ("界a\u{1b}[2G\u{1b}[K", " "),
            ("界a\u{1b}[1G\u{1b}[1K", "  a"),
            ("\u{1b}[31m界\u{1b}[32ma\u{1b}[3GZ", "界Z"),
            ("e\u{1b}[31m\u{301}a\u{1b}[1GZ", "Za"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                plain(&feed_tail(&[input]).text),
                *expected,
                "input {input:?}"
            );
            for cut in cuts(input) {
                let source = feed_tail(&[part(input, 0, cut)]);
                let chunk = part(input, cut, utf16_len(input));
                assert_eq!(
                    plain(&append_terminal_output(&source, chunk, TERMINAL_OUTPUT_TAIL_CHARS).text),
                    *expected,
                    "cut {cut} of {input:?}"
                );
                let resumed = feed_tail(&[&terminal_output_resume_text(&source), chunk]);
                assert_eq!(
                    plain(&resumed.text),
                    *expected,
                    "resume at {cut} of {input:?}"
                );
            }
        }
    }

    #[test]
    fn redraws_several_lines_in_place_when_the_cursor_moves_up() {
        let frames = [
            "layer a: 10%\nlayer b: 10%\n",
            "\u{1b}[2A\u{1b}[2Klayer a: 60%\n\u{1b}[2Klayer b: 40%\n",
            "\u{1b}[2A\u{1b}[2Klayer a: done\n\u{1b}[2Klayer b: done\n",
        ];
        assert_eq!(feed_tail(&frames).text, "layer a: done\nlayer b: done\n");
    }

    #[test]
    fn treats_crlf_as_one_newline_even_when_the_pair_is_split_across_chunks() {
        let state = feed_tail(&["one\r", "\ntwo\r\n"]);
        assert_eq!(state.text, "one\ntwo\n");
        assert_eq!(state.pending, "");
    }

    #[test]
    fn holds_an_escape_sequence_split_across_chunks_until_it_finishes() {
        let first = append_terminal_output(
            &empty_terminal_output(),
            "red: \u{1b}[3",
            TERMINAL_OUTPUT_TAIL_CHARS,
        );
        assert_eq!(first.text, "red: ");
        assert_eq!(
            feed_tail(&["red: \u{1b}[3", "1mR\u{1b}[0m"]).text,
            "red: \u{1b}[0;31mR\u{1b}[0m"
        );
        assert_eq!(
            feed_tail(&["\u{1b}[38:2::12:", "34:56mR"]).text,
            "\u{1b}[0;38;2;12;34;56mR\u{1b}[0m"
        );
    }

    #[test]
    fn keeps_a_bounded_tail_that_starts_on_a_fresh_line() {
        let lines = (0..2_000)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let state = feed(&[&lines], 1_000);
        assert!(state.truncated);
        assert!(utf16_len(&state.text) <= 1_000);
        assert!(state.text.starts_with("line "));
        assert!(state.text.ends_with("line 1999"));
        assert_eq!(feed(&["abcdefgh\nij\nklmnop"], 8).text, "klmnop");
        assert_eq!(feed(&["abcdefgh\nijk\nlmnop"], 8).text, "jk\nlmnop");
    }

    #[test]
    fn keeps_unicode_tails_bounded_without_shifting_saved_cursor_columns() {
        let source = feed(&["界界e\u{301}\u{1b}7ab"], 4);
        assert_eq!(source.text, "e\u{301}ab");
        assert_eq!(source.screen.col, 3);
        assert_eq!(source.screen.saved.map(|saved| saved.col), Some(1));
        assert_eq!(
            append_terminal_output(&source, "\u{1b}8Z", 4).text,
            "e\u{301}Zb"
        );
        assert_eq!(
            feed(&[&terminal_output_resume_text(&source), "\u{1b}8Z"], 4).text,
            "e\u{301}Zb"
        );
        assert_eq!(feed(&["𐐀a"], 2).text, "a");
        assert_eq!(feed(&["e\u{301}ab"], 3).text, "ab");
        let wide_chunk = "界".repeat(40_000);
        let wide = feed(&[&wide_chunk, "\u{1b}7"], TERMINAL_OUTPUT_TAIL_CHARS);
        assert_eq!(
            feed(
                &[&terminal_output_resume_text(&wide)],
                TERMINAL_OUTPUT_TAIL_CHARS
            )
            .screen
            .col,
            wide.screen.col
        );
    }

    #[ignore = "takes over 60 s in a debug build"]
    #[test]
    fn stays_bounded_across_many_appends_of_huge_output() {
        for character in [".", "界", "😀", "\u{1b}[31m界\u{1b}[0m"] {
            let mut state = empty_terminal_output();
            for _ in 0..5_000 {
                state = append_terminal_output(&state, &"y\n".repeat(200), 4_096);
            }
            assert!(utf16_len(&state.text) <= 4_096);
            assert!(state.truncated);
            let repeated = character.repeat(100);
            for _ in 0..1_000 {
                state = append_terminal_output(&state, &repeated, 4_096);
            }
            let text = plain(&state.text);
            assert!(utf16_len(&text) <= 4_096, "character {character:?}");
            assert!(
                text.ends_with(&plain(character)),
                "character {character:?} ends with {:?}",
                &text[text.len().saturating_sub(40)..]
            );
        }
    }

    #[test]
    fn the_work_grows_with_the_output_and_not_with_its_square() {
        let line = "\u{1b}[31mđỏ\u{1b}[0m 1%\r2%\n";
        for (lines, max_chars) in [
            (1_000, usize::MAX / 4),
            (10_000, usize::MAX / 4),
            (1_000, 2_000),
            (10_000, 2_000),
        ] {
            let input = line.repeat(lines);
            WALKED.set(0);
            let state = feed(&[&input], max_chars);
            let walked = WALKED.get();
            let length = input.chars().count();
            assert!(
                walked <= 4 * length,
                "{walked} steps for {length} characters"
            );
            assert_eq!(state.truncated, max_chars == 2_000);
            assert!(plain(&state.text).ends_with("\n2% 1%\n"));
        }
    }

    #[test]
    fn hides_a_long_string_sequences_payload_however_it_is_split_into_chunks() {
        let input = format!("a\u{1b}]0;{}\u{7}b", "t".repeat(100));
        assert_eq!(feed_tail(&[&input]).text, "ab");
        let hundred = "t".repeat(100);
        assert_eq!(feed_tail(&["a\u{1b}]0;", &hundred, "\u{7}b"]).text, "ab");
        let eighty = format!("a\u{1b}]0;{}", "t".repeat(80));
        assert_eq!(feed_tail(&[&eighty, "\u{1b}", "\\b"]).text, "ab");
    }

    #[test]
    fn drops_an_escape_sequence_that_never_terminates_and_resumes_after_it() {
        let two_hundred = "x".repeat(200);
        assert_eq!(
            feed_tail(&["ok\u{1b}]", &two_hundred, "\nafter"]).text,
            "ok\nafter"
        );
        assert_eq!(
            feed_tail(&["ok\u{1b}]0;title\u{1b}", "\u{1b}[31mred"]).text,
            "ok\u{1b}[0;31mred\u{1b}[0m"
        );
    }

    #[test]
    fn reads_colon_and_semicolon_sgr_without_disturbing_other_attributes() {
        let cases: &[(&str, &str)] = &[
            ("\u{1b}[1;31m\u{1b}[4:3mX", "\u{1b}[0;1;4;31mX\u{1b}[0m"),
            ("\u{1b}[1;31m\u{1b}[4:0mX", "\u{1b}[0;1;31mX\u{1b}[0m"),
            (
                "\u{1b}[1;31m\u{1b}[58;2;255;0;0mX",
                "\u{1b}[0;1;31mX\u{1b}[0m",
            ),
            ("\u{1b}[58;5;31mX", "X"),
            ("\u{1b}[4m\u{1b}[58:2::255:0:0mX", "\u{1b}[0;4mX\u{1b}[0m"),
            ("\u{1b}[58:5:0:32mX", "X"),
            ("\u{1b}[38:5:1:4mX", "\u{1b}[0;38;5;1mX\u{1b}[0m"),
            (
                "\u{1b}[38;2:255:0:0;1mX",
                "\u{1b}[0;1;38;2;255;0;0mX\u{1b}[0m",
            ),
            ("\u{1b}[38;5:1;4mX", "\u{1b}[0;4;38;5;1mX\u{1b}[0m"),
            ("\u{1b}[38;5;38;2:1:2:3mX", "\u{1b}[0;2;38;5;38mX\u{1b}[0m"),
        ];
        for (input, expected) in cases {
            let (normalized, truncated) =
                normalize_terminal_output(input, TERMINAL_OUTPUT_TAIL_CHARS);
            assert_eq!(normalized, *expected, "input {input:?}");
            assert!(!truncated);
            for cut in cuts(input) {
                let folded = feed_tail(&[part(input, 0, cut), part(input, cut, utf16_len(input))]);
                assert_eq!(folded.text, normalized, "cut {cut} of {input:?}");
            }
        }
    }

    #[test]
    fn leaves_the_screen_and_cursor_alone_for_unsupported_erase_modes() {
        for sequence in ["3K", "4J", "99K", "99J"] {
            let input = format!("a\nb\nc\u{1b}[{sequence}X");
            assert_eq!(feed_tail(&[&input]).text, "a\nb\ncX");
            for cut in cuts(&input) {
                let folded =
                    feed_tail(&[part(&input, 0, cut), part(&input, cut, utf16_len(&input))]);
                assert_eq!(folded.text, "a\nb\ncX", "sequence {sequence} cut {cut}");
            }
        }
    }

    #[test]
    fn clears_only_scrollback_on_esc_3j() {
        let lines = (0..70)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let state = feed_tail(&[&lines, "\u{1b}[3J"]);
        assert!(state.text.starts_with("line 6\n"));
        assert!(state.text.ends_with("line 69"));
        assert!(state.truncated);
    }

    #[test]
    fn keeps_the_whole_window_within_the_tail_when_every_line_is_long() {
        let long = format!("{}\n", "x".repeat(900));
        let input = long.repeat(64);
        let state = feed(&[&input], 4_096);
        let window_chars: usize = state
            .screen
            .lines
            .iter()
            .map(|line| line.iter().map(|run| utf16_len(&run.text)).sum::<usize>())
            .sum();
        assert!(window_chars <= 4_096);
        assert!(utf16_len(&state.text) <= 4_096);
        for prefix in ["😀", "e\u{301}"] {
            let text = format!("a\n{prefix}bx\nZ\u{1b}[2A");
            assert_eq!(feed(&[&text], 4).text, "bx\nZ");
        }
    }

    #[test]
    fn ignores_unsupported_cursor_control_parameters_without_corrupting_the_screen() {
        for sequence in [
            "1.5A", "1.5G", "1$K", "1$J", ">1A", "?25l", "1:2A", "1:2K", "1:2J",
        ] {
            let input = format!("a\nb\nc\u{1b}[{sequence}X");
            assert_eq!(feed_tail(&[&input]).text, "a\nb\ncX");
            for cut in cuts(&input) {
                let folded =
                    feed_tail(&[part(&input, 0, cut), part(&input, cut, utf16_len(&input))]);
                assert_eq!(folded.text, "a\nb\ncX", "sequence {sequence} cut {cut}");
            }
        }
    }

    #[test]
    fn drops_escape_sequences_with_intermediate_bytes_without_printing_their_final_byte() {
        for sequence in ["#8", "#6", "%G", " F", "-A", ".A", "(%5", "(B"] {
            let input = format!("a\u{1b}{sequence}b");
            assert_eq!(feed_tail(&[&input]).text, "ab");
            for cut in cuts(&input) {
                let folded =
                    feed_tail(&[part(&input, 0, cut), part(&input, cut, utf16_len(&input))]);
                assert_eq!(folded.text, "ab", "sequence {sequence} cut {cut}");
            }
        }
        let interrupted = [
            ("a\u{1b}#\u{1b}[31mb", feed_tail(&["a\u{1b}[31mb"]).text),
            ("a\u{1b}#\n8b", "a\n8b".to_string()),
        ];
        for (input, expected) in interrupted {
            for cut in std::iter::once(0).chain(cuts(input)) {
                let folded = feed_tail(&[part(input, 0, cut), part(input, cut, utf16_len(input))]);
                assert_eq!(folded.text, expected, "input {input:?} cut {cut}");
            }
        }
    }

    #[test]
    fn gives_the_same_result_however_the_output_is_split_into_chunks() {
        let input = "abcdef\rX\u{1b}[31mred\u{1b}[0m\nnext line\r\u{1b}[2Kdone\n\
            \u{1b}[1;31mbold red\u{1b}[mplain\u{1b}[38:2::12:34:56mrgb\u{1b}[0m\n\
            \u{1b}[1;31mbold red again\u{1b}[mplain again\u{1b}[38:2::12:34:56mrgb again\u{1b}[0m";
        for max_chars in [3usize, 1_024] {
            let whole = feed(&[input], max_chars).text;
            for cut in cuts(input) {
                let folded = feed(
                    &[part(input, 0, cut), part(input, cut, utf16_len(input))],
                    max_chars,
                );
                assert_eq!(folded.text, whole, "max {max_chars} cut {cut}");
            }
        }
        assert_eq!(
            feed(&["abcdef", "\rX"], 3).text,
            feed(&["abcdef\rX"], 3).text
        );
    }

    #[test]
    fn lets_a_viewer_that_starts_from_resume_text_apply_later_chunks_exactly() {
        let chunks = [
            "a: 1%\nb: 1%\n",
            "\u{1b}[2A\u{1b}[2K\u{1b}[33ma: 5",
            "0%\u{1b}[0",
            "m\n\u{1b}[2Kb: 50%\n",
        ];
        let source = feed_tail(&chunks[..3]);
        let resumed = terminal_output_resume_text(&source);
        let viewer = append_terminal_output(
            &append_terminal_output(
                &empty_terminal_output(),
                &resumed,
                TERMINAL_OUTPUT_TAIL_CHARS,
            ),
            chunks[3],
            TERMINAL_OUTPUT_TAIL_CHARS,
        );
        assert_eq!(viewer.text, feed_tail(&chunks).text);
        assert_eq!(plain(&viewer.text), "a: 50%\nb: 50%\n");
    }

    #[test]
    fn restores_a_cursor_saved_before_the_resync() {
        let source = feed_tail(&["界e\u{301}\u{1b}7def"]);
        let resumed = terminal_output_resume_text(&source);
        let viewer = append_terminal_output(
            &append_terminal_output(
                &empty_terminal_output(),
                &resumed,
                TERMINAL_OUTPUT_TAIL_CHARS,
            ),
            "\u{1b}8X",
            TERMINAL_OUTPUT_TAIL_CHARS,
        );
        assert_eq!(viewer.text, "界e\u{301}Xef");
    }

    #[test]
    fn stays_on_the_right_line_when_early_output_was_trimmed_away() {
        let lines = (0..40)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let source = feed(&[&lines, "\u{1b}[1A\rLINE"], 120);
        let resumed = terminal_output_resume_text(&source);
        let viewer = append_terminal_output(
            &append_terminal_output(&empty_terminal_output(), &resumed, 120),
            " edited",
            120,
        );
        assert_eq!(
            viewer.text,
            append_terminal_output(&source, " edited", 120).text
        );
    }

    #[test]
    fn terminal_output_tail_never_begins_on_a_lone_low_surrogate() {
        let text = format!("{}😀{}", "a".repeat(10), "b".repeat(4));
        let (tail, truncated) = terminal_output_tail(&text, 5);
        assert_eq!(tail, "bbbb");
        assert!(truncated);
    }

    #[test]
    fn terminal_output_tail_cases() {
        assert_eq!(
            terminal_output_tail("aaaaaaaaaa😀bbbb", 5),
            ("bbbb".to_string(), true)
        );
        assert_eq!(
            terminal_output_tail("abc\u{1b}[31mdefgh", 4),
            ("\u{1b}[31mefgh".to_string(), true)
        );
        assert_eq!(
            terminal_output_tail("short", 10),
            ("short".to_string(), false)
        );
        assert_eq!(
            terminal_output_tail("xx\nabcdefgh", 8),
            ("abcdefgh".to_string(), true)
        );
    }

    #[test]
    fn normalizes_sgr_and_control_input() {
        let cases: &[(&str, &str)] = &[
            ("\u{1b}[1;31m\u{1b}[4:3mX", "\u{1b}[0;1;4;31mX\u{1b}[0m"),
            ("\u{1b}[1;31m\u{1b}[4:0mX", "\u{1b}[0;1;31mX\u{1b}[0m"),
            (
                "\u{1b}[1;31m\u{1b}[58;2;255;0;0mX",
                "\u{1b}[0;1;31mX\u{1b}[0m",
            ),
            ("\u{1b}[58;5;31mX", "X"),
            ("\u{1b}[4m\u{1b}[58:2::255:0:0mX", "\u{1b}[0;4mX\u{1b}[0m"),
            ("\u{1b}[58:5:0:32mX", "X"),
            ("\u{1b}[38:5:1:4mX", "\u{1b}[0;38;5;1mX\u{1b}[0m"),
            (
                "\u{1b}[38;2:255:0:0;1mX",
                "\u{1b}[0;1;38;2;255;0;0mX\u{1b}[0m",
            ),
            ("\u{1b}[38;5:1;4mX", "\u{1b}[0;4;38;5;1mX\u{1b}[0m"),
            ("\u{1b}[38;5;38;2:1:2:3mX", "\u{1b}[0;2;38;5;38mX\u{1b}[0m"),
            (
                "\u{1b}[38:2::12:34:56mR",
                "\u{1b}[0;38;2;12;34;56mR\u{1b}[0m",
            ),
            ("\u{1b}[38;2;300;-1;256mX", "X"),
            (
                "\u{1b}[38;2;4294967297;0;0mX",
                "\u{1b}[0;38;2;1;0;0mX\u{1b}[0m",
            ),
            ("\u{1b}[38;5;256mX", "X"),
            ("\u{1b}[38;5mX", "X"),
            ("\u{1b}[38;2;1;2mX", "X"),
            ("\u{1b}[mX", "X"),
            (
                "\u{1b}[1;2;3;4;7;9;31;42mX\u{1b}[22;23;24;27;29;39;49mY",
                "\u{1b}[0;1;2;3;4;7;9;31;42mX\u{1b}[0mY",
            ),
            ("\u{1b}[95;105mX\u{1b}[0mY", "\u{1b}[0;95;105mX\u{1b}[0mY"),
            ("\u{1b}[;1mX", "\u{1b}[0;1mX\u{1b}[0m"),
            ("\u{1b}[5;3HX", "  X"),
            ("a\u{1b}[sbc\u{1b}[uZ", "aZc"),
            ("a\nb\u{1b}MZ", "aZ\nb"),
            ("a\u{1b}7b\u{1b}8Z", "aZ"),
            ("\u{90}x", "x"),
            ("a\u{9b}b", "ab"),
            ("a\tb\u{7}c\u{7f}d", "a\tbcd"),
        ];
        for (input, expected) in cases {
            let (text, truncated) = normalize_terminal_output(input, TERMINAL_OUTPUT_TAIL_CHARS);
            assert_eq!(text, *expected, "input {input:?}");
            assert!(!truncated, "input {input:?}");
        }

        let (huge, truncated) =
            normalize_terminal_output("\u{1b}[999999999999999999999CX", TERMINAL_OUTPUT_TAIL_CHARS);
        assert!(truncated);
        assert_eq!(utf16_len(&huge), TERMINAL_OUTPUT_TAIL_CHARS);
        assert!(huge.ends_with('X'));
        assert!(huge[..huge.len() - 1].chars().all(|ch| ch == ' '));
    }

    #[test]
    fn resume_text_matches_the_folded_screen() {
        let state = append_terminal_output(
            &empty_terminal_output(),
            "a\nb\u{1b}[31mc\u{1b}7\u{1b}[1A",
            TERMINAL_OUTPUT_TAIL_CHARS,
        );
        assert_eq!(
            state.screen.lines,
            vec![
                vec![Run {
                    pen: String::new(),
                    text: "a".to_string(),
                }],
                vec![
                    Run {
                        pen: String::new(),
                        text: "b".to_string(),
                    },
                    Run {
                        pen: "31".to_string(),
                        text: "c".to_string(),
                    },
                ],
            ]
        );
        assert_eq!(state.screen.row, 0);
        assert_eq!(state.screen.col, 2);
        assert_eq!(state.screen.pen, "31");
        assert_eq!(state.screen.saved, Some(SavedCursor { row: 1, col: 2 }));
        assert_eq!(state.screen.settled, (String::new(), String::new()));
        assert_eq!(
            terminal_output_resume_text(&state),
            "a\nb\u{1b}[0;31mc\u{1b}[0m\u{1b}[3G\u{1b}7\u{1b}[1A\u{1b}[3G\u{1b}[0;31m"
        );
    }

    #[test]
    fn plain_text_removes_only_sgr_escapes() {
        assert_eq!(
            plain("a\u{1b}[0;31mb\u{1b}[0m\u{1b}[38:2::1:2:3mc\u{1b}[2Kd"),
            "abc\u{1b}[2Kd"
        );
    }

    #[test]
    fn columns_count_terminal_cells() {
        let cases: &[(&str, usize)] = &[
            ("界", 2),
            ("😀", 2),
            ("e\u{301}", 1),
            ("\u{ad}", 0),
            ("\u{200b}", 0),
            ("a", 1),
            ("\u{3000}", 2),
            ("\u{ff71}", 1),
            ("\u{ff21}", 2),
            ("\u{feff}", 0),
        ];
        for (input, expected) in cases {
            assert_eq!(
                append_terminal_output(&empty_terminal_output(), input, TERMINAL_OUTPUT_TAIL_CHARS)
                    .screen
                    .col,
                *expected,
                "input {input:?}"
            );
        }
    }

    #[test]
    fn apply_command_output_frame_follows_replace_and_append() {
        let mut view = empty_command_output();
        view = apply_command_output_frame(
            &view,
            &CommandOutputFrame {
                kind: CommandOutputFrameKind::Replace,
                text: "install\n12%\u{1b}[3".to_string(),
                truncated: false,
                running: true,
            },
        );
        assert_eq!(view.output.text, "install\n12%");
        assert_eq!(view.output.pending, "\u{1b}[3");
        assert!(!view.output.truncated);
        assert!(view.running);

        view = apply_command_output_frame(
            &view,
            &CommandOutputFrame {
                kind: CommandOutputFrameKind::Append,
                text: "2m\r100%\u{1b}[0m\n".to_string(),
                truncated: false,
                running: true,
            },
        );
        assert_eq!(view.output.text, "install\n\u{1b}[0;32m100%\u{1b}[0m\n");
        assert!(view.running);

        view = apply_command_output_frame(
            &view,
            &CommandOutputFrame {
                kind: CommandOutputFrameKind::Append,
                text: "x".to_string(),
                truncated: true,
                running: false,
            },
        );
        assert_eq!(view.output.text, "install\n\u{1b}[0;32m100%\u{1b}[0m\nx");
        assert!(view.output.truncated);
        assert!(!view.running);

        view = apply_command_output_frame(
            &view,
            &CommandOutputFrame {
                kind: CommandOutputFrameKind::Replace,
                text: "fresh".to_string(),
                truncated: false,
                running: false,
            },
        );
        assert_eq!(view.output.text, "fresh");
        assert!(!view.output.truncated);
        assert!(!view.running);
    }
}
