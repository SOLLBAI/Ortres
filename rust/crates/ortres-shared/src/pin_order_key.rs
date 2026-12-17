const PIN_ORDER_DIGITS: &str = "abcdefghijklmnopqrstuvwxyz";
/// Prefix of a tier that sorts before every plain key (see `activeThreadSortKey`).
pub const LEADING_ORDER_TIER: &str = "0";

fn char_at(text: &str, char_index: usize) -> Option<char> {
    match text.get(char_index..) {
        Some(rest) => rest.chars().next(),
        None => None,
    }
}

fn slice_from(text: &str, char_index: usize) -> &str {
    text.get(char_index..).unwrap_or_default()
}

fn take_prefix(text: &str, char_count: usize) -> &str {
    match text.get(..char_count) {
        Some(prefix) => prefix,
        None => text,
    }
}

fn digit_index(digit: char) -> Option<i32> {
    for (index, candidate) in PIN_ORDER_DIGITS.chars().enumerate() {
        if candidate == digit {
            return Some(index as i32);
        }
    }
    None
}

fn digit_at(index: i32) -> Option<char> {
    if index < 0 {
        return None;
    }
    PIN_ORDER_DIGITS.chars().nth(index as usize)
}

fn is_valid_pin_order_key(key: &str) -> bool {
    let key = match key.strip_prefix(LEADING_ORDER_TIER) {
        Some(rest) => rest,
        None => key,
    };
    if key.is_empty() {
        return false;
    }
    if !key
        .chars()
        .all(|character| PIN_ORDER_DIGITS.contains(character))
    {
        return false;
    }
    // A trailing minimum digit would leave no room to sort a key immediately
    // before this one; generators never produce it, so treat it as corrupt.
    !key.ends_with('a')
}

/// Midpoint of two digit strings interpreted as fractions in (0, 1).
/// `""` stands for the open bound on either side. Returns `None` instead of throwing
/// when `a` and `b` are out of order.
fn pin_order_midpoint(a: &str, b: &str) -> Option<String> {
    if !b.is_empty() && a >= b {
        return None;
    }
    if !b.is_empty() {
        let mut n = 0usize;
        loop {
            let a_digit = char_at(a, n).unwrap_or('a');
            let b_digit = char_at(b, n);
            if Some(a_digit) == b_digit {
                n += 1;
            } else {
                break;
            }
        }
        if n > 0 {
            let rest = pin_order_midpoint(slice_from(a, n), slice_from(b, n))?;
            return Some(format!("{}{}", take_prefix(b, n), rest));
        }
    }
    let digit_a = if a.is_empty() {
        0
    } else {
        digit_index(char_at(a, 0)?)?
    };
    let digit_b = if b.is_empty() {
        26
    } else {
        digit_index(char_at(b, 0)?)?
    };
    if digit_b - digit_a > 1 {
        let middle = (((digit_a + digit_b) as f64) / 2.0 + 0.5).floor() as i32;
        return Some(digit_at(middle)?.to_string());
    }
    if b.chars().count() > 1 {
        return Some(char_at(b, 0)?.to_string());
    }
    let first = digit_at(digit_a)?;
    let rest = pin_order_midpoint(slice_from(a, 1), "")?;
    Some(format!("{first}{rest}"))
}

/// Key that sorts strictly between two neighbors; `None` bounds mean "top of the pinned block" /
/// "bottom of the keyed run". Returns `None` when existing keys are corrupt or out of order.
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
    if b.starts_with(tier) {
        let midpoint = pin_order_midpoint(slice_from(a, tier.len()), slice_from(b, tier.len()))?;
        return Some(format!("{tier}{midpoint}"));
    }
    if a.starts_with(tier) {
        let midpoint = pin_order_midpoint(slice_from(a, tier.len()), "")?;
        return Some(format!("{tier}{midpoint}"));
    }
    pin_order_midpoint(a, b)
}

/// Key for a newly pinned thread at the top of the pinned run: before the smallest existing key,
/// or a fresh key when there is none. `None` when the smallest key is corrupt.
pub fn top_of_pinned_run_order_key<'a>(
    existing_keys: impl IntoIterator<Item = Option<&'a str>>,
) -> Option<String> {
    let mut first_key: Option<&str> = None;
    for key in existing_keys {
        let Some(key) = key else {
            continue;
        };
        if first_key.is_none_or(|first| key < first) {
            first_key = Some(key);
        }
    }
    pin_order_key_between(None, first_key)
}

