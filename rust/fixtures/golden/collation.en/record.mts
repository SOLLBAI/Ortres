// Records how Node's `localeCompare` orders a word list under an English collation locale,
// for `rust/crates/ortres-fs/tests/collation_golden_en.rs`.
//
//   node rust/fixtures/golden/collation.en/record.mts > rust/fixtures/golden/collation.en/node.ndjson
//
// Same shape as `collation.vi/record.mts`: a header line describing the runtime, then
// `{"cmp":"<"|"=","s":...}` for the words in Node's order, `cmp` comparing each word to the
// one before it. The list mixes what Rust answers for (Latin file and ref names, every code
// point of `ortres_fs::collation::PROVEN`) with what it must leave to Node (Han ideographs,
// code points assigned in only one of Unicode 17 and 18), so the test can show both that
// the guard is needed and that what it lets through matches.

const LOCALES = ["en", "en-US"];

// A fixed PRNG so the list is the same on every run (mulberry32).
let seed = 0x5eed_e17;
function random(): number {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = seed;
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}
const pick = <T,>(items: readonly T[]): T => items[Math.floor(random() * items.length)]!;

const words = new Set<string>();
const add = (word: string) => {
  words.add(word);
};

// File and ref names like the methods sort.
const STEMS = ["README", "readme", "Readme", "src", "Src", "main", "master", "develop",
  "feature/login", "feature/Login", "fix/bug-12", "fix/bug-2", "release/v1.2", "release/v1.10",
  "origin/main", "origin/HEAD", "upstream/main", "index", "Index", "a", "A", "b", "B", "z", "Z",
  "_private", "-dash", ".hidden", "~tilde", "file", "File", "FILE", "file name", "file_name",
  "file-name", "filename", "café", "Café", "cafe", "CAFE", "naïve", "naive", "résumé", "resume",
  "Ångström", "angstrom", "Straße", "strasse", "Œuvre", "oeuvre", "ﬁle", "Ｆｉｌｅ", "ñandú",
  "Ærø", "dữ liệu", "đường", "Москва", "москва", "Αθήνα", "ひらがな", "カタカナ", "한국어",
  "😀 smile", "👍🏽", "1", "01", "10", "2", "v2", "v10", "test1", "test10", "test2", "τ", "∑"];
const EXTENSIONS = ["", ".ts", ".tsx", ".md", ".MD", ".json", ".rs", ".txt", ".png", ".PNG",
  ".d.ts", ".test.ts"];
for (const stem of STEMS) {
  for (const extension of EXTENSIONS) {
    add(stem + extension);
  }
  add("." + stem);
  add("src/" + stem + "/index.ts");
  add("docs/" + stem);
  add(stem + " (1)");
  add(stem + " (10)");
  add(stem + " 2");
  add(stem.toUpperCase());
  add(stem.toLowerCase());
  add(stem.normalize("NFD"));
}
for (let n = 0; n <= 120; n += 1) {
  add(`file${n}`);
  add(`file ${n}.txt`);
  add(String(n));
}
add("");
add(" ");
add("  ");
add("\t");
add("\u200b");

// Random ASCII and Latin names: the common case, which must still be answered.
const LATIN = [..."abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
  ..."-_./ ()[]{}@#$%&+=,;'!~^`", "é", "è", "ê", "ë", "à", "á", "â", "ä", "å", "æ", "ç", "ñ",
  "ö", "ø", "ü", "ß", "œ", "ı", "İ", "ð", "þ", "É", "Ä", "Ö", "Ü", "Ø", "\u0301", "\u0308"];
for (let i = 0; i < 8000; i += 1) {
  const length = 1 + Math.floor(random() * 10);
  let word = "";
  for (let j = 0; j < length; j += 1) {
    word += pick(LATIN);
  }
  add(word);
}

// Random strings across many scripts, including the ones icu4x orders differently.
const SCRIPTS = [...LATIN, "А", "я", "α", "Ω", "あ", "ア", "한", "ㄱ", "😀", "🫨", "🪉", "𝔸",
  "中", "文", "一", "丁", "漢", "字", "㐀", "𠀀", "𪜀", "𫝀", "𬺰", "𰀀", "𲎰", "龥", "鿿", "\u{31350}",
  "\u0557", "\u0b52", "\u0b53", "\u1ab0", "\u1acf", "\u2073", "\u20c1", "\u{12000}", "\u{1fae9}",
  "\u{1fa8a}", "\u{16ff2}", "\u0627", "\u05d0", "\u0915", "\u0e01", "\u10d0", "\u0531"];
for (let i = 0; i < 12000; i += 1) {
  const length = 1 + Math.floor(random() * 6);
  let word = "";
  for (let j = 0; j < length; j += 1) {
    word += pick(SCRIPTS);
  }
  add(word);
}

// Han ideographs alone, from the unified block and its extensions.
for (const [first, last, step] of [[0x4e00, 0x9fff, 41], [0x3400, 0x4dbf, 23],
  [0x20000, 0x2a6df, 397], [0x2a700, 0x2ebef, 211], [0x30000, 0x323af, 97]]) {
  for (let code = first!; code <= last!; code += step!) {
    add(String.fromCodePoint(code));
  }
}

// Every code point of the ranges `ortres_fs::collation` answers for (`PROVEN`), alone.
const PROVEN: [number, number][] = [[0x0, 0x52f], [0x1e00, 0x1eff], [0x2000, 0x206f],
  [0x20a0, 0x20bf], [0x2100, 0x23ff], [0x2460, 0x27bf], [0x3000, 0x3004], [0x3008, 0x3020],
  [0x3030, 0x3037], [0x303c, 0x30ff], [0xac00, 0xd7a3], [0xff00, 0xffef],
  [0x1f300, 0x1f64f], [0x1f900, 0x1f9ff]];
for (const [first, last] of PROVEN) {
  for (let code = first; code <= last; code += 1) {
    add(String.fromCodePoint(code));
  }
}

const list = [...words];
const results = LOCALES.map(locale => {
  const collator = new Intl.Collator(locale);
  return { collator, resolved: collator.resolvedOptions(), sorted: list.toSorted(collator.compare) };
});
const [first, ...rest] = results;
for (const other of rest) {
  if (other.sorted.some((word, index) => word !== first!.sorted[index])) {
    throw new Error(`${LOCALES[0]} and ${other.resolved.locale} sort differently`);
  }
}
const lines = [
  JSON.stringify({
    locales: LOCALES,
    resolved: first!.resolved,
    node: process.versions.node,
    electron: process.versions.electron ?? null,
    icu: process.versions.icu,
    cldr: process.versions.cldr,
    unicode: process.versions.unicode,
    count: list.length,
  }),
];
first!.sorted.forEach((word, index) => {
  const cmp = index === 0 ? null : first!.collator.compare(first!.sorted[index - 1]!, word);
  lines.push(JSON.stringify({ cmp: cmp === null ? null : cmp < 0 ? "<" : "=", s: word }));
  if (cmp !== null && cmp > 0) {
    throw new Error("not sorted");
  }
});
process.stdout.write(lines.join("\n") + "\n");
