import { t3McpServerInstructions } from "@t3tools/provider-core/server/orchestrationInstructions";
import * as Stream from "effect/Stream";
import { HttpBody, type HttpServerRequest, HttpServerResponse } from "effect/http";

import type * as McpInvocationContext from "./McpInvocationContext.ts";

/** The tool guidance a thread's session gets in its initialize result, if its harness reads it. */
export function serverInstructionsFor(
  scope: McpInvocationContext.McpInvocationScope,
): string | undefined {
  if (scope.thread === undefined || !scope.capabilities.has("server-instructions")) {
    return undefined;
  }
  return t3McpServerInstructions({
    hasPreview: scope.capabilities.has("preview"),
    hasDeviceTools: scope.capabilities.has("device"),
  });
}

/**
 * Only a request that opens a session can be answered with server instructions: `initialize`
 * (sent without a session id) or the stateless protocol's `server/discover`.
 */
export function mayOpenSession(request: HttpServerRequest.HttpServerRequest): boolean {
  if (request.method !== "POST") return false;
  const method = request.headers["mcp-method"];
  if (method !== undefined) return method === "initialize" || method === "server/discover";
  return request.headers["mcp-session-id"] === undefined;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/** Adds `instructions` to a JSON-RPC message answering initialize or server/discover. */
function withInstructionsInMessage(message: unknown, instructions: string): unknown {
  if (!isRecord(message) || !isRecord(message.result)) return message;
  const { result } = message;
  const opensSession =
    isRecord(result.capabilities) &&
    (isRecord(result.serverInfo) || Array.isArray(result.supportedVersions));
  if (!opensSession || typeof result.instructions === "string") return message;
  return { ...message, result: { ...result, instructions } };
}

function patchJsonText(text: string, instructions: string): string {
  try {
    const parsed: unknown = JSON.parse(text);
    const patched = withInstructionsInMessage(parsed, instructions);
    return patched === parsed ? text : JSON.stringify(patched);
  } catch {
    return text;
  }
}

/** Patches an SSE line carrying a JSON-RPC message. */
function patchSseLine(line: string, instructions: string): string {
  if (!line.startsWith("data:")) return line;
  const data = line.slice("data:".length).trimStart();
  const patched = patchJsonText(data, instructions);
  return patched === data ? line : `data: ${patched}`;
}

/** The response to a session-opening request with the server instructions added. */
export function withServerInstructions(
  response: HttpServerResponse.HttpServerResponse,
  instructions: string,
): HttpServerResponse.HttpServerResponse {
  const body = response.body;
  if (body._tag === "Uint8Array") {
    const text = new TextDecoder().decode(body.body);
    const patched = patchJsonText(text, instructions);
    return patched === text
      ? response
      : HttpServerResponse.setBody(response, HttpBody.text(patched, body.contentType));
  }
  if (body._tag === "Stream" && body.contentType.startsWith("text/event-stream")) {
    const encoder = new TextEncoder();
    return HttpServerResponse.setBody(
      response,
      HttpBody.stream(
        body.stream.pipe(
          Stream.decodeText(),
          Stream.splitLines,
          Stream.map((line) => encoder.encode(`${patchSseLine(line, instructions)}\n`)),
        ),
        body.contentType,
      ),
    );
  }
  return response;
}
