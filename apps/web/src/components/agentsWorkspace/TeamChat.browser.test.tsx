import type { EnvironmentId, ServerProvider } from "@ortres/contracts";
import { expect, it, vi } from "vite-plus/test";
import { cdp, page, userEvent } from "vite-plus/test/browser";

// The scroll test needs real layout (min-h-0, overflow) from the app styles.
import "~/index.css";
import { render } from "../../../test/render";
import { TeamChat } from "./TeamChat";
import { createAgent } from "./workspaceData";

const environmentId = "environment-1" as EnvironmentId;

// The request cards read the live thread; their own tests cover them.
vi.mock("./MemberRequests", () => ({
  MemberRequests: ({ threadId, agentName }: { threadId: string; agentName: string }) => (
    <p>{`Requests from ${agentName} in ${threadId}`}</p>
  ),
}));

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
      leader={null}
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

  expect(onSendMessage).toHaveBeenCalledWith("@Backend /compact", backend.id);
});

it("refuses a second tagged agent with a visible reason", async () => {
  const backend = createAgent({ name: "Backend" });
  const frontend = createAgent({ name: "Frontend" });

  await using screen = await render(
    <TeamChat
      members={[backend, frontend]}
      leader={null}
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

it("offers no @member to the user while a lead takes the team's messages", async () => {
  const lead = createAgent({ name: "Lead", providerInstanceId: "codex-local", model: "gpt-5" });
  const backend = createAgent({ name: "Backend" });
  const provider = {
    instanceId: "codex-local",
    driver: "codex",
    enabled: true,
    installed: true,
    status: "ready",
    skills: [],
    slashCommands: [{ name: "review" }],
  } as unknown as ServerProvider;
  const onSendMessage = vi.fn();

  await using screen = await render(
    <TeamChat
      members={[lead, backend]}
      leader={lead}
      messages={[]}
      onSendMessage={onSendMessage}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      providers={[provider]}
      environmentId={environmentId}
      gitCwd="/workspace"
    />,
  );

  const composer = screen.getByRole("textbox", { name: "Message the team" });
  await userEvent.type(composer, "/");
  await expect.element(page.getByRole("option", { name: /\/review/ })).toBeVisible();
  await userEvent.clear(composer);
  await userEvent.type(composer, "@Back");
  await expect.element(page.getByText("Plain messages go to Lead")).toBeVisible();
  expect(page.getByRole("option", { name: /Backend/ }).query()).toBeNull();
  await userEvent.keyboard("{Enter}");
  expect(onSendMessage).toHaveBeenCalledWith("@Back", undefined);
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

it("opens at the latest message and jumps up and down with the arrows", async () => {
  const lead = createAgent({ name: "Lead" });
  const messages = Array.from({ length: 30 }, (_, index) => ({
    id: `m-${index}`,
    role: index % 2 === 0 ? ("user" as const) : ("agent" as const),
    senderId: index % 2 === 0 ? null : lead.id,
    recipientId: index % 2 === 0 ? lead.id : null,
    at: "2026-01-01T10:00:00.000Z",
    visibility: "group" as const,
    text: `Message number ${index}`,
  }));

  await using screen = await render(
    <div style={{ height: 320, display: "flex", flexDirection: "column" }}>
      <TeamChat
        members={[lead]}
        leader={lead}
        messages={messages}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
        environmentId={environmentId}
        gitCwd="/workspace"
      />
    </div>,
  );

  // Like a messenger: the newest message is in view, so only the "go to first" arrow shows.
  await expect.element(screen.getByText("Message number 29")).toBeInViewport();
  await expect
    .element(screen.getByRole("button", { name: "Scroll to the first message" }))
    .toBeVisible();
  await expect
    .element(screen.getByRole("button", { name: "Scroll to the latest message" }))
    .not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "Scroll to the first message" }));
  await expect.element(screen.getByText("Message number 0", { exact: true })).toBeInViewport();
  await userEvent.click(screen.getByRole("button", { name: "Scroll to the latest message" }));
  await expect.element(screen.getByText("Message number 29")).toBeInViewport();
});

it("renders only the latest messages and loads earlier ones on scrolling up", async () => {
  const lead = createAgent({ name: "Lead" });
  const messages = Array.from({ length: 100 }, (_, index) => ({
    id: `m-${index}`,
    role: index % 2 === 0 ? ("user" as const) : ("agent" as const),
    senderId: index % 2 === 0 ? null : lead.id,
    recipientId: index % 2 === 0 ? lead.id : null,
    at: "2026-01-01T10:00:00.000Z",
    visibility: "group" as const,
    text: `Message number ${index}`,
  }));
  const text = (index: number) => screen.getByText(`Message number ${index}`, { exact: true });

  await using screen = await render(
    <div style={{ height: 320, display: "flex", flexDirection: "column" }}>
      <TeamChat
        members={[lead]}
        leader={lead}
        messages={messages}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
        environmentId={environmentId}
        gitCwd="/workspace"
      />
    </div>,
  );

  await expect.element(text(99)).toBeInViewport();
  await expect.element(text(60)).toBeInTheDocument();
  await expect.element(text(59)).not.toBeInTheDocument();

  // Reaching the top renders the page before, and the reader stays on the same message.
  const log = text(60).element().closest(".overflow-y-auto") as HTMLElement;
  log.scrollTo({ top: 0, behavior: "instant" });
  await expect.element(text(20)).toBeInTheDocument();
  await expect.element(text(19)).not.toBeInTheDocument();
  await expect.element(text(60)).toBeInViewport();
  await expect.element(text(20)).not.toBeInViewport();

  // The first-message arrow renders everything and goes to the very first one.
  await userEvent.click(screen.getByRole("button", { name: "Scroll to the first message" }));
  await expect.element(text(0)).toBeInViewport();
  // Back at the latest, the log drops what it loaded above.
  await userEvent.click(screen.getByRole("button", { name: "Scroll to the latest message" }));
  await expect.element(text(99)).toBeInViewport();
  await expect.element(text(0)).not.toBeInTheDocument();
});

it("switches the deputy's mode from under the composer", async () => {
  const deputy = createAgent({ name: "Lead", role: "Deputy" });
  const onChange = vi.fn();
  await using screen = await render(
    <TeamChat
      members={[deputy]}
      leader={deputy}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      deputyMode={{ value: "decide", onChange }}
    />,
  );

  await userEvent.click(screen.getByRole("button", { name: "Manager mode: Decide and report" }));
  await userEvent.click(page.getByRole("menuitemradio", { name: /Ask me first/ }));
  expect(onChange).toHaveBeenCalledWith("ask");
});

it("puts the project picker right after the manager-mode switch", async () => {
  const deputy = createAgent({ name: "Lead", role: "Deputy" });
  const onSelectProject = vi.fn();
  const choices = [
    { key: "nexus", title: "Nexus", subtitle: "/work/nexus" },
    { key: "ortres", title: "Ortres", subtitle: "/work/ortres" },
  ];
  await using screen = await render(
    <TeamChat
      members={[deputy]}
      leader={deputy}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      deputyMode={{ value: "decide", onChange: () => {} }}
      projectChoices={choices}
      selectedProjectKey="nexus"
      onSelectProject={onSelectProject}
    />,
  );

  const managerMode = screen.getByRole("button", { name: "Manager mode: Decide and report" });
  const picker = screen.getByRole("button", { name: "Change project" });
  expect(managerMode.element().compareDocumentPosition(picker.element())).toBe(
    Node.DOCUMENT_POSITION_FOLLOWING,
  );
  expect(picker.element().textContent).toContain("Nexus");

  await userEvent.click(picker);
  await userEvent.click(page.getByRole("menuitem", { name: /Ortres/ }));
  expect(onSelectProject).toHaveBeenCalledWith("ortres");
});

it("keeps the project picker in the footer without a manager-mode switch", async () => {
  const lead = createAgent({ name: "Lead" });
  const choices = [
    { key: "nexus", title: "Nexus", subtitle: "/work/nexus" },
    { key: "ortres", title: "Ortres", subtitle: "/work/ortres" },
  ];
  await using screen = await render(
    <TeamChat
      members={[lead]}
      leader={lead}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      projectChoices={choices}
      selectedProjectKey="nexus"
      onSelectProject={() => {}}
    />,
  );

  expect(screen.container.textContent).not.toContain("Decide and report");
  await expect.element(screen.getByRole("button", { name: "Change project" })).toBeVisible();
});

it("hides the project picker when there is only one project", async () => {
  const lead = createAgent({ name: "Lead" });
  await using screen = await render(
    <TeamChat
      members={[lead]}
      leader={lead}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      projectChoices={[{ key: "nexus", title: "Nexus", subtitle: "/work/nexus" }]}
      selectedProjectKey="nexus"
      onSelectProject={() => {}}
    />,
  );

  expect(screen.container.querySelector('[aria-label="Change project"]')).toBeNull();
});

it("shows no mode switch for a team without a deputy mode", async () => {
  const lead = createAgent({ name: "Lead" });
  await using screen = await render(
    <TeamChat
      members={[lead]}
      leader={lead}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
    />,
  );
  expect(screen.container.textContent).not.toContain("Decide and report");
});

it("puts a message's time under its bubble", async () => {
  const lead = createAgent({ name: "Lead" });
  const at = "2026-01-01T17:01:00.000Z";
  const time = new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  await using screen = await render(
    <TeamChat
      members={[lead]}
      leader={lead}
      messages={[
        { id: "m1", role: "agent", text: "Plan ready", at, senderId: lead.id, recipientId: null },
      ]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
    />,
  );
  const bubble = screen.getByText("Plan ready").element();
  const stamp = screen.getByText(time).element();
  expect(bubble.compareDocumentPosition(stamp) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it("shows waiting messages with a countdown and sends them on Send now", async () => {
  const deputy = createAgent({ name: "Deputy" });
  const onSendNow = vi.fn();
  const onUnsend = vi.fn();
  await page.viewport(800, 620);
  // A fixed clock, so the countdown reads the same on any runner.
  const now = Date.parse("2026-01-01T10:00:00.000Z");
  vi.setSystemTime(now);
  const at = new Date(now).toISOString();

  await using screen = await render(
    <div className="flex h-[560px] w-[720px] flex-col">
      <TeamChat
        members={[deputy]}
        leader={deputy}
        messages={[
          {
            id: "m1",
            role: "user",
            text: "make a landing page",
            at,
            recipientId: deputy.id,
            pending: true,
          },
          {
            id: "m2",
            role: "user",
            text: "dark theme please",
            at,
            recipientId: deputy.id,
            pending: true,
          },
        ]}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
        environmentId={environmentId}
        gitCwd="/workspace"
        replyDelay={{
          seconds: 60,
          onChange: () => {},
          deadline: now + 42_000,
          onSendNow,
          onUnsend,
        }}
      />
    </div>,
  );

  await expect.element(page.getByText(/Gathering your messages · sending in 0:42/)).toBeVisible();
  await expect.element(page.getByText(/Waiting to send/).first()).toBeVisible();
  await expect.element(page.getByRole("button", { name: /Reply after: 1 min/ })).toBeVisible();
  // Still waiting, so either message can be taken back.
  await userEvent.click(screen.getByRole("button", { name: "Unsend" }).nth(1));
  expect(onUnsend).toHaveBeenCalledWith("m2");
  await userEvent.click(screen.getByRole("button", { name: "Send now" }));
  expect(onSendNow).toHaveBeenCalledOnce();
  vi.useRealTimers();
});

it("shows hand-offs and replies as messages between members", async () => {
  const deputy = createAgent({ name: "Kilo Code 1" });
  const worker = createAgent({ name: "Kilo Code 3" });
  const at = "2026-01-01T10:00:00.000Z";

  await using screen = await render(
    <div className="flex h-[560px] w-[720px] flex-col">
      <TeamChat
        members={[deputy, worker]}
        leader={deputy}
        messages={[
          {
            id: "u",
            role: "user",
            text: "giao cho thằng 3 giải x+2=0 đi",
            at,
            recipientId: deputy.id,
            requestId: "u",
            visibility: "group",
          },
          {
            id: "d",
            role: "agent",
            text: "Đã giao cho Kilo Code 3.\n\n```\n@Kilo Code 3: Giải phương trình x + 2 = 0\n```",
            at,
            senderId: deputy.id,
            recipientId: null,
            requestId: "u",
            replyToId: "u",
            final: true,
            visibility: "group",
          },
          {
            id: "h",
            role: "agent",
            text: "@Kilo Code 3 Giải phương trình x + 2 = 0",
            at,
            senderId: deputy.id,
            recipientId: worker.id,
            requestId: "h",
            visibility: "group",
          },
          {
            id: "r",
            role: "agent",
            text: "x + 2 = 0 ⇒ x = −2",
            at,
            senderId: worker.id,
            recipientId: deputy.id,
            requestId: "h",
            replyToId: "h",
            final: true,
            visibility: "group",
          },
        ]}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
        environmentId={environmentId}
        gitCwd="/workspace"
      />
    </div>,
  );

  await expect.element(page.getByText("Đã giao cho Kilo Code 3.")).toBeVisible();
  // The hand-off line is its own message, so the deputy's reply does not repeat it.
  expect(screen.getByText("@Kilo Code 3: Giải phương trình x + 2 = 0").query()).toBeNull();
  await expect.element(page.getByText("→ @Kilo Code 3")).toBeVisible();
  await expect.element(page.getByText("→ @Kilo Code 1")).toBeVisible();
  await expect.element(page.getByText("x + 2 = 0 ⇒ x = −2")).toBeVisible();
  // The reply sits right under the hand-off, so it does not quote it again.
  expect(screen.getByText("@Kilo Code 3 Giải phương trình x + 2 = 0").all()).toHaveLength(1);
});

it("folds a long list of working members, and opens it again", async () => {
  const members = Array.from({ length: 5 }, (_, index) =>
    createAgent({ name: `Kilo Code ${index + 1}` }),
  );
  await using _screen = await render(
    <div className="flex h-[520px] w-[720px] flex-col">
      <TeamChat
        members={members}
        leader={members[0]!}
        messages={[]}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
        environmentId={environmentId}
        gitCwd="/workspace"
        working={{
          members: members.map((agent, index) => ({
            requestId: `r${index}`,
            agent,
            isManager: index === 0,
            stopping: false,
          })),
          onStop: () => {},
          onStopAll: () => {},
        }}
      />
    </div>,
  );

  // Folded, five members share one summary line, so no single name is picked out.
  await expect.element(page.getByText("5 members working")).toBeVisible();
  expect(page.getByText("@Kilo Code 2").query()).toBeNull();
  await userEvent.click(page.getByRole("button", { name: /5 members working/ }));
  const list = page.getByRole("list", { name: "Working now" });
  await expect.element(list.getByText("@Kilo Code 5")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Show less" }));
  expect(list.getByText("@Kilo Code 5").query()).toBeNull();
  await expect.element(page.getByText("5 members working")).toBeVisible();
});

it("shows who is working above the composer, each with Stop", async () => {
  const manager = createAgent({ name: "Kilo Code 1" });
  const worker = createAgent({ name: "Kilo Code 3" });
  const onStop = vi.fn();
  const onStopAll = vi.fn();
  const onOpen = vi.fn();
  await page.viewport(800, 480);

  await using _screen = await render(
    <div className="flex h-[420px] w-[720px] flex-col">
      <TeamChat
        members={[manager, worker]}
        leader={manager}
        messages={[]}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
        environmentId={environmentId}
        gitCwd="/workspace"
        working={{
          members: [
            { requestId: "r1", agent: manager, isManager: true, stopping: false },
            { requestId: "r3", agent: worker, isManager: false, stopping: false },
          ],
          onStop,
          onStopAll,
          onOpen,
        }}
      />
    </div>,
  );

  // Two members fold into one summary; expanding shows each with its own Watch and Stop.
  await userEvent.click(page.getByRole("button", { name: /2 members working/ }));
  await expect.element(page.getByText("(manager) is working…")).toBeVisible();
  // A row opens that member's live session, with its thinking, like the chat page.
  await userEvent.click(page.getByRole("button", { name: "Watch Kilo Code 3's session" }));
  expect(onOpen).toHaveBeenCalledWith(worker.id);
  await expect.element(page.getByText("is working…", { exact: true })).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Stop Kilo Code 3" }));
  expect(onStop).toHaveBeenCalledWith("r3");
  await userEvent.click(page.getByRole("button", { name: "Stop Kilo Code 1" }));
  expect(onStop).toHaveBeenLastCalledWith("r1");

  // With nothing typed, Send is Stop for the whole team. It asks first; one member's Stop did not.
  await userEvent.clear(page.getByRole("textbox"));
  await userEvent.click(page.getByRole("button", { name: "Stop all 2 running sessions" }));
  const confirm = page.getByRole("alertdialog");
  await expect.element(confirm.getByText("Stop all 2 running sessions?")).toBeVisible();
  await userEvent.click(confirm.getByRole("button", { name: "Keep working" }));
  expect(onStopAll).not.toHaveBeenCalled();
  await userEvent.click(page.getByRole("button", { name: "Stop all 2 running sessions" }));
  await userEvent.click(page.getByRole("alertdialog").getByRole("button", { name: "Stop all" }));
  expect(onStopAll).toHaveBeenCalledOnce();
  await userEvent.type(page.getByRole("textbox"), "one more thing");
  await expect.element(page.getByRole("button", { name: "Send message" })).toBeVisible();
  expect(page.getByRole("button", { name: "Stop all 2 running sessions" }).query()).toBeNull();
});

type TestMessage = {
  readonly id: string;
  readonly role: "user";
  readonly text: string;
  readonly at: string;
  readonly recipientId: string | null;
};

const longMessages = (count: number): ReadonlyArray<TestMessage> =>
  Array.from({ length: count }, (_, index) => ({
    id: `m${index + 1}`,
    role: "user" as const,
    text: `Message ${index + 1}`,
    at: new Date(Date.UTC(2026, 0, 1, 0, 0, index)).toISOString(),
    recipientId: null,
  }));

it("mounts a bounded window of a long team chat and reveals earlier messages", async () => {
  const lead = createAgent({ name: "Lead" });
  const messages = longMessages(300);
  await using screen = await render(
    <div className="flex h-96 min-h-0 flex-col">
      <TeamChat
        members={[lead]}
        leader={lead}
        messages={messages}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
      />
    </div>,
  );

  await expect.element(screen.getByText("Message 300", { exact: true })).toBeVisible();
  await expect.element(screen.getByText("Message 1", { exact: true })).not.toBeInTheDocument();
  const mounted = Array.from(document.querySelectorAll("div")).filter((element) =>
    /^Message \d+$/.test(element.textContent ?? ""),
  ).length;
  expect(mounted).toBeLessThan(300);

  const showEarlier = screen.getByRole("button", { name: /Show earlier messages/ });
  await expect.element(showEarlier).toBeVisible();
  await expect.element(screen.getByText("Message 1", { exact: true })).not.toBeInTheDocument();
});

it("offers a Load earlier messages control while older history remains", async () => {
  const lead = createAgent({ name: "Lead" });
  await using screen = await render(
    <div className="flex h-96 min-h-0 flex-col">
      <TeamChat
        members={[lead]}
        leader={lead}
        messages={longMessages(40)}
        hasOlder
        onLoadOlder={() => new Promise(() => {})}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
      />
    </div>,
  );

  await expect.element(screen.getByRole("button", { name: "Load earlier messages" })).toBeVisible();
});

it("shows a manager's answer after its hand-offs, with members' @names as tags", async () => {
  const manager = createAgent({ name: "Kilo Code 8" });
  const worker = createAgent({ name: "Kilo Code 5" });
  const onOpenAgent = vi.fn();
  const at = "2026-12-06T15:09:43.000Z";

  await using screen = await render(
    <div className="flex h-[560px] w-[720px] flex-col">
      <TeamChat
        members={[manager, worker]}
        leader={manager}
        messages={[
          {
            id: "u",
            role: "user",
            text: "continue",
            at,
            recipientId: manager.id,
            requestId: "u",
            visibility: "group",
          },
          {
            id: "answer",
            role: "agent",
            text: "Handed issue 280 to @Kilo Code 5.",
            at,
            senderId: manager.id,
            recipientId: null,
            requestId: "u",
            replyToId: "u",
            final: true,
            visibility: "group",
          },
          {
            id: "h",
            role: "agent",
            text: "@Kilo Code 5 Fix issue 280",
            at,
            senderId: manager.id,
            recipientId: worker.id,
            requestId: "h",
            visibility: "group",
          },
        ]}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={onOpenAgent}
        environmentId={environmentId}
        gitCwd="/workspace"
      />
    </div>,
  );

  const handoff = page.getByText("@Kilo Code 5 Fix issue 280");
  const answer = page.getByText("Handed issue 280 to @Kilo Code 5.");
  await expect.element(handoff).toBeVisible();
  await expect.element(answer).toBeVisible();
  const handoffTop = handoff.element().getBoundingClientRect().top;
  expect(answer.element().getBoundingClientRect().top).toBeGreaterThan(handoffTop);
  const tags = screen.getByRole("button", { name: "@Kilo Code 5" }).all();
  expect(tags.length).toBeGreaterThanOrEqual(2);
  await tags[0]!.click();
  expect(onOpenAgent).toHaveBeenCalledWith(worker.id);
});

it("keeps a draft per conversation when the composer unmounts", async () => {
  const lead = createAgent({ name: "Lead" });
  const key = "draft-test-conversation";
  {
    await using screen = await render(
      <div className="flex h-96 min-h-0 flex-col">
        <TeamChat
          draftKey={key}
          members={[lead]}
          leader={lead}
          messages={[]}
          onSendMessage={() => {}}
          onOpenTasks={() => {}}
          onOpenAgent={() => {}}
        />
      </div>,
    );
    await userEvent.type(screen.getByRole("textbox"), "half a message");
  }
  {
    await using screen = await render(
      <div className="flex h-96 min-h-0 flex-col">
        <TeamChat
          draftKey={key}
          members={[lead]}
          leader={lead}
          messages={[]}
          onSendMessage={() => {}}
          onOpenTasks={() => {}}
          onOpenAgent={() => {}}
        />
      </div>,
    );
    expect((screen.getByRole("textbox").element() as HTMLTextAreaElement).value).toBe(
      "half a message",
    );
  }
});

it("does not send while an IME is composing", async () => {
  const lead = createAgent({ name: "Lead" });
  const onSendMessage = vi.fn();
  await using screen = await render(
    <div className="flex h-96 min-h-0 flex-col">
      <TeamChat
        draftKey="ime-test"
        members={[lead]}
        leader={lead}
        messages={[]}
        onSendMessage={onSendMessage}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
      />
    </div>,
  );
  const composer = screen.getByRole("textbox").element() as HTMLTextAreaElement;
  await userEvent.type(composer, "xin ");

  // The browser's own composition, as a Vietnamese input method drives it.
  const session = cdp() as unknown as {
    send: (method: string, params: object) => Promise<unknown>;
  };
  const enters: boolean[] = [];
  composer.addEventListener("keydown", (event) => {
    if (event.key === "Enter") enters.push(event.isComposing);
  });
  await session.send("Input.imeSetComposition", {
    text: "chao",
    selectionStart: 4,
    selectionEnd: 4,
  });
  // The input method takes this Enter itself, so it comes with no text and key code 229.
  const enter = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 229 };
  await session.send("Input.dispatchKeyEvent", { type: "rawKeyDown", ...enter });
  await session.send("Input.dispatchKeyEvent", { type: "keyUp", ...enter });
  expect(enters).toEqual([true]);
  expect(onSendMessage).not.toHaveBeenCalled();

  await session.send("Input.insertText", { text: "chào" });
  await expect.element(composer).toHaveValue("xin chào");
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect(onSendMessage).toHaveBeenCalledExactlyOnceWith("xin chào", undefined),
  );
});

it("keeps line breaks in a user bubble", async () => {
  const lead = createAgent({ name: "Lead" });
  const messages = [
    { id: "m1", role: "user", text: "first line\nsecond line", at: new Date(0).toISOString() },
  ] as unknown as Parameters<typeof TeamChat>[0]["messages"];
  await using screen = await render(
    <div className="flex h-96 min-h-0 flex-col">
      <TeamChat
        members={[lead]}
        leader={lead}
        messages={messages}
        onSendMessage={() => {}}
        onOpenTasks={() => {}}
        onOpenAgent={() => {}}
      />
    </div>,
  );
  const bubble = screen.getByText(/first line/).element() as HTMLElement;
  expect(bubble.className).toContain("whitespace-pre-wrap");
  expect(bubble.textContent).toBe("first line\nsecond line");
});

it("keeps the draft box as tall as its unsent draft after the chat comes back", async () => {
  const lead = createAgent({ name: "Lead" });
  const chat = (
    <TeamChat
      draftKey="tall-draft"
      members={[lead]}
      leader={lead}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      environmentId={environmentId}
      gitCwd="/workspace"
    />
  );

  const first = await render(chat);
  const box = first.getByRole("textbox");
  const oneLine = (box.element() as HTMLTextAreaElement).offsetHeight;
  await userEvent.type(
    box,
    "line one{Shift>}{Enter}{/Shift}line two{Shift>}{Enter}{/Shift}line three",
  );
  const typed = (box.element() as HTMLTextAreaElement).offsetHeight;
  expect(typed).toBeGreaterThan(oneLine);
  // Another tab unmounts the chat; the draft stays in the store.
  await first[Symbol.asyncDispose]();

  await using second = await render(chat);
  const restored = second.getByRole("textbox");
  await expect.element(restored).toHaveValue("line one\nline two\nline three");
  expect((restored.element() as HTMLTextAreaElement).offsetHeight).toBe(typed);
});

it("shows a lone agent's approval above the composer while it waits", async () => {
  const solo = createAgent({ name: "Scout" });
  await using _screen = await render(
    <TeamChat
      members={[solo]}
      leader={solo}
      messages={[]}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
      environmentId={environmentId}
      gitCwd="/workspace"
      waitingAgents={[{ threadId: "thread-scout", name: "Scout" }]}
    />,
  );
  await expect.element(page.getByText("Requests from Scout in thread-scout")).toBeVisible();
});
