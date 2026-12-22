//! Connects to a running server and prints what it holds.
//!
//! `cargo run -p ortres-client --example connect -- http://127.0.0.1:3773 path/to/token`

use ortres_client::connection::{AccessToken, Connection, ConnectionOptions, ConnectionStatus};
use ortres_client::store::{ClientStore, ShellStatus};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const GIVE_UP_AFTER: Duration = Duration::from_secs(30);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let (Some(address), Some(token_file)) = (arguments.next(), arguments.next()) else {
        return Err("Usage: connect <http://host:port> <token file>".into());
    };
    let token = AccessToken::new(std::fs::read_to_string(token_file)?);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let changed = Arc::new(Notify::new());
    let on_change = {
        let changed = Arc::clone(&changed);
        Arc::new(move || changed.notify_one())
    };
    let connection = Connection::open(
        runtime.handle(),
        ConnectionOptions {
            address,
            token,
            environment_id: None,
            on_change: on_change.clone(),
        },
    )?;
    let store = ClientStore::new(runtime.handle(), &connection, on_change);
    let settled = runtime.block_on(async {
        tokio::time::timeout(GIVE_UP_AFTER, async {
            while store.shell().status != ShellStatus::Live
                && !matches!(
                    connection.status(),
                    ConnectionStatus::AuthenticationNeeded { .. }
                        | ConnectionStatus::Offline {
                            retry_at_ms: None,
                            ..
                        }
                )
            {
                changed.notified().await;
            }
        })
        .await
    });
    let shell = store.shell();
    let (projects, threads) = shell
        .snapshot
        .as_ref()
        .map_or((0, 0), |held| (held.projects.len(), held.threads.len()));
    println!("connection: {:?}", connection.status());
    println!("shell: {:?}", shell.status);
    println!("projects: {projects}");
    println!("threads: {threads}");
    if settled.is_err() || shell.status != ShellStatus::Live {
        return Err("The project and thread lists did not load.".into());
    }
    Ok(())
}
