# X858 #2122 X859 #2123 X820 #2115 light analysis (refs #2122 #2123 #2115)

## Status
- X858 grove/ocean/ember themes BLOCKED by #1977 X857 themePalettes 1-372 (needs shared types ThemeDefinition ThemeColors etc)
- X859 iris + BUILT_IN_THEMES + getThemeColorsForAppearance BLOCKED by #1977
- X820 markdownLeadingWhitespace 381 lines BLOCKED by #1961 X818 markdownGithubAlerts (GITHUB_ALERT_MARKER)

All three analysis only per light pool.

## X858 grove/ocean/ember (lines 373-777)

**Declarations:** GROVE_THEME, OCEAN_THEME, EMBER_THEME

**Source 373-777:**
- GROVE_THEME id grove label Grove appearance light colors map ~50 keys oklch(...) strings:
  canvas/chrome/toolbar identical oklch(0.972369 0.005497 157.15), toolbarForeground 0.222003..., border, accent etc, plus variants.dark full alternative dark set canvas 0.260865 etc
  sidebarArtwork true
- OCEAN_THEME id ocean appearance light colors similar structure oklch 0.974199... toolbar 241.597 hue, variants dark canvas 0.242641 0.024125 250.573
- EMBER_THEME id ember label Ember appearance light canvas 0.976527 0.002685 60.725 hue ~60 orange, variants dark canvas 0.245899...

**Pattern for Rust:**
- ThemeDefinition already should be defined in mod.rs from #1977 (shared types id, label, appearance ThemeAppearance light/dark, colors ThemeColors struct with many fields, variants map appearance->colors, sidebarArtwork bool)
- Each theme const: grove_theme.rs should define pub const GROVE_THEME etc or fn returning ThemeDefinition with exact oklch strings byte-for-byte
- Need to copy all strings exactly, grep will verify
- No logic, just data constants

**Tests:** No TS test, write branch tests checking id/label/appearance and some color values from own code.

**Rust file allowed:** rust/crates/ortres-shared/src/theme_palettes/grove_theme.rs must not redefine types, use what mod.rs defines

## X859 iris + builtins (lines 778-927)

**Declarations:** IRIS_THEME, BUILT_IN_THEMES, getThemeColorsForAppearance

**Source 778-927:**
- IRIS_THEME id iris label Iris appearance light canvas 0.976531 0.003855 303.226 hue ~303 purple, colors ~50 keys, variants dark canvas 0.225975...
  sidebarArtwork true
