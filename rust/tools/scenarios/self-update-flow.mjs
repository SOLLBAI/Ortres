import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeEvents from "node:events";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const UPDATE = "server.updateServer";
const UPDATE_WITH_PROGRESS = "server.updateServerWithProgress";
const windows = process.platform === "win32";

/** Asks for the update of a stream, and answers its events and how it ended. */
function progressOf(client, payload) {
  const events = [];
  return new Promise((resolve) => {
    const onValue = (event) => events.push(event);
    client.stream(UPDATE_WITH_PROGRESS, payload, onValue, (exit) => resolve({ events, exit }));
  });
}

/** What the server sent, one message at a time. */
function inbox() {
  const messages = [];
  const arrived = new NodeEvents.EventEmitter();
  return {
    push(message) {
      messages.push(message);
      arrived.emit("message");
    },
    async next() {
      while (messages.length === 0) {
        await NodeEvents.once(arrived, "message", { signal: AbortSignal.timeout(60_000) });
      }
      return messages.shift();
    },
  };
}

/**
 * The archive of a `t3` that only answers the preflight, with what `answer` says. On Windows it
 * is Node itself, and `preload` answers.
 */
function makeArchive(folder, version, answer) {
  const stem = `t3-${version}`;
  const staging = NodePath.join(folder, stem);
  NodeFS.mkdirSync(staging, { recursive: true });
  const result = JSON.stringify({ version, ...answer });
  if (windows) {
    NodeFS.copyFileSync(process.execPath, NodePath.join(staging, "t3.exe"));
    NodeFS.writeFileSync(NodePath.join(staging, "preflight.json"), result);
  } else {
    NodeFS.writeFileSync(NodePath.join(staging, "t3"), `#!/bin/sh\necho '${result}'\n`, {
      mode: 0o755,
    });
  }
  const archive = NodePath.join(folder, `${stem}.tar`);
  const tar = windows ? NodePath.join(process.env.SystemRoot, "System32", "tar.exe") : "tar";
  NodeChildProcess.execFileSync(tar, ["-cf", archive, stem], { cwd: folder });
  return archive;
}

const PRELOAD = `
if (process.argv[1]?.endsWith("__service-preflight")) {
  const folder = require("node:path").dirname(process.execPath);
  process.stdout.write(require("node:fs").readFileSync(folder + "/preflight.json", "utf8"));
  process.exit(0);
}
`;

/** A release source on this machine with the versions of `answers`. */
async function startReleases(folder, answers) {
  const files = new Map();
  for (const [version, answer] of Object.entries(answers)) {
    const archive = makeArchive(folder, version, answer);
    const digest = NodeCrypto.hash("sha256", NodeFS.readFileSync(archive));
    const name = `t3-${version}-${process.platform}-${process.arch}.${windows ? "zip" : "tar.gz"}`;
    files.set(`/v${version}/SHA256SUMS`, Buffer.from(`${digest}  ${name}\n`));
    files.set(`/v${version}/${name}`, archive);
  }
  files.set("/v96.0.0/SHA256SUMS", Buffer.from(""));
  const server = NodeHttp.createServer((request, response) => {
    const file = files.get(request.url);
    if (file === undefined) {
      response.writeHead(404).end("missing");
    } else if (typeof file === "string") {
      response.writeHead(200, { "content-length": NodeFS.statSync(file).size });
      NodeFS.createReadStream(file).pipe(response);
    } else {
      response.end(file);
    }
  });
  server.listen(0, "127.0.0.1");
  await NodeEvents.once(server, "listening");
  const host = `127.0.0.1:${server.address().port}`;
  return {
    url: `http://${host}`,
    mask: (value) => JSON.parse(JSON.stringify(value).replaceAll(host, "<RELEASES>")),
    async close() {
      server.closeAllConnections();
      server.close();
      await NodeEvents.once(server, "close");
    },
  };
}

