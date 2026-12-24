//! Turns text into character codes.
//!
//! Ported from micromark 4.0.2, `lib/preprocess.js`. The JavaScript keeps runs of
//! characters as strings; here every UTF-16 unit is one code.

use super::character::{
    CARRIAGE_RETURN, CARRIAGE_RETURN_LINE_FEED, Code, LINE_FEED, TAB, VIRTUAL_SPACE,
};

pub fn preprocess(value: &str) -> Vec<Code> {
    let value = value.strip_prefix('\u{feff}').unwrap_or(value);
    let mut codes = Vec::with_capacity(value.len());
    let mut column = 1_usize;
    let mut units = value.encode_utf16().peekable();
    while let Some(unit) = units.next() {
        match unit {
            0 => {
                codes.push(0xfffd);
                column += 1;
            }
            9 => {
                let next = column.div_ceil(4) * 4;
                codes.push(TAB);
                while column < next {
                    codes.push(VIRTUAL_SPACE);
                    column += 1;
                }
                column += 1;
            }
            10 => {
                codes.push(LINE_FEED);
                column = 1;
            }
            13 => {
                codes.push(if units.next_if_eq(&10).is_some() {
                    CARRIAGE_RETURN_LINE_FEED
                } else {
                    CARRIAGE_RETURN
                });
                column = 1;
            }
            _ => {
                codes.push(Code::from(unit));
                column += 1;
            }
        }
    }
    codes
}
