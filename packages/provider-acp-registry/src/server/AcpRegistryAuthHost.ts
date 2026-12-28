import type { ProviderAuthController } from "@ortres/provider-core/server/auth";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import type * as Scope from "effect/Scope";

import type * as AcpRegistrySupport from "./AcpRegistrySupport.ts";
import type { AcpRegistryAuthOptions } from "./auth.ts";

/** Optional: keeps the sign-ins of ACP agents outside this process, in place of `makeAcpRegistryAuth`. */
export class AcpRegistryAuthHost extends Context.Service<
  AcpRegistryAuthHost,
  {
    readonly make: (
      options: AcpRegistryAuthOptions,
    ) => Effect.Effect<
      ProviderAuthController,
      never,
      AcpRegistrySupport.AcpRegistryCatalog | Scope.Scope
    >;
  }
>()("@ortres/provider-acp-registry/server/AcpRegistryAuthHost") {}
