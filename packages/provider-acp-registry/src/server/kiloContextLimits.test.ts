import { describe, expect, it } from "@effect/vitest";

import {
  assumedKiloWindows,
  contextWindowFromError,
  KILO_DEFAULT_CONTEXT_TOKENS,
  KILO_MAX_ASSUMED_CONTEXT_TOKENS,
  kiloLimitsConfig,
  kiloModelListingArgs,
  kiloModelWindows,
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
  it("reads each listed model's context window, or that Kilo has none", () => {
    expect([...kiloModelWindows(LISTING)]).toEqual([
      ["kilo/~anthropic/claude-fable-latest", 1_000_000],
      ["2/meta/muse-ember-1.1", undefined],
      ["9/deepseek/deepseek-v4.1-flash-1214-free", undefined],
    ]);
  });

  it("assumes the window another provider lists for the same model", () => {
    const assumed = assumedKiloWindows(
      new Map([
        ["kilo/deepseek/deepseek-v4.1-flash-1214", 1_048_576],
        ["kilo/small/tiny-1", 200_000],
        ["7/small/tiny-1", 64_000],
        ["9/deepseek/deepseek-v4.1-flash-1214-free", undefined],
        ["3/deepseek-v4.1-flash-1214:free", undefined],
        ["9/other/tiny_1", undefined],
        ["9/nobody/knows", undefined],
      ]),
    );
    expect(Object.fromEntries(assumed)).toEqual({
      "9/deepseek/deepseek-v4.1-flash-1214-free": KILO_MAX_ASSUMED_CONTEXT_TOKENS,
      "3/deepseek-v4.1-flash-1214:free": KILO_MAX_ASSUMED_CONTEXT_TOKENS,
      // "tiny_1" reads as "tiny.1", a different version from "tiny-1".
      "9/other/tiny_1": KILO_DEFAULT_CONTEXT_TOKENS,
      "9/nobody/knows": KILO_DEFAULT_CONTEXT_TOKENS,
    });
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
      assumed: new Map([
        ["2/meta/muse-ember-1.1", KILO_DEFAULT_CONTEXT_TOKENS],
        ["9/deepseek/deepseek-v4.1-flash-1214-free", KILO_DEFAULT_CONTEXT_TOKENS],
      ]),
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
    expect(kiloLimitsConfig({ assumed: new Map(), learned: {} })).toBeUndefined();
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
