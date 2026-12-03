import type { ProviderAdapterV2TurnInput } from "./ProviderAdapter.ts";

export type AppContextEntry = NonNullable<ProviderAdapterV2TurnInput["appContext"]>[number];

/** Trusted entries are the user's own instructions; the rest is quoted as external input. */
export function formatAppContextEntry(entry: AppContextEntry): string {
  return entry.trusted === true
    ? `<${entry.key}>${entry.text}</${entry.key}>`
    : `<external_${entry.key}>${entry.text}</external_${entry.key}>`;
}

/** Entries whose key and text the agent has not seen yet. Native slash commands carry none. */
export function unsentAppContext(
  appContext: ProviderAdapterV2TurnInput["appContext"],
  seen: ReadonlyMap<string, string> | undefined,
  isNativeSlashCommand: boolean,
): ReadonlyArray<AppContextEntry> {
  if (isNativeSlashCommand || appContext === undefined || appContext.length === 0) return [];
  return appContext.filter((entry) => seen?.get(entry.key) !== entry.text);
}

/** Only trusted entries may join a harness's system instructions; app-written notes may not. */
export function trustedAppContextInstructions(
  appContext: ProviderAdapterV2TurnInput["appContext"],
): string {
  return (appContext ?? [])
    .filter((entry) => entry.trusted === true)
    .map(formatAppContextEntry)
    .join("\n\n");
}
