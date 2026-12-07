// @effect-diagnostics nodeBuiltinImport:off -- Standalone CLI library: no Effect runtime is involved.
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeOS from "node:os";
import { symlinksSupported } from "@t3tools/shared/testing/symlinks";

import {
  importLibrarySkill,
  librarySkillsDirectory,
  listLibrarySkills,
  removeLibrarySkill,
  slugifySkillName,
  syncSkillsToDirectory,
} from "./SkillLibrary.ts";

const createdRoots: string[] = [];

async function makeRoot(): Promise<string> {
  const root = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "t3-skill-library-"));
  createdRoots.push(root);
  return root;
}

async function writeSkill(directory: string, name: string, description?: string): Promise<void> {
  await NodeFSP.mkdir(directory, { recursive: true });
  const frontmatter = [`name: ${name}`, ...(description ? [`description: ${description}`] : [])];
  await NodeFSP.writeFile(
    NodePath.join(directory, "SKILL.md"),
    `---\n${frontmatter.join("\n")}\n---\n\n# ${name}\n`,
    "utf8",
  );
}

async function linkDirectory(target: string, linkPath: string): Promise<void> {
  // A junction needs no elevation on Windows; the type is ignored on other platforms.
  await NodeFSP.symlink(target, linkPath, "junction");
}

afterEach(async () => {
  await Promise.all(
    createdRoots.splice(0).map((root) => NodeFSP.rm(root, { recursive: true, force: true })),
  );
});

describe("slugifySkillName", () => {
  it("keeps a readable name and drops unsafe characters", () => {
    expect(slugifySkillName("T3 Workflows!")).toBe("t3-workflows");
    expect(slugifySkillName("  ")).toBe("skill");
  });
});

