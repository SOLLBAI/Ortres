import { AcpRegistryDriver, type AcpRegistryDriverEnv } from "@ortres/provider-acp-registry/server";
import { AntigravityDriver, type AntigravityDriverEnv } from "./Drivers/AntigravityDriver.ts";
import { ClaudeDriver, type ClaudeDriverEnv } from "./Drivers/ClaudeDriver.ts";
import { CodexDriver, type CodexDriverEnv } from "./Drivers/CodexDriver.ts";
import { CursorDriver, type CursorDriverEnv } from "@ortres/provider-cursor/server";
import { FxDriver, type FxDriverEnv } from "@ortres/provider-fx/server";
import { GrokDriver, type GrokDriverEnv } from "@ortres/provider-grok/server";
import { OpenCodeDriver, type OpenCodeDriverEnv } from "@ortres/provider-opencode/server";
import { MuseDriver, type MuseDriverEnv } from "@ortres/provider-muse/server";
import { NoNameDriver, type NoNameDriverEnv } from "@ortres/provider-noname/server";
import { OmpDriver, type OmpDriverEnv } from "@ortres/provider-omp/server";
import { PiDriver, type PiDriverEnv } from "@ortres/provider-pi/server";
import type {
  AnyProviderDriver,
  ProviderUsageReaderEnv,
} from "@ortres/provider-core/server/driver";
import { KiroDriver, type KiroDriverEnv } from "@ortres/provider-kiro/server";

export type BuiltInDriversEnv =
  | AcpRegistryDriverEnv
  | AntigravityDriverEnv
  | ClaudeDriverEnv
  | CodexDriverEnv
  | CursorDriverEnv
  | FxDriverEnv
  | GrokDriverEnv
  | KiroDriverEnv
  | OpenCodeDriverEnv
  | NoNameDriverEnv
  | OmpDriverEnv
  | PiDriverEnv
  | MuseDriverEnv;

export const BUILT_IN_DRIVERS: ReadonlyArray<AnyProviderDriver<BuiltInDriversEnv>> = [
  CodexDriver,
  ClaudeDriver,
  CursorDriver,
  GrokDriver,
  FxDriver,
  OpenCodeDriver,
  AntigravityDriver,
  KiroDriver,
  PiDriver,
  OmpDriver,
  NoNameDriver,
  MuseDriver,
  AcpRegistryDriver,
];

export type BuiltInUsageReadersEnv =
  | ProviderUsageReaderEnv<typeof ClaudeDriver>
  | ProviderUsageReaderEnv<typeof CodexDriver>
  | ProviderUsageReaderEnv<typeof GrokDriver>
  | ProviderUsageReaderEnv<typeof OpenCodeDriver>
  | ProviderUsageReaderEnv<typeof AntigravityDriver>
  | ProviderUsageReaderEnv<typeof CursorDriver>
  | ProviderUsageReaderEnv<typeof PiDriver>
  | ProviderUsageReaderEnv<typeof OmpDriver>
  | ProviderUsageReaderEnv<typeof MuseDriver>
  | ProviderUsageReaderEnv<typeof AcpRegistryDriver>;

/** Order matters: aggregation keeps the first duplicate record. */
export const BUILT_IN_USAGE_DRIVERS: ReadonlyArray<
  AnyProviderDriver<BuiltInDriversEnv, BuiltInUsageReadersEnv>
> = [
  ClaudeDriver,
  CodexDriver,
  GrokDriver,
  PiDriver,
  OmpDriver,
  OpenCodeDriver,
  MuseDriver,
  AntigravityDriver,
  CursorDriver,
  AcpRegistryDriver,
];
