// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real MCP sign-in, `/mcp` credential and link pairing routes answer, for the Rust port.
import * as NodeFS from "node:fs";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  type AuthEnvironmentScope,
  type AuthMcpClientAccess,
  AuthSessionId,
  EnvironmentHttpApi,
  MCP_PEER_LINK_SOFTWARE_ID,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as HttpApi from "effect/http-api/HttpApi";
import * as HttpApiBuilder from "effect/http-api/HttpApiBuilder";
import * as Etag from "effect/http/Etag";
import * as HttpPlatform from "effect/http/HttpPlatform";
import * as HttpRouter from "effect/http/HttpRouter";

import * as EnvironmentAuth from "../src/auth/EnvironmentAuth.ts";
import * as McpOAuth from "../src/auth/McpOAuth.ts";
import * as McpOAuthHttp from "../src/auth/mcpOAuthHttp.ts";
import * as ServerSecretStore from "../src/auth/ServerSecretStore.ts";
import * as CloudLink from "../src/cloud/CloudLink.ts";
import * as ServerConfig from "../src/config.ts";
import * as ServerEnvironment from "../src/environment/ServerEnvironment.ts";
import * as ServerHttp from "../src/http.ts";
import * as McpHttpServer from "../src/mcp/McpHttpServer.ts";
import * as McpSessionRegistry from "../src/mcp/McpSessionRegistry.ts";
import * as OrtresdMcpCallers from "../src/ortresd/OrtresdMcpCallers.ts";
import * as PeerClientPairingHttp from "../src/peer/http.ts";
import * as PeerClientPairing from "../src/peer/PeerClientPairing.ts";
import * as Sqlite from "../src/persistence/Sqlite.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [out] = process.argv.slice(2);
if (out === undefined) throw new Error("Name the file to write.");

/** The key of every client id here, so that the port must sign the same ones. */
const SIGNING_KEY = new Uint8Array(32).fill(7);

interface Sent {
  readonly method: string;
  readonly path: string;
  readonly headers: Readonly<Record<string, string>>;
  readonly body: string;
}
/** What the port repeats. `{{name}}` stands for a value that differs in every run. */
type Step =
  | { readonly code: string; readonly input: object }
  | { readonly session: string; readonly scopes: ReadonlyArray<string> | null }
  | {
      readonly client: string;
      readonly input: {
        readonly label: string;
        readonly access: AuthMcpClientAccess;
        readonly peerLink: boolean;
      };
    }
  | { readonly revokeOthersThan: string }
  | { readonly settings: Readonly<Record<string, boolean>> }
  | {
      readonly step: string;
      readonly send: Sent;
      /** Names a JSON pointer into the body, or a parameter of the `location`. */
      readonly keep: Readonly<Record<string, string>>;
      readonly status: number;
      readonly headers: Readonly<Record<string, string>>;
      readonly body: string;
      /** `/mcp`: whom Node names to ortresd, and null for a request it refuses. */
      readonly caller?: unknown;
    };

class Api extends HttpApi.make("environment")
  .add(EnvironmentHttpApi.groups.mcpOAuth)
  .add(EnvironmentHttpApi.groups.peerLink) {}

const layerConfig = ServerConfig.layerTest(process.cwd(), { prefix: "ortres-oauth-golden-" });
const layerSecrets = Layer.effect(
  ServerSecretStore.ServerSecretStore,
  Effect.gen(function* () {
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    yield* secrets.set("mcp-oauth-signing-key", SIGNING_KEY);
    return secrets;
  }),
).pipe(Layer.provide(ServerSecretStore.layer));
const layerServices = EnvironmentAuth.layer.pipe(
  Layer.provide(ManagedPolicy.layerTest()),
  Layer.provide(Sqlite.layerMemory),
  Layer.provideMerge(layerSecrets),
  Layer.provideMerge(ServerEnvironment.layerIdentity),
  Layer.provideMerge(OrtresdMcpCallers.layer),
  Layer.provideMerge(
    ServerSettings.layerTest({ linkedEnvironmentsEnabled: true, workflowsEnabled: true }),
  ),
  Layer.provideMerge(layerConfig),
);

