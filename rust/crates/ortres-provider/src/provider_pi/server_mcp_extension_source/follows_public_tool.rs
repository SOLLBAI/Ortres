#![allow(dead_code)]
//! Port of `followsPublicTool` (`packages/provider-pi/src/server/mcpExtensionSource.ts`, lines 452–621).
//!
//! That range is JavaScript inside the embedded Pi extension template, which Rust does not run.
//! Its text is carried verbatim in `super::pi_t3_mcp_extension_source()` (the part-1 template), so
//! there is no Rust logic to port here. The test checks that the emitted extension still declares it.

#[cfg(test)]
mod tests {
    use super::super::pi_t3_mcp_extension_source;

    #[test]
    fn the_extension_template_declares_follows_public_tool() {
        let source = pi_t3_mcp_extension_source();
        assert!(source.contains("const followsPublicTool = ("));
        assert!(source.contains(r#"registered.has("mcp__t3-code__" + name) &&"#));
        assert!(
            source.contains(r#"(isDeferred(name) || active.includes("mcp__t3-code__" + name));"#)
        );
    }
}
