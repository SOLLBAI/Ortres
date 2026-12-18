// Regenerates rust/fixtures/golden/turn_item_payload from the real contracts.
// From a checkout with dependencies installed (`pnpm install` done), run:
//   node rust/fixtures/golden/turn_item_payload/generate.mts
// and format the output with `vp fmt rust/fixtures/golden/turn_item_payload`.
// Set ORTRES_ROOT to read the contracts of another checkout of the same commit.
// Each case is a stored `payload_json`; the expected output is what
// `Schema.decodeUnknownExit(Schema.fromJsonString(OrchestrationV2TurnItemJson))` then
// `Schema.encodeSync(Schema.toCodecJson(OrchestrationV2TurnItem))` produce, as compact
// `JSON.stringify` text, or `null` when the decode fails. The second encode is checked to equal the `OrchestrationV2TurnItemJson` encode.
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = process.env.ORTRES_ROOT ?? path.resolve(here, "../../../..");
const fromRoot = (p: string) => pathToFileURL(path.join(root, p)).href;
const contracts = await import(fromRoot("packages/contracts/src/index.ts"));
const Schema = await import(fromRoot("packages/contracts/node_modules/effect/dist/Schema.js"));
const Exit = await import(fromRoot("packages/contracts/node_modules/effect/dist/Exit.js"));

const decode = Schema.decodeUnknownExit(
  Schema.fromJsonString(contracts.OrchestrationV2TurnItemJson),
);
const encodeJson = Schema.encodeSync(contracts.OrchestrationV2TurnItemJson);
const encodeWire = Schema.encodeSync(Schema.toCodecJson(contracts.OrchestrationV2TurnItem));

type Any = Record<string, any>;
const cases: Array<{ name: string; payload: string }> = [];
const add = (name: string, payload: unknown) =>
  cases.push({ name, payload: typeof payload === "string" ? payload : JSON.stringify(payload) });

const base: Any = {
  id: "item:1",
  threadId: "thread:1",
  runId: "run:1",
  nodeId: "node:1",
  providerThreadId: "pthread:1",
  providerTurnId: "pturn:1",
  nativeItemRef: { driver: "codex", nativeId: "n1", strength: "strong" },
  parentItemId: null,
  ordinal: 3,
  status: "completed",
  title: "A title",
  startedAt: "2026-01-01T00:00:00.000Z",
  completedAt: "2026-01-01T00:01:00.000Z",
  updatedAt: "2026-01-01T00:01:00.000Z",
};
const baseFull: Any = {
  ...base,
  deferredWork: { cursor: " c1 ", itemCount: 2, lastOrdinal: 9 },
  toolNonExecutionKind: "denied",
  toolSurface: "browser",
  toolIcon: {
    _tag: "website",
    pageUrl: " https://a.test ",
    faviconUrl: "https://a.test/f.ico",
    faviconUrlDark: "https://a.test/d.ico",
  },
  toolSource: {
    key: " k ",
    name: " Browser ",
    kind: "browser",
    icon: { _tag: "native-app", app: { _tag: "app-id", appId: "com.example.app" } },
  },
  nativeItemRef: {
    driver: " codex ",
    nativeId: " n1 ",
    strength: "weak",
    fingerprint: " fp ",
    ordinal: 4,
  },
  parentItemId: " item:0 ",
};
const model = { instanceId: "codex", model: "gpt-5" };
const image = {
  type: "image",
  id: "img_1",
  name: " shot.png ",
  mimeType: "image/png",
  sizeBytes: 10,
};
const file = {
  type: "file",
  id: "file-1",
  name: "notes.txt",
  mimeType: "text/plain",
  sizeBytes: 5,
  source: { _tag: "pasted-text" },
};
const unknownAttachment = {
  type: "audio",
  id: "a1",
  name: "a.mp3",
  mimeType: "audio/mpeg",
  sizeBytes: 0,
};

