// Records the Markdown trees the Rust port in rust/crates/ortres-shared is compared with, in
// rust/fixtures/markdown. The inputs are the `markdown` of the cases already there; add a case
// with only its inputs to record a new one. Run it from packages/shared.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import remarkRehype from "remark-rehype";
import { type PluggableList, unified } from "unified";

import {
  CHAT_MARKDOWN_REHYPE_PLUGINS,
  CHAT_MARKDOWN_REMARK_PLUGINS,
  CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS,
  CHAT_USER_MARKDOWN_REMARK_PLUGINS,
  remarkEnableOrderedListNumbers,
} from "../src/markdownPipeline.ts";

const PARSER_OPTIONS = {
  commonmark: [],
  gfm: [remarkGfm],
  noSingleTilde: [[remarkGfm, { singleTilde: false }]],
  chat: CHAT_MARKDOWN_REMARK_PLUGINS,
} satisfies Record<string, PluggableList>;

const PLUGINS = {
  chat: CHAT_MARKDOWN_REMARK_PLUGINS,
  user: [
    ...CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS,
    ...CHAT_USER_MARKDOWN_REMARK_PLUGINS,
    remarkEnableOrderedListNumbers,
  ],
} satisfies Record<string, PluggableList>;

interface TreeCase {
  readonly options: keyof typeof PARSER_OPTIONS;
  readonly markdown: string;
}

interface HastCase {
  readonly plugins: keyof typeof PLUGINS;
  readonly markdown: string;
}

const directory = NodePath.resolve(
  NodePath.dirname(NodeURL.fileURLToPath(import.meta.url)),
  "../../../rust/fixtures/markdown",
);

function rewrite<Case>(name: string, record: (input: Case) => object): void {
  const path = NodePath.join(directory, name);
  const cases = JSON.parse(NodeFS.readFileSync(path, "utf8")) as Case[];
  const lines = cases.map((input) => JSON.stringify(record(input)));
  NodeFS.writeFileSync(path, `[\n${lines.join(",\n")}\n]\n`);
}

rewrite<TreeCase>("trees.json", ({ options, markdown }) => ({
  options,
  markdown,
  tree: unified().use(remarkParse).use(PARSER_OPTIONS[options]).parse(markdown),
}));

rewrite<HastCase>("hast.json", ({ plugins, markdown }) => {
  const parser = unified().use(remarkParse).use(PLUGINS[plugins]);
  // The next plugins change the tree they get.
  const mdast = parser.runSync(parser.parse(markdown), markdown);
  const recordedMdast = structuredClone(mdast);
  const hast = unified().use(remarkRehype, { allowDangerousHtml: true }).runSync(mdast);
  const recordedHast = structuredClone(hast);
  const rendered = unified().use(CHAT_MARKDOWN_REHYPE_PLUGINS).runSync(hast, markdown);
  return { plugins, markdown, mdast: recordedMdast, hast: recordedHast, rendered };
});
