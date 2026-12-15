import { useNavigate, useRouter, type AnyRouter } from "@tanstack/react-router";

import { GUEST_PAGE_PATH } from "../../guestPage";
import { withoutAssistantCitationHash } from "../../lib/assistantCitationNavigation";
import { resolveThreadRouteTarget, type ThreadRouteTarget } from "../../threadRoutes";

/** Settings and Usage open as modals over the last main-app view. */
export function isAppModalPage(pathname: string) {
  return (
    pathname === "/settings" ||
    pathname.startsWith("/settings/") ||
    pathname === "/usage" ||
    pathname === "/agents/new" ||
    // A team's settings open over its team view.
    (pathname.startsWith("/agents/teams/") && pathname.endsWith("/settings"))
  );
}

export function isSidebarUtilityPage(pathname: string) {
  return (
    pathname.startsWith("/projects/") ||
    pathname === "/pull-requests" ||
    pathname === "/issues" ||
    pathname === "/workflows"
  );
}

// Pages the root route always renders without the app shell, so they are never
// a page to return to. Other paths seen before auth or on a prompt-link landing
// are still recorded; they are real app URLs, so returning to one is harmless.
const SHELL_LESS_PATHS = new Set(["/pair", "/connect", "/connect-agent", GUEST_PAGE_PATH]);

let mainAppHref: string | null = null;
let mainAppPathname: string | null = null;
let appModalReturnHref: string | null = null;
let appModalReturnHistoryIndex: number | null = null;
let appModalReturnThreadTarget: ThreadRouteTarget | null = null;
let initialHistoryIndex = 0;
let pendingAppModalReturnHref: string | null = null;

/** Remembers where Settings, Usage, and the utility pages lead back to. */
export function startMainAppLocationTracking(router: AnyRouter): () => void {
  initialHistoryIndex = router.state.location.state.__TSR_index;
  const record = () => {
    const { pathname } = router.state.location;
    if (isAppModalPage(pathname) || SHELL_LESS_PATHS.has(pathname)) return;
    const href = withoutAssistantCitationHash(router.state.location.href);
    appModalReturnHref = href;
    // Only an entry that is exactly the return location can be stepped back to.
    appModalReturnHistoryIndex =
      href === router.state.location.href ? router.state.location.state.__TSR_index : null;
    appModalReturnThreadTarget = resolveThreadRouteTarget(
      router.state.matches.at(-1)?.params ?? {},
    );
    if (!isSidebarUtilityPage(pathname)) {
      mainAppHref = href;
      mainAppPathname = pathname;
    }
  };
  record();
  const unsubscribeResolved = router.subscribe("onResolved", record);
  // Closing walks back past the return page; replace that hop with the return page before it
  // loads, so the page between never renders. The history push also drops the modal from forward.
  const unsubscribeBeforeLoad = router.subscribe("onBeforeLoad", ({ toLocation }) => {
    const href = pendingAppModalReturnHref;
    if (href === null) return;
    pendingAppModalReturnHref = null;
    if (toLocation.href === href) return;
    router.history.push(href);
  });
  return () => {
    unsubscribeResolved();
    unsubscribeBeforeLoad();
  };
}

/** The thread Settings or Usage opened over, for views mounted while the modal is open. */
export function getAppModalReturnThreadTarget() {
  return appModalReturnThreadTarget;
}

/** The main app route Settings or Usage opened over, for defaults in the settings UI. */
export function getMainAppPathname(): string | null {
  return mainAppPathname;
}

export function useNavigateToMainApp() {
  const navigate = useNavigate();
  return () => navigate({ href: mainAppHref ?? "/" });
}

/**
 * Leaves Settings or Usage for the page that opened it. `fallbackHref` is where a modal whose
 * opening page was never recorded lands, like `/agents` for a create frame opened by direct URL.
 */
export function useCloseAppModal(fallbackHref?: string) {
  const navigate = useNavigate();
  const router = useRouter();
  return () => {
    const href = appModalReturnHref ?? mainAppHref ?? fallbackHref ?? "/";
    const returnIndex = appModalReturnHistoryIndex ?? 0;
    const steps = router.state.location.state.__TSR_index - returnIndex;
    // Stepping back past this document's first entry reloads the page. Written as a negated
    // comparison so a missing (NaN) history index also falls back to client navigation.
    if (!(returnIndex > initialHistoryIndex && steps > 0)) return navigate({ href, replace: true });
    // Step one entry before the return page; the beforeLoad guard below pushes `href` there,
    // which drops the modal from forward history before the intermediate page renders.
    pendingAppModalReturnHref = href;
    router.history.go(-(steps + 1));
  };
}
