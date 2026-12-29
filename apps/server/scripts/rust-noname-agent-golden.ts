// @effect-diagnostics nodeBuiltinImport:off processEnv:off globalConsole:off - A recorder: it starts the real agent against a local server.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

interface Step {
  /** `$session` stands for the id that the agent gave. */
  readonly send: Readonly<Record<string, unknown>>;
  /** The step ends with the first line after it that holds this text. */
  readonly until?: string;
}

interface Case {
  readonly name: string;
  readonly steps: ReadonlyArray<Step>;
  /** What the client answers to a request of the agent, by its method. */
  readonly replies?: Readonly<Record<string, Readonly<Record<string, unknown>>>>;
  /** The event stream of a turn; `$cancel` in it waits until the turn is cancelled. */
  readonly chat?: string;
  readonly chatStatus?: number;
}

const folder = NodePath.resolve(import.meta.dirname, "../../../rust/fixtures/golden/noname-agent");
const cases = JSON.parse(
  NodeFS.readFileSync(NodePath.join(folder, "cases.json"), "utf8"),
) as ReadonlyArray<Case>;

const readBody = async (request: NodeHttp.IncomingMessage) => {
  const chunks: Array<Buffer> = [];
  for await (const chunk of request) chunks.push(chunk as Buffer);
  return Buffer.concat(chunks).toString("utf8");
};

const MODELS = '{"providers":[{"id":"spark1","models":["glm","mini"],"off":null}]}';

/** Node adds the ids of its own spans to a request. */
const withoutTrace = (line: string) => {
  const { traceId, spanId, sampled, ...message } = JSON.parse(line) as Record<string, unknown>;
  void [traceId, spanId, sampled];
  return message;
};

const record = async (one: Case) => {
  const requests: Array<string> = [];
  let cancel = () => {};
  const cancelled = new Promise<void>((resolve) => (cancel = resolve));
  const server = NodeHttp.createServer((request, response) => {
    void readBody(request).then(async (body) => {
      requests.push(`${request.method} ${request.url} ${body}`);
      if (request.url === "/ui/models") return response.end(MODELS);
      if (request.url === "/ui/cancel") cancel();
      if (request.url !== "/ui/chat") return response.end("{}");
      const [before = "", after] = (one.chat ?? "").split("$cancel");
      response.writeHead(one.chatStatus ?? 200, { "content-type": "text/event-stream" });
      response.write(before);
      if (after !== undefined) await cancelled;
      return response.end(after);
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address() as { readonly port: number };
  const child = NodeChildProcess.spawn(
    process.execPath,
    ["--no-warnings", NodePath.resolve(import.meta.dirname, "../src/bin.ts"), "noname-acp"],
    {
      cwd: goldenHome,
      env: { ...process.env, T3_NONAME_URL: `http://127.0.0.1:${address.port}/` },
      stdio: ["pipe", "pipe", "inherit"],
    },
  );
  let session = "$session";
  const lines: Array<string> = [];
  let reached = (_line: string) => {};
  const send = (message: unknown) =>
    child.stdin.write(`${JSON.stringify(message).replaceAll("$session", session)}\n`);
  NodeReadline.createInterface({ input: child.stdout }).on("line", (line) => {
    const message = JSON.parse(line) as {
      readonly id?: unknown;
      readonly method?: string;
      readonly result?: { readonly sessionId?: string };
    };
    session = message.result?.sessionId ?? session;
    lines.push(line.replaceAll(session, "$session"));
    if (message.id !== undefined && message.method !== undefined) {
      send({ jsonrpc: "2.0", id: message.id, ...one.replies?.[message.method] });
    }
    reached(line);
  });
  for (const step of one.steps) {
    const until = step.until;
    const waited =
      until === undefined
        ? Promise.resolve()
        : new Promise<void>((resolve) => {
            reached = (line) => {
              if (line.includes(until)) resolve();
            };
          });
    send({ jsonrpc: "2.0", ...step.send });
    await waited;
  }
  child.kill();
  await new Promise((resolve) => child.on("close", resolve));
  server.closeAllConnections();
  server.close();
  return {
    name: one.name,
    lines: lines.map(withoutTrace),
    requests: requests.map((request) => request.replaceAll(session, "$session")),
  };
};

const recorded: Array<unknown> = [];
for (const one of cases) recorded.push(await record(one));
NodeFS.writeFileSync(
  NodePath.join(folder, "node.json"),
  `${JSON.stringify(recorded, undefined, 2)}\n`,
);
console.log(`Recorded ${recorded.length} cases.`);
