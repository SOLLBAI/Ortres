// Loaded with `--import` into every Node program of a run, workers too: no connection leaves this
// machine. `fetch`, `http`, `https`, `tls` and `ws` all connect through `Socket.connect`. What is
// refused is added to the file `SCENARIO_REFUSED`, which fails the run (closed-world.mjs).
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeNet from "node:net";

/** Nothing listens there. A program that was told to use a proxy ends up at this port. */
const CLOSED_PROXY_PORT = 9;
const INSTALLED = Symbol.for("ortres.scenarios.only-loopback");

const isLoopback = (host) =>
  /^(?:localhost|.+\.localhost|127(?:\.\d{1,3}){3}|::1|::ffff:127(?:\.\d{1,3}){3})$/i.test(
    host.replace(/^\[|\]$/g, ""),
  );

function refuse(host, port) {
  const line = JSON.stringify({
    host,
    port: Number(port),
    pid: process.pid,
    program: process.argv[1],
  });
  const file = process.env.SCENARIO_REFUSED;
  if (file) NodeFS.appendFileSync(file, `${line}\n`);
  else process.stderr.write(`Refused, and nobody asked to be told: ${line}\n`);
}

if (globalThis[INSTALLED] !== true) {
  globalThis[INSTALLED] = true;
  const connect = NodeNet.Socket.prototype.connect;
  NodeNet.Socket.prototype.connect = function (...args) {
    const first = Array.isArray(args[0]) ? args[0][0] : args[0];
    const isObject = first !== null && typeof first === "object";
    // A path is a pipe or a socket file, which `connect("/path")` gives as text.
    const isPath = isObject ? Boolean(first.path) : Number.isNaN(Number(first));
    if (isPath) return connect.apply(this, args);
    const port = isObject ? first.port : first;
    const given = isObject ? first.host : args[1];
    const host = typeof given === "string" && given !== "" ? given : "localhost";
    if (isLoopback(host)) {
      if (Number(port) === CLOSED_PROXY_PORT) refuse("a host behind the closed proxy", port);
      return connect.apply(this, args);
    }
    refuse(host, port);
    const error = new Error(`connect ECONNREFUSED ${host}:${port} (this run has no network)`);
    process.nextTick(() =>
      this.destroy(Object.assign(error, { code: "ECONNREFUSED", syscall: "connect" })),
    );
    return this;
  };
  NodeModule.syncBuiltinESMExports();
}
