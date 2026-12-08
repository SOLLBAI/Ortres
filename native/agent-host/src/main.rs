use std::path::PathBuf;

use m3_agent_host::config::Config;
use m3_agent_host::session::Shared;
use m3_agent_host::store::Store;

const USAGE: &str = "m3-agent-host [--config <file.json>] [--db <sessions.sqlite>] [--version]

Speaks ACP (agent side) on stdin/stdout. Configuration comes from the
environment (M3_AGENT_PROVIDER, M3_AGENT_BASE_URL, M3_AGENT_MODEL,
M3_AGENT_API_KEY, M3_AGENT_DB, M3_AGENT_SHELL_CONCURRENCY, ...), from
--config, and per session from _meta.m3.llm on session/new.";

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut config_file: Option<PathBuf> = None;
    let mut db: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => config_file = args.next().map(PathBuf::from),
            "--db" => db = args.next().map(PathBuf::from),
            "--version" | "-V" => {
                println!("m3-agent-host {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument '{other}'\n\n{USAGE}"),
        }
    }
    let mut cfg = Config::load(config_file.as_deref())?;
    if let Some(db) = db {
        cfg.db_path = db;
    }
    let store = if cfg.db_path.as_os_str() == ":memory:" {
        Store::open_in_memory()?
    } else {
        Store::open(&cfg.db_path)?
    };

    // Sessions are cheap tasks, not threads: a bounded worker pool is enough.
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(32)
        .thread_stack_size(1024 * 1024)
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let shared = Shared::new(cfg, store);
        m3_agent_host::agent::serve(shared, agent_client_protocol::Stdio::new())
            .await
            .map_err(|e| anyhow::anyhow!("ACP connection ended with an error: {e}"))
    })
}
