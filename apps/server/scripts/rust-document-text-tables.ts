// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Writes the tables that ortresd decodes RTF and EPUB with, taken from this Node.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { characterEntities } from "character-entities";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-document-text-tables.ts <folder>");

const SINGLE_BYTE = [
  "windows-1250",
  "windows-1251",
  "windows-1252",
  "windows-1253",
  "windows-1254",
  "windows-1255",
  "windows-1256",
  "windows-1257",
  "windows-1258",
  "windows-874",
  "ibm866",
  "macintosh",
];
const DOUBLE_BYTE = ["shift_jis", "gbk", "euc-kr", "big5"];
/** Only the first byte is invalid: the second one is read again. */
const FIRST_INVALID = "\0";

const range = (from: number, to: number) =>
  Array.from({ length: to - from + 1 }, (_, index) => from + index);

type Decoder = InstanceType<typeof TextDecoder>;

const singles = (decoder: Decoder) =>
  range(0x80, 0xff)
    .map((byte) => decoder.decode(Uint8Array.of(byte)))
    .join("");

const pair = (decoder: Decoder, first: number, second: number) => {
  const text = decoder.decode(Uint8Array.of(first, second));
  if (text.length === 1) return text;
  if (text.length !== 2) throw new Error(`Unexpected pair in ${decoder.encoding}`);
  return FIRST_INVALID;
};

const write = (name: string, value: unknown) => {
  // Control characters stay readable in a diff.
  const text = JSON.stringify(value, null, 2).replaceAll(
    /[\u007f-\u009f\u00ad\u200b-\u200f\u2028-\u202e\u2060-\u206f\ue000-\uf8ff\ufeff]/g,
    (char) => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
  NodeFS.writeFileSync(NodePath.join(target, name), `${text}\n`);
};

NodeFS.mkdirSync(NodePath.join(target, "code_pages"), { recursive: true });
write(
  "code_pages/single_byte.json",
  Object.fromEntries(SINGLE_BYTE.map((label) => [label, singles(new TextDecoder(label))])),
);
for (const label of DOUBLE_BYTE) {
  const decoder = new TextDecoder(label);
  write(`code_pages/${label.replace("-", "_")}.json`, {
    single: singles(decoder),
    // By the first byte from 0x81 and the second one from 0x40.
    pairs: range(0x81, 0xfe).map((first) => {
      const row = range(0x40, 0xff).map((second) => pair(decoder, first, second));
      return row.every((char) => char === FIRST_INVALID) ? "" : row.join("");
    }),
  });
}
write(
  "entities.json",
  Object.fromEntries(Object.entries(characterEntities).sort(([a], [b]) => (a < b ? -1 : 1))),
);
console.log(`${SINGLE_BYTE.length + DOUBLE_BYTE.length} code pages, entities`);
