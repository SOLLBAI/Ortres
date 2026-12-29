// Context tags are runtime singletons; drivers need multiple instances.
import type {
  ProviderConsumeResetCreditOutcome,
  AcpRegistryListSessionsResult,
  AcpRegistryListProvidersResult,
  AcpRegistryOperationError,
  AcpRegistrySetProviderInput,
  InferenceServerId,
  ProviderDriverKind,
  ResolvedProviderInstanceEnvironment,
  ProviderInstanceId,
  ProviderSetupError,
  ServerProvider,
  ServerProviderWorkspaceSnapshot,
} from "@ortres/contracts";
import type * as Effect from "effect/Effect";
import type * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import type * as Stream from "effect/Stream";

import type * as ProviderAdapter from "./ProviderAdapter.ts";
import type { ProviderAuthController } from "./auth.ts";
import type { ProviderDriverError } from "./errors.ts";
import type { ManagedServerProvider } from "./snapshot.ts";
import type { ProviderTextGeneration } from "./textGeneration.ts";
import type { ProviderUsageReader } from "./usage.ts";

export interface ProviderDriverMetadata {
  readonly displayName: string;
  /** Defaults to true; false rejects multiple instances of a global resource. */
  readonly supportsMultipleInstances?: boolean;
  readonly hasDefaultInstance?: boolean;
}

export type ProviderWorkspaceSnapshot = ServerProvider &
  Pick<ServerProviderWorkspaceSnapshot, "slashCommandsPending" | "optionDescriptors"> & {
    /** Set only when the directory's catalog differs from the machine snapshot's. */
    readonly workspaceModels?: ServerProviderWorkspaceSnapshot["models"];
    /** The directory's catalog could not be read, so keep the models found before. */
    readonly workspaceModelsPending?: boolean;
  };

/**
 * What it takes to send one reset credit claim, for a claim another process sends. Never logged:
 * a Codex environment can hold secrets.
 */
export type ResetCreditClaim =
  | {
      readonly driver: "claudeAgent";
      /** Claims on one login are serialised and share an idempotency key. */
      readonly accountKey: string;
      readonly configDir: string;
      readonly accountConfigPath: string;
      readonly version: string;
      readonly grantId: string;
    }
  | {
      readonly driver: "codex";
      readonly accountKey: string;
      readonly binaryPath: string;
      readonly homePath: string;
      readonly launchArgs: string;
      readonly environment: Readonly<Record<string, string>>;
    };

/** The parts of `consumeResetCredit` around the claim. */
export interface ProviderResetCredit {
  /** Null when there is no credit to redeem. */
  readonly claim: (creditId: string | undefined) => Effect.Effect<ResetCreditClaim | null>;
  /** Re-reads the limits after the claim was answered. */
  readonly confirm: (
    outcome: ProviderConsumeResetCreditOutcome,
  ) => Effect.Effect<void, ProviderDriverError>;
}

