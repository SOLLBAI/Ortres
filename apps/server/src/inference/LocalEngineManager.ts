import type {
  LocalEngineError,
  LocalEngineControlInput,
  LocalEngineControlResult,
  LocalEngineGetLogsInput,
  LocalEngineGetLogsResult,
  LocalEngineManageModelInput,
  LocalEngineManageModelResult,
  LocalEngineSaveConfigInput,
  LocalEngineSaveConfigResult,
  LocalEngineUpdateInput,
  LocalEngineUpdateResult,
  LocalEnginesListInput,
  LocalEnginesListResult,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";

export class LocalEngineManager extends Context.Service<
  LocalEngineManager,
  {
    readonly list: (
      input: LocalEnginesListInput,
    ) => Effect.Effect<LocalEnginesListResult, LocalEngineError>;
    readonly control: (
      input: LocalEngineControlInput,
    ) => Effect.Effect<LocalEngineControlResult, LocalEngineError>;
    readonly update: (
      input: LocalEngineUpdateInput,
    ) => Effect.Effect<LocalEngineUpdateResult, LocalEngineError>;
    readonly manageModel: (
      input: LocalEngineManageModelInput,
    ) => Effect.Effect<LocalEngineManageModelResult, LocalEngineError>;
    readonly saveConfig: (
      input: LocalEngineSaveConfigInput,
    ) => Effect.Effect<LocalEngineSaveConfigResult, LocalEngineError>;
    readonly getLogs: (
      input: LocalEngineGetLogsInput,
    ) => Effect.Effect<LocalEngineGetLogsResult, LocalEngineError>;
  }
>()("ortres/inference/LocalEngineManager") {}
