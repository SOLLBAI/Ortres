//! The waits of `WorkflowStore.ts` and the signals kept for them. A signal wakes one wait and a
//! wait takes one signal: both claims are made in one transaction with the signal's receipt.

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::{
    SIGNAL_IDS_KEPT, Undone, WorkflowStore, execute, format_iso, json_text, json_value, rows,
};
use crate::workflows::workflows::{SignalAddress, WrittenText};

/// `waitOpened`'s argument.
#[derive(Clone)]
pub struct WaitOpened {
    pub run_id: String,
    pub name: String,
    pub workflow: String,
    pub key: Option<WrittenText>,
    pub token: String,
    pub schema_json: String,
    /// What a person is asked, when this wait is a question.
    pub request_json: Option<String>,
    /// What the engine looks at to end this wait by itself.
    pub watch_json: Option<String>,
    pub deadline: Option<String>,
}

/// `mailPut`'s argument.
#[derive(Clone)]
pub struct MailPut {
    pub signal_id: String,
    pub address: SignalAddress,
    pub value_json: String,
    pub expires_at: String,
}

/// A signal kept for a wait, as `mailNext` finds it.
#[derive(Clone)]
pub struct Mail {
    pub signal_id: String,
    pub value_json: String,
    pub address: SignalAddress,
}

/// What `mailDeliver` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailDeliverOutcome {
    Delivered,
    /// Another wait took the signal.
    Gone,
    /// The wait was already woken.
    Claimed,
}

/// `mailAddress`. A tuple, so no name or key can be read as part of the other.
fn mail_address(address: &SignalAddress) -> rusqlite::Result<String> {
    json_text(&match address {
        SignalAddress::Run { run_id, wait } => json!(["run", run_id, wait]),
        SignalAddress::Workflow { workflow, channel } => json!(["key", workflow, channel]),
    })
}

fn question_title(name: &str, request_json: &str) -> rusqlite::Result<String> {
    let request = json_value(request_json)?;
    let title = request.get("title").and_then(Value::as_str);
    Ok(title
        .filter(|title| !js_trim(title).is_empty())
        .unwrap_or(name)
        .to_owned())
}

impl WorkflowStore {
    fn ids_kept_until(&self) -> rusqlite::Result<String> {
        format_iso((self.clock)() + SIGNAL_IDS_KEPT)
    }

