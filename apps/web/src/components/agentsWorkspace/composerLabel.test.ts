import { expect, it } from "vite-plus/test";

import { composerLabel } from "./ModelPicker";

it("shows a routed model by the last part of its path, like the chat composer", () => {
  const model = { slug: "tokenrouter/deepseek/deepseek-v4", name: "deepseek-v4" };
  expect(composerLabel(model, "Tokenrouter/deepseek/deepseek-v4")).toBe("deepseek-v4");
  expect(composerLabel({ ...model, shortName: "DeepSeek V4" }, "x/y")).toBe("DeepSeek V4");
  expect(composerLabel(model, "Big Pickle")).toBe("Big Pickle");
});
