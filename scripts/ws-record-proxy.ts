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

/** The upgrade headers the server needs to authenticate and negotiate the same session. */
const WEBSOCKET_REQUEST_HEADERS = [
  "authorization",
  "cookie",
  "origin",
  "sec-websocket-protocol",
] as const;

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
  return headers;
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

  const sockets = new WebSocketServer({
    noServer: true,
    // The upstream server picks a subprotocol; the proxy accepts the same one for the client.
    handleProtocols: (protocols) => [...protocols][0] ?? false,
  });
  let connections = 0;

  server.on("upgrade", (request, socket, head) => {
    const connection = ++connections;
    const recording = recordingFor(outDir, connection);
    const upstream = new WebSocket(websocketTarget(target, request.url ?? "/"), {
      headers: upgradeHeaders(request.headers),
      handshakeTimeout: 10_000,
    });
    const queued: Array<{ data: WebSocket.RawData; isBinary: boolean }> = [];
    let open = false;
    let upstreamClosed = false;
    let client: WebSocket | undefined;

    const closeUpstream = () => {
      if (upstreamClosed) return;
      upstreamClosed = true;
      recording.close();
      if (upstream.readyState === WebSocket.OPEN) upstream.close();
      else upstream.terminate();
    };

    sockets.handleUpgrade(request, socket, head, (accepted) => {
      client = accepted;
      accepted.on("message", (data, isBinary) => {
        if (!open) {
          queued.push({ data, isBinary });
          return;
        }
        recording.write("in", data, isBinary);
        upstream.send(data, { binary: isBinary });
      });
      accepted.on("close", closeUpstream);
      accepted.on("error", closeUpstream);
    });

    upstream.on("open", () => {
      open = true;
      for (const frame of queued.splice(0)) {
        recording.write("in", frame.data, frame.isBinary);
        upstream.send(frame.data, { binary: frame.isBinary });
      }
    });
    upstream.on("message", (data, isBinary) => {
      recording.write("out", data, isBinary);
      if (client?.readyState === WebSocket.OPEN) client.send(data, { binary: isBinary });
    });
    upstream.on("close", () => {
      recording.close();
      client?.close();
    });
    upstream.on("error", (cause) => {
      console.error(`[ws-record-proxy] connection ${connection} failed:`, cause.message);
      recording.close();
      client?.terminate();
    });
  });

  server.listen(listenPort, () => {
    console.log(
      `[ws-record-proxy] http://127.0.0.1:${listenPort} -> ${target.origin}; recordings in ${outDir}`,
    );
  });
}

main();
