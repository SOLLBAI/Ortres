/** The measuring half of `fleet-metrics --ui`: the built client in headless Chromium. */
// @effect-diagnostics nodeBuiltinImport:off - asks the OS for a process's private memory.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeTimersPromises from "node:timers/promises";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { chromium } from "playwright-core";

export class FleetUiError extends Schema.TaggedError<FleetUiError>()("FleetUiError", {
  message: Schema.String,
}) {}

const SAMPLES = 10;
const SAMPLE_MS = 2000;

const mb = (bytes: number) => Math.round(bytes / 1048576);

/**
 * Memory only this process holds, in bytes: RSS also counts the shared code of Node and
 * Chromium. macOS `footprint` (Activity Monitor's figure) or Linux private pages.
 */
function privateBytes(pid: number): number {
  const [text, pattern, unit] = NodeFS.existsSync("/proc")
    ? [
        NodeFS.readFileSync(`/proc/${pid}/smaps_rollup`, "utf8"),
        /^(?:Private_Clean|Private_Dirty|SwapPss):\s+(\d+) kB/gm,
        1024,
      ]
    : [
        NodeChildProcess.execFileSync("footprint", ["-f", "bytes", "-p", `${pid}`], {
          encoding: "utf8",
        }),
        /Footprint: (\d+) B/g,
        1,
      ];
  const bytes = [...text.matchAll(pattern)].reduce((sum, match) => sum + Number(match[1]), 0);
  if (bytes === 0) throw new Error(`no memory figure for process ${pid}`);
  return bytes * unit;
}

async function measure(input: {
  readonly pairingUrl: string;
  readonly threadUrl: string;
  readonly serverPid: number;
}) {
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await page.goto(input.pairingUrl);
    await page.waitForURL((url) => url.pathname !== "/pair", { timeout: 60_000 });
    await page.goto(input.threadUrl);
    await page.waitForSelector("[data-thread-item]", { timeout: 60_000 });
    const session = await browser.newBrowserCDPSession();
    let renderer = 0;
    let backend = 0;
    for (let sample = 0; sample < SAMPLES; sample += 1) {
      await NodeTimersPromises.setTimeout(SAMPLE_MS);
      const { processInfo } = await session.send("SystemInfo.getProcessInfo");
      // Chromium may hold a spare renderer; the page is in the largest one.
      for (const info of processInfo) {
        if (info.type === "renderer") renderer = Math.max(renderer, privateBytes(info.id));
      }
      backend = Math.max(backend, privateBytes(input.serverPid));
    }
    const pageSession = await page.context().newCDPSession(page);
    await pageSession.send("Performance.enable");
    await pageSession.send("HeapProfiler.collectGarbage");
    const { metrics } = await pageSession.send("Performance.getMetrics");
    const metric = (name: string) => metrics.find((entry) => entry.name === name)?.value ?? 0;
    return {
      /** Peaks of the samples. */
      rendererMB: mb(renderer),
      backendMB: mb(backend),
      /** After a garbage collection, so it says how much of the renderer is live data. */
      jsHeapMB: mb(metric("JSHeapUsedSize")),
      domNodes: metric("Nodes"),
      sidebarRows: await page.locator("[data-thread-item]").count(),
    };
  } finally {
    await browser.close();
  }
}

export const measureUi = (input: Parameters<typeof measure>[0]) =>
  Effect.tryPromise({
    try: () => measure(input),
    catch: (cause) => new FleetUiError({ message: `UI not measured: ${String(cause)}` }),
  });
