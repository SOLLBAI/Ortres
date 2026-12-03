import { expect, it } from "vite-plus/test";

import { isImageAvatar } from "./avatar";

it("treats image sources as images and everything else as emoji or text", () => {
  expect(isImageAvatar("data:image/png;base64,AAAA")).toBe(true);
  expect(isImageAvatar("https://example.com/avatar.png")).toBe(true);
  expect(isImageAvatar("blob:https://example.com/1234")).toBe(true);
  expect(isImageAvatar("🦊")).toBe(false);
  expect(isImageAvatar("AB")).toBe(false);
  expect(isImageAvatar("  data:image/svg+xml;base64,AAAA  ")).toBe(true);
});
