// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real static web app route answers, for the Rust port.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import * as NodeHttpPlatform from "@effect/platform-node/NodeHttpPlatform";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as HttpRouter from "effect/http/HttpRouter";
import * as HttpServer from "effect/http/HttpServer";

import * as ServerConfig from "../src/config.ts";
import * as ServerHttp from "../src/http.ts";

const [output] = process.argv.slice(2);
if (output === undefined) throw new Error("Usage: rust-web-app-golden.ts <output.json>");

/** Whole seconds: file systems keep different fractions of one. */
const MTIME = 1_767_225_600;
const LAST_MODIFIED = new Date(MTIME * 1000).toUTCString();
const long = (text: string) => ({ repeat: text, times: 400 });

/** The port writes the same files. */
const FILES: Record<string, string | { readonly repeat: string; readonly times: number }> = {
  "index.html": "<!doctype html><title>root</title>",
  "docs/index.html": "<!doctype html><title>docs</title>",
  "docs/big.html": long("<p>big</p>\n"),
  "secret.txt.d/kept.txt": "kept",
  "empty.txt": "",
  "app.js": "export{}\n",
  "big.js": long("export const x = 1;\n"),
  "big.svg": long("<g/>"),
  "logo.png": "PNG",
  "big.png": long("PNG "),
  "site.webmanifest": "{}",
  "data.unknown-type": "?",
  "UPPER.HTML": "<!doctype html><title>upper</title>",
  ".hidden": "hidden",
  "a b.txt": "space",
  "a%20b.txt": "encoded",
  "é.txt": "accent",
  "%C3%A9.txt": "encoded accent",
  "assets/index-abcd1234.js": long("export const a = 1;\n"),
  "assets/index-abcd1234.css": "body{}",
  "assets/font-AB_d-234.woff2": "font",
  "assets/custom-abcd1234.js": "export const custom = 1;",
  "assets/plain.js": "export const plain = 1;",
  "assets/page-abcd1234.html": "<p>asset</p>",
  "assets/deep/chunk-abcd1234.js": "export const deep = 1;",
  ".vite/manifest.json": JSON.stringify({
    "index.html": {
      file: "assets/index-abcd1234.js",
      css: ["assets/index-abcd1234.css"],
      assets: ["assets/font-AB_d-234.woff2", "assets/page-abcd1234.html"],
      isEntry: true,
    },
    "plain.ts": { file: "assets/plain.js" },
    "deep.ts": { file: "assets/deep/chunk-abcd1234.js" },
  }),
};

type Tree = "full" | "noIndex" | "badManifest" | "none";
interface Case {
  readonly name: string;
  readonly tree: Tree;
  readonly method: string;
  readonly path: string;
  readonly headers: Readonly<Record<string, string>>;
}
const cases: Case[] = [];
const add = (
  name: string,
  path: string,
  options: { tree?: Tree; method?: string; headers?: Record<string, string> } = {},
) =>
  cases.push({
    name,
    tree: options.tree ?? "full",
    method: options.method ?? "GET",
    path,
    headers: options.headers ?? {},
  });

for (const [name, path] of [
  ["root", "/"],
  ["root with a query", "/?token=x"],
  ["index", "/index.html"],
  ["client route", "/threads/1"],
  ["client route with a slash", "/threads/1/"],
  ["folder with an index", "/docs"],
  ["folder with an index and a slash", "/docs/"],
  ["folder with a dot", "/secret.txt.d"],
  ["folder with a dot and a slash", "/secret.txt.d/"],
  ["missing file", "/missing.js"],
  ["file under a file", "/app.js/x.js"],
  ["upper-case html", "/UPPER.HTML"],
  ["empty file", "/empty.txt"],
  ["svg", "/big.svg"],
  ["png", "/logo.png"],
  ["web manifest", "/site.webmanifest"],
  ["unknown type", "/data.unknown-type"],
  ["hidden file", "/.hidden"],
  ["build manifest", "/.vite/manifest.json"],
  ["encoded space", "/a%20b.txt"],
  ["encoded accent", "/%C3%A9.txt"],
  ["lower-case escape", "/%c3%a9.txt"],
  ["bad escape", "/%zz.txt"],
  ["cut escape", "/x%2"],
  ["lone percent", "/x%"],
  ["cut character", "/%C3.txt"],
  ["byte that is no character", "/%ff.txt"],
  ["surrogate", "/%ED%A0%80.txt"],
  ["bad escape in the query", "/app.js?x=%zz"],
  ["bad escape after a parent", "/%zz/../app.js"],
  ["semicolon", "/app.js;x=1"],
  ["long path", `/${"x".repeat(1000)}`],
  ["encoded nul", "/x%00.txt"],
  ["double slash", "//app.js"],
  ["triple slash", "///docs//big.html"],
  ["only slashes", "//"],
  ["slash dot", "/."],
  ["slash double slash dot", "//."],
  ["dot segment", "/docs/./big.html"],
  ["parent inside", "/docs/../app.js"],
  ["parent outside", "/../app.js"],
  ["parents outside", "/../../../../etc/passwd"],
  ["encoded parent", "/%2e%2e/app.js"],
  ["half encoded parent", "/.%2E/%2e./app.js"],
  ["encoded slash parent", "/..%2fapp.js"],
  ["encoded backslash parent", "/..%5capp.js"],
  ["nested encoded slash parent", "/docs/..%2f..%2fapp.js"],
  ["leading dots name", "/..app.js"],
  ["leading dots after a slash", "//..app.js"],
  ["nested leading dots", "/docs/..app.js"],
  ["three dots", "/..."],
  ["backslash", "/docs\\big.html"],
  ["backslash parent", "/..\\..\\app.js"],
  ["trailing dot", "/app."],
  ["query with parent", "/app.js?/../x"],
  ["fragment", "/app.js#x"],
] as const)
  add(name, path);

