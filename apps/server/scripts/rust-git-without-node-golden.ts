// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalConsoleInEffect:off effectFnOpportunity:off - Records what the real Git services answer ortresd in temporary repositories, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import type { SourceControlProvider } from "@ortres/source-control-core/server/SourceControlProvider";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  type ChangeRequest,
  DEFAULT_SERVER_SETTINGS,
  type OrchestrationV2ShellSnapshot,
  SourceControlProviderError,
  type SourceControlProviderKind,
} from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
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
import * as GitWorkflowService from "../src/git/GitWorkflowService.ts";
import { assertCheckoutIdle } from "../src/git/sharedCheckoutGuard.ts";
import * as Keybindings from "../src/keybindings.ts";
import * as ThreadManagementService from "../src/orchestration-v2/ThreadManagementService.ts";
import * as OrtresdBackgroundReads from "../src/ortresd/OrtresdBackgroundReads.ts";
import * as OrtresdCheckoutGuard from "../src/ortresd/OrtresdCheckoutGuard.ts";
import * as OrtresdNodeRequests from "../src/ortresd/OrtresdNodeRequests.ts";
import * as OrtresdWorktreePlans from "../src/ortresd/OrtresdWorktreePlans.ts";
import * as ProjectStore from "../src/orchestration-v2/ProjectStore.ts";
import * as ProjectionStore from "../src/orchestration-v2/ProjectionStore.ts";
import * as SqlitePersistence from "../src/persistence/Sqlite.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as ProjectService from "../src/project/ProjectService.ts";
import * as ProjectSetupScriptRunner from "../src/project/ProjectSetupScriptRunner.ts";
import * as ProviderRegistry from "../src/provider/ProviderRegistry.ts";
import * as PullRequestService from "../src/pullRequest/PullRequestService.ts";
import * as ServerSettings from "../src/serverSettings.ts";
import * as SourceControlProviderRegistry from "../src/sourceControl/SourceControlProviderRegistry.ts";
import * as TextGeneration from "../src/textGeneration/TextGeneration.ts";
import * as GitVcsDriver from "../src/vcs/GitVcsDriver.ts";
import { VcsAutomaticFetchInterval } from "../src/vcs/VcsAutomaticFetchInterval.ts";
import * as VcsDriverRegistry from "../src/vcs/VcsDriverRegistry.ts";
import * as VcsProcess from "../src/vcs/VcsProcess.ts";
import { VcsAutoPullPolicy } from "../src/vcs/VcsStatusBroadcaster.ts";
import * as TaskFolders from "../src/workspace/TaskFolders.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-git-without-node-golden.ts <output.json>");
const output = NodePath.resolve(target);

const slashed = (path: string) => path.replaceAll("\\", "/");
const home = slashed(requireGoldenPath(NodePath.join(goldenHome, "made")));
NodeFS.mkdirSync(home);

type Json = Record<string, unknown>;
/** `headOf` names the branch of `work` whose commit is the head of the pull request. */
interface PullRequest extends Json {
  readonly number: number;
  readonly headOf?: string;
}
/** `$` stands for the folder that everything is made in. */
type Step =
  | { readonly git: ReadonlyArray<string>; readonly in: string }
  | { readonly write: string; readonly text: string }
  /** What the host lists by head selector; `null` makes it fail. */
  | { readonly host: Readonly<Record<string, ReadonlyArray<PullRequest>>> | null }
  | { readonly ask: string; readonly payload: Json }
  /** The same without waiting for the answer. Each step then says which still wait. */
  | { readonly start: string; readonly ask: string; readonly payload: Json }
  | { readonly look: ReadonlyArray<string>; readonly in: string }
  | { readonly exists: string };
interface Case {
  readonly name: string;
  readonly steps: ReadonlyArray<Step>;
}

const git = (folder: string, line: string): Step => ({ git: line.split(" "), in: folder });
const ask = (tag: string, payload: Json): Step => ({ ask: tag, payload });
const start = (name: string, tag: string, payload: Json): Step => ({
  start: name,
  ask: tag,
  payload,
});
const commit = (folder: string, name: string): ReadonlyArray<Step> => [
  { write: `${folder}/${name}.txt`, text: `${name}\n` },
  git(folder, "add ."),
  git(folder, `commit -q -m ${name}`),
];
/** A remote whose address is one of a real host and whose folder is here. */
const remote = (folder: string, name: string, repository: string, bare: string) => [
  git(folder, `config url.$/${bare}.insteadOf https://github.com/${repository}.git`),
  git(folder, `remote add ${name} https://github.com/${repository}.git`),
];
const repository = (folder: string): ReadonlyArray<Step> => [
  git(".", `init -q -b main --template= ${folder}`),
  git(folder, "config core.autocrlf false"),
];

