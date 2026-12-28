// Loaded into a recorded server and its commands: no connection leaves this machine, and no program
// runs but Git and the fakes in RECORDING_BIN, so nothing can find an installed `gh` or an agent.
import * as NodeChildProcess from "node:child_process";
import * as NodeNet from "node:net";

const LOCAL = new Set(["localhost", "127.0.0.1", "::1"]);
const connect = NodeNet.Socket.prototype.connect;
NodeNet.Socket.prototype.connect = function (...args) {
  const first = Array.isArray(args[0]) ? args[0][0] : args[0];
  const options = typeof first === "object" ? first : { port: first, host: args[1] };
  const host = typeof options.host === "string" ? options.host : "localhost";
  if (options.path === undefined && !LOCAL.has(host)) {
    process.nextTick(() => this.destroy(new Error(`The recording has no network (${host}).`)));
    return this;
  }
  return connect.apply(this, args);
};

const spawn = NodeChildProcess.ChildProcess.prototype.spawn;
NodeChildProcess.ChildProcess.prototype.spawn = function (options) {
  const line = [options.file, ...(options.args ?? [])].join(" ").replaceAll("^", "").toLowerCase();
  const git = /(^|[\\/])git(\.exe)?$/i.test(options.file);
  if (!git && !line.includes(process.env.RECORDING_BIN.toLowerCase())) {
    process.stderr.write(`[recording] not run: ${options.file}\n`);
    options = { ...options, file: "not-in-the-recording", args: ["not-in-the-recording"] };
  }
  return spawn.call(this, options);
};
