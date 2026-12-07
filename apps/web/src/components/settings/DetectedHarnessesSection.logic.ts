import type { EnvironmentId, ProviderDriverKind, ProviderInstanceConfig } from "@t3tools/contracts";

/**
 * A harness scan belongs to the machine it ran on. When the selected environment changes, drop the
 * previous machine's result, and re-run it if the developer had already asked for a scan.
 */
export function harnessScanOnEnvironmentChange(input: {
  readonly scannedEnvironmentId: EnvironmentId;
  readonly environmentId: EnvironmentId;
  readonly requested: boolean;
}): "keep" | "reset" | "rescan" {
  if (input.scannedEnvironmentId === input.environmentId) return "keep";
  return input.requested ? "rescan" : "reset";
}

/**
 * The instance to save when the user enables a detected harness. An upsert replaces the stored
 * instance wholesale, so everything already saved is carried over; only `enabled` and a missing
 * `binaryPath` change. A binary path the user already set wins over the detected one.
 */
export function enabledHarnessInstance(input: {
  readonly driver: ProviderDriverKind;
  readonly existing: ProviderInstanceConfig | undefined;
  readonly binaryPath: string | undefined;
}): ProviderInstanceConfig {
  const { driver, existing, binaryPath } = input;
  const savedConfig =
    typeof existing?.config === "object" && existing.config !== null
      ? (existing.config as Record<string, unknown>)
      : undefined;
  const hasSavedBinaryPath =
    typeof savedConfig?.binaryPath === "string" && savedConfig.binaryPath.trim() !== "";
  const config =
    binaryPath === undefined || hasSavedBinaryPath ? savedConfig : { ...savedConfig, binaryPath };
  return {
    ...existing,
    driver,
    enabled: true,
    ...(config === undefined ? {} : { config }),
  };
}
