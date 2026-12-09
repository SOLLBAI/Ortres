import { describe, expect, it } from "vite-plus/test";

import { conversationTabs } from "./conversationTabs";

const gt = (text: string) => text;

describe("conversation header tabs", () => {
  it("shows Team Chat, Workflow and Tasks for a team, with no Activity tab", () => {
    const tabs = conversationTabs(gt, { isGroup: true, taskCount: 3 });
    expect(tabs.map((tab) => tab.id)).toEqual(["chat", "workflow", "tasks"]);
    expect(tabs.map((tab) => tab.label)).toEqual(["Team Chat", "Workflow", "Tasks"]);
    expect(tabs.at(-1)?.badge).toBe(3);
  });

  it("shows Chat for a single agent, with no Activity tab", () => {
    const tabs = conversationTabs(gt, { isGroup: false, taskCount: 0 });
    expect(tabs.map((tab) => tab.id)).toEqual(["chat", "workflow", "tasks"]);
    expect(tabs[0]?.label).toBe("Chat");
  });
});
