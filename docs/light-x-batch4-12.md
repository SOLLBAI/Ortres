# Breakdown Analysis: X-Series Rust Port Issues - Batch 4

**Date:** 2026-12-19
**Analyst:** Kilo Code 12
**Issues analyzed:** #2080, #2081, #2082

## Summary

Analyzed three X-series Rust port issues from the provider-acp package. All three dependencies are satisfied and these issues are ready to start. The issues span medium to hard difficulty with various complexity levels.

---

## Issue #2080: X611 - elicitationForm.ts Port

**Target:** `packages/provider-acp/src/server/elicitationForm.ts` (269 lines)
**Rust destination:** `rust/crates/ortres-provider/src/provider_acp/server_elicitation_form.rs`
**Difficulty:** Medium
**Status:** Backlog - READY

### Dependency Check

**Depends on:** #1895 (X609: packages/provider-acp/src/server/clientPolicy.ts)
- **Status:** ✅ CLOSED (Done)
- **PR:** https://github.com/SOLLBAI/Ortres/pull/3376 (merged)
- **Date closed:** 2026-12-19T11:48:53Z

**Conclusion:** Dependency satisfied. Ready to start.

### Key Declarations to Port

**Types:**
- `Field` - form field type definition
- `Option` - option/choice type
- `ElicitationForm` - main form structure

**Factories/Constructors:**
- `text` - create text field
- `choiceOptions` - create choice field options
- `enumOptions` - create enum-based options
- `titledOption` - create titled option variant

**Parsing & Processing:**
- `parseField` - parse individual form field
- `optionValue` - extract option value
- `typedAnswer` - extract typed answer from form
- `parseElicitationForm` - parse complete elicitation form

### Notes

- Medium complexity (269 lines), focused on form parsing and validation
- Test file available: `packages/provider-acp/src/server/elicitationForm.test.ts`
- All test cases must be ported to Rust `#[cfg(test)]` tests
- No complex async/Effect patterns expected - primarily parsing logic

---

## Issue #2081: X613 - mcpOverAcpBridge.ts Port

**Target:** `packages/provider-acp/src/server/mcpOverAcpBridge.ts` (290 lines)
**Rust destination:** `rust/crates/ortres-provider/src/provider_acp/server_mcp_over_acp_bridge.rs`
**Difficulty:** Hard
**Status:** Backlog - READY

### Dependency Check

**Depends on:** #1964 (X826: packages/shared/src/mcpResponsePayloads.ts)
- **Status:** ✅ CLOSED (Done)
- **PR:** https://github.com/SOLLBAI/Ortres/pull/3363 (merged)
- **Date closed:** 2026-12-19T13:07:42Z

**Conclusion:** Dependency satisfied. Ready to start.

### Key Declarations to Port

**Constants:**
- `MAX_CONNECTIONS` - connection limit
- `MAX_MESSAGE_BYTES` - message size limit
- `DISCONNECT_TIMEOUT` - timeout for disconnection

**Types:**
- `JsonRpcEnvelope` - JSON-RPC envelope structure
- `Connection` - connection representation
- `AcpMcpOverAcpError` - error type for bridge operations
- `AcpMcpOverAcpBridgeOptions` - bridge configuration options
- `AcpMcpOverAcpBridge` - main bridge type/service

**Error Handling:**
- `isAcpMcpOverAcpError` - error type guard
- `bridgeError` - create bridge error
- `errorMessage` - extract error message

**Protocol/Parsing:**
- `asEnvelope` - convert to envelope
- `protocolVersionOf` - extract protocol version

**Factory:**
- `makeAcpMcpOverAcpBridge` - create bridge instance

### Notes

- Hard difficulty (290 lines), complex MCP-over-ACP bridging logic
- Test file available: `packages/provider-acp/src/server/mcpOverAcpBridge.test.ts`
- Likely involves async patterns, streams, and connection management
- JSON-RPC protocol handling with envelope structures
- May use Effect patterns for connection lifecycle management
- Highest complexity in this batch

---

## Issue #2082: X614 - nativeAcpMcpBridge.ts Port

**Target:** `packages/provider-acp/src/server/nativeAcpMcpBridge.ts` (78 lines)
**Rust destination:** `rust/crates/ortres-provider/src/provider_acp/server_native_acp_mcp_bridge.rs`
**Difficulty:** Easy (per issue label)
**Status:** Backlog - READY

### Dependency Check

**Depends on:** #1944 (X794: packages/shared/src/HostProcess.ts)
- **Status:** ✅ CLOSED (Done)
- **PR:** https://github.com/SOLLBAI/Ortres/pull/3164 (merged)
- **Date closed:** 2026-12-18T16:25:21Z

**Conclusion:** Dependency satisfied. Ready to start.

### Key Declarations to Port

**Constants:**
- `ACP_MCP_BRIDGE_PATH_ENV` - environment variable name for bridge path
- `NODE_ACP_MCP_BRIDGE` - Node ACP MCP bridge identifier

