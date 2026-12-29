// Preloaded into the server's Node process: writes down the name of each tool call that reaches
// Node's HTTP server, so a flow can tell which calls ortresd answered itself.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";

const file = process.env.SCENARIO_MCP_CALLS;
const emit = NodeHttp.Server.prototype.emit;

NodeHttp.Server.prototype.emit = function (event, request, ...rest) {
  if (file && event === "request" && request.method === "POST" && request.url === "/mcp") {
    const chunks = [];
    const push = request.push;
    request.push = function (chunk, ...more) {
      if (chunk !== null) {
        chunks.push(Buffer.from(chunk));
      } else {
        try {
          const message = JSON.parse(Buffer.concat(chunks).toString("utf8"));
          if (message.method === "tools/call") {
            NodeFS.appendFileSync(file, `${message.params.name}\n`);
          }
        } catch {}
      }
      return push.call(this, chunk, ...more);
    };
  }
  return emit.call(this, event, request, ...rest);
};
