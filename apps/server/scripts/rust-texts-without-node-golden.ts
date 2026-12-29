// @effect-diagnostics nodeBuiltinImport:off globalConsole:off processEnv:off - Records what the real services ask a made-up model and answer ortresd about texts for Git and reviews, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  DEFAULT_SERVER_SETTINGS,
  type ServerProvider,
  type ServerSettings as Settings,
  SourceControlProviderError,
  TextGenerationError,
} from "@ortres/contracts";
import type { ProviderInstance } from "@ortres/provider-core/server/driver";
import * as TextGenerationOperations from "@ortres/provider-core/server/textGenerationOperations";
import type { SourceControlProvider } from "@ortres/source-control-core/server/SourceControlProvider";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";

import * as AgentProfiles from "../src/agentProfiles/AgentProfileService.ts";
import * as BackgroundPolicy from "../src/background/BackgroundPolicy.ts";
import * as ServerConfig from "../src/config.ts";
import * as GitManager from "../src/git/GitManager.ts";
import * as ProjectStore from "../src/orchestration-v2/ProjectStore.ts";
import * as ProjectionStore from "../src/orchestration-v2/ProjectionStore.ts";
import * as OrtresdInternal from "../src/ortresd/OrtresdInternal.ts";
import * as OrtresdReviewGuides from "../src/ortresd/OrtresdReviewGuides.ts";
import * as OrtresdStackedActions from "../src/ortresd/OrtresdStackedActions.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as ProjectSetupScriptRunner from "../src/project/ProjectSetupScriptRunner.ts";
import * as ProviderInstallationGate from "../src/provider/ProviderInstallationGate.ts";
import * as ProviderInstanceRegistry from "../src/provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../src/provider/ProviderRegistry.ts";
import * as PullRequestReviewGuideService from "../src/pullRequest/PullRequestReviewGuideService.ts";
import * as PullRequestService from "../src/pullRequest/PullRequestService.ts";
import * as ServerSettings from "../src/serverSettings.ts";
import * as SourceControlProviderRegistry from "../src/sourceControl/SourceControlProviderRegistry.ts";
import * as TextGeneration from "../src/textGeneration/TextGeneration.ts";
import * as TextGenerators from "../src/textGeneration/TextGenerators.ts";
import * as GitVcsDriver from "../src/vcs/GitVcsDriver.ts";
import * as VcsDriverRegistry from "../src/vcs/VcsDriverRegistry.ts";
import * as VcsProcess from "../src/vcs/VcsProcess.ts";
import * as TaskFolders from "../src/workspace/TaskFolders.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-texts-without-node-golden.ts <output.json>");
const output = NodePath.resolve(target);
process.env.GIT_CONFIG_NOSYSTEM = "1";

type Json = Record<string, unknown>;
const root = requireGoldenPath(NodePath.join(goldenHome, "made")).replaceAll("\\", "/");
NodeFS.mkdirSync(root);
const placed = <A>(value: A): A => JSON.parse(JSON.stringify(value).replaceAll("$", root)) as A;
const named = (value: unknown): unknown =>
  JSON.parse(
    JSON.stringify(value ?? null)
      .replaceAll("\\\\", "/")
      .replaceAll(root, "$"),
  );

type Step =
  | { readonly in: string; readonly git: ReadonlyArray<string> }
  | { readonly write: string; readonly text: string };
