import { EnvironmentId, ThreadId } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  buildNewThreadLink,
  parseNewThreadLink,
  parsePromptLinkRepository,
  parseThreadLinkPrompt,
  promptLinkAppPath,
  promptLinkDeepLink,
  sanitizeLinkedPrompt,
  withoutPromptLinkParams,
} from "./promptLinks.ts";
import { hostedThreadLink } from "./threadLinks.ts";

describe("sanitizeLinkedPrompt", () => {
  it("removes characters a reader cannot see and counts them", () => {
    const tagged = "rate me" + String.fromCodePoint(0xe0041, 0xe0042);
    expect(sanitizeLinkedPrompt(`a\u200Bb\u202Ec\uFEFF${tagged}`)).toEqual({
      text: "abcrate me",
      hiddenCharacters: 5,
    });
    expect(sanitizeLinkedPrompt("a\u2028b\u2029c")).toEqual({
      text: "a\nb\nc",
      hiddenCharacters: 0,
    });
  });

  it("keeps emoji sequences intact", () => {
    const family = "\u{1F468}\u200D\u{1F469}\u200D\u{1F467}";
    const heart = "\u2764\uFE0F";
    expect(sanitizeLinkedPrompt(`${family} ${heart}`)).toEqual({
      text: `${family} ${heart}`,
      hiddenCharacters: 0,
    });
    expect(sanitizeLinkedPrompt("a\u200Db").hiddenCharacters).toBe(1);
    expect(sanitizeLinkedPrompt("\u{1F468}\u200D").hiddenCharacters).toBe(1);
    expect(sanitizeLinkedPrompt("\u{20000}\u200D\u{20001}").hiddenCharacters).toBe(1);
  });
});

describe("parseNewThreadLink", () => {
  it("reads a shared prompt with its optional repository and model", () => {
    const result = parseNewThreadLink(
      "?prompt=Rate+me&repo=https://github.com/pingdotgg/t3code.git&provider=Codex&model=gpt-5",
    );
    expect(result).toEqual({
      ok: true,
      value: {
        kind: "new",
        prompt: { text: "Rate me", hiddenCharacters: 0 },
        repository: {
          host: "github.com",
          path: "pingdotgg/t3code",
          url: "https://github.com/pingdotgg/t3code",
        },
        provider: "codex",
        model: "gpt-5",
      },
    });
  });

  it("reads a pull request link, whose prompt is optional", () => {
    for (const pr of [
      "pingdotgg/t3code/42",
      "pingdotgg/t3code%2342",
      "https://github.com/pingdotgg/t3code/pull/42/files",
    ]) {
      expect(parseNewThreadLink(`?pr=${pr}`)).toEqual({
        ok: true,
        value: {
          kind: "pull-request",
          pullRequest: {
            repository: {
              host: "github.com",
              path: "pingdotgg/t3code",
              url: "https://github.com/pingdotgg/t3code",
            },
            number: 42,
            url: "https://github.com/pingdotgg/t3code/pull/42",
          },
          prompt: null,
        },
      });
    }
  });

  it("reads Bitbucket and GitLab repositories and pull requests", () => {
    const repository = parseNewThreadLink("?prompt=go&repo=https://bitbucket.org/team/app");
    expect(repository).toEqual({
      ok: true,
      value: {
        kind: "new",
        prompt: { text: "go", hiddenCharacters: 0 },
        repository: {
          host: "bitbucket.org",
          path: "team/app",
          url: "https://bitbucket.org/team/app",
        },
        provider: null,
        model: null,
      },
    });
    const gitlab = parseNewThreadLink("?prompt=go&repo=https://gitlab.com/group/sub/app.git");
    expect(gitlab.ok && gitlab.value.kind === "new" && gitlab.value.repository).toEqual({
      host: "gitlab.com",
      path: "group/sub/app",
      url: "https://gitlab.com/group/sub/app",
    });
    const bitbucketPr = parseNewThreadLink("?pr=https://bitbucket.org/team/app/pull-requests/7");
    expect(
      bitbucketPr.ok && bitbucketPr.value.kind === "pull-request" && bitbucketPr.value.pullRequest,
    ).toEqual({
      repository: {
        host: "bitbucket.org",
        path: "team/app",
        url: "https://bitbucket.org/team/app",
      },
      number: 7,
      url: "https://bitbucket.org/team/app/pull-requests/7",
    });
    const gitlabPr = parseNewThreadLink("?pr=https://gitlab.com/group/sub/app/-/merge_requests/9");
    expect(
      gitlabPr.ok && gitlabPr.value.kind === "pull-request" && gitlabPr.value.pullRequest,
    ).toEqual({
      repository: {
        host: "gitlab.com",
        path: "group/sub/app",
        url: "https://gitlab.com/group/sub/app",
      },
      number: 9,
      url: "https://gitlab.com/group/sub/app/-/merge_requests/9",
    });
  });

  it("reads Azure DevOps repositories and pull requests", () => {
    expect(parsePromptLinkRepository("https://dev.azure.com/org/project/_git/app")).toEqual({
      host: "dev.azure.com",
      path: "org/project/_git/app",
      url: "https://dev.azure.com/org/project/_git/app",
    });
    expect(parsePromptLinkRepository("https://dev.azure.com/org/project/app")).toBeNull();
    const repository = parseNewThreadLink(
      "?prompt=go&repo=https://dev.azure.com/org/project/_git/app",
    );
    expect(repository.ok && repository.value.kind === "new" && repository.value.repository).toEqual(
      {
        host: "dev.azure.com",
        path: "org/project/_git/app",
        url: "https://dev.azure.com/org/project/_git/app",
      },
    );
    const pullRequest = parseNewThreadLink(
      "?pr=https://dev.azure.com/org/project/_git/app/pullrequest/7",
    );
    expect(
      pullRequest.ok && pullRequest.value.kind === "pull-request" && pullRequest.value.pullRequest,
    ).toEqual({
      repository: {
        host: "dev.azure.com",
        path: "org/project/_git/app",
        url: "https://dev.azure.com/org/project/_git/app",
      },
      number: 7,
      url: "https://dev.azure.com/org/project/_git/app/pullrequest/7",
    });
  });

  it("refuses links it cannot open safely", () => {
    expect(parseNewThreadLink("?repo=a/b").ok).toBe(false);
    expect(parseNewThreadLink("?prompt=%E2%80%8B").ok).toBe(false);
    expect(parseThreadLinkPrompt("?prompt=%E2%80%8B").ok).toBe(false);
    expect(parseNewThreadLink("?prompt=x&repo=../etc").ok).toBe(false);
    expect(parseNewThreadLink(`?prompt=${"x".repeat(8_001)}`).ok).toBe(false);
  });
});