const kinds: Record<string, { min: Any; full: Any }> = {
  notification: {
    min: {
      type: "notification",
      source: { kind: "system" },
      outcome: "completed",
      summary: " Done ",
    },
    full: {
      type: "notification",
      source: { kind: "delegated_task", taskIds: [" n1 ", "n2"], childThreadId: "thread:2" },
      outcome: "failed",
      summary: "Failed",
      detail: "why",
    },
  },
  user_message: {
    min: {
      createdBy: "user",
      creationSource: "web",
      type: "user_message",
      messageId: "msg:1",
      inputIntent: "turn_start",
      text: "hello",
      attachments: [],
    },
    full: {
      createdBy: "agent",
      creationSource: "mcp",
      type: "user_message",
      messageId: " msg:1 ",
      scheduledTaskId: "task:1",
      senderThreadId: "thread:9",
      linkedSender: { environmentId: "env:1", threadId: "thread:8", title: " T " },
      idleCompaction: "onReturn",
      workflowScript: true,
      freshContext: false,
      inputIntent: "steer",
      text: " hi ",
      attachments: [image, file, unknownAttachment],
      modelSwitch: { from: model, to: { instanceId: "claude", model: "opus" } },
    },
  },
  assistant_message: {
    min: { type: "assistant_message", messageId: "msg:2", text: "answer", streaming: false },
    full: {
      type: "assistant_message",
      phase: "final_answer",
      delivery: "async",
      messageId: "msg:2",
      text: "answer",
      attachments: [file],
      streaming: true,
    },
  },
  reasoning: {
    min: { type: "reasoning", text: "", streaming: false },
    full: { type: "reasoning", text: "thinking", streaming: true },
  },
  proposed_plan: {
    min: { type: "proposed_plan", planId: "plan:1", markdown: "# Plan", streaming: false },
    full: { type: "proposed_plan", planId: " plan:1 ", markdown: "", streaming: true },
  },
  todo_list: {
    min: { type: "todo_list", planId: "plan:2", steps: [] },
    full: {
      type: "todo_list",
      planId: "plan:2",
      steps: [
        {
          id: " s1 ",
          text: " Step ",
          status: "running",
          durationAnchorAt: "not a date",
          durationMs: 5,
        },
        { id: "s2", text: "Two", status: "pending" },
      ],
      explanation: "why",
    },
  },
  user_input_request: {
    min: { type: "user_input_request", requestId: "req:1", questions: [] },
    full: {
      type: "user_input_request",
      requestId: "req:1",
      questions: [
        {
          id: " q1 ",
          header: "H",
          question: "Q?",
          options: [{ label: " A ", description: " d ", value: "a", preview: "p" }],
          multiSelect: true,
          allowCustomAnswer: false,
          initialAnswer: "x",
          required: true,
        },
      ],
      questionAnswer: {
        requestId: " req:1 ",
        questionTextById: { q1: "Q?", "2": "two", "01": "z" },
        answers: { q1: ["A", 1.0, 2.5, { b: 1, "1": 2 }], n: null },
        attachmentsByQuestionId: { q1: [image, file] },
      },
      responseMode: "message",
    },
  },
  file_change: {
    min: { type: "file_change", fileName: "a.ts" },
    full: {
      type: "file_change",
      fileName: " a.ts ",
      additions: 1,
      deletions: 0,
      diffStr: "d",
      oldStr: "o",
      newStr: "n",
      changes: [
        {
          operation: " edit ",
          path: " a.ts ",
          oldPath: "b.ts",
          fileType: "ts",
          mimeType: "text/x",
        },
      ],
    },
  },
  command_execution: {
    min: { type: "command_execution", input: "ls" },
    full: {
      type: "command_execution",
      input: "ls",
      output: "a",
      outputOmitted: false,
      outputIndicatesFailure: true,
      exitCode: -1,
      monitor: true,
      completionWake: "always",
    },
  },
  file_search: {
    min: { type: "file_search" },
    full: {
      type: "file_search",
      pattern: "*.ts",
      results: [{ fileName: " a.ts ", line: 1, column: 2, preview: "x" }, { fileName: "b" }],
    },
  },
  web_search: {
    min: { type: "web_search" },
    full: {
      type: "web_search",
      patterns: ["a", ""],
      results: [{ title: "t", url: " https://x.test ", snippet: "s" }, {}],
    },
  },
  approval_request: {
    min: { type: "approval_request", requestId: "req:2", requestKind: "command" },
    full: {
      type: "approval_request",
      requestId: "req:2",
      requestKind: "mcp-elicitation",
      prompt: "p",
      reason: "r",
      fullAccessOverride: "ask_rule",
      appName: "App",
      options: [
        { decision: "acceptForSession", label: " Yes ", warning: " careful " },
        { decision: "decline", label: "No" },
      ],
    },
  },
  checkpoint: {
    min: { type: "checkpoint", checkpointId: "cp:1", scopeId: "scope:1", files: [] },
    full: {
      type: "checkpoint",
      checkpointId: "cp:1",
      scopeId: "scope:1",
      files: [{ path: " a b ", kind: " modified ", additions: 1, deletions: 2 }],
      filesTotal: { count: 1, additions: 1, deletions: 2 },
      filesOmitted: true,
    },
  },
  run_interrupt_request: {
    min: { type: "run_interrupt_request", message: "stop" },
    full: {
      type: "run_interrupt_request",
      message: "stop",
      unresponsiveAt: "2026-01-01T05:00:00+05:00",
    },
  },
  run_interrupt_result: {
    min: { type: "run_interrupt_result", message: "" },
    full: { type: "run_interrupt_result", message: "stopped" },
  },
  system_notice: {
    min: { type: "system_notice", message: "note" },
    full: {
      type: "system_notice",
      message: "note",
      level: "error",
      mcpSignIn: { server: " github " },
    },
  },
  error: {
    min: {
      type: "error",
      failure: { class: "unknown", message: "boom", code: null, retryable: null },
    },
    full: {
      type: "error",
      failure: {
        class: "usage_limit",
        message: " Limit ",
        code: " 429 ",
        retryable: true,
        resetAt: "whenever",
      },
      retry: { attempt: 1, maxAttempts: null, retryDelayMs: 0 },
    },
  },
  compaction: {
    min: { type: "compaction", driver: null },
    full: {
      type: "compaction",
      driver: " claude ",
      summary: "s",
      beforeTokenCount: 10,
      afterTokenCount: 2,
    },
  },
  handoff: {
    min: {
      type: "handoff",
      contextHandoffId: "h:1",
      fromProviderThreadIds: [],
      toProviderThreadId: "pt:2",
      fromProviderInstanceIds: [],
      toProviderInstanceId: "claude",
      strategy: "manual_context",
    },
    full: {
      type: "handoff",
      contextHandoffId: "h:1",
      fromProviderThreadIds: [" pt:1 "],
      toProviderThreadId: "pt:2",
      fromProviderInstanceIds: [" codex "],
      toProviderInstanceId: "claude",
      fromModelSelections: [model],
      toModel: "opus",
      strategy: "fork_delta_summary",
      summary: "sum",
    },
  },
  fork: {
    min: { type: "fork", source: { type: "node", nodeId: "node:5" }, targetThreadId: "thread:3" },
    full: {
      type: "fork",
      source: { type: "provider_thread", providerThreadId: " pt:1 ", providerTurnId: "pturn:2" },
      targetThreadId: "thread:3",
      providerThreadId: "pt:9",
    },
  },
  thread_created: {
    min: {
      type: "thread_created",
      targetThreadId: "thread:4",
      targetRunId: null,
      targetProviderInstanceId: "codex",
      targetModel: "gpt-5",
    },
    full: {
      type: "thread_created",
      targetThreadId: "thread:4",
      targetRunId: " run:4 ",
      targetProviderInstanceId: " codex ",
      targetModel: " gpt-5 ",
    },
  },
  secret_request: {
    min: { type: "secret_request", label: "Token", reason: "", secretStatus: "pending" },
    full: {
      type: "secret_request",
      label: " Token ",
      reason: "need",
      url: "u",
      placeholder: "p",
      delivery: "file",
      fields: [{ name: " a ", label: " A ", placeholder: "x", secret: false }],
      secretStatus: "saved",
    },
  },
  link_request: {
    min: { type: "link_request", reason: "r", linkStatus: "pending" },
    full: {
      type: "link_request",
      url: " https://vps.test ",
      reason: "r",
      environmentId: "env:2",
      label: "L",
      hint: "vps",
      requestedAccess: "auto",
      linkStatus: "linked",
      linkedEnvironmentId: "env:3",
      linkedLabel: "LL",
      linkedAccess: "full-access",
      failure: "f",
    },
  },
  subagent: {
    min: {
      type: "subagent",
      subagentId: "node:7",
      origin: "provider_native",
      driver: "codex",
      providerInstanceId: "codex",
      childThreadId: null,
      prompt: "do",
      result: null,
    },
    full: {
      type: "subagent",
      subagentId: "node:7",
      origin: "app_owned",
      driver: "codex",
      providerInstanceId: "codex",
      childThreadId: " thread:7 ",
      remoteChild: {
        environmentId: "env:1",
        threadId: "thread:r",
        label: "remote",
        title: "T",
        runId: "run:r",
        stoppedThere: true,
        stopCount: 0,
      },
      prompt: "do",
      progress: "half",
      result: "done",
      promptOmitted: true,
    },
  },
  dynamic_tool: {
    min: { type: "dynamic_tool", toolName: null, input: null },
    full: {
      type: "dynamic_tool",
      toolName: " mcp__x ",
      viewedImagePath: " /tmp/a.png ",
      input: { z: 1, a: [1.5, -0, 1e3, "s"], "10": true, "2": false },
      output: [{ k: "v" }],
      outputOmitted: true,
    },
  },
};

