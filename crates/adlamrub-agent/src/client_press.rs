use std::time::Duration;

use adlamrub_contracts::{
    ApprovalAction, BleKind, ClientPressClaim, ClientPressOutcome, ClientPressReport,
    LocalBleDevice, Problem,
};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, types::Type};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::{ToolRequest, ToolSpec, problem},
    approvals,
    store::{Store, StoreResult},
    worker::store_failure,
};

pub(crate) const TOOL: &str = "request_client_cubetouch_press";

pub(crate) fn valid_device(device: &LocalBleDevice) -> bool {
    device.kind == BleKind::CubeTouch
        && !device.id.is_nil()
        && device.name == device.name.trim()
        && (1..=64).contains(&device.name.len())
        && device.name.chars().any(char::is_alphanumeric)
        && device
            .name
            .chars()
            .all(|c| c.is_alphanumeric() || " -_.'".contains(c))
}

pub(crate) fn spec(device: &LocalBleDevice) -> ToolSpec {
    ToolSpec {
        name: TOOL.into(),
        description: "Request exact approval for one press of the CubeTouch registered on the owner's connected desktop app. For a request to activate it, call this tool and wait for the app's report. Report a device acknowledgement only when confirmed.".into(),
        parameters: json!({
            "type": "object",
            "properties": {"name": {"type": "string", "enum": [device.name]}},
            "required": ["name"],
            "additionalProperties": false
        }),
    }
}

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS run_client_devices (
            run_id BLOB PRIMARY KEY REFERENCES runs(id), device TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS client_device_claims (
            approval_id BLOB PRIMARY KEY REFERENCES action_approvals(id),
            lease BLOB NOT NULL,
            outcome TEXT
        );",
    )
}

pub(crate) fn binding(db: &Connection, run: Uuid) -> rusqlite::Result<Option<LocalBleDevice>> {
    db.query_row(
        "SELECT device FROM run_client_devices WHERE run_id = ?1",
        [run],
        |row| {
            let data: String = row.get(0)?;
            serde_json::from_str(&data).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
            })
        },
    )
    .optional()
}

pub(crate) async fn request(store: &Store, request: ToolRequest<'_>) -> Result<Value, Problem> {
    let run = request.invocation.run_id;
    let (device, already_requested) = store
        .query(move |db| {
            let already_requested = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM action_approvals WHERE run_id = ?1 AND tool = ?2)",
                params![run, TOOL],
                |row| row.get::<_, bool>(0),
            )?;
            Ok((binding(db, run)?, already_requested))
        })
        .await
        .map_err(store_failure)?;
    if already_requested {
        return Err(problem(
            "client_press_already_requested",
            "This run can request only one local CubeTouch press.",
        ));
    }
    let device = device
        .filter(|device| {
            request.arguments.get("name").and_then(Value::as_str) == Some(device.name.as_str())
        })
        .ok_or_else(|| {
            problem(
                "client_device_unavailable",
                "The requested device is not attached to this run.",
            )
        })?;
    let (id, _) = approvals::record_pending(
        store,
        &request,
        ApprovalAction::ClientCubeTouchPress {
            device: device.clone(),
        },
    )
    .await?;
    loop {
        let (status, expired, report): (String, bool, Option<String>) = store
            .query(move |db| {
                db.query_row(
                    "SELECT a.status, a.expires_at <= ?2, c.outcome FROM action_approvals a
                    LEFT JOIN client_device_claims c ON c.approval_id = a.id WHERE a.id = ?1",
                    params![id, Utc::now().timestamp_millis()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await
            .map_err(store_failure)?;
        if let Some(report) = report {
            return match report.parse() {
                Ok(ClientPressOutcome::Acknowledged) => {
                    Ok(json!({"device": device.name, "status": "device_acknowledged"}))
                }
                _ => Err(problem(
                    "client_press_unconfirmed",
                    "The desktop app did not confirm that the device accepted the press.",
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
    pub(crate) async fn client_device(&self, run: Uuid) -> StoreResult<Option<LocalBleDevice>> {
        self.query(move |db| binding(db, run)).await
    }

    pub(crate) async fn claim_client_press(
        &self,
        run: Uuid,
        id: Uuid,
        reviewed: LocalBleDevice,
    ) -> StoreResult<Option<ClientPressClaim>> {
        self.query(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some((action, expires)): Option<(String, i64)> = tx.query_row(
                "SELECT a.action, a.expires_at FROM action_approvals a JOIN runs r ON r.id = a.run_id
                 WHERE a.id = ?1 AND a.run_id = ?2 AND a.status = 'pending' AND a.expires_at > ?3
                   AND r.status = 'running' AND a.tool = ?4",
                params![id, run, Utc::now().timestamp_millis(), TOOL],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()? else { return Ok(None) };
            let Ok(ApprovalAction::ClientCubeTouchPress { device }) = serde_json::from_str(&action)
            else { return Ok(None) };
            if device != reviewed || binding(&tx, run)?.as_ref() != Some(&device) {
                return Ok(None);
            }
            let lease = Uuid::new_v4();
            tx.execute("INSERT INTO client_device_claims (approval_id, lease) VALUES (?1, ?2)", params![id, lease])?;
            tx.execute("UPDATE action_approvals SET status = 'consumed' WHERE id = ?1", [id])?;
            tx.commit()?;
            Ok(Some(ClientPressClaim { lease, expires_at_ms: expires, device }))
        }).await
    }

    pub(crate) async fn report_client_press(
        &self,
        run: Uuid,
        id: Uuid,
        report: ClientPressReport,
    ) -> StoreResult<bool> {
        self.query(move |db| {
            let changed = db.execute(
                "UPDATE client_device_claims SET outcome = ?4
                 WHERE approval_id = ?1 AND lease = ?3 AND outcome IS NULL
                 AND EXISTS (SELECT 1 FROM action_approvals a JOIN runs r ON r.id = a.run_id
                 WHERE a.id = ?1 AND a.run_id = ?2 AND a.status = 'consumed' AND a.expires_at > ?5 AND r.status = 'running')",
                params![id, run, report.lease, report.outcome.as_str(), Utc::now().timestamp_millis()],
            )?;
            if changed == 1 {
                return Ok(true);
            }
            db.query_row("SELECT EXISTS(SELECT 1 FROM client_device_claims c JOIN action_approvals a ON a.id = c.approval_id
                WHERE a.id = ?1 AND a.run_id = ?2 AND c.lease = ?3 AND c.outcome = ?4)",
                params![id, run, report.lease, report.outcome.as_str()], |row| row.get(0))
        }).await
    }
}