for (const [name, path] of [
  ["built script", "/assets/index-abcd1234.js"],
  ["built style", "/assets/index-abcd1234.css"],
  ["built font", "/assets/font-AB_d-234.woff2"],
  ["hash-like name of no build", "/assets/custom-abcd1234.js"],
  ["built without a hash", "/assets/plain.js"],
  ["built html", "/assets/page-abcd1234.html"],
  ["built in a folder", "/assets/deep/chunk-abcd1234.js"],
  ["built, missing", "/assets/gone-abcd1234.js"],
] as const) {
  add(name, path);
}
add("built script, bad manifest", "/assets/index-abcd1234.js", { tree: "badManifest" });

for (const method of ["HEAD", "POST", "PUT", "DELETE", "OPTIONS"]) {
  add(`${method} root`, "/", { method });
  add(`${method} big script`, "/big.js", { method, headers: { "accept-encoding": "gzip" } });
}
add("HEAD png", "/big.png", { method: "HEAD" });
add("HEAD missing", "/x", { method: "HEAD", tree: "noIndex" });
add("HEAD parent outside", "/..%2fapp.js", { method: "HEAD" });
add("preflight", "/", {
  method: "OPTIONS",
  headers: {
    origin: "https://app.example",
    "access-control-request-method": "GET",
    "access-control-request-headers": "authorization",
  },
});
add("origin", "/app.js", { headers: { origin: "https://app.example" } });

const etag = `W/"${(9).toString(16)}-${(MTIME * 1000).toString(16)}"`;
for (const [name, headers] of [
  ["same etag", { "if-none-match": etag }],
  ["same etag, strong", { "if-none-match": etag.slice(2) }],
  ["same etag, lower-case w", { "if-none-match": etag.replace("W/", "w/") }],
  ["etag in a list", { "if-none-match": `"x" , ${etag}` }],
  ["any etag", { "if-none-match": "*" }],
  ["other etag", { "if-none-match": '"x"' }],
  ["empty etag", { "if-none-match": "" }],
  ["other etag, same date", { "if-none-match": '"x"', "if-modified-since": LAST_MODIFIED }],
  ["same date", { "if-modified-since": LAST_MODIFIED }],
  ["later date", { "if-modified-since": new Date((MTIME + 60) * 1000).toUTCString() }],
  ["earlier date", { "if-modified-since": new Date((MTIME - 1) * 1000).toUTCString() }],
  ["ISO date", { "if-modified-since": "2026-01-01T00:00:00Z" }],
  ["bad date", { "if-modified-since": "yesterday" }],
] as const) {
  add(name, "/app.js", { headers });
}
add("same etag, HEAD", "/app.js", { method: "HEAD", headers: { "if-none-match": etag } });
add("any etag, html", "/", { headers: { "if-none-match": "*" } });
add("later date, html", "/", { headers: { "if-modified-since": "Fri, 01 Jan 2100 00:00:00 GMT" } });
add("any etag, built script", "/assets/index-abcd1234.js", { headers: { "if-none-match": "*" } });
add("range is ignored", "/app.js", { headers: { range: "bytes=0-1" } });

for (const [name, value] of [
  ["gzip", "gzip"],
  ["deflate", "deflate"],
  ["gzip and deflate", "deflate, gzip"],
  ["identity", "identity"],
  ["gzip refused", "gzip;q=0"],
  ["anything but gzip", "gzip;q=0, br;q=0, *"],
  ["bad encoding", "gzip;q=2"],
  ["browser", "gzip, deflate, br, zstd"],
] as const) {
  add(`${name}, big script`, "/big.js", { headers: { "accept-encoding": value } });
}
for (const [name, path] of [
  ["small script", "/app.js"],
  ["big png", "/big.png"],
  ["big svg", "/big.svg"],
  ["big html", "/docs/big.html"],
  ["built script", "/assets/index-abcd1234.js"],
  ["empty file", "/empty.txt"],
  ["refused path", "/..%2fapp.js"],
] as const) {
  add(`gzip, ${name}`, path, { headers: { "accept-encoding": "gzip" } });
}
add("no index", "/", { tree: "noIndex" });
add("no index, missing file", "/missing.js", { tree: "noIndex" });
add("no index, file", "/app.js", { tree: "noIndex" });
add("no static folder", "/", { tree: "none" });
add("no static folder, parent outside", "/..%2fapp.js", { tree: "none" });
add("bad host", "/", { headers: { host: "[bad" } });

