import type { ProviderAuthController } from "@ortres/provider-core/server/auth";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import type * as Scope from "effect/Scope";

import type * as AcpRegistrySupport from "./AcpRegistrySupport.ts";
import type { AcpRegistryAuthOptions } from "./auth.ts";

/**
 * Optional: keeps the sign-ins of ACP agents outside this process. It makes `inProcess`, the
 * controller this process has without it, once nobody outside keeps the sign-in.
 */
export class AcpRegistryAuthHost extends Context.Service<
  AcpRegistryAuthHost,
  {
    readonly make: <R>(
      options: AcpRegistryAuthOptions,
      inProcess: Effect.Effect<ProviderAuthController, never, R>,
    ) => Effect.Effect<
      ProviderAuthController,
      never,
      R | AcpRegistrySupport.AcpRegistryCatalog | Scope.Scope
    >;
  }
>()("@ortres/provider-acp-registry/server/AcpRegistryAuthHost") {}
