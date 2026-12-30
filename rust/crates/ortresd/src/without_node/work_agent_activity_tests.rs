use std::collections::HashMap;
use std::sync::Mutex;

use futures::future::BoxFuture;
use futures::{FutureExt as _, stream};
use ortres_store::active_shell_index::ShellIndexEntry;
use pretty_assertions::assert_eq;
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::cloud::config::{
    PUBLISH_AGENT_ACTIVITY_SECRET, RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_URL_SECRET,
};
use crate::forge::source_control_github::server_git_hub_rest::{HttpRequest, HttpResponse};
use crate::relay::agent_awareness_relay::RelayProject;

const NOW: &str = "2026-09-04T12:00:00.000Z";
const LINKED: [(&str, &str); 3] = [
    (PUBLISH_AGENT_ACTIVITY_SECRET, "true"),
    (RELAY_URL_SECRET, "https://relay.example.test"),
    (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "made-up"),
];

/// One thread that runs.
struct Threads {
    title: Arc<Mutex<String>>,
    events: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
}

impl AgentAwarenessRelayThreads for Threads {
    fn get_agent_awareness_snapshot<'a>(
        &'a self,
        _thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, String>> {
        let thread = json!({
            "id": "thread/1",
            "projectId": "project",
            "title": *self.title.lock().unwrap(),
            "modelSelection": { "instanceId": "codex", "model": "test-model" },
            "lineage": {
                "rootThreadId": "thread/1",
                "parentThreadId": null,
                "relationshipToParent": null,
            },
            "creationSource": "web",
            "status": "running",
            "activityRunStatus": null,
            "pendingRuntimeRequest": null,
            "pendingBackgroundTasks": [],
            "latestRunCompletedAt": null,
            "updatedAt": NOW,
            "archivedAt": null,
            "settledOverride": null,
            "snoozedUntil": null,
            "snoozedAt": null,
        });
        let snapshot = json!({ "snapshotSequence": 1, "threads": [thread] });
        std::future::ready(Ok(snapshot)).boxed()
    }

    fn list_active_shell_index(&self) -> BoxFuture<'_, Result<Vec<ShellIndexEntry>, String>> {
        std::future::ready(Ok(Vec::new())).boxed()
    }

    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, String>> {
        let events = self.events.lock().unwrap().take().unwrap();
        stream::unfold(events, |mut events| async move {
            let event = events.recv().await?;
            Some((Ok(event), events))
        })
        .boxed()
    }
}

struct Projects;

impl AgentAwarenessRelayProjects for Projects {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelayProject>, String>> {
        let project = RelayProject {
            id: project_id.to_owned(),
            title: "Project".to_owned(),
        };
        std::future::ready(Ok(Some(project))).boxed()
    }

    fn snapshot(&self) -> BoxFuture<'_, Result<Vec<RelayProject>, String>> {
        let project = RelayProject {
            id: "project".to_owned(),
            title: "Project".to_owned(),
        };
        std::future::ready(Ok(vec![project])).boxed()
    }
}

struct World {
    secrets: Arc<ServerSecretStore>,
    title: Arc<Mutex<String>>,
    events: mpsc::UnboundedSender<Value>,
    catch_ups: mpsc::UnboundedSender<()>,
    asked: Arc<Mutex<Vec<HttpRequest>>>,
    publishing: Option<AbortOnDrop>,
}

impl World {
    fn new(secrets: &[(&str, &str)]) -> Self {
        let store = Arc::new(ServerSecretStore::in_memory());
        for (name, value) in secrets {
            store.set(name, value.as_bytes()).unwrap();
        }
        let asked = Arc::<Mutex<Vec<HttpRequest>>>::default();
        let requests = Arc::clone(&asked);
        let http: HttpClient = Arc::new(move |request| {
            requests.lock().unwrap().push(request);
            let body = json!({ "ok": true, "deliveries": [] }).to_string();
            let response = HttpResponse {
                status: 200,
                headers: HashMap::new(),
                body: stream::iter([Ok(body.into_bytes())]).boxed(),
            };
            std::future::ready(Ok(response)).boxed()
        });
        let title = Arc::new(Mutex::new("Thread".to_owned()));
        let (events, happened) = mpsc::unbounded_channel();
        let (catch_ups, mut wanted) = mpsc::unbounded_channel();
        let made = relay(Sources {
            secrets: Arc::clone(&store),
            environment_id: "env/1".to_owned(),
            threads: Arc::new(Threads {
                title: Arc::clone(&title),
                events: Mutex::new(Some(happened)),
            }),
            projects: Arc::new(Projects),
            http,
            started_at: 0,
        });
        let wanted = stream::poll_fn(move |context| wanted.poll_recv(context)).boxed();
        let publishing = tokio::spawn(publish(made.unwrap(), wanted));
        Self {
            secrets: store,
            title,
            events,
            catch_ups,
            asked,
            publishing: Some(AbortOnDrop(publishing)),
        }
    }

    fn set(&self, (name, value): (&str, &str)) {
        self.secrets.set(name, value.as_bytes()).unwrap();
    }

    /// Everything that makes the relay look at the thread, and time for its retries.
    async fn work(&self, title: &str) {
        title.clone_into(&mut self.title.lock().unwrap());
        let event = json!({ "type": "run.updated", "threadId": "thread/1", "payload": {} });
        self.events.send(event).unwrap();
        self.catch_ups.send(()).unwrap();
        tokio::time::sleep(Duration::from_secs(10 * 60)).await;
    }

    fn sent(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_leaves_the_server_while_the_setting_is_off() {
    let [on, url, credential] = LINKED;
    let off = (PUBLISH_AGENT_ACTIVITY_SECRET, "false");
    for secrets in [
        vec![],
        vec![on],
        vec![url, credential],
        vec![off, url, credential],
        vec![on, url],
        vec![on, credential],
    ] {
        let world = World::new(&secrets);
        world.work("Thread").await;
        world.work("Another title").await;
        assert_eq!(world.sent(), 0, "{secrets:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn follows_the_setting_while_the_server_runs() {
    let [on, url, credential] = LINKED;
    let world = World::new(&[url, credential]);
    world.work("Thread").await;
    assert_eq!(world.sent(), 0);

    world.set(on);
    world.work("Thread").await;
    assert_eq!(world.sent(), 1);

    world.set((PUBLISH_AGENT_ACTIVITY_SECRET, "false"));
    world.work("Another title").await;
    assert_eq!(world.sent(), 1);
}

#[tokio::test(start_paused = true)]
async fn publishes_a_running_thread_once_for_each_change() {
    let mut world = World::new(&LINKED);
    world.work("Thread").await;
    world.work("Thread").await;
    world.work("Another title").await;
    {
        let asked = world.asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        for (request, title) in asked.iter().zip(["Thread", "Another title"]) {
            assert_eq!(request.method, Method::POST);
            assert_eq!(
                request.url,
                "https://relay.example.test/v1/environments/env%2F1/threads/thread%2F1/agent-activity"
            );
            let headers = [
                ("authorization", "Bearer made-up"),
                ("content-type", "application/json"),
            ];
            let headers = headers.map(|(name, value)| (name.to_owned(), value.to_owned()));
            assert_eq!(request.headers, headers);
            let body: Value = serde_json::from_slice(request.body.as_ref().unwrap()).unwrap();
            assert_eq!(body["state"]["threadTitle"], title);
            assert_eq!(body["state"]["phase"], "running");
        }
    }

    // A server that stops takes the relay with it.
    drop(world.publishing.take());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(world.events.is_closed());
    assert_eq!(world.sent(), 2);
}
