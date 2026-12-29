import type { InferenceApiProtocol, ProviderInstanceId, ThreadId } from "@ortres/contracts";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import type * as Scope from "effect/Scope";

import type { InferenceGatewayCredential } from "./mcpSession.ts";

export interface ManagedInferenceModel {
  readonly id: string;
  /** The window the server enforces, when it reports one. */
  readonly contextWindow?: number;
  readonly maxOutputTokens?: number;
  readonly reasoningEfforts?: ReadonlyArray<string>;
  /**
   * Whether the model reads images, as its engine reports or T3 checked; absent when unknown.
   * Harnesses send images unless it is false, so an unknown model refuses them visibly instead
   * of the harness dropping them unseen.
   */
  readonly images?: boolean;
}

/** A linked server whose route for a harness's protocol T3's gateway can carry. */
export interface ManagedInferenceServer {
  readonly serverId: string;
  readonly displayName: string;
  readonly models: ReadonlyArray<ManagedInferenceModel>;
}

/** Why a linked server is or is not managed for a harness; the reason is user-facing text. */
export type ManagedServerResolution =
  | { readonly managed: true; readonly server: ManagedInferenceServer }
  | {
      readonly managed: false;
      readonly reason: string;
      /** The instance still counts as local, so it must wait rather than run on its own setup. */
      readonly local?: boolean;
    };

export interface ManagedServerCredential {
  readonly server: ManagedInferenceServer;
  readonly credential: InferenceGatewayCredential;
}

export type HarnessSessionThread = (
  harnessSessionId: string,
) => ThreadId | undefined | Effect.Effect<ThreadId | undefined>;

/**
 * How harnesses reach a linked inference server through T3's gateway. Each asks for the protocol
 * it speaks. Thread sessions take their credential from their MCP session config; discovery and
 * text generation borrow a background one, and a shared harness process holds an instance one.
 */
export class InferenceGatewayAccess extends Context.Service<
  InferenceGatewayAccess,
  {
    /** Undefined when the instance is not linked to a server. */
    readonly resolve: (
      instanceId: ProviderInstanceId,
      protocol: InferenceApiProtocol,
    ) => Effect.Effect<ManagedServerResolution | undefined>;
    /** Undefined unless the linked server is enabled, ready, and serves the protocol. */
    readonly managedServer: (
      instanceId: ProviderInstanceId,
      protocol: InferenceApiProtocol,
    ) => Effect.Effect<ManagedInferenceServer | undefined>;
    /** A short-lived credential for the instance's managed server, revoked with the scope. */
    readonly backgroundCredential: (
      instanceId: ProviderInstanceId,
      protocol: InferenceApiProtocol,
    ) => Effect.Effect<ManagedServerCredential | undefined, never, Scope.Scope>;
    /**
     * For a harness process that serves many threads: attributed to the instance, counted as
     * chat, and valid until the scope (the process) closes.
     */
    readonly instanceCredential: (
      instanceId: ProviderInstanceId,
      protocol: InferenceApiProtocol,
    ) => Effect.Effect<ManagedServerCredential | undefined, never, Scope.Scope>;
    /**
     * Lets the instance's shared harness name the thread behind a request: the gateway asks
     * `threadOf` with the harness session id the request carries, until the scope closes. It
     * answers an effect when another process runs the harness.
     */
    readonly attributeSessions: (
      instanceId: ProviderInstanceId,
      threadOf: HarnessSessionThread,
    ) => Effect.Effect<void, never, Scope.Scope>;
  }
>()("@ortres/provider-core/server/inferenceGateway/InferenceGatewayAccess") {}
