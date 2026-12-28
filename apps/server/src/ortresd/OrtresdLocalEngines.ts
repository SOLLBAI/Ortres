import {
  InferenceServerConfig,
  InferenceServerId,
  LocalEngineError,
  type LocalEngineKind,
  type LocalEnginesListInput,
} from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import * as LocalEngineManager from "../inference/LocalEngineManager.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdTables from "./OrtresdTables.ts";

/** What `fixPath` may change in this process, which ortresd does not see: where engines are found. */
const REPAIRED_VARIABLES = [
  "PATH",
  "JAVA_HOME",
  "__MISE_DIFF",
  "FNM_DIR",
  "FNM_MULTISHELL_PATH",
] as const;

const withoutTrailingSlash = (url: string) => url.replace(/\/+$/, "");

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Union([
    Schema.Struct({ op: Schema.Literal("get") }),
    Schema.Struct({ op: Schema.Literal("enable"), id: InferenceServerId }),
    Schema.Struct({
      op: Schema.Literal("add"),
      id: InferenceServerId,
      server: InferenceServerConfig,
    }),
  ]),
);

/** For ortresd's `localEngines.*`: the settings the engines need. No key leaves this server. */
export const makeHandlers = Effect.gen(function* () {
  const settings = yield* Settings.ServerSettingsService;
  const environment = yield* HostProcess.Environment;
  return {
    localEngineSettings: Effect.fn("OrtresdLocalEngines.localEngineSettings")(function* (
      payload: unknown,
    ) {
      const request = yield* decodeRequest(payload).pipe(Effect.orDie);
      if (request.op === "add") {
        const { inferenceServers: known } = yield* settings.getSettings.pipe(Effect.orDie);
        const address = withoutTrailingSlash(request.server.baseUrl);
        // It appeared after ortresd looked, perhaps with a key that must not be replaced.
        if (Object.values(known).some(({ baseUrl }) => withoutTrailingSlash(baseUrl) === address)) {
          return null;
        }
        yield* settings
          .updateSettings({ inferenceServers: { [request.id]: request.server } })
          .pipe(Effect.orDie);
        return null;
      }
      const current = yield* settings.getSettings.pipe(Effect.option);
      const servers = Option.isSome(current) ? current.value.inferenceServers : null;
      if (request.op === "enable") {
        const server = servers?.[request.id];
        if (server !== undefined) {
          yield* settings
            .updateSettings({ inferenceServers: { [request.id]: { ...server, enabled: true } } })
            .pipe(Effect.orDie);
        }
        return null;
      }
      return {
        environment: Object.fromEntries(
          REPAIRED_VARIABLES.flatMap((name) => {
            const value = environment[name];
            return value === undefined ? [] : [[name, value]];
          }),
        ),
        // Null when the settings cannot be read, which is not the same as no servers.
        inferenceServers:
          servers === null
            ? null
            : Object.entries(servers).map(([id, { baseUrl, enabled }]) => ({
                id,
                baseUrl,
                enabled,
              })),
      };
    }),
  };
});

/** Past the 5 minutes a model pull may take. */
const ANSWER_TIMEOUT = Duration.minutes(6);
const isLocalEngineError = Schema.is(LocalEngineError);

/**
 * `LocalEngineManager` in ortresd, whose children the engines are and which alone writes their
 * saved configurations. A request it does not answer fails: a manager here would not know its
 * engines.
 */
export const layerManagerProxy = Layer.effect(
  LocalEngineManager.LocalEngineManager,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const pass =
      <Input extends { readonly kind?: LocalEngineKind }, A, E>(
        there: (input: Input) => Effect.Effect<A, E>,
      ) =>
      (input: Input): Effect.Effect<A, LocalEngineError> =>
        there(OrtresdTables.wireInput(input)).pipe(
          Effect.timeout(ANSWER_TIMEOUT),
          Effect.catchCause((cause) => {
            const error = Cause.findErrorOption(cause);
            if (Option.isSome(error) && isLocalEngineError(error.value)) {
              return Effect.fail(error.value);
            }
            return Effect.logWarning("ortresd did not answer for the local engines", {
              cause,
            }).pipe(
              Effect.andThen(
                new LocalEngineError({
                  message: "The local engines did not answer. Try again.",
                  ...(input.kind === undefined ? {} : { kind: input.kind }),
                }),
              ),
            );
          }),
        );
    return LocalEngineManager.LocalEngineManager.of({
      list: pass((input: LocalEnginesListInput & { readonly kind?: never }) =>
        ortresd["internal.localEngines.list"](input),
      ),
      control: pass((input) => ortresd["internal.localEngines.control"](input)),
      update: pass((input) => ortresd["internal.localEngines.update"](input)),
      manageModel: pass((input) => ortresd["internal.localEngines.manageModel"](input)),
      saveConfig: pass((input) => ortresd["internal.localEngines.saveConfig"](input)),
      getLogs: pass((input) => ortresd["internal.localEngines.getLogs"](input)),
    });
  }),
);

const noEngines = () =>
  new LocalEngineError({
    message: "Local engines need Ortres's Rust server, which is not running here.",
  });

const layerUnavailable = Layer.succeed(LocalEngineManager.LocalEngineManager, {
  list: noEngines,
  control: noEngines,
  update: noEngines,
  manageModel: noEngines,
  saveConfig: noEngines,
  getLogs: noEngines,
});

/** The engines in ortresd, which alone can run them; unavailable when it did not start this server. */
export const layerManager = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => layerUnavailable,
      onSome: () => layerManagerProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);
