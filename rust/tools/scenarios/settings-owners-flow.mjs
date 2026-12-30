/**
 * One home, three servers: ortresd without Node, Node alone, and ortresd without Node again.
 * Each side writes settings, keybindings, a theme, an agent profile, an attachment and a linked
 * pull request, and the other side must read the same values.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { commandsOf } from "./commands.mjs";
import { sleep, unwrapExit } from "./harness.mjs";
import { ANSWERS, expect, expectEqual, threadFlow } from "./thread-flows.mjs";

const THEME_RUST =
  '{"name":"owners-rust","appearance":"dark","canvas":"#101418","accent":"#5aa9e6"}\n';
const THEME_NODE =
  '{"name":"owners-node","appearance":"light","canvas":"#f7f7f5","accent":"#c2410c"}\n';

const dispatch = async (client, command) =>
  unwrapExit(await client.request("orchestration.dispatchCommand", command), command.type);

async function upload(flow, name, bytes) {
  const { client, backend } = flow.context;
  const file = { type: "file", name, mimeType: "text/plain", sizeBytes: bytes.length };
  const issued = unwrapExit(
    await client.request("attachments.createUploadUrl", file),
    "attachments.createUploadUrl",
  );
  return fetch(`${backend.origin}${issued.relativeUrl}`, { method: "POST", body: bytes }).then(
    (stored) => {
      expect(stored.ok, `The upload of ${name}`, stored.status);
      return { ...file, id: issued.attachmentId };
    },
  );
}

function contextOf(attachments) {
  return {
    version: 1,
    records: attachments.map(({ type, id, name, mimeType, sizeBytes }, index) => ({
      version: 1,
      kind: type,
      contextId: `${type}_${index}`,
      label: name,
      attachmentId: id,
      name,
      mimeType,
      sizeBytes,
    })),
  };
}

function firstOfStream(client, tag, payload) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      subscription?.interrupt();
      reject(new Error(`No first value from ${tag}`));
    }, 20_000);
    let subscription;
    subscription = client.stream(
      tag,
      payload,
      (item) => {
        clearTimeout(timer);
        subscription.interrupt();
        resolve(item);
      },
      (exit) => {
        clearTimeout(timer);
        reject(new Error(`${tag} ended before a value: ${JSON.stringify(exit)}`));
      },
    );
  });
}

function filesOf(flow) {
  const folder = NodePath.join(flow.home, "userdata", "attachments");
  if (!NodeFS.existsSync(folder)) return [];
  return NodeFS.readdirSync(folder)
    .map((name) => ({
      name: name.replaceAll(/[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}/g, "<ID>"),
      content: NodeCrypto.createHash("sha256")
        .update(NodeFS.readFileSync(NodePath.join(folder, name)))
        .digest("base64url"),
    }))
    .sort((a, b) => (JSON.stringify(a) < JSON.stringify(b) ? -1 : 1));
}

function settingsFile(flow) {
  return JSON.parse(
    NodeFS.readFileSync(NodePath.join(flow.home, "userdata", "settings.json"), "utf8"),
  );
}

function secretText(flow) {
  const path = NodePath.join(flow.home, "userdata", "secrets", "voice-cloud-openai.bin");
  return NodeFS.existsSync(path) ? NodeFS.readFileSync(path, "utf8") : null;
}

function writeUserSetting(flow, value) {
  const path = NodePath.join(flow.home, "userdata", "settings.json");
  const settings = JSON.parse(NodeFS.readFileSync(path, "utf8"));
  settings.ownerHandWritten = { kept: value };
  NodeFS.writeFileSync(path, `${JSON.stringify(settings, null, 2)}\n`);
}

const settingsOwnersFlow = threadFlow("settings-owners", async (flow, record) => {
  const userdata = () => NodePath.join(flow.home, "userdata");
  const updateSettings = async (patch) =>
    unwrapExit(
      await flow.client.request("server.updateSettings", { patch }),
      "server.updateSettings",
    );
  const keybindings = async () => {
    const config = unwrapExit(
      await flow.client.request("server.getConfig", {}),
      "server.getConfig",
    );
    const rules = (config.keybindings ?? []).filter((rule) => ["f7", "f8"].includes(rule.key));
    const file = JSON.parse(
      NodeFS.readFileSync(NodePath.join(userdata(), "keybindings.json"), "utf8"),
    );
    return { config: rules, file: file.filter((rule) => ["f7", "f8"].includes(rule.key)) };
  };
  const profiles = async () => {
    const snapshot = await firstOfStream(flow.client, "agentProfiles.subscribe", {});
    return snapshot.profiles
      .map(({ id, name, description, instructions }) => ({ id, name, description, instructions }))
      .sort((a, b) => (a.id < b.id ? -1 : 1));
  };
  const theme = async () => {
    const t3 = commandsOf(flow.context.backend, flow.context.repoRoot);
    const folder = NodePath.join(userdata(), "themes");
    const files = NodeFS.existsSync(folder)
      ? NodeFS.readdirSync(folder)
          .filter((name) => name.startsWith("owners-"))
          .map((name) => ({
            name,
            content: NodeFS.readFileSync(NodePath.join(folder, name), "utf8"),
          }))
          .sort((a, b) => (a.name < b.name ? -1 : 1))
      : [];
    return {
      defaultTheme: settingsFile(flow).defaultTheme ?? null,
      files,
      show: await t3.ok(["theme", "show"]),
    };
  };
  const linkPullRequest = async (number) => {
    const pullRequest = {
      host: "git.example.invalid",
      repository: "acme/app",
      number,
      url: `https://git.example.invalid/acme/app/pull/${number}`,
      source: "manual",
    };
    await dispatch(flow.client, {
      type: "thread.pull-request.link",
      commandId: flow.id(`link-${number}`),
      threadId: thread.id,
      ...pullRequest,
    });
    await waitLinked(number);
    return pullRequest;
  };
  const unlinkPullRequest = async (number) => {
    await dispatch(flow.client, {
      type: "thread.pull-request.unlink",
      commandId: flow.id(`unlink-${number}`),
      threadId: thread.id,
      host: "git.example.invalid",
      repository: "acme/app",
      number,
    });
    await waitLinked(null);
  };
  const waitLinked = async (number) => {
    for (let tries = 0; tries < 200; tries += 1) {
      const numbers =
        (await thread.projection()).thread.pullRequests?.map((link) => link.number) ?? [];
      if (number === null ? numbers.length === 0 : numbers.includes(number)) return;
      await sleep(50);
    }
    throw new Error(`The thread never linked pull request ${number}`);
  };
  // The flows of one run share a home. `relay-and-sign-in` signs out there and leaves an entry in
  // `sourceControlHosts`, but it does not run where ortresd has the threads.
  const snapshot = async (label) => {
    const projection = await thread.projection();
    const { sourceControlHosts: _leftByOthers, ...rpc } = unwrapExit(
      await flow.client.request("server.getSettings", {}),
      "server.getSettings",
    );
    const value = {
      settings: {
        file: {
          base: settingsFile(flow).addProjectBaseDirectory ?? null,
          handWritten: settingsFile(flow).ownerHandWritten ?? null,
          theme: settingsFile(flow).defaultTheme ?? null,
        },
        secret: secretText(flow),
        rpc,
      },
      keybindings: await keybindings(),
      theme: await theme(),
      profiles: await profiles(),
      files: filesOf(flow),
      attachments: projection.messages
        .filter((message) => message.attachments?.length)
        .map((message) => ({
          text: message.text,
          attachments: message.attachments.map(({ type, name, mimeType, sizeBytes }) => ({
            type,
            name,
            mimeType,
            sizeBytes,
          })),
        })),
      pullRequests: (projection.thread.pullRequests ?? [])
        .map(({ host, repository, number, url, source }) => ({
          host,
          repository,
          number,
          url,
          source,
        }))
        .sort((a, b) => (a.number < b.number ? -1 : 1)),
    };
    record(label, value);
    return value;
  };

  const thread = await flow.thread("owners", ANSWERS);
  const t3Rust = commandsOf(flow.context.backend, flow.context.repoRoot);
  const rustTheme = NodePath.join(flow.context.backend.tmp, "owners-rust.json");
  NodeFS.writeFileSync(rustTheme, THEME_RUST);

  // ortresd without Node writes every kind of state.
  await updateSettings({
    addProjectBaseDirectory: "~/from-rust",
    cloudSpeechCredentials: { openai: "secret-from-rust" },
  });
  writeUserSetting(flow, "from-rust");
  unwrapExit(
    await flow.client.request("server.upsertKeybinding", {
      key: "f7",
      command: "terminal.toggle",
    }),
    "server.upsertKeybinding",
  );
  await t3Rust.ok(["theme", "set", rustTheme]);
  unwrapExit(
    await flow.client.request("agentProfiles.create", {
      name: "Owners Rust",
      description: "Written by ortresd without Node.",
      instructions: "Read the Rust state.",
    }),
    "agentProfiles.create",
  );
  const rustFile = await upload(flow, "owners-rust.txt", Buffer.from("Written by Rust"));
  await thread.send("rust-file", {
    text: "The file from Rust",
    attachments: [rustFile],
    context: contextOf([rustFile]),
  });
  await thread.over("rust-file");
  await linkPullRequest(7);
  await flow.quiet();
  const writtenByRust = await snapshot("rust wrote");

  // Node alone reads it.
  await flow.restart({ nodeAlone: true });
  const readByNode = await snapshot("node reads rust");
  expectEqual(readByNode.settings.file.base, "~/from-rust", "Node reads the Rust setting");
  expectEqual(readByNode.settings.secret, "secret-from-rust", "Node reads the Rust secret");
  expectEqual(
    readByNode.settings.file.handWritten,
    writtenByRust.settings.file.handWritten,
    "Node keeps the hand-written setting",
  );
  expectEqual(readByNode.keybindings, writtenByRust.keybindings, "Node reads the Rust keybinding");
  expectEqual(
    readByNode.theme.defaultTheme,
    writtenByRust.theme.defaultTheme,
    "Node reads the Rust theme",
  );
  expectEqual(readByNode.profiles, writtenByRust.profiles, "Node reads the Rust profile");
  expectEqual(readByNode.files, writtenByRust.files, "Node reads the Rust attachment");
  expectEqual(
    readByNode.pullRequests,
    writtenByRust.pullRequests,
    "Node reads the Rust pull request",
  );

  // Node writes its own values and changes the Rust ones.
  const t3Node = commandsOf(flow.context.backend, flow.context.repoRoot);
  const nodeTheme = NodePath.join(flow.context.backend.tmp, "owners-node.json");
  NodeFS.writeFileSync(nodeTheme, THEME_NODE);
  await updateSettings({
    addProjectBaseDirectory: "~/from-node",
    cloudSpeechCredentials: { openai: "secret-from-node" },
  });
  record("hand key after Node update", settingsFile(flow).ownerHandWritten ?? null);
  writeUserSetting(flow, "from-rust");
  unwrapExit(
    await flow.client.request("server.upsertKeybinding", {
      key: "f8",
      command: "sidebar.toggle",
    }),
    "server.upsertKeybinding",
  );
  await t3Node.ok(["theme", "set", nodeTheme]);
  unwrapExit(
    await flow.client.request("agentProfiles.create", {
      name: "Owners Node",
      description: "Written by Node alone.",
      instructions: "Read the Node state.",
    }),
    "agentProfiles.create",
  );
  const nodeFile = await upload(flow, "owners-node.txt", Buffer.from("Written by Node"));
  await thread.send("node-file", {
    text: "The file from Node",
    attachments: [nodeFile],
    context: contextOf([nodeFile]),
  });
  await thread.over("node-file");
  await unlinkPullRequest(7);
  await linkPullRequest(8);
  await flow.quiet();
  const writtenByNode = await snapshot("node wrote");

  // ortresd without Node reads what Node wrote.
  await flow.restart({});
  const readAgain = await snapshot("rust reads node");
  expectEqual(readAgain.settings.file.base, "~/from-node", "Rust reads the Node setting");
  expectEqual(readAgain.settings.secret, "secret-from-node", "Rust reads the Node secret");
  expectEqual(
    readAgain.settings.file.handWritten,
    writtenByRust.settings.file.handWritten,
    "Rust keeps the hand-written setting",
  );
  expectEqual(readAgain.keybindings, writtenByNode.keybindings, "Rust reads the Node keybinding");
  expectEqual(
    readAgain.theme.defaultTheme,
    writtenByNode.theme.defaultTheme,
    "Rust reads the Node theme",
  );
  expectEqual(readAgain.profiles, writtenByNode.profiles, "Rust reads the Node profiles");
  expectEqual(readAgain.files, writtenByNode.files, "Rust reads the Node attachment");
  expectEqual(
    readAgain.pullRequests.map((link) => link.number),
    [8],
    "Rust reads the Node pull request",
  );
});

export const settingsOwnersFlows = [settingsOwnersFlow];