const git = (folder: string, ...args: ReadonlyArray<string>): Step => ({ in: folder, git: args });
const write = (path: string, text: string): Step => ({ write: path, text });
const commit = (folder: string, subject: string, file: string, text: string) => [
  write(`${folder}/${file}`, text),
  git(folder, "add", "."),
  git(folder, "commit", "-q", "-m", subject),
];
const repository = (folder: string) => [
  git(".", "init", "-q", "-b", "main", "--template=", folder),
  git(folder, "config", "core.autocrlf", "false"),
];
const setup: ReadonlyArray<Step> = [
  git(".", "init", "-q", "--bare", "-b", "main", "--template=", "origin.git"),
  ...repository("work"),
  ...commit("work", "feat: first", "one.txt", "one\n"),
  git("work", "remote", "add", "origin", "$/origin.git"),
  git("work", "push", "-q", "-u", "origin", "main"),
  // The remote's branch is ahead of the local one of the same name.
  ...commit("work", "fix(shop): second.", "two.txt", "two\n"),
  git("work", "push", "-q", "origin", "main"),
  git("work", "switch", "-q", "-c", "topic"),
  git("work", "branch", "-f", "main", "main~1"),
  ...commit("work", "Add a third", "three.txt", "three\n"),
  write("work/AGENTS.md", "\n  Say what changed.\n"),
  write("work/CLAUDE.md", "Say it to Claude.\n"),
  ...repository("alone"),
  ...commit("alone", "Only one", "one.txt", "one\n"),
  git("alone", "switch", "-q", "-c", "topic"),
  ...commit("alone", "A large one", "large.txt", "0123456789\n".repeat(6_000)),
  write("alone/AGENTS.md", "The same rules.\n"),
  write("alone/CLAUDE.md", "The same rules.\n\n"),
  ...repository("empty"),
  write("empty/AGENTS.md", "x".repeat(20_001)),
];
const prepare = (step: Step) => {
  if ("git" in step) {
    NodeChildProcess.execFileSync("git", placed(step.git), {
      cwd: NodePath.join(root, step.in),
      env: {
        ...process.env,
        GIT_AUTHOR_NAME: "Made Up",
        GIT_AUTHOR_EMAIL: "made-up@example.com",
        GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z",
        GIT_COMMITTER_NAME: "Made Up",
        GIT_COMMITTER_EMAIL: "made-up@example.com",
        GIT_COMMITTER_DATE: "2026-01-01T00:00:00Z",
      },
      stdio: ["ignore", "ignore", "inherit"],
    });
  } else {
    const path = NodePath.join(root, step.write);
    NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
    NodeFS.writeFileSync(path, step.text);
  }
};

const snapshot = (instanceId: string, driver: string, more: Json = {}) => ({
  instanceId,
  driver,
  enabled: true,
  installed: true,
  version: null,
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-11-07T00:00:00.000Z",
  models: [],
  slashCommands: [],
  skills: [],
  ...more,
});
const providers = [
  snapshot("codex", "codex"),
  snapshot("claudeAgent", "claudeAgent"),
  snapshot("claude_work", "claudeAgent"),
  snapshot("pi_off", "pi", { enabled: false }),
];
const chosen = (instanceId: string, model: string) => ({ instanceId, model });
const codex = chosen("codex", "made-up-small");
const claude = chosen("claude_work", "made-up-large");
const base: Json = {
  textGenerationModelSelection: codex,
  textGenerationModelSelectionExplicit: true,
  sourceControlWriterModelSelection: null,
  reviewGuideModelSelection: null,
  textGenerationFallback: "any",
  providerInstances: Object.fromEntries(
    providers.map(({ instanceId, driver, enabled }) => [
      instanceId,
      { driver, enabled, config: {} },
    ]),
  ),
};
const style = (mode: string, more: Json = {}) => ({
  sourceControlWritingStyle: {
    mode,
    customInstructions: "",
    followChangeRequestTemplates: true,
    ...more,
  },
});

const run = (
  id: string,
  selection: Json,
  startedAt: string | null = "2026-01-01T00:00:00.000Z",
) => ({
  id,
  startedAt,
  modelSelection: selection,
});
const said = (id: string, threadId: string, runId: string | null, more: Json) => ({
  item: { id, threadId, runId, providerThreadId: null, status: "completed", ...more },
});
/** Thread `a` was forked from `parent`, whose records are read apart. */
const threads: Json = {
  a: {
    thread: { id: "a", projectId: "shop", modelSelection: codex },
    runs: [
      run("run-1", codex),
      run("run-2", claude),
      run("run-3", codex),
      run("run-4", chosen("queued", "not-started"), null),
      run("run-5", chosen("hidden", "rolled-back")),
    ],
    visibleTurnItems: [
      said("item-0", "parent", "run-0", { type: "user_message", text: "Sell flowers" }),
      said("item-1", "a", "run-1", { type: "user_message", text: "Add a third file" }),
      said("item-2", "a", "run-1", {
        type: "command_execution",
        input: "vp test",
        exitCode: 0,
        output: `${"dots ".repeat(600)}all passed`,
      }),
      said("item-3", "a", "run-2", { type: "assistant_message", text: "It is there." }),
      said("item-4", "a", "run-3", { type: "reasoning", text: "not shown" }),
      said("item-5", "a", "run-4", { type: "user_message", text: "And a fourth" }),
      said("item-6", "lost", null, { type: "user_message", text: "From elsewhere" }),
    ],
  },
  quiet: {
    thread: { id: "quiet", projectId: "site", modelSelection: chosen("gone", "removed") },
    runs: [],
    visibleTurnItems: [],
  },
};
const records: Json = { parent: [run("run-0", chosen("old_pi", "old")), run("run-9", codex)] };

