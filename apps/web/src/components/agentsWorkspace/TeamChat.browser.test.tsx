import type { EnvironmentId, ServerProvider } from "@t3tools/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { TeamChat } from "./TeamChat";
import { createAgent } from "./workspaceData";

const environmentId = "environment-1" as EnvironmentId;

it("hints without a tag and inserts a command for the tagged agent", async () => {
  const backend = createAgent({
    name: "Backend",
    providerInstanceId: "codex-local",
    providerLabel: "Codex",
    model: "gpt-5",
    skills: ["alpha"],
  });
  const provider = {
    instanceId: "codex-local",
    driver: "codex",
    enabled: true,
    installed: true,
    status: "ready",
    skills: [
      { name: "alpha", path: "/skills/alpha", enabled: true },
      { name: "beta", path: "/skills/beta", enabled: true },
    ],
    slashCommands: [{ name: "review" }],
  } as unknown as ServerProvider;
  const onSendMessage = vi.fn();
  const onTaggedAgentChange = vi.fn();

  await using screen = await render(
    <TeamChat
      members={[backend]}
      leader={backend}
      messages={[]}
      onSendMessage={onSendMessage}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      onTaggedAgentChange={onTaggedAgentChange}
      providers={[provider]}
      environmentId={environmentId}
      gitCwd="/workspace"
    />,
  );

  const composer = screen.getByRole("textbox");
  await userEvent.type(composer, "/");
  await expect.element(page.getByText(/Type @ and pick one agent/)).toBeVisible();
  await userEvent.clear(composer);

  await userEvent.type(composer, "@Back");
  await userEvent.click(screen.getByRole("option", { name: /Backend/ }));
  expect(onTaggedAgentChange).toHaveBeenLastCalledWith(backend.id);
  await userEvent.type(composer, "/");
  await expect.element(page.getByRole("option", { name: /\/review/ })).toBeVisible();
  await expect.element(page.getByRole("option", { name: /\/skill:alpha/ })).toBeVisible();
  await expect.element(page.getByRole("option", { name: /\/skill:beta/ })).not.toBeInTheDocument();
  await userEvent.type(composer, "comp");
  await expect.element(page.getByRole("option", { name: /\/compact/ })).toBeVisible();
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect((composer.element() as HTMLTextAreaElement).value).toBe("@Backend /compact "),
  );
  await userEvent.keyboard("{Enter}");

  expect(onSendMessage).toHaveBeenCalledWith("@Backend /compact");
});

it("refuses a second tagged agent with a visible reason", async () => {
  const backend = createAgent({ name: "Backend" });
  const frontend = createAgent({ name: "Frontend" });

  await using screen = await render(
    <TeamChat
      members={[backend, frontend]}
      leader={backend}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
    />,
  );

  const composer = screen.getByRole("textbox");
  await userEvent.type(composer, "@Back");
  await userEvent.click(screen.getByRole("option", { name: /Backend/ }));
  await userEvent.type(composer, "@Fro");
  await userEvent.click(screen.getByRole("option", { name: /Frontend/ }));

  await expect
    .element(page.getByText("One agent per message. Remove @Backend first."))
    .toBeVisible();
  expect((composer.element() as HTMLTextAreaElement).value).toBe("@Backend @Fro");
});

it("renders an agent's markdown answer like the chat page", async () => {
  const lead = createAgent({ name: "Lead" });

  await using screen = await render(
    <TeamChat
      members={[lead]}
      leader={lead}
      messages={[
        {
          id: "answer",
          role: "agent",
          senderId: lead.id,
          recipientId: null,
          at: "2026-01-01T10:00:00.000Z",
          visibility: "group",
          text: [
            "## Roles",
            "",
            "| Agent | Role |",
            "|---|---|",
            "| @1 | **Project Manager** |",
          ].join("\n"),
        },
      ]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      environmentId={environmentId}
      gitCwd="/workspace"
    />,
  );

  await expect.element(screen.getByRole("table")).toBeVisible();
  await expect.element(screen.getByText("Project Manager", { exact: true })).toBeVisible();
  expect(screen.container.textContent).not.toContain("|---|");
  expect(screen.container.textContent).not.toContain("**");
});
