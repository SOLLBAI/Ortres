import { describe, expect, it } from "vite-plus/test";

import {
  elementOverridesCss,
  getElementOverrides,
  removeElementOverride,
  replaceElementOverrides,
  resetElementOverrides,
  setElementOverride,
} from "./themeElementOverrides";

const PANEL = '[data-slot="panel"]';
const LABEL = '[data-slot="label"]';

describe("elementOverridesCss scope", () => {
  it("emits a global rule with no route prefix", () => {
    replaceElementOverrides("global-only", [
      { selector: LABEL, property: "color", value: "#ff0000", scope: "global" },
    ]);

    const css = elementOverridesCss("global-only") ?? "";

    expect(css).toContain(`${LABEL} { color: #ff0000 !important; }`);
    expect(css).not.toContain("data-route");
  });

  it("emits a scoped rule under its route", () => {
    replaceElementOverrides("scoped-only", [
      { selector: LABEL, property: "color", value: "#ff0000", scope: "/marketplace" },
    ]);

    const css = elementOverridesCss("scoped-only") ?? "";

    expect(css).toContain(
      `html[data-route="/marketplace"] ${LABEL} { color: #ff0000 !important; }`,
    );
    // Exactly one rule for that selector, and it is the scoped one above. A bare global rule for
    // the same selector would mean the edit leaked onto every page.
    const rules = css.split(`${LABEL} { color: #ff0000 !important; }`).length - 1;
    expect(rules).toBe(1);
  });

  it("keeps two pages' overrides for the same selector apart", () => {
    replaceElementOverrides("two-pages", [
      { selector: LABEL, property: "color", value: "#ff0000", scope: "/marketplace" },
      { selector: LABEL, property: "color", value: "#0000ff", scope: "/agents" },
    ]);

    const css = elementOverridesCss("two-pages") ?? "";

    expect(css).toContain(
      `html[data-route="/marketplace"] ${LABEL} { color: #ff0000 !important; }`,
    );
    expect(css).toContain(`html[data-route="/agents"] ${LABEL} { color: #0000ff !important; }`);
  });

  it("resolves the transparent fill per scope, not per selector", () => {
    replaceElementOverrides("per-scope-fill", [
      { selector: PANEL, property: "background-color", value: "#000000", scope: "/marketplace" },
      { selector: PANEL, property: "backdrop-filter", value: "40%", scope: "/marketplace" },
      { selector: PANEL, property: "background-color", value: "#ffffff", scope: "/agents" },
      { selector: PANEL, property: "backdrop-filter", value: "0%", scope: "/agents" },
    ]);

    const css = elementOverridesCss("per-scope-fill") ?? "";

    // 40% transparency leaves 60% of the fill on the marketplace page.
    expect(css).toContain(
      `html[data-route="/marketplace"] ${PANEL} { background-color: color-mix(in srgb, #000000 60%, transparent) !important;`,
    );
    // 0% transparency leaves the other page's fill alone.
    expect(css).toContain(
      `html[data-route="/agents"] ${PANEL} { background-color: #ffffff !important;`,
    );
  });

  it("dims the sidebar stage artwork only for a global header edit", () => {
    replaceElementOverrides("artwork-global", [
      {
        selector: "[data-sidebar-chrome-header]",
        property: "background-color",
        value: "#111111",
        scope: "global",
      },
    ]);
    replaceElementOverrides("artwork-scoped", [
      {
        selector: "[data-sidebar-chrome-header]",
        property: "background-color",
        value: "#111111",
        scope: "/marketplace",
      },
    ]);

    expect(elementOverridesCss("artwork-global")).toContain(".sidebar-stage-backdrop");
    expect(elementOverridesCss("artwork-scoped")).not.toContain(".sidebar-stage-backdrop");
  });
});

describe("element overrides scope helpers", () => {
  it("returns global plus the asked page's overrides", () => {
    replaceElementOverrides("read-scope", [
      { selector: LABEL, property: "color", value: "#ff0000", scope: "global" },
      { selector: PANEL, property: "color", value: "#00ff00", scope: "/marketplace" },
      { selector: "[data-slot='other']", property: "color", value: "#0000ff", scope: "/agents" },
    ]);

    const selectors = getElementOverrides("read-scope", "/marketplace").map(
      (entry) => entry.selector,
    );

    expect(selectors).toContain(LABEL);
    expect(selectors).toContain(PANEL);
    expect(selectors).not.toContain("[data-slot='other']");
  });

  it("reads a saved override with no scope as global", () => {
    replaceElementOverrides("legacy-scope", [
      { selector: LABEL, property: "color", value: "#ff0000" },
    ]);

    // It still paints on the marketplace page, because global paints everywhere.
    expect(getElementOverrides("legacy-scope", "/marketplace").map((e) => e.selector)).toContain(
      LABEL,
    );
    expect(getElementOverrides("legacy-scope", "/agents").map((e) => e.selector)).toContain(LABEL);
    expect(elementOverridesCss("legacy-scope")).not.toContain("data-route");
  });

  it("writes and clears an override on one page only", () => {
    setElementOverride("set-scope", LABEL, "color", "#ff0000", "/marketplace");
    setElementOverride("set-scope", LABEL, "color", "#00ff00", "/agents");

    expect(getElementOverrides("set-scope", "/marketplace")[0]?.value).toBe("#ff0000");
    expect(getElementOverrides("set-scope", "/agents")[0]?.value).toBe("#00ff00");

    removeElementOverride("set-scope", LABEL, "color", "/marketplace");

    expect(getElementOverrides("set-scope", "/marketplace").map((e) => e.selector)).not.toContain(
      LABEL,
    );
    expect(getElementOverrides("set-scope", "/agents")[0]?.value).toBe("#00ff00");
  });

  it("resets one page's overrides and keeps another page's", () => {
    replaceElementOverrides("reset-scope", [
      { selector: LABEL, property: "color", value: "#ff0000", scope: "/marketplace" },
      { selector: PANEL, property: "color", value: "#ff0000", scope: "/marketplace" },
      { selector: LABEL, property: "color", value: "#00ff00", scope: "/agents" },
    ]);

    resetElementOverrides("reset-scope", LABEL, "/marketplace");

    const marketplace = getElementOverrides("reset-scope", "/marketplace").map((e) => e.selector);
    const agents = getElementOverrides("reset-scope", "/agents").map((e) => e.selector);

    expect(marketplace).toContain(PANEL);
    expect(marketplace).not.toContain(LABEL);
    expect(agents).toContain(LABEL);
  });
});