describe("thread links", () => {
  it("reads the prompt and leaves other parameters in place", () => {
    expect(parseThreadLinkPrompt("?prompt=Fix+it")).toEqual({
      ok: true,
      value: { text: "Fix it", hiddenCharacters: 0 },
    });
    expect(parseThreadLinkPrompt("?panel=diff")).toEqual({ ok: true, value: null });
    expect(withoutPromptLinkParams("?prompt=x&panel=diff")).toBe("?panel=diff");
  });
});

describe("link round trips", () => {
  it("builds a link that parses back to the same prompt", () => {
    const link = buildNewThreadLink({
      prompt: "Swear count & rating?",
      repository: {
        host: "github.com",
        path: "pingdotgg/t3code",
        url: "https://github.com/pingdotgg/t3code",
      },
      provider: "claudeAgent",
      model: "opus",
    });
    const path = promptLinkAppPath(link);
    expect(path).toBe(new URL(link).pathname + new URL(link).search);
    const parsed = parseNewThreadLink(new URL(link).search);
    expect(parsed.ok && parsed.value.kind === "new" && parsed.value.prompt.text).toBe(
      "Swear count & rating?",
    );
  });

  it("opens a copied thread link in the app at that thread", () => {
    const link = hostedThreadLink({
      environmentId: EnvironmentId.make("env-1"),
      threadId: ThreadId.make("mcp:1"),
    });
    const path = promptLinkAppPath(link);
    expect(path).toBe("/env-1/mcp%3A1");
    const deepLink = promptLinkDeepLink(path!);
    expect(deepLink).toBe("t3code://threads/env-1/mcp%3A1");
    expect(promptLinkAppPath(deepLink)).toBe(path);
  });

  it("maps app scheme and hosted links to in-app paths, and nothing else", () => {
    expect(promptLinkAppPath("t3code://new?prompt=hi")).toBe("/new?prompt=hi");
    expect(promptLinkAppPath("t3code-dev://threads/env-1/thread-1")).toBe("/env-1/thread-1");
    expect(promptLinkAppPath("https://app.t3.codes/env-1/thread-1?prompt=go")).toBe(
      "/env-1/thread-1?prompt=go",
    );
    expect(promptLinkAppPath("https://app.t3.codes/threads/env-1/thread-1")).toBe(
      "/env-1/thread-1",
    );
    expect(promptLinkAppPath("https://app.t3.codes/threads/env-1/thread-1?prompt=go")).toBe(
      "/env-1/thread-1?prompt=go",
    );
    // The web app's own thread route, reloaded, is no link.
    expect(promptLinkAppPath("https://app.t3.codes/env-1/thread-1")).toBeNull();
    expect(promptLinkAppPath("https://app.t3.codes/threads/env-1")).toBeNull();
    expect(promptLinkAppPath("https://app.t3.codes/settings/general")).toBeNull();
    expect(promptLinkAppPath("https://evil.test/new?prompt=hi")).toBeNull();
    expect(promptLinkAppPath("t3code://app/index.html")).toBeNull();
  });

  it("maps links in browsers without URL.canParse, such as Safari before 17", () => {
    const canParse = URL.canParse;
    Reflect.deleteProperty(URL, "canParse");
    try {
      expect(promptLinkAppPath("https://app.t3.codes/new?prompt=hi")).toBe("/new?prompt=hi");
      expect(promptLinkAppPath("https://app.t3.codes/")).toBeNull();
      expect(promptLinkAppPath("not a url")).toBeNull();
    } finally {
      URL.canParse = canParse;
    }
  });
});
