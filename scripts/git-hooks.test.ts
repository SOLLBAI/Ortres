// @effect-diagnostics nodeBuiltinImport:off
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import { expect, it } from "vite-plus/test";

const root = NodePath.join(import.meta.dirname, "..");
const read = (file: string) => NodeFS.readFileSync(NodePath.join(root, file), "utf8");

it("runs the repo's fast checks before a push", () => {
  expect(read(".vite-hooks/pre-push")).toContain("vp run check:changed");
});

it("keeps the push skippable for emergencies", () => {
  const dispatcher = read(".vite-hooks/_/h");
  expect(dispatcher).toContain("VP_GIT_HOOKS");
  expect(dispatcher).toContain('= "0"');
});

it("installs the hooks during setup", () => {
  const packageJson = JSON.parse(read("package.json")) as { scripts?: { prepare?: string } };
  expect(packageJson.scripts?.prepare).toContain("vp config");
});
