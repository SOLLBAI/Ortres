// @effect-diagnostics nodeBuiltinImport:off -- a program on its own, without Effect services.
import * as NodeReadline from "node:readline";

import { runNativeSpeechWorker } from "./speechWorker.ts";

function engineUrl(): string | undefined {
  try {
    return import.meta.resolve("transcribe-cpp");
  } catch {
    // The worker looks for it once more, and says that it is missing.
    return undefined;
  }
}

/**
 * The speech worker for a parent that is not Node: each message is a line of JSON on stdin or
 * stdout, with samples as base64. The worker ends with its stdin.
 */
export async function runSpeechHelper(mode: string | undefined): Promise<void> {
  const moduleUrl = engineUrl();
  process.send = (message: unknown) => process.stdout.write(`${JSON.stringify(message)}\n`);
  if (mode === "discover") return runNativeSpeechWorker("discover", moduleUrl);
  await runNativeSpeechWorker("model");
  const lines = NodeReadline.createInterface({ input: process.stdin });
  lines.on("line", (line) => {
    const { pcm, ...message } = JSON.parse(line) as { readonly pcm?: string };
    const samples =
      pcm === undefined
        ? undefined
        : new Float32Array(Uint8Array.from(Buffer.from(pcm, "base64")).buffer);
    process.emit("message", { moduleUrl, ...message, pcm: samples }, undefined);
  });
  lines.on("close", () => process.emit("disconnect"));
}
