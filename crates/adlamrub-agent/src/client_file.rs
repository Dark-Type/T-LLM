use std::time::Duration;

use adlamrub_contracts::{
    ApprovalAction, ClientFile, ClientFileClaim, ClientFileOutcome, ClientFileReport, Problem,
};
use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::{ToolRequest, ToolSpec, problem},
    approvals,
    store::{Store, StoreResult},
    worker::store_failure,
};

pub(crate) const TOOL: &str = "request_local_file_save";
pub(crate) const COMPILE_TOOL: &str = "mcp__workspace__compile_saved_rust";
pub(crate) const PROMPT: &str = concat!(
    "\n\nLocal file saves are available through request_local_file_save. The desktop app handles ",
    "approval and creates the file on the device it runs on, independently of the server workspace. ",
    "For a request to create or save a file there, call request_local_file_save with the exact contents, ",
    "file name, and destination. Interpret 'your desktop' and 'my desktop' as ~/Desktop on that device. ",
    "Choose a suitable name when the owner leaves it to you. Use the tools for this run to judge current ",
    "access. Report the save only after the tool confirms it.",
);

pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: TOOL.into(),
        description: "Request approval to create a new UTF-8 file on the owner's device running the Adlamrub desktop app. Use this for the owner's Desktop or another directory on their device, even when the backend is hosted elsewhere. Infer the requested folder, using ~/Desktop for Desktop. Supply the file name and exact contents. If the user leaves the name to you, choose a suitable one. Wait for the desktop app to confirm the result before saying the file was saved. Existing files are never replaced by this tool.".into(),
        parameters: json!({"type":"object","properties":{
            "folder":{"type":"string","minLength":1,"maxLength":1024},
            "name":{"type":"string","minLength":1,"maxLength":240},
            "text":{"type":"string","maxLength":8192}
        },"required":["folder","name","text"],"additionalProperties":false}),
    }
}

pub(crate) fn compile_spec() -> ToolSpec {
    ToolSpec {
        name: COMPILE_TOOL.into(),
        description: "Compile a previously saved Rust console program from this chat in an isolated, network-disabled Linux container. Use this when asked to compile the file just saved. Omit name for the latest saved Rust file, or provide its exact file name. The tool asks for approval and reports compiler diagnostics. It discards the Linux binary after compilation.".into(),
        parameters: json!({"type":"object","properties":{
            "name":{"type":"string","minLength":1,"maxLength":240}
        },"additionalProperties":false}),
    }
}

