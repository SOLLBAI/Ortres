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
