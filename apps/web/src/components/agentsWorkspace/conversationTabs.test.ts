import { describe, expect, it } from "vite-plus/test";

import { conversationHeaderTabs } from "./conversationTabs";

describe("conversationHeaderTabs", () => {
  const labels = { chat: "Team Chat", workflow: "Workflow", tasks: "Tasks" };

  it("shows chat, workflow and tasks, with no Activity tab", () => {
    const tabs = conversationHeaderTabs({ labels, taskBadge: 2 });

    expect(tabs.map((tab) => tab.id)).toEqual(["chat", "workflow", "tasks"]);
    expect(tabs.map((tab) => tab.label)).toEqual(["Team Chat", "Workflow", "Tasks"]);
    expect(tabs.map((tab) => tab.id)).not.toContain("activity");
  });

  it("puts the task count on the Tasks tab only", () => {
    const tabs = conversationHeaderTabs({ labels, taskBadge: 3 });

    expect(tabs.find((tab) => tab.id === "tasks")?.badge).toBe(3);
    expect(tabs.filter((tab) => tab.badge !== undefined)).toHaveLength(1);
  });
});
