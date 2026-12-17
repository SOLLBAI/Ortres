//! Fractional order keys for the sidebar's Pinned and Active sections, ported from
//! `packages/shared/src/pinOrderKey.ts`.

const PIN_ORDER_DIGITS: &str = "abcdefghijklmnopqrstuvwxyz";

/// Prefix of a tier that sorts before every plain key.
pub const LEADING_ORDER_TIER: &str = "0";

fn is_valid_pin_order_key(key: &str) -> bool {
    let body = key.strip_prefix(LEADING_ORDER_TIER).unwrap_or(key);
    if body.is_empty() {
        return false;
    }
    if !body
        .bytes()
        .all(|byte| PIN_ORDER_DIGITS.as_bytes().contains(&byte))
    {
        return false;
    }
    // A trailing minimum digit would leave no room to sort a key immediately
    // before this one; generators never produce it, so treat it as corrupt.
    !body.ends_with('a')
}

fn digit_index(byte: u8) -> usize {
    usize::from(byte.saturating_sub(b'a'))
}

fn digit_at(index: usize) -> char {
    char::from(PIN_ORDER_DIGITS.as_bytes()[index])
}

/// `value.slice(1)`: an empty or one-char string yields `""`.
fn slice_from_one(value: &str) -> &str {
    if value.len() > 1 { &value[1..] } else { "" }
}

fn slice_from(value: &str, index: usize) -> &str {
    if value.len() > index {
        &value[index..]
    } else {
        ""
    }
}

/// Midpoint of two digit strings interpreted as fractions in (0, 1).
/// `""` stands for the open bound on either side. `None` when a >= b.
fn pin_order_midpoint(a: &str, b: &str) -> Option<String> {
    if !b.is_empty() && a >= b {
        return None;
    }
    if !b.is_empty() {
        let a_bytes = a.as_bytes();
        let b_bytes = b.as_bytes();
        let mut n = 0usize;
        while n < b_bytes.len() {
            let a_char = if n < a_bytes.len() { a_bytes[n] } else { b'a' };
            if a_char != b_bytes[n] {
                break;
            }
            n += 1;
        }
        if n > 0 {
            let tail = pin_order_midpoint(slice_from(a, n), &b[n..])?;
            return Some(format!("{}{tail}", &b[..n]));
        }
    }
    let digit_a = if a.is_empty() {
        0
    } else {
        digit_index(a.as_bytes()[0])
    };
    let digit_b = if b.is_empty() {
        PIN_ORDER_DIGITS.len()
    } else {
        digit_index(b.as_bytes()[0])
    };
    if digit_b > digit_a + 1 {
        return Some(digit_at((digit_a + digit_b).div_ceil(2)).to_string());
    }
    if b.len() > 1 {
        return Some(char::from(b.as_bytes()[0]).to_string());
    }
    let tail = pin_order_midpoint(slice_from_one(a), "")?;
    Some(format!("{}{tail}", digit_at(digit_a)))
}

/// A key strictly between the two neighbors; `None` bounds mean "top of the block" /
/// "bottom of the keyed run". `None` when a given key is corrupt or the bounds are out of
/// order.
pub fn pin_order_key_between(before: Option<&str>, after: Option<&str>) -> Option<String> {
    let a = before.unwrap_or("");
    let b = after.unwrap_or("");
    if !a.is_empty() && !is_valid_pin_order_key(a) {
        return None;
    }
    if !b.is_empty() && !is_valid_pin_order_key(b) {
        return None;
    }
    if !b.is_empty() && a >= b {
        return None;
    }
    let tier = LEADING_ORDER_TIER;
    if let Some(b_rest) = b.strip_prefix(tier) {
        let middle = pin_order_midpoint(slice_from(a, tier.len()), b_rest)?;
        return Some(format!("{tier}{middle}"));
    }
    if let Some(a_rest) = a.strip_prefix(tier) {
        let middle = pin_order_midpoint(a_rest, "")?;
        return Some(format!("{tier}{middle}"));
    }
    pin_order_midpoint(a, b)
}

/// A key before the smallest non-`None` key, or a fresh key when there is none. `None` when
/// the smallest key is corrupt.
pub fn top_of_pinned_run_order_key<'a>(
    existing_keys: impl IntoIterator<Item = Option<&'a str>>,
) -> Option<String> {
    let mut first_key: Option<&str> = None;
    for key in existing_keys {
        let Some(key) = key else {
            continue;
        };
        let lower = match first_key {
            None => true,
            Some(current) => key.encode_utf16().cmp(current.encode_utf16()).is_lt(),
        };
        if lower {
            first_key = Some(key);
        }
    }
    pin_order_key_between(None, first_key)
}

