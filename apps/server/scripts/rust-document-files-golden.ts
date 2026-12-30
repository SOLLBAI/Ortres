// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records the text that the real worker extracts from made-up documents, for that of ortresd.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import { extractDocumentText } from "../src/provider/documentTextWorker.ts";

/** `[content, count]` within a list repeats a content. */
type Content = string | ReadonlyArray<string | readonly [Content, number]>;

interface Case {
  readonly name: string;
  readonly extension: string;
  /** The characters of an RTF file stand for its bytes. */
  readonly source?: Content;
  /** The files of an archive. */
  readonly parts?: Readonly<Record<string, Content>>;
  readonly encoding?: "utf-16le" | "utf-16be";
  text?: string | null | { length: number; sha256: string; start: string; end: string };
}

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-document-files-golden.ts <files.json>");

const written = (content: Content): string =>
  typeof content === "string"
    ? content
    : content
        .map((piece) => (typeof piece === "string" ? piece : written(piece[0]).repeat(piece[1])))
        .join("");

const encode = (text: string, encoding: Case["encoding"]) => {
  if (encoding === undefined) return Buffer.from(text);
  const data = Buffer.from(text, "utf16le");
  return encoding === "utf-16be" ? data.swap16() : data;
};

const archive = ({ parts = {}, encoding }: Case) => {
  const local: Buffer[] = [];
  const central: Buffer[] = [];
  let offset = 0;
  for (const [name, content] of Object.entries(parts)) {
    const data = encode(written(content), encoding);
    const deflated = /\.(bmp|bin)$/.test(name);
    const compressed = deflated ? NodeZlib.deflateRawSync(data) : data;
    const filename = Buffer.from(name);
    const header = Buffer.alloc(30);
    header.writeUInt32LE(0x04034b50);
    header.writeUInt16LE(20, 4);
    header.writeUInt16LE(deflated ? 8 : 0, 8);
    header.writeUInt32LE(NodeZlib.crc32(data), 14);
    header.writeUInt32LE(compressed.length, 18);
    header.writeUInt32LE(data.length, 22);
    header.writeUInt16LE(filename.length, 26);
    const directory = Buffer.alloc(46);
    directory.writeUInt32LE(0x02014b50);
    directory.writeUInt16LE(20, 4);
    header.copy(directory, 6, 4, 30);
    directory.writeUInt32LE(offset, 42);
    local.push(header, filename, compressed);
    central.push(directory, filename);
    offset += header.length + filename.length + compressed.length;
  }
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50);
  end.writeUInt16LE(central.length / 2, 8);
  end.writeUInt16LE(central.length / 2, 10);
  end.writeUInt32LE(Buffer.concat(central).length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...local, ...central, end]);
};

const cases: Array<Case> = JSON.parse(NodeFS.readFileSync(target, "utf8"));
for (const item of cases) {
  const path = requireGoldenPath(NodePath.join(goldenHome, `document.${item.extension}`));
  const { source } = item;
  NodeFS.writeFileSync(
    path,
    source === undefined ? archive(item) : Buffer.from(written(source), "latin1"),
  );
  const extracted = await extractDocumentText(path, `.${item.extension}`).catch(() => null);
  // Written as UTF-8, a lone half of a surrogate pair becomes this too.
  const text = extracted?.toWellFormed() ?? null;
  item.text =
    text === null || text.length <= 3000
      ? text
      : {
          length: text.length,
          sha256: NodeCrypto.createHash("sha256").update(text).digest("hex"),
          start: [...text].slice(0, 80).join(""),
          end: [...text].slice(-100).join(""),
        };
}
NodeFS.writeFileSync(target, `${JSON.stringify(cases, null, 2)}\n`);
console.log(`${cases.length} documents`);
