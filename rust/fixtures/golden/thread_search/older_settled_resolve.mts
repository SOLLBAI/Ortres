// Lets older_settled_generate.mts import a checkout's packages without living inside it: bare
// specifiers from files outside the checkout resolve as if imported from <checkout>/apps/server.
// The checkout is the first script argument (process.argv[2]).
import { register } from "node:module";
import * as path from "node:path";
import { pathToFileURL } from "node:url";

const checkout = path.resolve(process.argv[2] ?? "");
register(
  `data:text/javascript,${encodeURIComponent(`
const base = ${JSON.stringify(pathToFileURL(path.join(checkout, "apps/server/package.json")).href)};
const root = ${JSON.stringify(pathToFileURL(checkout).href)};
export async function resolve(specifier, context, next) {
  const bare = !/^(\\.|\\/|[a-zA-Z]+:)/.test(specifier);
  if (bare && context.parentURL !== undefined && !context.parentURL.startsWith(root)) {
    return next(specifier, { ...context, parentURL: base });
  }
  return next(specifier, context);
}
`)}`,
);
