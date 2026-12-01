import { msg } from "gt-react";

/**
 * The pages a user can edit in place. Mirrors the app rail so the list stays in step with
 * navigation; a route that is not listed here can still be edited, it just has no tile.
 */
export type CustomSchemePage = Readonly<{
  id: string;
  label: string;
  /** Rail destination for this page. */
  to: string;
  /** The route scope every path of this page shares. */
  scope: string;
}>;

export const CUSTOM_SCHEME_PAGES: ReadonlyArray<CustomSchemePage> = [
  { id: "chat", label: msg("Chat"), to: "/", scope: "/" },
  { id: "agents", label: msg("Agents"), to: "/agents", scope: "/agents" },
  { id: "issues", label: msg("Issues"), to: "/issues", scope: "/issues" },
  { id: "marketplace", label: msg("Marketplace"), to: "/marketplace", scope: "/marketplace" },
  {
    id: "pull-requests",
    label: msg("Pull requests"),
    to: "/pull-requests",
    scope: "/pull-requests",
  },
  { id: "tasks", label: msg("Tasks"), to: "/tasks", scope: "/tasks" },
  { id: "usage", label: msg("Usage"), to: "/usage", scope: "/usage" },
];

/**
 * First path segments of pages that are not the chat surface. Everything else is chat: thread
 * routes are "/<environmentId>/<threadId>", so their first segment is an id, not a fixed word,
 * and a thread tuned in one environment must look the same as a thread in the next one.
 */
const NON_CHAT_SEGMENTS: ReadonlySet<string> = new Set([
  ...CUSTOM_SCHEME_PAGES.map((page) => page.scope.slice(1)).filter((segment) => segment !== ""),
  "approve-agent",
  "calendar",
  "connect",
  "connect-agent",
  "guest",
  "pair",
  "settings",
  "welcome",
  "workflows",
]);

/**
 * Collapses a live pathname to the page scope it belongs to. The first path segment is enough:
 * "/marketplace" and "/marketplace/anything" are one page, while threads, drafts and "/" are all
 * the chat page.
 */
export function normalizeRouteScope(pathname: string): string {
  const segment = pathname.split("/")[1] ?? "";
  return NON_CHAT_SEGMENTS.has(segment) ? `/${segment}` : "/";
}

/** The tile matching a pathname, for marking the page currently being edited. */
export function customSchemePageFor(pathname: string): CustomSchemePage | null {
  const scope = normalizeRouteScope(pathname);
  return CUSTOM_SCHEME_PAGES.find((page) => page.scope === scope) ?? null;
}

/** The rail destination for a scope, for navigating an editing session to its page. */
export function customSchemePageTo(scope: string): string {
  return CUSTOM_SCHEME_PAGES.find((page) => page.scope === scope)?.to ?? "/";
}
