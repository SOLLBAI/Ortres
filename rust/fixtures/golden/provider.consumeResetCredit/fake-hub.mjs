// The hub of hub.json, on 127.0.0.1 alone. It never calls a provider.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";

const hub = JSON.parse(NodeFS.readFileSync(new URL("./hub.json", import.meta.url), "utf8"));

const upstream = ({ auth_index, url, data }) => {
  if (url.endsWith("/consume")) return hub.consume[JSON.parse(data).credit_id];
  if (url.endsWith("/rate-limit-reset-credits")) return { status: 200, body: hub.credits };
  return { status: 200, body: hub.usage[auth_index] };
};

const answer = (path, name, body) => {
  if (path === "/quota") return [200, hub.quota];
  if (path === "/team/v0/management/auth-files") return [200, { files: hub.files }];
  if (path === "/team/v0/management/auth-files/models") {
    return name in hub.models ? [200, { models: hub.models[name] }] : [404, {}];
  }
  if (path === "/team/v0/management/reset-quota") {
    return [hub.cooldownFails.includes(body.auth_index) ? 500 : 200, {}];
  }
  if (path !== "/team/v0/management/api-call") return [404, {}];
  const { status, body: text } = upstream(body);
  return [200, { status_code: status, body: JSON.stringify(text) }];
};

NodeHttp.createServer(async (request, response) => {
  let body = "";
  for await (const chunk of request) body += chunk;
  const url = new URL(request.url, "http://hub");
  const allowed = request.headers.authorization === `Bearer ${hub.key}`;
  const [status, value] = allowed
    ? answer(url.pathname, url.searchParams.get("name"), body && JSON.parse(body))
    : [401, { error: "wrong key" }];
  response.writeHead(status, { "content-type": "application/json" });
  response.end(JSON.stringify(value));
}).listen(hub.port, "127.0.0.1");
