// Stands in for the 1Password CLI. `argv[2]` is the folder that holds its vault.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const [root, ...args] = process.argv.slice(2);
const vault = JSON.parse(NodeFS.readFileSync(NodePath.join(root, "vault.json"), "utf8"));

const fail = (message) => {
  process.stderr.write(`[ERROR] ${message}\n`);
  process.exit(1);
};
const secret = (reference) => vault[reference] ?? fail(`"${reference}" isn't an item`);

if (!args.includes("--account=scenario")) fail("account is not signed in");
if (args.includes("read")) {
  process.stdout.write(secret(args.at(-1)));
} else if (args.includes("inject")) {
  const template = NodeFS.readFileSync(args[args.indexOf("-i") + 1], "utf8");
  process.stdout.write(
    template.replaceAll(/\{\{ (.+?) \}\}/g, (_, reference) => secret(reference)),
  );
} else {
  fail(`unknown command ${args.join(" ")}`);
}
