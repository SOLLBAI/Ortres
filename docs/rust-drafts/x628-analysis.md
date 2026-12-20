# X628 #2084 libraryAssets.ts light analysis (refs #2084)

## Status
BLOCKED by #1910 X635 mcpScope.ts (marketplaceInstallationAppliesToSession, readMarketplaceMcpInstallations, MarketplaceMcpSessionScope)

## Source 115 lines packages/provider-core/src/server/libraryAssets.ts
**Declarations:** LibraryMcpServer (name, transport stdio|http|sse, command? args env? url? headers?), LibraryMcpSelection (servers[], disabledTools Record<name, string[]>), LIBRARY_MCP_FILE_NAME="mcp.json", isRecord, stringRecord, libraryDirectoryOf, readLibraryMcpSelection(baseDir, scope?)

**Behavior:**
- libraryDirectoryOf(baseDir)=join(baseDir,"library")
- readFile join(library,"mcp.json") utf8, catch -> {servers:[], disabledTools:{}}
- JSON.parse try catch -> same empty
- if !isRecord(parsed) -> empty
- readMarketplaceMcpInstallations(libraryDir) -> Map<name, installation>
- servers=[], disabledTools={}, seen Set
- iterate groups [parsed.mcpServers, parsed.mcp, parsed.servers] each if isRecord:
  - for each [rawName, raw] trim name, skip if empty, seen, !isRecord
  - if raw.disabled===true skip
  - installation = map.get(name); if exists:
    - if !marketplaceInstallationAppliesToSession(install, scope) skip
    - if disabledTools length >0 -> disabledTools[name]=...
  - env = stringRecord(raw.env) => filter entries typeof value string, undefined if empty
  - headers = stringRecord(raw.headers)
  - url trim, command trim
  - if command!="" push stdio {name, transport:"stdio", command, args:Array.isArray? map String else [], env?}
  - else if url!="" push {transport sse if raw.type==="sse" or transport==="sse" else http, args:[], url, headers?}

**Tests:** libraryAssets.test.ts 4 cases:
- reads stdio and remote from every group (mcpServers, mcp, servers) with env/header, sse type
- missing/malformed returns empty
- Marketplace scope filter projectId
- disabledTools reports Marketplace off tools

**Rust plan** rust/crates/ortres-provider/src/provider_core/server_library_assets.rs:
- Need mcpScope port first
- struct LibraryMcpServer { name, transport enum, command Option, args Vec<String>, env Option<BTreeMap>, url Option, headers Option }
- const LIBRARY_MCP_FILE_NAME = "mcp.json"
- fn library_directory_of(base: Path) -> PathBuf = base.join("library")
- async fn read_library_mcp_selection(baseDir, scope) -> LibraryMcpSelection via tokio fs
- is_record check via serde_json Value::as_object, string_record filter string values
- Error handling: missing file / parse fail => empty (not error)
- Need marketplace installations parsing from marketplace-state.json (covered in #1910)

**Verify planned:**
cd rust; cargo fmt --check; cargo clippy -p ortres-provider -- -D warnings; cargo test -p ortres-provider

**Self-check:**
All declarations mapped, strings exact "mcp.json", "library", blocked reason #1910.
