// Records the help and refusals of `t3 install` for rust/crates/ortresd/src/command_line/install.rs.
import "./rust-golden-home.ts";

import { recordParsed, writeGolden } from "./rust-command-line-recorder.ts";

const [path] = process.argv.slice(2);
if (path === undefined) throw new Error("Name the file to write");

const parsed = await recordParsed([
  ["install", "--help"],
  ["install", "somewhere"],
  ["install", "--yes"],
]);
writeGolden(path, { parsed });
