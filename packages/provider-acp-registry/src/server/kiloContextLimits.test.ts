import { describe, expect, it } from "@effect/vitest";

import {
  contextWindowFromError,
  KILO_DEFAULT_CONTEXT_TOKENS,
  kiloLimitsConfig,
  kiloModelListingArgs,
  kiloModelsWithoutContextLimit,
  promptErrorText,
} from "./kiloContextLimits.ts";

// The shape `kilo models --verbose` (Kilo 7.10) prints: a key line, then the model's JSON.
const LISTING = [
  "kilo/~anthropic/claude-fable-latest",
  "{",
  '  "id": "~anthropic/claude-fable-latest",',
  '  "limit": {',
  '    "context": 1000000,',
  '    "output": 128000',
  "  }",
  "}",
  "2/meta/muse-ember-1.1",
  "{",
  '  "id": "meta/muse-ember-1.1",',
  '  "limit": {',
  '    "context": 0,',
  '    "output": 0',
  "  },",
  '  "options": {}',
  "}",
  "9/deepseek/deepseek-v4.1-flash-1214-free",
  "{",
  '  "id": "deepseek/deepseek-v4.1-flash-1214-free"',
  "}",
].join("\n");

describe("kiloContextLimits", () => {
  it("lists the models Kilo knows no context window for", () => {
    expect(kiloModelsWithoutContextLimit(LISTING)).toEqual([
      "2/meta/muse-ember-1.1",
      "9/deepseek/deepseek-v4.1-flash-1214-free",
    ]);
  });

  it("reads the window a provider refusal names", () => {
    expect(
      contextWindowFromError(
        "Internal error: The input (1017450 tokens) plus the requested output (32000 tokens) exceeds the model's context window of 1048576 tokens. Reduce the input or the maximum output tokens.",
      ),
    ).toBe(1_048_576);
    expect(contextWindowFromError("This model's maximum context length is 131,072 tokens.")).toBe(
      131_072,
    );
    expect(contextWindowFromError("prompt is too long: 210000 tokens > 200000 maximum")).toBe(
      200_000,
    );
    expect(contextWindowFromError("Rate limit exceeded")).toBeUndefined();
  });

  it("reads the message of an ACP prompt error", () => {
    expect(
      promptErrorText({ errorMessage: "Internal error", data: { details: "context window" } }),
    ).toBe("Internal error\ncontext window");
  });

  it("gives unlisted models a window and lets a learned one win", () => {
    const content = kiloLimitsConfig({
      withoutLimit: ["2/meta/muse-ember-1.1", "9/deepseek/deepseek-v4.1-flash-1214-free"],
      learned: { "2/meta/muse-ember-1.1": 1_048_576, "4/z-ai/glm-5.3": 8_000 },
    });
    expect(JSON.parse(content!)).toEqual({
      provider: {
        "2": {
          models: { "meta/muse-ember-1.1": { limit: { context: 1_048_576, output: 32_000 } } },
        },
        "9": {
          models: {
            "deepseek/deepseek-v4.1-flash-1214-free": {
              limit: { context: KILO_DEFAULT_CONTEXT_TOKENS, output: 32_000 },
            },
          },
        },
        "4": { models: { "z-ai/glm-5.3": { limit: { context: 8_000, output: 2_000 } } } },
      },
    });
    expect(kiloLimitsConfig({ withoutLimit: [], learned: {} })).toBeUndefined();
  });

  it("lists models with the command line that starts Kilo's ACP server", () => {
    expect(kiloModelListingArgs(["acp"])).toEqual(["models", "--verbose"]);
    expect(kiloModelListingArgs(["-y", "@kilocode/cli", "acp"])).toEqual([
      "-y",
      "@kilocode/cli",
      "models",
      "--verbose",
    ]);
    expect(kiloModelListingArgs(["serve"])).toBeUndefined();
  });
});
