// The browser profiles clients report: the saved catalog is the union of the clients that are
// still connected, and a clear removes a profile's data whoever answers it.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createRpcClient, sleep } from "./harness.mjs";

const REPORT = "preview.reportProfiles";
const CLEAR = "preview.clearProfile";

async function connect({ origin, token }) {
  const response = await fetch(`${origin}/api/auth/websocket-ticket/rpc`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}` },
  });
  const { ticket } = await response.json();
  const url = new URL("/ws", origin.replace(/^http/, "ws"));
  url.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`;
  const client = createRpcClient(url.toString());
  await client.ready;
  return client;
}

const report = (client, ids) =>
  client.request(REPORT, {
    profiles: ids.map((id) => ({ id, name: id, kind: "persistent" })),
    defaultProfileId: ids[0] ?? "default",
  });

export const previewProfilesFlow = {
  name: "preview-profiles",
  async run({ startPeer }, record) {
    const server = await startPeer();
    const clients = [];
    try {
      const browser = NodePath.join(server.home, "userdata", "server-browser");
      const saved = () =>
        JSON.parse(NodeFS.readFileSync(NodePath.join(browser, "reported-profiles.json"), "utf8"));
      const folder = (id) => NodePath.join(browser, "profiles", id);
      const reporting = await connect(server);
      const clearing = await connect(server);
      clients.push(reporting, clearing);

      record("first.report", await report(reporting, ["work"]));
      record("first.saved", saved());
      record("second.report", await report(clearing, ["play"]));
      record("second.saved", saved());

      for (const id of ["work", "play"]) {
        NodeFS.mkdirSync(NodePath.join(folder(id), "Default"), { recursive: true });
      }
      record("clear.work", await clearing.request(CLEAR, { profileId: "work" }));
      record("clear.kept", {
        work: NodeFS.existsSync(folder("work")),
        play: NodeFS.existsSync(folder("play")),
      });
      record("clear.again", await clearing.request(CLEAR, { profileId: "work" }));
      record("clear.incognito", await clearing.request(CLEAR, { profileId: "incognito" }));
      record("clear.refused", (await clearing.request(CLEAR, { profileId: " " }))._tag);
      record("report.refused", (await report(clearing, [" "]))._tag);
      // Clearing data leaves what clients reported.
      record("cleared.saved", saved());

      reporting.close();
      // The server learns of the closed socket a moment later, and saves at the next report.
      const deadline = Date.now() + 30_000;
      for (;;) {
        await report(clearing, ["play"]);
        if (!saved().profiles.some((profile) => profile.id === "work")) break;
        if (Date.now() > deadline) throw new Error(`Still listed: ${JSON.stringify(saved())}`);
        await sleep(100);
      }
      record("disconnected.saved", saved());

      clearing.close();
      record("last.report", await report(server.client, []));
    } finally {
      for (const client of clients) client.close();
      await server.stop();
    }
  },
};
