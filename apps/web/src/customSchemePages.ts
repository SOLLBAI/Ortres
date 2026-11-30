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
 * Routes that all show the chat surface. One scope is what a user expects: a composer or sidebar
 * tuned while one thread is open should still be tuned when the next thread opens.
 */
const CHAT_SCOPE_SEGMENTS: ReadonlySet<string> = new Set([
  "threads",
  "draft",
  "linked",
  "projects",
  "new",
]);

/**
 * Collapses a live pathname to the page scope it belongs to. The first path segment is enough:
 * "/marketplace" and "/marketplace/anything" are one page, while "/threads/a/b" and "/" are the
 * chat page. Anything without a segment is the chat home itself.
 */
export function normalizeRouteScope(pathname: string): string {
  const segment = pathname.split("/")[1] ?? "";
  if (segment === "" || CHAT_SCOPE_SEGMENTS.has(segment)) return "/";
  return `/${segment}`;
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
