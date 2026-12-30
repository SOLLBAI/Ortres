/** What the `auth-*` flows share: requests, sockets, the CLI, and records without secrets. */
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeHttp from "node:http";

import { createRpcClient, offlineEnv, sanitizedEnv, sleep } from "./harness.mjs";
import { nodeBin } from "./node-reference.mjs";

export const ACCESS_TOKEN = "urn:ietf:params:oauth:token-type:access_token";
const BOOTSTRAP = "urn:t3:params:oauth:token-type:environment-bootstrap";
const TOKEN_EXCHANGE = "urn:ietf:params:oauth:grant-type:token-exchange";

const HEADERS = ["www-authenticate", "cache-control", "pragma", "content-type"];
const SECRETS = new Set([
  "credential",
  "access_token",
  "ticket",
  "token",
  "csrfToken",
  // The address an app is sent back to, with its code.
  "redirectTo",
]);

/**
 * Whole minutes left, rounded up, so that a run may take most of a minute. A second is left out: on
 * Windows the clock here can be a little behind the one ortresd reads, which would add a minute.
 */
const minutesUntil = (time) =>
  `<${Math.ceil((Date.parse(time) - Date.now() - 1_000) / 60_000)} minutes>`;

const maskCookieName = (text) => text.replace(/t3_session_\d+_[0-9a-f]{12}/g, "<COOKIE>");

/** Leaves out secrets and what differs from run to run, and keeps how long a thing lasts. */
export function comparable(value, key) {
  if (Array.isArray(value)) return value.map((item) => comparable(item));
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value).map(([name, item]) => [name, comparable(item, name)]),
    );
  }
  if (SECRETS.has(key)) return `<${key}: ${typeof value}>`;
  if (key === "traceId") return `<${typeof value}>`;
  if (key === "expires_in") return `<${Math.ceil(value / 60)} minutes>`;
  if (key === "expiresAt") return minutesUntil(value);
  return typeof value === "string" ? maskCookieName(value) : value;
}

/** The name and attributes of a `Set-Cookie`, not its value. */
function comparableCookie(cookie) {
  const [pair, ...attributes] = cookie.split("; ");
  const name = maskCookieName(pair.slice(0, pair.indexOf("=")));
  return [
    `${name}=<VALUE>`,
    ...attributes.map((text) => {
      const [attribute, value] = text.split("=");
      return attribute.toLowerCase() === "expires" ? `${attribute}=${minutesUntil(value)}` : text;
    }),
  ];
}

const parse = (text) => {
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
};

export const bearer = (token) => ({ authorization: `Bearer ${token}` });

export function assertStatus(step, answer, status) {
  if (answer.status !== status) {
    const body = JSON.stringify(comparable(answer.body));
    throw new Error(`${step}: HTTP ${answer.status} instead of ${status}: ${body}`);
  }
  return answer;
}

