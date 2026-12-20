// Runs Node's real readClaudeLaunchArgSettings, claudeHistoryEndsOnFailedRequest and
// claudeResumeSessionAt (ClaudeAdapterV2.ts) on the fake inputs of scenarios.json.
// The files of `files` are written under a fresh temporary root (`home/` is the home directory,
// `project/` the thread's cwd); `{root}` in launch arguments is that root with `/` separators.
// Paths in answers are written with the root as `<root>` and `/` separators.
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenarios.json > node.ndjson
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as NodeServices from "@effect/platform-node/NodeServices";

const src = process.env.ORTRES_SRC;
const adapter = await import(src + "orchestration-v2/Adapters/ClaudeAdapterV2.ts");
const HostProcess = await import(src + "../../../packages/shared/src/HostProcess.ts");
const scenarios = JSON.parse(readFileSync(process.argv[2], "utf8"));

const root = mkdtempSync(join(tmpdir(), "claude-query-runner-"));
const slashRoot = root.replaceAll("\\", "/");
const portable = (text: string) => text.replaceAll("\\", "/").replaceAll(slashRoot, "<root>");
try {
  for (const [file, text] of Object.entries(scenarios.files as Record<string, string>)) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    writeFileSync(join(root, file), text);
  }
  for (const scenario of scenarios.settings) {
    const launchArgs =
      scenario.launchArgs === null ? null : scenario.launchArgs.replaceAll("{root}", slashRoot);
    const program = Effect.gen(function* () {
      return yield* adapter.readClaudeLaunchArgSettings({
        settings: launchArgs === null ? undefined : { launchArgs },
        cwd: join(root, "project"),
        fileSystem: yield* FileSystem.FileSystem,
        path: yield* Path.Path,
      });
    }).pipe(
      Effect.provideService(HostProcess.HomeDirectory, join(root, "home")),
      Effect.provide(NodeServices.layer),
    );
    const exit = await Effect.runPromiseExit(program);
    console.log(
      JSON.stringify({
        kind: "settings",
        name: scenario.name,
        value: Exit.isSuccess(exit) ? (exit.value ?? null) : null,
        error: Exit.isFailure(exit) ? portable((Cause.squash(exit.cause) as Error).message) : null,
      }),
    );
  }
  for (const scenario of scenarios.history) {
    const messages = scenario.messages;
    const boundary =
      scenario.resumeSessionAt === null
        ? messages.length
        : messages.findIndex((message: any) => message.uuid === scenario.resumeSessionAt) + 1;
    const history = messages.slice(0, boundary);
    console.log(
      JSON.stringify({
        kind: "history",
        name: scenario.name,
        endsOnFailedRequest: adapter.claudeHistoryEndsOnFailedRequest(history),
        resumeSessionAt:
          adapter.claudeResumeSessionAt(history) ?? scenario.resumeSessionAt ?? null,
      }),
    );
  }
} finally {
  rmSync(root, { recursive: true, force: true });
}
