// Preloaded with `--import`, it makes `node version` and `node tunnel ...` answer as cloudflared
// does, so that Node's own program can stand in for it on every system. It does nothing in others.
// `SCENARIO_CLOUDFLARED` is a folder: `starts` gets a line for each tunnel, and `ingress.json` has
// the rules that Cloudflare would send.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

const folder = process.env.SCENARIO_CLOUDFLARED;
const command = NodePath.basename(process.argv[1] ?? "");

if (folder && command === "version") {
  process.stdout.write("cloudflared version 9999.1.0 (built 2026-01-01-0000 UTC)\n");
  process.exit(0);
}

if (folder && command === "tunnel") {
  const start = { pid: process.pid, args: process.argv.slice(2), token: process.env.TUNNEL_TOKEN };
  NodeFS.appendFileSync(NodePath.join(folder, "starts"), `${JSON.stringify(start)}\n`);
  const server = NodeHttp.createServer((request, response) => {
    const body =
      request.url === "/ready"
        ? { status: 200, readyConnections: 4, connectorId: "fake" }
        : {
            version: 1,
            config: {
              ingress: JSON.parse(NodeFS.readFileSync(NodePath.join(folder, "ingress.json"))),
            },
          };
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify(body));
  });
  const say = (line) => process.stderr.write(`2026-01-01T00:00:00Z INF ${line}\n`);
  server.listen(0, "127.0.0.1", () => {
    say(`Starting metrics server on 127.0.0.1:${server.address().port}/metrics`);
    say("Registered tunnel connection connIndex=0 location=fake protocol=quic");
  });
  // Without this Node goes on to load a program named `tunnel`.
  await new Promise(() => {});
}
