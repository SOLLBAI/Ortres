import {
  ProviderDriverKind,
  type ServerProvider,
  type ServerProviderModel,
} from "@ortres/contracts";
import type { OpenCodeRuntimeError } from "./OpenCodeRuntime.ts";
import type * as OpenCodeServerOwner from "./OpenCodeServerOwner.ts";
import type * as Effect from "effect/Effect";

/**
 * What differs when an OpenCode 1.x fork runs behind another driver's instances. Threads and
 * saved model selections carry the driver kind and option ids, so a fork keeps the ones its
 * instances already use.
 */
export interface OpenCodeFlavor {
  readonly driver: ProviderDriverKind;
  readonly name: string;
  readonly optionIds: { readonly variant: string; readonly agent: string };
  /** For a fork that runs a session where it was created, whatever directory a request names. */
  readonly moveSession?: (input: {
    readonly url: string;
    readonly serverPassword?: string;
    readonly sessionID: string;
    readonly directory: string;
  }) => Effect.Effect<void, OpenCodeRuntimeError>;
  /** Runs after the inference gateway's, for each server process Ortres starts. */
  readonly prepareEnvironment?: OpenCodeServerOwner.PrepareEnvironment;
  /** When this changes, an idle server is replaced. */
  readonly environmentKey?: Effect.Effect<string>;
  readonly onSessionError?: (error: { readonly message: string; readonly model: string }) => void;
  readonly present?: (provider: ServerProvider) => ServerProvider;
}

export const OPENCODE_FLAVOR: OpenCodeFlavor = {
  driver: ProviderDriverKind.make("opencode"),
  name: "OpenCode",
  optionIds: { variant: "variant", agent: "agent" },
};

/** Models with the option ids the flavor's saved selections use. */
export function withFlavorOptionIds(
  flavor: OpenCodeFlavor,
  models: ReadonlyArray<ServerProviderModel>,
): ReadonlyArray<ServerProviderModel> {
  if (flavor === OPENCODE_FLAVOR) return models;
  const renamed = new Map([
    [OPENCODE_FLAVOR.optionIds.variant, flavor.optionIds.variant],
    [OPENCODE_FLAVOR.optionIds.agent, flavor.optionIds.agent],
  ]);
  return models.map((model) =>
    model.capabilities?.optionDescriptors === undefined
      ? model
      : {
          ...model,
          capabilities: {
            ...model.capabilities,
            optionDescriptors: model.capabilities.optionDescriptors.map((descriptor) => ({
              ...descriptor,
              id: renamed.get(descriptor.id) ?? descriptor.id,
            })),
          },
        },
  );
}
