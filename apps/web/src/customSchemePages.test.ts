import { describe, expect, it } from "vite-plus/test";

import {
  CUSTOM_SCHEME_PAGES,
  customSchemePageFor,
  customSchemePageTo,
  normalizeRouteScope,
} from "./customSchemePages";

describe("normalizeRouteScope", () => {
  it("treats the chat home as its own scope", () => {
    expect(normalizeRouteScope("/")).toBe("/");
  });

  it("collapses every thread route into the chat scope", () => {
    expect(normalizeRouteScope("/threads")).toBe("/");
    expect(normalizeRouteScope("/threads/ws-1/th-2")).toBe("/");
    expect(normalizeRouteScope("/draft/abc")).toBe("/");
    expect(normalizeRouteScope("/linked/abc")).toBe("/");
    expect(normalizeRouteScope("/projects/ws-1/proj-1")).toBe("/");
    expect(normalizeRouteScope("/new")).toBe("/");
    // Real thread routes start with the environment id.
    expect(normalizeRouteScope("/env-7f3a/thread-91")).toBe("/");
    expect(normalizeRouteScope("/another-env/thread-2")).toBe("/");
  });

  it("scopes other pages by their first segment", () => {
    expect(normalizeRouteScope("/marketplace")).toBe("/marketplace");
    expect(normalizeRouteScope("/marketplace/some-plugin")).toBe("/marketplace");
    expect(normalizeRouteScope("/agents")).toBe("/agents");
    expect(normalizeRouteScope("/tasks")).toBe("/tasks");
  });

  it("scopes settings and usage by their first segment too", () => {
    expect(normalizeRouteScope("/settings")).toBe("/settings");
    expect(normalizeRouteScope("/settings/appearance")).toBe("/settings");
    expect(normalizeRouteScope("/usage")).toBe("/usage");
  });
});

describe("customSchemePageTo", () => {
  it("navigates a known scope to its rail destination", () => {
    expect(customSchemePageTo("/marketplace")).toBe("/marketplace");
    expect(customSchemePageTo("/agents")).toBe("/agents");
    expect(customSchemePageTo("/tasks")).toBe("/tasks");
    expect(customSchemePageTo("/")).toBe("/");
  });

  it("falls back to the chat home for a scope with no tile", () => {
    expect(customSchemePageTo("/settings")).toBe("/");
    expect(customSchemePageTo("/nowhere")).toBe("/");
  });
});

describe("customSchemePageFor", () => {
  it("finds the tile matching a live pathname", () => {
    expect(customSchemePageFor("/marketplace")?.id).toBe("marketplace");
    expect(customSchemePageFor("/agents")?.id).toBe("agents");
    expect(customSchemePageFor("/threads/ws-1/th-2")?.id).toBe("chat");
  });

  it("returns null for a route with no tile", () => {
    expect(customSchemePageFor("/settings/appearance")).toBeNull();
    expect(customSchemePageFor("/calendar")).toBeNull();
  });
});

describe("CUSTOM_SCHEME_PAGES", () => {
  it("gives every tile a scope that round-trips through normalization", () => {
    for (const page of CUSTOM_SCHEME_PAGES) {
      expect(normalizeRouteScope(page.to)).toBe(page.scope);
    }
  });
});