const setup: ReadonlyArray<Step> = [
  git(".", "init -q --bare -b main --template= origin.git"),
  git(".", "init -q --bare -b main --template= fork.git"),
  ...repository("work"),
  ...commit("work", "first"),
  ...remote("work", "origin", "acme/shop", "origin.git"),
  git("work", "push -q -u origin main"),
  git("work", "remote set-head origin main"),
  ...repository("empty"),
  { write: "plain/readme.txt", text: "no repository\n" },
];

const pr = (number: number, headRefName: string, more: Json = {}): PullRequest => ({
  number,
  title: `Pull request ${number}`,
  url: `https://github.com/acme/shop/pull/${number}`,
  baseRefName: "main",
  headRefName,
  state: "open",
  updatedAt: `2026-01-${String(number).padStart(2, "0")}T00:00:00.000Z`,
  ...more,
});
const status = (branch: string | null, more: Json = {}, options: Json = {}) =>
  ask("pullRequestStatus", {
    cwd: "$/work",
    details: {
      isRepo: true,
      hasPrimaryRemote: true,
      isDefaultBranch: branch === "main",
      branch,
      upstreamRef: branch === null ? null : `origin/${branch}`,
      defaultBranch: "main",
      hasWorkingTreeChanges: false,
      workingTree: { files: [], insertions: 0, deletions: 0 },
      hasUpstream: true,
      aheadCount: 2,
      behindCount: 1,
      aheadOfDefaultCount: 3,
      ...more,
    },
    ...options,
  });
const forgets = ask("invalidateStatus", { cwd: "$/work" });
const branchPr = (branch: string, cwd = "$/work") =>
  ask("storageCleanupPullRequest", { cwd, branch });
const threadPr = (branch: string, more: Json = {}, cwd = "$/work") =>
  ask("orchestrationBranchPullRequest", {
    cwd,
    branch,
    refresh: false,
    freshGitState: false,
    confirmTerminal: false,
    ...more,
  });
const pushed = (branch: string) => [
  git("work", `switch -q -c ${branch} main`),
  ...commit("work", branch.replaceAll("/", "-")),
  git("work", `push -q -u origin ${branch}`),
];
const merged = { state: "merged" };
const foreign = { isCrossRepository: true, headRepositoryNameWithOwner: "someone/shop" };

const statusCases: ReadonlyArray<Case> = [
  {
    name: "the fetch before a status",
    steps: [
      ask("fetchForStatus", { cwd: "$/gone" }),
      ask("fetchForStatus", { cwd: "$/plain" }),
      ask("fetchForStatus", { cwd: "$/empty" }),
      ask("fetchForStatus", { cwd: "$/work" }),
      git("work", "switch -q -c alone main --no-track"),
      ask("fetchForStatus", { cwd: "$/work" }),
      git("work", "branch -q --set-upstream-to main"),
      ask("fetchForStatus", { cwd: "$/work" }),
      git("work", "switch -q --detach"),
      ask("fetchForStatus", { cwd: "$/work" }),
    ],
  },
  {
    name: "a fetch finds what others pushed, once in a while",
    steps: [
      git(".", "clone -q origin.git other"),
      ...commit("other", "theirs"),
      git("other", "push -q origin main"),
      ask("fetchForStatus", { cwd: "$/work" }),
      { look: ["log", "-1", "--format=%s", "origin/main"], in: "work" },
      ...commit("other", "again"),
      git("other", "push -q origin main"),
      ask("fetchForStatus", { cwd: "$/work" }),
      { look: ["log", "-1", "--format=%s", "origin/main"], in: "work" },
    ],
  },
  {
    name: "the policy of a status",
    steps: [
      ask("statusPolicy", { demandCwds: [] }),
      ask("statusPolicy", { demandCwds: ["$/idle"] }),
      ask("statusPolicy", { demandCwds: ["$/idle", "$/active"] }),
    ],
  },
  {
    name: "an automatic pull",
    steps: [
      git(".", "clone -q origin.git other"),
      ...commit("other", "theirs"),
      git("other", "push -q origin main"),
      ask("autoPull", { cwd: "$/work", branch: "main", policyCwds: ["$/plain"] }),
      ask("autoPull", { cwd: "$/work", branch: "other", policyCwds: ["$/work"] }),
      { write: "work/new.txt", text: "new\n" },
      ask("autoPull", { cwd: "$/work", branch: "main", policyCwds: ["$/work"] }),
      git("work", "clean -q -f"),
      ask("autoPull", { cwd: "$/work", branch: "main", policyCwds: ["$/plain", "$/work"] }),
      { look: ["log", "-1", "--format=%s"], in: "work" },
      ...commit("work", "ours"),
      ...commit("other", "more"),
      git("other", "push -q origin main"),
      ask("autoPull", { cwd: "$/work", branch: "main", policyCwds: ["$/work"] }),
      { look: ["log", "-1", "--format=%s"], in: "work" },
      git("work", "switch -q -c side"),
      ask("autoPull", { cwd: "$/work", branch: "side", policyCwds: ["$/work"] }),
      git("work", "switch -q --detach"),
      ask("autoPull", { cwd: "$/work", branch: null, policyCwds: ["$/work"] }),
      ask("autoPull", { cwd: "$/plain", branch: null, policyCwds: ["$/work"] }),
    ],
  },
];

