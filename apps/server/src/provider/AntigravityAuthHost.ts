import type { ProviderInstanceId } from "@ortres/contracts";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import type * as Scope from "effect/Scope";

import type { AntigravityAuth } from "./AntigravityAuth.ts";
import type { AntigravityAuthConfig } from "./antigravityAuthSupport.ts";

export interface AntigravityAuthHostOptions {
  readonly instanceId: ProviderInstanceId;
  readonly stateDir: string;
  readonly auth: AntigravityAuthConfig;
  readonly binaryPath: string;
  readonly environment: NodeJS.ProcessEnv;
  /** What this server runs, which the browser helper of the profile needs. */
  readonly executablePath: string;
  readonly isExecutable: boolean;
  /** Reads what a sign-in or sign-out elsewhere left of the account. */
  readonly onChanged: (authenticated: boolean) => Effect.Effect<void>;
}

/** Here when another process runs the sign-in of Antigravity for this server. */
export class AntigravityAuthHost extends Context.Service<
  AntigravityAuthHost,
  {
    readonly make: <R>(
      options: AntigravityAuthHostOptions,
      inProcess: Effect.Effect<AntigravityAuth, never, R>,
    ) => Effect.Effect<AntigravityAuth, never, R | Scope.Scope>;
  }
>()("ortres/provider/AntigravityAuthHost") {}
