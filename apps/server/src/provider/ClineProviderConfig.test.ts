import * as NodeServices from "@effect/platform-node/NodeServices";
import { expect, it } from "@effect/vitest";
import * as HostProcess from "@t3tools/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";

import { writeClineProvider } from "./ClineProviderConfig.ts";

const writeProvider = (dataDir: string, apiKey = "sk-test") =>
  writeClineProvider({
    apiKey,
    baseUrl: "https://example.invalid/v1",
    model: "test-model",
  }).pipe(
    Effect.provideService(HostProcess.HomeDirectory, dataDir),
    Effect.provideService(HostProcess.Environment, { CLINE_DATA_DIR: dataDir }),
  );

it.effect("writes Cline's OpenAI-compatible provider without dropping other settings", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const dataDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-cline-config-" });
    const { filePath } = yield* writeProvider(dataDir);

    expect(filePath.replaceAll("\\", "/").endsWith("settings/providers.json")).toBe(true);
    const first = yield* fs.readFileString(filePath);
    expect(first).toContain('"provider": "openai-compatible"');
    expect(first).toContain('"apiKey": "sk-test"');
    expect(first).toContain('"baseUrl": "https://example.invalid/v1"');

    yield* fs.writeFileString(
      filePath,
      JSON.stringify({
        version: 2,
        modes: { act: { model: "keep-me" } },
        providers: { other: { settings: { apiKey: "other" } } },
      }),
    );
    yield* writeProvider(dataDir, "sk-next");

    const second = yield* fs.readFileString(filePath);
    expect(second).toContain('"version": 2');
    expect(second).toContain('"keep-me"');
    expect(second).toContain('"other"');
    expect(second).toContain('"apiKey": "sk-next"');
  }).pipe(Effect.provide(NodeServices.layer)),
);

it.effect("writes an OpenRouter provider without a base URL", () =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const dataDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-cline-openrouter-" });
    const { filePath } = yield* writeClineProvider({
      provider: "openrouter",
      apiKey: "sk-or-test",
      model: "openrouter/auto",
    }).pipe(
      Effect.provideService(HostProcess.HomeDirectory, dataDir),
      Effect.provideService(HostProcess.Environment, { CLINE_DATA_DIR: dataDir }),
    );

    const text = yield* fs.readFileString(filePath);
    expect(text).toContain('"provider": "openrouter"');
    expect(text).toContain('"apiKey": "sk-or-test"');
    expect(text).toContain('"lastUsedProvider": "openrouter"');
    expect(text).not.toContain('"baseUrl"');
  }).pipe(Effect.provide(NodeServices.layer)),
);
