//! Pull request requests answered by another environment this device trusts, from
//! `state/pullRequestRouting.ts`. Credentials stay on their environments: only a verified host
//! and account cross over.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use ortres_client::connection::{ConnectionStatus, RpcError, route_kind};
use ortres_client::supervisor::reducer::ConnectionRouteKind;
use serde_json::{Value, json};

use super::{Data, DataError, Environment, map_rpc_error};
use std::sync::Arc;

/// What this device lets an environment do for the pull requests of another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutingPermission {
    Read,
    ReadWrite,
}

const READS: [&str; 12] = [
    "pullRequests.summary",
    "pullRequests.stack",
    "pullRequests.detail",
    "pullRequests.preview",
    "pullRequests.checks",
    "pullRequests.activity",
    "pullRequests.threadComments",
    "pullRequests.diffFileContents",
    "pullRequests.filesViewed",
    "pullRequests.changeBreakdown",
    "pullRequests.reviewerCandidates",
    "pullRequests.labelCandidates",
];
// Review guides are not routed: each server keeps its own.
const WRITES: [&str; 11] = [
    "pullRequests.setFilesViewed",
    "pullRequests.runAction",
    "pullRequests.update",
    "pullRequests.comment",
    "pullRequests.updateComment",
    "pullRequests.submitReview",
    "pullRequests.replyToThread",
    "pullRequests.setReaction",
    "pullRequests.setThreadResolution",
    "pullRequests.requestReviewers",
    "pullRequests.setLabels",
];
const PROBE: Duration = Duration::from_secs(2);
const READ: Duration = Duration::from_secs(30);
const REPORT: Duration = Duration::from_secs(5);
const INVALIDATE: Duration = Duration::from_secs(1);
const REMEMBERED: usize = 256;

/// A pull request another environment answered for, so that it is told when it changes.
pub(super) struct RoutedRead {
    origin: String,
    reference: Value,
    targets: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Routing {
    /// By the name this app has for the connection.
    pub(super) permissions: HashMap<String, RoutingPermission>,
    used: Vec<RoutedRead>,
}

fn is_reference(value: &Value) -> bool {
    value["projectId"].is_string() && value["repository"].is_string() && value["number"].is_u64()
}

fn same_reference(reference: &Value, filter: &Value) -> bool {
    let lower = |value: &Value| value.as_str().map(str::to_lowercase);
    reference["projectId"] == filter["projectId"]
        && lower(&reference["repository"]) == lower(&filter["repository"])
        && reference["number"] == filter["number"]
        && (filter["host"].is_null() || lower(&reference["host"]) == lower(&filter["host"]))
}

fn is_local(environment: &Environment) -> bool {
    environment
        .address()
        .is_some_and(|it| route_kind(&it) == Some(ConnectionRouteKind::Loopback))
}

impl Data {
    /// Which environments this device trusts to answer for each other.
    pub fn set_routing(&self, permissions: HashMap<String, RoutingPermission>) {
        super::lock(&self.state).routing.permissions = permissions;
    }

    fn routing_allowed(&self, origin: &str, target: &str, is_write: bool) -> bool {
        let state = super::lock(&self.state);
        let of = |id: &str| state.routing.permissions.get(id).copied();
        match (of(origin), of(target)) {
            (Some(a), Some(b)) => !is_write || (a == RoutingPermission::ReadWrite && b == a),
            _ => false,
        }
    }

    /// The other connected environments that may answer.
    fn alternatives(&self, origin: &str, is_write: bool) -> Vec<Arc<Environment>> {
        let mut found = self.environments();
        found.retain(|it| {
            it.id() != origin
                && it.status() == ConnectionStatus::Connected
                && self.routing_allowed(origin, it.id(), is_write)
        });
        found
    }

    /// Older servers cannot read checks.
    fn can_answer(environment: &Environment, method: &str) -> bool {
        method != "pullRequests.checks"
            || environment.server_config().is_some_and(|config| {
                config["environment"]["capabilities"]["pullRequestChecks"] == true
            })
    }

    async fn ask(
        environment: &Environment,
        method: &str,
        payload: Value,
        within: Option<Duration>,
    ) -> Result<Value, DataError> {
        let answer = environment.transport.call(method.to_owned(), payload);
        let answer = match within {
            Some(limit) => tokio::time::timeout(limit, answer)
                .await
                .map_err(|_| DataError::NotConnected)?,
            None => answer.await,
        };
        answer.map_err(|error| map_rpc_error(method, error))
    }

