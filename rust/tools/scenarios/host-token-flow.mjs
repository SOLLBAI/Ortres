/**
 * A source control host whose token is kept in 1Password. `fake-op.mjs` holds the token and a
 * server on loopback stands in for Bitbucket, the host whose address a variable can change.
 */
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

import { makeGitRepository, unwrapExit } from "./harness.mjs";

const TOKEN = "scenario-token";
const REFERENCE = "op://Scenario/Bitbucket/token";
const MISSING = "op://Scenario/Bitbucket/missing";

const repository = {
  full_name: "scenario/project",
  links: {
    html: { href: "https://bitbucket.org/scenario/project" },
    clone: [
      { name: "https", href: "https://bitbucket.org/scenario/project.git" },
      { name: "ssh", href: "git@bitbucket.org:scenario/project.git" },
    ],
  },
  mainbranch: { name: "main" },
};

/** A program named `op` that both servers start the same way as the real one. */
function writeOp(root, script) {
  const folder = NodePath.join(root, "bin");
  NodeFS.mkdirSync(folder, { recursive: true });
  if (NodePath.sep === "\\") {
    const line = `@"${process.execPath}" "${script}" "${root}" %*\r\n`;
    NodeFS.writeFileSync(NodePath.join(folder, "op.cmd"), line);
    return folder;
  }
  const program = NodePath.join(folder, "op");
  NodeFS.writeFileSync(
    program,
    `#!/bin/sh\nexec "${process.execPath}" "${script}" "${root}" "$@"\n`,
  );
  NodeFS.chmodSync(program, 0o755);
  return folder;
}

async function startBitbucket() {
  const asked = [];
  const server = NodeHttp.createServer((request, response) => {
    const answer = (status, body) => {
      response.writeHead(status, { "content-type": "application/json" });
      response.end(JSON.stringify(body));
    };
    const { pathname } = new URL(request.url, "http://127.0.0.1");
    asked.push({ pathname, authorization: request.headers.authorization ?? null });
    if (request.headers.authorization !== `Bearer ${TOKEN}`) {
      return answer(401, { error: { message: "Token is invalid" } });
    }
    if (pathname === "/user") return answer(200, { username: "scenario-user" });
    if (pathname === "/repositories/scenario/project") return answer(200, repository);
    answer(404, { error: { message: "Repository not found" } });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    asked,
    url: `http://127.0.0.1:${server.address().port}`,
    close() {
      server.close();
      server.closeAllConnections();
    },
  };
}

/**
 * ortresd keeps the cause of a host's error as text, so the cause of that cause is not compared.
 * The recorded cases of `sourceControl.*` leave it out as well.
 */
const comparable = (answer) =>
  JSON.parse(
    JSON.stringify(answer, (key, value) =>
      key === "cause" && value?.name === "SourceControlProviderError"
        ? { name: value.name, message: value.message }
        : value,
    ),
  );

const METHODS = ["server.discoverSourceControl", "sourceControl.lookupRepository"];

export const hostTokenFlow = {
  name: "host-token-in-1password",
  async run({ startPeer, repoRoot }, record) {
    const bitbucket = await startBitbucket();
    const hosts = (reference) => ({
      bitbucket: { accessToken: { provider: "scenario", reference } },
    });
    let backend;
    try {
      backend = await startPeer({
        prepare(folder) {
          const root = NodePath.join(folder, "op");
          const bin = writeOp(root, NodePath.join(repoRoot, "rust/tools/scenarios/fake-op.mjs"));
          NodeFS.writeFileSync(
            NodePath.join(root, "vault.json"),
            JSON.stringify({ [REFERENCE]: TOKEN }),
          );
          const pathKey =
            Object.keys(process.env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";
          return {
            env: {
              [pathKey]: [bin, process.env[pathKey] ?? ""].join(NodePath.delimiter),
              ORTRES_BITBUCKET_API_BASE_URL: bitbucket.url,
            },
            settings: {
              projectSettingsFolded: true,
              secretProviders: {
                scenario: {
                  kind: "one_password",
                  label: "Scenario vault",
                  config: { account: "scenario" },
                },
              },
              sourceControlHosts: hosts(REFERENCE),
            },
          };
        },
      });
      const { client } = backend;
      const cwd = NodePath.join(backend.tmp, "repository");
      makeGitRepository(cwd);
      const call = async (method, payload) =>
        unwrapExit(await client.request(method, payload), method);
      const lookup = (name) =>
        client.request("sourceControl.lookupRepository", {
          provider: "bitbucket",
          repository: `scenario/${name}`,
          cwd,
        });
      /** What the user sees of the host, and whether the token reached it. */
      const look = async (step) => {
        bitbucket.asked.length = 0;
        const discovery = await call("server.discoverSourceControl", {});
        const found = discovery.sourceControlProviders.find(({ kind }) => kind === "bitbucket");
        record(`${step}: discover`, found);
        const answer = await lookup("project");
        record(`${step}: look up`, comparable(answer));
        record(`${step}: a repository that is not there`, comparable(await lookup("missing")));
        const sent = [...new Set(bitbucket.asked.map(({ authorization }) => authorization))];
        record(`${step}: tokens sent`, sent);
        return {
          found,
          sent,
          hasRepository: JSON.stringify(answer).includes(repository.full_name),
        };
      };

      const readable = await look("token in the vault");
      if (!readable.hasRepository || readable.sent.join() !== `Bearer ${TOKEN}`) {
        throw new Error(`The token did not reach the host: ${JSON.stringify(readable)}`);
      }
      const change = (reference) =>
        call("server.updateSettings", { patch: { sourceControlHosts: hosts(reference) } });
      await change(MISSING);
      const unreadable = await look("token not in the vault");
      if (unreadable.hasRepository || unreadable.sent.includes(`Bearer ${TOKEN}`)) {
        throw new Error(`The old token is still used: ${JSON.stringify(unreadable)}`);
      }
      await change(REFERENCE);
      const again = await look("token in the vault again");
      if (!again.hasRepository) throw new Error("The token is not read again");

      const settings = JSON.stringify(await call("server.getSettings", {}));
      if (settings.includes(TOKEN)) throw new Error("The settings show the token");
      if (backend.backend === "ortresd") {
        const log = NodePath.join(backend.home, "userdata", "logs", "ortresd-rpc.ndjson");
        const left = NodeFS.readFileSync(log, "utf8")
          .split("\n")
          .filter((line) => METHODS.some((method) => line.includes(`"m":"${method}"`)))
          .map((line) => JSON.parse(line))
          .filter(({ o }) => o === "handed_back" || o === "forwarded");
        if (left.length > 0) throw new Error(`ortresd left work to Node: ${JSON.stringify(left)}`);
      }
    } finally {
      await backend?.stop();
      bitbucket.close();
    }
  },
};
