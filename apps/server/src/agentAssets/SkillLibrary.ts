// @effect-diagnostics nodeBuiltinImport:off -- Standalone CLI library: no Effect runtime is involved.
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as HostProcess from "@t3tools/shared/HostProcess";
import * as NodePath from "node:path";
import { parse as parseYamlDocument } from "yaml";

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

function slugOf(value: string): string {
  return value
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^[-.]+|[-.]+$/g, "");
}

/** A library folder name as the scanner reports it: one path segment, used unchanged. */
function exactSkillName(value: string): string {
  const name = value.trim();
  if (name === "" || name === "." || name === ".." || name.includes("/") || name.includes("\\")) {
    throw new Error(`Invalid skill folder name: ${value}`);
  }
  return name;
}

export function slugifySkillName(value: string): string {
  return slugOf(value) || "skill";
}

/**
 * The first candidate that has a readable slug. A name with no Latin letters or digits (CJK, for
 * instance) gets a short hash, so two such skills don't both become `skill`.
 */
function skillSlug(candidates: ReadonlyArray<string>): string {
  for (const candidate of candidates) {
    const slug = slugOf(candidate);
    if (slug !== "") return slug;
  }
  const hash = NodeCrypto.createHash("sha256")
    .update(candidates[0] ?? "")
    .digest("hex");
  return `skill-${hash.slice(0, 8)}`;
}

export function parseSkillFrontmatter(contents: string): { name?: string; description?: string } {
  const match = FRONTMATTER_PATTERN.exec(contents.replace(/^\uFEFF/, ""));
  if (!match) return {};
  let parsed: unknown;
  try {
    parsed = parseYamlDocument(match[1] ?? "");
  } catch {
    return {};
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return {};
  const fields: { name?: string; description?: string } = {};
  for (const key of ["name", "description"] as const) {
    const value: unknown = Reflect.get(parsed, key);
    if (typeof value === "string" && value.trim() !== "") fields[key] = value;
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
  const frontmatter = parseSkillFrontmatter(contents);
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

export async function importLibrarySkill(input: {
  readonly baseDirectory: string;
  readonly sourceDirectory: string;
  readonly name?: string | undefined;
  readonly force?: boolean;
  /** Keep the given folder name exactly, as the scanner reports a slug. */
  readonly exactName?: boolean;
}): Promise<LibrarySkill> {
  const contents = await readFileOrNull(NodePath.join(input.sourceDirectory, SKILL_FILE_NAME));
  if (contents === null) {
    throw new Error(`No ${SKILL_FILE_NAME} in ${input.sourceDirectory}`);
  }
  const frontmatter = parseSkillFrontmatter(contents);
  const name =
    input.exactName === true
      ? exactSkillName(
          input.name ??
            frontmatter.name ??
            NodePath.basename(NodePath.resolve(input.sourceDirectory)),
        )
      : skillSlug([
          ...(input.name === undefined ? [] : [input.name]),
          ...(frontmatter.name === undefined ? [] : [frontmatter.name]),
          NodePath.basename(NodePath.resolve(input.sourceDirectory)),
        ]);
  const destination = NodePath.join(librarySkillsDirectory(input.baseDirectory), name);
  if (!(input.force === true)) {
    const existing = await readFileOrNull(NodePath.join(destination, SKILL_FILE_NAME));
    if (existing !== null) {
      throw new Error(`Skill ${name} already exists. Replace it or remove it first.`);
    }
  }
  // Copy beside the skills folder, then swap in, so a failed import leaves nothing behind and a
  // forced import from the destination itself still has its source while copying.
  const staging = NodePath.join(
    NodePath.dirname(librarySkillsDirectory(input.baseDirectory)),
    `.import-${NodeCrypto.randomUUID()}`,
  );
  try {
    // The library owns real files rather than links into a checkout that may move, but a link
    // must never pull in a file from outside the skill or send the copy around a cycle.
    const sourceRoot = await NodeFSP.realpath(input.sourceDirectory).catch(() =>
      NodePath.resolve(input.sourceDirectory),
    );
    await copySkillTree(input.sourceDirectory, staging, {
      sourceRoot,
      directoriesOnPath: new Set(),
    });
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
  /** Match the folder name exactly, as the scanner reports a slug. */
  readonly exactName?: boolean;
}): Promise<boolean> {
  const directory = NodePath.join(
    librarySkillsDirectory(input.baseDirectory),
    input.exactName === true ? exactSkillName(input.name) : slugifySkillName(input.name),
  );
  const skill = await readLibrarySkill(directory);
  if (skill === null) return false;
  await NodeFSP.rm(directory, { recursive: true, force: true });
  return true;
}

/**
 * A link this sync made: one resolving into the library, or one into a `library/skills` folder
 * that has since moved, so a dangling link from an old location is still cleaned up.
 */
async function pointsIntoLibrary(linkPath: string, libraryReal: string): Promise<boolean> {
  const target = await NodeFSP.readlink(linkPath).catch(() => null);
  if (target === null) return false;
  const resolved = NodePath.resolve(NodePath.dirname(linkPath), target);
  const real = await NodeFSP.realpath(resolved).catch(() => null);
  if (real !== null && isPathInside(libraryReal, real)) return true;
  const parent = NodePath.dirname(resolved);
  return (
    NodePath.basename(parent) === LIBRARY_SKILLS_DIRECTORY_NAME &&
    NodePath.basename(NodePath.dirname(parent)) === LIBRARY_DIRECTORY_NAME
  );
}

/**
 * Copies a skill as real files, treating each entry on its own. A link is only read when it points
 * inside the skill, and a directory already on the current path is not entered again, so neither an
 * outside file nor a self-referencing link reaches the library.
 */
async function copySkillTree(
  source: string,
  destination: string,
  state: { readonly sourceRoot: string; readonly directoriesOnPath: Set<string> },
): Promise<void> {
  const stats = await NodeFSP.lstat(source);
  if (stats.isSymbolicLink()) {
    const resolved = await NodeFSP.realpath(source).catch(() => null);
    if (
      resolved === null ||
      (resolved !== state.sourceRoot && !isPathInside(state.sourceRoot, resolved))
    )
      return;
    await copySkillTree(resolved, destination, state);
    return;
  }
  if (stats.isDirectory()) {
    const real = await NodeFSP.realpath(source).catch(() => source);
    if (state.directoriesOnPath.has(real)) return;
    state.directoriesOnPath.add(real);
    try {
      await NodeFSP.mkdir(destination, { recursive: true });
      for (const entry of await NodeFSP.readdir(source)) {
        await copySkillTree(NodePath.join(source, entry), NodePath.join(destination, entry), state);
      }
    } finally {
      state.directoriesOnPath.delete(real);
    }
    return;
  }
  if (stats.isFile()) await NodeFSP.copyFile(source, destination);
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
    if (!(await pointsIntoLibrary(target, libraryReal))) {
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
    if (!(await pointsIntoLibrary(target, libraryReal))) continue;
    await NodeFSP.rm(target, { force: true });
    removed.push(entry.name);
  }

  return { linked, unchanged, removed, skipped };
}
