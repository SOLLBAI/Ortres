# `collation.en`

Node's `localeCompare` order under an English collation locale, for
`rust/crates/ortres-fs/tests/collation_golden_en.rs` and `ortres_fs::collation`.

```sh
node rust/fixtures/golden/collation.en/record.mts > rust/fixtures/golden/collation.en/node.ndjson
```

`record.mts` builds a fixed word list (ASCII and Latin file and ref names, case and accent
pairs, numbers, random ASCII and Latin names, random strings across many scripts, Han
ideographs, code points assigned in only one of Unicode 17 and 18, and every code point of
`ortres_fs::collation::PROVEN`) and sorts it with `new Intl.Collator("en")` and
`new Intl.Collator("en-US")`, which must agree.

The committed file was recorded with Node 24.21.0 (ICU 78.3, CLDR 48, Unicode 17) on a
machine whose default collation locale is `en-US`.

icu4x 2.4 (CLDR 49, Unicode 18) disagrees with it on several hundred adjacent pairs, every
one with a Han ideograph or a code point outside `PROVEN`; `ortres_fs::collation::sortable`
refuses those words, so ortresd hands such requests back to Node. On what it keeps, there
are no mismatches.
