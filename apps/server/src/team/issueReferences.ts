/**
 * Issue numbers a team task names together with the issue's title, as in
 * `Fix issue #303: 'Shared agent library ignores --base-dir'`. A manager handing out a long list
 * of issues can pair a number with another issue's title; checking the pair against the tracker
 * catches that before the task goes out.
 */

const OPENING_QUOTES = `'"“‘\``;
const CLOSING_QUOTES = `'"”’\``;
// Only a colon or dash may sit between the number and the quote, as in `#303: 'Title'`. Allowing
// any text there read `(#661)`), then push…` as a quoted title (the backtick closing a code
// span) and refused a correct hand-off to the whole team.
const QUOTED_ISSUE = new RegExp(
  `#(\\d{1,7})\\b\\s*(?:[:\\-–—]\\s*)?[${OPENING_QUOTES}]([^${CLOSING_QUOTES}\\n]{8,300})`,
  "g",
);
const MAX_REFERENCES = 20;
const COMPARED_LENGTH = 30;

export interface QuotedIssueReference {
  readonly key: string;
  readonly quotedTitle: string;
}

/** Each issue number followed by a quoted title, once per number. */
export function quotedIssueReferences(text: string): ReadonlyArray<QuotedIssueReference> {
  const found = new Map<string, string>();
  for (const match of text.matchAll(QUOTED_ISSUE)) {
    const key = match[1]!;
    // A `Branch:` line names a branch, not the issue's title: a branch name once read as an
    // issue's title and refused a correct hand-off. A match whose line names a branch before the
    // quoted text is not a title.
    const lineStart = text.lastIndexOf("\n", match.index) + 1;
    if (/\bbranch\s*:/i.test(text.slice(lineStart, match.index + match[0].length))) continue;
    if (!found.has(key)) found.set(key, match[2]!.trim());
    if (found.size >= MAX_REFERENCES) break;
  }
  return [...found].map(([key, quotedTitle]) => ({ key, quotedTitle }));
}

const normalize = (value: string) =>
  value
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, " ")
    .trim();

/**
 * Whether a quoted title is the issue's title. The quote may be cut short (at an apostrophe in
 * the title, or shortened by the writer), so its start is compared.
 */
export function quotedTitleMatches(quotedTitle: string, issueTitle: string): boolean {
  const quoted = normalize(quotedTitle).slice(0, COMPARED_LENGTH);
  if (quoted.length < 8) return true;
  return normalize(issueTitle).startsWith(quoted);
}
