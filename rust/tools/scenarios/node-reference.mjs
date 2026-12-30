/**
 * The Node server that ortresd replaced. It is no longer in this repository, so the scenarios that
 * compare with it need a checkout of the last commit that had it, with its packages installed:
 * `.github/actions/node-reference` makes one.
 */
import * as NodePath from "node:path";

export const nodeRoot =
  process.env.ORTRES_NODE_CHECKOUT || NodePath.resolve(import.meta.dirname, "../../..");
export const nodeBin = NodePath.join(nodeRoot, "apps/server/src/bin.ts");
