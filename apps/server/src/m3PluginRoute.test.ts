import {
  AuthOrchestrationReadScope,
  AuthSessionId,
  AuthTerminalOperateScope,
  type AuthEnvironmentScope,
} from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { HttpRouter } from "effect/http";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { describe, expect, it } from "vite-plus/test";

import * as EnvironmentAuth from "./auth/EnvironmentAuth.ts";
import * as ServerConfig from "./config.ts";
import { routeLayer } from "./m3PluginRoute.ts";

const makeAuthLayer = (scopes: ReadonlyArray<AuthEnvironmentScope>, missingCredential = false) =>
  Layer.mock(EnvironmentAuth.EnvironmentAuth, {
    authenticateWebSocketUpgrade: () =>
      missingCredential
        ? Effect.fail(new EnvironmentAuth.ServerAuthMissingCredentialError({}))
        : Effect.succeed({
            sessionId: AuthSessionId.make("m3-plugin-route-test"),
            subject: "m3-plugin-route-test",
            method: "bearer-access-token",
            scopes,
          }),
  });

const makeFixture = async (
  scopes: ReadonlyArray<AuthEnvironmentScope>,
  missingCredential = false,
) => {
  const baseDir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "t3-m3-plugin-route-"));
  const configLayer = Layer.succeed(ServerConfig.ServerConfig, {
    baseDir,
  } as ServerConfig.ServerConfig["Service"]);
  const { handler, dispose } = HttpRouter.toWebHandler(
    routeLayer.pipe(
      Layer.provide(makeAuthLayer(scopes, missingCredential)),
      Layer.provide(configLayer),
    ),
    { disableLogger: true },
  );
  return {
    baseDir,
    handler,
    dispose: async () => {
      await dispose();
      await NodeFSP.rm(baseDir, { recursive: true, force: true });
    },
  };
};

const makePluginSource = async (root: string) => {
  const source = NodePath.join(root, "demo-plugin-source");
  await NodeFSP.mkdir(source, { recursive: true });
  await NodeFSP.writeFile(
    NodePath.join(source, "plugin.json"),
    JSON.stringify({
      id: "demo-plugin",
      name: "Demo Plugin",
      version: "1.0.0",
      runtime: { type: "static", entry: "index.html" },
      slots: ["sidebar-tab"],
    }),
  );
  await NodeFSP.writeFile(NodePath.join(source, "index.html"), "<h1>demo</h1>");
  return source;
};

const installRequest = (source: string) =>
  new Request("http://t3.test/api/m3-plugins/install", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ source }),
  });

describe("m3 plugin route", () => {
  it("rejects list, install and static requests without a session", async () => {
    const fixture = await makeFixture([], true);
    const source = await makePluginSource(fixture.baseDir);
    try {
      const responses = await Promise.all([
        fixture.handler(new Request("http://t3.test/api/m3-plugins")),
        fixture.handler(installRequest(source)),
        fixture.handler(new Request("http://t3.test/api/m3-plugins/static/demo-plugin/")),
      ]);
      expect(responses.map((response) => response.status)).toEqual([401, 401, 401]);
    } finally {
      await fixture.dispose();
    }
  });

  it("rejects reads without read scope and host-code writes without terminal scope", async () => {
    const noScopes = await makeFixture([]);
    const readOnly = await makeFixture([AuthOrchestrationReadScope]);
    const source = NodePath.join(readOnly.baseDir, "source");
    try {
      expect((await noScopes.handler(new Request("http://t3.test/api/m3-plugins"))).status).toBe(
        403,
      );
      expect(
        (await noScopes.handler(new Request("http://t3.test/api/m3-plugins/static/x/"))).status,
      ).toBe(403);
      expect((await readOnly.handler(installRequest(source))).status).toBe(403);
      expect((await readOnly.handler(new Request("http://t3.test/api/m3-plugins"))).status).toBe(
        200,
      );
    } finally {
      await noScopes.dispose();
      await readOnly.dispose();
    }
  });

  it("lists, installs and serves static content for a session with both scopes", async () => {
    const scopes = [AuthOrchestrationReadScope, AuthTerminalOperateScope];
    const fixture = await makeFixture(scopes);
    const source = await makePluginSource(fixture.baseDir);
    try {
      const installed = await fixture.handler(installRequest(source));
      expect(installed.status).toBe(200);
      expect(await installed.json()).toMatchObject({ ok: true });

      const listed = await fixture.handler(new Request("http://t3.test/api/m3-plugins"));
      expect(listed.status).toBe(200);
      expect(await listed.json()).toMatchObject({
        plugins: [expect.objectContaining({ manifest: expect.objectContaining({ id: "demo-plugin" }) })],
      });

      const asset = await fixture.handler(
        new Request("http://t3.test/api/m3-plugins/static/demo-plugin/index.html"),
      );
      expect(asset.status).toBe(200);
      expect(await asset.text()).toBe("<h1>demo</h1>");
    } finally {
      await fixture.dispose();
    }
  });
});
