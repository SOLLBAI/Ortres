// @effect-diagnostics nodeBuiltinImport:off -- reads the checked-in workflow files.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";
import { describe, expect, it } from "vite-plus/test";

const workflowsDir = NodeURL.fileURLToPath(new URL("../.github/workflows", import.meta.url));
const workflowFiles = NodeFS.readdirSync(workflowsDir).filter((file) => /\.ya?ml$/.test(file));
const readWorkflow = (file: string) =>
  NodeFS.readFileSync(NodePath.join(workflowsDir, file), "utf8");

describe("workflow runners", () => {
  it("runs the PR fingerprint check and the Windows lane on GitHub-hosted runners", () => {
    const fingerprint = readWorkflow("mobile-fingerprint-check.yml");
    expect(fingerprint).not.toMatch(/blacksmith-/);
    expect(fingerprint).toMatch(/runs-on: ubuntu-24\.04\n/);

    const windows = readWorkflow("windows-tests.yml");
    expect(windows).not.toMatch(/blacksmith-/);
    expect(windows).toMatch(/runs-on: windows-latest\n/);
  });

  it("records a runner decision for every remaining Blacksmith workflow", () => {
    const stillOnBlacksmith = workflowFiles.filter((file) =>
      /blacksmith-/.test(readWorkflow(file)),
    );
    expect(stillOnBlacksmith.length).toBeGreaterThan(0);

    const decisions = NodeFS.readFileSync(NodePath.join(workflowsDir, "RUNNERS.md"), "utf8");
    for (const file of stillOnBlacksmith) {
      expect(decisions, `${file} has no runner decision in RUNNERS.md`).toContain(`\`${file}\``);
    }
  });
});