interface Case {
  readonly name: string;
  readonly settings?: Json;
  /** What the model writes, or why it does not. */
  readonly reply: Json;
  /** The template of the host, or that no host can be told. */
  readonly host?: { readonly template?: string; readonly failed?: string };
  readonly ask: string;
  readonly payload: Json;
}
const reply = { subject: "Add a third file.", body: " - three\n", branch: "Add third" };
const commitText = (
  name: string,
  cwd: string,
  more: Partial<Case> = {},
  input: Json = {},
): Case => ({
  name,
  reply,
  ask: "stackedActionCommitText",
  payload: {
    cwd,
    branch: "topic",
    includeBranch: false,
    stagedSummary: "A\tthree.txt",
    stagedPatch: "+three",
    ...input,
  },
  ...more,
});
const written = { title: "Add a third file", body: "## Summary\n\n- three\n" };
const pullRequestText = (
  name: string,
  cwd: string,
  more: Partial<Case> = {},
  input: Json = {},
): Case => ({
  name,
  reply: written,
  ask: "stackedActionPullRequestText",
  payload: { cwd, baseBranch: "main", baseRef: "main", headBranch: "topic", ...input },
  ...more,
});
const guide: Json = {
  cwd: "$/work",
  projectCwd: "$/alone",
  projectId: "shop",
  modelSelection: claude,
  number: 7,
  title: "Add a third file",
  description: "Why not",
  baseBranch: "main",
  baseCommit: "abc",
  settledReview: "",
};
const overridden = {
  projectSettingsOverrides: {
    shop: {
      ...style("conventional_commits"),
      textGenerationModelSelection: claude,
      reviewGuideInstructions: "For the shop",
    },
    site: { ...style("custom", { customInstructions: "For the site" }) },
  },
};
const conventional = (name: string, subject: string) =>
  commitText(name, "$/empty", {
    settings: style("conventional_commits"),
    reply: { subject, body: "" },
  });
const cases: ReadonlyArray<Case> = [
  commitText("a commit after the ways of its repository", "$/work"),
  commitText("a commit by Claude", "$/work", {
    settings: { sourceControlWriterModelSelection: claude },
  }),
  commitText("a commit by Claude with one set of rules", "$/alone", {
    settings: { sourceControlWriterModelSelection: chosen("claudeAgent", "made-up-large") },
  }),
  commitText("a commit where there is nothing to follow", "$/empty", {}, { branch: null }),
  commitText("a commit and its branch", "$/work", {}, { includeBranch: true }),
  commitText("a commit after the person's words", "$/work", {
    settings: style("custom", { customInstructions: "Rhyme" }),
  }),
  commitText("a commit after no words", "$/work", { settings: style("custom") }),
  conventional("a conventional commit", "feat(web)!: Add a file..."),
  conventional("a conventional commit about a name", "fix: GitHub answers"),
  conventional("a conventional commit without a type", "Feat: Add"),
  conventional("a long commit", `fix: Say ${"é".repeat(80)}`),
  conventional("a commit without words", " ... "),
  commitText("a model that fails", "$/work", { reply: { failed: "No more words" } }),
  commitText("a writer that is off", "$/work", {
    settings: {
      sourceControlWriterModelSelection: chosen("pi_off", "any"),
      textGenerationFallback: "none",
    },
  }),
  commitText(
    "the project of a thread",
    "$/empty",
    { settings: overridden },
    { threadId: "a", projectId: "site" },
  ),
  commitText(
    "the project that is given",
    "$/empty",
    { settings: overridden },
    { threadId: "unknown", projectId: "site" },
  ),
  commitText("the project of a folder", "$/work", { settings: overridden }),
  commitText("a folder of no project", "$/empty", { settings: overridden }),
  pullRequestText("a pull request", "$/work"),
  pullRequestText("a pull request with a template", "$/work", {
    host: { template: "## Why" },
    settings: style("custom"),
  }),
  pullRequestText("a pull request that leaves the template out", "$/work", {
    host: { template: "## Why" },
    settings: style("custom", { followChangeRequestTemplates: false }),
  }),
  pullRequestText("a pull request of a thread", "$/work", {}, { threadId: "a" }),
  pullRequestText("a pull request of a quiet thread", "$/work", {}, { threadId: "quiet" }),
  pullRequestText("a pull request of an unknown thread", "$/work", {}, { threadId: "unknown" }),
  pullRequestText("a large pull request without a remote", "$/alone"),
  pullRequestText("a pull request on a ref", "$/work", {}, { baseRef: "refs/heads/main" }),
  pullRequestText(
    "a pull request on a branch of the remote",
    "$/work",
    {},
    {
      baseRef: "origin/main",
    },
  ),
  pullRequestText("a pull request on nothing", "$/work", {}, { baseRef: "missing" }),
  pullRequestText("a pull request without a host", "$/work", { host: { failed: "No host" } }),
  {
    name: "the plan of a guide",
    reply: {},
    ask: "reviewGuidePlan",
    payload: { projectId: "shop" },
    settings: { ...overridden, reviewGuidesEnabled: true },
  },
  {
    name: "the plan of a guide with its own model",
    reply: {},
    ask: "reviewGuidePlan",
    payload: { projectId: "site" },
    settings: { reviewGuideModelSelection: claude, reviewGuideInstructions: "Be kind" },
  },
  { name: "a guide", reply: { overview: "All of it" }, ask: "reviewGuideWrite", payload: guide },
  {
    name: "a guide of a stack",
    reply: { overview: "All of it" },
    ask: "reviewGuideWrite",
    payload: {
      ...guide,
      instructions: "Be kind",
      stack: [
        { number: 6, title: null, headSha: null, state: "merged" },
        { number: 7, title: "Add a third file", headSha: "def", state: "open" },
      ],
    },
  },
  {
    name: "a guide that fails",
    reply: { failed: "No more words" },
    ask: "reviewGuideWrite",
    payload: guide,
  },
  {
    name: "a guide by a model that cannot read",
    reply: {},
    ask: "reviewGuideWrite",
    payload: { ...guide, modelSelection: chosen("gone", "any") },
  },
  ...(["account", "invalidate"] as const).map((read) => ({
    name: `the ${read} of a pull request`,
    reply: {},
    ask: "reviewGuidePullRequest",
    payload: {
      read,
      reference: { projectId: "shop", host: "gitlab.com", repository: "acme/shop", number: 1 },
    },
  })),
];

