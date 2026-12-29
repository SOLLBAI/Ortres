/** Which folders a trial may read from and write to. */
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

/** A reason not to run, in words that name no folder of the user's. */
export class Refusal extends Error {}

/** The folder a path stands for once every link on the way is followed, though its end is missing. */
export function realFolder(path) {
  const missing = [];
  let there = NodePath.resolve(path);
  for (;;) {
    let isThere = true;
    try {
      NodeFS.lstatSync(there);
    } catch (error) {
      if (error.code !== "ENOENT" && error.code !== "ENOTDIR") throw error;
      isThere = false;
    }
    if (isThere) break;
    const parent = NodePath.dirname(there);
    if (parent === there) return NodePath.resolve(path);
    missing.unshift(NodePath.basename(there));
    there = parent;
  }
  try {
    return NodePath.join(NodeFS.realpathSync.native(there), ...missing);
  } catch {
    // What is written through a link to nothing would land wherever it points.
    throw new Refusal("the target or a folder above it is a link that leads nowhere");
  }
}

/** Whether `inner` is `outer` or lies in it. Case never tells two folders apart here. */
export function isWithin(outer, inner) {
  const relative = NodePath.relative(outer.toLowerCase(), inner.toLowerCase());
  return (
    relative !== ".." && !relative.startsWith(`..${NodePath.sep}`) && !NodePath.isAbsolute(relative)
  );
}

const overlap = (one, other) => isWithin(one, other) || isWithin(other, one);

/** The homes in use on this machine: that of the environment and that of the account. */
function liveHomes(homes) {
  return homes.flatMap((home) =>
    [".ortres", ".t3"].flatMap((name) => {
      const path = NodePath.join(home, name);
      return [path, realFolder(path)];
    }),
  );
}

/**
 * Answers both folders with links followed, or throws a [`Refusal`]. `homes` are the home folders
 * whose `.ortres` and `.t3` are in use.
 */
export function checkFolders({
  source,
  target,
  homes = [NodeOS.homedir(), NodeOS.userInfo().homedir],
}) {
  const from = realFolder(source);
  const database = NodePath.join(from, "userdata", "statev2.sqlite");
  if (!NodeFS.existsSync(database)) {
    throw new Refusal(
      "the source has no userdata/statev2.sqlite; start the usual server on it once",
    );
  }
  const to = realFolder(target);
  // Parts of the source can be links to other places, which must stay untouched as well.
  const parts = ["userdata", "worktrees", "caches"].map((part) =>
    realFolder(NodePath.join(from, part)),
  );
  const own = [from, ...parts, NodePath.dirname(NodeFS.realpathSync.native(database))];
  if (own.some((folder) => overlap(folder, to))) {
    throw new Refusal("the target and the source must not lie in each other");
  }
  if (liveHomes(homes).some((home) => overlap(home, to))) {
    throw new Refusal("the target must not be, hold or lie in ~/.ortres or ~/.t3");
  }
  if (NodeFS.existsSync(to)) {
    if (!NodeFS.statSync(to).isDirectory()) throw new Refusal("the target is not a folder");
    if (NodeFS.readdirSync(to).length > 0) throw new Refusal("the target is not empty");
  }
  return { source: from, target: to };
}