const pullRequestCases: ReadonlyArray<Case> = [
  {
    name: "no lookup",
    steps: [
      status("topic", { isRepo: false }),
      status(null),
      status("topic", { hasPrimaryRemote: false }),
    ],
  },
  {
    name: "an open one, kept until it is forgotten",
    steps: [
      ...pushed("topic"),
      { host: { topic: [pr(1, "topic", merged), pr(2, "topic", { isDraft: true }), pr(3, "x")] } },
      status("topic"),
      { host: { topic: [pr(4, "topic")] } },
      status("topic"),
      forgets,
      status("topic"),
    ],
  },
  {
    name: "a missing one, looked for again when asked to",
    steps: [
      ...pushed("topic"),
      { host: {} },
      status("topic"),
      { host: { topic: [pr(1, "topic", { updatedAt: undefined })] } },
      status("topic"),
      status("topic", {}, { refreshMissingPullRequest: true }),
    ],
  },
  {
    name: "a merged one settles the counts only when it holds this commit",
    steps: [
      ...pushed("topic"),
      { host: { topic: [pr(1, "topic", { ...merged, headOf: "topic" })] } },
      status("topic"),
      status("topic", { hasUpstream: false, upstreamRef: null }),
      status("topic", { defaultBranch: null, upstreamRef: null }),
      ...commit("work", "later"),
      status("topic"),
      forgets,
      { host: { topic: [pr(1, "topic", { ...merged, headOf: "topic", baseRefName: "next" })] } },
      status("topic"),
    ],
  },
  {
    name: "the default branch shows only an open one",
    steps: [
      {
        host: { main: [pr(1, "main", merged)], "acme:main": [pr(2, "main", { state: "closed" })] },
      },
      status("main"),
      forgets,
      { host: { main: [pr(3, "main")] } },
      status("main"),
      status("main", { defaultBranch: null }),
    ],
  },
  {
    name: "a branch that is nowhere else",
    steps: [
      git("work", "switch -q -c local main --no-track"),
      ...commit("work", "local"),
      { host: { local: [pr(1, "local")] } },
      status("local", { upstreamRef: null, hasUpstream: false }),
    ],
  },
  {
    name: "a branch whose upstream is its base",
    steps: [
      git("work", "switch -q -c topic origin/main"),
      ...commit("work", "topic"),
      { host: { main: [pr(1, "main")], topic: [pr(2, "topic")] } },
      status("topic", { upstreamRef: "origin/main" }),
      git("work", "push -q origin topic"),
      forgets,
      status("topic", { upstreamRef: "origin/main" }),
    ],
  },
  {
    name: "a branch pushed to a fork",
    steps: [
      ...remote("work", "fork", "me/shop", "fork.git"),
      git("work", "switch -q -c topic main --no-track"),
      ...commit("work", "topic"),
      git("work", "push -q fork topic"),
      {
        host: {
          "me:topic": [
            pr(1, "topic", foreign),
            pr(2, "topic", {
              isCrossRepository: true,
              headRepositoryNameWithOwner: "me/shop",
              headRepositoryOwnerLogin: "me",
            }),
          ],
        },
      },
      status("topic", { upstreamRef: null, hasUpstream: false }),
      status("topic", { upstreamRef: "fork/topic" }),
    ],
  },
  {
    name: "a page full of forks",
    steps: [
      ...pushed("topic"),
      {
        host: {
          topic: Array.from({ length: 20 }, (_, index) => pr(index + 1, "topic", foreign)),
          "acme:topic": [pr(21, "topic")],
        },
      },
      status("topic"),
    ],
  },
  {
    name: "a host that fails",
    steps: [
      ...pushed("topic"),
      { host: null },
      status("topic"),
      { host: { topic: [pr(1, "topic")] } },
      status("topic"),
      forgets,
      status("topic"),
      forgets,
      { host: null },
      status("topic"),
      status("topic", { upstreamRef: null }),
      git("work", "remote set-url origin https://github.com/acme/other.git"),
      status("topic"),
    ],
  },
];

