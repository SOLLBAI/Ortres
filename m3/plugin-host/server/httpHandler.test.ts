// @effect-diagnostics nodeBuiltinImport:off globalFetch:off -- tests create temporary plugins and stub sidecar fetch.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { assert, describe, it, vi } from "vitest";

import { handleM3PluginHttpRequest, type M3PluginHttpRequest } from "./httpHandler.ts";
import { PluginHostManager } from "./PluginHostManager.ts";

const PLUGIN_CONTENT_SECURITY_POLICY = "sandbox allow-scripts allow-forms";

function request(url: string): M3PluginHttpRequest {
  return {
    method: "GET",
    url,
    headers: {},
    readText: async () => "",
    readBytes: async () => new Uint8Array(),
  };
}

async function temporaryDirectory(): Promise<string> {
  return NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "m3-plugin-http-test-"));
}

describe("M3 plugin HTTP isolation", () => {
  it("sandboxes static plugin responses", async () => {
    const tmpDir = await temporaryDirectory();
    const manager = new PluginHostManager({ m3HomeDir: tmpDir });
    try {
      const pluginDir = NodePath.join(tmpDir, "plugins", "dashboard");
      await NodeFSP.mkdir(pluginDir, { recursive: true });
      await NodeFSP.writeFile(
        NodePath.join(pluginDir, "plugin.json"),
        JSON.stringify({
          id: "dashboard",
          name: "Dashboard",
          version: "1.0.0",
          runtime: { type: "static", entry: "index.html" },
          slots: ["sidebar-tab"],
          subscriptions: [],
        }),
      );
      await NodeFSP.writeFile(NodePath.join(pluginDir, "index.html"), "<h1>Dashboard</h1>");

      const response = await handleM3PluginHttpRequest(
        manager,
        request("/api/m3-plugins/static/dashboard/index.html"),
      );

      assert.strictEqual(response.status, 200);
      assert.strictEqual(
        response.headers["Content-Security-Policy"],
        PLUGIN_CONTENT_SECURITY_POLICY,
      );
    } finally {
      await manager.shutdown();
      await NodeFSP.rm(tmpDir, { recursive: true, force: true });
    }
  });

  it("sandboxes sidecar-proxy responses", async () => {
    const tmpDir = await temporaryDirectory();
    const manager = new PluginHostManager({ m3HomeDir: tmpDir });
    vi.spyOn(manager, "getSidecarPort").mockReturnValue(1234);
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () => new Response("<h1>Sidecar</h1>", { headers: { "content-type": "text/html" } }),
      ),
    );
    try {
      const response = await handleM3PluginHttpRequest(
        manager,
        request("/api/m3-plugins/sidecar/dashboard/"),
      );

      assert.strictEqual(response.status, 200);
      assert.strictEqual(
        response.headers["Content-Security-Policy"],
        PLUGIN_CONTENT_SECURITY_POLICY,
      );
    } finally {
      vi.restoreAllMocks();
      vi.unstubAllGlobals();
      await manager.shutdown();
      await NodeFSP.rm(tmpDir, { recursive: true, force: true });
    }
  });

  it("sandboxes sidecar proxy errors", async () => {
    const tmpDir = await temporaryDirectory();
    const manager = new PluginHostManager({ m3HomeDir: tmpDir });
    try {
      // 503: the sidecar is not running.
      const unavailable = await handleM3PluginHttpRequest(
        manager,
        request("/api/m3-plugins/sidecar/missing/"),
      );
      assert.strictEqual(unavailable.status, 503);
      assert.strictEqual(
        unavailable.headers["Content-Security-Policy"],
        PLUGIN_CONTENT_SECURITY_POLICY,
      );

      // 502: the sidecar refused or timed out the proxy request.
      vi.spyOn(manager, "getSidecarPort").mockReturnValue(1234);
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => {
          throw new Error("proxy exploded");
        }),
      );
      const failed = await handleM3PluginHttpRequest(
        manager,
        request("/api/m3-plugins/sidecar/missing/"),
      );
      assert.strictEqual(failed.status, 502);
      assert.strictEqual(failed.headers["Content-Security-Policy"], PLUGIN_CONTENT_SECURITY_POLICY);
    } finally {
      vi.restoreAllMocks();
      vi.unstubAllGlobals();
      await manager.shutdown();
      await NodeFSP.rm(tmpDir, { recursive: true, force: true });
    }
  });
});
