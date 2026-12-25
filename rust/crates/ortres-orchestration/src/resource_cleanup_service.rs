#![allow(dead_code, clippy::result_large_err)]

//! Port of `apps/server/src/orchestration-v2/ResourceCleanupService.ts`. Node hands attachment
//! cleanup to ortresd and deletes the files itself when ortresd defers; this is ortresd, so the
//! files are always deleted here.

use std::io;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::attachment_claims::{
    parse_attachment_file_extension, resolve_attachment_path_by_id_local,
    resolve_attachment_relative_path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResourceCleanupOperation {
    Terminal,
    Preview,
    Device,
    Attachment,
    ScheduledTasks,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "_tag",
    rename = "ResourceCleanupError",
    rename_all = "camelCase"
)]
pub struct ResourceCleanupError {
    pub operation: ResourceCleanupOperation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
    pub cause: Value,
}

impl std::fmt::Display for ResourceCleanupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ResourceCleanupError")
    }
}

impl std::error::Error for ResourceCleanupError {}

/// `TerminalManager.close`'s input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalCloseInput {
    pub thread_id: String,
    pub delete_history: bool,
}

/// `DeviceService.close`'s input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCloseInput {
    pub thread_id: String,
    pub host_id: String,
    pub device_id: String,
}

/// The fields of a `DeviceSession` the cleanup reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSession {
    pub host_id: String,
    pub device_id: String,
}

/// The services that own what a thread leaves behind. An error is its encoded form.
pub trait ResourceOwners: Send + Sync {
    /// `ScheduledTaskService.deleteForThread`.
    fn delete_scheduled_tasks_for_thread(
        &self,
        thread_id: String,
    ) -> BoxFuture<'_, Result<(), Value>>;
    /// `TerminalManager.close`.
    fn close_terminals(&self, input: TerminalCloseInput) -> BoxFuture<'_, Result<(), Value>>;
    /// `PreviewManager.close`.
    fn close_previews(&self, thread_id: String) -> BoxFuture<'_, Result<(), Value>>;
    /// `DeviceService.sessionsForThread`.
    fn device_sessions_for_thread(&self, thread_id: String) -> BoxFuture<'_, Vec<DeviceSession>>;
    /// `DeviceService.close`.
    fn close_device(&self, input: DeviceCloseInput) -> BoxFuture<'_, Result<(), Value>>;
}

#[derive(Clone)]
struct Resources {
    owners: Arc<dyn ResourceOwners>,
    attachments_dir: String,
}

/// `ResourceCleanupService`. The default cleans up nothing.
#[derive(Clone, Default)]
pub struct ResourceCleanupService {
    resources: Option<Resources>,
}

/// `layer`.
pub fn layer(owners: Arc<dyn ResourceOwners>, attachments_dir: String) -> ResourceCleanupService {
    ResourceCleanupService {
        resources: Some(Resources {
            owners,
            attachments_dir,
        }),
    }
}

fn thread_error(
    operation: ResourceCleanupOperation,
    thread_id: &str,
) -> impl FnOnce(Value) -> ResourceCleanupError {
    let thread_id = Some(thread_id.to_owned());
    move |cause| ResourceCleanupError {
        operation,
        thread_id,
        attachment_id: None,
        cause,
    }
}

