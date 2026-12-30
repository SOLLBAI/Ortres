// Preloaded with `--import` into every Node program that `ortresd --without-node` starts: it notes
// the program in the file `SCENARIO_NODE_STARTS`, so that one which ends at once is seen too.
import * as NodeFS from "node:fs";
import * as NodeWorkerThreads from "node:worker_threads";

const file = process.env.SCENARIO_NODE_STARTS;

if (file && NodeWorkerThreads.isMainThread) {
  const start = { pid: process.pid, parent: process.ppid, args: process.argv.slice(1) };
  NodeFS.appendFileSync(file, `${JSON.stringify(start)}\n`);
}
