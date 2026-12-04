import { describe, expect, it } from "vite-plus/test";
import type { ProviderDriverKind } from "@t3tools/contracts";

import type { ComposerTrigger } from "../../composer-logic";
import type { ComposerCommandItem } from "../chat/ComposerCommandMenu";
import { insertTeamCommand } from "./teamCommandInsertion";

function slashItem(
  item: Extract<ComposerCommandItem, { type: "slash-command" }>["command"],
): Extract<ComposerCommandItem, { type: "slash-command" }> {
  return {
    id: `slash:${item}`,
    type: "slash-command",
    command: item,
    label: `/${item}`,
    description: "",
  };
}

function triggerFor(draft: string, end = draft.length): ComposerTrigger {
  const rangeStart = draft.indexOf("/");
  return {
    kind: "slash-command",
    query: draft.slice(rangeStart + 1, end),
    rangeStart,
    rangeEnd: end,
  };
}

describe("insertTeamCommand", () => {
  it("replaces the slash token with a built-in command", () => {
    const draft = "@Backend /co";
    expect(insertTeamCommand(draft, triggerFor(draft), slashItem("compact"))).toEqual({
      text: "@Backend /compact ",
      caret: "@Backend /compact ".length,
    });
  });

  it("keeps the tagged agent and preserves following text without a double space", () => {
    const draft = "@Backend /co now";
    const trigger = triggerFor(draft, draft.indexOf("/") + 3);
    expect(insertTeamCommand(draft, trigger, slashItem("compact"))).toEqual({
      text: "@Backend /compact now",
      caret: "@Backend /compact ".length,
    });
  });

  it("inserts provider commands and skills in their composer forms", () => {
    const commandDraft = "@Backend /re";
    expect(
      insertTeamCommand(commandDraft, triggerFor(commandDraft), {
        id: "provider-slash-command:review",
        type: "provider-slash-command",
        provider: "codex",
        command: { name: "review" },
        label: "/review",
        description: "",
      } as Extract<ComposerCommandItem, { type: "provider-slash-command" }>),
    ).toEqual({ text: "@Backend /review ", caret: "@Backend /review ".length });

    const skillDraft = "@Backend /pd";
    expect(
      insertTeamCommand(skillDraft, triggerFor(skillDraft), {
        id: "skill:pdf",
        type: "skill",
        provider: "codex" as ProviderDriverKind,
        skill: { name: "pdf", path: "/skills/pdf", enabled: true },
        label: "/skill:pdf",
        description: "",
      }),
    ).toEqual({ text: "@Backend $pdf ", caret: "@Backend $pdf ".length });
  });
});