const cleanupCases: ReadonlyArray<Case> = [
  {
    name: "a branch to clean up",
    steps: [
      branchPr("main", "$/empty"),
      ...pushed("topic"),
      { host: {} },
      branchPr("topic"),
      { host: { topic: [pr(1, "topic", { ...merged, headOf: "topic" })] } },
      branchPr("topic"),
      branchPr("unknown"),
      { host: { main: [pr(2, "main", merged)] } },
      branchPr("main"),
      { host: { main: [pr(3, "main")] } },
      branchPr("main"),
      { host: null },
      branchPr("topic"),
    ],
  },
  {
    name: "a branch only remotes have",
    steps: [
      ...pushed("topic"),
      git("work", "switch -q main"),
      git("work", "branch -q -D topic"),
      { host: { topic: [pr(1, "topic", { state: "closed" })] } },
      branchPr("topic"),
      ...remote("work", "fork", "me/shop", "fork.git"),
      git("work", "push -q fork refs/remotes/origin/topic:refs/heads/topic"),
      branchPr("topic"),
    ],
  },
  {
    name: "a branch with the upstream of another",
    steps: [
      ...pushed("topic"),
      git("work", "config branch.topic.merge refs/heads/gone"),
      branchPr("topic"),
      git("work", "config branch.topic.remote ."),
      git("work", "config branch.topic.merge refs/heads/main"),
      branchPr("topic"),
    ],
  },
  {
    name: "one merged inside a fork",
    steps: [
      ...remote("work", "fork", "me/shop", "fork.git"),
      git("work", "switch -q -c topic main --no-track"),
      ...commit("work", "topic"),
      git("work", "push -q -u fork topic"),
      {
        host: { "me/shop topic": [pr(1, "topic"), pr(2, "topic", merged), pr(3, "topic", merged)] },
      },
      branchPr("topic"),
    ],
  },
];

const threadCases: ReadonlyArray<Case> = [
  {
    name: "the pull request of a thread's branch",
    steps: [
      threadPr("main", {}, "$/plain"),
      threadPr("main", {}, "$/empty"),
      ...pushed("topic"),
      { host: {} },
      threadPr("topic"),
      { host: { topic: [pr(1, "topic", { isDraft: true, headOf: "topic" })] } },
      threadPr("topic"),
      threadPr("topic", { refresh: true, freshGitState: true }),
      { host: { topic: [pr(1, "topic", { ...merged, headOf: "topic" })] } },
      threadPr("topic"),
      threadPr("topic", { refresh: true, freshGitState: true, confirmTerminal: true }),
      { host: null },
      threadPr("topic"),
      threadPr("topic", { refresh: true }),
    ],
  },
];

const tag = "Signature: 8a477f597d28d172789f06886806bc55\n";
const checkoutCases: ReadonlyArray<Case> = [
  {
    name: "build caches",
    steps: [
      { write: "work/target/CACHEDIR.TAG", text: tag },
      { write: "work/target/deep/file", text: "x" },
      { write: "work/app/cache/CACHEDIR.TAG", text: `${tag}# more\n` },
      { write: "work/app/deep/cache/CACHEDIR.TAG", text: tag },
      { write: "work/node_modules/CACHEDIR.TAG", text: tag },
      { write: "work/other/CACHEDIR.TAG", text: "Signature: 0\n" },
      ask("vcsClearCaches", { cwd: "$/work/app" }),
      ask("vcsClearCaches", { cwd: "$/plain" }),
      { exists: "work/target" },
      { exists: "work/app/cache" },
      { exists: "work/app/deep/cache" },
      { exists: "work/node_modules" },
      { exists: "work/other" },
    ],
  },
  {
    name: "plans",
    steps: [
      ask("taskFolderContext", {}),
      ask("vcsCreateWorktreePlan", {
        cwd: "$/work",
        refName: "main",
        newRefName: "topic",
        path: null,
      }),
      ask("vcsCreateWorktreePlan", { cwd: "$/work" }),
      ask("vcsRemoveWorktreePlan", { path: "$/work" }),
      ask("vcsShareBranchBase", { cwd: "$/work", branch: "main" }),
      ask("vcsShareBranchBase", { cwd: "$/plain", branch: "main" }),
    ],
  },
];

