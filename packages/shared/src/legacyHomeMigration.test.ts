// @effect-diagnostics nodeBuiltinImport:off -- Builds real folders to exercise the migration.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "vite-plus/test";

import { migrateLegacyHome, MOVED_MARKER_FILENAME } from "./legacyHomeMigration.ts";

const roots: string[] = [];
const tempRoot = () => {
  const root = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-home-migration-"));
  roots.push(root);
  return root;
};

const seedLegacy = (root: string, contents = "keep me") => {
  const legacy = NodePath.join(root, ".t3");
  NodeFS.mkdirSync(NodePath.join(legacy, "userdata"), { recursive: true });
  NodeFS.writeFileSync(NodePath.join(legacy, "userdata", "statev2.sqlite"), contents);
  return legacy;
};

afterEach(() => {
  for (const root of roots.splice(0)) NodeFS.rmSync(root, { recursive: true, force: true });
});

describe("migrateLegacyHome", () => {
  it("moves ~/.t3 to ~/.ortres and leaves a pointer at the old path", () => {
    const root = tempRoot();
    const legacy = seedLegacy(root);
    const result = migrateLegacyHome({ homeDirectory: root, isStateDirOwned: () => false });

    expect(result.status).toBe("moved");
    const moved = NodePath.join(root, ".ortres", "userdata", "statev2.sqlite");
    expect(NodeFS.readFileSync(moved, "utf8")).toBe("keep me");

    // Old tools still find the data: either a link back, or the MOVED note.
    const legacyInfo = NodeFS.lstatSync(legacy);
    if (legacyInfo.isSymbolicLink()) {
      expect(NodeFS.realpathSync(legacy)).toBe(NodeFS.realpathSync(NodePath.join(root, ".ortres")));
    } else {
      expect(NodeFS.existsSync(NodePath.join(legacy, MOVED_MARKER_FILENAME))).toBe(true);
    }
  });

  it("does nothing when the new home already exists", () => {
    const root = tempRoot();
    seedLegacy(root);
    NodeFS.mkdirSync(NodePath.join(root, ".ortres"));
    const result = migrateLegacyHome({ homeDirectory: root, isStateDirOwned: () => false });
    expect(result.status).toBe("already-migrated");
    expect(NodeFS.existsSync(NodePath.join(root, ".t3", "userdata", "statev2.sqlite"))).toBe(true);
  });

  it("never moves a home a running server owns", () => {
    const root = tempRoot();
    seedLegacy(root);
    const result = migrateLegacyHome({ homeDirectory: root, isStateDirOwned: () => true });
    expect(result.status).toBe("skipped-active-owner");
    expect(NodeFS.existsSync(NodePath.join(root, ".t3", "userdata", "statev2.sqlite"))).toBe(true);
    expect(NodeFS.existsSync(NodePath.join(root, ".ortres"))).toBe(false);
  });

  it("reports nothing to migrate when no legacy home exists", () => {
    const root = tempRoot();
    expect(migrateLegacyHome({ homeDirectory: root }).status).toBe("nothing-to-migrate");
  });
});
