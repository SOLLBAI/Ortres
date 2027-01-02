// @effect-diagnostics nodeBuiltinImport:off globalDate:off globalFetch:off -- plain requests to a server on this machine.
// Plays the native app towards its keeper, which starts and ends the app's own server
// (rust/crates/ortres-app/src/app/local_server/{protocol,keeper,sign_in}.rs).
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeReadline from "node:readline";
import * as NodeTimersPromises from "node:timers/promises";

import { DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS } from "@ortres/shared/desktopBootstrapToken";

const REQUEST_TIMEOUT_MS = 10_000;

interface Secrets {
  readonly bootstrap: string;
  readonly token: string;
  readonly readiness: string;
}

type KeeperEvent =
  | { readonly event: "progress"; readonly message: string }
  | { readonly event: "ready"; readonly address: string }
  | { readonly event: "failed"; readonly reason: string };

export interface Keeper {
  readonly secrets: Secrets;
  /** The first thing it says besides its progress: where the server is, or why there is none. */
  readonly first: Exclude<KeeperEvent, { readonly event: "progress" }>;
  /** Ends the server as the app does, and gives the keeper's exit code. */
  readonly close: () => Promise<number | null>;
}

const within = <A>(what: string, timeout: number, work: Promise<A>): Promise<A> => {
  const waiting = new AbortController();
  const late = NodeTimersPromises.setTimeout(timeout, undefined, { signal: waiting.signal }).then(
    () => {
      throw new Error(`Waited too long for ${what}`);
    },
  );
  return Promise.race([work, late]).finally(() => waiting.abort());
};

/** Has ortresd alone started in `home`, from the version in `folder`. */
export async function startKeeper(input: {
  readonly command: readonly [string, ...ReadonlyArray<string>];
  readonly folder: string;
  readonly home: string;
  readonly startTimeout: number;
  readonly stopTimeout: number;
}): Promise<Keeper> {
  const secret = () => NodeCrypto.randomBytes(32).toString("hex");
  const secrets = { bootstrap: secret(), token: secret(), readiness: secret() };
  const [program, ...args] = input.command;
  const child = NodeChildProcess.spawn(program, args, { stdio: ["pipe", "pipe", "inherit"] });
  const ended = new Promise<number | null>((resolve, reject) => {
    child.once("exit", resolve);
    child.once("error", reject);
  });
  // A failure to start is told by the event that never comes, and by `close`.
  ended.catch(() => {});
  child.stdin.on("error", () => {});
  const close = async () => {
    child.stdin.end();
    try {
      return await within("the keeper to end", input.stopTimeout, ended);
    } finally {
      child.kill();
    }
  };
  const said = (async (): Promise<Keeper["first"]> => {
    for await (const line of NodeReadline.createInterface({ input: child.stdout })) {
      const event = JSON.parse(line) as KeeperEvent;
      if (event.event !== "progress") return event;
    }
    throw new Error("The keeper ended without a word");
  })();
  const { folder, home } = input;
  const exposure = { network: false, serve: false, servePort: 443 };
  child.stdin.write(`${JSON.stringify({ folder, home, withoutNode: true, secrets, exposure })}\n`);
  try {
    const first = await within("the server", input.startTimeout, said);
    return { secrets, first, close };
  } catch (error) {
    await close().catch(() => {});
    throw error;
  }
}

const request = (address: string, path: string, init: RequestInit = {}) =>
  fetch(`${address}${path}`, { ...init, signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS) });

/** The app's token for a session, or the status that refused it. */
export async function signIn(address: string, bootstrap: string): Promise<string | number> {
  const window = Math.floor(Date.now() / DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS);
  const credential = NodeCrypto.createHmac("sha256", bootstrap)
    .update(`t3-desktop-bootstrap:${String(window)}`)
    .digest("hex");
  const answer = await request(address, "/oauth/token", {
    method: "POST",
    body: new URLSearchParams({
      grant_type: "urn:ietf:params:oauth:grant-type:token-exchange",
      subject_token: credential,
      subject_token_type: "urn:t3:params:oauth:token-type:environment-bootstrap",
      requested_token_type: "urn:ietf:params:oauth:token-type:access_token",
      client_label: "Ortres Native",
      client_device_type: "desktop",
    }),
  });
  if (!answer.ok) return answer.status;
  return ((await answer.json()) as { access_token: string }).access_token;
}

/** Whether the server knows the session of `token`. */
export async function isSignedIn(address: string, token?: string): Promise<boolean> {
  const headers = token === undefined ? {} : { authorization: `Bearer ${token}` };
  const answer = await request(address, "/api/auth/session", { headers });
  if (!answer.ok) throw new Error(`/api/auth/session answered ${String(answer.status)}`);
  return ((await answer.json()) as { authenticated: boolean }).authenticated;
}

export async function servesWebApp(address: string): Promise<boolean> {
  const answer = await request(address, "/");
  return answer.ok && /<html/i.test(await answer.text());
}

export const isListening = (address: string): Promise<boolean> =>
  request(address, "/").then(
    () => true,
    () => false,
  );
