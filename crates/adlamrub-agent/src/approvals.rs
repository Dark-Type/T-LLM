use std::time::Duration;

use adlamrub_contracts::{Approval, ApprovalAction, ApprovalDecision, ApprovalStatus, Problem};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::Type};
use tokio::time::sleep;
use uuid::Uuid;

use crate::{
    agent::{ToolRequest, problem},
    store::{Store, StoreResult},
    worker::store_failure,
};

const LIFETIME_MS: i64 = 120_000;
const APPROVAL_FIELDS: &str = "id, run_id, status, expires_at, action";

pub(crate) enum Decision {
    Recorded(Box<Approval>),
    Missing,
    Closed,
    ConfirmationRequired,
    ClientRequired,
}

pub(crate) fn required(name: &str) -> bool {
    matches!(
        name,
        "workspace_request_folder"
            | crate::client_file::TOOL
            | crate::client_press::TOOL
            | crate::client_file::COMPILE_TOOL
            | crate::workspace::EDIT
            | crate::sandbox::LINUX_TOOL
            | crate::sandbox::WINDOWS_TOOL
            | "mcp__workspace__write_text"
            | "mcp__workspace__run_shell"
            | "reminder_schedule"
            | "cubetouch_press"
            | crate::local_ble::ACTION
            | crate::local_ble::RENAME
            | crate::local_ble::CREDENTIALS
            | "light_set"
            | crate::computer::PROPOSE
    )
}

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS action_approvals (
            id BLOB PRIMARY KEY NOT NULL,
            run_id BLOB NOT NULL REFERENCES runs(id),
            call_id TEXT NOT NULL,
            tool TEXT NOT NULL,
            arguments TEXT NOT NULL,
            action TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('pending','approved','denied','consumed','expired','voided')),
            expires_at INTEGER NOT NULL,
            UNIQUE(run_id, call_id)
        );
        CREATE TABLE IF NOT EXISTS client_file_claims (
            approval_id BLOB PRIMARY KEY NOT NULL REFERENCES action_approvals(id),
            lease BLOB NOT NULL,
            outcome TEXT
        );",
    )
}

pub(crate) fn invalidate(db: &Connection, run: Uuid) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE action_approvals SET status = 'voided' WHERE run_id = ?1
                AND status IN ('pending', 'approved')",
        [run],
    )?;
    Ok(())
}

fn expiry(db: &Connection, run: Uuid) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE action_approvals SET status = 'expired' WHERE run_id = ?1 AND expires_at <= ?2
                AND status IN ('pending', 'approved')",
        params![run, Utc::now().timestamp_millis()],
    )?;
    Ok(())
}

fn row(row: &Row<'_>) -> rusqlite::Result<Approval> {
    let status: String = row.get(2)?;
    let expires_at: i64 = row.get(3)?;
    let action: String = row.get(4)?;
    let mut action: ApprovalAction = serde_json::from_str(&action)
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(4, Type::Text, Box::new(err)))?;
    if let ApprovalAction::ShellCommand {
        command,
        destructive,
        ..
    } = &mut action
    {
        *destructive |= adlamrub_contracts::destructive_command(command);
    }
    Ok(Approval {
        id: row.get(0)?,
        run_id: row.get(1)?,
        status: status.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        expires_at: DateTime::<Utc>::from_timestamp_millis(expires_at)
            .ok_or(rusqlite::Error::InvalidQuery)?
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        action,
    })
}

