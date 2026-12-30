import * as NodeAssert from "node:assert/strict";
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeTest from "node:test";

process.env.GH_TOKEN = "made-up";
process.env.SCENARIO_TEST_API_KEY = "made-up";
const { closeWorld, keepClosed, takeRefused } = await import("./closed-world.mjs");
const world = closeWorld();

const run = (script, env = process.env) =>
  new Promise((resolve) => {
    NodeChildProcess.execFile(
      process.execPath,
      ["--input-type=module", "--eval", script],
      { env },
      (error, stdout, stderr) => resolve({ code: error?.code ?? 0, stdout, stderr }),
    );
  });
const ask = (url) =>
  `await fetch(${JSON.stringify(url)}).then(() => console.log("answered"), (error) => console.log(error.cause?.code));`;

NodeTest.test("another host is refused and reported, here and in a child", async () => {
  await NodeAssert.rejects(fetch("https://one.invalid/"), ({ cause }) => {
    NodeAssert.equal(cause.code, "ECONNREFUSED");
    return true;
  });
  NodeAssert.deepEqual(takeRefused(), ["one.invalid:443"]);
  NodeAssert.equal((await run(ask("http://two.invalid:81/"))).stdout, "ECONNREFUSED\n");
  NodeAssert.deepEqual(takeRefused(), ["two.invalid:81"]);
});

NodeTest.test("http, https, tls and a socket are refused too", async () => {
  const { stdout } = await run(`
    import * as NodeHttp from "node:http";
    import * as NodeHttps from "node:https";
    import * as NodeNet from "node:net";
    import * as NodeTls from "node:tls";
    const failed = (thing) => new Promise((resolve) => thing.once("error", ({ code }) => resolve(code)));
    console.log(JSON.stringify([
      await failed(NodeHttp.get("http://a.invalid/")),
      await failed(NodeHttps.get("https://b.invalid/")),
      await failed(NodeNet.connect(5, "c.invalid")),
      await failed(NodeTls.connect({ port: 6, host: "d.invalid" })),
    ]));`);
  NodeAssert.deepEqual(JSON.parse(stdout), Array(4).fill("ECONNREFUSED"));
  NodeAssert.deepEqual(takeRefused(), [
    "a.invalid:80",
    "b.invalid:443",
    "c.invalid:5",
    "d.invalid:6",
  ]);
});

NodeTest.test("this machine still answers", async () => {
  const server = NodeHttp.createServer((_, response) => response.end("here"));
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const url = `http://127.0.0.1:${server.address().port}/`;
  NodeAssert.equal(await (await fetch(url)).text(), "here");
  NodeAssert.equal((await run(ask(url.replace("127.0.0.1", "localhost")))).stdout, "answered\n");
  const throughProxy = keepClosed(process.env, { throughProxy: true });
  NodeAssert.equal((await run(ask(url), throughProxy)).stdout, "answered\n");
  server.close();
  NodeAssert.deepEqual(takeRefused(), []);
});

NodeTest.test("a program that takes the proxy is reported as well", async () => {
  const env = keepClosed(process.env, { throughProxy: true });
  await run(ask("https://three.invalid/"), env);
  NodeAssert.deepEqual(takeRefused(), ["a host behind the closed proxy:9"]);
});

NodeTest.test("npm does not try to reach its registry", async () => {
  const { stdout, stderr } = NodeChildProcess.spawnSync("npm view ortres version", {
    encoding: "utf8",
    shell: true,
  });
  NodeAssert.match(`${stdout}${stderr}`, /ENOTCACHED/);
  NodeAssert.deepEqual(takeRefused(), []);
});

NodeTest.test("a flow that replaces NODE_OPTIONS and PATH stays closed", async () => {
  const own = NodePath.join(world.root, "own");
  const pathKey = Object.keys(process.env).find((key) => key.toUpperCase() === "PATH");
  const bin = NodePath.join(own, "bin");
  const env = keepClosed({
    ...process.env,
    HOME: own,
    NODE_OPTIONS: "--no-warnings",
    [pathKey]: [bin, NodePath.dirname(process.execPath)].join(NodePath.delimiter),
  });
  await run(ask("https://four.invalid/"), env);
  NodeAssert.deepEqual(takeRefused(), ["four.invalid:443"]);
  NodeAssert.deepEqual(env[pathKey].split(NodePath.delimiter), [
    bin,
    world.programs,
    NodePath.dirname(process.execPath),
  ]);
  NodeAssert.throws(() => keepClosed({ ...env, HOME: NodeOS.userInfo().homedir }));
});

NodeTest.test("no account of the user is within reach", () => {
  NodeAssert.ok(NodeOS.homedir().startsWith(world.root));
  for (const name of ["GH_TOKEN", "SCENARIO_TEST_API_KEY"]) {
    NodeAssert.equal(process.env[name], undefined, name);
  }
  for (const name of ["gh", "glab", "az", "cafe", "src", "origin", "tea", "fj"]) {
    const { status, error } = NodeChildProcess.spawnSync(name, ["auth", "status"]);
    NodeAssert.equal(error, undefined, name);
    NodeAssert.notEqual(status, 0, name);
  }
  const git = (...args) => NodeChildProcess.spawnSync("git", args, { encoding: "utf8" });
  NodeAssert.equal(git("config", "--get", "credential.helper").stdout.trim(), "");
  const asked = git("ls-remote", "https://five.invalid/a.git");
  NodeAssert.match(asked.stderr, /transport 'https' not allowed/);
});

NodeTest.test("a run that asked for another host fails", async () => {
  const module = new URL("./closed-world.mjs", import.meta.url).href;
  const { code, stderr } = await run(`
    const { closeWorld } = await import(${JSON.stringify(module)});
    closeWorld();
    await fetch("https://six.invalid/").catch(() => {});
    process.exit(0);`);
  NodeAssert.equal(code, 1);
  NodeAssert.match(stderr, /not this machine: six\.invalid:443/);
  NodeAssert.ok(NodeFS.existsSync(world.root));
  takeRefused();
});
