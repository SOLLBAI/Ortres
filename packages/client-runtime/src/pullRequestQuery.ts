import type { PullRequestListFilters } from "@ortres/contracts";

const REVIEW_VALUES: Record<string, PullRequestListFilters["review"]> = {
  approved: "approved",
  changes_requested: "changes-requested",
  "changes-requested": "changes-requested",
  required: "review-required",
  "review-required": "review-required",
  none: "none",
};
const CHECKS_VALUES: Record<string, PullRequestListFilters["checks"]> = {
  success: "passing",
  passing: "passing",
  failure: "failing",
  failing: "failing",
};

const WHITESPACE = /\s/u;
const MAX_QUALIFIER_VALUES = 10;
const MAX_QUALIFIER_LENGTH = 200;
const MAX_TEXT_LENGTH = 200;

function quotedEnd(raw: string, open: number): number | null {
  let index = open + 1;
  while (index < raw.length) {
    if (raw[index] === "\\") {
      let slashesEnd = index;
      while (raw[slashesEnd] === "\\") slashesEnd += 1;
      if (raw[slashesEnd] === '"' && (slashesEnd - index) % 2 === 1) {
        index = slashesEnd + 1;
        continue;
      }
      index = slashesEnd;
      continue;
    }
    if (raw[index] === '"') return index + 1;
    index += 1;
  }
  return null;
}

function decodeQuoted(raw: string, start: number, end: number): string {
  let result = "";
  let index = start;
  while (index < end) {
    if (raw[index] !== "\\") {
      result += raw[index];
      index += 1;
      continue;
    }
    let slashesEnd = index;
    while (slashesEnd < end && raw[slashesEnd] === "\\") slashesEnd += 1;
    const slashes = slashesEnd - index;
    if (slashes % 2 === 1 && slashesEnd < end && raw[slashesEnd] === '"') {
      result += `${"\\".repeat(slashes - 1)}"`;
      index = slashesEnd + 1;
    } else {
      result += "\\".repeat(slashes);
      index = slashesEnd;
    }
  }
  return result;
}

function queryTokens(raw: string): string[] {
  const tokens: string[] = [];
  let index = 0;
  while (index < raw.length) {
    while (index < raw.length && WHITESPACE.test(raw[index]!)) index += 1;
    if (index >= raw.length) break;
    const start = index;
    while (index < raw.length && !WHITESPACE.test(raw[index]!)) {
      if (raw[index] === '"') index = quotedEnd(raw, index) ?? raw.length;
      else index += 1;
    }
    tokens.push(raw.slice(start, index));
  }
  return tokens;
}

function qualifierValue(raw: string): string {
  let result = "";
  let index = 0;
  while (index < raw.length) {
    if (raw[index] !== '"') {
      result += raw[index];
      index += 1;
      continue;
    }
    const end = quotedEnd(raw, index);
    if (end === null) {
      result += raw.slice(index + 1);
      break;
    }
    result += decodeQuoted(raw, index + 1, end - 1);
    index = end;
  }
  return result.trim();
}

function splitQualifierList(raw: string): string[] {
  const parts: string[] = [];
  let start = 0;
  let index = 0;
  while (index < raw.length) {
    if (raw[index] === '"') {
      index = quotedEnd(raw, index) ?? raw.length;
      continue;
    }
    if (raw[index] === ",") {
      parts.push(raw.slice(start, index));
      start = index + 1;
    }
    index += 1;
  }
  parts.push(raw.slice(start));
  return parts.map(qualifierValue).filter((part) => part.length > 0);
}

function textWord(token: string): string {
  return token.startsWith('"') && quotedEnd(token, 0) === token.length
    ? qualifierValue(token)
    : token;
}

/** The words a local list matches: quoted phrases lose their quote marks and empty ones are dropped. */
export function pullRequestSearchText(raw: string): string {
  const words: string[] = [];
  for (const token of queryTokens(raw)) {
    const word = textWord(token);
    if (word.length > 0) words.push(word);
  }
  return words.join(" ").trim();
}

/** `me` and `@me` both name the viewer; logins are case-insensitive. */
function authorKey(login: string): string {
  return login.toLowerCase().replace(/^@me$/, "me");
}

function boundedNames(names: ReadonlyArray<string>): string[] {
  return names
    .slice(0, MAX_QUALIFIER_VALUES)
    .map((name) => name.slice(0, MAX_QUALIFIER_LENGTH).trim())
    .filter((name) => name.length > 0);
}

