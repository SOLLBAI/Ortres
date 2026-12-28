// A fake ACP agent that signs in: node agent.cjs <profile> <state folder> [login]. Whether it is
// signed in is a file in the folder, and each request it reads goes to requests.ndjson there. Every
// process of it adds its id to pids.
const fs = require("node:fs");
const path = require("node:path");

const [profile, folder, command] = process.argv.slice(2);
const signedIn = path.join(folder, "signed-in");
fs.appendFileSync(path.join(folder, "pids"), `${process.pid}\n`);

if (command === "login") {
  process.stdout.write("Code: ");
  process.stdin.once("data", (typed) => {
    if (!String(typed).startsWith("yes")) process.exit(1);
    fs.writeFileSync(signedIn, "");
    process.exit(0);
  });
} else {
  const write = (message) =>
    process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
  const authenticationRequired = { code: -32000, message: "Authentication required" };
  const bare = profile === "bare";
  const methods = [
    { id: "browser", name: "Browser", description: "Opens a page" },
    { id: "terminal", name: "Terminal", type: "terminal", args: ["login"] },
  ];
  const logout = () => {
    if (profile === "refuses") return { error: { code: -32603, message: "Still busy" } };
    fs.rmSync(signedIn, { force: true });
    return { result: {} };
  };
  // The id of the `authenticate` that waits for the user.
  let authenticating;
  const answers = {
    initialize: () => ({
      result: {
        protocolVersion: 1,
        agentInfo: { name: "fake-agent", version: "1.0.0" },
        agentCapabilities: bare ? {} : { auth: { logout: {} } },
        authMethods: bare ? [] : methods,
      },
    }),
    authenticate: (id) => {
      if (profile === "refuses") return { error: { code: -32603, message: "Wrong account" } };
      authenticating = id;
      write({
        id: "page",
        method: "elicitation/create",
        params: {
          mode: "url",
          url: "https://sign-in.example/page",
          elicitationId: "page-1",
          requestId: id,
          message: "Sign in",
        },
      });
      return undefined;
    },
    logout,
    // Node picks the method before it knows the agent's version, so it sends the v2 name to all.
    "auth/logout": logout,
    "session/new": () =>
      bare || profile === "refuses" || fs.existsSync(signedIn)
        ? { result: { sessionId: "session" } }
        : { error: authenticationRequired },
  };

  require("node:readline")
    .createInterface({ input: process.stdin })
    .on("line", (line) => {
      const { id, method, params = {}, result } = JSON.parse(line);
      if (id === "page") {
        if (result?.action === "accept") {
          fs.writeFileSync(signedIn, "");
          write({ id: authenticating, result: {} });
        } else {
          write({ id: authenticating, error: { code: -32000, message: "The user declined" } });
        }
        return;
      }
      if (method === undefined || id === undefined) return;
      fs.appendFileSync(
        path.join(folder, "requests.ndjson"),
        `${JSON.stringify({ method, params })}\n`,
      );
      const reply = answers[method]
        ? answers[method](id)
        : { error: { code: -32601, message: `No ${method}` } };
      if (reply !== undefined) write({ id, ...reply });
    })
    .on("close", () => process.exit(0));
}
