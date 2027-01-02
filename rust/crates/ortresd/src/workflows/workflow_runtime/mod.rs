#![allow(dead_code)]

//! Port of `apps/server/src/workflows/WorkflowRuntime.ts`: workflows in the running server. Every
//! file in one folder defines some, and the folder can change while the server runs. A file that
//! loads replaces what it defined before; one that does not keeps its last good version running.
//! With no definitions there is no engine, unless runs from before are kept: then one with nothing
//! registered serves their history.
//!
//! Two things come from outside. [`WorkflowDefinitionsLoader`] is `loadDefinitions`: TypeScript imports a
//! file in the server's own Node process, which Rust cannot do. [`Engine`] is the layer of
//! `WorkflowEngine.ts`, in `workflow_engine`.

mod files;
mod gate;
mod problems;
mod runtime;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

#[allow(unused_imports)]
pub use files::{DiskFiles, WorkflowFiles};
#[allow(unused_imports)]
pub use gate::{
    Context, Gate, LabsSettings, LayerOptions, MakeRuntime, WorkflowLayer, definitions_override,
    gate, layer,
};
#[allow(unused_imports)]
pub use runtime::{Kept, Runtime, RuntimeOptions, make};

use super::workflows::WorkflowsService;

/// `ORTRES_WORKFLOWS`: a folder of definition files, or one file, in place of the folder in the T3
/// home.
pub const DEFINITIONS_OVERRIDE: &str = "ORTRES_WORKFLOWS";

const NAMING: &str = "Name the file with letters, digits, dashes, underscores and dots, ending in .ts: for example release.ts.";

/// What the runtime reads of a `WorkflowDefinition`.
pub trait Definition: Clone + Send + Sync + 'static {
    fn name(&self) -> &str;
    /// A file may give one such as 1.5.
    fn version(&self) -> f64;
}

/// `WorkflowDefinitionsLoadError`. `cause` is `text(cause)` and `stack` the error's own, which
/// names the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowDefinitionsLoadError {
    pub module: String,
    pub cause: String,
    pub stack: String,
}

impl std::fmt::Display for WorkflowDefinitionsLoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Could not load workflow definitions from {}.",
            self.module
        )
    }
}

impl std::error::Error for WorkflowDefinitionsLoadError {}

/// `loadDefinitions(module, load)`: the workflows a file defines. `load` tells one loading of a
/// file from the next, and the loader gives up on a file that does not finish loading.
pub trait WorkflowDefinitionsLoader<D>: Send + Sync {
    fn load_definitions(
        &self,
        module: PathBuf,
        load: u64,
    ) -> BoxFuture<'static, Result<Vec<D>, WorkflowDefinitionsLoadError>>;
}

/// The layer `engine` gives for a set of definitions, built in a scope of its own.
pub trait Engine<D>: Send + Sync {
    /// The error is `text` of what stopped it.
    fn build(
        &self,
        definitions: Vec<D>,
        before: Option<Vec<D>>,
    ) -> BoxFuture<'static, Result<Arc<dyn RunningEngine>, String>>;
}

/// A built engine and its scope.
pub trait RunningEngine: Send + Sync {
    fn service(&self) -> Arc<dyn WorkflowsService>;
    /// `Scope.close`: it ends the engine's fibers. Steps under way are not waited for.
    fn close(&self) -> BoxFuture<'static, ()>;
}

/// `WorkflowDefinitionProblem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinitionProblem {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

impl WorkflowDefinitionProblem {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            file: None,
            line: None,
        }
    }
}

/// `WorkflowDefinitionChangeResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinitionChangeResult {
    pub changed: bool,
    pub problems: Vec<WorkflowDefinitionProblem>,
}

/// `WorkflowDefinitionFile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinitionFile {
    pub name: String,
    pub source: String,
    pub workflows: Vec<String>,
    pub problems: Vec<WorkflowDefinitionProblem>,
}

/// `WorkflowDefinitionFiles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinitionFiles {
    pub directory: String,
    pub single: bool,
    pub files: Vec<WorkflowDefinitionFile>,
    pub problems: Vec<WorkflowDefinitionProblem>,
    pub revision: u64,
    pub problem: Option<String>,
}

/// The definition files of this server, for a person to read and change.
pub trait WorkflowDefinitions: Send + Sync {
    /// The files as they are on disk now, with what is wrong with them.
    fn read<'a>(&'a self) -> BoxFuture<'a, WorkflowDefinitionFiles>;
    /// Verify `source` as the file `name`, and when nothing is wrong write it and run it from now
    /// on. A file that was written can still fail to run, and then says why.
    fn save<'a>(
        &'a self,
        name: &'a str,
        source: &'a str,
    ) -> BoxFuture<'a, WorkflowDefinitionChangeResult>;
    /// Take a file away, unless runs still need what it defines.
    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, WorkflowDefinitionChangeResult>;
}