const layerEnvironment = Layer.effect(
  ServerEnvironment.ServerEnvironment,
  Effect.map(ServerEnvironment.ServerEnvironmentIdentity, ({ getEnvironmentId }) =>
    ServerEnvironment.ServerEnvironment.of({
      getEnvironmentId,
      getDescriptor: Effect.die("unused"),
    }),
  ),
);

const services = Context.empty() as Context.Context<
  | EnvironmentAuth.EnvironmentAuth
  | OrtresdMcpCallers.OrtresdMcpCallers
  | ServerEnvironment.ServerEnvironmentIdentity
  | ServerSettings.ServerSettingsService
>;
let live = services;
const layerRoutes = Layer.mergeAll(
  Layer.effectDiscard(
    Effect.context<
      typeof services extends Context.Context<infer Services> ? Services : never
    >().pipe(
      Effect.tap((context) =>
        Effect.sync(() => {
          live = context;
        }),
      ),
    ),
  ),
  HttpApiBuilder.layer(Api).pipe(
    Layer.provide(
      McpOAuthHttp.layer.pipe(
        Layer.provide(McpOAuth.layer),
        Layer.provide(
          Layer.mock(CloudLink.CloudLink)({
            linkState: () =>
              Effect.succeed({
                linked: false,
                cloudUserId: null,
                relayUrl: null,
                relayIssuer: null,
                publishAgentActivity: false,
              }),
          }),
        ),
      ),
    ),
    Layer.provide(PeerClientPairingHttp.layer.pipe(Layer.provide(PeerClientPairing.layerIssuer))),
    Layer.provide(ServerHttp.layerApiBodyLimit),
  ),
  McpHttpServer.layerMcpTransport(Layer.empty).pipe(
    Layer.provide(McpOAuth.layerMcpClientAuthenticator),
    // No agent runs here, so every credential is a session's or nobody's.
    Layer.provide(
      Layer.mock(McpSessionRegistry.McpSessionRegistry)({ resolve: () => Effect.undefined }),
    ),
    Layer.provide(layerEnvironment),
  ),
).pipe(
  Layer.provide(ServerHttp.layerBrowserApiCors),
  Layer.provide(layerServices),
  Layer.provideMerge(
    HttpPlatform.layer.pipe(
      Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
      Layer.provideMerge(Etag.layerWeak),
    ),
  ),
  // Refusals are logged on purpose here, and the log is no part of the recording.
  Layer.provide(Logger.layer([])),
);

const HOST = "box.example.ts.net";
const ORIGIN = `https://${HOST}`;
const REDIRECT = "http://localhost:4100/callback";
const VERIFIER = `${"a".repeat(43)}-verifier-for-tests`;
const CHALLENGE = "DeB41nTVkPwpbbYecrnqtVq7VXLezustdHAK4SWt13c";
const JSON_TYPE = { "content-type": "application/json" };
const FORM_TYPE = { "content-type": "application/x-www-form-urlencoded" };
const REACHED = { host: HOST, "x-forwarded-proto": "https" };
const OPEN = JSON.stringify({
  jsonrpc: "2.0",
  id: 1,
  method: "initialize",
  params: {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "golden", version: "1.0.0" },
  },
});

const random = await Effect.runPromise(
  SecureRandom.SecureRandom.pipe(Effect.provide(SecureRandom.layerWebCrypto)),
);
const web = HttpRouter.toWebHandler(layerRoutes, { disableLogger: true });
const context = Context.make(SecureRandom.SecureRandom, random);

const steps: Array<Step> = [];
const names = new Map<string, string>();
const fill = (text: string) =>
  text.replace(/\{\{(\w+)\}\}/gu, (_, name: string) => {
    const value = names.get(name);
    if (value === undefined) throw new Error(`Nothing is named ${name}.`);
    return value;
  });
const mask = (text: string) =>
  [...names].reduce((masked, [name, value]) => masked.replaceAll(value, `{{${name}}}`), text);
const run = <A, E>(effect: Effect.Effect<A, E, EnvironmentAuth.EnvironmentAuth>) =>
  Effect.runPromise(Effect.provideContext(effect, live));

const pointer = (body: string, path: string) =>
  path
    .slice(1)
    .split("/")
    .reduce<any>((value, key) => value?.[key], JSON.parse(body));

