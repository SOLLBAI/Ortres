import { describe, expect, it } from "vite-plus/test";

import { chatScrollEdges } from "./useChatScroll";

describe("chatScrollEdges", () => {
  it("treats a log scrolled within a small margin of an edge as at that edge", () => {
    expect(chatScrollEdges({ scrollTop: 0, scrollHeight: 1000, clientHeight: 300 })).toEqual({
      atTop: true,
      atBottom: false,
    });
    expect(chatScrollEdges({ scrollTop: 690, scrollHeight: 1000, clientHeight: 300 })).toEqual({
      atTop: false,
      atBottom: true,
    });
    expect(chatScrollEdges({ scrollTop: 300, scrollHeight: 1000, clientHeight: 300 })).toEqual({
      atTop: false,
      atBottom: false,
    });
  });
});
