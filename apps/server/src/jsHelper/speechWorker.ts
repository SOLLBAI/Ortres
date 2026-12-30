import { createSpeechAudio } from "./audio.ts";

// Inline the small child entry so the packaged CLI does not need a separate worker artifact.
export const entry = `
const createSpeechAudio = ${createSpeechAudio.toString()};
let speech;
let model;
let vadModel;
let vad;
let session;
let stream;
let audio;
let options;
let nativeStreaming;
let useVad;
let scored;
let revision;
let texts;
let heardAudio;
const warnVad = () => console.warn("Silero silence filtering unavailable; preserving raw recording and using bounded ASR chunks.");
const resetAsr = () => {
  if (stream) stream.reset();
  if (session) session.dispose();
  stream = session = undefined;
};
const newAudio = (filterSilence) => createSpeechAudio({
  frameSamples: 512, filterSilence, nativeStreaming,
  longForm: model.supports("long_form"), maxAudioMs: model.capabilities.maxAudioMs,
});
const openAsr = async () => {
  if (nativeStreaming) {
    session = model.createSession();
    stream = await session.stream(options);
  }
};
const begin = async (message, live) => {
  resetAsr();
  options = message.options;
  nativeStreaming = live && model.capabilities.supportsStreaming;
  texts = [];
  scored = revision = 0;
  heardAudio = false;
  useVad = Boolean(message.vadPath) && (message.filterSilence ||
    (!nativeStreaming && !model.supports("long_form")));
  if (useVad) {
    try {
      if (!vadModel) {
        vadModel = await speech.TranscribeModel.load(message.vadPath, { backend: "cpu" });
        if (vadModel.vadInfo.sampleRate !== 16000 || vadModel.vadInfo.frameSamples !== 512)
          throw new Error("Unsupported Silero model frames.");
        vad = vadModel.createVadSession({ nThreads: 1 });
      }
      await vad.streamReset();
    } catch {
      vad?.dispose();
      vadModel?.dispose();
      vad = vadModel = undefined;
      useVad = false;
      warnVad();
    }
  }
  audio = newAudio(useVad && message.filterSilence);
  await openAsr();
};
const transcribe = async (pcm) => {
  try {
    const result = await model.transcribe(pcm, options);
    texts.push(result.text);
  } catch (error) {
    if ((error?.constructor?.name !== "OutputTruncated" &&
         error?.constructor?.name !== "InputTooLong") || pcm.length <= 4000) throw error;
    const middle = Math.floor(pcm.length / 2);
    await transcribe(pcm.subarray(0, middle));
    await transcribe(pcm.subarray(middle));
  }
};
const decode = async (final) => {
  let preview = null;
  for (const pcm of audio.take(final)) {
    if (!pcm.length) continue;
    heardAudio = true;
    if (nativeStreaming) {
      const update = await stream.feed(pcm);
      if (update.committedChanged || update.tentativeChanged) {
        const text = stream.text;
        preview = { committed: text.committed, tentative: text.tentative };
      }
    } else {
      await transcribe(pcm);
      preview = { committed: texts.join(" ").trim(), tentative: "" };
    }
  }
  return preview;
};
const feed = async (pcm, final = false) => {
  if (pcm) audio.append(pcm);
  try {
    if (useVad) {
      if (pcm) {
        const result = await vad.streamFeed(pcm);
        audio.score(result.firstFrame, result.probs);
        if (result.firstFrame + result.probs.length !== Math.floor(audio.samples() / 512))
          throw new Error("Incomplete Silero frames.");
      }
      if (final) {
        const result = await vad.streamFlush();
        audio.score(result.firstFrame, result.probs);
        if (result.firstFrame + result.probs.length !== Math.ceil(audio.samples() / 512))
          throw new Error("Incomplete Silero tail.");
      }
    } else {
      const count = final ? Math.ceil(audio.samples() / 512) : Math.floor(audio.samples() / 512);
      audio.score(scored, new Array(count - scored).fill(1));
      scored = count;
    }
  } catch {
    // Replay on optional VAD failure, including audio it had withheld; ASR errors stay separate.
    const raw = audio.audio();
    useVad = false;
    warnVad();
    resetAsr();
    texts = [];
    heardAudio = false;
    audio = newAudio(false);
    audio.append(raw);
    scored = final ? Math.ceil(raw.length / 512) : Math.floor(raw.length / 512);
    audio.score(0, new Array(scored).fill(1));
    await openAsr();
  }
  return await decode(final);
};
process.on("message", async (message) => {
  try {
    if (message.kind === "load") {
      speech = await loadSpeechModule(message.moduleUrl);
      const { TranscribeModel, getAvailableBackends } = speech;
      const device = message.acceleration.startsWith("gpu:")
        ? getAvailableBackends().find((item) =>
            (item.deviceType === "gpu" || item.deviceType === "igpu") &&
            JSON.stringify([item.kind, item.deviceId ?? item.name]) === message.acceleration.slice(4))
        : undefined;
      if (message.acceleration.startsWith("gpu:") && !device)
        throw new Error("The selected speech GPU is unavailable.");
      model = await TranscribeModel.load(message.path, device ? { device } : { backend: message.acceleration });
      process.send({ type: "t3-speech-reply", ok: true, backend: model.backend,
        languages: model.capabilities.languages,
        supportsStreaming: model.capabilities.supportsStreaming,
        supportsLongForm: model.supports("long_form"),
        supportsTranslation: model.capabilities.supportsTranslate,
        supportsVocabulary: model.supports("vocabulary") });
    } else if (message.kind === "begin") {
      await begin(message, true);
      process.send({ type: "t3-speech-reply", ok: true });
    } else if (message.kind === "feed") {
      const preview = await feed(message.pcm);
      process.send({ type: "t3-speech-reply", ok: true, revision: ++revision, preview });
    } else if (message.kind === "finish") {
      await feed(undefined, true);
      if (nativeStreaming && heardAudio) await stream.finalize();
      const text = nativeStreaming ? (heardAudio ? stream.text.full : "") : texts.join(" ").trim();
      resetAsr();
      audio = undefined;
      process.send({ type: "t3-speech-reply", ok: true, text });
    } else if (message.kind === "reset") {
      resetAsr();
      if (vad) await vad.streamReset();
      audio = undefined;
      process.send({ type: "t3-speech-reply", ok: true });
    } else if (message.kind === "transcribe") {
      await begin(message, false);
      await feed(message.pcm, true);
      const text = texts.join(" ").trim();
      audio = undefined;
      process.send({ type: "t3-speech-reply", ok: true, text });
    }
  } catch (error) {
    process.send({ type: "t3-speech-reply", ok: false,
      error: error instanceof Error ? error.stack ?? error.message : String(error) });
  }
});
// Exit teardown under in-flight native inference segfaults, so terminate without it.
process.on("disconnect", () => process.kill(process.pid, "SIGKILL"));
`;