const send = async (
  step: string,
  sent: Partial<Sent> & { readonly path: string },
  keep: Readonly<Record<string, string>> = {},
) => {
  const full: Sent = {
    method: sent.method ?? "POST",
    path: sent.path,
    headers: { ...REACHED, ...sent.headers },
    body: sent.body ?? "",
  };
  const headers = Object.fromEntries(
    Object.entries(full.headers).map(([name, value]) => [name, fill(value)]),
  );
  const init =
    full.method === "GET" || full.method === "HEAD" || full.method === "OPTIONS"
      ? { method: full.method, headers }
      : { method: full.method, headers, body: new TextEncoder().encode(fill(full.body)) };
  const response = await web.handler(
    new Request(`http://127.0.0.1${fill(full.path)}`, init),
    context as never,
  );
  const body = await response.text();
  for (const [name, where] of Object.entries(keep)) {
    const value = where.startsWith("/")
      ? pointer(body, where)
      : new URL(response.headers.get("location") ?? pointer(body, "/redirectTo")).searchParams.get(
          where,
        );
    if (typeof value !== "string") throw new Error(`${step} answered no ${where}: ${body}`);
    names.set(name, value);
  }
  const caller = full.path.startsWith("/mcp")
    ? await Effect.runPromise(
        OrtresdMcpCallers.makeHandlers.pipe(
          Effect.flatMap((handlers) => handlers.mcpCaller({ method: full.method, headers })),
          Effect.provideContext(live),
        ),
      )
    : undefined;
  const answered = Object.fromEntries(
    [...response.headers].filter(
      ([name]) => name !== "content-length" && name !== "mcp-session-id",
    ),
  );
  // Times differ in every run; the port checks that there is one.
  if (answered["t3-link-expires-at"] !== undefined) answered["t3-link-expires-at"] = "";
  const timeless = (value: unknown) =>
    JSON.parse(
      mask(
        JSON.stringify(value, (key, field) =>
          key === "issuedAt" || key === "linkExpiresAt" ? 0 : field,
        ),
      ),
    ) as unknown;
  steps.push({
    step,
    send: full,
    keep,
    status: response.status,
    headers: Object.fromEntries(
      Object.entries(answered).map(([name, value]) => [name, mask(value)]),
    ),
    // The transport's own answers are recorded in mcp_endpoint.
    body: full.path === "/mcp" && response.status === 200 ? "" : mask(body),
    ...(caller === undefined ? {} : { caller: timeless(caller) }),
  });
  return { status: response.status, body };
};

const code = async (name: string, input: object) => {
  const issued = await run(
    Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) =>
      auth.issuePairingCredential(input as never),
    ),
  );
  names.set(name, issued.credential);
  steps.push({ code: name, input });
};
const session = async (name: string, scopes: ReadonlyArray<AuthEnvironmentScope> | null) => {
  const issued = await run(
    Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) =>
      auth.issueSession(scopes === null ? {} : { scopes }),
    ),
  );
  names.set(name, issued.token);
  names.set(`${name}Id`, issued.sessionId);
  steps.push({ session: name, scopes });
};
const client = async (name: string, input: Extract<Step, { client: string }>["input"]) => {
  const issued = await run(
    Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) =>
      auth.issueMcpClientSession({ ...input, client: { deviceType: "bot" } }),
    ),
  );
  names.set(name, issued.token);
  names.set(`${name}Id`, issued.sessionId);
  steps.push({ client: name, input });
};
const settings = async (change: Readonly<Record<string, boolean>>) => {
  await Effect.runPromise(
    Effect.flatMap(ServerSettings.ServerSettingsService, (service) =>
      service.updateSettings(change),
    ).pipe(Effect.provideContext(live)),
  );
  steps.push({ settings: change });
};

