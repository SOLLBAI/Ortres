//! The connection supervisor for the native client, ported from
//! `packages/client-runtime/src/connection/supervisor.ts`.
//!
//! The TypeScript runs one Effect fiber per concern (the attempt, the probe, the route checks,
//! the wakeup and connectivity streams) and interrupts them on signals. The port splits that in
//! two, as #1192 proposes:
//!
//! - [`reducer`]: every decision, pure and synchronous. Time and randomness are passed in, so
//!   retry and route rules are tested without sleeping.
//! - a tokio shell that runs attempts, probes and timers and feeds their outcomes and the
//!   signal queue to the reducer. It needs the driver, route and RPC session layers, which are
//!   not ported yet, so it is not part of this module yet.
pub mod reducer;