    /// A question claimed by an answer or its timeout is resolved, whichever claimed it.
    async fn question_claimed(
        &self,
        run_id: &str,
        name: &str,
        woke: &Value,
        at: &str,
    ) -> rusqlite::Result<()> {
        if self.hub.is_none() {
            return Ok(());
        }
        let wait = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
      SELECT request_json, opened_at FROM workflow_waits WHERE run_id = ? AND name = ?
    ",
                    bind![run_id, name],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>("request_json")?.is_some(),
                            row.get::<_, String>("opened_at")?,
                        ))
                    },
                )
            })
            .await?;
        let Some((true, opened_at)) = wait.into_iter().next() else {
            return Ok(());
        };
        let expired = woke.get("expired") == Some(&Value::Bool(true));
        self.tell(
            run_id,
            &format!("{run_id}:{name}:{opened_at}"),
            at,
            json!({
                "type": "workflow.input_resolved",
                "step": name,
                "resolution": if expired { "expired" } else { "answered" },
            }),
        )
        .await
    }

    pub async fn wait_opened(&self, wait: &WaitOpened) -> rusqlite::Result<()> {
        let at = self.now()?;
        let opened = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
        INSERT INTO workflow_waits (
          run_id, name, workflow, token, key, schema_json, request_json, watch_json, deadline,
          opened_at
        ) VALUES (
          ?, ?, ?, ?, ?,
          ?, ?, ?, ?, ?
        )
        ON CONFLICT (run_id, name) DO NOTHING
        RETURNING name
      ",
                    bind![
                        wait.run_id,
                        wait.name,
                        wait.workflow,
                        wait.token,
                        wait.key,
                        wait.schema_json,
                        wait.request_json,
                        wait.watch_json,
                        wait.deadline,
                        at,
                    ],
                    |_| Ok(()),
                )
            })
            .await?;
        self.changes.publish(&wait.run_id);
        let Some(request_json) = &wait.request_json else {
            return Ok(());
        };
        if opened.is_empty() {
            return Ok(());
        }
        self.tell(
            &wait.run_id,
            &format!("{}:{}:{at}", wait.run_id, wait.name),
            &at,
            json!({
                "type": "workflow.needs_input",
                "step": wait.name,
                "question": question_title(&wait.name, request_json)?,
            }),
        )
        .await
    }

    pub async fn wait_closed(&self, run_id: &str, name: &str) -> rusqlite::Result<()> {
        self.write(
            run_id,
            "DELETE FROM workflow_waits WHERE run_id = ? AND name = ?",
            bind![run_id, name],
        )
        .await
    }

    /// The wait takes signals again, under a fresh wake: what woke it was not for it.
    pub async fn wait_reopened(
        &self,
        run_id: &str,
        name: &str,
        token: &str,
    ) -> rusqlite::Result<()> {
        self.write(
            run_id,
            "
          UPDATE workflow_waits SET token = ?, signalled_at = NULL, woke_json = NULL
          WHERE run_id = ? AND name = ?
        ",
            bind![token, run_id, name],
        )
        .await
    }

    /// Claims an open wait for one wake and keeps what it is woken with. False when something else
    /// already claimed it. A signal's id is recorded with the claim, so a retry never claims twice.
    pub async fn wait_signalled(
        &self,
        run_id: &str,
        name: &str,
        woke: &Value,
        signal_id: Option<&str>,
    ) -> rusqlite::Result<bool> {
        let at = self.now()?;
        let woke_json = json_text(woke)?;
        let kept_until = self.ids_kept_until()?;
        let claimed = self
            .sql
            .with_transaction(self.sql.run(|connection| {
                let taken = rows(
                    connection,
                    "
          UPDATE workflow_waits SET signalled_at = ?, woke_json = ?
          WHERE run_id = ? AND name = ? AND signalled_at IS NULL
          RETURNING name
        ",
                    bind![at, woke_json, run_id, name],
                    |_| Ok(()),
                )?;
                if let Some(signal_id) = signal_id
                    && !taken.is_empty()
                {
                    let receipt = rows(
                        connection,
                        "
            INSERT INTO workflow_signals (signal_id, kept_until)
            VALUES (?, MAX(?, COALESCE(
              (SELECT expires_at FROM workflow_mail WHERE signal_id = ?), ''
            )))
            ON CONFLICT (signal_id) DO NOTHING
            RETURNING signal_id
          ",
                        bind![signal_id, kept_until, signal_id],
                        |_| Ok(()),
                    )?;
                    // The id already woke a wait, so this one is not claimed: the transaction
                    // undoes it.
                    if receipt.is_empty() {
                        return Err(Undone::Refused);
                    }
                }
                Ok(!taken.is_empty())
            }))
            .await;
        let taken = match claimed {
            Ok(taken) => taken,
            Err(Undone::Refused) => false,
            Err(Undone::Sql(error)) => return Err(error),
        };
        if taken {
            let at = self.now()?;
            self.question_claimed(run_id, name, woke, &at).await?;
        }
        Ok(taken)
    }

    /// Hands one buffered signal to one wait, or to none: the claim and the removal happen
    /// together.
    pub async fn mail_deliver(
        &self,
        signal_id: &str,
        run_id: &str,
        name: &str,
        woke: &Value,
    ) -> rusqlite::Result<MailDeliverOutcome> {
        let at = self.now()?;
        let woke_json = json_text(woke)?;
        let keep = self.ids_kept_until()?;
        let delivered = self
            .sql
            .with_transaction(self.sql.run(|connection| {
                // A kept copy of an id that already woke a wait straight is spent: it is dropped,
                // so it wakes no second wait and is not offered again.
                let seen = rows(
                    connection,
                    "SELECT 1 FROM workflow_signals WHERE signal_id = ?",
                    bind![signal_id],
                    |_| Ok(()),
                )?;
                if !seen.is_empty() {
                    execute(
                        connection,
                        "DELETE FROM workflow_mail WHERE signal_id = ?",
                        bind![signal_id],
                    )?;
                    return Ok(MailDeliverOutcome::Gone);
                }
                let claimed = rows(
                    connection,
                    "
              UPDATE workflow_waits SET signalled_at = ?, woke_json = ?
              WHERE run_id = ? AND name = ? AND signalled_at IS NULL
              RETURNING name
            ",
                    bind![at, woke_json, run_id, name],
                    |_| Ok(()),
                )?;
                if claimed.is_empty() {
                    return Ok(MailDeliverOutcome::Claimed);
                }
                let taken: Vec<String> = rows(
                    connection,
                    "
              DELETE FROM workflow_mail WHERE signal_id = ? RETURNING expires_at
            ",
                    bind![signal_id],
                    |row| row.get("expires_at"),
                )?;
                // Failing undoes the claim: the wait stays open for a signal that is still there.
                let Some(expires_at) = taken.into_iter().next() else {
                    return Err(Undone::Refused);
                };
                let receipt = rows(
                    connection,
                    "
              INSERT INTO workflow_signals (signal_id, kept_until)
              VALUES (?, ?)
              ON CONFLICT (signal_id) DO NOTHING
              RETURNING signal_id
            ",
                    bind![signal_id, expires_at.max(keep)],
                    |_| Ok(()),
                )?;
                // Delivered straight in the meantime: undone, and the next look drops the copy
                // above.
                if receipt.is_empty() {
                    return Err(Undone::Refused);
                }
                Ok(MailDeliverOutcome::Delivered)
            }))
            .await;
        let outcome = match delivered {
            Ok(outcome) => outcome,
            Err(Undone::Refused) => MailDeliverOutcome::Gone,
            Err(Undone::Sql(error)) => return Err(error),
        };
        if outcome == MailDeliverOutcome::Delivered {
            self.question_claimed(run_id, name, woke, &at).await?;
        }
        Ok(outcome)
    }

    pub async fn mail_put(&self, mail: &MailPut) -> rusqlite::Result<()> {
        let address = mail_address(&mail.address)?;
        self.sql
            .with_transaction(self.sql.run(|connection| {
                execute(
                    connection,
                    "
              INSERT INTO workflow_mail (signal_id, address, value_json, expires_at)
              VALUES (?, ?, ?, ?)
              ON CONFLICT (signal_id) DO NOTHING
            ",
                    bind![mail.signal_id, address, mail.value_json, mail.expires_at],
                )?;
                // A copy kept by a retry that raced the first delivery outlives no receipt of it.
                execute(
                    connection,
                    "
              UPDATE workflow_signals SET kept_until = ?
              WHERE signal_id = ? AND kept_until < ?
            ",
                    bind![mail.expires_at, mail.signal_id, mail.expires_at],
                )?;
                Ok(())
            }))
            .await
    }

    /// The oldest signal kept for any of these addresses, but `passed`. It stays until
    /// `mail_delete`.
    pub async fn mail_next(
        &self,
        addresses: &[SignalAddress],
        passed: &HashSet<String>,
    ) -> rusqlite::Result<Option<Mail>> {
        for address in addresses {
            let kept_for = mail_address(address)?;
            let kept = self
                .sql
                .run(|connection| {
                    rows(
                        connection,
                        "
          SELECT signal_id, value_json FROM workflow_mail
          WHERE address = ? ORDER BY rowid
        ",
                        bind![kept_for],
                        |row| {
                            Ok(Mail {
                                signal_id: row.get("signal_id")?,
                                value_json: row.get("value_json")?,
                                address: address.clone(),
                            })
                        },
                    )
                })
                .await?;
            let next = kept
                .into_iter()
                .find(|mail| !passed.contains(&mail.signal_id));
            if next.is_some() {
                return Ok(next);
            }
        }
        Ok(None)
    }

    pub async fn mail_delete(&self, signal_id: &str) -> rusqlite::Result<()> {
        self.sql
            .run(|connection| {
                execute(
                    connection,
                    "DELETE FROM workflow_mail WHERE signal_id = ?",
                    bind![signal_id],
                )
            })
            .await?;
        Ok(())
    }

    pub async fn mail_expire(&self) -> rusqlite::Result<()> {
        let at = self.now()?;
        self.sql
            .run(|connection| {
                execute(
                    connection,
                    "DELETE FROM workflow_mail WHERE expires_at <= ?",
                    bind![at],
                )?;
                execute(
                    connection,
                    "DELETE FROM workflow_signals WHERE kept_until <= ?",
                    bind![at],
                )?;
                Ok(())
            })
            .await
    }
}