export interface ProviderInstance {
  readonly instanceId: ProviderInstanceId;
  readonly driverKind: ProviderDriverKind;
  readonly continuationIdentity: ProviderContinuationIdentity;
  readonly displayName: string | undefined;
  readonly accentColor?: string | undefined;
  readonly enabled: boolean;
  readonly snapshot: ManagedServerProvider;
  readonly snapshotForCwd?: (
    cwd: string,
  ) => Effect.Effect<ProviderWorkspaceSnapshot, ProviderDriverError>;
  /**
   * Cwds whose workspace skills or models may have changed. The registry rescans only cwds already
   * requested. The stream must end when the instance is torn down.
   */
  readonly workspaceRescans?: Stream.Stream<string>;
  readonly refreshModels?: () => Effect.Effect<void, ProviderDriverError>;
  readonly invalidateCaches?: Effect.Effect<void>;
  /** Moves a long-lived service onto a newly updated binary before its version is read back. */
  readonly afterUpdate?: Effect.Effect<void, ProviderDriverError>;
  readonly consumeResetCredit?: (
    creditId: string | undefined,
  ) => Effect.Effect<ProviderConsumeResetCreditOutcome, ProviderDriverError>;
  readonly resetCredit?: ProviderResetCredit;
  readonly orchestrationAdapter: ProviderAdapter.ProviderAdapterV2["Service"];
  readonly textGeneration: ProviderTextGeneration;
  readonly auth?: ProviderAuthController;
  /**
   * What a session of an instance whose sign-in Ortres manages starts with, for sessions that
   * ortresd runs. It leases the runtime for as long as the scope lives.
   */
  readonly managedRuntime?: Effect.Effect<
    {
      readonly binaryPath: string;
      readonly homePath: string;
      readonly launchArgs: string;
      readonly environment: NodeJS.ProcessEnv;
      /** Changes with the signed-in account. */
      readonly revision: string;
    },
    ProviderSetupError,
    Scope.Scope
  >;
  /** What the Claude sessions that ortresd runs share with this instance's status checks. */
  readonly claudeSessions?: {
    /** The driver's model catalog, and the model whose weekly limit overage usage counts on. */
    readonly catalog: Effect.Effect<{
      readonly models: ReadonlyArray<unknown>;
      readonly overageIncluded: string | undefined;
    }>;
    /** The model ids Claude Code reported, where they hold in `cwd`. */
    readonly reportedModels: (
      cwd: string | null,
    ) => Effect.Effect<
      ReadonlyArray<{ readonly value: string; readonly resolvedModel?: string | undefined }>
    >;
    /** A session started in `cwd`, so its workspace may have changed. */
    readonly started: (cwd: string) => Effect.Effect<void>;
  };
  /** What the Cursor sessions that ortresd runs need of this instance. */
  readonly cursorSessions?: {
    /** The models of the last status check that listed any, for Ortres and as the SDK has them. */
    readonly catalog: () => {
      readonly models: ReadonlyArray<unknown>;
      readonly sdkModels: ReadonlyArray<unknown>;
    };
    readonly apiKey: Effect.Effect<string, ProviderSetupError>;
  };
  /** What the Antigravity sessions that ortresd runs share with this instance's status checks. */
  readonly antigravitySessions?: {
    /** What a sign-in starts the agent with, so that a session uses the same account. */
    readonly launch: {
      readonly instanceId: ProviderInstanceId;
      readonly stateDir: string;
      readonly authMethod: string;
      readonly apiKey: string;
      readonly gcpProject: string;
      readonly gcpLocation: string;
      readonly binaryPath: string;
      readonly environment: NodeJS.ProcessEnv;
      readonly executablePath: string;
      readonly isExecutable: boolean;
    };
    /** Why no process may start now, as while a sign-in changes. */
    readonly processRefusal: Effect.Effect<Pick<ProviderSetupError, "operation" | "detail"> | null>;
    /** The default chat model of the driver's model catalog. */
    readonly defaultChatModel: Effect.Effect<string | undefined>;
    readonly supportsNativeGoals: Effect.Effect<boolean>;
    /** A session started with these setup results, in `cwd`. */
    readonly started: (started: unknown, cwd: string) => Effect.Effect<void>;
    /** The agent reported these model or mode options. */
    readonly configOptionsUpdated: (configOptions: ReadonlyArray<unknown>) => Effect.Effect<void>;
    /** The agent reported these commands, in `cwd`. */
    readonly availableCommandsUpdated: (
      commands: ReadonlyArray<unknown>,
      cwd: string,
    ) => Effect.Effect<void>;
    /** The agent asked to sign in again. */
    readonly authRequired: Effect.Effect<void>;
  };
  /** What the driver made it from, for ortresd to run its sessions. It can hold secrets. */
  readonly launch?: Pick<
    ProviderDriverCreateInput<unknown>,
    "environment" | "config" | "inferenceServerId"
  >;
  readonly acpSessionManagement?: {
    /** How to start the instance's agent for one operation that ortresd runs. */
    readonly agent: (cwd: string) => Effect.Effect<
      {
        readonly spawn: {
          readonly command: string;
          readonly args: ReadonlyArray<string>;
          readonly cwd?: string;
          readonly env?: NodeJS.ProcessEnv;
          readonly extendEnv?: boolean;
          readonly shell?: false;
        };
        readonly authMethodId?: string;
      },
      AcpRegistryOperationError,
      Scope.Scope
    >;
    /** ortresd changed one of the agent's providers, as `setProvider` would have. */
    readonly providersChanged: Effect.Effect<void>;
    readonly listSessions: (input: {
      readonly cwd: string;
      readonly cursor?: string;
    }) => Effect.Effect<AcpRegistryListSessionsResult, AcpRegistryOperationError>;
    readonly logout: (cwd: string) => Effect.Effect<void, AcpRegistryOperationError>;
    readonly deleteSession: (input: {
      readonly cwd: string;
      readonly sessionId: string;
    }) => Effect.Effect<void, AcpRegistryOperationError>;
    readonly listProviders: (
      cwd: string,
    ) => Effect.Effect<AcpRegistryListProvidersResult, AcpRegistryOperationError>;
    readonly setProvider: (
      input: Omit<AcpRegistrySetProviderInput, "instanceId" | "projectId"> & {
        readonly cwd: string;
      },
    ) => Effect.Effect<void, AcpRegistryOperationError>;
    readonly disableProvider: (input: {
      readonly cwd: string;
      readonly providerId: string;
    }) => Effect.Effect<void, AcpRegistryOperationError>;
  };
}

export interface ProviderContinuationIdentity {
  readonly driverKind: ProviderDriverKind;
  readonly continuationKey: string;
}

export function defaultProviderContinuationIdentity(input: {
  readonly driverKind: ProviderDriverKind;
  readonly instanceId: ProviderInstanceId;
}): ProviderContinuationIdentity {
  return {
    driverKind: input.driverKind,
    continuationKey: `${input.driverKind}:instance:${input.instanceId}`,
  };
}

export interface ProviderDriverCreateInput<Config> {
  readonly instanceId: ProviderInstanceId;
  readonly displayName: string | undefined;
  readonly accentColor?: string | undefined;
  readonly environment: ResolvedProviderInstanceEnvironment;
  readonly enabled: boolean;
  readonly config: Config;
  /** The enabled inference server this instance is linked to; unset when unlinked or disabled. */
  readonly inferenceServerId?: InferenceServerId | undefined;
}

/** create calls with different instanceId/config must share no mutable state. */
export interface ProviderDriver<Config, R = never, UsageR = never> {
  readonly driverKind: ProviderDriverKind;
  readonly metadata: ProviderDriverMetadata;
  // Codec keeps DecodingServices = never; Schema would widen it through AnyProviderDriver.
  readonly configSchema: Schema.Codec<Config, unknown>;
  readonly defaultConfig: () => Config;
  /** Failures become unavailable snapshots; never throw defects. */
  readonly create: (
    input: ProviderDriverCreateInput<Config>,
  ) => Effect.Effect<ProviderInstance, ProviderDriverError, R | Scope.Scope>;
  readonly usage?: ProviderUsageReader<Config, UsageR>;
}

export type AnyProviderDriver<R = never, UsageR = unknown> = ProviderDriver<any, R, UsageR>;

export type ProviderUsageReaderEnv<Driver> =
  Driver extends ProviderDriver<any, any, infer UsageR> ? UsageR : never;