/** `record` gets the comparable answer of each request that has a step name. */
export function authClient(backend, repoRoot, record) {
  const { origin, home, tmp } = backend;

  const note = (step, answer) => {
    const headers = Object.fromEntries(
      HEADERS.flatMap((name) =>
        answer.headers.has(name) ? [[name, answer.headers.get(name)]] : [],
      ),
    );
    const cookies = answer.headers.getSetCookie().map(comparableCookie);
    record(step, {
      status: answer.status,
      headers: { ...headers, ...(cookies.length > 0 ? { "set-cookie": cookies } : {}) },
      body: comparable(answer.body),
    });
  };

  /** Fails unless the server answers with `status`. */
  async function call(step, status, method, path, { headers = {}, json, form } = {}) {
    const options = { method, headers: { ...headers }, redirect: "manual" };
    if (json !== undefined) {
      options.headers["content-type"] = "application/json";
      options.body = JSON.stringify(json);
    } else if (form !== undefined) {
      options.body = new URLSearchParams(form);
    }
    const response = await fetch(`${origin}${path}`, options);
    const answer = {
      status: response.status,
      headers: response.headers,
      body: parse(await response.text()),
    };
    if (step !== undefined) note(step, answer);
    return assertStatus(step ?? path, answer, status);
  }

  const exchange = (step, status, code, { headers, ...form } = {}) =>
    call(step, status, "POST", "/oauth/token", {
      headers,
      form: {
        grant_type: TOKEN_EXCHANGE,
        subject_token: code,
        subject_token_type: BOOTSTRAP,
        requested_token_type: ACCESS_TOKEN,
        ...form,
      },
    });

  const createCode = async (step, input = {}, headers = bearer(backend.token)) =>
    (await call(step, 200, "POST", "/api/auth/pairing-token", { headers, json: input })).body;

  /** A bearer token with these scopes, as a device that paired has it. */
  const pair = async (label, scopes) => {
    const { credential } = await createCode(undefined, { label, ...(scopes ? { scopes } : {}) });
    return (await exchange(undefined, 200, credential)).body.access_token;
  };

  const ticketFor = async (headers, use = "/rpc") =>
    (await call(undefined, 200, "POST", `/api/auth/websocket-ticket${use}`, { headers })).body
      .ticket;

  const socketPath = (query) =>
    `/ws?${new URLSearchParams({ orchestrationProtocol: "2", ...query })}`;

  /** What a WebSocket upgrade gets: 101, or the answer that refuses it. */
  const askUpgrade = (query, { headers = {}, at = origin } = {}) =>
    new Promise((resolve, reject) => {
      const request = NodeHttp.request(`${at}${socketPath(query)}`, {
        // The server ends a connection that asked for an upgrade, so none is kept for the next one.
        agent: false,
        headers: {
          connection: "Upgrade",
          upgrade: "websocket",
          "sec-websocket-version": "13",
          "sec-websocket-key": Buffer.alloc(16, 1).toString("base64"),
          ...headers,
        },
      });
      request.on("error", reject);
      request.on("upgrade", (response, socket) => {
        socket.on("error", () => {});
        socket.destroy();
        resolve({ status: response.statusCode, headers: new Headers(), body: "" });
      });
      request.on("response", (response) => {
        let text = "";
        response.setEncoding("utf8");
        response.on("data", (data) => (text += data));
        response.on("end", () =>
          resolve({
            status: response.statusCode,
            headers: new Headers(
              HEADERS.flatMap((name) =>
                response.headers[name] === undefined ? [] : [[name, response.headers[name]]],
              ),
            ),
            body: parse(text),
          }),
        );
      });
      request.end();
    });

  async function upgrade(step, status, query, headers) {
    const answer = await askUpgrade(query, { headers });
    note(step, answer);
    return assertStatus(step, answer, status);
  }

  /** An open socket and how it will end. `at` is another address of the server. */
  async function connect(query, at = origin) {
    const client = createRpcClient(`${at.replace(/^http/, "ws")}${socketPath(query)}`);
    const closed = new Promise((resolve) => {
      client.ws.addEventListener("close", ({ code, reason, wasClean }) =>
        resolve({ code, reason, wasClean }),
      );
    });
    await client.ready;
    return {
      ...client,
      closed: () => Promise.race([closed, sleep(5000).then(() => "still open after 5 seconds")]),
    };
  }

  /** `t3 auth ...` in a process of its own, without blocking the sockets of this one. */
  async function cli(...args) {
    const child = NodeChildProcess.spawn(
      process.execPath,
      [nodeBin, "auth", ...args, "--base-dir", home],
      {
        cwd: repoRoot,
        env: sanitizedEnv(offlineEnv(tmp)),
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
      },
    );
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (data) => (stdout += data));
    child.stderr.on("data", (data) => (stderr += data));
    const code = await new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("close", resolve);
    });
    if (code !== 0) throw new Error(`t3 auth ${args[0]} ${args[1]} ended with ${code}: ${stderr}`);
    return stdout.trim();
  }

  return { call, exchange, createCode, pair, ticketFor, askUpgrade, upgrade, connect, cli };
}

const CALLBACK = "http://127.0.0.1/callback";

/** An app that signs in to `/mcp` with OAuth; with `link`, another environment that links here. */
export async function mcpApp({ call }, { link = false } = {}) {
  const { client_id } = (
    await call(undefined, 201, "POST", "/oauth/mcp/register", {
      json: {
        client_name: "Scenario client",
        redirect_uris: [CALLBACK],
        ...(link ? { software_id: "t3code-peer-link" } : {}),
      },
    })
  ).body;
  const verifier = NodeCrypto.randomBytes(32).toString("base64url");
  const authorization = {
    response_type: "code",
    client_id,
    redirect_uri: CALLBACK,
    code_challenge: NodeCrypto.createHash("sha256").update(verifier).digest("base64url"),
    code_challenge_method: "S256",
  };
  return {
    authorization,
    /** The code that the app gets once its owner decided so. */
    async decide(decision, headers) {
      const { body } = await call(undefined, 200, "POST", "/oauth/mcp/decision", {
        headers,
        json: { authorization, decision },
      });
      return new URL(body.redirectTo).searchParams.get("code");
    },
    exchange: (status, code) =>
      call(undefined, status, "POST", "/oauth/mcp/token", {
        form: {
          grant_type: "authorization_code",
          code,
          redirect_uri: CALLBACK,
          client_id,
          code_verifier: verifier,
        },
      }),
  };
}

/** The token of an app whose owner typed a pairing code to let it in. */
export async function signInMcpApp(auth, access, { link = false } = {}) {
  const app = await mcpApp(auth, { link });
  // An app takes a code that names its access, a link a plain one.
  const { credential } = await auth.createCode(undefined, link ? {} : { access });
  const code = await app.decide({ _tag: "pairing-code", access, code: credential });
  return (await app.exchange(200, code)).body.access_token;
}
