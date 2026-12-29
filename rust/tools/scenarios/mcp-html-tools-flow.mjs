import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, launchThread, makeIds } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep } from "./harness.mjs";
import { AGENT, call, door, holderProvider, noteNodeCalls } from "./mcp-endpoint-flow.mjs";
import { wordedHere } from "./mcp-protocol-flow.mjs";

const WAIT_MS = 30_000;
/** The random part of an attachment's name. */
const PAGE_ID = /[A-Za-z0-9_-]+-html(?=[\\"])/gu;
/** One transparent pixel. */
const PIXEL =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
const CARD =
  '<!doctype html><style>body{margin:0;background:Canvas}p{height:120px;margin:0}</style><p>Card</p><script>console.log("drawn")</script>';

/** The browser the server would have installed, as a script that starts `executable`. */
function plantBrowser(repoRoot, home, executable) {
  const source = NodeFS.readFileSync(
    NodePath.join(repoRoot, "rust/crates/ortresd/src/preview/preview_browser/mod.rs"),
    "utf8",
  );
  const version = /VERSION: &str = "([^"]+)"/u.exec(source)?.[1];
  if (version === undefined) throw new Error("No browser version found");
  for (const platform of ["mac-arm64", "mac-x64", "linux64", "linux-arm64"]) {
    const folder = NodePath.join(home, "tools", "chrome-headless-shell", platform, version);
    NodeFS.mkdirSync(folder, { recursive: true });
    NodeFS.writeFileSync(
      NodePath.join(folder, "chrome-headless-shell"),
      `#!/bin/sh\nexec '${executable}' "$@"\n`,
      { mode: 0o755 },
    );
  }
}

/**
 * `html_render` and `html_preview` of `/mcp`, called as an agent with full access and as one
 * without, with the pages they stored. With `ORTRES_TEST_HEADLESS_SHELL` naming a Chrome headless
 * shell both servers also measure and capture; without it no browser is installed.
 */