const lease = (leaseId: string, lock: string, cwd = "$/work", more: Json = {}) =>
  start(leaseId, "vcsWriteLease", { leaseId, cwd, lock, ...more });
const release = (leaseId: string) => ask("vcsWriteRelease", { leaseId });
const renew = (leaseId: string) => ask("vcsWriteLeaseRenew", { leaseId });
const worktree = git("work", "worktree add -q -b beside $/beside main");
const leaseCases: ReadonlyArray<Case> = [
  {
    name: "two writers of one repository, in two worktrees",
    steps: [
      worktree,
      lease("a", "config"),
      lease("b", "config", "$/beside"),
      lease("c", "config"),
      lease("d", "config", "$/empty"),
      release("a"),
      release("b"),
      release("c"),
      release("d"),
    ],
  },
  {
    name: "two checkouts of one repository",
    steps: [
      worktree,
      { write: "work/deep/file", text: "x" },
      lease("a", "checkout"),
      lease("b", "checkout", "$/work/deep"),
      lease("c", "checkout", "$/beside"),
      lease("d", "config"),
      release("a"),
      release("b"),
      release("c"),
      release("d"),
    ],
  },
  {
    name: "locks that no other waits for",
    steps: [
      lease("a", "repository"),
      lease("b", "repository"),
      lease("c", "none", "$/work"),
      lease("d", "config"),
      release("a"),
      release("b"),
      release("c"),
      release("d"),
    ],
  },
  {
    name: "folders and files",
    steps: [
      lease("a", "workspace", "$/plain"),
      lease("b", "workspace", "$/plain/../plain"),
      lease("c", "workspace", "$/work"),
      lease("d", "library", "$/plain"),
      lease("e", "library", "$/work"),
      release("d"),
      release("a"),
      release("b"),
      release("c"),
      release("e"),
    ],
  },
  {
    name: "one that stops waiting",
    steps: [
      lease("a", "config"),
      lease("b", "config"),
      lease("c", "config"),
      release("b"),
      release("a"),
      renew("c"),
      release("c"),
      renew("c"),
    ],
  },
  {
    name: "one given back before it is asked for, and one asked for twice",
    steps: [
      release("a"),
      lease("a", "config"),
      renew("a"),
      lease("b", "config"),
      start("again", "vcsWriteLease", { leaseId: "b", cwd: "$/work", lock: "config" }),
      release("b"),
      lease("b", "config"),
      release("b"),
    ],
  },
  {
    name: "no repository",
    steps: [
      lease("a", "config", "$/plain"),
      lease("b", "repository", "$/plain"),
      lease("c", "checkout", "$/plain"),
      lease("d", "pull", "$/plain", { remote: "origin" }),
      lease("e", "later", "$/work"),
      renew("a"),
    ],
  },
  {
    name: "a pull with no fetch to take over",
    steps: [
      lease("a", "pull", "$/work", { remote: "origin" }),
      lease("b", "pull", "$/work", { remote: "origin" }),
      release("a"),
      ask("vcsWriteRelease", { leaseId: "b", ok: true, fetchedUpstreamOnly: false }),
    ],
  },
];

interface Checkout {
  readonly name: string;
  readonly cwd: string;
  readonly projects: ReadonlyArray<{ readonly id: string; readonly workspaceRoot: string }>;
  readonly threads: ReadonlyArray<Json>;
  readonly archivedThreads?: ReadonlyArray<Json>;
}
const thread = (id: string, projectId: string, worktreePath: string | null, run: unknown) => ({
  id,
  title: `Thread ${id}`,
  projectId,
  worktreePath,
  activityRunStatus: run,
});
const shop = { id: "shop", workspaceRoot: "$/work" };
const inShop = (id: string, run: unknown = "running") => thread(id, "shop", null, run);
const checkouts: ReadonlyArray<Checkout> = [
  { name: "nobody", cwd: "$/work", projects: [shop], threads: [inShop("1", null)] },
  { name: "one", cwd: "$/work", projects: [shop], threads: [inShop("1")] },
  { name: "two", cwd: "$/work/deep", projects: [shop], threads: [inShop("1"), inShop("2")] },
  {
    name: "four, one of them archived",
    cwd: "$/work",
    projects: [shop],
    threads: [inShop("1"), inShop("2"), inShop("3")],
    archivedThreads: [inShop("4")],
  },
  {
    name: "in worktrees",
    cwd: "$/beside",
    projects: [shop],
    threads: [
      inShop("1"),
      thread("2", "shop", "$/beside", "running"),
      thread("3", "shop", "$/elsewhere", "running"),
    ],
  },
  {
    name: "projects inside",
    cwd: "$/work",
    projects: [
      { id: "package", workspaceRoot: "$/work/deep" },
      { id: "nested", workspaceRoot: "$/work/nested" },
      { id: "besides", workspaceRoot: "$/workshop" },
    ],
    threads: [
      thread("1", "package", null, "running"),
      thread("2", "nested", null, "running"),
      thread("3", "besides", null, "running"),
    ],
  },
  { name: "no repository", cwd: "$/plain", projects: [], threads: [] },
];
const checkoutSetup: ReadonlyArray<Step> = [
  worktree,
  { write: "work/deep/file", text: "x" },
  ...repository("work/nested"),
];

