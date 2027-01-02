//! `sleep`, `wait`, `stop`, `skip`, `title` and `tags` of `workflow.ts`. A sleep and a wait outlive
//! the process: the engine keeps when to wake and what woke it.

use std::collections::HashSet;
use std::sync::PoisonError;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Cause, Codec, RunContext, SchemaError, WorkflowStop, claim, text};
use crate::workflows::options::{duration_of, format_iso_after, wait_of};
use crate::workflows::workflow_store::{
    MailDeliverOutcome, WaitOpened, detail_cut, json_text, json_value,
};
use crate::workflows::workflows::{SignalAddress, WrittenText};

/// Runs a step's bookkeeping once, as an activity of its own.
async fn once(
    run: &RunContext,
    name: &str,
    execute: impl Future<Output = Result<(), Cause>> + Send + 'static,
) {
    let execute = execute.map(|done| done.map(|()| Value::Null));
    run.instance.activity(name, execute.boxed()).await;
}

/// When `duration` from now is over.
fn after(run: &RunContext, millis: f64) -> Result<String, Cause> {
    format_iso_after((run.clock)(), millis).ok_or_else(|| Cause::die("Invalid time value"))
}

#[cfg(test)]
mod checks {
    use super::*;

    #[test]
    fn an_infinite_duration_uses_the_farthest_date_or_the_current_one() {
        assert_eq!(
            format_iso_after(0, f64::INFINITY).as_deref(),
            Some(crate::workflows::options::FAR_FUTURE_ISO)
        );
        assert_eq!(
            format_iso_after(1_000, f64::NEG_INFINITY).as_deref(),
            Some("1970-01-01T00:00:01.000Z")
        );
        assert_eq!(
            format_iso_after(1_000, 9_007_199_254_740_991.0).as_deref(),
            Some(crate::workflows::options::FAR_FUTURE_ISO)
        );
    }
}

/// A sleep that survives a restart. `duration` is a `Duration.Input` as the file wrote it.
pub async fn sleep(run: &RunContext, name: &str, duration: &Value) -> Result<(), Cause> {
    let length = duration_of(&format!("sleep(\"{name}\")"), duration).map_err(Cause::die)?;
    claim(run, name, false)?;
    // Listed like any step, with when it wakes, so a run that sleeps for days says so.
    let opened = {
        let (run, name) = (run.clone(), name.to_owned());
        async move {
            let wakes = after(&run, length)?;
            let (store, run_id) = (&run.store, &run.run_id);
            store.step_started(run_id, &name, "sleep").await?;
            store.step_detail(run_id, &name, &wakes).await?;
            let detail = format!("sleep {name}");
            store.run_status(run_id, "waiting", Some(&detail)).await?;
            Ok(())
        }
    };
    once(run, &format!("sleep/{name}/open"), opened).await;
    let sleep_for = if length == f64::INFINITY {
        wait_of(253_402_300_799_999.0)
    } else {
        wait_of(length)
    };
    run.instance
        .clock_sleep(&format!("sleep/{name}"), sleep_for)
        .await;
    let closed = {
        let (run, name) = (run.clone(), name.to_owned());
        async move {
            let (store, run_id) = (&run.store, &run.run_id);
            store.step_ended(run_id, &name, "completed", None).await?;
            store.run_resumed(run_id).await?;
            Ok(())
        }
    };
    once(run, &format!("sleep/{name}/close"), closed).await;
    Ok(())
}

/// What ends a wait: a value, or its timeout.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Woke {
    pub expired: bool,
    pub value: Value,
}

/// The name of the `DurableDeferred` that wakes the wait `name`.
pub fn wake_of(name: &str) -> String {
    format!("wait/{name}")
}

/// `wait`'s options, and those the server's own waits add.
pub struct WaitOptions<A> {
    pub returns: Codec<A>,
    /// `jsonSchemaOf(returns)`: what a value must look like, for whoever sends it.
    pub schema: Value,
    pub timeout: Option<Duration>,
    pub channel: Option<WrittenText>,
    /// What an inbox shows a person who answers this wait.
    pub request: Option<Value>,
    /// What the engine looks at to end the wait by itself.
    pub watch: Option<Value>,
}

/// `wait`, also as the question a person answers. `kind` is `wait` or `ask`.
pub async fn wait_as<A>(
    run: &RunContext,
    kind: &str,
    name: &str,
    options: &WaitOptions<A>,
) -> Result<Option<A>, Cause>
where
    A: Send + 'static,
{
    claim(run, name, false)?;
    wait_claimed(run, kind, name, options).await
}

/// One wait, where its signals go.
struct Mailbox<A> {
    run: RunContext,
    name: String,
    returns: Codec<A>,
    addresses: Vec<SignalAddress>,
}

impl<A> Clone for Mailbox<A> {
    fn clone(&self) -> Self {
        Self {
            run: self.run.clone(),
            name: self.name.clone(),
            returns: self.returns.clone(),
            addresses: self.addresses.clone(),
        }
    }
}

