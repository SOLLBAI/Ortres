// Loaded before the Node server (`node --import`), for chatgpt.mjs only: what the server sends to
// OpenAI goes to the fake one on this machine, and nothing else leaves the machine. Node's server
// itself has no setting for this address, so that no installed one can be given another.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { NODE_HEADER } from "./fake-openai.mjs";

const refuse = (why) => {
  console.error(`The OpenAI of the scenarios is not used: ${why}.`);
  process.exit(1);
};

const origin = process.env.ORTRESD_FAKE_OPENAI ?? "";
if (!/^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/u.test(origin)) refuse("it must be a port of 127.0.0.1");

const isTemporary = (folder) => {
  if (folder === undefined || !NodeFS.existsSync(folder)) return false;
  const real = NodeFS.realpathSync.native;
  const inside = NodePath.relative(real(NodeOS.tmpdir()), real(folder));
  return inside !== "" && !inside.startsWith("..") && !NodePath.isAbsolute(inside);
};
const baseDir = process.argv[process.argv.indexOf("--base-dir") + 1];
if (!process.argv.includes("--base-dir") || !isTemporary(baseDir)) {
  refuse("the server needs a --base-dir in the temporary folder");
}
if (!isTemporary(NodeOS.homedir())) refuse("the server needs a home in the temporary folder");

const OPENAI = new Set(["https://auth.openai.com", "https://api.openai.com"]);
const LOOPBACK = new Set(["127.0.0.1", "localhost", "[::1]"]);
const realFetch = globalThis.fetch;

globalThis.fetch = (input, init) => {
  const request = new Request(input, init);
  const url = new URL(request.url);
  if (OPENAI.has(url.origin)) {
    const headers = new Headers(request.headers);
    headers.set(NODE_HEADER, "1");
    return realFetch(new Request(new URL(`${url.pathname}${url.search}`, origin), request), {
      headers,
    });
  }
  if (LOOPBACK.has(url.hostname)) return realFetch(request);
  return Promise.reject(new TypeError(`The scenarios reach no ${url.hostname}`));
};
