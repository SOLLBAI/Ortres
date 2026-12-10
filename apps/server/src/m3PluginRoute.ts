import { AuthOrchestrationReadScope, AuthTerminalOperateScope } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http";

import { handleM3PluginHttpRequest } from "../../../m3/plugin-host/server/httpHandler.ts";
import { PluginHostManager } from "../../../m3/plugin-host/server/PluginHostManager.ts";
import { authenticateMediaRequestWith } from "./auth/http.ts";
import * as EnvironmentAuth from "./auth/EnvironmentAuth.ts";
import * as ServerConfig from "./config.ts";
import { requestUrl } from "./requestUrl.ts";

// These endpoints install plugins, spawn sidecars or write plugin files, so they run code on the host.
const HOST_CODE_WRITE_PATHS = new Set([
  "/api/m3-plugins/install",
  "/api/m3-plugins/uninstall",
  "/api/m3-plugins/toggle",
  "/api/m3-plugins/reload",
  "/api/m3-plugins/event",
]);

const requiredScopeFor = (pathname: string) =>
  HOST_CODE_WRITE_PATHS.has(pathname) ? AuthTerminalOperateScope : AuthOrchestrationReadScope;

// Plugin iframes run on an opaque origin (no allow-same-origin), so their
// subresource requests carry no session cookie. Only read-only files of an
// already-installed plugin are public; every management path still authenticates.
const isPublicPluginPath = (pathname: string) =>
  pathname === "/api/m3-plugins/sdk.js" || pathname.startsWith("/api/m3-plugins/static/");

/**
 * Thin Effect HttpRouter bridge to the standalone `m3/plugin-host` server.
 * Kept in its own file so upstream `apps/server/src/server.ts` only needs one line.
 */
export const routeLayer = Layer.unwrap(
  Effect.gen(function* () {
    const config = yield* ServerConfig.ServerConfig;
    const serverAuth = yield* EnvironmentAuth.EnvironmentAuth;
    const manager = new PluginHostManager({ m3HomeDir: config.baseDir });

    const handler = Effect.fn("M3PluginRoute.handle")(function* () {
      const request = yield* HttpServerRequest.HttpServerRequest;
      const url = requestUrl(request);
      const pathname = Option.match(url, {
        onNone: () => "",
        onSome: (value) => value.pathname,
      });
      if (!isPublicPluginPath(pathname)) {
        yield* authenticateMediaRequestWith(serverAuth, request, requiredScopeFor(pathname));
      }
      const hasBody = request.method !== "GET" && request.method !== "HEAD";
      const rawBytes = hasBody
        ? new Uint8Array(
            yield* request.arrayBuffer.pipe(Effect.orElseSucceed(() => new ArrayBuffer(0))),
          )
        : new Uint8Array(0);
      const response = yield* Effect.promise(() =>
        handleM3PluginHttpRequest(manager, {
          method: request.method,
          url: request.url,
          headers: request.headers,
          readText: async () => new TextDecoder().decode(rawBytes),
          readBytes: async () => rawBytes,
        }),
      );
      return typeof response.body === "string"
        ? HttpServerResponse.text(response.body, {
            status: response.status,
            headers: response.headers,
          })
        : HttpServerResponse.uint8Array(response.body, {
            status: response.status,
            headers: response.headers,
          });
    });

    const shutdownLayer = Layer.effectDiscard(
      Effect.addFinalizer(() => Effect.promise(() => manager.shutdown())),
    );

    return Layer.mergeAll(
      HttpRouter.add("GET", "/api/m3-plugins", handler()),
      HttpRouter.add("*", "/api/m3-plugins/*", handler()),
      shutdownLayer,
    );
  }),
);