/** The updates of a server that a service launcher started, over a fake launcher and release. */
export const serviceUpdateFlow = {
  name: "service-update",
  async run({ backend: { backend }, startPeer, repoRoot }, record) {
    const { version } = JSON.parse(
      NodeFS.readFileSync(NodePath.join(repoRoot, "apps/server/package.json"), "utf8"),
    );
    let releases;
    let server;
    const folder = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-releases-"));
    try {
      releases = await startReleases(folder, {
        "99.0.0": { status: "ready", launcherProtocol: 4 },
        "97.0.0": { status: "blocked", reason: "This database is too new." },
      });
      const preload = NodePath.join(folder, "preload.cjs");
      NodeFS.writeFileSync(preload, PRELOAD);
      server = await startPeer({
        // Only Node's own process can have the launcher's channel.
        backend: backend === "node" ? "node" : "t3",
        launcher: true,
        prepare: () => ({
          env: {
            ORTRES_RELEASE_BASE_URL: releases.url,
            T3_SERVICE_LAUNCHER_CONTEXT: JSON.stringify({ protocol: 4, childVersion: version }),
            ...(windows ? { NODE_OPTIONS: `--require ${preload.replaceAll("\\", "/")}` } : {}),
          },
        }),
      });
      const { client, child, home } = server;
      const launcher = inbox();
      child.on("message", launcher.push);
      const asked = async () => {
        const { dbPath, ...request } = await launcher.next();
        return { ...request, dbPath: NodePath.relative(home, dbPath).replaceAll("\\", "/") };
      };
      const update = (payload) => client.request(UPDATE, payload).then(releases.mask);

      record("not a version", await update({ targetVersion: "latest" }));
      const nightly = "99.0.0-nightly.20261028.1";
      record("a track without its migrations", await update({ targetVersion: nightly }));
      record(
        "a track with too few migrations",
        await update({ targetVersion: nightly, targetDatabaseMigration: 1 }),
      );
      record("a release that is missing", await update({ targetVersion: "98.0.0" }));
      record("a release without this machine", await update({ targetVersion: "96.0.0" }));
      record("a release that refuses", await update({ targetVersion: "97.0.0" }));
      const versions = NodePath.join(home, "runtime", "versions");
      record("nothing stays of them", NodeFS.readdirSync(versions));
      record(
        "a staged release",
        await progressOf(client, { targetVersion: "99.0.0", stageOnly: true }),
      );
      record("it is installed", NodeFS.readdirSync(versions));

      const rejected = progressOf(client, { targetVersion: "99.0.0" });
      record("the launcher is asked", await asked());
      record("a second update", await update({ targetVersion: "99.0.0" }));
      child.send({ type: "update-rejected", reason: "Another server update is already pending." });
      record("the launcher refuses", await rejected);

      const accepted = progressOf(client, { targetVersion: "99.0.0" });
      record("the launcher is asked again", await asked());
      const marker = NodePath.join(home, "runtime", "desktop-update-in-progress");
      record("no marker yet", NodeFS.existsSync(marker));
      child.send({ type: "update-accepted", updateId: "update-1" });
      record("the launcher accepts", await accepted);
      record("the marker", NodeFS.existsSync(marker));
      record("an update after it", await update({ targetVersion: "99.0.0" }));
      const commit = await client.request("server.commitDesktopUpdate", { requestId: "none" });
      record("no desktop update to commit", commit);
    } finally {
      await server?.stop();
      await releases?.close();
      NodeFS.rmSync(folder, { recursive: true, force: true });
    }
  },
};

const state = (status, extra = {}) => ({
  enabled: true,
  status,
  channel: "latest",
  currentVersion: "1.0.0",
  hostArch: "x64",
  appArch: "x64",
  runningUnderArm64Translation: false,
  availableVersion: null,
  downloadedVersion: null,
  releaseNotes: [],
  omittedReleaseCount: 0,
  downloadPercent: null,
  checkedAt: null,
  message: null,
  errorContext: null,
  canRetry: false,
  ...extra,
});

/** The updates of a server that the desktop app started, over a fake app. */
export const desktopUpdateFlow = {
  name: "desktop-update",
  async run({ backend: { backend }, startPeer }, record) {
    const server = await startPeer({
      backend: backend === "node" ? "node" : "desktop",
      desktopHost: true,
    });
    try {
      const { client, child } = server;
      const [reports, control] = child.stdio.slice(4);
      const app = inbox();
      NodeReadline.createInterface({ input: control }).on("line", (line) => {
        const message = JSON.parse(line);
        if (message.type.endsWith("DesktopUpdate")) app.push(message);
      });
      const report = (requestId, status, { state: extra, ...fields } = {}) => {
        const message = { version: 1, type: "desktopUpdateStatus", requestId, ...fields };
        reports.write(`${JSON.stringify({ ...message, state: state(status, extra) })}\n`);
      };

      const prepared = progressOf(client, { targetVersion: "1.2.0" });
      const request = await app.next();
      record("the app is asked", request);
      record("a second update", await client.request(UPDATE, { targetVersion: "1.2.0" }));
      report("another", "downloaded");
      report(request.requestId, "checking");
      report(request.requestId, "downloading", { state: { downloadPercent: 5 } });
      report(request.requestId, "downloading", { state: { downloadPercent: 50 } });
      report(request.requestId, "downloaded", { state: { downloadedVersion: "1.2.0" } });
      report(request.requestId, "downloaded", {
        outcome: "ready-to-install",
        state: { downloadedVersion: "1.2.0" },
      });
      record("the update is prepared", await prepared);

      const nightly = { targetVersion: "9.0.0-nightly.20261028.1", channel: "nightly" };
      record("a track without its migrations", await client.request(UPDATE, nightly));
      const switched = client.request(UPDATE, { targetVersion: "1.2.0", channel: "latest" });
      const track = await app.next();
      record("the app is asked for a track", track);
      report(track.requestId, "up-to-date", { outcome: "up-to-date" });
      record("the app is on it already", await switched);

      const failed = client.request(UPDATE, { targetVersion: "1.2.0" });
      const message = "The build is on another track.";
      report((await app.next()).requestId, "error", {
        outcome: "failed",
        state: { message, trackMismatch: { buildChannel: "nightly" } },
      });
      record("the app refuses", await failed);

      const left = client.stream(UPDATE, { targetVersion: "1.2.0" }, () => {});
      const { requestId } = await app.next();
      left.interrupt();
      const cancelled = await app.next();
      record("a caller that leaves", {
        type: cancelled.type,
        same: cancelled.requestId === requestId,
      });

      const commit = client.request("server.commitDesktopUpdate", { requestId: request.requestId });
      const committed = await app.next();
      record("the app installs", committed);
      report(committed.requestId, "error", { outcome: "failed", reason: "The disk is full." });
      record("the install failed", await commit);
    } finally {
      await server.stop();
    }
  },
};