const root = NodePath.join(goldenHome, "web");
const writeTree = (tree: Tree) => {
  const directory = NodePath.join(root, tree);
  for (const [name, content] of Object.entries(FILES)) {
    if (tree === "noIndex" && name === "index.html") continue;
    const path = NodePath.join(directory, name);
    NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
    const text = typeof content === "string" ? content : content.repeat.repeat(content.times);
    const broken = tree === "badManifest" && name === ".vite/manifest.json";
    NodeFS.writeFileSync(path, broken ? '{"index.html":{"css":[]}}' : text);
    NodeFS.utimesSync(path, MTIME, MTIME);
  }
  return directory;
};

/** Sent by hand, as a client library would rewrite the path. */
const exchange = (port: number, request: Case) =>
  new Promise<Buffer>((resolve, reject) => {
    const socket = NodeNet.connect(port, "127.0.0.1");
    const chunks: Buffer[] = [];
    const headers = { host: "127.0.0.1:3773", connection: "close", ...request.headers };
    const lines = Object.entries(headers).map(([name, value]) => `${name}: ${value}\r\n`);
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.on("end", () => resolve(Buffer.concat(chunks)));
    socket.on("error", reject);
    socket.write(`${request.method} ${request.path} HTTP/1.1\r\n${lines.join("")}\r\n`);
  });

const dechunk = (bytes: Buffer) => {
  const parts: Buffer[] = [];
  let rest = bytes;
  while (true) {
    const end = rest.indexOf("\r\n");
    const size = Number.parseInt(rest.subarray(0, end).toString("latin1"), 16);
    if (!(size > 0)) return Buffer.concat(parts);
    parts.push(rest.subarray(end + 2, end + 2 + size));
    rest = rest.subarray(end + 2 + size + 2);
  }
};

const read = (raw: Buffer) => {
  const split = raw.indexOf("\r\n\r\n");
  const [statusLine = "", ...lines] = raw.subarray(0, split).toString("latin1").split("\r\n");
  const headers: Record<string, string> = {};
  for (const line of lines) {
    const colon = line.indexOf(":");
    headers[line.slice(0, colon).toLowerCase()] = line.slice(colon + 1).trim();
  }
  const wire = raw.subarray(split + 4);
  const body = headers["transfer-encoding"] === "chunked" ? dechunk(wire) : wire;
  const encoding = body.length === 0 ? undefined : headers["content-encoding"];
  const text =
    encoding === "gzip"
      ? NodeZlib.gunzipSync(body)
      : encoding === "deflate"
        ? NodeZlib.inflateSync(body)
        : encoding === "br"
          ? NodeZlib.brotliDecompressSync(body)
          : body;
  for (const name of ["date", "connection", "keep-alive", "transfer-encoding"]) {
    delete headers[name];
  }
  // A compressed length is the compressor's own.
  return { status: Number(statusLine.split(" ")[1]), headers, body: text.toString("utf8") };
};

const recordTree = Effect.fn(function* (tree: Tree) {
  const config = yield* ServerConfig.ServerConfig;
  const staticDir = tree === "none" ? undefined : writeTree(tree);
  const layerApp = Layer.mergeAll(
    ServerHttp.layerStaticAndDevRoute,
    ServerHttp.layerBrowserApiCors,
    ServerHttp.layerHttpCompression,
  ).pipe(Layer.provideMerge(NodeHttpPlatform.layer));
  const services = yield* Layer.build(
    HttpRouter.serve(layerApp, { disableListenLog: true, disableLogger: true }).pipe(
      Layer.provideMerge(ServerConfig.layer({ ...config, staticDir, devUrl: undefined })),
      Layer.provideMerge(NodeHttpServer.layerTest),
    ),
  );
  const { address } = Context.get(services, HttpServer.HttpServer);
  const port = Number(new URL(HttpServer.formatAddress(address)).port);
  const answers = [];
  for (const request of cases.filter((entry) => entry.tree === tree)) {
    const raw = yield* Effect.promise(() => exchange(port, request));
    answers.push({ ...request, answer: read(raw) });
  }
  return answers;
});

try {
  const recorded = await Effect.runPromise(
    Effect.gen(function* () {
      const all = [];
      for (const tree of ["full", "noIndex", "badManifest", "none"] as const) {
        all.push(...(yield* Effect.scoped(recordTree(tree))));
      }
      return all;
    }).pipe(
      Effect.provide(
        ServerConfig.layerTest(process.cwd(), { prefix: "web-app-golden-home-" }).pipe(
          Layer.provideMerge(NodeServices.layer),
        ),
      ),
    ),
  );
  const golden = { mtimeSeconds: MTIME, files: FILES, cases: recorded };
  NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
  NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 1)}\n`);
  console.log(`${recorded.length} cases`);
} finally {
  NodeFS.rmSync(root, { recursive: true, force: true });
}
