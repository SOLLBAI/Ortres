// Records how Node's `localeCompare` orders an adversarial word list under a Vietnamese
// collation locale, for `rust/crates/ortres-fs/tests/collation_golden.rs`.
//
//   node rust/fixtures/golden/collation.vi/record.mts > rust/fixtures/golden/collation.vi/node.ndjson
//
// `a.localeCompare(b)` with no arguments is `new Intl.Collator().compare(a, b)` under the
// process locale, so the default options are used here. The first line describes the
// runtime; every other line is `{"cmp":"<"|"=","s":...}`: the words in Node's order, with
// `cmp` comparing each to the one before (the first has `null`). As the collator is a total
// preorder, matching every adjacent pair matches every pair.

const LOCALES = ["vi", "vi-VN"];

// A fixed PRNG so the list is the same on every run (mulberry32).
let seed = 0x0c0ffee;
function random(): number {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = seed;
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}
const pick = <T,>(items: readonly T[]): T => items[Math.floor(random() * items.length)]!;

const TONES = ["", "\u0300", "\u0301", "\u0309", "\u0303", "\u0323"];
const VOWELS = ["a", "ă", "â", "e", "ê", "i", "o", "ô", "ơ", "u", "ư", "y"];
const INITIALS = ["", "b", "c", "ch", "d", "đ", "g", "gh", "gi", "h", "k", "kh", "l", "m",
  "n", "ng", "ngh", "nh", "p", "ph", "q", "qu", "r", "s", "t", "th", "tr", "v", "x"];
const NUCLEI = ["a", "ă", "â", "e", "ê", "i", "o", "ô", "ơ", "u", "ư", "y", "ai", "ao", "au",
  "ay", "âu", "ây", "eo", "êu", "ia", "iê", "iu", "oa", "oă", "oe", "oi", "ôi", "ơi", "ua",
  "uâ", "uê", "ui", "uô", "uơ", "uy", "ưa", "ưi", "ươ", "ưu", "yê", "uyê", "ươi", "ươu", "oai"];
const FINALS = ["", "c", "ch", "m", "n", "ng", "nh", "p", "t", "i", "o", "u", "y"];
const OTHER = ["0", "1", "2", "9", "10", "02", "-", "_", ".", " ", "~", "$", "@", "#", "/",
  "\\", "(", ")", "[", "]", "'", "\"", ",", "+", "=", "&", "!", "%", "^", "`", "{", "}",
  "\t", "\u00a0", "\u200b", "\u00ad", "é", "è", "ñ", "ü", "ç", "ß", "ø", "å", "æ", "œ",
  "ı", "İ", "ð", "þ", "ĳ", "ﬁ", "²", "½", "Ⅻ", "①", "ａ", "Ａ", "А", "а", "я", "α", "Ω",
  "中", "文", "あ", "ア", "한", "ㄱ", "😀", "👍🏽", "𝔸", "\u0302", "\u0306", "\u031b",
  "\u0300", "\u0301", "\u0309", "\u0303", "\u0323", "x", "z", "w", "f", "j", "A", "Z"];

const words = new Set<string>();
const add = (word: string) => {
  words.add(word);
};

// Every vowel with every tone, alone, composed and decomposed, in both cases.
for (const vowel of [...VOWELS, "đ", "d"]) {
  for (const tone of TONES) {
    for (const base of [vowel, vowel.toUpperCase()]) {
      const plain = base + tone;
      add(plain.normalize("NFC"));
      add(plain.normalize("NFD"));
      add(plain.normalize("NFC") + "a");
      add("a" + plain.normalize("NFC"));
      add(plain.normalize("NFD") + "b");
    }
  }
}
// Tone marks in both orders around the vowel's own diacritic, which NFD reorders.
for (const vowel of ["a\u0306", "a\u0302", "o\u031b", "u\u031b", "e\u0302", "o\u0302"]) {
  for (const tone of TONES.slice(1)) {
    add(vowel + tone);
    add(vowel[0] + tone + vowel.slice(1));
  }
}
// Syllables: initials, nuclei with every tone on the main vowel, finals.
for (const initial of INITIALS) {
  for (const nucleus of NUCLEI) {
    for (const tone of TONES) {
      const final = pick(FINALS);
      const toned = (nucleus + tone).normalize("NFC");
      add(initial + toned + final);
      if (random() < 0.3) {
        add((initial + toned + final).toUpperCase());
      }
      if (random() < 0.3) {
        const word = initial + toned + final;
        add(word.charAt(0).toUpperCase() + word.slice(1));
      }
    }
  }
}
// Case pairs and identical-after-folding pairs.
for (const word of ["đường", "Đường", "ĐƯỜNG", "duong", "Duong", "DUONG", "đuong", "dương",
  "Việt Nam", "viet nam", "VIỆT NAM", "Viet Nam", "việt-nam", "việt_nam", "việtnam",
  "Hà Nội", "ha noi", "Ha Noi", "hà nội", "Hà Nôi", "Hả Nội", "Hạ Nội"]) {
  add(word);
  add(word.normalize("NFD"));
}
// File and ref names like the methods sort.
const STEMS = ["Báo cáo", "báo_cáo", "bao-cao", "ảnh", "Ảnh", "anh", "tài liệu", "Tài-liệu",
  "src", "main", "feature/đăng-nhập", "fix/lỗi", "release/v1.2", "origin/main", "README",
  "readme", "index", "đề_xuất", "Đề xuất", "hợp đồng", "hop dong", "ghi-chú", "file", "File",
  "dữ liệu", "du lieu", "ứng dụng", "ưu tiên", "ơn", "ân", "ăn", "an", "ấn", "ẩn", "ẫn", "ậ"];
const EXTENSIONS = ["", ".ts", ".tsx", ".md", ".docx", ".png", ".PNG", ".json", ".rs", ".txt"];
for (const stem of STEMS) {
  for (const extension of EXTENSIONS) {
    add(stem + extension);
  }
  add("." + stem);
  add("src/" + stem + "/index.ts");
  add("tài liệu/" + stem);
  add(stem + " (1)");
  add(stem + " (10)");
  add(stem + " 2");
  add(stem + "2");
  add(stem + "10");
}
for (let n = 0; n <= 120; n += 1) {
  add(`file${n}`);
  add(`tệp ${n}.txt`);
  add(String(n));
}
add("");
add(" ");
add("  ");
add("\u200b");
// Random strings from everything above.
const ALPHABET = [...VOWELS.flatMap(v => TONES.map(t => (v + t).normalize("NFC"))),
  ...VOWELS.map(v => v.toUpperCase()), "đ", "Đ", "d", "D", "b", "c", "g", "h", "k", "l",
  "m", "n", "p", "q", "r", "s", "t", "v", ...OTHER, ...TONES.slice(1)];
for (let i = 0; i < 4000; i += 1) {
  const length = 1 + Math.floor(random() * 8);
  let word = "";
  for (let j = 0; j < length; j += 1) {
    word += pick(ALPHABET);
  }
  add(word);
  if (random() < 0.2) {
    add(word.normalize("NFD"));
  }
}

// Every code point of the ranges `ortres_fs::collation` answers for under Vietnamese
// (`VIETNAMESE_PROVEN`), alone.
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
