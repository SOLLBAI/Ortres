// @effect-diagnostics nodeBuiltinImport:off - Stands in for node:https, below every HTTP client.
import * as NodeModule from "node:module";
import * as NodeStream from "node:stream";

import type { HttpAsked, HttpReply } from "./forge.ts";

type Answer = (asked: HttpAsked) => HttpReply;
let answer: Answer = ({ method, url }) => {
  throw new Error(`Unexpected ${method} ${url}`);
};
/** For a driver that brings its own HTTP client: what it sends from now on is answered here. */
export const answerHttps = (next: Answer) => {
  answer = next;
};

class MadeUpRequest extends NodeStream.Writable {
  readonly #sent: Array<Buffer> = [];
  readonly #asked: Omit<HttpAsked, "body">;
  constructor(asked: Omit<HttpAsked, "body">) {
    super({ autoDestroy: false });
    this.#asked = asked;
  }
  override _write(chunk: Buffer, _encoding: BufferEncoding, done: () => void) {
    this.#sent.push(chunk);
    done();
  }
  override _final(done: (error?: Error) => void) {
    done();
    queueMicrotask(() => {
      const body = Buffer.concat(this.#sent).toString("utf8");
      const { status, reply, replyHeaders } = answer({ ...this.#asked, body });
      const response = NodeStream.Readable.from([Buffer.from(reply)]);
      this.emit(
        "response",
        Object.assign(response, { statusCode: status, headers: replyHeaders ?? {} }),
      );
    });
  }
}

interface Requests {
  request: unknown;
}
const require = NodeModule.createRequire(import.meta.url);
// No recording may leave this machine, whichever client a driver uses.
for (const name of ["node:https", "node:http"]) {
  (require(name) as Requests).request = (
    url: URL,
    options: { readonly method: string; readonly headers: Readonly<Record<string, string>> },
  ) => new MadeUpRequest({ method: options.method, url: url.toString(), headers: options.headers });
}
NodeModule.syncBuiltinESMExports();
globalThis.fetch = () => Promise.reject(new Error("A recording sends nothing."));
