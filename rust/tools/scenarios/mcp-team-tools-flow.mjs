import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { startFakeLinear } from "./fake-linear.mjs";
import { createProject, launchThread, makeIds, waitForRun } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep, unwrapExit } from "./harness.mjs";
import { call, door, mintClient, namesIn, request } from "./mcp-endpoint-flow.mjs";

/** Each thread has an agent of its own, so that each says how to reach `/mcp` as itself. */
const AGENTS = ["manager", "member", "solo", "inbox"];
const modelOf = (agent) => ({ instanceId: `scenario-${agent}`, model: "default" });

const NOTE_CALLS = NodeURL.pathToFileURL(
  NodePath.join(NodePath.dirname(NodeURL.fileURLToPath(import.meta.url)), "note-mcp-calls.mjs"),
).href;
/** Marks a call that ortresd leaves to Node: the tool is hidden, or Node words the answer. */
const NODE = { node: true };

const teamDocument = (projectId, threads) => {
  const member = (id, name, threadId) => ({
    id,
    name,
    role: id === "m" ? "Manager" : "Member",
    providerInstanceId: "scenario-manager",
    harness: "Codex",
    model: "default",
    skills: ["coding"],
    status: "idle",
    currentTask: "",
    progress: 0,
    parentId: id === "m" ? null : "m",
    groupId: "team-1",
    ...(threadId === undefined ? {} : { threadId }),
    instructions: id === "m" ? "Manage the team." : "Do the work.",
    maxDelegationDepth: 3,
    executionMode: "manual",
    x: 0,
    y: 0,
  });
  return {
    version: 1,
    projectId,
    agents: [
      member("m", "Manager", threads.manager),
      member("w", "Worker", threads.member),
      member("o", "Other"),
    ],
    edges: [{ id: "e1", source: "m", target: "w", kind: "delegation", condition: "always" }],
    groups: [
      {
        id: "team-1",
        name: "Delivery",
        leaderId: "m",
        deputyId: "m",
        ownerIsUser: false,
        rules: [{ text: "Write tests first" }],
        ruleFiles: [{ name: "style.md", content: "Keep it short." }],
      },
    ],
    tasks: [
      {
        id: "queued-1",
        agentId: "",
        title: "Document the API",
        status: "queued",
        progress: 0,
        startedAt: "2026-01-01T00:00:00.000Z",
        finishedAt: null,
        result: "",
        card: 1,
        queue: { groupId: "team-1", key: "docs" },
      },
    ],
    proposals: [],
    updatedAt: "2026-01-01T00:00:00.000Z",
  };
};

/** The document once the member works on card 2 for the manager. */
const withRunningWork = (document, memberThread) => ({
  ...document,
  tasks: [
    ...document.tasks,
    {
      id: "running-2",
      agentId: "w",
      title: "Build the API",
      status: "running",
      progress: 10,
      startedAt: "2026-01-01T00:00:00.000Z",
      finishedAt: null,
      result: "",
      card: 2,
    },
  ],
  groupRequests: [
    {
      id: "r-w",
      groupId: "team-1",
      agentId: "w",
      threadId: memberThread,
      status: "running",
      depth: 1,
      handoffTaskId: "running-2",
    },
  ],
});

const MERMAID = [
  "flowchart LR",
  '  m["Manager"] -->|delegates| w["Worker"]',
  '  m -->|delegates| o["Other"]',
].join("\n");

