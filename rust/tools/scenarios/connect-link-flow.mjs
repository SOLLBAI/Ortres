/**
 * A server that is linked with Ortres Connect, against a relay and a cloudflared of its own on this
 * machine: linked, restarted, killed while it links, given a new tunnel, unlinked. With
 * `--rust-auth` ortresd does all of it, else Node.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeHttps from "node:https";
import * as NodeModule from "node:module";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { authClient, bearer, comparable } from "./auth-requests.mjs";
import { sleep } from "./harness.mjs";
import { nodeRoot } from "./node-reference.mjs";

const CREDENTIAL = "scenario-environment-credential";
const HOLD = { publishAgentActivity: false, holdWebhooksWhileOffline: true };
// A server whose address changed waits up to 30 seconds before it asks the relay.
const PATIENCE_MS = 60_000;

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

async function until(what, read) {
  const started = Date.now();
  for (;;) {
    const value = await read();
    if (value) return value;
    if (Date.now() - started > PATIENCE_MS) throw new Error(`Waited too long: ${what}`);
    await sleep(100);
  }
}

/** A certificate for `localhost`, made by the server's own code. */
async function certificate(repoRoot, folder) {
  const server = NodePath.join(nodeRoot, "apps/server");
  const { resolve } = NodeModule.createRequire(NodePath.join(server, "package.json"));
  const load = (file) => import(NodeURL.pathToFileURL(file).href);
  const [Effect, NodeServices, pki] = await Promise.all([
    load(resolve("effect/Effect")),
    load(resolve("@effect/platform-node/NodeServices")),
    load(NodePath.join(server, "src/auth/MtlsPki.ts")),
  ]);
  return Effect.runPromise(
    pki.ensureLocalMtlsPki({ mtlsDir: folder }).pipe(Effect.provide(NodeServices.layer)),
  );
}

const claimsOf = (jwt) => JSON.parse(Buffer.from(jwt.split(".")[1], "base64url").toString());

/** The relay, and the public address of the tunnel, which leads nowhere else. */
async function startRelay({ caCertPem, serverCertPem, serverKeyPem }, folder) {
  const asked = [];
  const state = {
    /** The answer to a server that says which tunnel it has. */
    tunnel: "ready",
    /** Set while that answer is kept back. */
    held: undefined,
  };
  const answer = (path, body) => {
    if (path === "/.well-known/t3/environment") return {};
    if (path.endsWith("/hooks/wake")) return { pending: false };
    if (path.endsWith("/tunnel/recovery")) return { status: state.tunnel };
    if (path.endsWith("/tunnel")) {
      state.tunnel = "ready";
      return {
        endpoint: {
          httpBaseUrl: origin,
          wsBaseUrl: origin.replace(/^https/, "wss"),
          providerKind: "cloudflare_tunnel",
        },
        endpointRuntime: tunnel("second"),
      };
    }
    if (path.endsWith("/link-preferences")) return body;
    if (path.endsWith("/live-activity-preference")) return { ok: true };
    return undefined;
  };
  const server = NodeHttps.createServer(
    { ca: caCertPem, cert: serverCertPem, key: serverKeyPem },
    async (request, response) => {
      let text = "";
      for await (const chunk of request) text += chunk;
      const path = request.url;
      const body = text === "" ? undefined : JSON.parse(text);
      asked.push({
        method: request.method,
        path: path.replace(/^(\/v1\/environments\/)[^/]+/, "$1<environment>"),
        isAuthorized: request.headers.authorization === `Bearer ${CREDENTIAL}`,
        body,
      });
      if (body?.origin !== undefined) {
        const { localHttpHost, localHttpPort } = body.origin;
        const ingress = [
          { hostname: host, service: `http://${localHttpHost}:${localHttpPort}` },
          { service: "http_status:404" },
        ];
        NodeFS.writeFileSync(NodePath.join(folder, "ingress.json"), JSON.stringify(ingress));
      }
      if (path.endsWith("/tunnel/recovery") && state.held !== undefined) {
        state.held();
        return;
      }
      const result = answer(path, body);
      response.statusCode = result === undefined ? 404 : 200;
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify(result ?? {}));
    },
  );
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const host = `localhost:${server.address().port}`;
  const origin = `https://${host}`;
  return {
    origin,
    asked,
    state,
    /** Resolves when a server waits for an answer about its tunnel, which it then never gets. */
    hold: () => new Promise((resolve) => (state.held = resolve)),
    close: () => {
      server.closeAllConnections();
      return new Promise((resolve) => server.close(resolve));
    },
  };
}

