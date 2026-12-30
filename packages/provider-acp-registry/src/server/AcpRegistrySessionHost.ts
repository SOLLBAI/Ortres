import type { ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import type * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import type { ProviderAdapterDriverCreateInput } from "@ortres/provider-core/server/adapterDriver";
import type * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import type * as ProviderHost from "@ortres/provider-core/server/ProviderHost";
import type { ProviderAuthFlowContext } from "@ortres/provider-core/server/providerAuthFlow";
import type { SelfInvocation } from "@ortres/shared/nodeRuntime";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";

import type { AcpRegistrySettings } from "../settings.ts";
import type * as AcpRegistrySupport from "./AcpRegistrySupport.ts";

type Adapter = ProviderAdapter.ProviderAdapterV2["Service"];

/** Runs one sign-in outside this process. `false`: the host did not take it, so the caller does. */
export type AcpRegistryHostedSignIn = (
  methodId: string,
  context: ProviderAuthFlowContext,
) => Effect.Effect<boolean, ProviderSetupError>;

/**
 * Optional: opens the sessions of ACP Registry agents outside this process.
 *
 * @effect-expect-leaking AcpRegistryCatalog | ProviderEventLoggers | ProviderHost
 */
export class AcpRegistrySessionHost extends Context.Service<
  AcpRegistrySessionHost,
  {
    readonly host: (input: {
      /** Runs the agents in this process, for the sessions the host does not take. */
      readonly adapter: Adapter;
      readonly instance: ProviderAdapterDriverCreateInput<AcpRegistrySettings>;
      readonly hostEnvironment: NodeJS.ProcessEnv;
      readonly selfInvocation: SelfInvocation;
      /** The agent's name for `AcpRegistryRuntimeCoordinator.withForegroundStartup`. */
      readonly startupKey: string;
    }) => Effect.Effect<
      Adapter,
      never,
      | AcpRegistrySupport.AcpRegistryCatalog
      | ProviderEventLoggers.ProviderEventLoggers
      | ProviderHost.ProviderHost
    >;
    /** Signs the instance's agent in where the host runs its sessions. */
    readonly signIn?: (input: {
      readonly instanceId: ProviderInstanceId;
      readonly settings: AcpRegistrySettings;
      /** This process's, merged with the instance's. */
      readonly environment: NodeJS.ProcessEnv;
      readonly selfInvocation: SelfInvocation;
    }) => Effect.Effect<
      AcpRegistryHostedSignIn,
      never,
      | AcpRegistrySupport.AcpRegistryCatalog
      | ProviderEventLoggers.ProviderEventLoggers
      | ProviderHost.ProviderHost
    >;
  }
>()("@ortres/provider-acp-registry/server/AcpRegistrySessionHost") {}
