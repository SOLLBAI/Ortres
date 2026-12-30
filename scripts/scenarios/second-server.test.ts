// @effect-diagnostics nodeBuiltinImport:off - runs a failing server fixture in an isolated directory.
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import { expect, it, vi } from "vite-plus/test";

const root = await vi.hoisted(async () => {
  const fs = await import("node:fs/promises");
  const os = await import("node:os");
  const path = await import("node:path");
  return fs.mkdtemp(path.join(os.tmpdir(), "second-server-exit-"));
});

vi.mock("../e2e.config.ts", () => ({
  APP_DIR: root,
  T3_HOME: NodePath.join(root, "home"),
}));

import { startSecondServer } from "./second-server.ts";

it("rejects readiness when the second server exits before printing a token", async () => {
  // Any program that fails at once stands in for ortresd: Node does not know `--without-node`.
  vi.stubEnv("ORTRES_ORTRESD_PATH", process.execPath);
  const server = startSecondServer();
  try {
    await expect(server.ready).rejects.toMatchObject({
      message: "The second server exited with code 9 at startup.",
    });
  } finally {
    await server.stop();
    vi.unstubAllEnvs();
    await NodeFSP.rm(root, { recursive: true, force: true });
  }
});