export function parsePullRequestQuery(raw: string): {
  readonly text: string;
  readonly filters: PullRequestListFilters;
} {
  const text: string[] = [];
  const labels: string[][] = [];
  const excludedLabels: string[] = [];
  // `null` once two different logins are named: GitHub ORs them, the contract carries one.
  let author: string | null | undefined;
  let draft: PullRequestListFilters["draft"];
  let review: PullRequestListFilters["review"];
  let checks: PullRequestListFilters["checks"];
  for (const token of queryTokens(raw)) {
    const qualifier = /^(-?)([A-Za-z][A-Za-z0-9_-]*):(.*)$/.exec(token);
    const value = qualifier === null ? "" : qualifierValue(qualifier[3] ?? "");
    const negated = qualifier?.[1] === "-";
    switch (value.length === 0 ? "" : (qualifier?.[2]?.toLowerCase() ?? "")) {
      case "label": {
        const names = boundedNames(splitQualifierList(qualifier?.[3] ?? ""));
        if (names.length === 0) break;
        if (negated) excludedLabels.push(...names);
        else labels.push(names);
        continue;
      }
      case "author": {
        if (negated) break;
        const login = value.slice(0, MAX_QUALIFIER_LENGTH).trim();
        if (author === undefined) author = login;
        else if (author === null || authorKey(author) !== authorKey(login)) author = null;
        continue;
      }
      case "draft":
        if (value.toLowerCase() !== "true" && value.toLowerCase() !== "false") break;
        draft = (value.toLowerCase() === "true") !== negated ? "only" : "hide";
        continue;
      case "review": {
        const key = value.toLowerCase();
        const decision =
          !negated && Object.hasOwn(REVIEW_VALUES, key) ? REVIEW_VALUES[key] : undefined;
        if (decision === undefined) break;
        review = decision;
        continue;
      }
      case "status":
      case "checks": {
        const key = value.toLowerCase();
        const state =
          !negated && Object.hasOwn(CHECKS_VALUES, key) ? CHECKS_VALUES[key] : undefined;
        if (state === undefined) break;
        checks = state;
        continue;
      }
      // GitHub's own search qualifiers, not labels: the list sets scope and order itself.
      case "is":
      case "archived":
      case "state":
      case "repo":
      case "org":
      case "user":
      case "sort":
        continue;
      case "":
        break;
      default:
        if (!value.startsWith("/")) {
          const names = boundedNames(
            splitQualifierList(qualifier?.[3] ?? "").map((name) =>
              name.includes(":") ? name : `${qualifier?.[2] ?? ""}:${name}`,
            ),
          );
          if (names.length === 0) break;
          if (negated) excludedLabels.push(...names);
          else labels.push(names);
          continue;
        }
    }
    // Hosts search the text as words or quote it whole, so a phrase's own quotes would be searched.
    const word = textWord(token);
    if (word.length > 0) text.push(word);
  }
  return {
    text: text.join(" ").slice(0, MAX_TEXT_LENGTH).trim(),
    filters: {
      ...(labels.length === 0 ? {} : { labels: labels.slice(0, MAX_QUALIFIER_VALUES) }),
      ...(excludedLabels.length === 0
        ? {}
        : { excludedLabels: excludedLabels.slice(0, MAX_QUALIFIER_VALUES) }),
      ...(typeof author === "string" ? { author } : {}),
      ...(draft === undefined ? {} : { draft }),
      ...(review === undefined ? {} : { review }),
      ...(checks === undefined ? {} : { checks }),
    },
  };
}

/**
 * The Draft menu shows a typed `draft:` qualifier, so picking another value has to take the
 * qualifier out of the query: left in, it would keep outranking whatever the menu stores.
 */
export function applyPullRequestDraftFilterChange(
  query: string,
  menuFilters: PullRequestListFilters,
  next: PullRequestListFilters,
) {
  const typedDraft = parsePullRequestQuery(query).filters.draft;
  if (next.draft === (typedDraft ?? menuFilters.draft))
    return { query, filters: { ...next, draft: menuFilters.draft } };
  return {
    query:
      typedDraft === undefined
        ? query
        : queryTokens(query)
            .filter((token) => parsePullRequestQuery(token).filters.draft === undefined)
            .join(" "),
    filters: next,
  };
}