impl Store {
    pub(crate) async fn approvals(&self, run: Uuid) -> StoreResult<Option<Vec<Approval>>> {
        self.query(move |db| {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM runs WHERE id = ?1)",
                [run],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(None);
            }
            expiry(db, run)?;
            let mut query = db.prepare(&format!(
                "SELECT {APPROVAL_FIELDS} FROM action_approvals WHERE run_id = ?1 ORDER BY rowid"
            ))?;
            query
                .query_map([run], row)?
                .collect::<rusqlite::Result<_>>()
                .map(Some)
        })
        .await
    }

    pub(crate) async fn decide_approval(
        &self,
        run: Uuid,
        id: Uuid,
        decision: ApprovalDecision,
        confirm_destructive: bool,
    ) -> StoreResult<Decision> {
        self.query(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            expiry(&tx, run)?;
            let Some(mut approval) = tx.query_row(
                &format!("SELECT {APPROVAL_FIELDS} FROM action_approvals WHERE id = ?1 AND run_id = ?2"),
                params![id, run], row,
            ).optional()? else {
                tx.commit()?;
                return Ok(Decision::Missing);
            };
            if decision == ApprovalDecision::Approve
                && matches!(approval.action, ApprovalAction::ClientFileCreate { .. } | ApprovalAction::ClientCubeTouchPress { .. })
            {
                return Ok(Decision::ClientRequired);
            }
            if decision == ApprovalDecision::Approve && !confirm_destructive
                && approval.status == ApprovalStatus::Pending && approval.action.needs_destructive_confirmation()
            {
                tx.commit()?;
                return Ok(Decision::ConfirmationRequired);
            }
            let next = match decision {
                ApprovalDecision::Approve => ApprovalStatus::Approved,
                ApprovalDecision::Deny => ApprovalStatus::Denied,
            };
            let changed = tx.execute("UPDATE action_approvals SET status = ?3
                        WHERE id = ?1 AND run_id = ?2 AND status = 'pending' AND expires_at > ?4
                        AND EXISTS (SELECT 1 FROM runs WHERE id = ?2 AND status = 'running')",
                        params![id, run, next.as_str(), Utc::now().timestamp_millis()])?;
            if changed == 1 {
                approval.status = next;
            }
            tx.commit()?;
            Ok(if approval.status == next || (decision == ApprovalDecision::Approve && approval.status == ApprovalStatus::Consumed) {
                Decision::Recorded(Box::new(approval))
            } else { Decision::Closed })
        }).await
    }
}

pub(crate) async fn wait_for_approval(
    store: &Store,
    request: &ToolRequest<'_>,
    proposal: ApprovalAction,
) -> Result<(), Problem> {
    let (id, bound_arguments) = record_pending(store, request, proposal).await?;
    let run = request.invocation.run_id;
    loop {
        let arguments = bound_arguments.clone();
        let status = store.query(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            expiry(&tx, run)?;
            let consumed = tx.execute("UPDATE action_approvals SET status = 'consumed'
                  WHERE id = ?1 AND run_id = ?2 AND status = 'approved' AND arguments = ?3 AND expires_at > ?4
                  AND EXISTS (SELECT 1 FROM runs WHERE id = ?2 AND status = 'running')",
                params![id, run, arguments, Utc::now().timestamp_millis()])?;
            let status: String = tx.query_row("SELECT status FROM action_approvals WHERE id = ?1", [id], |row| row.get(0))?;
            tx.commit()?;
            Ok((consumed == 1, status))
        }).await.map_err(store_failure)?;
        match (status.0, status.1.as_str()) {
            (true, "consumed") => return Ok(()),
            (false, "pending" | "approved") => sleep(Duration::from_millis(150)).await,
            (_, status) => return Err(closed_problem(status)),
        }
    }
}

pub(crate) async fn record_pending(
    store: &Store,
    request: &ToolRequest<'_>,
    proposal: ApprovalAction,
) -> Result<(Uuid, String), Problem> {
    let id = Uuid::new_v4();
    let run = request.invocation.run_id;
    let session = request.invocation.session_id;
    let call = request.call_id.to_owned();
    let tool = request.name.to_owned();
    let arguments =
        serde_json::to_string(&request.arguments).map_err(|error| store_failure(error.into()))?;
    let action = serde_json::to_string(&proposal).map_err(|error| store_failure(error.into()))?;
    let bound_arguments = arguments.clone();
    let created = store.query(move |db| {
        db.execute("INSERT INTO action_approvals(id, run_id, call_id, tool, arguments, action, status, expires_at)
                    SELECT ?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7 WHERE EXISTS
                    (SELECT 1 FROM runs WHERE id = ?2 AND session_id = ?8 AND status = 'running')",
            params![id, run, call, tool, arguments, action, Utc::now().timestamp_millis() + LIFETIME_MS, session])
    }).await.map_err(store_failure)?;
    if created == 0 {
        return Err(problem(
            "approval_voided",
            "The run is no longer accepting approvals.",
        ));
    }
    tracing::info!(run_id = %run, approval_id = %id, "action approval requested");
    Ok((id, bound_arguments))
}

