//! Ports `orchestration-v2/PullRequestSyncReactor.test.ts`. Two of its cases have no counterpart:
//! one counts V8 objects, the other tests the slots of `VcsProcess`, which the services bring.

mod commands;
mod fixture;
mod reads;
mod shell_commands;
mod shutdown;
mod stacks;