const settings = {
  worktreesDirectory: "$/trees",
  fastWorktreeCheckout: true,
  newWorktreesStartFromOrigin: true,
  worktreeSubmodules: "none",
  projectSettingsOverrides: { shop: { worktreeSubmodules: "none", defaultAutoPull: true } },
} as const;

/** Each case has a folder of its own, so that several are recorded at once. */
const recorderIn = (root: string) => {
  /** `$` for the folder, in what is asked, and the other way round in what is answered. */
  const placed = <A>(value: A): A => JSON.parse(JSON.stringify(value).replaceAll("$", root)) as A;
  const named = (value: unknown): unknown =>
    value === undefined
      ? null
      : JSON.parse(JSON.stringify(value).replaceAll("\\\\", "/").replaceAll(root, "$"));

  const date = "2026-01-01T00:00:00Z";
  const gitEnvironment = {
    ...process.env,
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_AUTHOR_NAME: "Made Up",
    GIT_AUTHOR_EMAIL: "made-up@example.com",
    GIT_AUTHOR_DATE: date,
    GIT_COMMITTER_NAME: "Made Up",
    GIT_COMMITTER_EMAIL: "made-up@example.com",
    GIT_COMMITTER_DATE: date,
  };
  const runGit = (folder: string, args: ReadonlyArray<string>) =>
    NodeChildProcess.execFileSync("git", [...args], {
      cwd: NodePath.join(root, folder),
      env: gitEnvironment,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "inherit"],
    }).trim();

  const prepare = (step: Step) => {
    if ("git" in step) runGit(step.in, placed(step.git));
    else if ("write" in step) {
      const path = NodePath.join(root, step.write);
      NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
      NodeFS.writeFileSync(path, step.text);
    }
  };

  const kind = "github" as SourceControlProviderKind;
  interface Host {
    lists: Readonly<Record<string, ReadonlyArray<PullRequest>>> | null;
    listed: Array<Json>;
  }
  const changeRequest = ({ headOf, updatedAt, ...rest }: PullRequest) =>
    ({
      provider: kind,
      closedAt: null,
      mergedAt: null,
      ...rest,
      ...(headOf === undefined ? {} : { headSha: runGit("work", ["rev-parse", headOf]) }),
      updatedAt:
        updatedAt === undefined
          ? Option.none()
          : Option.some(DateTime.makeUnsafe(updatedAt as string)),
    }) as unknown as ChangeRequest;
  const unused = () => Effect.die("not asked for here");
  const providerOf = (host: Host): SourceControlProvider["Service"] => ({
    kind,
    // Only that it exists decides whether a fork is searched too.
    createsChangeRequestsIn: () => Effect.succeed(true),
    listChangeRequests: ({ cwd, headSelector, state, limit, repository: searched }) =>
      Effect.suspend(() => {
        const listed = { headSelector, state, limit: limit ?? null, repository: searched ?? null };
        host.listed.push(listed);
        if (host.lists === null) {
          return Effect.fail(
            new SourceControlProviderError({
              provider: kind,
              operation: "listChangeRequests",
              cwd,
              detail: "The host is away.",
            }),
          );
        }
        const key = searched === undefined ? headSelector : `${searched} ${headSelector}`;
        return Effect.succeed((host.lists[key] ?? []).map(changeRequest));
      }),
    getChangeRequest: unused,
    createChangeRequest: unused,
    getRepositoryCloneUrls: unused,
    createRepository: unused,
    getDefaultBranch: unused,
    checkoutChangeRequest: unused,
  });

  const layerFor = (host: Host) => {
    const provider = providerOf(host);
    const resolved = Effect.succeed(provider);
    const handle = Effect.succeed({ provider, context: null });
    const layerBase = Layer.mergeAll(NodeServices.layer, NodeCrypto.layer);
    const layerConfig = Layer.succeed(ServerConfig.ServerConfig, {
      worktreesDir: `${root}/base/worktrees`,
      baseDir: `${root}/base`,
      cwd: root,
    } as ServerConfig.ServerConfig["Service"]);
    const layerServices = Layer.mergeAll(
      Layer.mock(TextGeneration.TextGeneration)({}),
      Layer.mock(PullRequestService.PullRequestService)({}),
      Layer.mock(ProviderRegistry.ProviderRegistry)({}),
      Layer.mock(ProjectSetupScriptRunner.ProjectSetupScriptRunner)({}),
      Layer.mock(AgentProfiles.AgentProfileService)({}),
      Layer.mock(Keybindings.Keybindings)({}),
      Layer.mock(ServerSettings.ServerSettingsService)({
        getSettings: Effect.succeed({
          ...DEFAULT_SERVER_SETTINGS,
          ...placed(settings),
        } as unknown as typeof DEFAULT_SERVER_SETTINGS),
      }),
      Layer.mock(BackgroundPolicy.BackgroundPolicy)({
        shouldRunScopeWork: (scope) =>
          Effect.succeed(scope.type === "vcs-status" && scope.cwd === `${root}/active`),
      }),
      Layer.succeed(VcsAutoPullPolicy, {
        isEnabled: Effect.fn("isEnabled")((cwd: string) => Effect.succeed(cwd === `${root}/work`)),
      }),
      Layer.succeed(VcsAutomaticFetchInterval, Effect.succeed(Duration.seconds(30))),
      Layer.mock(TaskFolders.TaskFolders)({
        createsForProjectFolder: () => Effect.succeed(false),
        isTaskFolderPath: () => Effect.succeed(false),
      }),
      ManagedPolicy.layerTest(),
      Layer.succeed(SourceControlProviderRegistry.SourceControlProviderRegistry, {
        resolveLink: () => undefined,
        get: () => resolved,
        resolveHandle: () => handle,
        resolve: () => resolved,
        discover: Effect.succeed([]),
        forgetUnknownRemotes: Effect.void,
      }),
      Layer.merge(ProjectionStore.layer, ProjectStore.layer).pipe(
        Layer.provideMerge(SqlitePersistence.layerMemory),
      ),
    );
    return GitWorkflowService.layer.pipe(
      Layer.provideMerge(GitManager.layer),
      Layer.provideMerge(layerServices),
      Layer.provideMerge(OrtresdCheckoutGuard.layer),
      Layer.provideMerge(VcsDriverRegistry.layer),
      Layer.provideMerge(GitVcsDriver.layer),
      Layer.provideMerge(VcsProcess.layer),
      Layer.provideMerge(layerConfig),
      Layer.provideMerge(layerBase),
      Layer.provideMerge(Layer.succeed(HostProcess.HomeDirectory, `${root}/home`)),
    );
  };

  type Handlers = Readonly<Record<string, (payload: unknown) => Effect.Effect<unknown>>>;
  const answerOf = (exit: Exit.Exit<unknown, unknown>) => {
    if (Exit.isSuccess(exit)) return { answer: named(exit.value) };
    const error = Cause.squash(exit.cause);
    return { died: named(error instanceof Error ? error.message : String(error)) };
  };
  /** Long enough for Git to answer, and much shorter than any limit of a lease. */
  const QUIET = "1500 millis";

  const inFolder = <A, E, R>(steps: ReadonlyArray<Step>, effect: Effect.Effect<A, E, R>) =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        NodeFS.mkdirSync(root, { recursive: true });
        for (const step of [...setup, ...steps]) prepare(step);
      }),
      () => effect,
      () =>
        Effect.sync(() =>
          NodeFS.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }),
        ),
    );

  const record = Effect.fn("record")(function* ({ name, steps }: Case) {
    console.error(name);
    const host: Host = { lists: {}, listed: [] };
    const run = Effect.gen(function* () {
      const groups = yield* Effect.all([
        OrtresdNodeRequests.makeHandlers,
        OrtresdBackgroundReads.makeHandlers,
        OrtresdWorktreePlans.makeHandlers,
        OrtresdCheckoutGuard.makeHandlers,
      ]);
      const manager = yield* GitManager.GitManager;
      let announced: Array<unknown> = [];
      yield* (yield* manager.subscribePullRequestStateChanges).pipe(
        Stream.runForEach((change) => Effect.sync(() => announced.push(change))),
        Effect.forkScoped,
      );
      const handlers = Object.assign({}, ...groups, {
        // As `StorageCleanup` registers it, with `null` for a commit that is not known.
        storageCleanupPullRequest: (payload: unknown) =>
          manager
            .branchPullRequest(payload as { cwd: string; branch: string }, {
              refresh: true,
              includeHeadRepository: true,
            })
            .pipe(
              Effect.map((found) =>
                found === null
                  ? null
                  : {
                      state: found.state,
                      headRef: found.headRef,
                      baseRef: found.baseRef,
                      headSha: found.headSha ?? null,
                    },
              ),
              Effect.orDie,
            ),
      }) as Handlers;
      const waiting = new Set<string>();
      const settled: Json = {};
      const results: Array<unknown> = [];
      for (const step of steps) {
        if ("host" in step) host.lists = step.host;
        else if ("look" in step) results.push(named(runGit(step.in, step.look)));
        else if ("exists" in step)
          results.push(NodeFS.existsSync(NodePath.join(root, step.exists)));
        else if ("start" in step) {
          waiting.add(step.start);
          yield* Effect.forkScoped(
            Effect.exit(handlers[step.ask]!(placed(step.payload))).pipe(
              Effect.map((exit) => {
                waiting.delete(step.start);
                settled[step.start] = "died" in answerOf(exit) ? "died" : "held";
              }),
            ),
          );
          yield* Effect.sleep(QUIET);
          results.push({ waiting: [...waiting], settled: { ...settled } });
        } else if ("ask" in step) {
          const answer = answerOf(yield* Effect.exit(handlers[step.ask]!(placed(step.payload))));
          const isLease = step.ask.startsWith("vcsWrite");
          yield* Effect.sleep(isLease ? QUIET : "20 millis");
          results.push({
            ...answer,
            ...(isLease ? { waiting: [...waiting], settled: { ...settled } } : {}),
            ...(host.listed.length === 0 ? {} : { listed: host.listed }),
            ...(announced.length === 0 ? {} : { announced }),
          });
          announced = [];
          host.listed = [];
        } else {
          prepare(step);
          // Node keeps some refs for a moment.
          if ("git" in step)
            yield* (yield* GitVcsDriver.GitVcsDriver).invalidateRefs(`${root}/work`);
        }
      }
      return results;
    });
    const results = yield* inFolder(
      [],
      Effect.scoped(run.pipe(Effect.provide(Layer.fresh(layerFor(host))))),
    );
    return { name, steps, results };
  });

  const checkIdle = Effect.fn("checkIdle")(function* (checkout: Checkout) {
    const { cwd, projects, threads, archivedThreads = [] } = placed(checkout);
    const layerThreads = Layer.mergeAll(
      Layer.mock(ProjectService.ProjectService)({
        snapshot: Effect.succeed({ projects } as never),
      }),
      Layer.mock(ThreadManagementService.ThreadManagementService)({
        getShellSnapshot: () =>
          Effect.succeed({ threads, archivedThreads } as unknown as OrchestrationV2ShellSnapshot),
      }),
    );
    const exit = yield* Effect.exit(
      assertCheckoutIdle("made-up", cwd).pipe(Effect.provide(layerThreads)),
    );
    if (Exit.isSuccess(exit)) return { ...checkout, error: null };
    const { _tag, operation, command, detail } = Cause.squash(exit.cause) as never as Json;
    return { ...checkout, error: { _tag, operation, command, cwd: checkout.cwd, detail } };
  });

  return { record, checkIdle, inFolder, layerFor };
};