pub fn generate_spread_pin_order_keys(count: usize) -> Vec<String> {
    let mut width: u32 = 2;
    let mut space = 26_f64.powi(width as i32);
    while space <= (count as f64 + 1.0) * 2.0 {
        width += 1;
        space *= 26.0;
    }
    let step = space / (count as f64 + 1.0);
    let mut keys = Vec::with_capacity(count);
    for i in 0..count {
        let mut value = (step * (i as f64 + 1.0) + 0.5).floor();
        if value % 26.0 == 0.0 {
            value += 1.0;
        }
        let mut key = String::new();
        for _ in 0..width {
            let digit = (value % 26.0) as usize;
            let character = PIN_ORDER_DIGITS.chars().nth(digit).unwrap_or('a');
            let mut next = String::with_capacity(key.len() + 1);
            next.push(character);
            next.push_str(&key);
            key = next;
            value = (value / 26.0).floor();
        }
        keys.push(key);
    }
    keys
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn between_row(before: Option<&str>, after: Option<&str>, expected: Option<&str>) {
        assert_eq!(
            pin_order_key_between(before, after),
            expected.map(str::to_owned),
            "between({before:?}, {after:?})"
        );
    }

    #[test]
    fn key_between_table() {
        between_row(None, None, Some("n"));
        between_row(Some("m"), None, Some("t"));
        between_row(None, Some("m"), Some("g"));
        between_row(Some("a"), Some("b"), None);
        between_row(Some("m"), Some("n"), Some("mn"));
        between_row(Some("mz"), None, Some("t"));
        between_row(None, Some("b"), Some("an"));
        between_row(None, Some("ab"), Some("aan"));
        between_row(Some("0m"), None, Some("0t"));
        between_row(None, Some("0m"), Some("0g"));
        between_row(Some("m"), Some("0a"), None);
        between_row(Some("n"), Some("m"), None);
        between_row(Some("m"), Some("m"), None);
        between_row(Some("ma"), None, None);
        between_row(Some("A"), None, None);
        between_row(None, Some("ba"), None);
        between_row(Some("abc"), Some("abd"), Some("abcn"));
        between_row(Some("az"), Some("b"), Some("azn"));
        between_row(Some("0"), Some("m"), None);
        between_row(Some("m"), Some("0b"), None);
        between_row(Some("0b"), Some("0c"), Some("0bn"));
        between_row(Some("0az"), Some("0b"), Some("0azn"));
    }

    #[test]
    fn top_of_pinned_run_table() {
        assert_eq!(
            top_of_pinned_run_order_key(std::iter::empty::<Option<&str>>()),
            Some("n".to_owned())
        );
        assert_eq!(
            top_of_pinned_run_order_key([None, Some("n"), None, Some("m")]),
            Some("g".to_owned())
        );
        assert_eq!(top_of_pinned_run_order_key([Some("ba")]), None);
        assert_eq!(
            top_of_pinned_run_order_key([Some("za"), Some("0b")]),
            Some("0an".to_owned())
        );
        assert_eq!(top_of_pinned_run_order_key([Some("a")]), None);
    }

    #[test]
    fn spreads_pin_order_keys() {
        assert_eq!(generate_spread_pin_order_keys(0), Vec::<String>::new());
        assert_eq!(generate_spread_pin_order_keys(1), vec!["nb".to_owned()]);
        assert_eq!(
            generate_spread_pin_order_keys(2),
            vec!["ir".to_owned(), "rj".to_owned()]
        );
        assert_eq!(
            generate_spread_pin_order_keys(3),
            vec!["gn".to_owned(), "nb".to_owned(), "tn".to_owned()]
        );
        assert_eq!(
            generate_spread_pin_order_keys(5),
            vec![
                "ej".to_owned(),
                "ir".to_owned(),
                "nb".to_owned(),
                "rj".to_owned(),
                "vr".to_owned()
            ]
        );
        assert_eq!(
            generate_spread_pin_order_keys(10),
            vec![
                "cj".to_owned(),
                "et".to_owned(),
                "hc".to_owned(),
                "jm".to_owned(),
                "lv".to_owned(),
                "of".to_owned(),
                "qo".to_owned(),
                "sy".to_owned(),
                "vh".to_owned(),
                "xr".to_owned()
            ]
        );
        for count in [337, 338] {
            let keys = generate_spread_pin_order_keys(count);
            assert_eq!(keys.len(), count);
            assert_eq!(keys.first().map(String::as_str), Some("acb"));
            assert_eq!(keys.get(1).map(String::as_str), Some("aeb"));
            assert_eq!(keys.last().map(String::as_str), Some("zyb"));
        }
        let keys = generate_spread_pin_order_keys(1000);
        assert_eq!(keys.len(), 1000);
        assert_eq!(keys.first().map(String::as_str), Some("aas"));
        assert_eq!(keys.get(1).map(String::as_str), Some("abj"));
        assert_eq!(keys.last().map(String::as_str), Some("zzi"));
        for pair in keys.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{} should sort before {}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(LEADING_ORDER_TIER, "0");
    }
}
