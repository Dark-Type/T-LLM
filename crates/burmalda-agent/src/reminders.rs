use std::time::Duration;

use burmalda_contracts::{ApprovalAction, Problem, ReminderDestination};
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::{Client, Url};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    agent::problem,
    store::{Store, StoreResult},
    transport,
    worker::store_failure,
};

const MAX_ATTEMPTS: u32 = 6;
const DELIVERY_LEASE_MS: i64 = 30_000;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(12);

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS reminders (
            id BLOB PRIMARY KEY NOT NULL,
            run_id BLOB NOT NULL REFERENCES runs(id),
            due_at INTEGER NOT NULL, next_attempt INTEGER NOT NULL,
            message TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'pending'
              CHECK(status IN ('pending','sending','sent','failed')),
            lease_until INTEGER, delivered_at INTEGER,
            telegram_message_id INTEGER, last_error TEXT,
            UNIQUE(run_id, due_at, message)
         );
         CREATE TABLE IF NOT EXISTS reminder_destinations (
            reminder_id BLOB PRIMARY KEY REFERENCES reminders(id),
            destination TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS reminders_pending ON reminders(next_attempt)
            WHERE status = 'pending';
         CREATE INDEX IF NOT EXISTS reminders_sending ON reminders(lease_until)
            WHERE status = 'sending';",
    )
}

pub(crate) struct Scheduler {
    store: Store,
    telegram: Client,
    delivery_url: Url,
    owner: i64,
    destination: ReminderDestination,
    wake: Notify,
}

struct Delivery {
    id: Uuid,
    attempts: u32,
    message: String,
    destination: Option<String>,
}

enum SendOutcome {
    Sent(i64),
    Retry {
        code: &'static str,
        delay: Option<i64>,
    },
    Failed(&'static str),
}

impl Scheduler {
    pub(crate) fn new(
        store: Store,
        telegram: Client,
        origin: Url,
        token: &str,
        owner: i64,
    ) -> Result<Self, &'static str> {
        let (id, secret) = token.split_once(':').ok_or("invalid Telegram bot token")?;
        if owner <= 0
            || id.is_empty()
            || !id.bytes().all(|ch| ch.is_ascii_digit())
            || secret.is_empty()
            || !secret
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
        {
            return Err("invalid Telegram bot token or owner ID");
        }
        let delivery_url = origin
            .join(&format!("./bot{token}/sendMessage"))
            .map_err(|_| "invalid Telegram delivery endpoint")?;
        Ok(Self {
            store,
            telegram,
            delivery_url,
            owner,
            destination: ReminderDestination {
                telegram_chat_id: owner.to_string(),
                telegram_bot_id: id.into(),
                provider_base: origin.as_str().into(),
            },
            wake: Notify::new(),
        })
    }

