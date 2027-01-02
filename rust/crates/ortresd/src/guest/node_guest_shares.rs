//! `guestShare.create` while Node runs orchestration: Node says which hostname Connect serves and
//! writes the command; the share is read and its invite signed here, with the key Node verifies
//! it with.

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use ortres_protocol::Failure;
use ortres_store::thread_records::ProjectionRecordFilter;
use ortres_store::thread_records::records::get_thread_records;
use serde_json::{Value, json};

use crate::auth_server_secret_store::ServerSecretStore;
use crate::db::Store;
use crate::guest_share_service::{
    GuestShareCreateError, GuestShareCreateResult, ShareHost, create_share, guest_share_signer,
    sign_invite,
};
use crate::methods::{Deferred, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::node_dispatch::dispatch;
use crate::project::project_service::blocking;
use crate::source_control::server_source_control_host::ReadSettings;

pub struct Sources {
    pub node: Arc<NodeCalls>,
    pub db: Arc<Store>,
    pub read_settings: ReadSettings,
    pub secrets_dir: PathBuf,
}

struct NodeShares {
    sources: Sources,
    secrets: Arc<ServerSecretStore>,
    sharing: bool,
    hostname: Option<String>,
}

impl ShareHost for NodeShares {
    fn sharing(&self) -> BoxFuture<'_, bool> {
        futures::future::ready(self.sharing).boxed()
    }

    fn hostname(&self) -> BoxFuture<'_, Option<String>> {
        futures::future::ready(self.hostname.clone()).boxed()
    }

    fn now_millis(&self) -> i64 {
        crate::owned_tables::now_millis()
    }

    fn open_share<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let input = json!({
                "commandId": command["commandId"],
                "threadId": command["threadId"],
                "shareId": command["shareId"],
                "host": command["host"],
                "expiresAt": command["expiresAt"],
            });
            let opened = dispatch(&self.sources.node, "guestShareOpen", input).await;
            opened.is_ok()
        })
    }

    fn thread_record<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>> {
        Box::pin(async move {
            let (db, id) = (Arc::clone(&self.sources.db), thread_id.to_owned());
            let read = blocking(move || {
                db.read(|connection| {
                    let filter = ProjectionRecordFilter::default();
                    get_thread_records(connection, &id, &[], &filter).ok()
                })
            });
            read.await.map(|records| records.thread)
        })
    }

    fn invite(&self, share_id: &str) -> Option<String> {
        let secrets = Arc::clone(&self.secrets);
        let signer =
            guest_share_signer(move |name, bytes| secrets.get_or_create_random(name, bytes));
        sign_invite(&signer, share_id).ok()
    }
}

impl crate::guest_share_rpc::GuestShares for NodeShares {
    fn create<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<GuestShareCreateResult, GuestShareCreateError>> {
        create_share(self, thread_id).boxed()
    }
}

/// Everything that can send the request to Node is asked before the command is written.
pub async fn create(sources: Sources, thread_id: String) -> Result<Value, Failure> {
    let settings = (sources.read_settings)();
    let settings = settings.ok_or_else(|| hand_back_because(Deferred::Unsupported))?;
    let secrets = ServerSecretStore::open(&sources.secrets_dir);
    let secrets = secrets.map_err(|_| hand_back_because(Deferred::Unsupported))?;
    let hostname = dispatch(&sources.node, "connectHostname", json!({})).await;
    let hostname = hostname.map_err(|_| hand_back_because(Deferred::NodeCall))?;
    let shares = NodeShares {
        sharing: settings["guestSharingEnabled"] == true,
        hostname: hostname.as_str().map(str::to_owned),
        secrets: Arc::new(secrets),
        sources,
    };
    crate::guest_share_rpc::create(&shares, thread_id).await
}

#[cfg(test)]
#[path = "node_guest_shares_tests.rs"]
mod tests;