for (const [type, { min, full }] of Object.entries(kinds)) {
  add(`${type}_min`, { ...base, ...min });
  add(`${type}_full`, { ...baseFull, ...full });
}

// Shared shape cases.
const reasoning = { type: "reasoning", text: "t", streaming: false };
add("extra_keys_dropped", { extra: 1, ...base, ...reasoning, more: { a: 1 } });
add("keys_out_of_order", {
  streaming: false,
  text: "t",
  type: "reasoning",
  ...Object.fromEntries(Object.entries(base).reverse()),
});
add("dates_non_canonical", {
  ...base,
  ...reasoning,
  startedAt: "2026-01-01T00:00:00Z",
  completedAt: null,
  updatedAt: "2026-01-01T03:00:00.5+02:00",
});
add("dates_null_started", { ...base, ...reasoning, startedAt: null });
add("date_invalid", { ...base, ...reasoning, updatedAt: "yesterday" });
add("ordinal_float_integral", { ...base, ...reasoning, ordinal: 3.0 });
add("ordinal_negative", { ...base, ...reasoning, ordinal: -1 });
add("ordinal_fraction", { ...base, ...reasoning, ordinal: 1.5 });
add("status_unknown", { ...base, ...reasoning, status: "done" });
add("id_blank", { ...base, ...reasoning, id: "   " });
add("id_trimmed", { ...base, ...reasoning, id: "  item:9\u00a0" });
add("title_untrimmed", { ...base, ...reasoning, title: "  spaced  " });
add(
  "run_id_missing",
  (() => {
    const { runId: _, ...rest } = base;
    return { ...rest, ...reasoning };
  })(),
);
add("native_ref_bad_strength", {
  ...base,
  ...reasoning,
  nativeItemRef: { driver: "codex", nativeId: null, strength: "medium" },
});
add("native_ref_bad_driver", {
  ...base,
  ...reasoning,
  nativeItemRef: { driver: "9codex", nativeId: null, strength: "none" },
});
add("native_ref_null_native", {
  ...base,
  ...reasoning,
  nativeItemRef: { driver: "codex", nativeId: null, strength: "none", extra: 1 },
});
add("deferred_work_zero_count", {
  ...base,
  ...reasoning,
  deferredWork: { cursor: "c", itemCount: 0, lastOrdinal: 0 },
});
add("tool_surface_bad", { ...base, ...reasoning, toolSurface: "phone" });
add("tool_icon_themed", {
  ...base,
  ...reasoning,
  toolIcon: { _tag: "themed-logo", logoUrl: "l", logoUrlDark: "d" },
});
add("tool_icon_display_name", {
  ...base,
  ...reasoning,
  toolIcon: { _tag: "native-app", app: { _tag: "display-name", displayName: " Notes " } },
});
add("tool_icon_bad_app_id", {
  ...base,
  ...reasoning,
  toolIcon: { _tag: "native-app", app: { _tag: "app-id", appId: "bad id" } },
});
add("tool_source_bad_kind", {
  ...base,
  ...reasoning,
  toolSource: { key: "k", name: "n", kind: "other" },
});
add("optional_null", { ...base, ...reasoning, toolNonExecutionKind: null });
add("unknown_type", { ...base, type: "mystery" });
add("missing_type", { ...base, text: "t", streaming: false });
add("not_object", "[1,2]");
add("not_json", "{nope");
add("json_null", "null");
add(
  "duplicate_key",
  '{"type":"reasoning","text":"a","text":"b","streaming":false,' + JSON.stringify(base).slice(1),
);

