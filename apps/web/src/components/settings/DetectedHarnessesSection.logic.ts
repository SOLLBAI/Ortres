import type { ProviderDriverKind, ProviderInstanceConfig } from "@t3tools/contracts";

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
