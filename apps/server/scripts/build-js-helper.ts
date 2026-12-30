#!/usr/bin/env node
// @effect-diagnostics nodeBuiltinImport:off globalConsole:off -- a build step without Effect services.
// Builds what an ortresd without Node starts for Cursor, Muse Code and speech, into the folder of ortresd:
//
//   node apps/server/scripts/build-js-helper.ts --out <folder> [--sdk-platform win32-x64] [--speech-platform win32-x64]
//
// `--sdk-platform` also copies the Cursor SDK's programs for that platform, for a package that has
// them nowhere above the folder. `--speech-platform` copies the engine for speech.
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { Rolldown } from "vite-plus/pack";

import { copySpeechEngine } from "../../../scripts/lib/speech-engine.ts";

const JS_HELPER_FILE = "ortres-js-helper.mjs";

const SERVER_DIR = NodePath.join(import.meta.dirname, "..");
/** What the SDK's own chunks require. The rest of its dependencies are in them. */
const CURSOR_SDK_REQUIRES = [
  "@bufbuild/protobuf",
  "@connectrpc/connect",
  "@connectrpc/connect-web",
  "zod",
  "zod/v3",
  "zod/v4",
  "zod/v4-mini",
];
/** Optional programs of `ws`, which works without them. */
const OPTIONAL = ["bufferutil", "utf-8-validate"];

const minify = {
  compress: false,
  mangle: false,
  codegen: { removeWhitespace: true },
} as const;

async function buildWorkers(outDir: string): Promise<void> {
  await Rolldown.build({
    input: NodePath.join(SERVER_DIR, "src/jsHelper.ts"),
    platform: "node",
    external: OPTIONAL,
    resolve: {
      // jsonc-parser's UMD main requires its own files at runtime, which the bundle cannot follow.
      alias: { "jsonc-parser": "jsonc-parser/lib/esm/main.js" },
    },
    output: {
      file: NodePath.join(outDir, JS_HELPER_FILE),
      format: "esm",
      codeSplitting: false,
      minify,
    },
  });
}

/**
 * The SDK finds its Webpack chunks beside itself, so it stays as it is. Its dependencies are a few
 * files here instead of the thousand that npm installs, which an installer would copy one by one.
 */
async function copyCursorSdk(outDir: string, platform: string | undefined): Promise<void> {
  const fromServer = NodeModule.createRequire(NodePath.join(SERVER_DIR, "package.json"));
  const entry = NodeFS.realpathSync(fromServer.resolve("@cursor/sdk"));
  const chunks = NodePath.dirname(entry);
  const sdk = NodePath.resolve(chunks, "../..");
  const modules = NodePath.join(outDir, "node_modules");
  const target = NodePath.join(modules, "@cursor/sdk");
  const targetChunks = NodePath.join(target, NodePath.relative(sdk, chunks));
  NodeFS.mkdirSync(targetChunks, { recursive: true });
  for (const name of ["package.json", "LICENSE.md"]) {
    NodeFS.copyFileSync(NodePath.join(sdk, name), NodePath.join(target, name));
  }
  for (const name of NodeFS.readdirSync(chunks)) {
    if (!/(?:\.js|\.LICENSE\.txt|^package\.json)$/.test(name)) continue;
    NodeFS.copyFileSync(NodePath.join(chunks, name), NodePath.join(targetChunks, name));
  }

  const fromSdk = NodeModule.createRequire(entry);
  await Rolldown.build({
    input: Object.fromEntries(
      CURSOR_SDK_REQUIRES.map((name) => [`${name}/index`, fromSdk.resolve(name)]),
    ),
    platform: "node",
    output: {
      dir: modules,
      format: "cjs",
      // These are CommonJS: `module.exports` has to be the module itself, not its `default`.
      exports: "auto",
      entryFileNames: "[name].js",
      chunkFileNames: "ortres-shared/[name].js",
      minify,
    },
  });

  if (platform !== undefined) {
    const name = `sdk-${platform}`;
    const programs = NodePath.join(NodePath.dirname(sdk), name);
    if (!NodeFS.existsSync(programs)) throw new Error(`@cursor/${name} is not installed.`);
    NodeFS.cpSync(programs, NodePath.join(modules, "@cursor", name), {
      recursive: true,
      dereference: true,
    });
  }
}

export async function buildJsHelper(input: {
  readonly outDir: string;
  readonly sdkPlatform?: string | undefined;
  readonly speechPlatform?: string | undefined;
}): Promise<string> {
  const { outDir } = input;
  NodeFS.mkdirSync(outDir, { recursive: true });
  NodeFS.rmSync(NodePath.join(outDir, "node_modules"), { recursive: true, force: true });
  await buildWorkers(outDir);
  await copyCursorSdk(outDir, input.sdkPlatform);
  copySpeechEngine({
    from: NodePath.join(SERVER_DIR, "package.json"),
    modules: NodePath.join(outDir, "node_modules"),
    platforms: input.speechPlatform === undefined ? [] : [input.speechPlatform],
  });
  return NodePath.join(outDir, JS_HELPER_FILE);
}

if (import.meta.main) {
  const { values } = NodeUtil.parseArgs({
    options: {
      out: { type: "string" },
      "sdk-platform": { type: "string" },
      "speech-platform": { type: "string" },
    },
  });
  if (!values.out) throw new Error("Name the folder with --out <folder>.");
  const outDir = NodePath.resolve(values.out);
  const helper = await buildJsHelper({
    outDir,
    sdkPlatform: values["sdk-platform"],
    speechPlatform: values["speech-platform"],
  });
  console.log(`Wrote ${helper}`);
}