type Handlers = Readonly<Record<string, (payload: unknown) => Effect.Effect<unknown>>>;
const record = Effect.fn("record")(function* (recorded: Case) {
  const settings = {
    ...DEFAULT_SERVER_SETTINGS,
    ...base,
    ...recorded.settings,
  } as unknown as Settings;
  const asked: Array<unknown> = [];
  const instances = providers.map((provider) => ({
    instanceId: provider.instanceId,
    snapshot: { getSnapshot: Effect.succeed(provider) },
    textGeneration: TextGenerationOperations.fromRunner("MadeUp", (request) =>
      Effect.suspend(() => {
        const { operation, cwd, prompt, modelSelection, investigate } = request;
        asked.push(
          named({
            instanceId: provider.instanceId,
            operation,
            cwd,
            prompt,
            modelSelection,
            investigate: investigate ?? null,
          }),
        );
        return typeof recorded.reply.failed === "string"
          ? Effect.fail(new TextGenerationError({ operation, detail: recorded.reply.failed }))
          : Effect.succeed(recorded.reply as never);
      }),
    ),
  })) as unknown as ReadonlyArray<ProviderInstance>;
  const treeishes: Array<string> = [];
  const host = {
    kind: "github",
    readChangeRequestTemplate: ({ treeish }: { treeish: string }) =>
      Effect.sync(() => {
        treeishes.push(treeish);
        return Option.fromUndefinedOr(recorded.host?.template);
      }),
  } as unknown as SourceControlProvider["Service"];
  const resolved = Effect.suspend(() =>
    recorded.host?.failed === undefined
      ? Effect.succeed(host)
      : Effect.fail(
          new SourceControlProviderError({
            provider: "github" as never,
            operation: "resolve",
            cwd: "$",
            detail: recorded.host.failed,
          }),
        ),
  );
  const threadOf = (id: string) => threads[id] as { readonly thread: Json } | undefined;
  const missing = (threadId: string) =>
    Effect.fail(
      new ProjectionStore.ProjectionStoreThreadNotFoundError({ threadId: threadId as never }),
    );
  const layerServices = Layer.mergeAll(
    Layer.mock(PullRequestService.PullRequestService)({
      invalidate: () => Effect.void,
      withRoutingCredential: (_reference, read) => read as never,
    }),
    Layer.mock(ProviderRegistry.ProviderRegistry)({
      getProviders: Effect.succeed(providers as unknown as ReadonlyArray<ServerProvider>),
    }),
    Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
      listInstances: Effect.succeed(instances),
      getInstance: (id) => Effect.succeed(instances.find((found) => found.instanceId === id)),
    }),
    ProviderInstallationGate.layer,
    Layer.mock(TextGenerators.TextGenerators)({ runner: () => Effect.undefined }),
    Layer.mock(ProjectSetupScriptRunner.ProjectSetupScriptRunner)({}),
    Layer.mock(AgentProfiles.AgentProfileService)({}),
    Layer.mock(ServerSettings.ServerSettingsService)({
      getSettings: Effect.succeed(settings),
      streamChanges: Stream.never,
    }),
    Layer.mock(BackgroundPolicy.BackgroundPolicy)({}),
    Layer.mock(TaskFolders.TaskFolders)({}),
    ManagedPolicy.layerTest(),
    Layer.succeed(SourceControlProviderRegistry.SourceControlProviderRegistry, {
      resolveLink: () => undefined,
      get: Effect.fn("get")(function* () {
        return yield* Effect.succeed(host);
      }),
      resolveHandle: Effect.fn("resolveHandle")(function* () {
        return { provider: yield* resolved, context: null };
      }),
      resolve: Effect.fn("resolve")(function* () {
        return yield* resolved;
      }),
      discover: Effect.succeed([]),
      forgetUnknownRemotes: Effect.void,
    }),
    Layer.mock(ProjectionStore.ProjectionStoreV2)({
      getThreadShell: (id) => Effect.succeed((threadOf(id)?.thread ?? null) as never),
      getThreadProjection: (id) => {
        const found = threadOf(id);
        return found === undefined ? missing(id) : Effect.succeed(found as never);
      },
      getThreadRecords: (id) =>
        records[id] === undefined ? missing(id) : Effect.succeed({ runs: records[id] } as never),
    }),
    Layer.mock(ProjectStore.ProjectStoreV2)({
      findActiveByWorkspaceRoot: (cwd) =>
        Effect.succeed(
          cwd === `${root}/work` ? Option.some({ projectId: "shop" } as never) : Option.none(),
        ),
    }),
    Layer.mock(OrtresdInternal.OrtresdInternal)({}),
    Layer.mock(PullRequestReviewGuideService.PullRequestReviewGuideService)({}),
    Layer.succeed(ServerConfig.ServerConfig, {
      worktreesDir: `${root}/base/worktrees`,
      baseDir: `${root}/base`,
      cwd: root,
    } as ServerConfig.ServerConfig["Service"]),
  );
  const layer = Layer.mergeAll(GitManager.layer, OrtresdReviewGuides.layerProxy).pipe(
    Layer.provideMerge(Layer.effect(TextGeneration.TextGeneration, TextGeneration.make)),
    Layer.provideMerge(VcsDriverRegistry.layer),
    Layer.provideMerge(GitVcsDriver.layer),
    Layer.provideMerge(VcsProcess.layer),
    Layer.provideMerge(layerServices),
    Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
  );
  const answer = yield* Effect.gen(function* () {
    const handlers = {
      ...(yield* OrtresdStackedActions.makeHandlers),
      ...(yield* OrtresdReviewGuides.makeHandlers),
    } as unknown as Handlers;
    return yield* handlers[recorded.ask]!(placed(recorded.payload));
  }).pipe(Effect.scoped, Effect.provide(Layer.fresh(layer)), Effect.exit);
  return {
    ...recorded,
    settings: recorded.settings ?? {},
    answer: Exit.isSuccess(answer)
      ? settled(named(answer.value))
      : { died: Cause.pretty(answer.cause) },
    asked,
    treeishes,
  };
});

/** Three reads of a range run at once, and any of them can be the first to fail. */
const settled = (answer: unknown): unknown => {
  const { error } = (answer ?? {}) as { readonly error?: Record<string, unknown> };
  if (!String(error?.operation).startsWith("GitVcsDriver.readRangeContext.")) return answer;
  return { error: { _tag: error?._tag, cwd: error?.cwd, exitCode: error?.exitCode } };
};

for (const step of setup) prepare(step);
const recorded = await Effect.runPromise(
  // One at a time: the review guides share what they answer with.
  Effect.forEach(cases, record).pipe(Effect.provide(Logger.layer([]))),
);
const golden = {
  setup,
  settings: { ...DEFAULT_SERVER_SETTINGS, ...base },
  providers,
  threads,
  records,
  cases: recorded,
};
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(`Recorded ${recorded.length} cases.`);
