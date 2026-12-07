// @effect-diagnostics nodeBuiltinImport:off -- Standalone CLI library: no Effect runtime is involved.
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeOS from "node:os";

import {
  importLibrarySkill,
  librarySkillsDirectory,
  listLibrarySkills,
  parseSkillFrontmatter,
  removeLibrarySkill,
  slugifySkillName,
  syncSkillsToDirectory,
} from "./SkillLibrary.ts";

const BOM = String.fromCharCode(0xfeff);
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

  it("copies a skill's own files but none of the links that lead out of it", async () => {
    const base = await makeRoot();
    const project = NodePath.join(base, "project");
    const source = NodePath.join(project, ".claude", "skills", "linked");
    await writeSkill(source, "linked");
    await NodeFSP.mkdir(NodePath.join(source, "docs"));
    await NodeFSP.writeFile(NodePath.join(source, "docs", "notes.md"), "notes", "utf8");
    const outside = NodePath.join(base, "outside");
    await NodeFSP.mkdir(outside);
    await NodeFSP.writeFile(NodePath.join(outside, "KEY"), "secret", "utf8");
    // "junction" lets this run on Windows without symlink rights; other platforms ignore it.
    await NodeFSP.symlink(outside, NodePath.join(source, "keys"), "junction");
    await NodeFSP.symlink(project, NodePath.join(source, "loop"), "junction");

    const imported = await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

    expect((await NodeFSP.readdir(imported.directory)).toSorted()).toEqual(["SKILL.md", "docs"]);
    expect(
      await NodeFSP.readFile(NodePath.join(imported.directory, "docs", "notes.md"), "utf8"),
    ).toBe("notes");
    const library = NodePath.dirname(librarySkillsDirectory(base));
    expect(await NodeFSP.readdir(library)).toEqual(["skills"]);
  });

  it("replaces a skill from its own library folder without losing it", async () => {
    const base = await makeRoot();
    const source = NodePath.join(base, "source", "alpha");
    await writeSkill(source, "alpha", "First");
    const imported = await importLibrarySkill({ baseDirectory: base, sourceDirectory: source });

    await importLibrarySkill({
      baseDirectory: base,
      sourceDirectory: imported.directory,
      force: true,
    });

    expect((await listLibrarySkills(base)).map((skill) => skill.description)).toEqual(["First"]);
  });

  it("reads frontmatter as YAML: a BOM, quotes with #, and block scalars", () => {
    expect(
      parseSkillFrontmatter(
        `${BOM}---\nname: "Fix issue #12"\ndescription: >\n  Folded\n  text\n---\n`,
      ),
    ).toEqual({ name: "Fix issue #12", description: "Folded text\n" });
    expect(parseSkillFrontmatter("---\nname: [unclosed\n---\n")).toEqual({});
  });

  it("gives skills whose names have no Latin letters their own folders", async () => {
    const base = await makeRoot();
    const first = NodePath.join(base, "source", "测试");
    const second = NodePath.join(base, "source", "工具");
    await writeSkill(first, "测试");
    await writeSkill(second, "工具");

    const one = await importLibrarySkill({ baseDirectory: base, sourceDirectory: first });
    const two = await importLibrarySkill({ baseDirectory: base, sourceDirectory: second });

    expect(one.name).toMatch(/^skill-[0-9a-f]{8}$/);
    expect(two.name).not.toBe(one.name);
    expect(await listLibrarySkills(base)).toHaveLength(2);
  });

  it("relinks and cleans up links left at a library's previous location", async () => {
    const target = NodePath.join(await makeRoot(), "claude", "skills");
    const oldBase = await makeRoot();
    for (const name of ["alpha", "beta"]) {
      await writeSkill(NodePath.join(oldBase, "source", name), name);
      await importLibrarySkill({
        baseDirectory: oldBase,
        sourceDirectory: NodePath.join(oldBase, "source", name),
      });
    }
    await syncSkillsToDirectory({ baseDirectory: oldBase, targetDirectory: target });
    const newBase = await makeRoot();
    await writeSkill(NodePath.join(newBase, "source", "alpha"), "alpha", "Moved");
    await importLibrarySkill({
      baseDirectory: newBase,
      sourceDirectory: NodePath.join(newBase, "source", "alpha"),
    });
    await NodeFSP.rm(oldBase, { recursive: true, force: true });

    const outcome = await syncSkillsToDirectory({
      baseDirectory: newBase,
      targetDirectory: target,
    });

    expect(outcome.linked).toEqual(["alpha"]);
    expect(outcome.removed).toEqual(["beta"]);
    expect(await NodeFSP.readFile(NodePath.join(target, "alpha", "SKILL.md"), "utf8")).toContain(
      "Moved",
    );
  });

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
