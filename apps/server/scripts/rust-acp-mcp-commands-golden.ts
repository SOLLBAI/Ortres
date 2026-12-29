// @effect-diagnostics nodeBuiltinImport:off processEnv:off globalConsole:off - A recorder: it starts the real commands against a local server.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

interface Answer {
  readonly status?: number;
  readonly type?: string;
  readonly session?: string;
  readonly body?: string;
}

interface Case {
  readonly name: string;
  readonly args: ReadonlyArray<string>;
  readonly stdin?: string;
  readonly isConfigured?: false;
  readonly answers?: Readonly<Record<string, Answer>>;
}

const folder = NodePath.resolve(
  import.meta.dirname,
  "../../../rust/fixtures/golden/acp-mcp-commands",
);
const cases = JSON.parse(
  NodeFS.readFileSync(NodePath.join(folder, "cases.json"), "utf8"),
) as ReadonlyArray<Case>;

const readBody = async (request: NodeHttp.IncomingMessage) => {
  const chunks: Array<Buffer> = [];
  for await (const chunk of request) chunks.push(chunk as Buffer);
  return Buffer.concat(chunks).toString("utf8");
};

const record = async (one: Case) => {
  const requests: Array<unknown> = [];
  const server = NodeHttp.createServer((request, response) => {
    void readBody(request).then((body) => {
      const message = body === "" ? undefined : (JSON.parse(body) as Record<string, unknown>);
      requests.push({
        method: request.method,
        authorization: request.headers.authorization,
        accept: request.headers.accept,
        contentType: request.headers["content-type"],
        session: request.headers["mcp-session-id"],
        version: request.headers["mcp-protocol-version"],
        body,
      });
      const answer = one.answers?.[String(message?.method ?? "none")] ?? {};
      response.writeHead(answer.status ?? 202, {
        ...(answer.type === undefined ? {} : { "content-type": answer.type }),
        ...(answer.session === undefined ? {} : { "mcp-session-id": answer.session }),
      });
      response.end(answer.body?.replaceAll("$id", JSON.stringify(message?.id)));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address() as { readonly port: number };
  const child = NodeChildProcess.spawn(
    process.execPath,
    ["--no-warnings", NodePath.resolve(import.meta.dirname, "../src/bin.ts"), ...one.args],
    {
      cwd: goldenHome,
      env: {
        ...process.env,
        ...(one.isConfigured === false
          ? {}
          : {
              T3_ACP_MCP_ENDPOINT: `http://127.0.0.1:${address.port}/mcp`,
              T3_ACP_MCP_AUTHORIZATION: "Bearer golden",
            }),
      },
    },
  );
  let stdout = "";
  let stderr = "";
  child.stdout.setEncoding("utf8").on("data", (text: string) => (stdout += text));
  child.stderr.setEncoding("utf8").on("data", (text: string) => (stderr += text));
  child.stdin.end(one.stdin ?? "");
  const exitCode = await new Promise<number | null>((resolve) => child.on("close", resolve));
  server.closeAllConnections();
  server.close();
  return {
    name: one.name,
    exitCode,
    stdout,
    // An error that nothing catches is printed by Node with its stack.
    stderr: exitCode === 1 ? (/AcpMcpBridgeError: (.*)/.exec(stderr)?.[1] ?? "unexpected") : stderr,
    requests,
  };
};

const recorded: Array<unknown> = [];
for (const one of cases) recorded.push(await record(one));
NodeFS.writeFileSync(
  NodePath.join(folder, "node.json"),
  `${JSON.stringify(recorded, undefined, 2)}\n`,
);
console.log(`Recorded ${recorded.length} cases.`);