const tunnel = (name) => ({
  providerKind: "cloudflare_tunnel",
  connectorToken: `scenario-connector-${name}`,
  tunnelId: `tunnel-${name}`,
  tunnelName: `ortres-${name}`,
});

const isAlive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

export const connectLinkFlow = {
  name: "connect-link",
  async run({ startPeer, repoRoot }, record) {
    const folder = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-connect-"));
    const starts = NodePath.join(folder, "starts");
    NodeFS.writeFileSync(starts, "");
    let relay;
    let backend;
    let tmp;
    try {
      const issued = await certificate(repoRoot, NodePath.join(folder, "tls"));
      relay = await startRelay(issued, folder);
      const hook = new URL("./fake-cloudflared.mjs", import.meta.url).href;
      const prepare = () => ({
        env: {
          ORTRES_RELAY_URL: relay.origin,
          NODE_EXTRA_CA_CERTS: issued.paths.caCertPath,
          ORTRES_CLOUDFLARED_PATH: process.execPath,
          NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ""} --import=${hook}`,
          SCENARIO_CLOUDFLARED: folder,
        },
      });
      backend = await startPeer({ prepare });
      tmp = backend.tmp;
      const { token } = backend;
      // No session gets the right to link unless it is asked for.
      const owner = bearer(
        await authClient(backend, repoRoot, record).cli(
          "session",
          "issue",
          "--token-only",
          "--scope",
          "relay:read",
          "--scope",
          "relay:write",
          "--scope",
          "relay:configure",
        ),
      );
      const { publicKey } = NodeCrypto.generateKeyPairSync("ed25519");
      const link = {
        relayUrl: relay.origin,
        cloudUserId: "scenario-user",
        environmentCredential: CREDENTIAL,
        cloudMintPublicKey: publicKey.export({ type: "spki", format: "pem" }),
        endpointRuntime: tunnel("first"),
      };

      const mask = (value) =>
        JSON.parse(
          JSON.stringify(comparable(value))
            .replaceAll(relay.origin, "<relay>")
            .replaceAll(new URL(relay.origin).host, "<tunnel>")
            .replaceAll(/"(pid|localHttpPort)":\d+/g, '"$1":"<number>"')
            .replaceAll(/"checkedAt":"[^"]+"/g, '"checkedAt":"<time>"'),
        );
      const ask = async (step, status, method, path, json) => {
        const auth = authClient(backend, repoRoot, (name, value) => record(name, mask(value)));
        const options = { headers: owner, json };
        return (await auth.call(step, status, method, `/api/connect/${path}`, options)).body;
      };
      const tunnels = () =>
        NodeFS.readFileSync(starts, "utf8")
          .split("\n")
          .filter(Boolean)
          .map((line) => JSON.parse(line));
      const running = () => tunnels().filter(({ pid }) => isAlive(pid));
      const noTunnel = () => until("the tunnel ends", () => running().length === 0);

      let read = 0;
      /** What the relay was asked about the tunnel since the last time, each thing once. */
      const relayCalls = () => {
        const calls = relay.asked
          .slice(read)
          .filter(({ path }) => /\/tunnel|preference/.test(path));
        read = relay.asked.length;
        const noted = calls.map(({ body: { proof, ...body }, ...call }) => {
          if (proof === undefined) return JSON.stringify({ ...call, body });
          const { iat, exp, jti, iss, sub, environmentId, ...claims } = claimsOf(proof);
          check(iss === `t3-env:${environmentId}` && sub === environmentId, "Another issuer");
          check(typeof jti === "string" && exp - iat === 60, "Another lifetime of a proof");
          return JSON.stringify(mask({ ...call, body, claims }));
        });
        return [...new Set(noted)].map((call) => JSON.parse(call));
      };
      /** One tunnel that others reach, and what led to it. */
      const linked = async (step) => {
        // The last check may be of the tunnel before, so the one that runs has a say too.
        const state = await until("one tunnel is reachable", async () => {
          const now = await ask(undefined, 200, "GET", "link-state");
          const isReachable = now.reachability?.status === "reachable" && now.tunnelHostname;
          return isReachable && running().length === 1 && now;
        });
        const [connector] = running();
        record(`${step}: state`, mask(state));
        record(`${step}: tunnel`, { args: connector.args, token: connector.token });
        record(`${step}: relay`, relayCalls());
      };
      const unlinked = async (step) => {
        // The last check may still be of the tunnel that ended.
        const { reachability: _, ...state } = await ask(undefined, 200, "GET", "link-state");
        record(`${step}: state`, mask(state));
        await noTunnel();
        record(`${step}: relay`, relayCalls());
      };
      const wakes = () => relay.asked.filter(({ path }) => path.endsWith("/hooks/wake")).length;

      await unlinked("new");

      // Killed before the relay confirms the tunnel: half linked, and nothing runs.
      const isHeld = relay.hold();
      const halfway = ask(undefined, 200, "POST", "relay-config", link).then(
        () => "answered",
        (error) => (/^HTTP|: HTTP/.test(error.message) ? error.message : "no answer"),
      );
      const early = await Promise.race([isHeld, halfway]);
      check(early === undefined, `The relay was not asked: ${early}`);
      record("killed while linking: tunnels", running().length);
      let crashed = backend;
      backend = undefined;
      await crashed.crash(async () => {
        record("killed while linking: link", await halfway);
      });
      relay.state.held = undefined;
      await noTunnel();
      record("killed while linking: relay", relayCalls());
      backend = await startPeer({ prepare, tmp, token });
      await linked("restarted after that");

      await ask("link again", 200, "POST", "relay-config", link);
      await linked("linked");
      await ask("another account", 409, "POST", "relay-config", { ...link, cloudUserId: "other" });
      await ask("preferences", 200, "POST", "preferences", HOLD);
      await ask("live activities", 200, "POST", "live-activity-preference", {
        liveActivitiesEnabled: true,
      });
      await linked("after what was refused");

      // Killed with a tunnel, whose address then changes, and which the relay gave up meanwhile.
      const wakesBefore = wakes();
      crashed = backend;
      backend = undefined;
      await crashed.crash(async () => {});
      await noTunnel();
      relay.state.tunnel = "recovery_required";
      backend = await startPeer({ prepare, tmp, token });
      await linked("killed with a tunnel");
      await until("the relay delivers held webhooks", () => wakes() > wakesBefore);

      await ask("unlink", 200, "POST", "unlink");
      await unlinked("unlinked");
      crashed = backend;
      backend = undefined;
      await crashed.crash(async () => {});
      const before = tunnels().length;
      backend = await startPeer({ prepare, tmp, token });
      await unlinked("killed without a link");

      await ask("publish only", 200, "POST", "relay-config", { ...link, endpointRuntime: null });
      await unlinked("publish only");
      crashed = backend;
      backend = undefined;
      await crashed.stop({ keep: true });
      backend = await startPeer({ prepare, tmp, token });
      await unlinked("publish only, restarted");
      check(tunnels().length === before, "A tunnel ran without being asked for");
    } finally {
      if (backend !== undefined) await backend.stop();
      else if (tmp !== undefined) NodeFS.rmSync(tmp, { recursive: true, force: true });
      await relay?.close();
      NodeFS.rmSync(folder, { recursive: true, force: true });
    }
  },
};
