// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - A one-shot CLI; synchronous Node APIs keep it small.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import {
  importLibrarySkill,
  librarySkillsDirectory,
  listLibrarySkills,
  removeLibrarySkill,
  syncSkillsToDirectory,
} from "../apps/server/src/agentAssets/SkillLibrary.ts";

const USAGE = `Usage: node scripts/skills.ts <command> [options]

  list                        Skills installed in the global library
  import <directory>          Copy a skill folder (with SKILL.md) into the library
  remove <name>               Remove a skill from the library
  sync                        Link every library skill into each chosen harness

Options:
  --base-dir <path>           Ortres data directory (default: ORTRES_HOME or ~/.ortres)
  --to <path>                 Harness skills directory to link into (default: Claude Code)
  --name <name>               Library name for import (default: frontmatter name or folder)
  --force                     Replace an existing library skill on import
`;

function flag(args: ReadonlyArray<string>, name: string): string | undefined {
  const index = args.indexOf(name);
  if (index === -1) return undefined;
  const value = args[index + 1];
  if (value === undefined || value.startsWith("--")) {
    throw new Error(`${name} needs a value`);
  }
  return value;
}

function baseDirectory(args: ReadonlyArray<string>): string {
  return (
    flag(args, "--base-dir") ??
    process.env.ORTRES_HOME?.trim() ??
    NodePath.join(NodeOS.homedir(), ".ortres")
  );
}

function claudeSkillsDirectory(): string {
  const configDir = process.env.CLAUDE_CONFIG_DIR?.trim();
  return NodePath.join(
    configDir === undefined || configDir === ""
      ? NodePath.join(NodeOS.homedir(), ".claude")
      : configDir,
    "skills",
  );
}

async function run(args: ReadonlyArray<string>): Promise<number> {
  const command = args[0];
  const base = baseDirectory(args);

  switch (command) {
    case "list": {
      const skills = await listLibrarySkills(base);
      if (skills.length === 0) {
        console.log(`No skills in ${librarySkillsDirectory(base)}`);
        return 0;
      }
      for (const skill of skills) {
        console.log(
          `${skill.name}${skill.description === null ? "" : `\t${skill.description}`}\t${skill.directory}`,
        );
      }
      return 0;
    }
    case "import": {
      const source = args[1];
      if (source === undefined || source.startsWith("--")) {
        console.error(USAGE);
        return 2;
      }
      const skill = await importLibrarySkill({
        baseDirectory: base,
        sourceDirectory: NodePath.resolve(source),
        ...(flag(args, "--name") === undefined ? {} : { name: flag(args, "--name") }),
        force: args.includes("--force"),
      });
      console.log(`Imported ${skill.name} into ${skill.directory}`);
      return 0;
    }
    case "remove": {
      const name = args[1];
      if (name === undefined || name.startsWith("--")) {
        console.error(USAGE);
        return 2;
      }
      const removed = await removeLibrarySkill({ baseDirectory: base, name });
      console.log(removed ? `Removed ${name}` : `No skill named ${name}`);
      return removed ? 0 : 1;
    }
    case "sync": {
      const target = flag(args, "--to") ?? claudeSkillsDirectory();
      const outcome = await syncSkillsToDirectory({ baseDirectory: base, targetDirectory: target });
      for (const name of outcome.linked) console.log(`linked ${name}`);
      for (const name of outcome.unchanged) console.log(`unchanged ${name}`);
      for (const name of outcome.removed) console.log(`removed ${name}`);
      for (const skipped of outcome.skipped) {
        console.log(`skipped ${skipped.name}: ${skipped.reason}`);
      }
      console.log(`Synced into ${target}`);
      return 0;
    }
    default: {
      if (command === "help" || command === "--help" || command === undefined) {
        console.log(USAGE);
        return command === undefined ? 2 : 0;
      }
      console.error(`Unknown command: ${command}\n`);
      console.error(USAGE);
      return 2;
    }
  }
}

if (process.argv[1] !== undefined) {
  // Ensure the library root exists so `list` on a fresh install is not an error.
  await NodeFSP.mkdir(librarySkillsDirectory(baseDirectory(process.argv.slice(2))), {
    recursive: true,
  }).catch(() => {});
}

process.exitCode = await run(process.argv.slice(2)).catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : String(error));
  return 1;
});
