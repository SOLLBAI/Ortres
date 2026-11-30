import * as HostProcess from "@t3tools/shared/HostProcess";
import * as Clock from "effect/Clock";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

type ClineProviderId = "openai-compatible" | "openrouter";

interface ClineProviderConfigInput {
  readonly provider?: ClineProviderId | undefined;
  readonly apiKey: string;
  readonly baseUrl?: string | undefined;
  readonly configDir?: string | undefined;
  readonly model: string;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const parseObject = (text: string): Record<string, unknown> => {
  try {
    const parsed: unknown = JSON.parse(text);
    return isRecord(parsed) ? parsed : {};
  } catch {
    return {};
  }
};

// Runs outside Effect so a malformed value fails as a plain throw the caller can map.
const serializeJson = (value: unknown): string => `${JSON.stringify(value, null, 2)}\n`;

/**
 * Writes the same provider entry `cline auth -p openai-compatible` writes, preserving the rest of
 * Cline's configuration. Cline reads this file at startup, so a running agent must be reconnected.
 */
export const writeClineProvider = Effect.fn("ClineProviderConfig.write")(function* (
  input: ClineProviderConfigInput,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const home = yield* HostProcess.HomeDirectory;
  const environment = yield* HostProcess.Environment;

  const configDir =
    input.configDir?.trim() || environment.CLINE_DIR?.trim() || path.join(home, ".cline");
  const dataDir = environment.CLINE_DATA_DIR?.trim() || path.join(configDir, "data");
  const filePath = path.join(dataDir, "settings", "providers.json");

  const providerId = input.provider ?? "openai-compatible";
  const baseUrl = input.baseUrl?.trim();
  const existingText = yield* fs.readFileString(filePath).pipe(Effect.orElseSucceed(() => "{}"));
  const existing = parseObject(existingText);
  const providers = isRecord(existing.providers) ? existing.providers : {};

  const next = {
    ...existing,
    version: typeof existing.version === "number" ? existing.version : 1,
    lastUsedProvider: providerId,
    providers: {
      ...providers,
      [providerId]: {
        settings: {
          provider: providerId,
          apiKey: input.apiKey,
          model: input.model,
          ...(baseUrl === undefined || baseUrl.length === 0 ? {} : { baseUrl }),
        },
        updatedAt: DateTime.formatIso(yield* DateTime.now),
        tokenSource: "manual",
      },
    },
  };

  yield* fs.makeDirectory(path.dirname(filePath), { recursive: true });
  const temporaryPath = `${filePath}.${yield* Clock.currentTimeMillis}.tmp`;
  yield* fs.writeFileString(temporaryPath, serializeJson(next));
  yield* fs.rename(temporaryPath, filePath);
  // Cline stores credentials here; keep the file private where the platform supports it.
  yield* fs.chmod(filePath, 0o600).pipe(Effect.ignore);

  return { filePath };
});
