import { expect, it } from "vite-plus/test";

import { modelOptionTriggerLabel } from "./agentModelLabels";

it("shows a routed model by its short name, like the chat composer", () => {
  const model = { slug: "tokenrouter/deepseek/deepseek-v4", name: "deepseek-v4" };
  expect(modelOptionTriggerLabel(model)).toBe("deepseek-v4");
  expect(modelOptionTriggerLabel({ ...model, shortName: "DeepSeek V4" })).toBe("DeepSeek V4");
  expect(modelOptionTriggerLabel({ slug: "x/big-pickle", name: "Big Pickle" })).toBe("Big Pickle");
});
