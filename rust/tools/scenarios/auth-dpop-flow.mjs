/** Tokens bound to a device key, tickets for sockets, and calls outside a session's scopes. */
import * as NodeCrypto from "node:crypto";

import { ACCESS_TOKEN, authClient, bearer } from "./auth-requests.mjs";

const READ = "orchestration:read";
const OPERATE = "orchestration:operate";
const SETTINGS = "settings:write";
const TICKET = "/api/auth/websocket-ticket/rpc";
const DEVICES = "/api/device-hub/api/devices";

const encode = (value) => Buffer.from(value).toString("base64url");

function deviceKey() {
  const { privateKey, publicKey } = NodeCrypto.generateKeyPairSync("ec", { namedCurve: "P-256" });
  const { kty, crv, x, y } = publicKey.export({ format: "jwk" });
  return { privateKey, jwk: { kty, crv, x, y } };
}

const hashOf = (token) => NodeCrypto.createHash("sha256").update(token).digest("base64url");

/** `skew` is how many seconds the clock of the device is ahead. */
function proof(key, { method = "POST", url, token, skew = 0, ...claims }) {
  const header = { typ: "dpop+jwt", alg: "ES256", jwk: key.jwk };
  const payload = {
    htm: method,
    htu: url,
    jti: NodeCrypto.randomUUID(),
    iat: Math.floor(Date.now() / 1000) + skew,
    ...(token === undefined ? {} : { ath: hashOf(token) }),
    ...claims,
  };
  const signed = `${encode(JSON.stringify(header))}.${encode(JSON.stringify(payload))}`;
  const signature = NodeCrypto.sign("sha256", Buffer.from(signed), {
    key: key.privateKey,
    dsaEncoding: "ieee-p1363",
  });
  return `${signed}.${signature.toString("base64url")}`;
}

/** The answer of a call, or only whether it was let through when the rest is not about scopes. */
const refusal = (exit) =>
  JSON.stringify(exit).includes("EnvironmentAuthorizationError") ? exit : "let through";

