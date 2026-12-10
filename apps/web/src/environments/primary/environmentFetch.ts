import { readDesktopPrimaryBearerToken } from "./desktopAuth";
import { resolvePrimaryEnvironmentHttpUrl } from "./target";

/**
 * Fetches an environment HTTP route with the same credentials the environment
 * HTTP API client uses: a browser session cookie, or the desktop shell's bearer
 * token when the app is served from the desktop protocol.
 */
export async function fetchPrimaryEnvironment(
  pathname: string,
  init: RequestInit = {},
): Promise<Response> {
  const bearerToken = await readDesktopPrimaryBearerToken();
  const headers = new Headers(init.headers);
  if (bearerToken !== null) headers.set("authorization", `Bearer ${bearerToken}`);
  return fetch(resolvePrimaryEnvironmentHttpUrl(pathname), {
    ...init,
    headers,
    credentials: bearerToken === null ? "include" : "omit",
  });
}