// Member-specific rejections and edge cases.
const m = (name: string, patch: Any, from: Any = base) => add(name, { ...from, ...patch });
m("user_message_bad_intent", { ...kinds.user_message.min, inputIntent: "other" });
m(
  "user_message_attachments_missing",
  (() => {
    const { attachments: _, ...rest } = kinds.user_message.min;
    return rest;
  })(),
);
m("user_message_context", { ...kinds.user_message.min, context: { version: 1, records: [] } });
m("user_message_image_bad_mime", {
  ...kinds.user_message.min,
  attachments: [{ ...image, mimeType: "text/plain" }],
});
m("user_message_image_upper_mime", {
  ...kinds.user_message.min,
  attachments: [{ ...image, mimeType: "IMAGE/PNG" }],
});
m("user_message_image_too_big", {
  ...kinds.user_message.min,
  attachments: [{ ...image, sizeBytes: 10 * 1024 * 1024 + 1 }],
});
m("user_message_file_empty", {
  ...kinds.user_message.min,
  attachments: [{ ...file, sizeBytes: 0 }],
});
m("user_message_file_bad_id", { ...kinds.user_message.min, attachments: [{ ...file, id: "a b" }] });
m("user_message_unknown_attachment_named_image", {
  ...kinds.user_message.min,
  attachments: [{ ...unknownAttachment, type: " image " }],
});
m("user_message_unknown_attachment_long_type", {
  ...kinds.user_message.min,
  attachments: [{ ...unknownAttachment, type: "x".repeat(51) }],
});
m("user_message_attachment_extra", {
  ...kinds.user_message.min,
  attachments: [{ ...unknownAttachment, extra: 1, type: " video " }],
});
m("user_message_long_name", {
  ...kinds.user_message.min,
  attachments: [{ ...file, name: "n".repeat(256) }],
});
m("user_message_bad_model_switch", { ...kinds.user_message.min, modelSwitch: { from: model } });
m("assistant_message_bad_phase", { ...kinds.assistant_message.min, phase: "draft" });
m("assistant_message_streaming_missing", { type: "assistant_message", messageId: "m", text: "t" });
m("todo_list_bad_step", {
  ...kinds.todo_list.min,
  steps: [{ id: "s", text: " ", status: "pending" }],
});
m("user_input_bad_option", {
  ...kinds.user_input_request.min,
  questions: [{ id: "q", header: "h", question: "q", options: [{ label: "a", description: "" }] }],
});
m("user_input_answer_bad_attachment", {
  ...kinds.user_input_request.min,
  questionAnswer: {
    requestId: "r",
    answers: {},
    attachmentsByQuestionId: { q: [unknownAttachment] },
  },
});
m("user_input_answer_record_order", {
  ...kinds.user_input_request.min,
  questionAnswer: {
    requestId: "r",
    answers: { b: 1, "3": 2, a: 3, "1": 4 },
    attachmentsByQuestionId: {},
  },
});
m("file_change_blank_name", { type: "file_change", fileName: " " });
m("file_change_bad_change", {
  type: "file_change",
  fileName: "a",
  changes: [{ operation: "edit" }],
});
m("command_exit_code_float", { type: "command_execution", input: "x", exitCode: 1.5 });
m("command_exit_code_integral_float", { type: "command_execution", input: "x", exitCode: 2.0 });
m("command_bad_wake", { type: "command_execution", input: "x", completionWake: "never" });
m("command_input_missing", { type: "command_execution" });
m("file_search_line_zero", { type: "file_search", results: [{ fileName: "a", line: 0 }] });
m("web_search_bad_pattern", { type: "web_search", patterns: [1] });
m("approval_bad_kind", { type: "approval_request", requestId: "r", requestKind: "exec" });
m("approval_bad_decision", {
  type: "approval_request",
  requestId: "r",
  requestKind: "command",
  options: [{ decision: "maybe", label: "x" }],
});
m("checkpoint_empty_path", {
  type: "checkpoint",
  checkpointId: "c",
  scopeId: "s",
  files: [{ path: "", kind: "m", additions: 0, deletions: 0 }],
});
m("checkpoint_space_path", {
  type: "checkpoint",
  checkpointId: "c",
  scopeId: "s",
  files: [{ path: " ", kind: "m", additions: 0, deletions: 0 }],
});
m("interrupt_request_bad_date", {
  type: "run_interrupt_request",
  message: "m",
  unresponsiveAt: "x",
});
m("interrupt_request_null_date", {
  type: "run_interrupt_request",
  message: "m",
  unresponsiveAt: null,
});
m("system_notice_bad_level", { type: "system_notice", message: "m", level: "debug" });
m("error_long_code", {
  type: "error",
  failure: { class: "unknown", message: "m", code: "c".repeat(129), retryable: null },
});
m("error_code_missing", {
  type: "error",
  failure: { class: "unknown", message: "m", retryable: null },
});
m("error_bad_class", {
  type: "error",
  failure: { class: "oops", message: "m", code: null, retryable: null },
});
m("error_bad_retry", {
  type: "error",
  failure: { class: "unknown", message: "m", code: null, retryable: false },
  retry: { attempt: 0, maxAttempts: null, retryDelayMs: null },
});
m("error_reset_null", {
  type: "error",
  failure: { class: "unknown", message: "m", code: null, retryable: false, resetAt: null },
});
m("compaction_driver_missing", { type: "compaction" });
m("compaction_negative_tokens", { type: "compaction", driver: null, beforeTokenCount: -5 });
m("handoff_bad_strategy", { ...kinds.handoff.min, strategy: "magic" });
m("fork_run_source", {
  type: "fork",
  source: { type: "run", threadId: "t", runId: "r", extra: 1 },
  targetThreadId: "x",
});
m("fork_bad_source", { type: "fork", source: { type: "run", threadId: "t" }, targetThreadId: "x" });
m("thread_created_blank_model", { ...kinds.thread_created.min, targetModel: "  " });
m("secret_bad_status", { ...kinds.secret_request.min, secretStatus: "lost" });
m("secret_bad_delivery", { ...kinds.secret_request.min, delivery: "env" });
m("link_bad_access", { ...kinds.link_request.min, requestedAccess: "root" });
m("link_blank_url", { ...kinds.link_request.min, url: " " });
m("subagent_bad_origin", { ...kinds.subagent.min, origin: "other" });
m(
  "subagent_result_missing",
  (() => {
    const { result: _, ...rest } = kinds.subagent.min;
    return rest;
  })(),
);
m("subagent_bad_remote", {
  ...kinds.subagent.min,
  remoteChild: { environmentId: "e", threadId: "t" },
});
m("dynamic_tool_input_missing", { type: "dynamic_tool", toolName: "x" });
m("dynamic_tool_blank_name", { type: "dynamic_tool", toolName: " ", input: 1 });
m("notification_legacy_subagent", {
  type: "notification",
  source: { kind: "background_task", work: "subagent", childThreadId: " t:1 " },
  outcome: "completed",
  summary: "s",
});
m("notification_legacy_command", {
  type: "notification",
  source: { kind: "background_command" },
  outcome: "completed",
  summary: "s",
});
m("notification_subagent", {
  type: "notification",
  source: { kind: "subagent" },
  outcome: "updated",
  summary: "s",
});
m("notification_command", {
  type: "notification",
  source: { kind: "command", extra: 1 },
  outcome: "unknown",
  summary: "s",
});
m("notification_background_task", {
  type: "notification",
  source: { kind: "background_task", work: "other" },
  outcome: "cancelled",
  summary: "s",
});
m("notification_unknown_kind", {
  type: "notification",
  source: { kind: "future_kind", x: 1 },
  outcome: "completed",
  summary: "s",
});
m("notification_no_kind", { type: "notification", source: {}, outcome: "completed", summary: "s" });
m("notification_monitor", {
  type: "notification",
  source: { kind: "monitor" },
  outcome: "completed",
  summary: "s",
});
m("notification_monitor_pr", {
  type: "notification",
  source: { kind: "monitor", pullRequest: { x: 1 } },
  outcome: "completed",
  summary: "s",
});
m("notification_legacy_subagent_bad_child", {
  type: "notification",
  source: { kind: "background_task", work: "subagent", childThreadId: " " },
  outcome: "completed",
  summary: "s",
});
m("notification_subagent_bad_child", {
  type: "notification",
  source: { kind: "subagent", childThreadId: 1 },
  outcome: "completed",
  summary: "s",
});
m("notification_source_not_object", {
  type: "notification",
  source: "system",
  outcome: "completed",
  summary: "s",
});
m("user_message_name_255_padded", {
  ...kinds.user_message.min,
  attachments: [{ ...file, name: `  ${"n".repeat(255)}  ` }],
});
m("user_message_image_mime_padded", {
  ...kinds.user_message.min,
  attachments: [{ ...image, mimeType: " Image/Webp " }],
});
m("user_message_image_source", {
  ...kinds.user_message.min,
  attachments: [{ ...image, source: { x: 1 } }],
});
m("user_message_file_bad_source", {
  ...kinds.user_message.min,
  attachments: [{ ...file, source: { _tag: "other" } }],
});
m("user_input_too_many_answer_files", {
  ...kinds.user_input_request.min,
  questionAnswer: {
    requestId: "r",
    answers: {},
    attachmentsByQuestionId: { q: Array.from({ length: 101 }, () => file) },
  },
});
m("notification_bad_delegated", {
  type: "notification",
  source: { kind: "delegated_task" },
  outcome: "completed",
  summary: "s",
});
m("notification_bad_outcome", {
  type: "notification",
  source: { kind: "system" },
  outcome: "meh",
  summary: "s",
});
m("notification_kind_number", {
  type: "notification",
  source: { kind: 5 },
  outcome: "completed",
  summary: "s",
});

