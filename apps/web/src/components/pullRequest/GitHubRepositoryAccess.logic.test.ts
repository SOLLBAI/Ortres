import { describe, expect, it } from "vite-plus/test";

import {
  allGitHubRepositoryNames,
  groupGitHubRepositories,
  isGitHubRepositoryAuthorized,
  normalizeGitHubRepository,
  setGitHubRepositoryAuthorized,
} from "./GitHubRepositoryAccess.logic";

const repository = (nameWithOwner: string, account: string, privateRepository = false) => ({
  nameWithOwner,
  account,
  url: `https://github.com/${nameWithOwner}`,
  sshUrl: `git@github.com:${nameWithOwner}.git`,
  private: privateRepository,
});

describe("GitHub repository authorization", () => {
  it("normalizes clone URLs and remote spellings to owner/name", () => {
    expect(normalizeGitHubRepository("https://github.com/Acme/One.git")).toBe("acme/one");
    expect(normalizeGitHubRepository("git@github.com:Acme/One.git")).toBe("acme/one");
    expect(normalizeGitHubRepository(" Acme/One ")).toBe("acme/one");
  });

  it("matches an authorized repository regardless of spelling", () => {
    expect(isGitHubRepositoryAuthorized(["Acme/One"], "https://github.com/acme/one.git")).toBe(
      true,
    );
    expect(isGitHubRepositoryAuthorized(["acme/two"], "acme/one")).toBe(false);
  });

  it("adds and removes one repository without disturbing the rest", () => {
    expect(setGitHubRepositoryAuthorized(["acme/two"], "Acme/One", true)).toEqual([
      "acme/two",
      "acme/one",
    ]);
    expect(setGitHubRepositoryAuthorized(["acme/one", "acme/two"], "acme/one", false)).toEqual([
      "acme/two",
    ]);
    expect(setGitHubRepositoryAuthorized(["acme/one"], "ACME/ONE", false)).toEqual([]);
  });
});

describe("GitHub repository grouping", () => {
  it("groups by account and sorts accounts and repositories", () => {
    expect(
      groupGitHubRepositories([
        repository("zeta/two", "zeta"),
        repository("acme/two", "acme", true),
        repository("acme/one", "acme"),
        repository("zeta/one", "zeta"),
      ]),
    ).toEqual([
      {
        account: "acme",
        repositories: [repository("acme/one", "acme"), repository("acme/two", "acme", true)],
      },
      {
        account: "zeta",
        repositories: [repository("zeta/one", "zeta"), repository("zeta/two", "zeta")],
      },
    ]);
  });

  it("lists unique normalized names for selecting every repository", () => {
    expect(
      allGitHubRepositoryNames([
        repository("acme/one", "acme"),
        repository("Acme/One", "acme"),
        repository("zeta/two", "zeta"),
      ]),
    ).toEqual(["acme/one", "zeta/two"]);
  });
});