impl<A> Mailbox<A> {
    /// Whatever arrived early is delivered now, checked as this wait reads it. The mail goes only
    /// after the wake: waking twice is harmless, and losing the signal is not.
    async fn deliver_early(&self, token: &str) -> Result<(), Cause> {
        let (store, run_id) = (&self.run.store, &self.run.run_id);
        let here = self.addresses.first();
        let mut passed = HashSet::new();
        while let Some(early) = store.mail_next(&self.addresses, &passed).await? {
            let value = json_value(&early.value_json)?;
            if self.returns.decode(&value).is_err() {
                // Kept when it went to a channel: another run, or another version, may read it.
                if Some(&early.address) == here {
                    store.mail_delete(&early.signal_id).await?;
                }
                passed.insert(early.signal_id);
                continue;
            }
            let woke = json!({ "expired": false, "value": value });
            let delivered = store.mail_deliver(&early.signal_id, run_id, &self.name, &woke);
            match delivered.await? {
                // Another wait on the same key took that one; there may be a next.
                MailDeliverOutcome::Gone => {}
                // Another signal claimed this wait first: its wake, or the sweep, carries what it
                // claimed.
                MailDeliverOutcome::Claimed => return Ok(()),
                MailDeliverOutcome::Delivered => {
                    return self.run.instance.deferred_succeed(token, woke).await;
                }
            }
        }
        Ok(())
    }
}

pub(super) async fn wait_claimed<A>(
    run: &RunContext,
    kind: &str,
    name: &str,
    options: &WaitOptions<A>,
) -> Result<Option<A>, Cause>
where
    A: Send + 'static,
{
    let mut addresses = vec![SignalAddress::Run {
        run_id: run.run_id.clone(),
        wait: name.to_owned(),
    }];
    if let Some(channel) = &options.channel {
        addresses.push(SignalAddress::Workflow {
            workflow: run.workflow.clone(),
            channel: channel.clone(),
        });
    }
    let mailbox = Mailbox {
        run: run.clone(),
        name: name.to_owned(),
        returns: options.returns.clone(),
        addresses,
    };
    let mut wake = wake_of(name);
    let open: BoxFuture<'static, Result<(), Cause>> = {
        let (mailbox, kind, timeout) = (mailbox.clone(), kind.to_owned(), options.timeout);
        let written = |value: &Option<Value>| value.as_ref().map(json_text).transpose();
        let opened = WaitOpened {
            run_id: run.run_id.clone(),
            name: name.to_owned(),
            workflow: run.workflow.clone(),
            key: options.channel.clone(),
            token: run.instance.deferred_token(&wake),
            schema_json: json_text(&options.schema)?,
            request_json: written(&options.request)?,
            watch_json: written(&options.watch)?,
            deadline: None,
        };
        async move {
            let Mailbox { run, name, .. } = &mailbox;
            let deadline = timeout
                .filter(|timeout| *timeout != Duration::MAX)
                .map(|timeout| after(run, timeout.as_millis() as f64))
                .transpose()?;
            let opened = WaitOpened { deadline, ..opened };
            run.store.step_started(&run.run_id, name, &kind).await?;
            run.store.wait_opened(&opened).await?;
            run.store
                .run_status(&run.run_id, "waiting", Some(name))
                .await?;
            mailbox.deliver_early(&opened.token).await
        }
        .boxed()
    };
    once(run, &format!("wait/{name}/open"), open).await;
    // A value that fit the wait's JSON Schema can still fail its codec. It was not for this wait,
    // so the wait opens again under a fresh wake instead of breaking the run on every replay.
    let mut again = 0;
    let (woke, value) = loop {
        again += 1;
        let woke = run.instance.deferred_await(&wake).await;
        let woke = Woke::deserialize(&woke).map_err(SchemaError::from)?;
        if woke.expired {
            break (woke, None);
        }
        let unread = match options.returns.decode(&woke.value) {
            Ok(value) => break (woke, Some(value)),
            Err(error) => text(&error.into()),
        };
        let problem =
            format!("It was signalled with a value it cannot read, and waits again: {unread}");
        wake = wake_of(&format!("{name}/again/{again}"));
        let token = run.instance.deferred_token(&wake);
        let reopened = {
            let mailbox = mailbox.clone();
            async move {
                let Mailbox { run, name, .. } = &mailbox;
                run.store.wait_reopened(&run.run_id, name, &token).await?;
                run.store
                    .step_detail(&run.run_id, name, detail_cut(&problem))
                    .await?;
                mailbox.deliver_early(&token).await
            }
        };
        once(run, &format!("wait/{name}/again/{again}"), reopened).await;
    };
    let closed = async move {
        let Mailbox { run, name, .. } = &mailbox;
        let (store, run_id) = (&run.store, &run.run_id);
        store.wait_closed(run_id, name).await?;
        let detail = woke.expired.then_some("timed out");
        store.step_ended(run_id, name, "completed", detail).await?;
        if !woke.expired {
            store.step_result(run_id, name, &woke.value, None).await?;
        }
        store.run_resumed(run_id).await?;
        Ok(())
    };
    once(run, &format!("wait/{name}/close"), closed).await;
    Ok(value)
}

