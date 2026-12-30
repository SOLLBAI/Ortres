/** Pairing codes and the sessions they are exchanged for, on a server of its own. */
import { ACCESS_TOKEN, authClient, bearer } from "./auth-requests.mjs";

const READ = "orchestration:read";
const OPERATE = "orchestration:operate";
const FILES = "filesystem:read";
const NOBODY = "00000000-0000-4000-8000-000000000000";

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

export const authPairingFlow = {
  name: "auth-pairing",
  async run({ startPeer, repoRoot }, record) {
    const backend = await startPeer();
    try {
      const auth = authClient(backend, repoRoot, record);
      const { call, exchange, createCode, cli } = auth;
      const admin = bearer(backend.token);
      const state = async (step, headers) =>
        (await call(step, 200, "GET", "/api/auth/session", { headers })).body;
      const createAs = (step, status, headers, json) =>
        call(step, status, "POST", "/api/auth/pairing-token", { headers, json });
      const browser = (step, status, credential, headers) =>
        call(step, status, "POST", "/api/auth/browser-session", { headers, json: { credential } });
      const cookieOf = (answer) => ({ cookie: answer.headers.getSetCookie()[0].split(";")[0] });
      const signedIn = async (step, headers, expected) => {
        const { authenticated } = await state(step, headers);
        check(authenticated === expected, `${step}: signed in is ${authenticated}`);
      };

      await signedIn("state: no credential", {}, false);
      await signedIn("state: not a token", bearer("nonsense"), false);
      await signedIn("state: a changed token", bearer(`${backend.token}x`), false);
      await signedIn("state: signed in", admin, true);
      await signedIn(
        "state: lower case scheme",
        { authorization: `bearer ${backend.token}` },
        true,
      );
      await createAs("create: no credential", 401, {}, {});
      await createAs("create: not a token", 401, bearer("nonsense"), {});

      // The CLI makes a code beside the server, which must know it at once.
      const [printed, late] = await Promise.all(
        [
          ["--label", "from the CLI"],
          ["--ttl", "1ms"],
        ].map(async (flags) => JSON.parse(await cli("pairing", "create", "--json", ...flags))),
      );
      record("CLI code: grant", { label: printed.label, scopes: printed.scopes });
      const first = await browser("CLI code: browser session", 200, printed.credential);
      const cookie = cookieOf(first);
      await browser("CLI code: second browser", 401, printed.credential);
      await exchange("CLI code: then as a token", 401, printed.credential);
      await signedIn("cookie: state", cookie, true);

      const shown = await createCode("HTTP code: create", { label: "from HTTP" });
      const token = (await exchange("HTTP code: token", 200, shown.credential)).body.access_token;
      await exchange("HTTP code: second token", 401, shown.credential);
      await browser("HTTP code: then as a browser", 401, shown.credential);
      await signedIn("token: state", bearer(token), true);
      const typed = await createCode(undefined);
      await exchange("a code in lower case", 200, typed.credential.toLowerCase());
      const spaced = await createCode(undefined);
      await exchange("a code with spaces around it", 200, `  ${spaced.credential} `);
      const twice = await createCode(undefined);
      const race = await Promise.allSettled(
        Array.from({ length: 6 }, () => exchange(undefined, 200, twice.credential)),
      );
      const winners = race.filter(({ status }) => status === "fulfilled").length;
      record("a code used by six at once", { winners });
      check(winners === 1, `${winners} clients used one code`);

      await call("cookie: ticket from its own origin", 200, "POST", "/api/auth/websocket-ticket", {
        headers: { ...cookie, origin: backend.origin },
      });
      const foreign = { origin: "http://127.0.0.1:9" };
      await call("cookie: ticket from another origin", 401, "POST", "/api/auth/websocket-ticket", {
        headers: { ...cookie, ...foreign },
      });
      await signedIn("cookie: state from another origin", { ...cookie, ...foreign }, false);
      await signedIn("token: state from another origin", { ...bearer(token), ...foreign }, true);
      const name = cookie.cookie.split("=")[0];
      await signedIn("cookie as a token", bearer(cookie.cookie.slice(name.length + 1)), true);
      await signedIn("token as a cookie", { cookie: `${name}=${token}` }, true);
      await signedIn("bad cookie, good token", { cookie: `${name}=x`, ...bearer(token) }, false);
      await signedIn("good cookie, bad token", { ...cookie, ...bearer("nonsense") }, true);
      const again = await createCode(undefined);
      const replaced = cookieOf(await browser("cookie: pair again", 200, again.credential, cookie));
      await signedIn("cookie: the one before", cookie, false);
      await signedIn("cookie: the new one", replaced, true);

      const revoke = (step, status, id, headers = admin) =>
        call(step, status, "POST", "/api/auth/pairing-links/revoke", { headers, json: { id } });
      const taken = await createCode(undefined);
      await revoke("revoke over HTTP", 200, taken.id);
      await revoke("revoke over HTTP again", 200, taken.id);
      await revoke("revoke an unknown code", 200, NOBODY);
      await exchange("a revoked code as a token", 401, taken.credential);
      await browser("a revoked code in a browser", 401, taken.credential);
      const takenByCli = await createCode(undefined);
      record("revoke with the CLI", await cli("pairing", "revoke", takenByCli.id));
      record("revoke with the CLI again", await cli("pairing", "revoke", takenByCli.id));
      await exchange("a code the CLI revoked", 401, takenByCli.credential);
      await exchange("an expired code", 401, late.credential);

      const narrow = await createCode("narrow code: create", { scopes: [READ, FILES] });
      await exchange("narrow code: nothing it holds", 400, narrow.credential, { scope: OPERATE });
      await exchange("narrow code: unknown scope", 400, narrow.credential, { scope: "all" });
      await exchange("narrow code: retired scope", 400, narrow.credential, {
        scope: "review:write",
      });
      const some = await exchange("narrow code: more than it holds", 200, narrow.credential, {
        scope: `${READ} ${OPERATE} access:write`,
      });
      check(some.body.scope === READ, `The code gave ${some.body.scope}`);
      const reader = bearer(some.body.access_token);
      await signedIn("narrow session: state", reader, true);
      await createAs("narrow session: create a code", 403, reader, { scopes: [READ] });
      await revoke("narrow session: revoke a code", 403, NOBODY, reader);
      const sharer = bearer(await auth.pair("sharer", [READ, "access:write"]));
      await createAs("sharing session: what it holds", 200, sharer, { scopes: [READ] });
      await createAs("sharing session: more than it holds", 403, sharer, {
        scopes: [READ, OPERATE],
      });
      await createAs("sharing session: the default scopes", 403, sharer, {});
      await createAs("sharing session: an agent's code", 403, sharer, { access: "full-access" });
      await createAs("create: no scopes", 400, admin, { scopes: [] });
      await createAs("create: a scope twice", 400, admin, { scopes: [READ, READ] });
      await createAs("create: unknown scope", 400, admin, { scopes: ["all"] });
      const agent = await createCode("agent code: create", { access: "read-only" });
      check(agent.credential.startsWith("READ-"), "An agent's code does not name its level");
      await exchange("agent code: as a token", 401, agent.credential);

      const token400 = (step, form) => exchange(step, 400, "nonsense", form);
      await exchange("exchange: unknown code", 401, "nonsense");
      await token400("exchange: other grant type", { grant_type: "authorization_code" });
      await token400("exchange: other token type", { subject_token_type: "nonsense" });
      await token400("exchange: empty code", { subject_token: "" });
      await exchange("exchange: a token without a proof", 401, token, {
        subject_token_type: ACCESS_TOKEN,
      });
    } finally {
      await backend.stop();
    }
  },
};