describe("skill library", () => {
  it("imports a skill folder and reads its description", async () => {
    const base = await makeRoot();
    const source = NodePath.join(base, "source", "deep-research");
    await writeSkill(source, "Deep Research", "Cross-check evidence before answering");

    const imported = await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

    expect(imported.name).toBe("deep-research");
    expect(imported.description).toBe("Cross-check evidence before answering");
    expect(await NodeFSP.readFile(NodePath.join(imported.directory, "SKILL.md"), "utf8")).toContain(
      "Deep Research",
    );
    expect((await listLibrarySkills(base)).map((skill) => skill.name)).toEqual(["deep-research"]);
  });

  it("refuses to replace an existing skill without force", async () => {
    const base = await makeRoot();
    const source = NodePath.join(base, "source", "alpha");
    await writeSkill(source, "alpha");
    await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

    await expect(
      importLibrarySkill({ baseDirectory: base, sourceDirectory: source }),
    ).rejects.toThrow(/already exists/);
  });

  it.skipIf(!symlinksSupported)(
    "imports a skill without following a link to a directory outside it",
    async () => {
      const base = await makeRoot();
      const source = NodePath.join(base, "source", "alpha");
      await writeSkill(source, "alpha");
      const outside = NodePath.join(base, "outside");
      await NodeFSP.mkdir(outside, { recursive: true });
      await NodeFSP.writeFile(NodePath.join(outside, "secret.txt"), "do not copy", "utf8");
      await linkDirectory(outside, NodePath.join(source, "linked-outside"));

      const imported = await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

      await expect(
        NodeFSP.stat(NodePath.join(imported.directory, "linked-outside")),
      ).rejects.toThrow();
      expect(
        await NodeFSP.readFile(NodePath.join(imported.directory, "SKILL.md"), "utf8"),
      ).toContain("alpha");
    },
  );

  it.skipIf(!symlinksSupported)(
    "copies a link to a directory inside the skill as real files",
    async () => {
      const base = await makeRoot();
      const source = NodePath.join(base, "source", "alpha");
      const shared = NodePath.join(source, "assets", "shared");
      await writeSkill(source, "alpha");
      await NodeFSP.mkdir(shared, { recursive: true });
      await NodeFSP.writeFile(NodePath.join(shared, "notes.txt"), "shared notes", "utf8");
      await linkDirectory(shared, NodePath.join(source, "shared"));

      const imported = await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

      expect(
        (await NodeFSP.lstat(NodePath.join(imported.directory, "shared"))).isSymbolicLink(),
      ).toBe(false);
      expect(
        await NodeFSP.readFile(NodePath.join(imported.directory, "shared", "notes.txt"), "utf8"),
      ).toBe("shared notes");
    },
  );

  it.skipIf(!symlinksSupported)(
    "does not loop when a link points back to an ancestor of the skill",
    async () => {
      const base = await makeRoot();
      const source = NodePath.join(base, "source", "alpha");
      await writeSkill(source, "alpha");
      const content = NodePath.join(source, "content");
      await NodeFSP.mkdir(content, { recursive: true });
      await NodeFSP.writeFile(NodePath.join(content, "guide.txt"), "guide", "utf8");
      await linkDirectory(source, NodePath.join(content, "loop"));

      const imported = await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

      expect(
        await NodeFSP.readFile(NodePath.join(imported.directory, "content", "guide.txt"), "utf8"),
      ).toBe("guide");
      await expect(
        NodeFSP.stat(NodePath.join(imported.directory, "content", "loop")),
      ).rejects.toThrow();
    },
  );

  it("links skills into a harness and removes the links when the library loses them", async () => {
    const base = await makeRoot();
    const source = NodePath.join(base, "source", "alpha");
    const target = NodePath.join(base, "claude", "skills");
    await writeSkill(source, "alpha", "First skill");
    await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

    const first = await syncSkillsToDirectory({ baseDirectory: base, targetDirectory: target });
    expect(first.linked).toEqual(["alpha"]);
    expect(await NodeFSP.readFile(NodePath.join(target, "alpha", "SKILL.md"), "utf8")).toContain(
      "First skill",
    );

    const second = await syncSkillsToDirectory({ baseDirectory: base, targetDirectory: target });
    expect(second.unchanged).toEqual(["alpha"]);
    expect(second.linked).toEqual([]);

    await NodeFSP.writeFile(
      NodePath.join(source, "SKILL.md"),
      "---\nname: alpha\n---\n\nupdated\n",
      "utf8",
    );
    await importLibrarySkill({ baseDirectory: base, sourceDirectory: source, force: true });
    expect(await NodeFSP.readFile(NodePath.join(target, "alpha", "SKILL.md"), "utf8")).toContain(
      "updated",
    );

    await removeLibrarySkill({ baseDirectory: base, name: "alpha" });
    expect(await listLibrarySkills(base)).toEqual([]);
    const third = await syncSkillsToDirectory({ baseDirectory: base, targetDirectory: target });
    expect(third.removed).toEqual(["alpha"]);
    await expect(NodeFSP.stat(NodePath.join(target, "alpha"))).rejects.toThrow();
  });

  it("leaves a hand-installed skill alone", async () => {
    const base = await makeRoot();
    const source = NodePath.join(base, "source", "alpha");
    const target = NodePath.join(base, "claude", "skills");
    await writeSkill(source, "alpha");
    await writeSkill(NodePath.join(target, "alpha"), "alpha");
    await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

    const outcome = await syncSkillsToDirectory({ baseDirectory: base, targetDirectory: target });

    expect(outcome.skipped).toEqual([{ name: "alpha", reason: "a real directory already exists" }]);
    expect((await NodeFSP.lstat(NodePath.join(target, "alpha"))).isSymbolicLink()).toBe(false);
  });

  it("creates the library directory on demand", async () => {
    const base = await makeRoot();
    expect(await listLibrarySkills(base)).toEqual([]);
    expect(NodePath.basename(librarySkillsDirectory(base))).toBe("skills");
  });
});
