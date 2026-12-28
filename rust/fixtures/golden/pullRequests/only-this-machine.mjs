// Preloaded into every Node of a recording: a request the fake GitHub misses must not get out.
import * as NodeNet from "node:net";

const local = new Set(["localhost", "127.0.0.1", "::1"]);
const connect = NodeNet.Socket.prototype.connect;
NodeNet.Socket.prototype.connect = function (...args) {
  const [options] = Array.isArray(args[0]) ? args[0] : args;
  const to = typeof options === "object" && options !== null ? options : {};
  const host = to.path
    ? undefined
    : (to.host ?? (typeof args[1] === "string" ? args[1] : undefined));
  if (host !== undefined && !local.has(host)) {
    process.stderr.write(`REFUSED a connection to ${host}\n`);
    this.destroy(new Error(`Only this machine may be reached, not ${host}.`));
    return this;
  }
  return connect.apply(this, args);
};
