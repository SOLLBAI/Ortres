// Replays the named Claude fixtures through the real TS adapter, with the replay query runner of
// ClaudeAdapterV2.testkit.ts as the fake CLI, exactly as ClaudeReplayFixtures.integration.test.ts
// does. The logging hook wraps the adapter registry: each Claude session's event stream is tapped,
// and its startTurn/interruptTurn/... calls are logged with their inputs (openSession with the
// session record it built). Output: one line per call
// or event, `<fixture>\t<json>`, in the order the orchestrator consumed them.
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts simple turn_interrupt > out.tsv
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

const src = process.env.ORTRES_SRC!;
const testkit = await import(src + "orchestration-v2/Adapters/ClaudeAdapterV2.testkit.ts");
const fixtures = await import(src + "orchestration-v2/testkit/ProviderReplayFixtures.ts");
const Registry = await import(src + "orchestration-v2/ProviderAdapterRegistry.ts");

const names = process.argv.slice(2);
for (const name of names) {
  const lines: Array<string> = [];
  const tap = (stream: Stream.Stream<unknown, unknown>) =>
    stream.pipe(Stream.tap((event) => Effect.sync(() => lines.push(JSON.stringify(event)))));
  const harness = {
    ...testkit.ClaudeOrchestratorReplayHarness,
    makeProviderAdapterRegistryLayer: (transcript: unknown, options: unknown) =>
      Layer.effect(
        Registry.ProviderAdapterRegistryV2,
        Effect.gen(function* () {
          const inner = yield* Registry.ProviderAdapterRegistryV2;
          return {
            ...inner,
            get: (id: unknown) =>
              inner.get(id).pipe(
                Effect.map((adapter: any) => ({
                  ...adapter,
                  openSession: (input: unknown) =>
                    adapter.openSession(input).pipe(
                      Effect.tap((session: any) =>
                        Effect.sync(() =>
                          lines.push(
                            JSON.stringify({ call: "openSession", input: session.providerSession }),
                          ),
                        ),
                      ),
                      Effect.map((session: any) => ({
                        ...session,
                        events: tap(session.events),
                        ...Object.fromEntries(
                          ["startTurn", "compactThread", "interruptTurn", "steerTurn", "resumeTurn", "respondToRuntimeRequest", "ensureThread", "resumeThread"]
                            .filter((k) => typeof session[k] === "function")
                            .map((k) => [
                              k,
                              (input: unknown) =>
                                Effect.suspend(() => {
                                  lines.push(JSON.stringify({ call: k, input }));
                                  return session[k](input).pipe(
                                    Effect.tap((output: unknown) =>
                                      Effect.sync(() => lines.push(JSON.stringify({ return: k, output: output ?? null }))),
                                    ),
                                  );
                                }),
                            ]),
                        ),
                        ...(session.subscribeEvents === undefined
                          ? {}
                          : {
                              subscribeEvents: session.subscribeEvents.pipe(
                                Effect.map((sub: any) => ({ ...sub, events: tap(sub.events) })),
                              ),
                            }),
                      })),
                    ),
                })),
              ),
          };
        }),
      ).pipe(
        Layer.provide(
          testkit.ClaudeOrchestratorReplayHarness.makeProviderAdapterRegistryLayer(
            transcript,
            options,
          ),
        ),
      ),
  };
  const fixture = fixtures.findReplayFixture(name);
  if (fixture === undefined) throw new Error(`no fixture ${name}`);
  const driver = fixture.providers.find((p: any) => p.driver === "claudeAgent");
  const exit = await Effect.runPromiseExit(
    fixtures.runReplayFixture({
      fixtureName: fixture.name,
      buildInput: fixture.buildInput,
      driver,
      harness,
    }),
  );
  if (exit._tag === "Failure") {
    process.stderr.write(`${name}: ${String(exit.cause)}\n`);
  }
  for (const line of lines) process.stdout.write(`${name}\t${line}\n`);
}
