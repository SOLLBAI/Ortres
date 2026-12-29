// Records the help and refusals of `t3 update` for rust/crates/ortresd/src/command_line/update.rs.
import "./rust-golden-home.ts";

import { recordParsed, writeGolden } from "./rust-command-line-recorder.ts";

const [path] = process.argv.slice(2);
if (path === undefined) throw new Error("Name the file to write");

const parsed = await recordParsed([
  ["update", "--help"],
  ["update", "1.2.3", "1.2.4"],
  ["update", "--channel", "beta"],
  ["update", "--dev-url", "nowhere"],
  ["update", "--force"],
]);
writeGolden(path, { parsed });
