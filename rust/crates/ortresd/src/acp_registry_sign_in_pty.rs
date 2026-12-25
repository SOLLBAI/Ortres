//! The terminal host's pseudo terminals as `@ortres/shared/PtyAdapter`, which sign-in takes.

use std::sync::Arc;
use std::time::Duration;

use ortres_provider::provider_acp::server_adapter::acp_session_scope::lock;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthScope;
use ortres_shared::pty_adapter::{
    PtyAdapter, PtyExitEvent, PtyProcess, PtySpawnError, PtySpawnInput,
};
use tokio::sync::watch;

use crate::terminal_pty::{self, PtyEvent, PtySignal};

/// How long a process may take to end after each signal.
const END_WITHIN: Duration = Duration::from_secs(1);

pub(super) struct SignInPty {
    adapter: Arc<dyn terminal_pty::PtyAdapter>,
    /// The processes started here, each ended and waited for.
    terminals: ProviderAuthScope,
}

impl SignInPty {
    /// `scope` closes in reverse order: made before the sign-in is, this ends the terminals once
    /// the sign-in has stopped and can start no other.
    pub(super) fn native(scope: &ProviderAuthScope) -> Self {
        let terminals = ProviderAuthScope::make();
        let closing = terminals.clone();
        scope.add_finalizer(async move { closing.close().await });
        Self {
            adapter: Arc::new(crate::terminal_native_pty::NativePty),
            terminals,
        }
    }
}

type DataListener = Box<dyn Fn(Vec<u8>) + Send + Sync>;
type ExitListener = Box<dyn Fn(PtyExitEvent) + Send + Sync>;

/// What the process said before anyone listened is kept: the terminal hands its output over once.
#[derive(Default)]
struct Listeners {
    data: Option<DataListener>,
    exit: Option<ExitListener>,
    early: Vec<u8>,
    exited: Option<PtyExitEvent>,
}

type Shared = Arc<std::sync::Mutex<Listeners>>;

struct SignInProcess {
    process: Arc<dyn terminal_pty::PtyProcess>,
    listeners: Shared,
}

impl PtyAdapter for SignInPty {
    fn spawn(&self, input: &PtySpawnInput) -> Result<Box<dyn PtyProcess>, PtySpawnError> {
        let spawn = terminal_pty::PtySpawn {
            shell: input.shell.clone(),
            args: input.args.clone().unwrap_or_default(),
            cwd: input.cwd.clone(),
            cols: input.cols,
            rows: input.rows,
            env: input
                .env
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
        };
        let process = self.adapter.spawn(&spawn).map_err(|cause| PtySpawnError {
            tag: "PtySpawnError".to_owned(),
            adapter: self.adapter.name().to_owned(),
            shell: Some(input.shell.clone()),
            attempted_shells: None,
            cause: Some(serde_json::Value::String(cause)),
        })?;
        let listeners = Shared::default();
        let heard = Arc::clone(&listeners);
        let (ended, mut has_ended) = watch::channel(false);
        process.listen(Box::new(move |event| {
            let mut listeners = lock(&heard);
            match event {
                PtyEvent::Data(data) => match &listeners.data {
                    Some(listener) => listener(data.into_bytes()),
                    None => listeners.early.extend_from_slice(data.as_bytes()),
                },
                PtyEvent::Exit { exit_code, signal } => {
                    // A process that could not be waited for did not succeed.
                    let exit = PtyExitEvent {
                        exit_code: exit_code.unwrap_or(-1),
                        signal,
                    };
                    if let Some(listener) = &listeners.exit {
                        listener(exit.clone());
                    }
                    listeners.exited = Some(exit);
                    ended.send_replace(true);
                }
            }
        }));
        let ending = Arc::clone(&process);
        self.terminals.add_finalizer(async move {
            for signal in [PtySignal::Hangup, PtySignal::Kill] {
                if *has_ended.borrow() {
                    return;
                }
                // It fails only once the process is gone.
                let _ = ending.kill(signal);
                let end = has_ended.wait_for(|ended| *ended);
                if tokio::time::timeout(END_WITHIN, end).await.is_ok() {
                    return;
                }
            }
        });
        Ok(Box::new(SignInProcess { process, listeners }))
    }
}

impl PtyProcess for SignInProcess {
    fn pid(&self) -> i64 {
        i64::from(self.process.pid())
    }

    // Writing, resizing and killing fail only once the process is gone, which its exit tells.
    fn write(&self, data: &[u8]) {
        let _ = self.process.write(data);
    }

    fn resize(&self, cols: u16, rows: u16) {
        let _ = self.process.resize(cols, rows);
    }

    fn kill(&self, signal: Option<&str>) {
        let signal = match signal {
            Some("SIGKILL") => PtySignal::Kill,
            Some("SIGTERM") => PtySignal::Terminate,
            _ => PtySignal::Hangup,
        };
        let _ = self.process.kill(signal);
    }

    fn on_data(&self, callback: DataListener) -> Box<dyn Fn() + Send + Sync> {
        let mut listeners = lock(&self.listeners);
        if !listeners.early.is_empty() {
            callback(std::mem::take(&mut listeners.early));
        }
        listeners.data = Some(callback);
        let listeners = Arc::clone(&self.listeners);
        Box::new(move || lock(&listeners).data = None)
    }

    fn on_exit(&self, callback: ExitListener) -> Box<dyn Fn() + Send + Sync> {
        let mut listeners = lock(&self.listeners);
        if let Some(exit) = &listeners.exited {
            callback(exit.clone());
        }
        listeners.exit = Some(callback);
        let listeners = Arc::clone(&self.listeners);
        Box::new(move || lock(&listeners).exit = None)
    }
}
