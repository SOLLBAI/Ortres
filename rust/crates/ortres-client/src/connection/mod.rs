//! The native client's connection to one environment, ported from
//! `packages/client-runtime/src/connection`, `rpc` and `authorization`.
//!
//! [`Connection`] owns the socket and every retry; the decisions live in
//! [`crate::supervisor::reducer`]. It speaks to servers over `http` or `https` with a bearer
//! session, which it trades for a single-use WebSocket ticket on each attempt.
mod android_stream;
mod device_hub;
mod device_stream;
mod driver;
mod endpoint;
mod handle;
mod http;
mod monitor;
mod pairing;
mod preview_stream;
mod rpc;
mod session;
mod status;
mod tls;
mod token;
mod voice_stream;
mod wake;

pub use android_stream::{AndroidStream, AndroidVideo};
pub use device_hub::{DeviceEventLog, LogBatch, LogEntry};
pub use device_stream::{
    DeviceEvent, DeviceStream, DeviceStreamTarget, Frames, Orientation, ScreenConfig,
};
pub use endpoint::EndpointError;
pub use endpoint::route_kind;
pub use handle::{ChangeCallback, Connection, ConnectionOptions, StandbyRoute};
pub use http::{EnvironmentHttp, HttpError};
pub use pairing::{Paired, PairingError, PairingRequest, pair, pair_new};
pub use preview_stream::{
    Controller, HostNeed, PageDialog, PreviewControl, PreviewEvent, PreviewStream,
    PreviewStreamTarget, UploadError,
};
pub use rpc::{RpcClient, RpcError, RpcStream};
pub use session::Session;
pub use status::ConnectionStatus;
pub use tls::trust_certificates;
pub use token::AccessToken;
pub use voice_stream::{SpeechEvent, SpeechInput};

pub(crate) use handle::{Link, now_ms};

/// Aborts its task when dropped, so nothing outlives the handle that started it.
#[derive(Debug)]
pub(crate) struct AbortOnDrop(pub(crate) tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Locks past a poisoned mutex: every critical section here leaves the value whole.
pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