const query = (params: Record<string, string>) => new URLSearchParams(params).toString();
const register = async (step: string, metadata: unknown) => {
  const body = typeof metadata === "string" ? metadata : JSON.stringify(metadata);
  const answer = await send(step, { path: "/oauth/mcp/register", headers: JSON_TYPE, body });
  return answer.status === 201 ? (JSON.parse(answer.body).client_id as string) : "";
};
const asked = (clientId: string, more: Record<string, string> = {}) => ({
  response_type: "code",
  client_id: clientId,
  redirect_uri: REDIRECT,
  code_challenge: CHALLENGE,
  code_challenge_method: "S256",
  state: "a state & more",
  ...more,
});
const post = (step: string, path: string, body: unknown, bearer?: string, keep = {}) =>
  send(
    step,
    {
      path,
      headers: {
        ...JSON_TYPE,
        ...(bearer === undefined ? {} : { authorization: `Bearer {{${bearer}}}` }),
      },
      body: typeof body === "string" ? body : JSON.stringify(body),
    },
    keep,
  );
const postForm = (step: string, path: string, body: Record<string, string>, keep = {}) =>
  // Placeholders keep their braces; no value of one needs encoding.
  send(
    step,
    {
      path,
      headers: FORM_TYPE,
      body: query(body).replaceAll("%7B%7B", "{{").replaceAll("%7D%7D", "}}"),
    },
    keep,
  );

