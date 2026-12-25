//! effect's RPC protocol over WebSocket text frames, as Ortres's Node server
//! and clients speak it: messages, framing, and the server and client sides.

pub mod client;
pub mod frame;
pub mod message;
pub mod server;

pub use client::{CallError, Client, ClientOptions, Subscription};
pub use message::{CauseReason, Exit, FromClient, FromServer, Request, RequestId};
pub use server::{
    ChunkStream, Failure, RequestContext, Router, ServerOptions, Session, StreamWindow,
    encode_frames, serve_connection,
};
