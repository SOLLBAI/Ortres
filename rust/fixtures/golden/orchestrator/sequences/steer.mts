import type { Sequence } from "../recording.mts";
import {
  asked,
  attached,
  claude,
  codex,
  create,
  ended,
  finished,
  message,
  on,
  queue,
  running,
  started,
  working,
} from "./helpers.mts";

const refused = { fails: "OrchestratorDispatchError" };
const first = "run:thread:a:ordinal:1";
const second = "run:thread:a:ordinal:2";
const promote = (queuedRunId: string, targetRunId = first, id = "") =>
  on("a", "queued-message.promote-to-steer", { queuedRunId, targetRunId }, id);
const into = (type: string, id: string, fields = {}) =>
  message("a", id, { dispatchMode: { type, targetRunId: first }, ...fields });

export const steers: ReadonlyArray<Sequence> = [
  {
    name: "steers a running turn",
    from: "Orchestrator.ts: Orchestrator.dispatchSteerIntoRun",
    *run(w) {
      yield* started(w, "b");
      yield* running(w, "b");
      const targetRunId = "run:thread:b:ordinal:1";
      const lost = { dispatchMode: { type: "steer_active", targetRunId } };
      yield* w.dispatch(message("b", "no-session", lost), refused);
      yield* started(w, "a");
      yield* w.dispatch(into("steer_active", "early"));
      yield* attached(w, "a");
      yield* running(w, "a");
      yield* w.dispatch(into("steer_active", "steer"));
      yield* w.dispatch(into("steer_active", "command", { text: "/compact" }));
      yield* w.dispatch(message("a", "auto", { deliveryIntent: "auto" }));
      yield* w.dispatch(queue("a", "queued"));
      const { id: queued } = yield* w.run("a", 4);
      yield* w.dispatch(promote(queued));
      yield* w.dispatch(promote(queued, first, "again"), refused);
      yield* w.dispatch(into("restart_active", "restart"));
    },
  },
  {
    name: "steers a provider that keeps its tools running",
    from: "Orchestrator.ts: Orchestrator.appendSteeringMessage",
    *run(w) {
      yield* working(w, "a", { modelSelection: claude });
      yield* w.dispatch(into("steer_active", "steer"));
      yield* w.dispatch(into("restart_active", "restart"));
      yield* w.dispatch(on("a", "thread.stop"));
      yield* w.dispatch(into("steer_active", "late"), refused);
    },
  },
  {
    name: "a promoted message waits until its turn runs",
    from: "Orchestrator.ts: Orchestrator.deliverDeferredSteers",
    *run(w) {
      yield* started(w, "a");
      yield* w.dispatch(queue("a", "queued"));
      yield* w.dispatch(promote(second));
      yield* w.dispatch(on("a", "queued-run.edit", { runId: second, text: "Edited" }));
      yield* attached(w, "a");
      yield* running(w, "a");
    },
  },
  {
    name: "a promoted command starts as its own turn",
    from: "Orchestrator.ts: queued-message.promote-to-steer",
    *run(w) {
      yield* working(w, "a");
      yield* w.dispatch(queue("a", "plain"));
      yield* w.dispatch(queue("a", "command", { text: "/compact" }));
      yield* w.dispatch(promote("run:thread:a:ordinal:3"));
      yield* w.dispatch(queue("a", "fresh", { freshContext: true }));
      yield* w.dispatch(promote("run:thread:a:ordinal:4", first, "fresh"), refused);
      yield* ended(w, "a");
      yield* running(w, "a", 3);
      yield* w.dispatch(promote(second, "run:thread:a:ordinal:3", "skips-compaction"));
    },
  },
  {
    name: "edits a queued message",
    from: "runtimeLayer: edits and removes queued runs",
    *run(w) {
      yield* started(w, "a");
      const attachments = [
        { type: "image", id: "image", name: "a.png", mimeType: "image/png", sizeBytes: 3 },
      ];
      yield* w.dispatch(queue("a", "queued", { attachments }));
      const edit = (id: string, fields: object, runId = second) =>
        on("a", "queued-run.edit", { runId, text: `Text of ${id}`, ...fields }, id);
      yield* w.dispatch(edit("text", {}));
      yield* w.dispatch(edit("model", { modelSelection: claude, attachments: [] }));
      yield* w.dispatch(edit("empty", { text: "  " }), {
        fails: "OrchestratorCommandRejectedError",
      });
      yield* w.dispatch(edit("active", {}, first), { fails: "OrchestratorCommandRejectedError" });
      yield* w.dispatch(edit("goal", { text: "/goal ship it", modelSelection: codex }));
    },
  },
  {
    name: "takes a run's result as data",
    from: "ThreadLaunchService: a run asked for a result stores what its agent submits once it fits the schema",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const outputSchema = { type: "object", properties: { ok: { type: "boolean" } } };
      yield* w.dispatch(message("a", "1", { outputSchema }));
      const submit = (id: string, runId = first) =>
        on("a", "run.output.submit", { runId, value: { ok: true } }, id);
      yield* w.dispatch(submit("first"));
      yield* running(w, "a");
      yield* ended(w, "a");
      yield* w.dispatch(submit("completed"), refused);
      yield* w.dispatch(message("a", "2"));
      yield* w.dispatch(submit("not-asked", second), refused);
    },
  },
  {
    name: "answers questions with a message",
    from: "runtimeLayer: dismisses message-capable questions directly and while settling",
    options: { settings: { providerInstances: { codex: { driver: "codex", enabled: true } } } },
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const respond = (requestId: string, id: string, fields: object) =>
        on("a", "runtime-request.respond", { requestId, ...fields }, id);
      const question = yield* asked(w, "a");
      yield* w.dispatch(respond("none", "missing", { decision: "cancel" }), refused);
      yield* w.dispatch(respond(question, "empty", { answers: {} }), refused);
      yield* w.dispatch(respond(question, "answer", { answers: { choice: "Yes" } }));
      yield* w.dispatch(respond(question, "again", { answers: { choice: "No" } }), refused);
      const dismiss = (requestId: string, id: string) =>
        on("a", "thread.user-input.dismiss", { requestId }, id);
      const second = yield* asked(w, "a", null, { id: "second" });
      yield* w.dispatch(dismiss(second, "dismissed"));
      yield* w.dispatch(dismiss(second, "again"), refused);
      yield* w.dispatch(create("b", { modelSelection: claude }));
      const answers = { choice: "Yes" };
      const disabled = { requestId: yield* asked(w, "b"), answers };
      yield* w.dispatch(on("b", "runtime-request.respond", disabled), refused);
    },
  },
  {
    name: "answers a live approval",
    from: "Orchestrator.control-reads: records approval feedback and targets only its runtime request without dispatching a parent turn",
    *run(w) {
      const run = yield* working(w, "a");
      const { providerSessions } = yield* w.projection("a");
      const responds = {
        type: "live",
        providerSessionId: providerSessions[0].id,
        supportsFeedback: true,
      };
      const respond = (requestId: string, id: string, fields: object) =>
        on("a", "runtime-request.respond", { requestId, ...fields }, id);
      const approval = yield* asked(w, "a", run, { kind: "command", responds });
      yield* w.dispatch(
        respond(approval, "feedback", { decision: "accept", feedback: "Go" }),
        refused,
      );
      yield* w.dispatch(respond(approval, "decline", { decision: "decline", feedback: "Not now" }));
      yield* w.dispatch(on("a", "runtime-request.delivery.fail", { requestId: approval }));
      const question = yield* asked(w, "a", run, { id: "question", responds });
      yield* w.dispatch(on("a", "thread.user-input.dismiss", { requestId: question }), refused);
      yield* w.dispatch(respond(question, "answer", { answers: { choice: ["Yes", "No"] } }));
    },
  },
  {
    name: "a question that waits stops an interrupted run",
    from: "Orchestrator.ts: Orchestrator.dispatchRunInterrupt",
    *run(w) {
      const run = yield* working(w, "a");
      yield* asked(w, "a", run, {
        kind: "command",
        responds: { type: "not_resumable", reason: "Asked by a hook." },
      });
      const { providerSessions } = yield* w.projection("a");
      yield* w.session(providerSessions[0].id, null);
      yield* w.dispatch(
        on("a", "thread.background-work.settle", {
          providerThreadId: run.providerThreadId,
          providerTurnId: "turn:a:1",
        }),
      );
      yield* finished(w, "b");
    },
  },
];
