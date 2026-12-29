import * as Context from "effect/Context";
import type * as SecureRandom from "effect/crypto/SecureRandom";
import type * as Effect from "effect/Effect";
import type * as Scope from "effect/Scope";

import type { CursorAuth, CursorAuthOptions } from "./auth.ts";

export { loginFailurePrefix, makeCursorAuth, SIGN_IN_CHANGING } from "./auth.ts";
export type { CursorAuth, CursorAuthOptions } from "./auth.ts";
export { loadCursorSdk } from "./sdk.ts";

/** A server that has another process keep this sign-in provides it. */
export class CursorAuthHost extends Context.Service<
  CursorAuthHost,
  {
    readonly make: (
      options: CursorAuthOptions,
    ) => Effect.Effect<CursorAuth, never, Scope.Scope | SecureRandom.SecureRandom>;
  }
>()("@ortres/provider-cursor/server/CursorAuthHost") {}
