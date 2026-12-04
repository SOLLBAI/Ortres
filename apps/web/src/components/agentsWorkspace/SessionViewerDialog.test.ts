import { describe, expect, it } from "vite-plus/test";

import { viewableSessionMessages } from "./SessionViewerDialog";

describe("viewableSessionMessages", () => {
  it("keeps the user and assistant messages in order and drops system notes and blanks", () => {
    const messages = [
      { id: "1", role: "user", text: "@Lead hello", streaming: false },
      { id: "2", role: "system", text: "Context compacted", streaming: false },
      { id: "3", role: "assistant", text: "  ", streaming: true },
      { id: "4", role: "assistant", text: "Hi! Here is the plan.", streaming: false },
    ];
    expect(viewableSessionMessages(messages).map((message) => message.id)).toEqual(["1", "4"]);
  });
});
