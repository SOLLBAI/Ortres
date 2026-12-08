// @effect-diagnostics-next-line nodeBuiltinImport:off -- posix and win32 path flavors make the candidate order testable on any host.
import * as NodePath from "node:path";

import { describe, expect, it } from "@effect/vitest";
import * as Schema from "effect/Schema";

import { AcpRegistrySettings, isLocalAcpSource } from "../settings.ts";
import { prefersHttpMcpTransport } from "./mcpTransport.ts";
import {
  M3_AGENT_HOST_PATH_ENV,
  m3AgentHostCandidates,
  m3AgentHostExecutableName,
} from "./m3NativeAcp.ts";

const decodeSettings = Schema.decodeSync(AcpRegistrySettings);

describe("m3-native flavor", () => {
  it("decodes as a local-style source that takes HTTP MCP servers", () => {
    const settings = decodeSettings({ source: "m3-native" });
    expect(settings.source).toBe("m3-native");
    expect(isLocalAcpSource(settings.source)).toBe(true);
    expect(isLocalAcpSource("registry")).toBe(false);
    expect(prefersHttpMcpTransport(settings)).toBe(true);
  });

  it("names the executable per platform", () => {
    expect(m3AgentHostExecutableName("win32")).toBe("m3-agent-host.exe");
    expect(m3AgentHostExecutableName("linux")).toBe("m3-agent-host");
  });

  it("prefers overrides, then packaged resources, then Cargo output", () => {
    const path = NodePath.posix;
    const candidates = m3AgentHostCandidates({
      path,
      platform: "linux",
      architecture: "x64",
      environment: { [M3_AGENT_HOST_PATH_ENV]: "/opt/m3/m3-agent-host" },
      commandPath: "  /custom/host  ",
      resourcesPath: "/app/resources",
      moduleDirectory: "/repo/packages/provider-acp-registry/src/server",
    });
    expect(candidates.slice(0, 3)).toEqual([
      "/custom/host",
      "/opt/m3/m3-agent-host",
      "/app/resources/agent-host/m3-agent-host",
    ]);
    expect(candidates).toContain(
      "/repo/native/agent-host/target/x86_64-unknown-linux-gnu/release/m3-agent-host",
    );
    expect(candidates).toContain("/repo/native/agent-host/target/debug/m3-agent-host");
    expect(new Set(candidates).size).toBe(candidates.length);
  });

  it("resolves the packaged server layout to resources/agent-host", () => {
    const path = NodePath.win32;
    const candidates = m3AgentHostCandidates({
      path,
      platform: "win32",
      architecture: "x64",
      environment: {},
      commandPath: "",
      resourcesPath: undefined,
      moduleDirectory: "C:\\M3\\resources\\app.asar\\apps\\server\\dist",
    });
    expect(candidates[0]).toBe("C:\\M3\\resources\\agent-host\\m3-agent-host.exe");
  });
});
