// @effect-diagnostics nodeBuiltinImport:off - The test builds a real bundle in a temp folder.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { expect, it } from "vite-plus/test";

import { withOneByteSource } from "./one-byte-source.ts";

const SOURCE = `
/** Joins two names — with an em dash. */
export const joined = ["Quản lý", "ß", "😀"].join(" — ");
export const matches = /^[à-ỹ]+😀$/u.test("ệ😀");
export const raw = String.raw\`a—b\`;
`;

it("bundles to ASCII text that behaves like the source", async () => {
  const dir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "one-byte-source-"));
  try {
    NodeFS.writeFileSync(NodePath.join(dir, "entry.ts"), SOURCE);
    const { build } = await import("vite-plus/pack");
    await build({
      config: false,
      ...withOneByteSource({
        cwd: dir,
        entry: ["entry.ts"],
        outDir: "dist",
        format: "esm",
        dts: false,
        logLevel: "silent",
      }),
    });
    const outFile = NodePath.join(dir, "dist", "entry.mjs");
    const output = NodeFS.readFileSync(outFile, "utf8");
    // The tagged template keeps its raw text, which is the one place escaping would show.
    expect(
      [...output.replace(/String\.raw`[^`]*`/u, "")].filter((char) => char.codePointAt(0)! > 0x7f),
    ).toEqual([]);
    expect(output).not.toContain("em dash");
    const bundled = await import(NodeURL.pathToFileURL(outFile).href);
    expect(bundled.joined).toBe("Quản lý — ß — 😀");
    expect(bundled.matches).toBe(true);
    expect(bundled.raw).toBe("a—b");
  } finally {
    NodeFS.rmSync(dir, { recursive: true, force: true });
  }
});
