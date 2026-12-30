// Preloaded into the Node server with `--import`: it notes the `tools/call` requests that reach
// Node in the file `SCENARIO_MCP_CALLS` names. An answer of ortresd looks like Node's own, so this
// is how a flow tells whether ortresd gave it.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";

const file = process.env.SCENARIO_MCP_CALLS;
const emit = NodeHttp.Server.prototype.emit;

NodeHttp.Server.prototype.emit = function (event, request, ...rest) {
  if (file && event === "request" && request.method === "POST" && request.url.startsWith("/mcp")) {
    const chunks = [];
    const push = request.push;
    // The body as it arrives, without starting the stream that the server reads.
    request.push = function (chunk, ...more) {
      if (chunk !== null) chunks.push(Buffer.from(chunk));
      else {
        const { id, method, params } = JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}");
        if (method === "tools/call") {
          NodeFS.appendFileSync(
            file,
            `${request.headers["x-ortresd-mcp-session"] ?? request.headers["mcp-session-id"]} ${id} ${params?.name}\n`,
          );
        }
      }
      return push.call(this, chunk, ...more);
    };
  }
  return emit.call(this, event, request, ...rest);
};