pub(crate) fn closed_problem(status: &str) -> Problem {
    match status {
        "denied" => problem("approval_denied", "The owner denied this action."),
        "expired" => problem(
            "approval_expired",
            "Approval expired before this action could execute.",
        ),
        _ => problem(
            "approval_voided",
            "The action approval is no longer usable.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent::Invocation, store::Submission};
    use adlamrub_contracts::{Channel, CreateRun, CreateSession};
    use serde_json::json;
    use tokio::{task::JoinHandle, time::timeout};

    async fn pending(
        store: &Store,
        command: &'static str,
    ) -> (Uuid, Uuid, JoinHandle<Result<(), Problem>>) {
        let Submission::Accepted(session) = store
            .create_session(
                Uuid::new_v4().to_string(),
                CreateSession {
                    title: "Review fixture".into(),
                },
            )
            .await
            .unwrap()
        else {
            panic!("session")
        };
        let Submission::Accepted(queued) = store
            .enqueue(
                session.id,
                "fixture".into(),
                CreateRun {
                    input: "Review the fixture action.".into(),
                    channel: Channel::Api,
                },
            )
            .await
            .unwrap()
        else {
            panic!("run")
        };
        let run = store.claim().await.unwrap().unwrap();
        assert_eq!(run.id, queued.id);
        let worker_store = store.clone();
        let worker = tokio::spawn(async move {
            let request = ToolRequest {
                invocation: Invocation {
                    run_id: run.id,
                    session_id: run.session_id,
                },
                call_id: "fixture-action",
                name: "mcp__workspace__run_shell",
                arguments: json!({"command":command}).as_object().unwrap().clone(),
            };
            wait_for_approval(
                &worker_store,
                &request,
                ApprovalAction::ShellCommand {
                    workspace: "/fixture".into(),
                    cwd: ".".into(),
                    command: command.into(),
                    input_files: vec![],
                    network: "none".into(),
                    timeout_seconds: 10,
                    destructive: false,
                },
            )
            .await
        });
        let id = timeout(Duration::from_secs(3), async {
            loop {
                if let Some(approval) = store.approvals(queued.id).await.unwrap().unwrap().first() {
                    break approval.id;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        (queued.id, id, worker)
    }

    #[tokio::test]
    async fn approval_is_bound_to_its_run_and_decision_replays_preserve_consumption() {
        let store = Store::open(":memory:").unwrap();
        let (run, id, worker) = pending(&store, "printf fixture").await;
        assert!(matches!(
            store
                .decide_approval(Uuid::new_v4(), id, ApprovalDecision::Approve, false)
                .await
                .unwrap(),
            Decision::Missing
        ));
        assert!(!worker.is_finished());
        assert!(matches!(
            store
                .decide_approval(run, id, ApprovalDecision::Approve, false)
                .await
                .unwrap(),
            Decision::Recorded(_)
        ));
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let Decision::Recorded(replay) = store
            .decide_approval(run, id, ApprovalDecision::Approve, false)
            .await
            .unwrap()
        else {
            panic!("approval replay")
        };
        assert_eq!(replay.status, ApprovalStatus::Consumed);
        assert!(matches!(
            store
                .decide_approval(run, id, ApprovalDecision::Deny, false)
                .await
                .unwrap(),
            Decision::Closed
        ));
    }

    #[tokio::test]
    async fn destructive_approval_stays_pending_without_acknowledgement() {
        let store = Store::open(":memory:").unwrap();
        let (run, id, worker) = pending(&store, "printf start; /bin/rm -- /tmp/fixture").await;
        let decision = store
            .decide_approval(run, id, ApprovalDecision::Approve, false)
            .await
            .unwrap();
        assert!(matches!(decision, Decision::ConfirmationRequired));
        assert_eq!(
            store.approvals(run).await.unwrap().unwrap()[0].status,
            ApprovalStatus::Pending
        );
        assert!(!worker.is_finished());
        let decision = store
            .decide_approval(run, id, ApprovalDecision::Approve, true)
            .await
            .unwrap();
        assert!(matches!(decision, Decision::Recorded(_)));
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn cancellation_and_expiry_close_pending_approvals() {
        let store = Store::open(":memory:").unwrap();
        let (run, id, worker) = pending(&store, "printf fixture").await;
        store.cancel(run).await.unwrap();
        assert!(matches!(
            store
                .decide_approval(run, id, ApprovalDecision::Approve, false)
                .await
                .unwrap(),
            Decision::Closed
        ));
        let problem = timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(problem.code, "approval_voided");

        let (run, id, worker) = pending(&store, "printf fixture").await;
        store
            .query(move |db| {
                db.execute(
                    "UPDATE action_approvals SET expires_at = 0 WHERE id = ?1",
                    [id],
                )
            })
            .await
            .unwrap();
        assert!(matches!(
            store
                .decide_approval(run, id, ApprovalDecision::Approve, false)
                .await
                .unwrap(),
            Decision::Closed
        ));
        let problem = timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(problem.code, "approval_expired");
    }
}