// Raw JSON text with numbers JSON.stringify can not show.
const rawBase = JSON.stringify({ ...base, type: "dynamic_tool", toolName: "x" }).slice(0, -1);
add(
  "dynamic_tool_raw_numbers",
  `${rawBase},"input":{"a":1.0,"b":-0,"c":1e2,"d":0.1,"e":1.5e-3,"f":123456789.125}}`,
);
add("dynamic_tool_raw_tiny", `${rawBase},"input":1e-7}`);
add("dynamic_tool_raw_huge", `${rawBase},"input":1e21}`);
add("dynamic_tool_raw_bigint", `${rawBase},"input":12345678901234567890}`);
add(
  "dynamic_tool_raw_key_order",
  `${rawBase},"input":{"b":1,"10":2,"a":{"z":0,"2":1},"1":3,"01":4,"4294967295":5,"4294967294":6}}`,
);
const rawAnswer = JSON.stringify({
  ...base,
  type: "user_input_request",
  requestId: "r",
  questions: [],
}).slice(0, -1);
add(
  "user_input_answer_raw_key_order",
  `${rawAnswer},"questionAnswer":{"requestId":"r","questionTextById":{"b":"x","7":"y"},"answers":{"z":1,"0":2},"attachmentsByQuestionId":{"q":[],"5":[]}}}`,
);
add("dynamic_tool_raw_escape", `${rawBase},"input":"\\u00e9\\u2028\\ud83d\\ude00"}`);

const expected: Record<string, string | null> = {};
for (const { name, payload } of cases) {
  const exit = decode(payload);
  if (Exit.isFailure(exit)) {
    expected[name] = null;
    continue;
  }
  const wire = encodeWire(exit.value);
  const json = encodeJson(exit.value);
  if (JSON.stringify(wire) !== JSON.stringify(json)) {
    throw new Error(`wire and json encodes differ for ${name}`);
  }
  // Compact text, so number spelling and key order are compared exactly.
  expected[name] = JSON.stringify(wire);
}
const outDir = process.argv[2] ?? here;
fs.writeFileSync(path.join(outDir, "cases.json"), JSON.stringify(cases, null, 2) + "\n");
fs.writeFileSync(path.join(outDir, "expected.json"), JSON.stringify(expected, null, 2) + "\n");
console.log(
  `${cases.length} cases, ${Object.values(expected).filter((v) => v === null).length} rejected`,
);
