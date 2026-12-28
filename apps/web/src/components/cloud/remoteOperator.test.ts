import { describe, expect, it } from "vite-plus/test";

import { remoteOperator } from "./remoteOperator";

describe("remoteOperator", () => {
  it("names T3 Tools only for its own domain", () => {
    expect(remoteOperator("https://app.t3.codes").t3Tools).toBe(true);
    expect(remoteOperator("https://relay.t3.codes").t3Tools).toBe(true);
    expect(remoteOperator("https://pair.example.com:8443")).toEqual({
      host: "pair.example.com:8443",
      t3Tools: false,
    });
    expect(remoteOperator("https://nott3.codes").t3Tools).toBe(false);
    expect(remoteOperator("https://t3.codes.example.com").t3Tools).toBe(false);
  });
});
