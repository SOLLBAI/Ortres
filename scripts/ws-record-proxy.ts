// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - a standalone Node proxy with no Effect runtime.
// Records real client↔server WebSocket traffic for golden fixtures. It forwards every
// HTTP request and WebSocket upgrade to a running Ortres dev server and appends each text
// frame to `<out>/<connection>.ndjson`, so Rust code can be tested against the current
// Node server without changing it.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeHttps from "node:https";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { WebSocket, WebSocketServer } from "ws";

const USAGE =
  "node scripts/ws-record-proxy.ts --listen <port> --target <http(s)://host:port> --out <dir>";

/** Headers the proxy must not replay; the two HTTP legs own them. */
const HOP_BY_HOP = new Set([
  "connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authorization",
  "proxy-connection",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
]);

/** The upgrade headers the server needs to authenticate the same session. */
const WEBSOCKET_REQUEST_HEADERS = ["authorization", "cookie", "origin"] as const;

/** Close codes `ws` reports locally but that may not be sent in a close frame. */
const UNSENDABLE_CLOSE_CODES = new Set([1005, 1006]);

interface Recording {
  readonly write: (direction: "in" | "out", data: unknown, isBinary: boolean) => void;
  readonly close: () => void;
}

function recordingFor(outDir: string, connection: number): Recording {
  const stream = NodeFS.createWriteStream(NodePath.join(outDir, `${connection}.ndjson`), {
    flags: "a",
  });
  const openedAt = Date.now();
  let closed = false;
  stream.on("error", (cause) => {
    console.error(`[ws-record-proxy] could not write connection ${connection}:`, cause.message);
  });
  return {
    write(direction, data, isBinary) {
      if (isBinary || closed) return;
      const text = String(data);
      const entry: Record<string, unknown> = { dir: direction, t: Date.now() - openedAt };
      try {
        entry.msg = JSON.parse(text);
      } catch {
        entry.raw = text;
      }
      stream.write(`${JSON.stringify(entry)}\n`);
    },
    close() {
      if (closed) return;
      closed = true;
      stream.end();
    },
  };
}

function requestHeaders(
  incoming: NodeHttp.IncomingHttpHeaders,
  host: string,
): NodeHttp.OutgoingHttpHeaders {
  const headers: NodeHttp.OutgoingHttpHeaders = {};
  for (const [name, value] of Object.entries(incoming)) {
    if (value === undefined || HOP_BY_HOP.has(name)) continue;
    headers[name] = value;
  }
  // The target routes by its own authority, so the proxy's listen address is replaced.
  headers.host = host;
  return headers;
}

function responseHeaders(incoming: NodeHttp.IncomingHttpHeaders): NodeHttp.OutgoingHttpHeaders {
  const headers: NodeHttp.OutgoingHttpHeaders = {};
  for (const [name, value] of Object.entries(incoming)) {
    if (value === undefined || HOP_BY_HOP.has(name)) continue;
    headers[name] = value;
  }
  return headers;
}

function upgradeHeaders(incoming: NodeHttp.IncomingHttpHeaders): NodeHttp.OutgoingHttpHeaders {
  const headers: NodeHttp.OutgoingHttpHeaders = {};
  for (const name of WEBSOCKET_REQUEST_HEADERS) {
    const value = incoming[name];
    if (value !== undefined) headers[name] = value;
  }
  // DPoP proofs sign the URL the client dialed, so the server must see the proxy's authority.
  if (incoming.host !== undefined) headers.host = incoming.host;
  return headers;
}

function offeredProtocols(incoming: NodeHttp.IncomingHttpHeaders): string[] {
  const header = incoming["sec-websocket-protocol"];
  if (header === undefined) return [];
  return header
    .split(",")
    .map((protocol) => protocol.trim())
    .filter((protocol) => protocol !== "");
}

function forwardClose(to: WebSocket | undefined, code: number, reason: Buffer): void {
  if (to === undefined) return;
  if (to.readyState !== WebSocket.OPEN && to.readyState !== WebSocket.CONNECTING) return;
  if (UNSENDABLE_CLOSE_CODES.has(code)) to.close();
  else to.close(code, reason);
}

function websocketTarget(target: URL, requestUrl: string): URL {
  const path = requestUrl.startsWith("/") ? requestUrl : `/${requestUrl}`;
  const url = new URL(path, target);
  url.protocol = target.protocol === "https:" ? "wss:" : "ws:";
  return url;
}

