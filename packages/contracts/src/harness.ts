import * as Schema from "effect/Schema";

import { IsoDateTime, TrimmedNonEmptyString } from "./baseSchemas.ts";
import { ProviderDriverKind } from "./providerInstance.ts";

/**
 * How a coding harness showed up on this machine. A VS Code extension is listed even though the
 * agent runs inside VS Code, because it proves the harness is installed and may carry its CLI.
 */
export const HarnessInstallKind = Schema.Literals([
  "cli",
  "vscode-extension",
  "desktop-app",
  "config-folder",
]);
export type HarnessInstallKind = typeof HarnessInstallKind.Type;

export const HarnessInstall = Schema.Struct({
  kind: HarnessInstallKind,
  /** The host that proves it: `VS Code`, `Cursor`, or the executable's file name. */
  host: Schema.optional(TrimmedNonEmptyString),
  /** Absolute path of the executable, app bundle, extension folder, or config folder. */
  path: TrimmedNonEmptyString,
  version: Schema.optional(TrimmedNonEmptyString),
});
export type HarnessInstall = typeof HarnessInstall.Type;

export const HarnessAcpSupport = Schema.Struct({
  /** Executable that starts the ACP server, launched without a shell. */
  command: TrimmedNonEmptyString,
  /** Arguments for that executable; a Windows shim's script comes first. */
  args: Schema.Array(Schema.String),
});
export type HarnessAcpSupport = typeof HarnessAcpSupport.Type;

export const DiscoveredHarness = Schema.Struct({
  /** Catalogue id when known, otherwise the extension's `publisher.name`. */
  id: TrimmedNonEmptyString,
  name: TrimmedNonEmptyString,
  vendor: Schema.optional(TrimmedNonEmptyString),
  /** The driver that can run it here. Absent when no adapter exists yet. */
  driver: Schema.optional(ProviderDriverKind),
  /** Present when the detected CLI speaks ACP and can be connected as a local agent. */
  acp: Schema.optional(HarnessAcpSupport),
  version: Schema.optional(TrimmedNonEmptyString),
  installs: Schema.Array(HarnessInstall),
});
export type DiscoveredHarness = typeof DiscoveredHarness.Type;

export const HarnessDiscoveryInput = Schema.Struct({
  /** Ignore the short cache and look at the disk again. */
  fresh: Schema.optional(Schema.Boolean),
});
export type HarnessDiscoveryInput = typeof HarnessDiscoveryInput.Type;

export const HarnessDiscoveryResult = Schema.Struct({
  harnesses: Schema.Array(DiscoveredHarness),
  scannedAt: IsoDateTime,
  /** Where the scan looked, so the UI can say what was searched. */
  scannedRoots: Schema.Array(TrimmedNonEmptyString),
});
export type HarnessDiscoveryResult = typeof HarnessDiscoveryResult.Type;
