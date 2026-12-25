# terminal.open

What Node's `TerminalManager` answers to `terminal.open`, and what the shell behind it was asked, in 8
cases. `terminal_rpc::tests::opens_as_node_does` repeats the steps in ortresd on the client socket.
The folders of the other terminal methods are written by the same recorder and have the same form.

A case has `steps` and `streams`. A step is one of:

- `call`: a request with its `input`, and the answer as `ok` or `error`. `client` is the connection.
- `stream`: starts `method` as a stream with that name. `leave` ends one.
- `emit`: the shell writes. `exit`: it ends with this code and signal. `file`: an empty file is made.

`pty` is what the step asked of the shell: `spawn` with columns, rows and the variable `GOLDEN`,
`resize`, or `write` with its bytes. `seen` is how many events each stream has had after the step,
and `streams` has the events.

The shell is a fake, so no program runs. The temporary folder, the times and the manager's id are
replaced (`<dir>`, `<time>`, `<id>`).

To record again, save this as `apps/server/src/terminal/golden.record.test.ts`, run it from
`apps/server` with `GOLDEN_OUT` naming the folder to write in, and delete it afterwards:

```ts
import * as NodeServices from "@effect/platform-node/NodeServices";
import { it } from "@effect/vitest";
import { TerminalError } from "@ortres/contracts";
import { SpawnExecutableResolution } from "@ortres/shared/shell";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as Path from "node:path";
import * as ProcessRunner from "../processRunner.ts";
import * as TerminalManager from "./Manager.ts";
import { terminalOutputStream } from "./OutputProtocol.ts";

const one = { threadId: "thread-1", terminalId: "term-1" };
const two = { threadId: "thread-1", terminalId: "term-2" };
const cwd = "<dir>";
const open = (fields = {}) => ({ call: "terminal.open", input: { ...one, cwd, ...fields } });
const call = (method: string, fields = {}, client = "a") => ({
  call: `terminal.${method}`,
  client,
  input: { ...one, ...fields },
});
const attach = (stream: string, fields = {}, client = "a") => ({
  stream,
  method: "terminal.attach",
  client,
  input: { ...one, ...fields },
});
const observe = (stream: string) => ({ stream, method: "terminal.observe", input: one });
const metadata = { stream: "metadata", method: "subscribeTerminalMetadata", input: {} };
const emit = (data: string) => ({ emit: data });
const exit = (exitCode: number, signal: number | null = null) => ({ exit: [exitCode, signal] });

const methods: Record<string, Record<string, any[]>> = {
  "terminal.open": {
    "a new terminal": [open({ cols: 80, rows: 24, env: { GOLDEN: "1" } })],
    "without a size": [open()],
    "in a worktree": [open({ worktreePath: cwd })],
    "a folder that is missing": [open({ cwd: "<dir>/missing" })],
    "a file": [{ file: "file" }, open({ cwd: "<dir>/file" })],
    "a running terminal": [
      open({ cols: 80, rows: 24 }),
      emit("héllo\r\n"),
      open({ cols: 90, rows: 25 }),
    ],
    "after its shell ended": [open(), emit("before"), exit(3, 0), open()],
    "after it was closed": [open(), emit("kept"), call("close"), open()],
  },
  "terminal.attach": {
    "starts, writes, is cleared and ends": [
      attach("first", { cwd, cols: 80, rows: 24 }),
      emit("héllo\r\n"),
      attach("second"),
      call("clear"),
      emit("more"),
      exit(3, 0),
    ],
    "with little history": [
      open(),
      emit("0123456789"),
      attach("bounded", { maxHistoryBytes: 4 }),
    ],
    "an unknown terminal": [attach("unknown")],
    "a folder that is missing": [attach("missing", { cwd: "<dir>/missing" })],
    "an ended terminal": [
      open(),
      exit(0),
      attach("ended", { cwd, restartIfNotRunning: false }),
      attach("restarted", { cwd, restartIfNotRunning: true }),
    ],
    "until it is closed": [open(), attach("closed"), call("close")],
    "through a new shell": [open(), attach("same"), exit(1), open()],
  },
  "terminal.observe": {
    "a running terminal": [
      open(),
      emit("before"),
      observe("observed"),
      emit("after"),
      call("clear"),
      exit(0),
    ],
    "an unknown terminal": [observe("unknown")],
    "until it is closed": [open(), observe("closed"), call("close")],
  },
  "terminal.write": {
    text: [open(), call("write", { data: "écho 😀\r" }), call("write", { data: "a" }, "b")],
    bytes: [open(), call("write", { data: "\u001b[M \u00ff\u0080", binary: true })],
    "the halves of an emoji": [
      open(),
      call("write", { data: "a\ud83d" }),
      call("write", { data: "\ude00b" }),
    ],
    "an unknown terminal": [call("write", { data: "x" })],
    "an ended terminal": [open(), exit(0), call("write", { data: "x" })],
  },
  "terminal.resize": {
    "a terminal nobody shows": [
      open({ cols: 80, rows: 24 }),
      call("resize", { cols: 100, rows: 30 }),
      call("resize", { cols: 100, rows: 30 }),
    ],
    "the smallest of two viewers": [
      attach("wide", { cwd, cols: 120, rows: 40 }),
      attach("narrow", { cols: 80, rows: 50 }, "b"),
      call("resize", { cols: 200, rows: 60 }),
      call("resize", { cols: 90, rows: 20 }, "b"),
      { leave: "narrow" },
    ],
    "an unknown terminal": [call("resize", { cols: 80, rows: 24 })],
    "an ended terminal": [open(), exit(0), call("resize", { cols: 80, rows: 24 })],
  },
  "terminal.clear": {
    "a running terminal": [open(), emit("gone"), attach("shown"), call("clear"), attach("later")],
    "an ended terminal": [open(), emit("gone"), exit(0), call("clear"), observe("later")],
    "an unknown terminal": [call("clear")],
  },
  "terminal.close": {
    "a terminal": [open(), emit("kept"), call("close"), call("write", { data: "x" }), open()],
    "with its history": [open(), emit("gone"), call("close", { deleteHistory: true }), open()],
    "every terminal of a thread": [
      open(),
      open(two),
      { call: "terminal.close", input: { threadId: "thread-1" } },
      call("clear"),
      { call: "terminal.clear", input: two },
    ],
    "an unknown terminal": [call("close")],
  },
  subscribeTerminalMetadata: {
    "from the start": [metadata, open(), exit(3, 0), open(), call("close")],
    "with terminals there": [open(), open({ ...two, worktreePath: cwd }), exit(0), metadata],
  },
};

const settle = Effect.sleep(60);

const record = (steps: any[]) =>
  Effect.gen(function* () {
    const dir = NodeFS.mkdtempSync(Path.join(NodeOS.tmpdir(), "golden-"));
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => NodeFS.rmSync(dir, { recursive: true, force: true, maxRetries: 5 })),
    );
    const real = (value: any): any =>
      JSON.parse(JSON.stringify(value).replaceAll("<dir>", JSON.stringify(dir).slice(1, -1)));
    let pty: any[] = [];
    let latest: any;
    const spawn = (input: any) =>
      Effect.sync(() => {
        pty.push(["spawn", input.cols, input.rows, input.env.GOLDEN ?? null]);
        const data = new Set<any>();
        const exits = new Set<any>();
        latest = { data, exits };
        return {
          pid: 9000,
          write: (text: string | Buffer) => void pty.push(["write", ...Buffer.from(text as string)]),
          resize: (cols: number, rows: number) => void pty.push(["resize", cols, rows]),
          kill: () => {
            for (const listener of [...exits]) listener({ exitCode: 0, signal: null });
          },
          onData: (listener: any) => (data.add(listener), () => void data.delete(listener)),
          onExit: (listener: any) => (exits.add(listener), () => void exits.delete(listener)),
        };
      });
    const manager: any = yield* TerminalManager.makeWithOptions({
      logsDir: Path.join(dir, "logs"),
      ptyAdapter: { spawn },
      shellResolver: () => "fake-shell",
      env: {},
      foregroundProcessGroup: (pid: number) => Effect.succeed(pid),
      subprocessPollIntervalMs: 86_400_000,
      processKillGraceMs: 1,
    } as any).pipe(Effect.provideService(SpawnExecutableResolution, (command) => command));
    const encodeError = (cause: Cause.Cause<any>) =>
      Schema.encodeUnknownEffect(TerminalError)(Cause.squash(cause)).pipe(Effect.orDie);
    // As the handlers in ws.ts.
    const streams: Record<string, (input: any, viewer: string) => Stream.Stream<any, any>> = {
      "terminal.attach": (input, viewer) => manager.attachOutputStream(input, viewer),
      "terminal.observe": (input) =>
        terminalOutputStream(
          (listener: any, registerCleanup: any) =>
            manager.observeStream(input, listener, registerCleanup),
          (listener: any, registerCleanup: any) =>
            manager.resyncStream(input, listener, registerCleanup),
        ) as any,
      subscribeTerminalMetadata: () =>
        Stream.callback<any>((queue) =>
          Effect.acquireRelease(
            manager.subscribeMetadata((event: any) =>
              Queue.offer(queue, event),
            ) as Effect.Effect<() => void>,
            (unsubscribe) => Effect.sync(unsubscribe),
          ),
        ),
    };
    const seen: Record<string, any[]> = {};
    const running: Record<string, Fiber.Fiber<any, any>> = {};
    const scope = yield* Effect.scope;
    const recorded: any[] = [];
    for (const step of steps) {
      pty = [];
      const viewer = `viewer-${step.client ?? "a"}`;
      let answer = {};
      if (step.file) NodeFS.writeFileSync(Path.join(dir, step.file), "");
      if (step.emit !== undefined) for (const listener of latest.data) listener(step.emit);
      if (step.exit) {
        const event = { exitCode: step.exit[0], signal: step.exit[1] };
        for (const listener of [...latest.exits]) listener(event);
      }
      if (step.leave) yield* Fiber.interrupt(running[step.leave]!);
      if (step.stream) {
        const events: any[] = (seen[step.stream] = []);
        running[step.stream] = yield* streams[step.method]!(real(step.input), viewer).pipe(
          Stream.runForEach((event) => Effect.sync(() => void events.push(event))),
          Effect.catchCause((cause) =>
            Effect.flatMap(encodeError(cause), (error) =>
              Effect.sync(() => void events.push({ error })),
            ),
          ),
          Effect.forkIn(scope),
        );
      }
      if (step.call) {
        const method = step.call.slice("terminal.".length);
        const result: Exit.Exit<any, any> = yield* Effect.exit(
          manager[method](real(step.input), viewer),
        );
        answer = Exit.isSuccess(result)
          ? { ok: result.value ?? null }
          : { error: yield* encodeError(result.cause) };
      }
      yield* settle;
      const counts = Object.entries(seen).map(([name, events]) => [name, events.length]);
      recorded.push({ ...step, ...answer, pty, seen: Object.fromEntries(counts) });
    }
    const text = JSON.stringify({ steps: recorded, streams: seen }, null, 1)
      .replaceAll(JSON.stringify(dir).slice(1, -1), "<dir>")
      .replaceAll(/"updatedAt": "[^"]*"/g, '"updatedAt": "<time>"')
      .replaceAll(/"managerId": "[^"]*"/g, '"managerId": "<id>"');
    return JSON.parse(text);
  }).pipe(
    Effect.scoped,
    Effect.provide(ProcessRunner.layer.pipe(Layer.provideMerge(NodeServices.layer))),
  );

it.live(
  "records",
  () =>
    Effect.gen(function* () {
      for (const [method, cases] of Object.entries(methods)) {
        const recorded = [];
        for (const [name, steps] of Object.entries(cases)) {
          recorded.push({ name, ...(yield* record(steps)) });
        }
        const folder = Path.join(process.env.GOLDEN_OUT!, method);
        NodeFS.mkdirSync(folder, { recursive: true });
        const text = JSON.stringify(recorded, null, 1);
        NodeFS.writeFileSync(Path.join(folder, "node.json"), `${text}\n`);
      }
    }) as any,
  60_000,
);
```