function main(): void {
  const { values } = NodeUtil.parseArgs({
    options: {
      listen: { type: "string" },
      target: { type: "string" },
      out: { type: "string" },
    },
    strict: true,
  });
  const listenPort = Number(values.listen);
  const outDir = values.out;
  if (!Number.isInteger(listenPort) || listenPort <= 0 || listenPort > 65_535) {
    throw new Error(`--listen must be a port number.\n${USAGE}`);
  }
  if (outDir === undefined || outDir.trim() === "") throw new Error(`--out is required.\n${USAGE}`);
  if (values.target === undefined) throw new Error(`--target is required.\n${USAGE}`);
  const target = new URL(values.target);
  if (target.protocol !== "http:" && target.protocol !== "https:") {
    throw new Error(`--target must be an http or https URL.\n${USAGE}`);
  }
  NodeFS.mkdirSync(outDir, { recursive: true });

  const requestTarget = target.protocol === "https:" ? NodeHttps.request : NodeHttp.request;

  const server = NodeHttp.createServer((request, response) => {
    const url = new URL(request.url ?? "/", target);
    const upstream = requestTarget(
      {
        protocol: target.protocol,
        hostname: url.hostname,
        port: url.port === "" ? undefined : url.port,
        method: request.method,
        path: `${url.pathname}${url.search}`,
        headers: requestHeaders(request.headers, url.host),
      },
      (upstreamResponse) => {
        response.writeHead(
          upstreamResponse.statusCode ?? 502,
          upstreamResponse.statusMessage,
          responseHeaders(upstreamResponse.headers),
        );
        upstreamResponse.pipe(response);
      },
    );
    upstream.on("error", (cause) => {
      if (!response.headersSent) {
        response.writeHead(502, { "content-type": "text/plain; charset=utf-8" });
        response.end(`ws-record-proxy: the target did not answer: ${cause.message}`);
        return;
      }
      response.destroy();
    });
    response.on("close", () => {
      if (!response.writableEnded) upstream.destroy();
    });
    request.pipe(upstream);
  });

  // The client is accepted only after the upstream handshake, with the subprotocol it chose.
  const chosenProtocols = new WeakMap<NodeHttp.IncomingMessage, string>();
  const sockets = new WebSocketServer({
    noServer: true,
    handleProtocols: (_offered, request) => chosenProtocols.get(request) ?? false,
  });
  let connections = 0;

  server.on("upgrade", (request, socket, head) => {
    const connection = ++connections;
    const upstream = new WebSocket(
      websocketTarget(target, request.url ?? "/"),
      offeredProtocols(request.headers),
      { headers: upgradeHeaders(request.headers), handshakeTimeout: 10_000 },
    );
    let recording: Recording | undefined;
    let client: WebSocket | undefined;

    const abandonUpstream = () => {
      if (client === undefined) upstream.terminate();
    };
    socket.on("close", abandonUpstream);
    socket.on("error", abandonUpstream);

    upstream.on("open", () => {
      socket.off("close", abandonUpstream);
      socket.off("error", abandonUpstream);
      if (socket.destroyed) {
        upstream.terminate();
        return;
      }
      recording = recordingFor(outDir, connection);
      if (upstream.protocol !== "") chosenProtocols.set(request, upstream.protocol);
      sockets.handleUpgrade(request, socket, head, (accepted) => {
        client = accepted;
        accepted.on("message", (data, isBinary) => {
          recording?.write("in", data, isBinary);
          if (upstream.readyState === WebSocket.OPEN) upstream.send(data, { binary: isBinary });
        });
        accepted.on("close", (code, reason) => {
          recording?.close();
          forwardClose(upstream, code, reason);
        });
        accepted.on("error", () => {
          recording?.close();
          upstream.terminate();
        });
      });
    });
    upstream.on("message", (data, isBinary) => {
      recording?.write("out", data, isBinary);
      if (client?.readyState === WebSocket.OPEN) client.send(data, { binary: isBinary });
    });
    upstream.on("close", (code, reason) => {
      recording?.close();
      forwardClose(client, code, reason);
    });
    upstream.on("error", (cause) => {
      console.error(`[ws-record-proxy] connection ${connection} failed:`, cause.message);
      recording?.close();
      if (client !== undefined) {
        client.terminate();
        return;
      }
      if (!socket.destroyed) {
        socket.end("HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
      }
    });
  });

  server.listen(listenPort, () => {
    console.log(
      `[ws-record-proxy] http://127.0.0.1:${listenPort} -> ${target.origin}; recordings in ${outDir}`,
    );
  });
}

main();