try {
  await web.handler(
    new Request("http://127.0.0.1/.well-known/oauth-authorization-server"),
    context as never,
  );
  names.set(
    "environment",
    await Effect.runPromise(
      Effect.flatMap(
        ServerEnvironment.ServerEnvironmentIdentity,
        (environment) => environment.getEnvironmentId,
      ).pipe(Effect.provideContext(live)),
    ),
  );

  for (const [step, path] of [
    ["documents.resource", "/.well-known/oauth-protected-resource"],
    ["documents.mcpResource", "/.well-known/oauth-protected-resource/mcp"],
    ["documents.server", "/.well-known/oauth-authorization-server"],
  ] as const) {
    await send(step, { method: "GET", path });
  }
  await send("documents.direct", {
    method: "GET",
    path: "/.well-known/oauth-protected-resource",
    headers: { host: "127.0.0.1:3773", "x-forwarded-proto": "http" },
  });
  await send("documents.head", { method: "HEAD", path: "/.well-known/oauth-protected-resource" });
  await send("documents.preflight", {
    method: "OPTIONS",
    path: "/oauth/mcp/token",
    headers: { origin: "https://inspector.example" },
  });
  await send("documents.post", { path: "/.well-known/oauth-protected-resource" });
  await send("unknown.route", { path: "/oauth/mcp/unknown" });
  await send("unknown.method", { method: "GET", path: "/oauth/mcp/token" });

  const app = await register("register.app", {
    client_name: "  Claude Code ",
    redirect_uris: [REDIRECT, "https://claude.ai/api/mcp/auth_callback?a=1"],
    token_endpoint_auth_method: "client_secret_basic",
    scope: "ignored",
  });
  const link = await register("register.link", {
    client_name: "Ortres · Other Mac",
    software_id: MCP_PEER_LINK_SOFTWARE_ID,
    redirect_uris: [REDIRECT],
  });
  const query1 = "https://app.example/cb?keep=1&code=old&state=old#";
  await register("register.fragment", { redirect_uris: [query1] });
  const queried = await register("register.query", {
    client_name: "x".repeat(150),
    redirect_uris: [query1.slice(0, -1)],
  });
  await register("register.unnamed", { client_name: "   ", redirect_uris: ["http://[::1]/cb"] });
  await register("register.unicode", {
    client_name: `Trình "sửa" 😀 \u0007 ${"é".repeat(90)}`,
    redirect_uris: ["https://bücher.example/%7Epath/../cb"],
  });
  await register("register.none", {});
  await register("register.empty", { redirect_uris: [] });
  await register("register.eleven", {
    redirect_uris: Array.from({ length: 11 }, (_, index) => `https://app.example/${index}`),
  });
  await register("register.ten", {
    redirect_uris: Array.from({ length: 10 }, (_, index) => `https://app.example/${index}`),
  });
  for (const [name, count] of [
    ["long.five", 5],
    ["long.ten", 10],
  ] as const) {
    await register(`register.${name}`, {
      // Six bytes each in JSON, so that ten pass the limit of a client id and five do not.
      client_name: "\u0007".repeat(100),
      redirect_uris: Array.from(
        { length: count },
        (_, index) => `https://app.example/${index}/${"\u00e9".repeat(480)}`,
      ),
    });
  }
  for (const [name, uri] of [
    ["http", "http://app.example/cb"],
    ["scheme", "claude://cb"],
    ["user", "https://user@app.example/cb"],
    ["password", "https://:secret@app.example/cb"],
    ["long", `https://app.example/${"a".repeat(500)}`],
    ["relative", "/cb"],
    ["loopback", "http://127.0.0.2/cb"],
  ] as const) {
    await register(`register.refused.${name}`, { redirect_uris: [REDIRECT, uri] });
  }
  for (const [name, body] of [
    ["name", { client_name: 1, redirect_uris: [REDIRECT] }],
    ["null", { client_name: null, redirect_uris: [REDIRECT] }],
    ["software", { software_id: {}, redirect_uris: [REDIRECT] }],
    ["method", { token_endpoint_auth_method: false, redirect_uris: [REDIRECT] }],
    ["uris", { redirect_uris: REDIRECT }],
    ["uri", { redirect_uris: [REDIRECT, 1] }],
    ["array", []],
    ["text", '"text"'],
    ["nothing", ""],
    ["syntax", "{"],
  ] as const) {
    await register(`register.malformed.${name}`, body);
  }
  await send("register.noType", {
    path: "/oauth/mcp/register",
    headers: { "content-type": "text/plain" },
    body: JSON.stringify({ redirect_uris: [REDIRECT] }),
  });

  const authorize = (step: string, params: Record<string, string>) =>
    send(step, { method: "GET", path: `/oauth/mcp/authorize?${query(params)}` });
  const forged = `${app.split(".")[0]}.${"A".repeat(43)}`;
  const { state: _state, ...stateless } = asked(app);
  const { redirect_uri: _redirect, ...unaddressed } = asked(app);
  const { response_type: _type, ...untyped } = asked(app);
  const { code_challenge: _challenge, ...unchallenged } = asked(app);
  const refusedRequests: ReadonlyArray<readonly [string, Record<string, string>]> = [
    ["empty", {}],
    ["forged", asked(forged)],
    ["extraPart", asked(`${app}.more`)],
    ["unaddressed", unaddressed],
    ["otherAddress", asked(app, { redirect_uri: "https://evil.example/cb" })],
    ["otherPath", asked(app, { redirect_uri: "http://localhost:4100/other" })],
    ["otherLoopback", asked(app, { redirect_uri: "http://127.0.0.1:4100/callback" })],
    ["fragment", asked(app, { redirect_uri: `${REDIRECT}#` })],
    ["untyped", untyped],
    ["token", asked(app, { response_type: "token" })],
    ["plain", asked(app, { code_challenge_method: "plain" })],
    ["unchallenged", unchallenged],
    ["shortChallenge", asked(app, { code_challenge: "short" })],
    ["resource", asked(app, { resource: "https://other.example/mcp" })],
    ["resourceFragment", asked(app, { resource: `${ORIGIN}/mcp#` })],
    ["resourceNoUrl", asked(app, { resource: "mcp" })],
    ["stateless", { ...stateless, response_type: "token" }],
    [
      "queried",
      asked(queried, { redirect_uri: query1.slice(0, -1), response_type: "token", state: "é+~*" }),
    ],
  ];
  await authorize("authorize.accepted", asked(app));
  await authorize("authorize.otherPort", asked(app, { redirect_uri: "http://localhost/callback" }));
  await authorize("authorize.resource", asked(app, { resource: `${ORIGIN}/mcp//?ignored=1` }));
  await authorize("authorize.link", asked(link));
  for (const [name, params] of refusedRequests) {
    await authorize(`authorize.refused.${name}`, params);
  }
  await send("authorize.repeated", {
    method: "GET",
    path: `/oauth/mcp/authorize?${query(asked(app, { response_type: "token" }))}&response_type=code`,
  });

  await session("owner", null);
  await session("reader", ["access:write", "orchestration:read"]);
  await session("standard", ["orchestration:read", "orchestration:operate"]);
  const approval = "/oauth/mcp/approval";
  await post("approval.stranger", approval, asked(app));
  await post("approval.owner", approval, asked(app), "owner", { ownerCsrf: "/csrfToken" });
  await post("approval.reader", approval, asked(app), "reader", { readerCsrf: "/csrfToken" });
  await post("approval.standard", approval, asked(app), "standard");
  await post("approval.link", approval, asked(link), "owner", { linkCsrf: "/csrfToken" });
  for (const [name, params] of refusedRequests) {
    await post(`approval.refused.${name}`, approval, params, "owner");
  }
  await post("approval.malformed.type", approval, { client_id: 1 });
  await post("approval.malformed.syntax", approval, "{");
  await send("approval.malformed.contentType", {
    path: approval,
    headers: { "content-type": "text/plain" },
    body: "{}",
  });

  const decision = "/oauth/mcp/decision";
  const decide = (
    step: string,
    authorization: Record<string, string>,
    decided: object,
    bearer?: string,
    keep = {},
  ) => post(step, decision, { authorization, decision: decided }, bearer, keep);
  const browser = (access: string, csrfToken: string) => ({
    _tag: "browser-session",
    access,
    csrfToken,
  });
  const paired = (access: string, name: string) => ({
    _tag: "pairing-code",
    access,
    code: `{{${name}}}`,
  });
  await decide("decision.deny", asked(app), { _tag: "deny" });
  await decide("decision.deny.stateless", stateless, { _tag: "deny" });
  await decide("decision.refused", asked(forged), { _tag: "deny" });
  await decide("decision.redirected", asked(app, { response_type: "token" }), { _tag: "deny" });
  await decide("decision.stranger", asked(app), browser("auto", "{{ownerCsrf}}"));
  await decide("decision.otherCsrf", asked(app), browser("auto", "{{readerCsrf}}"), "owner");
  await decide("decision.badCsrf", asked(app), browser("auto", "%"), "owner");
  await decide("decision.csrfOfOther", asked(link), browser("auto", "{{ownerCsrf}}"), "owner");
  await decide("decision.scope", asked(app), browser("auto", "{{readerCsrf}}"), "reader");
  await decide("decision.reader", asked(app), browser("read-only", "{{readerCsrf}}"), "reader", {
    readCode: "code",
  });
  await decide("decision.owner", asked(app), browser("full-access", "{{ownerCsrf}}"), "owner", {
    fullCode: "code",
  });
  await decide("decision.queried", asked(queried, { redirect_uri: query1.slice(0, -1) }), {
    _tag: "deny",
  });
  await code("readOnlyPair", { scopes: ["orchestration:read"] });
  await code("autoCode", { access: "auto" });
  await code("linkCode", { access: "auto", purpose: "peer-link" });
  await code("plainPair", {});
  await decide("decision.code.unknown", asked(app), {
    _tag: "pairing-code",
    access: "auto",
    code: "NOTACODE",
  });
  await decide("decision.code.scope", asked(app), paired("auto", "readOnlyPair"));
  await decide("decision.code.otherLevel", asked(app), paired("full-access", "autoCode"));
  await decide("decision.code.approvalForLink", asked(link), paired("auto", "autoCode"));
  await decide("decision.code.linkForApp", asked(app), paired("auto", "linkCode"));
  await decide("decision.code.app", asked(app), paired("auto", "autoCode"), undefined, {
    appCode: "code",
  });
  await decide("decision.code.again", asked(app), paired("auto", "autoCode"));
  await decide("decision.code.link", asked(link), paired("auto", "linkCode"), undefined, {
    linkSignIn: "code",
  });
  await decide("decision.code.plain", asked(app), paired("read-only", "plainPair"), undefined, {
    plainCode: "code",
  });
  for (const [name, decided] of [
    ["tag", { _tag: "other" }],
    ["access", { _tag: "pairing-code", access: "all", code: "x" }],
    ["blank", { _tag: "pairing-code", access: "auto", code: "  " }],
    ["csrf", { _tag: "browser-session", access: "auto" }],
  ] as const) {
    await decide(`decision.malformed.${name}`, asked(app), decided);
  }

  const token = (step: string, more: Record<string, string | undefined>, keep = {}) => {
    const all: Record<string, string | undefined> = {
      grant_type: "authorization_code",
      redirect_uri: REDIRECT,
      client_id: app,
      code_verifier: VERIFIER,
      ...more,
    };
    return postForm(
      step,
      "/oauth/mcp/token",
      Object.fromEntries(
        Object.entries(all).filter((entry): entry is [string, string] => entry[1] !== undefined),
      ),
      keep,
    );
  };
  await token("token.grant", { grant_type: "refresh_token", code: "{{appCode}}" });
  await token("token.noGrant", { grant_type: undefined });
  await token("token.noCode", {});
  await token("token.noVerifier", { code: "{{appCode}}", code_verifier: undefined });
  await token("token.client", { code: "{{appCode}}", client_id: forged });
  await token("token.unknown", { code: "unknown" });
  await token("token.otherClient", { code: "{{readCode}}", client_id: queried });
  await token("token.spent", { code: "{{readCode}}" });
  await token("token.verifier", { code: "{{plainCode}}", code_verifier: "b".repeat(43) });
  await token(
    "token.app",
    { code: "{{appCode}}", resource: `${ORIGIN}/mcp` },
    { appToken: "/access_token" },
  );
  await token("token.app.again", { code: "{{appCode}}" });
  await token(
    "token.link",
    { code: "{{linkSignIn}}", client_id: link },
    { linkToken: "/access_token" },
  );
  await token("token.full", { code: "{{fullCode}}" }, { fullToken: "/access_token" });
  for (const [name, more] of [
    ["redirect", { redirect_uri: "http://localhost:4101/callback" }],
    ["resource", { resource: "https://other.example/mcp" }],
    ["shortVerifier", { code_verifier: "a".repeat(42) }],
  ] as const) {
    await decide(`token.${name}.approve`, asked(app), browser("auto", "{{ownerCsrf}}"), "owner", {
      [`${name}Code`]: "code",
    });
    await token(`token.${name}`, { ...more, code: `{{${name}Code}}` });
  }
  await decide("token.revoked.approve", asked(app), browser("auto", "{{ownerCsrf}}"), "owner", {
    revokedCode: "code",
  });
  await run(
    Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) =>
      auth.revokeOtherClientSessions(AuthSessionId.make(fill("{{ownerId}}"))),
    ),
  );
  steps.push({ revokeOthersThan: "owner" });
  await token("token.revoked", { code: "{{revokedCode}}" });
  await send("token.json", { path: "/oauth/mcp/token", headers: JSON_TYPE, body: "{}" });
  await send("token.repeated", {
    path: "/oauth/mcp/token",
    headers: FORM_TYPE,
    body: "grant_type=authorization_code&grant_type=authorization_code",
  });

  await client("outside", { label: "Codex", access: "auto", peerLink: false });
  await client("reading", { label: "Reader", access: "read-only", peerLink: false });
  await client("peer", { label: "Ortres · Other Mac", access: "full-access", peerLink: true });
  await client("lowPeer", { label: "Ortres · Old Mac", access: "auto", peerLink: true });
  const mcp = (step: string, headers: Record<string, string>, method = "POST") =>
    send(step, {
      method,
      path: "/mcp",
      headers: { ...JSON_TYPE, accept: "application/json, text/event-stream", ...headers },
      body: OPEN,
    });
  const as = (name: string) => ({ authorization: `Bearer {{${name}}}` });
  await mcp("mcp.outside", as("outside"));
  await mcp("mcp.reading", { authorization: "bEaReR {{reading}}" });
  await mcp("mcp.narrowed", { ...as("outside"), "t3-mode-limit": " approval-required/plan " });
  for (const [name, limit] of [
    ["one", "auto"],
    ["three", "auto/default/more"],
    ["mode", "all/default"],
    ["empty", ""],
  ] as const) {
    await mcp(`mcp.limit.${name}`, { ...as("outside"), "t3-mode-limit": limit });
  }
  await mcp("mcp.peer", { ...as("peer"), "t3-mode-limit": "full-access/default" });
  for (const [name, sender] of [
    ["named", "environment-2/thread%3A1/A%20title%20%F0%9F%98%80"],
    ["spaced", " %20environment-2%20/thread-1/%20Title%20 "],
    ["short", "environment-2/thread-1"],
    ["long", "environment-2/thread-1/title/more"],
    ["encoding", "environment-2/thread-1/%E0%A4%A"],
    ["blank", "environment-2//title"],
    ["untitled", "environment-2/thread-1/"],
  ] as const) {
    await mcp(`mcp.sender.${name}`, { ...as("peer"), "t3-sender-thread": sender });
  }
  await mcp("mcp.sender.outside", {
    ...as("outside"),
    "t3-sender-thread": "environment-2/thread-1/title",
  });
  await mcp("mcp.none", {});
  await mcp("mcp.basic", { authorization: "Basic a.b" });
  await mcp("mcp.blank", { authorization: "Bearer " });
  await mcp("mcp.wrong", { authorization: "Bearer not.a-session" });
  await mcp("mcp.owner", as("owner"));
  await mcp("mcp.provider", { authorization: "Bearer notASession" });
  await mcp("mcp.origin", { ...as("outside"), origin: "https://app.t3.codes" });

  const pairing = "/api/peer-link/client-pairing";
  const wanted = {
    scopes: ["orchestration:read", "access:write", "terminal:operate"],
    clientLabel: "Phone",
  };
  const keepCredential = (name: string) => ({
    [`${name}Credential`]: "/credential",
    [`${name}Expires`]: "/expiresAt",
  });
  await post("pairing.client", pairing, wanted, "peer", keepCredential("client"));
  await post(
    "pairing.long",
    pairing,
    { ...wanted, clientLabel: "😀".repeat(90) },
    "peer",
    keepCredential("long"),
  );
  await post(
    "pairing.link",
    pairing,
    { scopes: [], clientLabel: "Phone", link: { access: "auto" } },
    "peer",
    keepCredential("link"),
  );
  await post("pairing.noScopes", pairing, { ...wanted, scopes: ["relay:configure"] }, "peer");
  await post("pairing.lowPeer", pairing, wanted, "lowPeer");
  await post("pairing.outside", pairing, wanted, "outside");
  await post("pairing.owner", pairing, wanted, "owner");
  await post("pairing.none", pairing, wanted);
  await send("pairing.origin", {
    path: pairing,
    headers: { ...JSON_TYPE, ...as("peer"), origin: "https://app.t3.codes" },
    body: JSON.stringify(wanted),
  });
  for (const [name, body] of [
    ["scope", { ...wanted, scopes: ["everything"] }],
    ["label", { ...wanted, clientLabel: " " }],
    ["link", { ...wanted, link: {} }],
    ["scopes", { clientLabel: "Phone" }],
  ] as const) {
    await post(`pairing.malformed.${name}`, pairing, body, "peer");
  }
  await post("pairing.malformed.stranger", pairing, {});

  await postForm("revoke.app", "/oauth/mcp/revoke", {
    token: "{{outside}}",
    token_type_hint: "access_token",
  });
  await mcp("mcp.revoked", as("outside"));
  await postForm("revoke.again", "/oauth/mcp/revoke", { token: "{{outside}}" });
  await postForm("revoke.owner", "/oauth/mcp/revoke", { token: "{{owner}}" });
  await post("revoke.owner.still", approval, asked(app), "owner");
  await postForm("revoke.unknown", "/oauth/mcp/revoke", { token: "unknown" });
  await postForm("revoke.none", "/oauth/mcp/revoke", {});
  await send("revoke.json", { path: "/oauth/mcp/revoke", headers: JSON_TYPE, body: "{}" });

  await settings({ linkedEnvironmentsEnabled: false, workflowsEnabled: false });
  await register("off.register.link", {
    software_id: MCP_PEER_LINK_SOFTWARE_ID,
    redirect_uris: [REDIRECT],
  });
  await authorize("off.authorize.link", asked(link));
  await mcp("off.mcp.peer", as("peer"));
  await mcp("off.mcp.peer.limit", { ...as("peer"), "t3-mode-limit": "none" });
  await mcp("off.mcp.reading", as("reading"));
  await post("off.pairing", pairing, wanted, "peer");
} finally {
  await web.dispose();
}

const recorded = JSON.stringify(steps, null, 1);
for (const [name, value] of names) {
  if (recorded.includes(value)) throw new Error(`The recording holds the value of ${name}.`);
}
NodeFS.writeFileSync(out, `${recorded}\n`);
console.log(`${steps.length} steps`);
