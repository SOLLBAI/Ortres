# `collation.vi`

Node's `localeCompare` order under a Vietnamese collation locale, for
`rust/crates/ortres-fs/tests/collation_golden.rs` and `ortres_fs::collation`.

```sh
node rust/fixtures/golden/collation.vi/record.mts > rust/fixtures/golden/collation.vi/node.ndjson
```

`record.mts` builds a fixed word list (every vowel with every tone, composed and decomposed,
both cases, đ/Đ, syllables, case and folding pairs, file and ref names, numbers,
punctuation, random mixes, and every code point of the ranges Rust answers for) and sorts it
with `new Intl.Collator("vi")` and `new Intl.Collator("vi-VN")`, which must agree.

The committed file was recorded with Node 24.21.0 (ICU 78.3, CLDR 48). Electron 44.10.1
(`ELECTRON_RUN_AS_NODE=1`, ICU 78.2) writes the same lines.

Outside the proven ranges the two runtimes and icu4x 2.4 (CLDR 49) disagree: Han
ideographs are ordered differently by ICU 78.3, ICU 78.2 and icu4x, as are code points
assigned in only one Unicode version. `ortres_fs::collation::sortable` leaves those to Node.
