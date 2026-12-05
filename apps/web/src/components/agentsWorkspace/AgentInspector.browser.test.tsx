import { describe, expect, it, vi } from "vite-plus/test";

import "~/index.css";

import { render } from "../../../test/render";
import { AgentInspector } from "./AgentInspector";
import { createAgent } from "./workspaceData";

const agent = createAgent({
  name: "Backend",
  role: "Specialist",
  instructions: "Ship the API.",
});

function inspector() {
  return (
    <AgentInspector
      agent={agent}
      tab="settings"
      providerOptions={[]}
      marketplaceItems={[]}
      tasks={[]}
      onDelete={() => {}}
      onTabChange={() => {}}
      onUpdate={vi.fn()}
    />
  );
}

describe("agent inspector settings", () => {
  it("scrolls the settings body inside the details pane", async () => {
    const container = document.createElement("div");
    container.style.height = "320px";
    container.style.width = "340px";

    await using screen = await render(
      <div className="flex h-full min-h-0 flex-col">
        <div className="min-h-0 flex-1 overflow-hidden">{inspector()}</div>
      </div>,
      { container },
    );

    const aside = screen.container.querySelector("aside");
    expect(aside).not.toBeNull();
    const scroller = aside!.querySelector<HTMLElement>(".overflow-y-auto");
    expect(scroller).not.toBeNull();

    // The aside has to take the pane's height instead of growing with its content,
    // otherwise the settings body has nothing to scroll against.
    expect(aside!.clientHeight).toBe(320);
    expect(scroller!.clientHeight).toBeLessThan(scroller!.scrollHeight);

    scroller!.scrollTop = scroller!.scrollHeight;
    expect(scroller!.scrollTop).toBeGreaterThan(0);

    const status = screen.getByText("Status");
    expect(status).toBeTruthy();
  });
});
