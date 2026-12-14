import { expect, it } from "vite-plus/test";

import { findTelemetry } from "./telemetry-check.ts";

it("flags telemetry SDKs in manifests and the lockfile", () => {
  expect(findTelemetry("apps/web/package.json", '    "posthog-js": "^1.200.0",')).toHaveLength(1);
  expect(findTelemetry("package.json", '    "@sentry/node": "9.0.0",')).toHaveLength(1);
  expect(
    findTelemetry("pnpm-lock.yaml", "  '@opentelemetry/exporter-trace-otlp-http@0.57.0':"),
  ).toHaveLength(1);
  expect(findTelemetry("pnpm-lock.yaml", "  posthog-node@4.0.0:")).toHaveLength(1);
});

it("flags telemetry endpoints and crash uploads in source", () => {
  expect(
    findTelemetry("apps/server/src/a.ts", 'const host = "https://us.i.posthog.com";'),
  ).toHaveLength(1);
  expect(
    findTelemetry("apps/web/src/b.tsx", 'fetch("https://ingest.t3.codes/v1/events")'),
  ).toHaveLength(1);
  expect(
    findTelemetry("apps/desktop/src/c.ts", "crashReporter.start({ uploadToServer: true });"),
  ).toHaveLength(1);
});

it("leaves ordinary code, Segment's badge pixel and vendored or test files alone", () => {
  expect(findTelemetry("apps/web/src/d.ts", "const amplitude = 10 ** (db / 20);")).toEqual([]);
  expect(findTelemetry("apps/mobile/src/e.ts", '  "api.segment.io/v1/pixel/",')).toEqual([]);
  expect(findTelemetry("apps/web/package.json", '    "effect": "4.1.5",')).toEqual([]);
  expect(findTelemetry(".repos/effect/package.json", '"@opentelemetry/api": "1"')).toEqual([]);
  expect(findTelemetry("apps/web/src/f.test.ts", '"https://app.posthog.com"')).toEqual([]);
  expect(findTelemetry("pnpm-lock.yaml", "      '@opentelemetry/api': '>=1 <2'")).toEqual([]);
});
