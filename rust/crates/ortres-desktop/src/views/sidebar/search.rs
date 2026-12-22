//! Ranks thread titles and branches against the search box. Accents fold as in
//! `shared/paletteSearch.ts` (`foldInPlace`); each word scores with `searchRanking`.

use icu_normalizer::DecomposingNormalizerBorrowed;
use ortres_client::search_ranking::{QueryMatchInput, normalize_search_query, score_query_match};

/// Case and accents folded one character at a time.
pub fn fold(text: &str) -> String {
    let nfkd = DecomposingNormalizerBorrowed::new_nfkd();
    let mut folded = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii() {
            folded.push(character);
            continue;
        }
        let mut utf8 = [0; 4];
        let decomposed = nfkd.normalize(character.encode_utf8(&mut utf8));
        let base: String = decomposed
            .chars()
            // Combining diacritical marks: what Latin and Vietnamese accents decompose to.
            .filter(|mark| !('\u{0300}'..='\u{036f}').contains(mark))
            .flat_map(char::to_lowercase)
            .map(|c| match c {
                'ς' => 'σ',
                '‘' | '’' => '\'',
                c => c,
            })
            .collect();
        if base.encode_utf16().count() == character.len_utf16() {
            folded.push_str(&base);
        } else {
            folded.push(character);
        }
    }
    folded.to_lowercase()
}

/// The query as it is matched; empty when there is nothing to search for.
pub fn fold_query(query: &str) -> String {
    fold(&normalize_search_query(query))
}

fn score_word(value: &str, word: &str) -> Option<i64> {
    score_query_match(&QueryMatchInput {
        value,
        query: word,
        exact_base: 0,
        prefix_base: Some(10),
        boundary_base: Some(20),
        includes_base: Some(30),
        fuzzy_base: None,
        boundary_markers: None,
        ignore_position: false,
    })
}

/// Lower is better; `None` unless every word of `query` is in the title or the branch.
pub fn score(title: &str, branch: Option<&str>, query: &str) -> Option<i64> {
    let title = fold(title);
    let branch = branch.map(fold);
    query
        .split_whitespace()
        .map(|word| {
            score_word(&title, word).or_else(|| {
                // A branch hit ranks below any title hit.
                score_word(branch.as_deref()?, word).map(|score| score + 1_000)
            })
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_vietnamese_accents_and_case() {
        assert_eq!(fold("Sửa Lỗi Đăng Nhập"), "sua loi đang nhap");
        assert!(score("Sửa lỗi đăng nhập", None, &fold_query("  LOI  nhap ")).is_some());
        assert!(score("Sửa lỗi đăng nhập", None, &fold_query("lỗi")).is_some());
    }

    #[test]
    fn needs_every_word_and_ranks_titles_over_branches() {
        let query = fold_query("side bar");
        assert!(score("side panel", None, &query).is_none());
        let title = score("side bar", None, &query);
        let branch = score("other", Some("feat/side-bar"), &query);
        assert!(title.is_some() && branch.is_some() && title < branch);
    }
}
