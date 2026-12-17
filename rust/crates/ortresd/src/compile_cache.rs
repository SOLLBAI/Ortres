#![allow(dead_code)]

//! Compile cache flush helper ported from `apps/server/src/compileCache.ts`.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileCacheFlushError {
    pub cause: String,
}

impl fmt::Display for CompileCacheFlushError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Could not flush the module compile cache.")
    }
}

impl std::error::Error for CompileCacheFlushError {}

/// The Node server flushes V8's module compile cache after startup. The Rust
/// binary has no module compile cache, and errors are ignored as in `Effect.ignore`.
pub fn flush_compile_cache() {}
