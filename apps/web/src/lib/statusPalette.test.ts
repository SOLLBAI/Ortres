import { describe, expect, it } from "vite-plus/test";

import { AGENT_STATUS_TONE, AGENT_STATUS_TONES } from "../components/agentsWorkspace/types";
import {
  STATUS_PALETTE,
  STATUS_PULSE_CLASS,
  statusDotClass,
  type StatusTone,
} from "./statusPalette";

const TONES: ReadonlyArray<StatusTone> = ["running", "needs-you", "failed", "done", "idle"];

describe("status palette", () => {
  it("gives every tone its own color", () => {
    const dots = TONES.map((tone) => STATUS_PALETTE[tone].dotClass);
    expect(new Set(dots).size).toBe(TONES.length);
    const colors = TONES.map((tone) => STATUS_PALETTE[tone].cssColor);
    expect(new Set(colors).size).toBe(TONES.length);
  });

  it("pulses running and nothing else, and keeps running apart from done", () => {
    expect(TONES.filter((tone) => STATUS_PALETTE[tone].pulse)).toEqual(["running"]);
    expect(statusDotClass("running")).toContain(STATUS_PULSE_CLASS);
    expect(statusDotClass("done")).not.toContain(STATUS_PULSE_CLASS);
    expect(STATUS_PALETTE.running.dotClass).not.toBe(STATUS_PALETTE.done.dotClass);
  });

  it("uses theme tokens only, never a hard-coded color", () => {
    for (const tone of TONES) {
      const style = STATUS_PALETTE[tone];
      expect(style.cssColor).toMatch(/^var\(--[a-z-]+\)$/);
      for (const value of [style.dotClass, style.textClass]) {
        expect(value).not.toMatch(/#|sky-|teal-|emerald-|violet-|indigo-|amber-|red-/);
      }
    }
  });

  it("maps every agent status onto the palette", () => {
    expect(AGENT_STATUS_TONE.running).toBe("running");
    expect(AGENT_STATUS_TONE.planning).toBe("running");
    expect(AGENT_STATUS_TONE.waiting).toBe("needs-you");
    expect(AGENT_STATUS_TONE.attention).toBe("needs-you");
    expect(AGENT_STATUS_TONE.failed).toBe("failed");
    expect(AGENT_STATUS_TONE.blocked).toBe("failed");
    expect(AGENT_STATUS_TONE.completed).toBe("done");
    expect(AGENT_STATUS_TONE.idle).toBe("idle");
    expect(AGENT_STATUS_TONE.paused).toBe("idle");
    for (const [status, color] of Object.entries(AGENT_STATUS_TONES)) {
      expect(color).toBe(
        STATUS_PALETTE[AGENT_STATUS_TONE[status as keyof typeof AGENT_STATUS_TONE]].cssColor,
      );
    }
  });
});
