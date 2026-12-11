#!/usr/bin/env node
// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - a one-shot CI check; synchronous Node APIs keep it small.
// Fails when a web catalog key added since the base still holds its English text. Brand names,
// product names, technical identifiers and placeholder-only labels may stay English.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const root = NodePath.resolve(import.meta.dirname, "..");
const catalogDir = NodePath.join(root, "apps/web/src/i18n/translations");
const baseRef = process.env.I18N_BASE_REF ?? "8cfec9c5";
const locales = ["de", "es", "fr", "ja", "ko", "pt-BR", "ru", "sv", "zh"];

// Words that name a product, protocol or role and read the same in every locale.
const ALLOWED_WORDS = new Set([
  "ACP",
  "AI",
  "Agent",
  "Amazon",
  "Android",
  "Anthropic",
  "API",
  "Avatar",
  "Backend",
  "CI",
  "Claude",
  "Codex",
  "DevOps",
  "Electron",
  "Frontend",
  "GitHub",
  "Global",
  "GPU",
  "IDE",
  "Installation",
  "JSON",
  "Linux",
  "M3",
  "MCP",
  "macOS",
  "max",
  "Metro",
  "min",
  "OpenAI",
  "Playwright",
  "PM",
  "PR",
  "QA",
  "React",
  "SKILL",
  "SSH",
  "Stripe",
  "T3",
  "Tailscale",
  "Team",
  "URL",
  "Windows",
  "md",
]);

// Loanwords a locale spells as English does, so equal text there is a translation.
const SAME_BY_LOCALE: Record<string, ReadonlySet<string>> = {
  de: new Set([
    "Agent",
    "Blocker",
    "Designer",
    "Delegation",
    "Format: {format}",
    "Global",
    "Installation",
    "Manager",
    "Manager · {team}",
    "Parallel: {project}",
    "Status",
    "Team",
    "Transport: {transport}",
    "Version: {version}",
  ]),
  fr: new Set([
    "Agent",
    "Angle",
    "Communication",
    "Designer",
    "Documentation",
    "Instructions",
    "Parent",
    "Pause",
    "Placement",
    "Source",
    "Urgent",
    "agents",
    "source",
  ]),
  "pt-BR": new Set(["Backup", "Designer", "Global", "Status"]),
  es: new Set(["Plan"]),
  sv: new Set([
    "Backend Platform Agent",
    "Designer",
    "Delegation",
    "Format: {format}",
    "Global",
    "Installation",
    "Manager · {team}",
    "Status",
    "Tag: {tag}",
    "Transport: {transport}",
    "Version: {version}",
  ]),
};

const readJson = (file: string) =>
  JSON.parse(NodeFS.readFileSync(file, "utf8")) as Record<string, unknown>;
const englishWords = (value: unknown) =>
  JSON.stringify(value)
    .replace(/\{[^}]*\}/g, " ")
    .replace(/<[^>]+>/g, " ")
    .match(/[A-Za-z]+/g) ?? [];

const mayStayEnglish = (value: unknown) => {
  const words = englishWords(value);
  return words.every((word) => ALLOWED_WORDS.has(word));
};

const apps = [
  ["web", catalogDir],
  ["mobile", NodePath.join(root, "apps/mobile/src/i18n/translations")],
  ["desktop", NodePath.join(root, "apps/desktop/src/i18n/translations")],
] as const;

// The app was renamed from M3 Code (and earlier T3 Code) to Ortres. A string that only changed
// the product name is not new copy, so it keeps whatever translation status it had at the base.
const beforeRename = (value: unknown, baseTexts: ReadonlySet<string>) => {
  const text = JSON.stringify(value).replaceAll("Ortres Plugins", "M3 Plugins");
  const variants = [
    text.replaceAll("Ortres", "M3 Code"),
    text
      .replace(/\b(an|An) Ortres/g, (_, article: string) => `${article[0]} M3 Code`)
      .replaceAll("Ortres", "M3 Code"),
  ];
  // Also match strings that only changed T3 Code -> Ortres since the base.
  variants.push(
    text
      .replace(/\b(an|An) Ortres/g, (_, article: string) => `${article[0]} T3 Code`)
      .replaceAll("Ortres", "T3 Code"),
    text.replaceAll("Ortres", "T3 Code"),
  );
  return variants.some((candidate) => baseTexts.has(candidate));
};

const problems: string[] = [];
let total = 0;
for (const [app, directory] of apps) {
  const baseCatalog = NodeChildProcess.spawnSync(
    "git",
    ["show", `${baseRef}:apps/${app}/src/i18n/translations/en.json`],
    { cwd: root, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
  );
  if (baseCatalog.status !== 0) {
    console.error(
      `Could not read ${app} en.json at ${baseRef}. Set I18N_BASE_REF to a ref this checkout has.\n${baseCatalog.stderr}`,
    );
    process.exit(1);
  }
  const base: Record<string, unknown> = JSON.parse(baseCatalog.stdout);
  const source = readJson(NodePath.join(directory, "en.json"));
  const baseTexts = new Set(Object.values(base).map((value) => JSON.stringify(value)));
  const newKeys = Object.keys(source).filter(
    (key) => !Object.hasOwn(base, key) && !beforeRename(source[key], baseTexts),
  );
  total += newKeys.length;
  for (const locale of locales) {
    const catalog = readJson(NodePath.join(directory, `${locale}.json`));
    for (const key of newKeys) {
      const english = source[key];
      if (JSON.stringify(catalog[key]) !== JSON.stringify(english)) continue;
      if (mayStayEnglish(english)) continue;
      if (typeof english === "string" && SAME_BY_LOCALE[locale]?.has(english)) continue;
      problems.push(`${app}/${locale}.json: ${key} ${JSON.stringify(english)} is still English`);
    }
  }
}

if (problems.length > 0) {
  console.error(problems.join("\n"));
  console.error(
    `\n${problems.length} new key(s) are untranslated. Translate them in every locale, or add a brand/technical word to ALLOWED_WORDS in scripts/i18n-new-key-check.ts.`,
  );
  process.exitCode = 1;
} else {
  console.log(
    `All ${total} keys added since ${baseRef} across web, mobile and desktop are translated (or may stay English).`,
  );
}