/// Sleep until something outside signals this wait; nothing when the timeout passes first.
/// Addressed by run and wait name, or by `channel` (scoped to the workflow's name) when the sender
/// cannot know the run. A signal sent before the wait opened is delivered when it opens.
pub async fn wait<A>(
    run: &RunContext,
    name: &str,
    options: &WaitOptions<A>,
) -> Result<Option<A>, Cause>
where
    A: Send + 'static,
{
    wait_as(run, "wait", name, options).await
}

/// End the run by the workflow's own decision. It ends as `stopped`, which is not a failure.
pub fn stop(reason: &str) -> Cause {
    Cause::WorkflowStop(WorkflowStop {
        reason: reason.to_owned(),
        skipped: None,
    })
}

/// End the run because it was not this workflow's to do: a webhook delivery it ignores, a pull
/// request it opened itself. It ends as `skipped`, which lists leave out unless asked. Use `stop`
/// for a run that did something and then decided to end.
pub fn skip(reason: &str) -> Cause {
    Cause::WorkflowStop(WorkflowStop {
        reason: reason.to_owned(),
        skipped: Some(true),
    })
}

/// The first free `what/n`: numbered by how many came before in the body, which a replay walks the
/// same way.
fn numbered(run: &RunContext, what: &str) -> Result<String, Cause> {
    let name = {
        let names = run.names.lock().unwrap_or_else(PoisonError::into_inner);
        let mut n = 0_u64;
        while names.contains(&format!("{what}/{n}")) {
            n += 1;
        }
        format!("{what}/{n}")
    };
    claim(run, &name, false)?;
    Ok(name)
}

/// Name the run in lists. Defaults to the workflow's name and the run's key.
pub async fn title(run: &RunContext, value: &Value) -> Result<(), Cause> {
    // Files are not type-checked.
    let Value::String(value) = value else {
        return Err(Cause::die(
            "title takes only the text, as in title(`Release ${name}`), and no step name.",
        ));
    };
    let name = numbered(run, "title")?;
    let titled = {
        let (run, value) = (run.clone(), value.clone());
        async move { Ok(run.store.run_title(&run.run_id, &value).await?) }
    };
    once(run, &name, titled).await;
    Ok(())
}

/// Tag the run, for finding it among the others: `t3 workflow list --tag` and `runs({ tag })`.
/// Calling it again replaces the tags.
pub async fn tags(run: &RunContext, values: &Value) -> Result<(), Cause> {
    // Files are not type-checked, and a gap in a list is written as null.
    let words = values.as_array().and_then(|values| {
        let word = |value: &Value| {
            let word = value.as_str().filter(|word| !js_trim(word).is_empty())?;
            Some(word.to_owned())
        };
        values.iter().map(word).collect::<Option<Vec<String>>>()
    });
    let Some(words) = words else {
        return Err(Cause::die(
            "tags takes one list of words, as in tags([\"pr\", \"backlog\"]).",
        ));
    };
    let mut kept: Vec<String> = Vec::new();
    for word in words {
        if !kept.contains(&word) {
            kept.push(word);
        }
    }
    let name = numbered(run, "tags")?;
    let tagged = {
        let run = run.clone();
        async move { Ok(run.store.run_tags(&run.run_id, &kept).await?) }
    };
    once(run, &name, tagged).await;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::workflows::workflow::codec_of;
    use crate::workflows::workflow::tests::Bench;
    use crate::workflows::workflow_store::waits::MailPut;

    #[tokio::test]
    async fn early_mail_stays_when_another_signal_has_the_wait_already() {
        let bench = Bench::listed().await;
        let run = bench.context();
        let store = run.store.clone();
        let here = SignalAddress::Run {
            run_id: run.run_id.clone(),
            wait: "go".to_owned(),
        };
        let opened = WaitOpened {
            run_id: run.run_id.clone(),
            name: "go".to_owned(),
            workflow: run.workflow.clone(),
            key: None,
            token: "token".to_owned(),
            schema_json: "{}".to_owned(),
            request_json: None,
            watch_json: None,
            deadline: None,
        };
        store.wait_opened(&opened).await.unwrap();
        let mail = MailPut {
            signal_id: "s1".to_owned(),
            address: here.clone(),
            value_json: "1".to_owned(),
            expires_at: "2999-01-01T00:00:00.000Z".to_owned(),
        };
        store.mail_put(&mail).await.unwrap();
        let other = json!({ "expired": false, "value": 2 });
        let claimed = store.wait_signalled(&run.run_id, "go", &other, Some("s2"));
        assert!(claimed.await.unwrap());

        let mailbox = Mailbox {
            run,
            name: "go".to_owned(),
            returns: codec_of::<u32>(),
            addresses: vec![here.clone()],
        };
        // Its token names no wait of this engine: waking it would break the test.
        mailbox.deliver_early("not a token").await.unwrap();
        let kept = store.mail_next(&[here], &HashSet::new()).await.unwrap();
        assert_eq!(kept.unwrap().signal_id, "s1");
    }
}
