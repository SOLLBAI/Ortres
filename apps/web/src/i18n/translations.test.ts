import { describe, expect, it } from "vite-plus/test";

import de from "./translations/de.json";
import en from "./translations/en.json";
import es from "./translations/es.json";
import fr from "./translations/fr.json";
import ja from "./translations/ja.json";
import ko from "./translations/ko.json";
import ptBR from "./translations/pt-BR.json";
import ru from "./translations/ru.json";
import sv from "./translations/sv.json";
import zh from "./translations/zh.json";

// The command palette's settings rows and search footers. Broken bytes once produced different
// keys ("Settings Â· {section}", "Searching messagesâ€¦"), so their old translations were lost.
const KEYS = {
  settings: "60e47b3da5901619",
  messages: "dbc0288da29ce1d4",
  threadMessages: "889266d70ae46113",
} as const;

const catalogs = {
  de,
  es,
  fr,
  ja,
  ko,
  ptBR,
  ru,
  sv,
  zh,
} as unknown as Record<string, Record<string, string>>;

describe("command palette translations", () => {
  it("keeps the middle dot and ellipsis in the source catalog", () => {
    expect(en[KEYS.settings]).toBe("Settings · {section}");
    expect(en[KEYS.messages]).toBe("Searching messages…");
    expect(en[KEYS.threadMessages]).toBe("Searching thread messages…");
  });

  it.each(Object.keys(catalogs))(
    "%s translates the palette strings without broken bytes",
    (locale) => {
      const catalog = catalogs[locale]!;
      expect(catalog[KEYS.settings]).toContain("·");
      expect(catalog[KEYS.messages]).toContain("…");
      expect(catalog[KEYS.threadMessages]).toContain("…");
      expect(JSON.stringify(catalog)).not.toMatch(/Â·|â€¦|Ã¢/);
    },
  );
});
