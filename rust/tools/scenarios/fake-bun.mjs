// Stands in for `bun`, which updates the programs in `.bun/bin`. An update goes on until the
// scenario writes the file `release`, and it changes nothing.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const [, root, ...args] = process.argv.slice(2);
const logged = (entry) =>
  NodeFS.appendFileSync(NodePath.join(root, "agent.ndjson"), `${JSON.stringify(entry)}\n`);

if (args[0] === "outdated") {
  console.log(`| ${args.at(-1)} | 0.0.1 | 99.0.0 | 99.0.0 |`);
} else if (args[0] === "i") {
  logged({ args });
  const release = NodePath.join(root, "release");
  const wait = setInterval(() => {
    if (!NodeFS.existsSync(release)) return;
    clearInterval(wait);
    console.log("updated");
  }, 50);
} else {
  logged({ args, unknown: args.join(" ") });
  process.exit(1);
}
