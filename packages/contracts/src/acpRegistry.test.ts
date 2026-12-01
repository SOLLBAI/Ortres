import { describe, expect, it } from "@effect/vitest";
import * as Schema from "effect/Schema";

import {
  AcpRegistryManagedBinaryUninstallInput,
  AcpRegistryManagedBinaryUninstallResult,
  isClineAcpRegistryAgent,
  officialAcpRegistryIconUrlForAgentId,
  resolveOfficialAcpRegistryIconUrl,
} from "./acpRegistry.ts";

const decodeUninstallInput = Schema.decodeUnknownSync(AcpRegistryManagedBinaryUninstallInput);
const decodeUninstallResult = Schema.decodeUnknownSync(AcpRegistryManagedBinaryUninstallResult);

describe("ACP Registry contracts", () => {
  it("accepts only official Registry icon URLs and safe agent IDs", () => {
    expect(officialAcpRegistryIconUrlForAgentId("antigravity-acp")).toBe(
      "https://cdn.agentclientprotocol.com/registry/v1/latest/antigravity-acp.svg",
    );
    expect(officialAcpRegistryIconUrlForAgentId("../antigravity-acp")).toBeNull();
    expect(
      resolveOfficialAcpRegistryIconUrl(
        "https://cdn.agentclientprotocol.com/registry/v1/latest/pi-acp.svg",
      ),
    ).toBe("https://cdn.agentclientprotocol.com/registry/v1/latest/pi-acp.svg");
    expect(
      resolveOfficialAcpRegistryIconUrl(
        "https://cdn.agentclientprotocol.com.evil/registry/v1/latest/pi-acp.svg",
      ),
    ).toBeNull();
    expect(
      resolveOfficialAcpRegistryIconUrl(
        "https://user@cdn.agentclientprotocol.com/registry/v1/latest/pi-acp.svg",
      ),
    ).toBeNull();
  });

  it("decodes managed binary uninstall payloads and rejects unsafe agent IDs", () => {
    expect(decodeUninstallInput({ agentId: "  example-agent  " })).toEqual({
      agentId: "example-agent",
    });
    expect(decodeUninstallResult({ agentId: "example-agent", removed: false })).toEqual({
      agentId: "example-agent",
      removed: false,
    });
    expect(() => decodeUninstallInput({ agentId: "../example-agent" })).toThrow();
  });

  it("recognizes Cline by registry id, executable, then display name", () => {
    expect(isClineAcpRegistryAgent({ agentId: "cline" })).toBe(true);
    expect(isClineAcpRegistryAgent({ agentId: "custom-agent", command: "/opt/cline" })).toBe(true);
    expect(
      isClineAcpRegistryAgent({
        agentId: "custom-agent",
        command: "C:\\tools\\cline.cmd",
      }),
    ).toBe(true);
    expect(
      isClineAcpRegistryAgent({
        agentId: "custom-agent",
        command: "C:\\tools\\cline-helper.exe",
      }),
    ).toBe(false);
    expect(isClineAcpRegistryAgent({ displayName: "My Cline" })).toBe(true);
    expect(isClineAcpRegistryAgent({ agentId: "devin", displayName: "Devin" })).toBe(false);
  });

  it("recognizes a local Cline launched through node", () => {
    expect(
      isClineAcpRegistryAgent({
        command: "C:\\Program Files\\nodejs\\node.EXE",
        args: ["C:\\Users\\me\\AppData\\Roaming\\npm\\node_modules\\cline\\bin\\cline", "--acp"],
      }),
    ).toBe(true);
    expect(
      isClineAcpRegistryAgent({
        command: "/usr/bin/node",
        args: ["--no-warnings", "/opt/tools/other-agent/bin/agent.js", "--acp"],
      }),
    ).toBe(false);
  });
});
