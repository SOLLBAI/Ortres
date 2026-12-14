// @effect-diagnostics nodeBuiltinImport:off - the digest is synchronous, inside pure snapshot builders
import * as NodeCrypto from "node:crypto";

// Clients only compare workspace ids, across environments too, so they get an unkeyed digest.
// The ChatGPT account or Claude organization id itself goes only to its own provider.
export const providerWorkspaceIdDigest = (id: string): string =>
  NodeCrypto.createHash("sha256").update(`ortres-workspace\0${id}`).digest("hex").slice(0, 32);
