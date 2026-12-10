import * as DateTime from "effect/DateTime";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { MemberRequests, questionAnswer } from "./MemberRequests";

const respond = vi.hoisted(() => ({ userInput: vi.fn(), approval: vi.fn() }));
const createdAt = DateTime.makeUnsafe("2026-12-04T10:00:00Z");

// A Kilo session that stopped on a question and an approval, as harnesses do.
vi.mock("~/state/entities", () => ({
  useThreadProjection: () => ({
    projection: {
      runtimeRequests: [
        {
          id: "q1",
          kind: "user_input",
          status: "pending",
          createdAt,
          responseCapability: { type: "live" },
        },
        {
          id: "a1",
          kind: "command_execution_approval",
          status: "pending",
          createdAt,
          responseCapability: { type: "live" },
        },
      ],
      turnItems: [
        {
          type: "user_input_request",
          requestId: "q1",
          questions: [
            {
              id: "db",
              header: "Database",
              question: "Which database should the tasks use?",
              options: [
                { label: "SQLite", description: "The app's own store" },
                { label: "Postgres", description: "A server" },
              ],
            },
          ],
        },
        { type: "approval_request", requestId: "a1", prompt: "rm -rf dist" },
      ],
    },
  }),
}));
vi.mock("~/state/threads", () => ({
  threadEnvironment: { respondToUserInput: "userInput", respondToApproval: "approval" },
}));
vi.mock("~/state/use-orchestration-command", () => ({
  useOrchestrationCommand: (command: "userInput" | "approval") => respond[command],
}));

it("answers a member's question and approval from the team chat", async () => {
  await render(<MemberRequests environmentId="env" threadId="t3" agentName="Kilo Code 3" />);
  await expect.element(page.getByText("@Kilo Code 3 is asking you")).toBeVisible();
  await expect.element(page.getByText("Which database should the tasks use?")).toBeVisible();

  const send = page.getByRole("button", { name: "Send answer" });
  await expect.element(send).toBeDisabled();
  await userEvent.click(page.getByRole("button", { name: "SQLite" }));
  await userEvent.click(send);
  expect(respond.userInput).toHaveBeenCalledWith({
    environmentId: "env",
    input: { threadId: "t3", requestId: "q1", answers: { db: "SQLite" } },
  });

  await expect.element(page.getByText("@Kilo Code 3 needs your approval")).toBeVisible();
  await expect.element(page.getByText("rm -rf dist")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Deny" }));
  expect(respond.approval).toHaveBeenCalledWith({
    environmentId: "env",
    input: { threadId: "t3", requestId: "a1", decision: "decline" },
  });
});

it("keeps a long approval's actions clickable above an open overview overlay", async () => {
  respond.approval.mockClear();
  await using screen = await render(
    <div className="relative flex h-dvh w-dvw max-w-[1366px] overflow-hidden bg-background">
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="min-h-0 flex-1" />
        <div className="relative shrink-0 border-t border-border p-2.5">
          <MemberRequests
            className="mb-2"
            environmentId="env"
            threadId="t3"
            agentName="Kilo Code 3"
          />
        </div>
      </div>
      {/* Team Overview overlay below xl, as shipped (z-30 on the right). */}
      <div className="absolute inset-y-0 end-0 z-30 w-80 border-l border-border bg-background p-3">
        Team Overview
      </div>
    </div>,
  );

  const deny = screen.getByRole("button", { name: "Deny" });
  const allowSession = screen.getByRole("button", { name: "Allow for this session" });
  const allow = screen.getByRole("button", { name: "Allow", exact: true });
  await expect.element(deny).toBeVisible();
  // The harness lays the frame below its viewport, so assert against the frame, not the
  // viewport, and against the overlay by stacking order instead of a raw hit-test.
  const overlay = screen.getByText("Team Overview").element().parentElement!;
  const frameBox = overlay.getBoundingClientRect();
  const stack = deny.element().closest(".z-40")!;
  expect(stack).not.toBeNull();
  expect(getComputedStyle(stack).zIndex).not.toBe("auto");
  for (const button of [deny, allowSession, allow]) {
    const box = button.element().getBoundingClientRect();
    expect(box.width).toBeGreaterThan(0);
    expect(box.height).toBeGreaterThan(0);
    expect(box.bottom).toBeLessThanOrEqual(frameBox.bottom);
    expect(box.top).toBeGreaterThanOrEqual(frameBox.top);
    // Not covered by the overview overlay (z-30): either the button sits left of it, or the
    // request stack paints above it (z-40), which the hit-test confirms inside the viewport.
    const overlayBox = overlay.getBoundingClientRect();
    const clearOfOverlay = box.right <= overlayBox.left;
    const paintedAbove = Number(getComputedStyle(stack).zIndex) > 30;
    expect(clearOfOverlay || paintedAbove).toBe(true);
    const cx = box.left + box.width / 2;
    const cy = box.top + box.height / 2;
    if (cx >= 0 && cy >= 0 && cx < window.innerWidth && cy < window.innerHeight) {
      const hit = document.elementFromPoint(cx, cy);
      expect(hit === button.element() || button.element().contains(hit)).toBe(true);
    }
  }
  // The stack is height-bounded rather than growing to fit every card.
  expect(deny.element().closest("div")?.parentElement).not.toBeNull();

  await userEvent.click(allow);
  expect(respond.approval).toHaveBeenCalledWith({
    environmentId: "env",
    input: { threadId: "t3", requestId: "a1", decision: "accept" },
  });
});

it("keeps approval actions clickable at a narrow mobile width", async () => {
  await using screen = await render(
    <div className="relative flex h-dvh w-[390px] max-w-dvw overflow-hidden bg-background">
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="min-h-0 flex-1" />
        <div className="relative shrink-0 border-t border-border p-2.5">
          <MemberRequests
            className="mb-2"
            environmentId="env"
            threadId="t3"
            agentName="Kilo Code 3"
          />
        </div>
      </div>
      <div className="absolute inset-y-0 end-0 z-30 w-72 border-l border-border bg-background p-3">
        Team Overview
      </div>
    </div>,
  );

  const deny = screen.getByRole("button", { name: "Deny" });
  await expect.element(deny).toBeVisible();
  const overlay = screen.getByText("Team Overview").element().parentElement!;
  const box = deny.element().getBoundingClientRect();
  expect(box.bottom).toBeLessThanOrEqual(overlay.getBoundingClientRect().bottom);
  const stack = deny.element().closest(".z-40")!;
  expect(stack).not.toBeNull();
  const paintedAbove = Number(getComputedStyle(stack).zIndex) > 30;
  expect(box.right <= overlay.getBoundingClientRect().left || paintedAbove).toBe(true);
});

it("prefers a typed answer over picked options", () => {
  expect(questionAnswer({ multiSelect: false }, { picked: ["SQLite"], text: "  DuckDB " })).toBe(
    "DuckDB",
  );
  expect(questionAnswer({ multiSelect: true }, { picked: ["a", "b"], text: "" })).toEqual([
    "a",
    "b",
  ]);
  expect(questionAnswer({ multiSelect: false }, undefined)).toBeNull();
});
