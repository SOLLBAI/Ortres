// @effect-diagnostics nodeBuiltinImport:off -- Standalone CLI library: no Effect runtime is involved.
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as HostProcess from "@t3tools/shared/HostProcess";
import * as NodePath from "node:path";

const FRONTMATTER_PATTERN = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/;

const LIBRARY_DIRECTORY_NAME = "library";
const LIBRARY_SKILLS_DIRECTORY_NAME = "skills";
const SKILL_FILE_NAME = "SKILL.md";

export interface LibrarySkill {
  /** Directory name on disk, used as the link name in a harness. */
  readonly name: string;
  readonly description: string | null;
  readonly directory: string;
}

export interface SkillSyncOutcome {
  readonly linked: ReadonlyArray<string>;
  readonly unchanged: ReadonlyArray<string>;
  readonly removed: ReadonlyArray<string>;
  readonly skipped: ReadonlyArray<{ readonly name: string; readonly reason: string }>;
}

export function librarySkillsDirectory(baseDirectory: string): string {
  return NodePath.join(baseDirectory, LIBRARY_DIRECTORY_NAME, LIBRARY_SKILLS_DIRECTORY_NAME);
}

export function slugifySkillName(value: string): string {
  const slug = value
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^[-.]+|[-.]+$/g, "");
  return slug === "" ? "skill" : slug;
}

function parseFrontmatter(contents: string): { name?: string; description?: string } {
  const match = FRONTMATTER_PATTERN.exec(contents);
  if (!match) return {};
  const fields: { name?: string; description?: string } = {};
  for (const line of (match[1] ?? "").split(/\r?\n/)) {
    const separator = line.indexOf(":");
    if (separator <= 0) continue;
    const key = line.slice(0, separator).trim();
    if (key !== "name" && key !== "description") continue;
    const raw = line
      .slice(separator + 1)
      .replace(/\s+#.*$/, "")
      .trim();
    if (raw === "") continue;
    const value =
      (raw.startsWith('"') && raw.endsWith('"')) || (raw.startsWith("'") && raw.endsWith("'"))
        ? raw.slice(1, -1)
        : raw;
    fields[key] = value;
  }
  return fields;
}

async function readFileOrNull(path: string): Promise<string | null> {
  try {
    return await NodeFSP.readFile(path, "utf8");
  } catch {
    return null;
  }
}

async function readLibrarySkill(directory: string): Promise<LibrarySkill | null> {
  const contents = await readFileOrNull(NodePath.join(directory, SKILL_FILE_NAME));
  if (contents === null) return null;
  const frontmatter = parseFrontmatter(contents);
  return {
    name: NodePath.basename(directory),
    description: frontmatter.description?.trim() || null,
    directory,
  };
}

export async function listLibrarySkills(
  baseDirectory: string,
): Promise<ReadonlyArray<LibrarySkill>> {
  const root = librarySkillsDirectory(baseDirectory);
  let entries;
  try {
    entries = await NodeFSP.readdir(root, { withFileTypes: true });
  } catch {
    return [];
  }
  const skills: LibrarySkill[] = [];
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    const skill = await readLibrarySkill(NodePath.join(root, entry.name));
    if (skill !== null) skills.push(skill);
  }
  return skills.sort((left, right) => left.name.localeCompare(right.name));
}

/** True when `path` is strictly below `root`; both should already be real paths. */
export function isPathInside(root: string, path: string): boolean {
  const relative = NodePath.relative(root, path);
  return relative !== "" && !relative.startsWith("..") && !NodePath.isAbsolute(relative);
}

/**
 * Copies a skill's own files. A link is followed only to a file inside the skill, so a repository
 * can't pull outside files into the library or loop through a directory link.
 */
async function copySkillFiles(root: string, from: string, to: string): Promise<void> {
  await NodeFSP.mkdir(to, { recursive: true });
  for (const entry of await NodeFSP.readdir(from, { withFileTypes: true })) {
    const source = NodePath.join(from, entry.name);
    const target = NodePath.join(to, entry.name);
    if (entry.isDirectory()) {
      await copySkillFiles(root, source, target);
    } else if (entry.isFile()) {
      await NodeFSP.copyFile(source, target);
    } else if (entry.isSymbolicLink()) {
      const resolved = await NodeFSP.realpath(source).catch(() => null);
      if (resolved === null || !isPathInside(root, resolved)) continue;
      if ((await NodeFSP.stat(resolved)).isFile()) await NodeFSP.copyFile(resolved, target);
    }
  }
}

