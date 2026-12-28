// @effect-diagnostics nodeBuiltinImport:off - Reads the repository's own build files.
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";
import { expect, it } from "vite-plus/test";

const root = NodeURL.fileURLToPath(new URL("..", import.meta.url));
/** Only the step that expects a release build to refuse the feature may ask for one. */
const REFUSED = "build=(cargo build --locked --release -p ortresd --features fake-openai)";
/** They build ortresd only to test it. */
const TEST_ONLY = ["rust-branch-check.yml", "rust-workspace.yml"];

const filesOf = async (folder: string, keeps: (name: string) => boolean) => {
  const entries = await NodeFSP.readdir(NodePath.join(root, folder), {
    recursive: true,
    withFileTypes: true,
  });
  return entries
    .filter((entry) => entry.isFile() && !entry.parentPath.includes("node_modules"))
    .filter((entry) => keeps(entry.name))
    .map((entry) => NodePath.join(entry.parentPath, entry.name));
};

// The feature sends the tokens of a sign-in to an address from the environment.
it("builds no shipped ortresd with the fake OpenAI", async () => {
  const files = [
    ...(await filesOf(".github", (name) => !TEST_ONLY.includes(name))),
    ...(await filesOf("scripts", (name) => !name.includes(".test."))),
    ...(await filesOf("apps/desktop/scripts", (name) => !name.includes(".test."))),
    ...["package.json", ".cargo/config.toml", "rust/Cargo.toml"].map((file) =>
      NodePath.join(root, file),
    ),
  ];
  const texts = await Promise.all(files.map((file) => NodeFSP.readFile(file, "utf8")));
  const named = files.filter((_, index) => /fake-openai|--all-features/.test(texts[index]!));
  expect(named).toEqual([]);
  expect(files.some((file) => file.endsWith("release-desktop.yml"))).toBe(true);

  const manifest = NodePath.join(root, "rust/crates/ortresd/Cargo.toml");
  expect(await NodeFSP.readFile(manifest, "utf8")).not.toMatch(/^default\s*=/m);
  for (const name of TEST_ONLY) {
    const workflow = await NodeFSP.readFile(NodePath.join(root, ".github/workflows", name), "utf8");
    const lines = workflow
      .split("\n")
      .filter((line) => line.includes("--release") && line.trim() !== REFUSED);
    expect(lines.join("\n")).not.toMatch(/packages|FEATURES|features/);
  }
});
