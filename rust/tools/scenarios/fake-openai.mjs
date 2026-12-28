// Stands in for OpenAI's sign-in on this machine. It takes a code and a refresh token once each,
// and remembers everything secret it gave out.
import * as NodeCrypto from "node:crypto";
import * as NodeHttp from "node:http";

const ISSUER = "https://auth.openai.com";
/** Set by fake-openai-reroute.mjs on what Node sends. ortresd's own requests lack it. */
export const NODE_HEADER = "x-scenario-node";
/** A token is renewed in its last minute, so each use of one of these renews it. */
const LIFETIME_SECONDS = 30;
const SCOPE = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

const base64Url = (value) => Buffer.from(value).toString("base64url");
const challengeOf = (verifier) =>
  NodeCrypto.createHash("sha256").update(verifier).digest("base64url");

export async function startFakeOpenai() {
  const { privateKey, publicKey } = NodeCrypto.generateKeyPairSync("ec", { namedCurve: "P-256" });
  const secrets = new Set();
  const codes = new Map();
  const refreshTokens = new Map();
  const accessTokens = new Set();
  const renewals = [];
  const signIns = [];
  const problems = [];
  const signOuts = [];
  let clients = 0;
  let held;

  const secret = (kind) => {
    const value = `scenario-${kind}-${NodeCrypto.randomBytes(18).toString("hex")}`;
    secrets.add(value);
    return value;
  };
  const idToken = (clientId, nonce) => {
    const now = Math.floor(Date.now() / 1000);
    const head = base64Url(JSON.stringify({ alg: "ES256", kid: "scenario", typ: "JWT" }));
    const claims = {
      iss: ISSUER,
      aud: clientId,
      sub: "scenario-user",
      email: "scenario@example.invalid",
      iat: now,
      exp: now + 3600,
      nonce,
    };
    const signed = `${head}.${base64Url(JSON.stringify(claims))}`;
    const signature = NodeCrypto.sign("sha256", Buffer.from(signed), {
      key: privateKey,
      dsaEncoding: "ieee-p1363",
    });
    const token = `${signed}.${signature.toString("base64url")}`;
    secrets.add(token);
    return token;
  };
  const grant = (clientId) => {
    const accessToken = secret("access");
    const refreshToken = secret("refresh");
    accessTokens.add(accessToken);
    refreshTokens.set(refreshToken, { clientId, spent: false });
    return {
      access_token: accessToken,
      refresh_token: refreshToken,
      token_type: "Bearer",
      expires_in: LIFETIME_SECONDS,
      scope: SCOPE,
    };
  };
  const refused = (error) => [400, { error }];

  const signIn = (form, from) => {
    const asked = codes.get(form.get("code"));
    codes.delete(form.get("code"));
    if (
      asked === undefined ||
      asked.clientId !== form.get("client_id") ||
      asked.redirectUri !== form.get("redirect_uri") ||
      asked.challenge !== challengeOf(form.get("code_verifier") ?? "")
    ) {
      problems.push(`a code that was not given out, from ${from}`);
      return refused("invalid_grant");
    }
    signIns.push(from);
    const { clientId, nonce } = asked;
    return [200, { ...grant(clientId), id_token: idToken(clientId, nonce) }];
  };
  const renew = (form, from) => {
    const known = refreshTokens.get(form.get("refresh_token"));
    if (known === undefined || known.clientId !== form.get("client_id")) {
      problems.push(`an unknown refresh token, from ${from}`);
      return refused("invalid_grant");
    }
    if (known.spent) {
      problems.push(`a spent refresh token, from ${from}`);
      return refused("refresh_token_reused");
    }
    known.spent = true;
    renewals.push(from);
    return [200, grant(known.clientId)];
  };

  const server = NodeHttp.createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const from = request.headers[NODE_HEADER] === undefined ? "ortresd" : "node";
    const url = new URL(request.url, origin);
    const answer = (status, value) => {
      response.writeHead(status, { "content-type": "application/json" });
      response.end(JSON.stringify(value));
    };
    switch (`${request.method} ${url.pathname}`) {
      case "GET /.well-known/openid-configuration": {
        // Node takes no address outside the real one, which its start file brings back here.
        const base = from === "node" ? ISSUER : origin;
        return answer(200, {
          issuer: ISSUER,
          authorization_endpoint: `${base}/api/accounts/authorize`,
          token_endpoint: `${base}/api/accounts/oauth/token`,
          jwks_uri: `${base}/jwks`,
          revocation_endpoint: `${base}/revoke`,
        });
      }
      case "GET /jwks": {
        const key = publicKey.export({ format: "jwk" });
        return answer(200, { keys: [{ ...key, alg: "ES256", kid: "scenario", use: "sig" }] });
      }
      case "GET /api/accounts/authorize": {
        const asked = url.searchParams;
        const registered = asked.get("client_id");
        const clientId =
          registered === "dynamic_agent_client" ? `oaiapp_scenario${++clients}` : registered;
        const code = secret("code");
        codes.set(code, {
          clientId,
          nonce: asked.get("nonce"),
          redirectUri: asked.get("redirect_uri"),
          challenge: asked.get("code_challenge"),
        });
        const back = new URL(asked.get("redirect_uri"));
        back.search = new URLSearchParams({
          code,
          client_id: clientId,
          state: asked.get("state"),
        }).toString();
        response.writeHead(302, { location: back.toString() }).end();
        return;
      }
      case "POST /api/accounts/oauth/token": {
        const form = new URLSearchParams(body);
        if (form.get("grant_type") !== "refresh_token") return answer(...signIn(form, from));
        const pause = held;
        held = undefined;
        if (pause?.point === "before") {
          pause.enter(from);
          await pause.lost;
          return;
        }
        const renewed = renew(form, from);
        if (pause !== undefined) {
          pause.enter(from);
          await pause.lost;
          return;
        }
        return answer(...renewed);
      }
      case "POST /revoke": {
        const known = refreshTokens.get(new URLSearchParams(body).get("token"));
        if (known === undefined || known.spent) problems.push(`a useless sign-out, from ${from}`);
        else known.spent = true;
        signOuts.push(from);
        return answer(200, {});
      }
      case "GET /v1/models": {
        const token = request.headers.authorization?.replace("Bearer ", "");
        if (!accessTokens.has(token)) {
          problems.push("a request for models without a token");
          return answer(401, {});
        }
        return answer(200, {
          models: [{ slug: "scenario-codex", display_name: "Scenario Codex", visibility: "list" }],
        });
      }
      default:
        return answer(404, {});
    }
  });
  server.listen(0, "127.0.0.1");
  await new Promise((resolve) => server.once("listening", resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;

  return {
    origin,
    secrets,
    /** Who asked, as "node" or "ortresd", in order. */
    signIns,
    renewals,
    signOuts,
    problems,
    accessTokens,
    isLive: (refreshToken) => refreshTokens.get(refreshToken)?.spent === false,
    /**
     * The next renewal gets no answer. "before" loses the request, "after" the answer to it, for
     * which its refresh token is spent.
     */
    loseNextRenewal(point) {
      let enter;
      let lose;
      const entered = new Promise((resolve) => (enter = resolve));
      const lost = new Promise((resolve) => (lose = resolve));
      held = { point, enter, lost };
      return { entered, lose };
    },
    /** What a browser does with the address of a sign-in, up to the page it ends on. */
    async browse(address) {
      const url = new URL(address);
      if (url.origin !== origin && url.origin !== ISSUER) {
        throw new Error(`The sign-in is at an unexpected address: ${url.origin}`);
      }
      const approved = await fetch(new URL(`${url.pathname}${url.search}`, origin), {
        redirect: "manual",
      });
      const page = await fetch(approved.headers.get("location"));
      await page.text();
      if (page.status !== 200) throw new Error(`The sign-in ended on HTTP ${page.status}`);
    },
    close() {
      server.close();
      server.closeAllConnections();
    },
  };
}
