import { describe, expect, it } from "vite-plus/test";

import { backgroundFileKind } from "./backgroundFile";

describe("backgroundFileKind", () => {
  it("accepts HTML files by type or extension", () => {
    expect(backgroundFileKind({ name: "scene.html", type: "text/html" })).toBe("html");
    expect(backgroundFileKind({ name: "scene.htm", type: "" })).toBe("html");
  });

  it("accepts every image MIME type", () => {
    expect(backgroundFileKind({ name: "scene.png", type: "image/png" })).toBe("image");
    expect(backgroundFileKind({ name: "scene.avif", type: "image/avif" })).toBe("image");
  });

  it("rejects other files", () => {
    expect(backgroundFileKind({ name: "notes.txt", type: "text/plain" })).toBeNull();
    expect(backgroundFileKind({ name: "scene", type: "" })).toBeNull();
  });
});