export async function importLibrarySkill(input: {
  readonly baseDirectory: string;
  readonly sourceDirectory: string;
  readonly name?: string | undefined;
  readonly force?: boolean;
}): Promise<LibrarySkill> {
  const contents = await readFileOrNull(NodePath.join(input.sourceDirectory, SKILL_FILE_NAME));
  if (contents === null) {
    throw new Error(`No ${SKILL_FILE_NAME} in ${input.sourceDirectory}`);
  }
  const frontmatter = parseFrontmatter(contents);
  const name = slugifySkillName(
    input.name ?? frontmatter.name ?? NodePath.basename(NodePath.resolve(input.sourceDirectory)),
  );
  const destination = NodePath.join(librarySkillsDirectory(input.baseDirectory), name);
  if (!(input.force === true)) {
    const existing = await readFileOrNull(NodePath.join(destination, SKILL_FILE_NAME));
    if (existing !== null) {
      throw new Error(`Skill ${name} already exists; pass --force to replace it`);
    }
  }
  // Copy beside the skills folder, then swap in, so a failed import leaves nothing behind and a
  // forced import from the destination itself still has its source while copying.
  const staging = NodePath.join(
    NodePath.dirname(librarySkillsDirectory(input.baseDirectory)),
    `.import-${NodeCrypto.randomUUID()}`,
  );
  try {
    const root = await NodeFSP.realpath(input.sourceDirectory);
    await copySkillFiles(root, root, staging);
    await NodeFSP.rm(destination, { recursive: true, force: true });
    await NodeFSP.mkdir(NodePath.dirname(destination), { recursive: true });
    await NodeFSP.rename(staging, destination);
  } finally {
    await NodeFSP.rm(staging, { recursive: true, force: true });
  }
  return { name, description: frontmatter.description?.trim() || null, directory: destination };
}

export async function removeLibrarySkill(input: {
  readonly baseDirectory: string;
  readonly name: string;
}): Promise<boolean> {
  const directory = NodePath.join(
    librarySkillsDirectory(input.baseDirectory),
    slugifySkillName(input.name),
  );
  const skill = await readLibrarySkill(directory);
  if (skill === null) return false;
  await NodeFSP.rm(directory, { recursive: true, force: true });
  return true;
}

function isInside(parent: string, candidate: string): boolean {
  const relative = NodePath.relative(parent, candidate);
  return relative !== "" && !relative.startsWith("..") && !NodePath.isAbsolute(relative);
}

async function linkTargetsSource(linkPath: string, sourceDirectory: string): Promise<boolean> {
  try {
    const target = await NodeFSP.readlink(linkPath);
    const resolved = NodePath.resolve(NodePath.dirname(linkPath), target);
    const [linkReal, sourceReal] = await Promise.all([
      NodeFSP.realpath(resolved).catch(() => resolved),
      NodeFSP.realpath(sourceDirectory).catch(() => sourceDirectory),
    ]);
    return linkReal === sourceReal;
  } catch {
    return false;
  }
}

/**
 * Links every library skill into a harness skills directory. Only entries this library owns are
 * replaced or removed; a real skill the person installed by hand is left untouched.
 */
export async function syncSkillsToDirectory(input: {
  readonly baseDirectory: string;
  readonly targetDirectory: string;
}): Promise<SkillSyncOutcome> {
  const libraryDirectory = librarySkillsDirectory(input.baseDirectory);
  await NodeFSP.mkdir(input.targetDirectory, { recursive: true });
  const libraryReal = await NodeFSP.realpath(libraryDirectory).catch(() => libraryDirectory);
  const skills = await listLibrarySkills(input.baseDirectory);
  const linked: string[] = [];
  const unchanged: string[] = [];
  const removed: string[] = [];
  const skipped: Array<{ name: string; reason: string }> = [];

  for (const skill of skills) {
    const target = NodePath.join(input.targetDirectory, skill.name);
    let stats;
    try {
      stats = await NodeFSP.lstat(target);
    } catch {
      stats = null;
    }
    if (stats === null) {
      await NodeFSP.symlink(
        skill.directory,
        target,
        HostProcess.Platform.defaultValue() === "win32" ? "junction" : "dir",
      );
      linked.push(skill.name);
      continue;
    }
    if (!stats.isSymbolicLink()) {
      skipped.push({ name: skill.name, reason: "a real directory already exists" });
      continue;
    }
    if (await linkTargetsSource(target, skill.directory)) {
      unchanged.push(skill.name);
      continue;
    }
    const targetPath = await NodeFSP.readlink(target).catch(() => null);
    const resolved =
      targetPath === null ? null : NodePath.resolve(input.targetDirectory, targetPath);
    if (resolved === null || !isInside(libraryReal, resolved)) {
      skipped.push({ name: skill.name, reason: "a link to another directory already exists" });
      continue;
    }
    await NodeFSP.rm(target, { force: true });
    await NodeFSP.symlink(
      skill.directory,
      target,
      HostProcess.Platform.defaultValue() === "win32" ? "junction" : "dir",
    );
    linked.push(skill.name);
  }

  let targetEntries: ReadonlyArray<import("node:fs").Dirent>;
  try {
    targetEntries = await NodeFSP.readdir(input.targetDirectory, { withFileTypes: true });
  } catch {
    targetEntries = [];
  }
  const libraryNames = new Set(skills.map((skill) => skill.name));
  for (const entry of targetEntries) {
    if (libraryNames.has(entry.name)) continue;
    const target = NodePath.join(input.targetDirectory, entry.name);
    let stats;
    try {
      stats = await NodeFSP.lstat(target);
    } catch {
      continue;
    }
    if (!stats.isSymbolicLink()) continue;
    const targetPath = await NodeFSP.readlink(target).catch(() => null);
    if (targetPath === null) continue;
    const resolved = NodePath.resolve(input.targetDirectory, targetPath);
    if (!isInside(libraryReal, resolved)) continue;
    await NodeFSP.rm(target, { force: true });
    removed.push(entry.name);
  }

  return { linked, unchanged, removed, skipped };
}
