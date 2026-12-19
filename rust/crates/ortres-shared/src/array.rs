/// `Array.ts`: `copySorted`. A missing comparator uses JavaScript's default UTF-16 string order.
#[allow(clippy::type_complexity)]
pub fn copy_sorted<T: Clone + ToString>(
    values: &[T],
    compare_fn: Option<&dyn Fn(&T, &T) -> std::cmp::Ordering>,
) -> Vec<T> {
    let mut copy = values.to_vec();
    match compare_fn {
        Some(compare_fn) => copy.sort_by(compare_fn),
        None => copy.sort_by(|left, right| {
            left.to_string()
                .encode_utf16()
                .cmp(right.to_string().encode_utf16())
        }),
    }
    copy
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn copies_and_sorts_without_mutating_the_input() {
        let values = vec!["b", "A", "a"];
        assert_eq!(copy_sorted(&values, None), ["A", "a", "b"]);
        assert_eq!(values, ["b", "A", "a"]);
        let descending = |left: &&str, right: &&str| -> Ordering { right.cmp(left) };
        assert_eq!(copy_sorted(&values, Some(&descending)), ["b", "a", "A"]);
        let empty: Vec<i32> = Vec::new();
        assert_eq!(copy_sorted(&empty, None), empty);
    }
}
