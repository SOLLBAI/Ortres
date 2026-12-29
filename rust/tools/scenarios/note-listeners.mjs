// Preloaded into the Node server with `--import`: it notes in the file `SCENARIO_LISTENERS` each
// port of 127.0.0.1 or all addresses that this process serves HTTP on, one per line. ortresd
// reaches Node on one that nothing else names.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";

const file = process.env.SCENARIO_LISTENERS;
const emit = NodeHttp.Server.prototype.emit;

NodeHttp.Server.prototype.emit = function (event, ...rest) {
  const address = event === "listening" ? this.address() : null;
  if (file && typeof address?.port === "number") NodeFS.appendFileSync(file, `${address.port}\n`);
  return emit.call(this, event, ...rest);
};