**Functions:**
- `acpMcpBridgeExecutableName` - get bridge executable name
- `currentResourcesPath` - get current resources path

**Types:**
- `AcpMcpBridgeCandidateInput` - input for bridge candidate resolution

**Resolution Logic:**
- `acpMcpBridgeCandidates` - generate bridge candidates
- `resolveNativeAcpMcpBridge` - resolve native bridge instance

### Notes

- Easy difficulty (78 lines), smallest file in this batch
- Test file available: `packages/provider-acp/src/server/nativeAcpMcpBridge.test.ts`
- Focused on path resolution and executable discovery
- Likely uses `HostProcess` types for executable/environment handling
- Straightforward resolution logic with candidates pattern

---

## Action Items

### Ready to Start (All Dependencies Met)

1. **#2082 (X614 nativeAcpMcpBridge.ts)** - Easiest, smallest (78 lines)
   - Create branch: `rust/x614-port`
   - Start with constants and simple functions
   - Then candidate resolution logic
   - Good warm-up, quick completion

2. **#2080 (X611 elicitationForm.ts)** - Medium complexity (269 lines)
   - Create branch: `rust/x611-port`
   - Start with types (`Field`, `Option`, `ElicitationForm`)
   - Then factories (`text`, `choiceOptions`, etc.)
   - Then parsing logic
   - Well-structured parsing code, test cases available

3. **#2081 (X613 mcpOverAcpBridge.ts)** - Hardest (290 lines)
   - Create branch: `rust/x613-port`
   - Start with constants and error types
   - Then envelope and connection structures
   - Main bridge logic with async patterns last
   - Most complex - requires careful async/stream handling

### Recommended Priority

1. **#2082** first - quick win, easy difficulty, build momentum
2. **#2080** second - medium difficulty, clear structure, good progression
3. **#2081** third - hardest, save most energy for this one

---

## Verification Checklist (Per Issue)

Before starting each port:

1. ✅ Confirm all dependencies are merged
2. ✅ Read TypeScript source fully
3. ✅ Read all imported files from the repo
4. ✅ Run TS test once to establish expected behavior (test files available for all three)
5. ✅ Create Rust file with snake_case names matching TS
6. ✅ Port all string constants and error messages byte-for-byte
7. ✅ Port all test cases with same inputs/expected values
8. ✅ Run verification commands:
   - `cd rust && cargo fmt --check`
   - `cd rust && cargo clippy --workspace -- -D warnings`
   - `cd rust && cargo test -p ortres-provider` (all three issues target ortres-provider)

---

## Common Patterns & Notes

### Shared Context

- All three issues are in `packages/provider-acp/src/server/` - ACP provider package
- All target `rust/crates/ortres-provider/` - same Rust crate
- All are part of Rust rewrite (#967), wave 2
- Test files exist for all three issues - good validation baseline
- Follow "Rules for AIs" in #967 strictly

### Dependency Chain

- #2080 (X611) → #1895 (X609 clientPolicy) ✅ merged
- #2081 (X613) → #1964 (X826 mcpResponsePayloads) ✅ merged
- #2082 (X614) → #1944 (X794 HostProcess) ✅ merged (used in batch 1-3 as well)

### Implementation Considerations

**For #2080 (elicitationForm.ts):**
- Pure parsing/validation logic, likely synchronous
- Types should map cleanly to Rust enums/structs
- No async complexity expected

**For #2081 (mcpOverAcpBridge.ts):**
- Likely requires async runtime (tokio)
- Connection lifecycle management
- JSON-RPC protocol with envelope structures
- Stream handling for bidirectional communication
- Most complex async patterns in this batch

**For #2082 (nativeAcpMcpBridge.ts):**
- Path resolution and executable discovery
- Environment variable handling
- Uses HostProcess types from #1944
- Simple resolution logic, synchronous

---

## Status Summary

| Issue | Lines | Difficulty | Dependencies | Ready | Priority |
|-------|-------|------------|--------------|-------|----------|
| #2082 | 78 | Easy | ✅ #1944 | ✅ | 1 (start first) |
| #2080 | 269 | Medium | ✅ #1895 | ✅ | 2 |
| #2081 | 290 | Hard | ✅ #1964 | ✅ | 3 (hardest, save energy) |

**All three issues are unblocked and ready for implementation.**

---

## Next Steps

1. Assign implementers to issues based on priority and developer capacity
2. Create branches and begin implementation (start with #2082 for quick win)
3. Follow self-check protocol before reporting completion
4. Consider doing all three together since they share the same package and crate
5. Test coverage is strong - all issues have test files for validation

**Recommended workflow:** Start with #2082 (easy, 78 lines) to build momentum, then #2080 (medium, 269 lines, well-structured), and finish with #2081 (hard, 290 lines, complex async patterns).