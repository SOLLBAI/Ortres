// The `op` that Node finds while record.mjs runs: answers `op read` with op.json.
import * as NodeFS from "node:fs";

const { answers } = JSON.parse(NodeFS.readFileSync(new URL("op.json", import.meta.url), "utf8"));
const { stdout, code } = answers[process.argv.at(-1)] ?? { stdout: "", code: 1 };
process.stdout.write(stdout);
process.exitCode = code;
