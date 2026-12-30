// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";

// Ortres sends no telemetry (docs/user/network-calls.md). This keeps the SDKs and endpoints the
// fork removed, and any new ones, from coming back through an upstream merge or a new dependency.
const PACKAGES = [
  "posthog",
  "posthog-js",
  "posthog-node",
  "posthog-react-native",
  "@posthog/[\\w.-]+",
  "@sentry/[\\w.-]+",
  "@segment/[\\w.-]+",
  "analytics-node",
  "mixpanel[\\w.-]*",
  "@amplitude/[\\w.-]+",
  "amplitude-js",
  "dd-trace",
  "@datadog/[\\w.-]+",
  "@axiomhq/[\\w.-]+",
  "@opentelemetry/[\\w.-]+",
  "@effect/opentelemetry",
  "@clerk/[\\w.-]+",
];
const PACKAGE = new RegExp(`(?:^|[\\s"'/])(?:${PACKAGES.join("|")})(?=["'@:])`);
// The lockfile names optional peers (Redis and Vitest list `@opentelemetry/api`) without installing
// them, so only its installed package entries count.
const LOCKED_PACKAGE = new RegExp(`^  '?(?:${PACKAGES.join("|")})@\\d`);

const ENDPOINT = new RegExp(
  [
    "ingest\\.t3\\.codes",
    "(?:^|[/.\"'`])(?:[\\w-]+\\.)*posthog\\.com",
    "(?:[\\w-]+\\.)*sentry\\.io",
    "api(?:-js)?\\.mixpanel\\.com",
    "api2?\\.amplitude\\.com",
    "api\\.axiom\\.co",
    "datadoghq\\.(?:com|eu)",
    // Segment's badge pixel stays allowed: PR comments embed it as an image.
    "api\\.segment\\.io/v1/(?!pixel/)",
    "crashReporter\\.start\\(",
  ].join("|"),
);

const MANIFEST = /(?:^|\/)(?:package\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml)$/;
const LOCKFILE = /(?:^|\/)pnpm-lock\.yaml$/;
const SOURCE = /\.(?:[cm]?[jt]sx?|astro)$/;
const SKIPPED = /^\.repos\/|\.test\.[cm]?[jt]sx?$|^scripts\/telemetry-check\.ts$/;

export const telemetryCheckApplies = (file: string) =>
  !SKIPPED.test(file) && (MANIFEST.test(file) || SOURCE.test(file));

/** One `file:line: text` entry per telemetry dependency or endpoint found. */
export function findTelemetry(file: string, content: string): Array<string> {
  if (!telemetryCheckApplies(file)) return [];
  const pattern = LOCKFILE.test(file) ? LOCKED_PACKAGE : MANIFEST.test(file) ? PACKAGE : ENDPOINT;
  return content
    .split("\n")
    .flatMap((line, index) => (pattern.test(line) ? [`${file}:${index + 1}: ${line.trim()}`] : []));
}

// `node scripts/telemetry-check.ts` scans every tracked file.
if (import.meta.main) {
  const files = NodeChildProcess.execFileSync("git", ["ls-files", "-z", "--", ".", ":!.repos"], {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  })
    .split("\0")
    .filter((file) => telemetryCheckApplies(file) && NodeFS.existsSync(file));
  const findings = files.flatMap((file) => findTelemetry(file, NodeFS.readFileSync(file, "utf8")));
  if (findings.length > 0) {
    console.error(`Telemetry is not allowed in Ortres:\n${findings.join("\n")}`);
    process.exitCode = 1;
  }
}
