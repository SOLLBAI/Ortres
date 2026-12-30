/**
 * `ortres-js-helper.mjs`, built by scripts/build-js-helper.ts: hosts the JavaScript SDK of one
 * provider, the engine for speech or the code of the workflows, for an ortresd without Node
 * (rust/crates/ortresd/src/without_node/js_helper.rs), which starts it with the user's own Node.
 */
import * as NodeServices from "@effect/platform-node/NodeServices";

import { ignoreMacosTypeOfServiceEinval } from "./outboundHttp.ts";

async function run(worker: string | undefined): Promise<void> {
  ignoreMacosTypeOfServiceEinval();
  if (worker === "cursor") {
    const { runCursorSdkWorker } = await import("@ortres/provider-cursor/server/worker");
    await runCursorSdkWorker(NodeServices.layer);
  } else if (worker === "muse") {
    const { runMuseSdkWorker } = await import("@ortres/provider-muse/server/worker");
    await runMuseSdkWorker(NodeServices.layer);
  } else if (worker === "workflows") {
    const { runWorkflows } = await import("./jsHelper/workflows.ts");
    await runWorkflows();
  } else if (worker === "speech") {
    const { runSpeechHelper } = await import("./jsHelper/speech.ts");
    await runSpeechHelper(process.argv[3]);
  } else {
    process.stderr.write("Usage: ortres-js-helper.mjs cursor|muse|speech|workflows\n");
    process.exitCode = 2;
  }
}

void run(process.argv[2]);