/// `count` sorted, unique keys spread over the key space.
pub fn generate_spread_pin_order_keys(count: usize) -> Vec<String> {
    let mut width = 2usize;
    let mut space: u64 = 26 * 26;
    let count_u64 = count as u64;
    while space <= count_u64.saturating_add(1).saturating_mul(2) {
        width += 1;
        space = space.saturating_mul(26);
    }
    let step = space as f64 / (count as f64 + 1.0);
    let mut keys = Vec::with_capacity(count);
    for index in 0..count {
        let mut value = (step * (index + 1) as f64).round() as u64;
        if value.is_multiple_of(26) {
            value += 1;
        }
        let mut chars = vec!['a'; width];
        for slot in (0..width).rev() {
            chars[slot] = digit_at((value % 26) as usize);
            value /= 26;
        }
        keys.push(chars.into_iter().collect());
    }
    keys
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;

    use super::{
        LEADING_ORDER_TIER, generate_spread_pin_order_keys, pin_order_key_between,
        top_of_pinned_run_order_key,
    };

    #[test]
    fn leading_order_tier_is_zero() {
        assert_eq!(LEADING_ORDER_TIER, "0");
    }

    #[test]
    fn pin_order_key_between_cases() {
        let cases: &[(Option<&str>, Option<&str>, Option<&str>)] = &[
            (None, None, Some("n")),
            (None, Some("n"), Some("h")),
            (Some("n"), None, Some("u")),
            (Some("f"), Some("t"), Some("m")),
            (Some("a"), Some("b"), None),
            (Some("az"), Some("b"), Some("azn")),
            (Some("b"), Some("bb"), Some("ban")),
            (Some("m"), Some("n"), Some("mn")),
            (Some("y"), Some("z"), Some("yn")),
            (Some("z"), None, Some("zn")),
            (None, Some("b"), Some("an")),
            (None, Some("ab"), Some("aan")),
            (Some("t"), Some("f"), None),
            (Some("f"), Some("f"), None),
            (Some("fa"), Some("t"), None),
            (Some("F"), Some("t"), None),
            (Some("0n"), None, Some("0u")),
            (None, Some("0n"), Some("0h")),
            (Some("0b"), Some("0c"), Some("0bn")),
            (Some("0n"), Some("b"), Some("0u")),
            (None, Some("0b"), Some("0an")),
            (Some("0"), None, None),
            (Some(""), Some("t"), Some("k")),
            (Some("abc"), Some("abd"), Some("abcn")),
            (Some("n"), Some("nb"), Some("nan")),
        ];
        for (before, after, expected) in cases {
            let actual = pin_order_key_between(*before, *after);
            assert_eq!(
                actual.as_deref(),
                *expected,
                "before {before:?} after {after:?}"
            );
        }
    }

    #[test]
    fn top_of_pinned_run_cases() {
        assert_eq!(top_of_pinned_run_order_key([]), Some("n".to_string()));
        assert_eq!(
            top_of_pinned_run_order_key([None, Some("t"), None, Some("f")]),
            Some("d".to_string())
        );
        assert_eq!(top_of_pinned_run_order_key([Some("fa")]), None);
    }

    #[test]
    fn generate_spread_cases() {
        assert_eq!(generate_spread_pin_order_keys(0), Vec::<String>::new());
        assert_eq!(generate_spread_pin_order_keys(1), vec!["nb"]);
        assert_eq!(generate_spread_pin_order_keys(2), vec!["ir", "rj"]);
        assert_eq!(generate_spread_pin_order_keys(3), vec!["gn", "nb", "tn"]);

        let five = generate_spread_pin_order_keys(5);
        assert_eq!(five.len(), 5);
        assert_eq!(&five[..4], &["ej", "ir", "nb", "rj"]);
        assert_eq!(&five[five.len() - 2..], &["rj", "vr"]);

        let twenty_five = generate_spread_pin_order_keys(25);
        assert_eq!(twenty_five.len(), 25);
        assert_eq!(&twenty_five[..4], &["bb", "cb", "db", "eb"]);
        assert_eq!(&twenty_five[twenty_five.len() - 2..], &["yb", "zb"]);

        let six_fifty = generate_spread_pin_order_keys(650);
        assert_eq!(six_fifty.len(), 650);
        assert_eq!(&six_fifty[..4], &["abb", "acc", "add", "aee"]);
        assert_eq!(&six_fifty[six_fifty.len() - 2..], &["zxy", "zyz"]);

        for count in [675, 676] {
            let keys = generate_spread_pin_order_keys(count);
            assert_eq!(keys.len(), count);
            assert_eq!(&keys[..4], &["abb", "acb", "adb", "aeb"]);
            assert_eq!(&keys[keys.len() - 2..], &["zyb", "zzb"]);
        }
    }

    #[test]
    fn generated_keys_are_sorted_unique_and_midpoints_fit_between() {
        for count in [0usize, 1, 650, 675, 676, 1001, 2000] {
            let keys = generate_spread_pin_order_keys(count);
            assert_eq!(keys.len(), count);
            let unique: BTreeSet<&String> = keys.iter().collect();
            assert_eq!(unique.len(), count, "count {count} keys are unique");
            for pair in keys.windows(2) {
                assert!(pair[0] < pair[1], "count {count} sorted: {pair:?}");
            }
            for key in &keys {
                let last = key.chars().last().expect("generated keys are non-empty");
                assert!(
                    ('b'..='z').contains(&last),
                    "count {count} key {key:?} ends with {last:?}"
                );
            }
            for (index, key) in keys.iter().enumerate() {
                let previous = if index == 0 {
                    None
                } else {
                    Some(keys[index - 1].as_str())
                };
                let middle = pin_order_key_between(previous, Some(key.as_str()))
                    .expect("a midpoint exists between generated neighbors");
                assert!(
                    middle.as_str() < key.as_str(),
                    "count {count} {middle:?} < {key:?}"
                );
                if let Some(previous) = previous {
                    assert!(
                        middle.as_str() > previous,
                        "count {count} {middle:?} > {previous:?}"
                    );
                }
            }
        }
    }
}