pub(crate) async fn load_compile_source(
    store: &Store,
    request: &ToolRequest<'_>,
) -> Result<ClientFile, Problem> {
    let run = request.invocation.run_id;
    let name = request
        .arguments
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    store
        .query(move |db| {
            let action: Option<String> = db
                .query_row(
                    "SELECT a.action FROM action_approvals a
             JOIN client_file_claims f ON f.approval_id = a.id
             JOIN runs saved ON saved.id = a.run_id
             JOIN runs current ON current.id = ?1 AND current.session_id = saved.session_id
             WHERE f.outcome = 'saved' AND a.tool = ?2 AND saved.seq <= current.seq
                 AND lower(substr(json_extract(a.action, '$.file.name'), -3)) = '.rs'
                 AND (?3 IS NULL OR json_extract(a.action, '$.file.name') = ?3)
             ORDER BY saved.seq DESC, a.rowid DESC LIMIT 1",
                    params![run, TOOL, name],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(action.and_then(|value| match serde_json::from_str(&value) {
                Ok(ApprovalAction::ClientFileCreate { file }) if file.valid() => Some(file),
                _ => None,
            }))
        })
        .await
        .map_err(store_failure)?
        .ok_or_else(|| {
            problem(
                "saved_rust_source_missing",
                "Save the Rust file through this chat before compiling it.",
            )
        })
}

pub(crate) async fn request(store: &Store, request: ToolRequest<'_>) -> Result<Value, Problem> {
    let file: ClientFile = serde_json::from_value(Value::Object(request.arguments.clone()))
        .ok()
        .filter(ClientFile::valid)
        .ok_or_else(|| {
            problem(
                "invalid_tool_arguments",
                "Supply a valid folder, file name, and at most 8 KiB of text.",
            )
        })?;
    let (id, _) = approvals::record_pending(
        store,
        &request,
        ApprovalAction::ClientFileCreate { file: file.clone() },
    )
    .await?;
    loop {
        let (status, expired, outcome): (String, bool, Option<String>) = store
            .query(move |db| {
                db.query_row(
                    "SELECT a.status, a.expires_at <= ?2, c.outcome FROM action_approvals a
                 LEFT JOIN client_file_claims c ON c.approval_id = a.id WHERE a.id = ?1",
                    params![id, Utc::now().timestamp_millis()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
            })
            .await
            .map_err(store_failure)?;
        if let Some(outcome) = outcome {
            return match outcome.parse() {
                Ok(ClientFileOutcome::Saved) => {
                    Ok(json!({"status":"saved","folder":file.folder,"name":file.name}))
                }
                Ok(ClientFileOutcome::AlreadyExists) => Err(problem(
                    "local_file_exists",
                    "A file already exists at the requested path. It was left intact.",
                )),
                Ok(ClientFileOutcome::PermissionDenied) => Err(problem(
                    "local_file_permission_denied",
                    "The desktop operating system denied the save. Check the app's folder permission.",
                )),
                _ => Err(problem(
                    "local_file_unavailable",
                    "The desktop app could not save the file.",
                )),
            };
        }
        if !matches!(status.as_str(), "pending" | "consumed") {
            return Err(approvals::closed_problem(&status));
        }
        if expired {
            return Err(approvals::closed_problem("expired"));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

impl Store {
    pub(crate) async fn claim_client_file(
        &self,
        run: Uuid,
        id: Uuid,
    ) -> StoreResult<Option<ClientFileClaim>> {
        self.query(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some((action, expires)): Option<(String, i64)> = tx.query_row(
                "SELECT a.action, a.expires_at FROM action_approvals a JOIN runs r ON r.id = a.run_id
                 WHERE a.id = ?1 AND a.run_id = ?2 AND a.status = 'pending' AND a.expires_at > ?3
                 AND r.status = 'running' AND a.tool = ?4",
                params![id, run, Utc::now().timestamp_millis(), TOOL],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()? else { return Ok(None) };
            let Ok(ApprovalAction::ClientFileCreate { file }) = serde_json::from_str(&action)
            else { return Ok(None) };
            let lease = Uuid::new_v4();
            tx.execute("INSERT INTO client_file_claims (approval_id, lease) VALUES (?1, ?2)", params![id, lease])?;
            tx.execute("UPDATE action_approvals SET status = 'consumed' WHERE id = ?1", [id])?;
            tx.commit()?;
            Ok(Some(ClientFileClaim { lease, expires_at_ms: expires, file }))
        }).await
    }

    pub(crate) async fn report_client_file(
        &self,
        run: Uuid,
        id: Uuid,
        report: ClientFileReport,
    ) -> StoreResult<bool> {
        self.query(move |db| {
            let changed = db.execute(
                "UPDATE client_file_claims SET outcome = ?4
                 WHERE approval_id = ?1 AND lease = ?3 AND outcome IS NULL
                 AND EXISTS (SELECT 1 FROM action_approvals a JOIN runs r ON r.id = a.run_id
                 WHERE a.id = ?1 AND a.run_id = ?2 AND a.status = 'consumed' AND a.expires_at > ?5 AND r.status = 'running')",
                params![id, run, report.lease, report.outcome.as_str(), Utc::now().timestamp_millis()],
            )?;
            if changed == 1 {
                return Ok(true);
            }
            db.query_row("SELECT EXISTS(SELECT 1 FROM client_file_claims c JOIN action_approvals a ON a.id = c.approval_id
                WHERE a.id = ?1 AND a.run_id = ?2 AND c.lease = ?3 AND c.outcome = ?4)",
                params![id, run, report.lease, report.outcome.as_str()], |row| row.get(0))
        }).await
    }
}