// transcribe-cpp has an import-only export. Load its disk entry with require so
// Node SEA can reach it, including its native dependencies.
export const loaderEntry = `
  const { createRequire, findPackageJSON } = await import("node:module");
  const { dirname, join } = await import("node:path");
  const loadSpeechModule = async (moduleUrl) => {
    let speech;
    if (moduleUrl) speech = await import(moduleUrl);
    else {
      const packagePath = findPackageJSON("transcribe-cpp", baseUrl);
      if (!packagePath) throw new Error("The native speech package is unavailable.");
      speech = createRequire(packagePath)(join(dirname(packagePath), "dist/index.js"));
    }
    if (process.versions.electron && !process.env.TRANSCRIBE_LIBRARY) {
      const directory = speech.artifactDir();
      const unpacked = directory.replace(/\\.asar([\\\\/])/g, ".asar.unpacked$1");
      // Koffi opens native libraries outside Electron's ASAR-aware filesystem.
      if (unpacked !== directory) process.env.TRANSCRIBE_LIBRARY = join(unpacked,
        process.platform === "win32" ? "transcribe.dll"
          : process.platform === "darwin" ? "libtranscribe.dylib" : "libtranscribe.so");
    }
    return speech;
  };
`;

export const discoveryEntry = `
  const { getAvailableBackends } = await loadSpeechModule(moduleUrl);
  process.send(getAvailableBackends().filter((device) =>
    device.deviceType === "gpu" || device.deviceType === "igpu").map((device) => ({
      id: JSON.stringify([device.kind, device.deviceId ?? device.name]),
      name: device.description || device.name,
    })));
`;

export async function runNativeSpeechWorker(mode: "discover" | "model", moduleUrl?: string) {
  if (!process.send) throw new Error("Speech workers require an IPC channel.");
  const run = new Function(
    "baseUrl",
    "moduleUrl",
    `return (async () => {${loaderEntry}${mode === "discover" ? discoveryEntry : entry}})();`,
  ) as (baseUrl: string, moduleUrl?: string) => Promise<void>;
  await run(import.meta.url, moduleUrl);
}