    /// [`Data::call`] for a pull request method, after its scope check.
    pub(super) async fn pull_request_call(
        &self,
        origin: Arc<Environment>,
        method: &str,
        payload: Value,
    ) -> Result<Value, DataError> {
        let is_read = READS.contains(&method);
        let is_write = WRITES.contains(&method);
        if method == "pullRequests.invalidate" {
            let result = Self::ask(&origin, method, payload.clone(), None).await;
            if result.is_ok() {
                self.invalidate_readers(origin.id(), &payload["reference"], false)
                    .await;
            }
            return result;
        }
        let is_trusting = !super::lock(&self.state).routing.permissions.is_empty();
        if !is_trusting || !(is_read || is_write) || !is_reference(&payload) {
            return Self::ask(&origin, method, payload, None).await;
        }
        if is_write {
            let result = self
                .routed(&origin, method, payload.clone(), true, None)
                .await;
            let viewed = method == "pullRequests.setFilesViewed";
            // A failed viewed-files batch may have applied some paths.
            if result.is_ok() || viewed {
                self.invalidate_readers(origin.id(), &payload, viewed).await;
            }
            return result;
        }
        if self.alternatives(origin.id(), false).is_empty() {
            return Self::ask(&origin, method, payload, None).await;
        }
        let mut strict = payload.clone();
        strict["allowStale"] = false.into();
        // A server on this computer answers first; the others only when it cannot.
        let source = if is_local(&origin) {
            match Self::ask(&origin, method, strict.clone(), Some(READ)).await {
                Ok(result) => return Ok(result),
                Err(error) => Some(Err(error)),
            }
        } else {
            None
        };
        let result = self.routed(&origin, method, strict, false, source).await;
        let takes_stale = payload["allowStale"] != false
            && matches!(method, "pullRequests.summary" | "pullRequests.detail");
        match result {
            Err(_) if takes_stale => Self::ask(&origin, method, payload, None).await,
            result => result,
        }
    }

    /// Asks the candidates in turn. `source` is what the origin already answered.
    async fn routed(
        &self,
        origin: &Arc<Environment>,
        method: &str,
        input: Value,
        is_write: bool,
        mut source: Option<Result<Value, DataError>>,
    ) -> Result<Value, DataError> {
        let mut alternatives = self.alternatives(origin.id(), is_write);
        alternatives.retain(|it| Self::can_answer(it, method));
        let identity = if alternatives.is_empty() {
            None
        } else {
            Self::ask(origin, "pullRequests.routing", input.clone(), Some(PROBE))
                .await
                .ok()
                .filter(|it| it["host"].is_string() && it["accountId"].is_string())
        };
        // The origin answers only for a host whose account it can verify.
        let Some(identity) = identity else {
            return match source {
                Some(result) => result,
                None => Self::ask(origin, method, input, (!is_write).then_some(READ)).await,
            };
        };
        let mut guarded = input.clone();
        guarded["host"] = identity["host"].clone();
        guarded["expectedAccountId"] = identity["accountId"].clone();
        let (local, remote): (Vec<_>, Vec<_>) =
            alternatives.into_iter().partition(|it| is_local(it));
        let mut candidates: Vec<Arc<Environment>> = Vec::new();
        let is_origin_local = is_local(origin);
        if is_write && is_origin_local {
            candidates.push(Arc::clone(origin));
        }
        candidates.extend(local);
        if is_write && !is_origin_local {
            candidates.push(Arc::clone(origin));
        }
        candidates.extend(remote);
        if !is_write {
            candidates.push(Arc::clone(origin));
        }
        let mut last = None;
        for environment in &candidates {
            let is_origin = environment.id() == origin.id();
            if !is_origin {
                if !self.routing_allowed(origin.id(), environment.id(), is_write) {
                    continue;
                }
                // An older server would drop `expectedAccountId`: it must know the question.
                let host = json!({ "host": identity["host"] });
                let other = Self::ask(
                    environment,
                    "pullRequests.routingIdentity",
                    host,
                    Some(PROBE),
                )
                .await;
                let is_same = other.is_ok_and(|other| {
                    let host = |it: &Value| it["host"].as_str().map(str::to_lowercase);
                    other["provider"] == identity["provider"]
                        && other["accountId"] == identity["accountId"]
                        && host(&other) == host(&identity)
                });
                if !is_same {
                    continue;
                }
            }
            let kept = if is_origin { source.take() } else { None };
            let result = match kept {
                Some(result) => result,
                None => {
                    let within = (!is_write).then_some(READ);
                    Self::ask(environment, method, guarded.clone(), within).await
                }
            };
            match result {
                Ok(mut result) => {
                    self.remember(origin.id(), &input, &identity, environment.id());
                    if !is_origin && result["state"].is_string() {
                        self.report_state(origin, &input, &result);
                    }
                    if result.get("projectId").is_some() {
                        result["projectId"] = input["projectId"].clone();
                        if method == "pullRequests.detail" {
                            result["projectTitle"] = identity["projectTitle"].clone();
                            result["workspaceRoot"] = identity["workspaceRoot"].clone();
                        }
                    }
                    return Ok(result);
                }
                // A write is sent elsewhere only when it surely did not happen.
                Err(error) if !is_write || rejected_before_dispatch(&error) => last = Some(error),
                Err(error) => return Err(error),
            }
        }
        match (last, source) {
            (_, Some(result)) => result,
            (Some(error), None) => Err(error),
            (None, None) => Self::ask(origin, method, guarded, (!is_write).then_some(READ)).await,
        }
    }