export const mcpHtmlToolsFlow = {
  name: "mcp-html-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const browser = process.env.ORTRES_TEST_HEADLESS_SHELL;
    const ids = makeIds();
    let step = 500;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    let files;
    const server = await startPeer({
      prepare(folder) {
        files = {
          door: NodePath.join(folder, "door.json"),
          release: NodePath.join(folder, "release"),
          inNode: NodePath.join(folder, "node-calls.txt"),
        };
        if (browser) plantBrowser(repoRoot, NodePath.join(folder, "home"), browser);
        return {
          env: noteNodeCalls(files.inNode),
          settings: {
            projectSettingsFolded: true,
            defaultModelSelection: AGENT,
            providerInstances: { [AGENT.instanceId]: holderProvider(repoRoot, files) },
          },
        };
      },
    });
    const { client } = server;
    const userdata = NodePath.join(server.home, "userdata");
    const hasNode = server.backend !== "without-node";
    const takenOver =
      hasNode &&
      server.backend !== "node" &&
      NodeFS.existsSync(NodePath.join(userdata, "orchestration-backups", "current.json"));
    const mask = createPathMask([["TMP", server.tmp]]);
    const even = (value) => JSON.parse(mask(JSON.stringify(value)).replaceAll(PAGE_ID, "<PAGE>"));
    const misplaced = [];
    let requests = 0;

    /** One `tools/call`. `node`: ortresd leaves it to Node. */
    const ask = async (who, name, args, as, node = false) => {
      const id = ++requests;
      const answer = await who.session.post(call(id, name, args));
      const reached =
        NodeFS.existsSync(files.inNode) &&
        NodeFS.readFileSync(files.inNode, "utf8").includes(`${who.session.id} ${id} `);
      const goesToNode = takenOver ? node && !wordedHere(answer.body) : hasNode;
      if (reached !== goesToNode) {
        misplaced.push(`${as} (${who.name}): answered by ${reached ? "Node" : "ortresd"}`);
      }
      // STATUS_BREAKPOINT, with which Chrome gives up when its sandbox may not start.
      if (answer.body.includes("exit code 2147483651")) {
        throw new Error(
          `Chrome's sandbox cannot start from ${server.home}. This folder inherits a permission for a single app package, as icacls shows. Set TEMP to a folder without one, or leave the browser out.`,
        );
      }
      const { result, error } = JSON.parse(answer.body);
      record(`${as} (${who.name})`, even({ status: answer.status, result: result ?? error }));
      return result?.structuredContent;
    };
    /** The page a render stored. */
    const storedPage = (answer) =>
      even(
        NodeFS.readFileSync(
          NodePath.join(userdata, "attachments", `${answer.htmlRender.attachmentId}.html`),
          "utf8",
        ),
      );
    const agent = async (name, runtimeMode) => {
      await launchThread(client, {
        commandId: nextId(),
        threadId: nextId(),
        projectId: ids.projectId,
        title: name,
        modelSelection: AGENT,
        runtimeMode,
        initialMessage: { messageId: nextId(), text: "Hold the turn", attachments: [] },
      });
      const deadline = Date.now() + WAIT_MS;
      while (!NodeFS.existsSync(files.door)) {
        if (Date.now() > deadline) throw new Error(`Timed out waiting for the ${name} agent`);
        await sleep(50);
      }
      const { url, authorization } = JSON.parse(NodeFS.readFileSync(files.door, "utf8"));
      NodeFS.rmSync(files.door);
      return { name, session: await door({ url, mask }, authorization).open() };
    };

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-html"));
      await createProject(client, ids, workspace, "HTML tools");
      const inWorkspace = (name) => NodePath.join(workspace, name);
      const ownFile = NodePath.join(userdata, "secrets", "own.html");
      NodeFS.writeFileSync(inWorkspace("dot.png"), Buffer.from(PIXEL, "base64"));
      NodeFS.writeFileSync(
        inWorkspace("page.html"),
        `<!doctype html><title>Report</title><img src="${inWorkspace("dot.png")}" alt="Dot">`,
      );
      NodeFS.writeFileSync(
        inWorkspace("missing.html"),
        `<!doctype html><img src="${inWorkspace("gone.png")}">`,
      );
      NodeFS.writeFileSync(
        inWorkspace("tall.html"),
        "<!doctype html><style>p{height:100vh}</style><p>Tall</p>",
      );
      NodeFS.writeFileSync(inWorkspace("fragment.html"), "<p>No document</p>");
      NodeFS.writeFileSync(inWorkspace("notes.txt"), "<!doctype html><p>Not a page</p>");
      NodeFS.symlinkSync(inWorkspace("notes.txt"), inWorkspace("link.html"));
      NodeFS.writeFileSync(inWorkspace("one.html"), "<!doctype html><p>Two names</p>");
      NodeFS.linkSync(inWorkspace("one.html"), inWorkspace("two.html"));
      NodeFS.writeFileSync(ownFile, "<!doctype html><p>The server's own</p>");

      const full = await agent("full", "full-access");
      const narrow = await agent("narrow", "approval-required");
      const title = "Card";
      const height = 200;

      record(
        "render.html.page",
        storedPage(await ask(full, "html_render", { html: CARD, title, height }, "render.html")),
      );
      record(
        "render.path.page",
        storedPage(
          await ask(
            full,
            "html_render",
            { path: inWorkspace("page.html"), title: "  Report  ", height: 1 },
            "render.path",
          ),
        ),
      );
      await ask(full, "html_render", { html: CARD, title, height: 1e6 }, "render.tooHigh");
      await ask(narrow, "html_render", { html: CARD, title, height }, "render.html");

      const path = inWorkspace("page.html");
      const refused = {
        both: { html: CARD, path },
        neither: {},
        missingImage: { path: inWorkspace("missing.html") },
        viewportHeight: { path: inWorkspace("tall.html") },
        notHtml: { path: inWorkspace("notes.txt") },
        linkToOther: { path: inWorkspace("link.html") },
        serverFile: { path: ownFile },
        fragment: { path: inWorkspace("fragment.html") },
        absent: { path: inWorkspace("absent.html") },
        relative: { path: "page.html" },
        twoNames: { path: inWorkspace("two.html") },
        share: { path: "//localhost/share/page.html" },
      };
      if (NodePath.sep === "\\") {
        NodeFS.symlinkSync(NodePath.join(userdata, "secrets"), inWorkspace("junction"), "junction");
        Object.assign(refused, {
          device: { path: `\\\\?\\${path}` },
          ownThroughJunction: { path: inWorkspace("junction\\own.html") },
        });
      }
      for (const [name, page] of Object.entries(refused)) {
        await ask(full, "html_render", { ...page, title, height }, `render.${name}`);
        // This page renders without its image, for which Node would download a browser.
        if (name !== "missingImage" || browser) {
          await ask(full, "html_preview", page, `preview.${name}`);
        }
      }
      await ask(narrow, "html_render", { path, title, height }, "render.path");
      await ask(narrow, "html_preview", { path }, "preview.path");
      await ask(full, "html_render", { html: CARD, title, height, extra: 1 }, "render.extra", true);
      await ask(full, "html_render", { html: CARD, title }, "render.noHeight", true);
      await ask(full, "html_preview", { html: "" }, "preview.empty", true);

      if (browser) {
        await ask(full, "html_preview", { html: CARD }, "preview.html");
        await ask(full, "html_preview", { html: CARD, appearance: "dark" }, "preview.dark");
        await ask(full, "html_preview", { path, width: 320 }, "preview.path");
      }
    } finally {
      NodeFS.writeFileSync(files.release, "");
      await server.stop();
    }
    // Were the witness to see nothing, ortresd would seem to have answered everything.
    if (server.backend === "node" && misplaced.length > 0) {
      throw new Error(`The witness missed calls: ${misplaced.join("; ")}`);
    }
    record("calls that ran in the wrong server", misplaced);
  },
};
