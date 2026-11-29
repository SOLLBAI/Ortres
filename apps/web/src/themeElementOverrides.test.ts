import { describe, expect, it } from "vite-plus/test";

import { elementOverridesCss, replaceElementOverrides } from "./themeElementOverrides";

describe("elementOverridesCss borders", () => {
  it("removes the border width when the border is turned off", () => {
    replaceElementOverrides("border-off", [
      { selector: "[data-app-menubar]", property: "border-color", value: "transparent" },
    ]);

    const css = elementOverridesCss("border-off");

    expect(css).toContain("border-color: transparent !important;");
    expect(css).toContain("border-style: none !important;");
  });

  it("keeps the border width when a color is picked", () => {
    replaceElementOverrides("border-on", [
      { selector: "[data-app-menubar]", property: "border-color", value: "#ff0000" },
    ]);

    const css = elementOverridesCss("border-on");

    expect(css).toContain("border-color: #ff0000 !important;");
    expect(css).not.toContain("border-style: none");
  });
});
