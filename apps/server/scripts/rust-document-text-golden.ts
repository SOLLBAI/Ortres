// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records the text that the real worker extracts from made-up notebooks, for that of ortresd.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { extractDocumentText } from "../src/provider/documentTextWorker.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-document-text-golden.ts <output.json>");

const cell = (fields: object) => JSON.stringify({ cells: [{ cell_type: "code", ...fields }] });
const output = (...outputs: ReadonlyArray<unknown>) => cell({ source: "run()", outputs });
const stream = (text: unknown) => output({ output_type: "stream", name: "stdout", text });

const sources: Readonly<Record<string, string>> = {
  kinds: JSON.stringify({
    cells: [
      { cell_type: "markdown", source: ["# Survey\n", "Vessel: Larkspur"] },
      { cell_type: "code", source: "print(1)", outputs: [] },
      { cell_type: "raw", source: "raw" },
      { cell_type: "other", source: "other" },
      { source: "no type" },
      { cell_type: "code" },
    ],
  }),
  "cells of other shapes": JSON.stringify({ cells: [null, 1, "text", [], {}, [{ source: "x" }]] }),
  "sources of other shapes": JSON.stringify({
    cells: [{ source: 1 }, { source: { a: "b" } }, { source: ["a", 1, null, ["b"], "c"] }],
  }),
  "outputs of other shapes": output(null, 1, "text", [], {}, { output_type: "stream" }),
  "outputs that are no list": cell({ source: "x", outputs: { text: "y" } }),
  data: output(
    { output_type: "execute_result", data: { "text/plain": ["a", "\n", "b"], "text/html": "<b>" } },
    { output_type: "display_data", data: { "image/png": "AAAA" } },
    { output_type: "error", data: [], ename: "E" },
    { output_type: "error", data: { "text/plain": "data wins" }, ename: "E" },
    { output_type: "error", text: "text wins", data: { "text/plain": "data" } },
    { text: null, data: { "text/plain": "hidden by the empty text" } },
  ),
  errors: output(
    {
      output_type: "error",
      ename: "ValueError",
      evalue: "bad \u001b[31mred\u001b[0m",
      traceback: ["\u001b[0;31mValueError\u001b[0m", 1, "line 2"],
    },
    { output_type: "error", evalue: ["a", "b"] },
    { output_type: "error" },
  ),
  "escapes across fragments": stream(["\u001b[3", "1mred\u001b", "[0m plain\r", "\nnext"]),
  "redrawn lines": stream("10%\r50%\r100%\nlong line\rab\r\nab\r\r\nkept\r"),
  "redrawn wide characters": stream("😀😀x\ra\né世界\rab\n😀\r"),
  "carriage returns outside a stream": output({
    output_type: "execute_result",
    data: { "text/plain": "10%\r50%\r\nend" },
  }),
  "blank lines": cell({ source: "a\n\n\nb\n \t\n\t\nc\n \nd\n\u00a0\n\n\n\ne \n\n\n" }),
  "zero characters": cell({ source: "a\0b\0" }),
  "white space around": cell({ source: "\u00a0\ufeff x \u2028\u3000" }),
  "half a surrogate pair": '{"cells":[{"source":"a\\ud83d b \\ud83d\\ude00 \\ude00"}]}',
  "the key twice": '{"cells":[],"cells":[{"source":"last"}]}',
  "no cells": JSON.stringify({ cells: [] }),
  "only cells that count for nothing": JSON.stringify({ cells: [null] }),
  "cells that are no list": JSON.stringify({ cells: {} }),
  "a list": "[]",
  null: "null",
  text: '"cells"',
  "no JSON": "{",
  empty: "",
  "a byte order mark": `\ufeff${cell({ source: "x" })}`,
};

/** Too long to be written out: `[text, count]` repeats a text. */
const long: Readonly<Record<string, { readonly count: number; readonly source: string }>> = {
  "more text than fits": { count: 1_000_100, source: "x" },
  "a surrogate pair at the end": { count: 500_100, source: "😀" },
  "a surrogate pair across the end": { count: 499_990, source: "a😀" },
  "white space up to the end": { count: 1_000_100, source: " " },
  "zero characters up to the end": { count: 1_000_100, source: "\0" },
};

const extract = async (source: string): Promise<string | null> => {
  const path = requireGoldenPath(NodePath.join(goldenHome, "notebook.ipynb"));
  NodeFS.writeFileSync(path, source);
  // Written as UTF-8, a lone half of a surrogate pair becomes this too.
  const text = await extractDocumentText(path, ".ipynb").catch(() => null);
  return text === null ? null : text.toWellFormed();
};

const short = [];
for (const [name, source] of Object.entries(sources)) {
  short.push({ name, source, text: await extract(source) });
}
const repeated = [];
for (const [name, { count, source }] of Object.entries(long)) {
  const text = await extract(cell({ source: source.repeat(count) }));
  if (text === null) throw new Error(`No text: ${name}`);
  repeated.push({
    name,
    source,
    count,
    length: text.length,
    start: [...text].slice(0, 40).join(""),
    end: [...text].slice(-80).join(""),
  });
}
const cells = await extract(JSON.stringify({ cells: Array.from({ length: 10_001 }, () => ({})) }));
const tooManyCells = { length: cells?.length, end: cells?.slice(-120) };

const written = { short, repeated, tooManyCells };
if (NodeUtil.inspect(written).includes(goldenHome)) throw new Error("A path would be recorded.");
NodeFS.writeFileSync(NodePath.resolve(target), `${JSON.stringify(written, null, 2)}\n`);
console.log(`${short.length} notebooks, ${repeated.length} long ones`);