/** What differs from run to run inside an answer: ports, signed upload tokens and their expiry. */
const steady = (text) =>
  text
    .replaceAll(/127\.0\.0\.1:\d+/gu, "<HOST>")
    .replaceAll(/(\/api\/attachments\/upload\/)[\w.-]+/gu, "$1<TOKEN>")
    // An id inside an encoded one, where the runner's own mask does not see it.
    .replaceAll(/mcp%3A[0-9a-f-]{36}/gu, "mcp%3A<ID>")
    .replaceAll(/(expiresAt\\*":)\d+/gu, "$10");

/**
 * The team, task, issue, message and attachment tools over the server's `/mcp`, as the manager and
 * a member of a team and as outside clients.
 */
export const mcpTeamToolsFlow = {
  name: "mcp-team-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 200;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    const linear = await startFakeLinear();
    const files = {};
    let server;
    let noted;
    /** The calls that did not go where they should, and how many reached Node. */
    const misplaced = [];
    let reachedNode = 0;
    try {
      server = await startPeer({
        prepare(folder) {
          for (const agent of AGENTS) {
            files[agent] = {
              door: NodePath.join(folder, `${agent}.json`),
              release: NodePath.join(folder, `${agent}.release`),
            };
          }
          // Its turns end at once: it only receives.
          NodeFS.writeFileSync(files.inbox.release, "");
          noted = NodePath.join(folder, "mcp-calls.txt");
          NodeFS.writeFileSync(noted, "");
          return {
            env: {
              ORTRES_LINEAR_API_URL: linear.url,
              NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ""} --import=${NOTE_CALLS}`,
              SCENARIO_MCP_CALLS: noted,
            },
            settings: {
              projectSettingsFolded: true,
              defaultModelSelection: modelOf("manager"),
              providerInstances: Object.fromEntries(
                AGENTS.map((agent) => [
                  modelOf(agent).instanceId,
                  {
                    driver: "acpRegistry",
                    displayName: `Scenario ${agent}`,
                    enabled: true,
                    config: {
                      source: "local",
                      commandPath: process.execPath,
                      commandArgs: [
                        NodePath.join(repoRoot, "rust/tools/scenarios/fake-mcp-holder.mjs"),
                        files[agent].door,
                        files[agent].release,
                      ],
                    },
                  },
                ]),
              ),
            },
          };
        },
      });
      const { client } = server;
      // Whether ortresd runs the threads, and with them the tools.
      const takenOver =
        server.backend !== "node" &&
        NodeFS.existsSync(
          NodePath.join(server.home, "userdata", "orchestration-backups", "current.json"),
        );
      const rpc = async (method, payload) =>
        unwrapExit(await client.request(method, payload), method);
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-team"));
      await createProject(client, ids, workspace, "MCP team");
      const projectId = ids.projectId;
      const threads = Object.fromEntries(AGENTS.map((agent) => [agent, nextId()]));
      await rpc("issueTrackers.connect", { tracker: "linear", token: "lin_api_scenario" });
      await rpc("issueTrackers.bindProject", {
        projectId,
        binding: { tracker: "linear", scope: "ENG" },
      });
      const saveTeam = async (document) => {
        const { revision } = await rpc("teamWorkspace.get", { projectId });
        await rpc("teamWorkspace.save", {
          projectId,
          state: JSON.stringify(document),
          ...(revision ? { revision } : {}),
        });
      };
      const storedTeam = async () => {
        const { state } = await rpc("teamWorkspace.get", { projectId });
        const { agents, edges, tasks, proposals } = JSON.parse(state);
        return { agents, edges, tasks, proposals };
      };
      // Before the threads start: only then do their sessions count as team members.
      await saveTeam(teamDocument(projectId, threads));

      const launch = (agent, title) =>
        launchThread(client, {
          commandId: nextId(),
          threadId: threads[agent],
          projectId,
          title,
          modelSelection: modelOf(agent),
          initialMessage: { messageId: nextId(), text: "Hold the turn", attachments: [] },
        });
      const mask = createPathMask([["TMP", server.tmp]]);
      /** Opens a session and returns `tool`, which calls one tool and records its whole answer. */
      const sessionOf = async (url, authorization) => {
        const session = await door({ url, mask }, authorization).open();
        let id = 0;
        const answerOf = async (name, args) => {
          const { status, headers, body } = await session.post(call(++id, name, args));
          const text = steady(body);
          return {
            status,
            type: headers["content-type"],
            body: text.startsWith("{") ? JSON.parse(text) : text,
            raw: body,
          };
        };
        return {
          session,
          /** The tool's result, unmasked, for what a later call takes over from it. */
          async tool(step, name, args, { node = false } = {}) {
            const { raw, ...answer } = await answerOf(name, args);
            record(step, answer);
            const reached = NodeFS.readFileSync(noted, "utf8").includes(`${session.id} ${id}\n`);
            if (reached) reachedNode += 1;
            if (takenOver && reached !== node) {
              misplaced.push(`${step}: answered by ${reached ? "Node" : "ortresd"}`);
            }
            const message = raw.startsWith("{") ? raw : /^data: (\{.*)$/mu.exec(raw)?.[1];
            return message === undefined
              ? undefined
              : JSON.parse(message).result?.structuredContent;
          },
          async names(step) {
            record(step, namesIn(await session.post(request(++id, "tools/list"))));
          },
        };
      };
      const sessionFor = async (agent, title) => {
        await launch(agent, title);
        const deadline = Date.now() + 60_000;
        while (!NodeFS.existsSync(files[agent].door)) {
          if (Date.now() > deadline) throw new Error(`The ${agent} agent did not start`);
          await sleep(50);
        }
        const { url, authorization } = JSON.parse(NodeFS.readFileSync(files[agent].door, "utf8"));
        return sessionOf(url, authorization);
      };

      const manager = await sessionFor("manager", "Manager");
      await manager.names("manager.tools");

      // Team: what the manager reads and writes while nobody else works.
      await manager.tool("team.context", "t3_team_context", {});
      await manager.tool("team.context.otherTeam", "t3_team_context", { teamId: "team-9" });
      await manager.tool("team.context.noWorkspace", "t3_team_context", { projectId: "none" });
      await manager.tool("team.context.undeclared", "t3_team_context", { extra: true }, NODE);
      await manager.tool("team.context.toNode", "t3_team_context", { teamId: " team-1 " }, NODE);
      await manager.tool("team.design", "t3_team_workflow_design", { mermaid: MERMAID });
      await manager.tool("team.design.unknownMember", "t3_team_workflow_design", {
        mermaid: 'flowchart LR\n  m["Manager"] --> g["Ghost"]',
      });
      await manager.tool("team.apply.unknownMember", "t3_team_workflow_apply", {
        mermaid: 'flowchart LR\n  m["Manager"] --> g["Ghost"]',
      });
      await manager.tool("team.apply", "t3_team_workflow_apply", { mermaid: MERMAID });
      await manager.tool("team.apply.again", "t3_team_workflow_apply", { mermaid: MERMAID });
      record("team.apply.stored", await storedTeam());
      const plan = (assigneeId) => ({
        goal: "Ship it",
        tasks: [{ key: "api", title: "Write the API", assigneeId, priority: "high" }],
      });
      await manager.tool("team.plan.unknownMember", "t3_team_plan_tasks", plan("ghost"));
      await manager.tool("team.plan", "t3_team_plan_tasks", plan("o"));
      await manager.tool("team.plan.again", "t3_team_plan_tasks", plan("o"));
      record("team.plan.stored", await storedTeam());
      await manager.tool("team.context.after", "t3_team_context", {});
      await manager.tool("team.apply.locked", "t3_team_workflow_apply", {
        mermaid: 'flowchart LR\n  m["Manager"] --> w["Worker"]',
      });

      // Team: with the member at work on card 2.
      // The stored links stay: a save that changes them is refused while the team works.
      const stored = await rpc("teamWorkspace.get", { projectId });
      // Without the planned task, `Other` is free to be handed work.
      const planned = JSON.parse(stored.state);
      planned.tasks = planned.tasks.filter((entry) => entry.agentId !== "o");
      await saveTeam(withRunningWork(planned, threads.member));
      const member = await sessionFor("member", "Member");
      await member.names("member.tools");
      await member.tool("team.context.member", "t3_team_context", {});
      await member.tool("team.design.member", "t3_team_workflow_design", { mermaid: MERMAID });
      await member.tool("team.apply.member", "t3_team_workflow_apply", { mermaid: MERMAID });
      await member.tool("team.plan.member", "t3_team_plan_tasks", plan("w"));
      await manager.tool("team.apply.memberWorks", "t3_team_workflow_apply", { mermaid: MERMAID });

      await member.tool("team.status", "team_task_status", { status: "blocked", note: "Waiting" });
      await manager.tool("team.status.noTask", "team_task_status", { status: "done" });
      await member.tool(
        "team.status.undeclared",
        "team_task_status",
        { status: "done", x: 1 },
        NODE,
      );

      await manager.tool("team.send", "team_send", { message: "Hello @Worker" });
      await manager.tool("team.send.card", "team_send", {
        message: "Please do it",
        tasks: [{ card: 1, to: "Other" }],
      });
      await manager.tool("team.send.busy", "team_send", { message: "@Worker: also this" });
      await manager.tool("team.send.missingCard", "team_send", {
        message: "Please",
        tasks: [{ card: 99, to: "Other" }],
      });
      await manager.tool("team.send.unknownReply", "team_send", {
        message: "Yes",
        reply: "m000000",
      });
      // A title quoted beside an issue number is checked against the tracker. Linear has no issue
      // `1`, so the title stays unread and the hand-off goes through.
      await manager.tool("team.send.issueUnread", "team_send", {
        message: "@Other: do #1: 'Something else entirely'",
      });
      await manager.tool("team.send.undeclared", "team_send", { message: "Hi", extra: 1 }, NODE);

      await manager.tool("team.return", "team_task_return", { cards: [2], reason: "Wrong one" });
      await manager.tool("team.return.waiting", "team_task_return", { cards: [1], reason: "No" });
      await member.tool("team.return.member", "team_task_return", { cards: [2], reason: "No" });
      await manager.tool("team.cancel", "team_cancel", { members: ["Worker"], reason: "Dropped" });
      await manager.tool("team.cancel.idle", "team_cancel", { members: ["Other"], reason: "No" });
      await manager.tool("team.cancel.unknown", "team_cancel", {
        members: ["Ghost"],
        reason: "No",
      });
      await member.tool("team.cancel.member", "team_cancel", { members: ["Other"], reason: "No" });

      // Hidden while the queue hands nothing out by itself.
      await manager.tool(
        "team.queueAdd",
        "team_queue_add",
        {
          tasks: [{ key: "more", task: "More work" }],
        },
        NODE,
      );
      await manager.tool(
        "team.queueSend",
        "team_queue_send",
        {
          tasks: [{ key: "docs", to: "Other" }],
        },
        NODE,
      );
      await manager.tool("team.queueEdit", "team_queue_edit", { key: "docs", urgent: true });
      await member.tool("team.queueEdit.member", "team_queue_edit", { key: "docs" });
      await manager.tool("team.queueMove", "team_queue_move", { cards: [1], position: 1 });
      await manager.tool("team.queueMove.notWaiting", "team_queue_move", { cards: [2] });
      await manager.tool("team.queueMove.both", "team_queue_move", {
        cards: [1],
        position: 1,
        before: 2,
      });
      await manager.tool("team.queueRemove", "team_queue_remove", { keys: ["docs"] });
      await manager.tool("team.queueRemove.refused", "team_queue_remove", {
        keys: ["card #2", "nothing"],
      });

      await member.tool("team.ruleAdd", "team_rule_add", { rule: "Review every change" });
      await member.tool("team.ruleAdd.duplicate", "team_rule_add", { rule: "write tests first" });
      await manager.tool("team.ruleUpdate", "team_rule_update", {
        rule: "Write tests first",
        newRule: "Write tests last",
      });
      await manager.tool("team.ruleUpdate.unknown", "team_rule_update", {
        rule: "Nothing",
        newRule: "Something",
      });
      await manager.tool("team.ruleRemove", "team_rule_remove", { rules: ["Write tests first"] });
      await manager.tool("team.ruleRemove.unknown", "team_rule_remove", { rules: ["Nothing"] });
      await member.tool("team.ruleRead", "team_rule_read", { file: "STYLE.md" });
      await member.tool("team.ruleRead.unknown", "team_rule_read", { file: "nothing.md" });

      const task = (id, more) => ({ projectId, id, title: `Task ${id}`, ...more });
      await manager.tool("task.create", "t3_task_create", task("task-a"));
      await manager.tool("task.create.part", "t3_task_create", {
        ...task("task-b"),
        parentTaskId: "task-a",
      });
      await manager.tool("task.create.noParent", "t3_task_create", {
        ...task("task-c"),
        parentTaskId: "nothing",
      });
      await manager.tool(
        "task.create.trimmed",
        "t3_task_create",
        {
          ...task("task-d"),
          title: "  Spaced  ",
        },
        NODE,
      );
      await manager.tool(
        "task.create.undeclared",
        "t3_task_create",
        {
          ...task("task-e"),
          colour: "red",
        },
        NODE,
      );
      await manager.tool("task.list", "t3_task_list", { projectId });
      await manager.tool("task.list.light", "t3_task_list", {
        projectId,
        statuses: ["todo"],
        updatesPerTask: 0,
        limit: 2,
      });
      await manager.tool("task.list.badLimit", "t3_task_list", { projectId, limit: -1 }, NODE);
      await manager.tool(
        "task.list.undeclared",
        "t3_task_list",
        { projectId, colour: "red" },
        NODE,
      );
      await manager.tool("task.get", "t3_task_get", { id: "task-a" });
      await manager.tool("task.get.unknown", "t3_task_get", { id: "nothing" }, NODE);
      await manager.tool("task.claim", "t3_task_claim", { id: "task-a", teamId: "team-1" });
      await manager.tool("task.claim.read", "t3_task_get", { id: "task-a" });
      await manager.tool("task.claim.other", "t3_task_claim", { id: "task-a", teamId: "team-2" });
      await manager.tool("task.claim.unknown", "t3_task_claim", { id: "nothing", teamId: "t" });
      await manager.tool("task.status", "t3_task_set_status", {
        id: "task-b",
        status: "in_progress",
        progress: 40,
      });
      await manager.tool("task.status.noReason", "t3_task_set_status", {
        id: "task-b",
        status: "blocked",
      });
      await manager.tool("task.status.unknown", "t3_task_set_status", {
        id: "nothing",
        status: "done",
      });
      await manager.tool("task.update", "t3_task_add_update", {
        id: "task-b",
        kind: "note",
        message: "Half way",
      });
      await manager.tool("task.update.unknown", "t3_task_add_update", {
        id: "nothing",
        kind: "note",
        message: "Lost",
      });
      await manager.tool("task.get.after", "t3_task_get", { id: "task-b" });

      // Issues, from the fake Linear.
      await manager.tool("issue.list", "list_issues", {});
      await manager.tool("issue.list.query", "list_issues", { query: "guide", state: "all" });
      await manager.tool("issue.list.noProject", "list_issues", { projectId: "nothing" });
      await manager.tool("issue.list.undeclared", "list_issues", { colour: "red" }, NODE);
      await manager.tool("issue.read", "read_issue", { key: "ENG-1" });
      await manager.tool("issue.read.missing", "read_issue", { key: "ENG-99" });
      await manager.tool("issue.read.incomplete", "read_issue", {});
      await manager.tool("issue.read.trimmed", "read_issue", { key: " ENG-1 " }, NODE);
      await manager.tool("issue.create", "create_issue", {
        title: "Add a footer",
        body: "At the bottom.",
        labels: ["Bug"],
      });
      await manager.tool("issue.create.badLabel", "create_issue", {
        title: "No",
        labels: ["Nothing"],
      });
      await manager.tool("issue.comment", "comment_on_issue", { key: "ENG-3", body: "On it." });
      await manager.tool("issue.comment.missing", "comment_on_issue", {
        key: "ENG-99",
        body: "Lost",
      });
      await manager.tool("issue.setState", "set_issue_state", { key: "ENG-3", state: "Done" });
      await manager.tool("issue.setState.unknown", "set_issue_state", {
        key: "ENG-3",
        state: "Nowhere",
      });
      await manager.tool("issue.read.after", "read_issue", { key: "ENG-3" });
      record("issue.mutations", linear.mutations);
      await manager.tool("issue.link", "link_issue", { key: "ENG-1" });
      await manager.tool("issue.link.again", "link_issue", { key: "ENG-1" });
      await manager.tool("issue.link.noThread", "link_issue", {
        key: "ENG-1",
        threadId: "nothing",
      });
      await manager.tool("issue.thread", "list_thread_issues", {});
      await manager.tool("issue.thread.unknown", "list_thread_issues", { threadId: "nothing" });
      await manager.tool("issue.unlink", "unlink_issue", { key: "ENG-1" });
      await manager.tool("issue.unlink.again", "unlink_issue", { key: "ENG-1" });
      await manager.tool("issue.thread.after", "list_thread_issues", {});

      // Message.
      await manager.tool("message.send", "send_to_user", { message: "Done with **the API**." });
      await manager.tool("message.empty", "send_to_user", { message: "" }, NODE);
      await manager.tool("message.undeclared", "send_to_user", { message: "Hi", extra: 1 }, NODE);

      // Attachments. A team member is not offered the send, so a thread outside the team sends,
      // to another one.
      const solo = await sessionFor("solo", "Solo");
      await solo.names("solo.tools");
      await launch("inbox", "Inbox");
      await waitForRun(client, threads.inbox, 1);
      const text = "Notes for the inbox.\n";
      const file = {
        type: "file",
        name: "notes.txt",
        mimeType: "text/plain",
        sizeBytes: Buffer.byteLength(text),
      };
      const upload = async (step, prepared) => {
        const target = new URL(prepared.relativeUrl, server.origin);
        const response = await fetch(target, { method: "POST", body: text });
        record(step, { status: response.status, body: await response.text() });
      };
      const prepared = await manager.tool("attach.prepare", "t3_attachment_prepare_upload", {
        upload: file,
      });
      await manager.tool(
        "attach.prepare.badType",
        "t3_attachment_prepare_upload",
        {
          upload: { ...file, sizeBytes: 0 },
        },
        NODE,
      );
      await manager.tool(
        "attach.prepare.undeclared",
        "t3_attachment_prepare_upload",
        {
          upload: file,
          extra: 1,
        },
        NODE,
      );
      await upload("attach.upload", prepared);
      await manager.tool(
        "attach.send.asMember",
        "t3_thread_send_attachments",
        {
          threadId: threads.inbox,
          attachments: [{ ...file, id: prepared.attachmentId }],
        },
        NODE,
      );
      const sent = { ...file, id: prepared.attachmentId };
      const send = (threadId, more) => ({
        threadId,
        message: "Here are the notes",
        attachments: [sent],
        ...more,
      });
      await solo.tool("attach.send.unknownThread", "t3_thread_send_attachments", send("nothing"));
      await solo.tool("attach.send.foreign", "t3_thread_send_attachments", {
        ...send(threads.inbox),
        attachments: [{ ...file, id: "not-an-upload" }],
      });
      await solo.tool("attach.send", "t3_thread_send_attachments", send(threads.inbox));
      const run = await waitForRun(client, threads.inbox, 2);
      record("attach.send.run", run.status);
      await solo.tool("attach.send.read", "t3_thread_read", { threadId: threads.inbox });

      const discarded = await manager.tool(
        "attach.prepare.second",
        "t3_attachment_prepare_upload",
        {
          upload: file,
        },
      );
      await upload("attach.upload.second", discarded);
      const discard = { attachmentId: discarded.attachmentId };
      await solo.tool("attach.discard.notYours", "t3_attachment_discard", discard);
      await manager.tool("attach.discard", "t3_attachment_discard", discard);
      await manager.tool("attach.discard.again", "t3_attachment_discard", discard, NODE);
      await manager.tool(
        "attach.discard.undeclared",
        "t3_attachment_discard",
        {
          ...discard,
          extra: 1,
        },
        NODE,
      );
      await solo.tool("attach.send.discarded", "t3_thread_send_attachments", {
        ...send(threads.inbox),
        attachments: [{ ...file, id: discarded.attachmentId }],
      });

      for (const access of ["full-access", "read-only"]) {
        const authorization = mintClient(repoRoot, server.home, access);
        const outside = await sessionOf(new URL("/mcp", server.origin).href, authorization);
        const at = `outside.${access}`;
        await outside.names(`${at}.tools`);
        await outside.tool(`${at}.team.context`, "t3_team_context", { projectId }, NODE);
        await outside.tool(`${at}.team.send`, "team_send", { message: "Hi" }, NODE);
        await outside.tool(`${at}.task.list`, "t3_task_list", { projectId, updatesPerTask: 0 });
        await outside.tool(`${at}.task.create`, "t3_task_create", task(`task-${access}`));
        await outside.tool(`${at}.issue.list`, "list_issues", { projectId });
        await outside.tool(`${at}.issue.list.noProject`, "list_issues", {});
        await outside.tool(`${at}.issue.comment`, "comment_on_issue", {
          projectId,
          key: "ENG-2",
          body: `From ${access}`,
        });
        await outside.tool(`${at}.issue.link`, "link_issue", { key: "ENG-1" });
        await outside.tool(`${at}.message`, "send_to_user", { message: "Hi" }, NODE);
        await outside.tool(`${at}.attach.prepare`, "t3_attachment_prepare_upload", {
          upload: file,
        });
        await outside.tool(`${at}.attach.send`, "t3_thread_send_attachments", {
          threadId: threads.inbox,
          attachments: [sent],
        });
        await outside.session.end();
        // The turn a send started, so that the next step finds the thread at rest.
        if (access === "full-access") await waitForRun(client, threads.inbox, 3);
      }
      record("issue.mutations.all", linear.mutations);

      NodeFS.writeFileSync(files.manager.release, "");
      NodeFS.writeFileSync(files.member.release, "");
      NodeFS.writeFileSync(files.solo.release, "");
      if (server.backend === "node" && reachedNode === 0) {
        throw new Error("The calls that reach Node are not noted");
      }
      record("misplaced", misplaced);
      record("turns", [
        (await waitForRun(client, threads.manager, 1)).status,
        (await waitForRun(client, threads.member, 1)).status,
        (await waitForRun(client, threads.solo, 1)).status,
      ]);
    } finally {
      await server?.stop();
      await linear.close();
    }
  },
};
