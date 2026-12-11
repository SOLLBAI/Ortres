import type { EnvironmentId, ProviderDriverKind, ProviderInstanceConfig } from "@ortres/contracts";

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

/** The executable a saved provider instance launches: a driver's `binaryPath` or ACP's `commandPath`. */
export function savedExecutablePath(
  instance: ProviderInstanceConfig | undefined,
): string | undefined {
  const config =
    typeof instance?.config === "object" && instance.config !== null
      ? (instance.config as Record<string, unknown>)
      : undefined;
  for (const key of ["binaryPath", "commandPath"] as const) {
    const value = config?.[key];
    if (typeof value === "string" && value.trim() !== "") return value.trim();
  }
  return undefined;
}

const normalizedPath = (value: string) => value.replaceAll("\\", "/").toLowerCase();

/**
 * Whether a connected or enabled harness still has its program, as far as this scan can tell. A
 * saved bare command (`kilo`) relies on PATH, so it is fine while the scan found the harness. A
 * saved full path the scan did not see is "moved" when the scan found it elsewhere, so the user can
 * switch to that, and "missing" when the scan found no program at all.
 */
export function harnessExecutableState(input: {
  readonly savedPath: string | undefined;
  readonly scannedPaths: ReadonlyArray<string>;
}): "ok" | "moved" | "missing" {
  const { savedPath, scannedPaths } = input;
  if (savedPath === undefined) return scannedPaths.length > 0 ? "ok" : "missing";
  const isBareCommand = !savedPath.includes("/") && !savedPath.includes("\\");
  if (isBareCommand) return scannedPaths.length > 0 ? "ok" : "missing";
  const saved = normalizedPath(savedPath);
  if (scannedPaths.some((scanned) => normalizedPath(scanned) === saved)) return "ok";
  return scannedPaths.length > 0 ? "moved" : "missing";
}

/** The instance to save when the user picks the executable themselves: their path always wins. */
export function chosenExecutableInstance(input: {
  readonly driver: ProviderDriverKind;
  readonly existing: ProviderInstanceConfig | undefined;
  readonly binaryPath: string;
}): ProviderInstanceConfig {
  const savedConfig =
    typeof input.existing?.config === "object" && input.existing.config !== null
      ? (input.existing.config as Record<string, unknown>)
      : {};
  return {
    ...input.existing,
    driver: input.driver,
    enabled: true,
    config: { ...savedConfig, binaryPath: input.binaryPath.trim() },
  };
}

const HIDDEN_HARNESSES_KEY = "ortres.settings.hiddenHarnesses";

/** Harness ids the user hid from the detected list on this device. */
export function readHiddenHarnesses(
  storage: Pick<Storage, "getItem"> | undefined,
): ReadonlySet<string> {
  try {
    const raw = storage?.getItem(HIDDEN_HARNESSES_KEY);
    const parsed: unknown = raw == null ? [] : JSON.parse(raw);
    return new Set(Array.isArray(parsed) ? parsed.filter((id) => typeof id === "string") : []);
  } catch {
    return new Set();
  }
}

export function writeHiddenHarnesses(
  storage: Pick<Storage, "setItem"> | undefined,
  hidden: ReadonlySet<string>,
): void {
  try {
    storage?.setItem(HIDDEN_HARNESSES_KEY, JSON.stringify([...hidden]));
  } catch {
    // Storage full or blocked: the row just shows again next visit.
  }
}
