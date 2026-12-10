// @effect-diagnostics nodeBuiltinImport:off -- tests create temporary plugin fixtures on disk.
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
  existingBaseDir?: string,
) => {
  const ownsBaseDir = existingBaseDir === undefined;
  const baseDir =
    existingBaseDir ??
    (await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "t3-m3-plugin-route-")));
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
      if (ownsBaseDir) await NodeFSP.rm(baseDir, { recursive: true, force: true });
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
  it("serves the SDK and static files without a session but keeps management paths closed", async () => {
    const fixture = await makeFixture([], true);
    const source = await makePluginSource(fixture.baseDir);
    try {
      const [list, install, sdk, staticAsset] = await Promise.all([
        fixture.handler(new Request("http://t3.test/api/m3-plugins")),
        fixture.handler(installRequest(source)),
        fixture.handler(new Request("http://t3.test/api/m3-plugins/sdk.js")),
        fixture.handler(new Request("http://t3.test/api/m3-plugins/static/demo-plugin/")),
      ]);
      expect([list.status, install.status]).toEqual([401, 401]);
      expect(sdk.status).toBe(200);
      expect(sdk.headers.get("content-type")).toContain("javascript");
      // Public read-only path, but no plugin is installed for this credential-less session.
      expect(staticAsset.status).toBe(404);
    } finally {
      await fixture.dispose();
    }
  });

  it("rejects management reads without read scope and host-code writes without terminal scope", async () => {
    const noScopes = await makeFixture([]);
    const readOnly = await makeFixture([AuthOrchestrationReadScope]);
    const source = NodePath.join(readOnly.baseDir, "source");
    try {
      expect((await noScopes.handler(new Request("http://t3.test/api/m3-plugins"))).status).toBe(
        403,
      );
      expect(
        (
          await noScopes.handler(
            new Request("http://t3.test/api/m3-plugins/sidecar/demo-plugin/health"),
          )
        ).status,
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

  it("serves an installed plugin's static files and SDK without a session, and blocks traversal", async () => {
    const scopes = [AuthOrchestrationReadScope, AuthTerminalOperateScope];
    const fixture = await makeFixture(scopes);
    const source = await makePluginSource(fixture.baseDir);
    await NodeFSP.writeFile(NodePath.join(fixture.baseDir, "outside.txt"), "secret");
    let anonymous: Awaited<ReturnType<typeof makeFixture>> | undefined;
    try {
      const installed = await fixture.handler(installRequest(source));
      expect(installed.status).toBe(200);
      expect(await installed.json()).toMatchObject({ ok: true });

      const listed = await fixture.handler(new Request("http://t3.test/api/m3-plugins"));
      expect(listed.status).toBe(200);
      expect(await listed.json()).toMatchObject({
        plugins: [
          expect.objectContaining({ manifest: expect.objectContaining({ id: "demo-plugin" }) }),
        ],
      });

      const asset = await fixture.handler(
        new Request("http://t3.test/api/m3-plugins/static/demo-plugin/index.html"),
      );
      expect(asset.status).toBe(200);
      expect(await asset.text()).toBe("<h1>demo</h1>");

      // A session with no credential can read the installed plugin and its SDK.
      anonymous = await makeFixture([], true, fixture.baseDir);
      const [anonymousAsset, anonymousSdk, traversal, absolute] = await Promise.all([
        anonymous.handler(
          new Request("http://t3.test/api/m3-plugins/static/demo-plugin/index.html"),
        ),
        anonymous.handler(new Request("http://t3.test/api/m3-plugins/sdk.js")),
        anonymous.handler(
          new Request("http://t3.test/api/m3-plugins/static/demo-plugin/..%2F..%2Foutside.txt"),
        ),
        anonymous.handler(
          new Request("http://t3.test/api/m3-plugins/static/demo-plugin/%2Fetc%2Fpasswd"),
        ),
      ]);
      expect(anonymousAsset.status).toBe(200);
      expect(await anonymousAsset.text()).toBe("<h1>demo</h1>");
      expect(anonymousSdk.status).toBe(200);
      expect(traversal.status).toBe(404);
      expect(await traversal.text()).not.toContain("secret");
      expect(absolute.status).toBe(404);
    } finally {
      await anonymous?.dispose();
      await fixture.dispose();
    }
  });
});