const AT_ONCE = 6;
/** Fewer, and after the others: what a lease says after a moment depends on how fast Git is. */
const LEASES_AT_ONCE = 4;
const cases = [
  ...statusCases,
  ...pullRequestCases,
  ...cleanupCases,
  ...threadCases,
  ...checkoutCases,
];
const golden = await Effect.runPromise(
  Effect.gen(function* () {
    const { checkIdle, inFolder, layerFor } = recorderIn(`${home}/checkouts`);
    const record = (made: string, cases: ReadonlyArray<Case>, concurrency: number) =>
      Effect.forEach(
        cases,
        (recorded, index) => recorderIn(`${home}/${made}-${index}`).record(recorded),
        { concurrency },
      );
    const [recorded, idle] = yield* Effect.all(
      [
        record("case", cases, AT_ONCE),
        inFolder(
          checkoutSetup,
          Effect.forEach(checkouts, checkIdle).pipe(
            Effect.provide(layerFor({ lists: {}, listed: [] })),
            Effect.scoped,
          ),
        ),
      ],
      { concurrency: "unbounded" },
    );
    const leases = yield* record("lease", leaseCases, LEASES_AT_ONCE);
    return { setup, settings, cases: [...recorded, ...leases], checkoutSetup, checkouts: idle };
  }).pipe(Effect.provide(Logger.layer([]))),
);
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(`Recorded ${golden.cases.length} cases and ${golden.checkouts.length} checkouts.`);