export const authDpopFlow = {
  name: "auth-dpop",
  async run({ startPeer, repoRoot }, record) {
    const backend = await startPeer();
    const open = [];
    try {
      const auth = authClient(backend, repoRoot, record);
      const { call, createCode, exchange, upgrade } = auth;
      const { origin } = backend;
      const key = deviceKey();
      const other = deviceKey();
      const connect = async (query) => {
        const socket = await auth.connect(query);
        open.push(socket);
        return socket;
      };

      const tokenUrl = `${origin}/oauth/token`;
      const code = await createCode(undefined, { label: "device" });
      const pairWith = (step, status, dpop, form) =>
        exchange(step, status, code.credential, { headers: { dpop }, ...form });
      await pairWith("pair: not a proof", 401, "nonsense");
      await pairWith("pair: proof for another URL", 401, proof(key, { url: `${origin}/other` }));
      await pairWith("pair: old proof", 401, proof(key, { url: tokenUrl, skew: -330 }));
      const pairing = proof(key, { url: tokenUrl });
      const token = (await pairWith("pair", 200, pairing)).body.access_token;
      await pairWith("pair: the code again", 401, proof(key, { url: tokenUrl }));
      const second = await createCode(undefined, { label: "device again" });
      await exchange("pair: the proof again with another code", 200, second.credential, {
        headers: { dpop: pairing },
      });

      const url = `${origin}${TICKET}`;
      const ask = (step, status, dpop, authorization = `DPoP ${token}`) =>
        call(step, status, "POST", TICKET, {
          headers: { authorization, ...(dpop === undefined ? {} : { dpop }) },
        });
      const good = proof(key, { url, token });
      await ask("valid proof", 200, good);
      await ask("replayed proof", 401, good);
      await ask("no proof", 401);
      await ask("not a proof", 401, "nonsense");
      await ask("proof of another key", 401, proof(other, { url, token }));
      await ask("proof for another URL", 401, proof(key, { url: `${url}x`, token }));
      await ask("proof for the URL with a query", 401, proof(key, { url: `${url}?a=1`, token }));
      await ask("proof for another method", 401, proof(key, { url, token, method: "GET" }));
      await ask(
        "proof for the method in lower case",
        200,
        proof(key, { url, token, method: "post" }),
      );
      await ask("proof without ath", 401, proof(key, { url }));
      await ask("proof with the ath of another token", 401, proof(key, { url, token: "other" }));
      await ask("proof without an id", 401, proof(key, { url, token, jti: "" }));
      const [head, payload, signature] = proof(key, { url, token }).split(".");
      const flipped = Buffer.from(signature, "base64url");
      flipped[40] ^= 1;
      const badSignature = `${head}.${payload}.${flipped.toString("base64url")}`;
      await ask("proof with a changed signature", 401, badSignature);
      await ask("clock 280 seconds behind", 200, proof(key, { url, token, skew: -280 }));
      await ask("clock 280 seconds ahead", 200, proof(key, { url, token, skew: 280 }));
      await ask("clock 330 seconds behind", 401, proof(key, { url, token, skew: -330 }));
      await ask("clock 330 seconds ahead", 401, proof(key, { url, token, skew: 330 }));
      await ask("bound token as a bearer", 401, undefined, `Bearer ${token}`);
      await ask(
        "bound token as a bearer with a proof",
        401,
        proof(key, { url, token }),
        `Bearer ${token}`,
      );
      const plain = backend.token;
      const plainProof = proof(key, { url, token: plain });
      await ask("bearer token as a bound one", 401, plainProof, `DPoP ${plain}`);
      const stateUrl = `${origin}/api/auth/session`;
      const state = (step, dpop) =>
        call(step, 200, "GET", "/api/auth/session", {
          headers: { authorization: `DPoP ${token}`, dpop },
        });
      await state("state: valid proof", proof(key, { method: "GET", url: stateUrl, token }));
      await state(
        "state: proof of another key",
        proof(other, { method: "GET", url: stateUrl, token }),
      );

      const renew = (step, status, dpop, form = {}) =>
        exchange(step, status, token, {
          subject_token_type: ACCESS_TOKEN,
          headers: { dpop },
          ...form,
        });
      const renewal = proof(key, { url: tokenUrl });
      const renewed = (await renew("renew", 200, renewal)).body.access_token;
      await renew("renew: replayed proof", 401, renewal);
      await renew("renew: another key", 401, proof(other, { url: tokenUrl }));
      await renew("renew: with scopes", 400, proof(key, { url: tokenUrl }), { scope: READ });
      const askWith = (name) =>
        ask(name, 200, proof(key, { url, token: renewed }), `DPoP ${renewed}`);
      await askWith("renewed token");
      await ask("the token before the renewal", 200, proof(key, { url, token }));

      const boundTicket = async (use) => {
        const path = `/api/auth/websocket-ticket${use}`;
        const dpop = proof(key, { url: `${origin}${path}`, token });
        return auth.ticketFor({ authorization: `DPoP ${token}`, dpop }, use);
      };
      const socket = { method: "GET", url: `${origin}/ws` };
      const wsTicket = await boundTicket("/rpc");
      const forTicket = { ...socket, token: wsTicket };
      await upgrade("bound ticket: no proof", 401, { wsTicket });
      await upgrade("bound ticket: another key", 401, { wsTicket, dpop: proof(other, forTicket) });
      const forToken = proof(key, { ...socket, token });
      await upgrade("bound ticket: ath of the token", 401, { wsTicket, dpop: forToken });
      const dpop = proof(key, forTicket);
      await (await connect({ wsTicket, dpop })).close();
      await upgrade("bound ticket: replayed proof", 401, { wsTicket, dpop });
      await upgrade("bound ticket: again with a new proof", 101, {
        wsTicket,
        dpop: proof(key, forTicket),
      });
      await upgrade(
        "bound ticket: proof in a header",
        101,
        { wsTicket },
        {
          dpop: proof(key, forTicket),
        },
      );
      await upgrade("media ticket of a bound session on /ws", 401, {
        wsTicket: await boundTicket("/media"),
      });
      await upgrade("ticket without a use of a bound session", 101, {
        wsTicket: await boundTicket(""),
      });

      const admin = bearer(plain);
      const rpc = await auth.ticketFor(admin);
      const media = await auth.ticketFor(admin, "/media");
      const either = await auth.ticketFor(admin, "");
      await upgrade("ticket: first use", 101, { wsTicket: rpc });
      await upgrade("ticket: second use", 101, { wsTicket: rpc });
      await upgrade("ticket: for media on /ws", 401, { wsTicket: media });
      await upgrade("ticket: without a use on /ws", 101, { wsTicket: either });
      await upgrade("ticket: not one", 401, { wsTicket: "nonsense" });
      await upgrade("ticket: a session token", 401, { wsTicket: plain });
      await upgrade("ticket: none", 401, {});
      await upgrade("no ticket, a bearer token", 101, {}, admin);
      await upgrade("bad ticket, a bearer token", 401, { wsTicket: "nonsense" }, admin);
      await upgrade("another protocol", 426, { wsTicket: rpc, orchestrationProtocol: "1" });
      // No simulator hub runs, which only a request that was let in finds out.
      const mediaRoute = (step, status, wsTicket) =>
        call(step, status, "GET", `${DEVICES}?${new URLSearchParams({ wsTicket })}`);
      await mediaRoute("media route: its ticket", 503, media);
      await mediaRoute("media route: a ticket for /ws", 401, rpc);
      await mediaRoute("media route: a ticket without a use", 503, either);
      await call("ticket for another use", 400, "POST", "/api/auth/websocket-ticket/other", {
        headers: admin,
      });
      await call("ticket as a bearer", 401, "POST", TICKET, { headers: bearer(rpc) });

      const session = async (label, scopes) =>
        connect({ wsTicket: await auth.ticketFor(bearer(await auth.pair(label, scopes))) });
      const threads = await session("threads only", [READ, OPERATE]);
      const settings = await session("settings only", [READ, SETTINGS]);
      const attempt = async (step, client, allowed, method, payload) => {
        const answer = refusal(await client.request(method, payload));
        record(step, answer);
        if ((answer === "let through") !== allowed) {
          throw new Error(`${step}: ${JSON.stringify(answer)}`);
        }
      };
      const script = {
        id: "scenario",
        name: "Scenario",
        command: "exit 0",
        icon: "play",
        runOnWorktreeCreate: false,
      };
      const update = (fields) => ({
        type: "project.update",
        commandId: "command:auth-scopes",
        projectId: "project:auth-scopes",
        ...fields,
      });
      const provider = { patch: { providerInstances: {} } };
      await attempt("threads: read settings", threads, true, "server.getSettings", {});
      await attempt("threads: open a terminal", threads, false, "terminal.open", {
        threadId: "thread:auth-scopes",
        terminalId: "default",
        cwd: backend.tmp,
      });
      await attempt(
        "threads: rename a project",
        threads,
        true,
        "projects.mutate",
        update({ title: "x" }),
      );
      await attempt(
        "threads: save a script",
        threads,
        false,
        "projects.mutate",
        update({ scripts: [script] }),
      );
      await attempt("threads: a setting", threads, false, "server.updateSettings", {
        patch: { newWorktreesStartFromOrigin: true },
      });
      await attempt("threads: an unknown setting", threads, false, "server.updateSettings", {
        patch: { noSuchSetting: true },
      });
      await attempt("threads: a provider", threads, false, "server.updateSettings", provider);
      await attempt("settings: a setting", settings, true, "server.updateSettings", {
        patch: { newWorktreesStartFromOrigin: true },
      });
      await attempt("settings: an unknown setting", settings, true, "server.updateSettings", {
        patch: { noSuchSetting: true },
      });
      await attempt("settings: a provider", settings, false, "server.updateSettings", provider);
      await attempt("settings: a script", settings, false, "server.updateSettings", {
        patch: { defaultProjectScripts: [script] },
      });
      await attempt(
        "settings: rename a project",
        settings,
        false,
        "projects.mutate",
        update({ title: "x" }),
      );
    } finally {
      for (const socket of open) socket.close();
      await backend.stop();
    }
  },
};