    pub(crate) async fn schedule(
        &self,
        run: Uuid,
        due: DateTime<Utc>,
        message: String,
    ) -> Result<Value, Problem> {
        let message = validate(due, &message)?.to_owned();
        let due_ms = due.timestamp_millis();
        let destination =
            serde_json::to_string(&self.destination).expect("reminder destination serializes");
        let (id, status): (Uuid, String) = self.store.query(move |db| {
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO reminders(id, run_id, due_at, next_attempt, message)
                 VALUES (?1, ?2, ?3, ?3, ?4) ON CONFLICT(run_id, due_at, message) DO NOTHING",
                params![Uuid::new_v4(), run, due_ms, message],
            )?;
            let (id, status): (Uuid, String) = tx.query_row(
                "SELECT id, status FROM reminders WHERE run_id = ?1 AND due_at = ?2 AND message = ?3",
                params![run, due_ms, message],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            tx.execute("INSERT INTO reminder_destinations (reminder_id, destination) VALUES (?1, ?2)
                        ON CONFLICT(reminder_id) DO NOTHING", params![id, destination])?;
            tx.commit()?;
            Ok((id, status))
        }).await.map_err(store_failure)?;
        self.wake.notify_one();
        Ok(
            json!({"id":id,"due_at":due.to_rfc3339_opts(SecondsFormat::Millis, true),"status":status}),
        )
    }

    pub(crate) fn preview(
        &self,
        due: DateTime<Utc>,
        message: &str,
    ) -> Result<ApprovalAction, Problem> {
        let message = validate(due, message)?;
        Ok(ApprovalAction::Reminder {
            due_at: due.to_rfc3339_opts(SecondsFormat::Millis, true),
            message: delivery_text(message),
            destination: self.destination.clone(),
        })
    }

    pub(crate) async fn run(&self) -> StoreResult<()> {
        let destination = serde_json::to_string(&self.destination)?;
        loop {
            let now = now_ms();
            if let Some(delivery) = self.claim(now).await? {
                let outcome = match delivery.destination.as_deref() {
                    Some(approved) if approved == destination => {
                        self.deliver(&delivery.message).await
                    }
                    Some(_) => SendOutcome::Failed("reminder_destination_changed"),
                    None => SendOutcome::Failed("reminder_destination_unverified"),
                };
                self.finish(delivery, outcome).await?;
            } else {
                let deadline = self.store.query(|db| db.query_row(
                    "SELECT MIN(CASE WHEN status = 'pending' THEN next_attempt ELSE lease_until END)
                     FROM reminders WHERE status IN ('pending','sending')", [], |row| row.get::<_, Option<i64>>(0)
                )).await?;
                let wait_ms = deadline.map_or(30_000, |due| (due - now_ms()).clamp(1, 30_000));
                tokio::select! {
                    _ = self.wake.notified() => {},
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms as u64)) => {},
                }
            }
        }
    }

    async fn claim(&self, now: i64) -> StoreResult<Option<Delivery>> {
        self.store.query(move |db| {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE reminders SET status = 'failed', lease_until = NULL, last_error = 'lease_expired'
                 WHERE status = 'sending' AND lease_until <= ?1 AND attempts >= ?2",
                params![now, MAX_ATTEMPTS],
            )?;
            let delivery = tx.query_row(
                "UPDATE reminders SET status = 'sending', attempts = attempts + 1, lease_until = ?2
                 WHERE id = (SELECT id FROM reminders
                   WHERE (status = 'pending' AND next_attempt <= ?1)
                      OR (status = 'sending' AND lease_until <= ?1)
                   ORDER BY next_attempt, id LIMIT 1)
                 RETURNING id, attempts, message,
                    (SELECT destination FROM reminder_destinations WHERE reminder_id = reminders.id)",
                params![now, now + DELIVERY_LEASE_MS],
                read_delivery,
            ).optional()?;
            tx.commit()?;
            Ok(delivery)
        }).await
    }

    async fn deliver(&self, message: &str) -> SendOutcome {
        let response = self
            .telegram
            .post(self.delivery_url.clone())
            .timeout(DELIVERY_TIMEOUT)
            .json(&json!({"chat_id":self.owner, "text":delivery_text(message),
                "link_preview_options":{"is_disabled": true}}))
            .send()
            .await;
        let Ok(response) = response else {
            return SendOutcome::Retry {
                code: "telegram_unavailable",
                delay: None,
            };
        };
        let status = response.status();
        let body = transport::body_json(response, 64 * 1024)
            .await
            .unwrap_or(Value::Null);
        let code = body["error_code"]
            .as_u64()
            .unwrap_or(u64::from(status.as_u16()));
        if status.is_success()
            && body["ok"] == true
            && let Some(message_id) = body["result"]["message_id"].as_i64()
        {
            SendOutcome::Sent(message_id)
        } else if code == 429 {
            SendOutcome::Retry {
                code: "telegram_rate_limited",
                delay: body["parameters"]["retry_after"]
                    .as_i64()
                    .map(|seconds| seconds.clamp(1, 86_400)),
            }
        } else if code == 408 || code >= 500 || status.is_success() && body["ok"] != false {
            SendOutcome::Retry {
                code: "telegram_unavailable",
                delay: None,
            }
        } else {
            SendOutcome::Failed("telegram_rejected")
        }
    }

    async fn finish(&self, delivery: Delivery, outcome: SendOutcome) -> StoreResult<()> {
        let now = now_ms();
        let (status, next, telegram_id, sent_at, error) = match outcome {
            SendOutcome::Sent(id) => ("sent", now, Some(id), Some(now), None),
            SendOutcome::Retry { code, delay } if delivery.attempts < MAX_ATTEMPTS => {
                let seconds =
                    delay.unwrap_or_else(|| 5 * (1_i64 << delivery.attempts.saturating_sub(1)));
                ("pending", now + seconds * 1000, None, None, Some(code))
            }
            SendOutcome::Retry { code, .. } | SendOutcome::Failed(code) => {
                ("failed", now, None, None, Some(code))
            }
        };
        let id = delivery.id;
        let attempts = delivery.attempts;
        self.store.query(move |db| {
            db.execute(
                "UPDATE reminders SET status=?3, next_attempt=?4, telegram_message_id=?5, delivered_at=?6,
                       last_error=?7, lease_until=NULL
                 WHERE id=?1 AND attempts=?2 AND status='sending'",
                params![id, attempts, status, next, telegram_id, sent_at, error],
            )?;
            Ok(())
        }).await?;
        tracing::info!(reminder_id = %id, status, attempts, error_code = error, "reminder delivery attempt finished");
        Ok(())
    }
}

fn read_delivery(row: &Row<'_>) -> rusqlite::Result<Delivery> {
    Ok(Delivery {
        id: row.get(0)?,
        attempts: row.get(1)?,
        message: row.get(2)?,
        destination: row.get(3)?,
    })
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn delivery_text(message: &str) -> String {
    format!("adlamrub · Reminder\n{message}")
}

fn validate(due: DateTime<Utc>, message: &str) -> Result<&str, Problem> {
    let message = message.trim();
    if message.is_empty() || message.len() > 1000 {
        return Err(problem(
            "invalid_tool_arguments",
            "Use a reminder message of up to 1,000 UTF-8 bytes.",
        ));
    }
    if due.timestamp_millis() <= now_ms() {
        return Err(problem(
            "invalid_reminder_time",
            "Schedule the reminder for a future date and time.",
        ));
    }
    Ok(message)
}