- BUILT_IN_THEMES = [T3_CHAT_THEME, GROVE_THEME, OCEAN_THEME, EMBER_THEME, IRIS_THEME] (T3_CHAT_THEME from earlier part #1977)
- getThemeColorsForAppearance(theme, appearance): if theme.appearance == appearance return theme.colors else return theme.variants?[appearance] ?? null

**Rust:**
- iris_theme.rs holds IRIS_THEME constant + BUILT_IN_THEMES static array referencing other themes (depends on #1977 providing T3_CHAT_THEME, GROVE, OCEAN, EMBER via mod.rs imports)
- get_theme_colors_for_appearance(theme, appearance) -> Option<&ThemeColors> logic exact same
- Need lifetime handling for Option

**Blocked same #1977**

## X820 markdownLeadingWhitespace 381 lines

**Declarations:** MarkdownPoint line column offset?, MarkdownNode type value? position? start end children? data?, Container quote|item node indent?|indent indent number, Cursor offset column insideTab bool, Source text lineStarts readonly number[], LINE_ENDING /\r\n|\r|\n/g, MAY_KEEP_WHITESPACE /(?:^|[\r\n])[ \t]|>(?:\t|[ \t]{2})/, LIST_MARKER /[-*+]|\d{1,9}[.)]/y, INLINE_CONTAINERS Set ["emphasis","strong","delete","link","linkReference"], nextTabStop=(col)=>floor(col/4+1)*4, isBlank, columnAt, skipColumns, itemContent, containerEnd, itemIndent, typedWhitespace, whitespaceNode, startsBlank, withValue, trimmedAfterBreak, settle, restoreParagraph, startsWithAlertMarker, visit

**Behavior summary:**
- keepLeadingWhitespace(node, source, indent=0): early exit if !MAY_KEEP_WHITESPACE.test(source), builds lineStarts via LINE_ENDING matchAll, chain indent Container if indent>0, visit {text, lineStarts}, node as MarkdownNode
- columnAt: count columns with tab stops
- skipColumns: move width columns through spaces/tabs, splitting tab if must, returns true/false, handles insideTab
- itemContent: uses LIST_MARKER lastIndex = start offset, exec, marker length, cursor from marker end with columnAt, skip blanks to find content, if blankLine? return cursor+1 column else if column diff <=4 return offset else skip 1 column
- containerEnd(line, chain, depth): iterate chain up to depth, for quote: up to 3 columns indentation then > marker then one optional space, for item if start line same as line -> itemContent, for indent -> skipColumns indent else itemIndent
- itemIndent chain[index] kind item: lazy compute parent=containerEnd(line, chain, index) + content=itemContent => indent=content.column-parent.column caches in item.indent (null if no parent/content)
- typedWhitespace line paragraph chain: cursor=containerEnd, if line==start line end=start.offset else while blank increment end, slice typed = text slice cursor.offset end, if empty or not whitespace blank return "", if cursor insideTab return spaces for remaining tab + rest
- whitespaceNode value => text type data hName span hProps dataLeadingWhitespace "" hChildren empty text + text value
- startsBlank: if value string test /^[ \t\r\n]/ else first child recursive
- withValue drops position
- trimmedAfterBreak: if text + /^[ \t]/ => trim leading \t, inlineCode + /^[ \t\r\n]/ trim leading incl line endings, if inline container type in INLINE_CONTAINERS and head text => recurse head
- settle children at afterBreak: if afterBreak && children[at+1] trim it, skip empty text, content=children[index], if !content or break or startsBlank => splice at 1 (remove span)
- restoreParagraph source paragraph chain skipFirstLine bool: typed(at)=> typedWhitespace source at paragraph chain, inserted Set, indentation-> whitespaceNode+add set, line tracking via position, split(text): value, endings matchAll LINE_ENDING, if 0 endings or position line diff != endings length return [text], else iterate endings line++ whitespace=typed(line) if !whitespace continue, cut at ending index+length produce parts withValue prefix + indentation, if parts empty return original else remaining slice
- walk parent children building, line from child position start, if text split, else push child and if break line=end.line else if inline containers walk child, after loop settle from end inserted spans, first line handling skipFirstLine ? "" else typed(start.line) -> unshift indentation + settle
- startsWithAlertMarker: first child text && GITHUB_ALERT_MARKER.test(value)
- visit source node chain firstInQuote bool: if paragraph -> restoreParagraph with skipFirstLine = firstInQuote && startsWithAlertMarker, else recurse: inner chain = root|list => chain, blockquote => [...chain,{kind:quote}], listItem => [...chain,{kind:item,node}], undefined -> return, children forEach visit with firstInQuote = blockquote && index 0
- remarkEnableLeadingWhitespace this object WeakSet add, keepsLeadingWhitespace check, remarkKeepLeadingWhitespace Transformer returns (tree,file)=> if enabled keepLeadingWhitespace tree String(file)

**Deps:** GITHUB_ALERT_MARKER from markdownGithubAlerts.ts (#1961)

**Rust plan:** markdown_leading_whitespace.rs must port all listed funcs, use structs MarkdownPoint, Node, Container enum etc, exact regex patterns via regex crate, tab stop logic, position handling. Heavy but spec outlines.

**Tests:** No TS test, need branch tests per own branches.

**Verify:** cd rust; cargo fmt --check; clippy workspace -D warnings; cargo test -p ortres-shared

## Draft files in this PR
- only docs analysis, respecting Files allow check (no rust files touched since blocked)

## Next when #1977 merged: implement grove_theme.rs with exact oklch strings, iris_theme.rs with builtins array and get function
## Next when #1961 merged: implement markdown_leading_whitespace.rs