    fn remember(&self, origin: &str, input: &Value, identity: &Value, target: &str) {
        let mut reference = input.clone();
        reference["host"] = identity["host"].clone();
        let mut state = super::lock(&self.state);
        let used = &mut state.routing.used;
        let known = used
            .iter_mut()
            .find(|it| it.origin == origin && same_reference(&it.reference, &reference));
        match known {
            Some(known) => {
                known.targets.insert(target.to_owned());
            }
            None => {
                if used.len() >= REMEMBERED {
                    used.remove(0);
                }
                used.push(RoutedRead {
                    origin: origin.to_owned(),
                    reference,
                    targets: HashSet::from([target.to_owned()]),
                });
            }
        }
    }

    /// The origin owns the threads linked to the pull request, but did not see the answer.
    fn report_state(&self, origin: &Arc<Environment>, input: &Value, status: &Value) {
        let mut reference = input.clone();
        if let Some(fields) = reference.as_object_mut() {
            fields.remove("allowStale");
            fields.remove("expectedAccountId");
        }
        let mut report = json!({ "reference": reference, "state": status["state"] });
        if let Some(is_draft) = status.get("isDraft").filter(|it| it.is_boolean()) {
            report["isDraft"] = is_draft.clone();
        }
        let origin = Arc::clone(origin);
        self.runtime.spawn(async move {
            let method = "pullRequests.reportState";
            // Only a hint; the origin checks the pull request itself.
            let _ = Self::ask(&origin, method, report, Some(REPORT)).await;
        });
    }

    /// Tells every environment that read this pull request (all of the origin's, without one)
    /// to read it again. A write also tells the origin.
    async fn invalidate_readers(&self, origin: &str, reference: &Value, files_only: bool) {
        let targets: HashMap<String, Vec<Value>> = {
            let state = super::lock(&self.state);
            let mut targets: HashMap<String, Vec<Value>> = HashMap::new();
            let read = state.routing.used.iter().filter(|it| {
                it.origin == origin
                    && (reference.is_null() || same_reference(&it.reference, reference))
            });
            for it in read {
                let origin = (!reference.is_null()).then_some(origin);
                for target in it.targets.iter().map(String::as_str).chain(origin) {
                    let known = targets.entry(target.to_owned()).or_default();
                    if !known.contains(&it.reference) {
                        known.push(it.reference.clone());
                    }
                }
            }
            targets
        };
        for (target, references) in targets {
            if target != origin && !self.routing_allowed(origin, &target, false) {
                continue;
            }
            let Ok(environment) = self.environment(Some(&target)) else {
                continue;
            };
            for reference in references {
                let mut input = json!({ "reference": reference });
                if files_only {
                    input["filesViewedOnly"] = true.into();
                }
                let method = "pullRequests.invalidate";
                // A stalled reader must not hold up the write's answer.
                let _ = Self::ask(&environment, method, input, Some(INVALIDATE)).await;
            }
        }
    }
}

/// The server could not tell which account would act, so it did nothing.
fn rejected_before_dispatch(error: &DataError) -> bool {
    let DataError::Rpc {
        error: RpcError::Fail(value),
        ..
    } = error
    else {
        return false;
    };
    value["_tag"] == "PullRequestOperationError" && value["operation"] == "routeIdentity"
}

#[cfg(test)]
#[path = "pr_routing_tests.rs"]
mod tests;