/// `fileSystem.remove(path, { force: true })`.
async fn remove(path: &str) -> io::Result<()> {
    let path = path.to_owned();
    let removed = tokio::task::spawn_blocking(move || std::fs::remove_file(path)).await;
    match removed.map_err(io::Error::other)? {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

async fn remove_attachment(attachments_dir: &str, attachment_id: &str) -> io::Result<()> {
    let extension = parse_attachment_file_extension(attachment_id);
    let path =
        resolve_attachment_path_by_id_local(attachments_dir, attachment_id, "").or_else(|| {
            let file = format!("{attachment_id}.{}", extension?);
            resolve_attachment_relative_path(attachments_dir, &file)
        });
    let Some(path) = path else {
        return Ok(());
    };
    remove(&path).await?;
    remove(&format!("{path}.txt")).await
}

async fn cleanup_attachment(
    attachments_dir: &str,
    attachment_id: &str,
) -> Result<(), ResourceCleanupError> {
    let removed = remove_attachment(attachments_dir, attachment_id).await;
    removed.map_err(|error| ResourceCleanupError {
        operation: ResourceCleanupOperation::Attachment,
        thread_id: None,
        attachment_id: Some(attachment_id.to_owned()),
        cause: json!({ "message": error.to_string() }),
    })
}

impl ResourceCleanupService {
    pub async fn cleanup_scheduled_tasks(
        &self,
        thread_id: &str,
    ) -> Result<(), ResourceCleanupError> {
        let Some(Resources { owners, .. }) = &self.resources else {
            return Ok(());
        };
        (owners.delete_scheduled_tasks_for_thread(thread_id.to_owned()))
            .await
            .map_err(thread_error(
                ResourceCleanupOperation::ScheduledTasks,
                thread_id,
            ))
    }

    pub async fn cleanup_terminals(&self, thread_id: &str) -> Result<(), ResourceCleanupError> {
        let Some(Resources { owners, .. }) = &self.resources else {
            return Ok(());
        };
        let input = TerminalCloseInput {
            thread_id: thread_id.to_owned(),
            delete_history: true,
        };
        (owners.close_terminals(input).await)
            .map_err(thread_error(ResourceCleanupOperation::Terminal, thread_id))
    }

    pub async fn cleanup_previews(&self, thread_id: &str) -> Result<(), ResourceCleanupError> {
        let Some(Resources { owners, .. }) = &self.resources else {
            return Ok(());
        };
        (owners.close_previews(thread_id.to_owned()).await)
            .map_err(thread_error(ResourceCleanupOperation::Preview, thread_id))
    }

    /// Releases the thread's device claims, as `device_close` does; the devices stay booted.
    pub async fn cleanup_devices(&self, thread_id: &str) -> Result<(), ResourceCleanupError> {
        let Some(Resources { owners, .. }) = &self.resources else {
            return Ok(());
        };
        let mut failure = None;
        // One close per session, so a reconnecting host does not keep the other hosts' claims.
        for session in owners
            .device_sessions_for_thread(thread_id.to_owned())
            .await
        {
            let closed = owners.close_device(DeviceCloseInput {
                thread_id: thread_id.to_owned(),
                host_id: session.host_id,
                device_id: session.device_id,
            });
            if let Err(cause) = closed.await {
                failure = failure.or(Some(cause));
            }
        }
        failure.map_or(Ok(()), |cause| {
            Err(thread_error(ResourceCleanupOperation::Device, thread_id)(
                cause,
            ))
        })
    }

    pub async fn cleanup_attachments(
        &self,
        attachment_ids: &[String],
    ) -> Result<(), ResourceCleanupError> {
        let Some(Resources {
            attachments_dir, ..
        }) = &self.resources
        else {
            return Ok(());
        };
        let cleanups: Vec<_> = (attachment_ids.iter())
            .map(|attachment_id| cleanup_attachment(attachments_dir, attachment_id))
            .collect();
        stream::iter(cleanups)
            .buffer_unordered(4)
            .try_collect()
            .await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;

    const THREAD: &str = "thread:cleanup";

    struct TempFolder(std::path::PathBuf);

    impl TempFolder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ortres-resource-cleanup-{name}-{}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct Owners {
        calls: Mutex<Vec<String>>,
        failing: bool,
    }

    impl Owners {
        fn call(&self, call: String) -> BoxFuture<'_, Result<(), Value>> {
            let result = if self.failing {
                Err(json!({ "message": call.clone() }))
            } else {
                Ok(())
            };
            self.calls.lock().unwrap().push(call);
            Box::pin(async move { result })
        }
    }

    impl ResourceOwners for Owners {
        fn delete_scheduled_tasks_for_thread(
            &self,
            thread_id: String,
        ) -> BoxFuture<'_, Result<(), Value>> {
            self.call(format!("tasks {thread_id}"))
        }

        fn close_terminals(&self, input: TerminalCloseInput) -> BoxFuture<'_, Result<(), Value>> {
            self.call(format!(
                "terminals {} {}",
                input.thread_id, input.delete_history
            ))
        }

        fn close_previews(&self, thread_id: String) -> BoxFuture<'_, Result<(), Value>> {
            self.call(format!("previews {thread_id}"))
        }

        fn device_sessions_for_thread(
            &self,
            _thread_id: String,
        ) -> BoxFuture<'_, Vec<DeviceSession>> {
            let session = |id: &str| DeviceSession {
                host_id: format!("host-{id}"),
                device_id: format!("device-{id}"),
            };
            Box::pin(async move { vec![session("1"), session("2")] })
        }

        fn close_device(&self, input: DeviceCloseInput) -> BoxFuture<'_, Result<(), Value>> {
            self.call(format!(
                "device {} {} {}",
                input.thread_id, input.host_id, input.device_id
            ))
        }
    }

    const CALLS: [&str; 5] = [
        "tasks thread:cleanup",
        "terminals thread:cleanup true",
        "previews thread:cleanup",
        "device thread:cleanup host-1 device-1",
        "device thread:cleanup host-2 device-2",
    ];

    async fn clean_all(service: &ResourceCleanupService) -> Vec<Result<(), ResourceCleanupError>> {
        vec![
            service.cleanup_scheduled_tasks(THREAD).await,
            service.cleanup_terminals(THREAD).await,
            service.cleanup_previews(THREAD).await,
            service.cleanup_devices(THREAD).await,
        ]
    }

    #[tokio::test]
    async fn closes_what_the_thread_owns() {
        let owners = Arc::new(Owners::default());
        let service = layer(owners.clone(), String::new());
        assert_eq!(clean_all(&service).await, vec![Ok(()); 4]);
        assert_eq!(*owners.calls.lock().unwrap(), CALLS);
    }

    #[tokio::test]
    async fn names_the_operation_that_failed_and_still_closes_every_device() {
        let owners = Arc::new(Owners {
            failing: true,
            ..Default::default()
        });
        let service = layer(owners.clone(), String::new());
        let errors: Vec<_> = (clean_all(&service).await.into_iter())
            .map(|result| serde_json::to_value(result.unwrap_err()).unwrap())
            .collect();
        let expected: Vec<_> = ["scheduled-tasks", "terminal", "preview", "device"]
            .iter()
            .zip(CALLS)
            .map(|(operation, call)| {
                json!({
                    "_tag": "ResourceCleanupError",
                    "operation": operation,
                    "threadId": THREAD,
                    "cause": { "message": call },
                })
            })
            .collect();
        assert_eq!(errors, expected);
        assert_eq!(*owners.calls.lock().unwrap(), CALLS);
    }

    #[tokio::test]
    async fn the_default_service_cleans_up_nothing() {
        let service = ResourceCleanupService::default();
        assert_eq!(clean_all(&service).await, vec![Ok(()); 4]);
        let ids = ["thread-1-00000000-0000-4000-8000-0000000000dd".to_owned()];
        assert_eq!(service.cleanup_attachments(&ids).await, Ok(()));
    }

    #[tokio::test]
    async fn deletes_attachments_with_their_extracted_text() {
        let directory = TempFolder::new("deletes");
        let path = |name: &str| directory.0.join(name);
        let image = "thread-1-00000000-0000-4000-8000-0000000000aa";
        let document = "thread-1-00000000-0000-4000-8000-0000000000dd-pdf";
        let text_only = "thread-1-00000000-0000-4000-8000-0000000000ed-pdf";
        let gone = "thread-1-00000000-0000-4000-8000-0000000000ff";
        let deleted = [
            format!("{image}.png"),
            format!("{document}.pdf"),
            format!("{document}.pdf.txt"),
            format!("{text_only}.pdf.txt"),
        ];
        for name in deleted.iter().map(String::as_str).chain(["keep.pdf"]) {
            fs::write(path(name), "test").unwrap();
        }
        let service = layer(
            Arc::new(Owners::default()),
            directory.0.to_str().unwrap().to_owned(),
        );
        let ids = [image, document, text_only, gone, "../outside"].map(str::to_owned);
        assert_eq!(service.cleanup_attachments(&ids).await, Ok(()));
        for name in &deleted {
            assert!(!path(name).exists(), "{name}");
        }
        assert!(path("keep.pdf").exists());
        assert_eq!(service.cleanup_attachments(&ids).await, Ok(()));
    }

    #[tokio::test]
    async fn an_id_without_a_uuid_names_only_an_image_or_binary_file() {
        let directory = TempFolder::new("no-uuid");
        let path = |name: &str| directory.0.join(name);
        for name in ["thread-abc.png", "thread-abc.png.txt", "thread-abc.abc"] {
            fs::write(path(name), "test").unwrap();
        }
        let service = layer(
            Arc::new(Owners::default()),
            directory.0.to_str().unwrap().to_owned(),
        );
        let ids = ["thread-abc".to_owned()];
        assert_eq!(service.cleanup_attachments(&ids).await, Ok(()));
        assert!(!path("thread-abc.png").exists());
        assert!(!path("thread-abc.png.txt").exists());
        assert!(path("thread-abc.abc").exists());
    }

    #[tokio::test]
    async fn names_the_attachment_it_could_not_delete() {
        let directory = TempFolder::new("fails");
        let id = "thread-1-00000000-0000-4000-8000-0000000000dd-pdf";
        fs::create_dir(directory.0.join(format!("{id}.pdf"))).unwrap();
        let service = layer(
            Arc::new(Owners::default()),
            directory.0.to_str().unwrap().to_owned(),
        );
        let error = (service.cleanup_attachments(&[id.to_owned()]).await).unwrap_err();
        assert_eq!(error.operation, ResourceCleanupOperation::Attachment);
        assert_eq!(error.attachment_id.as_deref(), Some(id));
        assert_eq!(error.thread_id, None);
        assert!(error.cause["message"].is_string());
    }
}
