use std::{
    error::Error,
    path::Path,
    sync::{Arc, Mutex},
};

use burmalda_contracts::{CreateRun, CreateSession, Page, Problem, Run, RunStatus, Session};
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};
use uuid::Uuid;

type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

const RUN_FIELDS: &str =
    "id, session_id, input, channel, status, output, error_code, error_message,
     created_at, started_at, finished_at";

#[derive(Clone)]
pub struct Store(Arc<Mutex<Connection>>);

pub enum Submission<T> {
    Accepted(T),
    Conflict,
    MissingSession,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> StoreResult<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS sessions (
                seq INTEGER PRIMARY KEY,
                id BLOB NOT NULL UNIQUE, request_key TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS runs (
                seq INTEGER PRIMARY KEY,
                id BLOB NOT NULL UNIQUE, session_id BLOB NOT NULL REFERENCES sessions(id),
                request_key TEXT NOT NULL, input TEXT NOT NULL, channel TEXT NOT NULL,
                status TEXT NOT NULL, output TEXT, error_code TEXT, error_message TEXT,
                created_at TEXT NOT NULL, started_at TEXT, finished_at TEXT,
                UNIQUE (session_id, request_key)
             );
             CREATE INDEX IF NOT EXISTS runs_status ON runs(status);
             CREATE INDEX IF NOT EXISTS runs_session ON runs(session_id);",
        )?;
        db.execute(
            "UPDATE runs SET status = 'failed', error_code = 'interrupted',
                 error_message = 'The worker restarted during this run.', finished_at = ?1
             WHERE status IN ('running', 'cancelling')",
            [now()],
        )?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    async fn query<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> StoreResult<T> {
        let db = self.0.clone();
        tokio::task::spawn_blocking(move || -> StoreResult<T> {
            let mut guard = db.lock().map_err(|_| "database lock poisoned")?;
            Ok(operation(&mut guard)?)
        })
        .await?
    }

    pub async fn create_session(
        &self,
        key: String,
        data: CreateSession,
    ) -> StoreResult<Submission<Session>> {
        self.query(move |db| {
            let session = Session {
                id: Uuid::new_v4(),
                title: data.title,
                created_at: now(),
            };
            db.execute(
                "INSERT INTO sessions (id, request_key, title, created_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (request_key) DO NOTHING",
                params![session.id, key, session.title, session.created_at],
            )?;
            let saved = db.query_row(
                "SELECT id, title, created_at FROM sessions WHERE request_key = ?1",
                [key],
                session_row,
            )?;
            Ok(if session.title == saved.title {
                Submission::Accepted(saved)
            } else {
                Submission::Conflict
            })
        })
        .await
    }

    pub async fn session(&self, id: Uuid) -> StoreResult<Option<Session>> {
        self.query(move |db| {
            db.query_row(
                "SELECT id, title, created_at FROM sessions WHERE id = ?1",
                [id],
                session_row,
            )
            .optional()
        })
        .await
    }

    pub async fn sessions(&self, cursor: i64, limit: u16) -> StoreResult<Page<Session>> {
        self.query(move |db| {
            let mut statement = db.prepare(
                "SELECT id, title, created_at, rowid FROM sessions WHERE rowid > ?1 ORDER BY rowid LIMIT ?2",
            )?;
            let rows = statement.query_map(params![cursor, i64::from(limit) + 1], |row| Ok((session_row(row)?, row.get(3)?)))?;
            page(rows, limit)
        }).await
    }

    pub async fn enqueue(
        &self,
        session_id: Uuid,
        key: String,
        data: CreateRun,
    ) -> StoreResult<Submission<Run>> {
        self.query(move |db| {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                [session_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(Submission::MissingSession);
            }
            db.execute(
                "INSERT INTO runs (id, session_id, request_key, input, channel, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6)
                 ON CONFLICT (session_id, request_key) DO NOTHING",
                params![
                    Uuid::new_v4(),
                    session_id,
                    key,
                    data.input,
                    data.channel.as_str(),
                    now()
                ],
            )?;
            let saved = db.query_row(
                &format!(
                    "SELECT {RUN_FIELDS} FROM runs WHERE session_id = ?1 AND request_key = ?2"
                ),
                params![session_id, key],
                run_row,
            )?;
            Ok(
                if data.input == saved.input && data.channel == saved.channel {
                    Submission::Accepted(saved)
                } else {
                    Submission::Conflict
                },
            )
        })
        .await
    }

    pub async fn run(&self, id: Uuid) -> StoreResult<Option<Run>> {
        self.query(move |db| by_id(db, id)).await
    }

    pub async fn runs(&self, session_id: Uuid, cursor: i64, limit: u16) -> StoreResult<Page<Run>> {
        self.query(move |db| {
            let mut statement = db.prepare(&format!(
                "SELECT {RUN_FIELDS}, rowid FROM runs
                 WHERE session_id = ?1 AND rowid > ?2 ORDER BY rowid LIMIT ?3"
            ))?;
            let rows = statement
                .query_map(params![session_id, cursor, i64::from(limit) + 1], |row| {
                    Ok((run_row(row)?, row.get(11)?))
                })?;
            page(rows, limit)
        })
        .await
    }

    pub async fn cancel(&self, id: Uuid) -> StoreResult<Option<Run>> {
        self.query(move |db| {
            db.execute(
                "UPDATE runs SET status = CASE status WHEN 'queued' THEN 'cancelled' ELSE 'cancelling' END,
                     finished_at = CASE status WHEN 'queued' THEN ?2 ELSE NULL END
                 WHERE id = ?1 AND status IN ('queued', 'running')",
                params![id, now()],
            )?;
            by_id(db, id)
        }).await
    }

    pub async fn claim(&self) -> StoreResult<Option<Run>> {
        self.query(move |db| {
            db.query_row(
                &format!("UPDATE runs SET status = 'running', started_at = ?1
                  WHERE rowid = (SELECT rowid FROM runs WHERE status = 'queued' ORDER BY rowid LIMIT 1)
                  RETURNING {RUN_FIELDS}"),
                [now()], run_row,
            ).optional()
        }).await
    }

    pub async fn should_cancel(&self, id: Uuid) -> StoreResult<bool> {
        self.query(move |db| {
            db.query_row(
                "SELECT status = 'cancelling' FROM runs WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn history(&self, run: &Run) -> StoreResult<Vec<(String, String)>> {
        let (id, session_id) = (run.id, run.session_id);
        self.query(move |db| {
            let mut statement = db.prepare(
                "SELECT input, output FROM runs WHERE session_id = ?1 AND status = 'succeeded'
                 AND rowid < (SELECT rowid FROM runs WHERE id = ?2) ORDER BY rowid DESC LIMIT 50",
            )?;
            let mut turns = statement
                .query_map(params![session_id, id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            turns.reverse();
            Ok(turns)
        })
        .await
    }

    pub async fn finish(
        &self,
        id: Uuid,
        result: Result<String, Problem>,
    ) -> StoreResult<RunStatus> {
        let (status, output, code, message) = match result {
            Ok(output) => ("succeeded", Some(output), None, None),
            Err(error) => ("failed", None, Some(error.code), Some(error.message)),
        };
        self.query(move |db| {
            db.query_row(
                "UPDATE runs SET
                    status = CASE status WHEN 'cancelling' THEN 'cancelled' ELSE ?2 END,
                    output = CASE status WHEN 'cancelling' THEN NULL ELSE ?3 END,
                    error_code = CASE status WHEN 'cancelling' THEN NULL ELSE ?4 END,
                    error_message = CASE status WHEN 'cancelling' THEN NULL ELSE ?5 END,
                    finished_at = ?6
                 WHERE id = ?1 AND status IN ('running', 'cancelling') RETURNING status",
                params![id, status, output, code, message, now()],
                |row| enum_field(row, 0),
            )
        })
        .await
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn by_id(db: &Connection, id: Uuid) -> rusqlite::Result<Option<Run>> {
    db.query_row(
        &format!("SELECT {RUN_FIELDS} FROM runs WHERE id = ?1"),
        [id],
        run_row,
    )
    .optional()
}

fn session_row(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get(0)?,
        title: row.get(1)?,
        created_at: row.get(2)?,
    })
}

fn run_row(row: &Row<'_>) -> rusqlite::Result<Run> {
    let error = match row.get::<_, Option<String>>(6)? {
        Some(code) => Some(Problem {
            code,
            message: row.get(7)?,
        }),
        None => None,
    };
    Ok(Run {
        id: row.get(0)?,
        session_id: row.get(1)?,
        input: row.get(2)?,
        channel: enum_field(row, 3)?,
        status: enum_field(row, 4)?,
        output: row.get(5)?,
        error,
        created_at: row.get(8)?,
        started_at: row.get(9)?,
        finished_at: row.get(10)?,
    })
}

fn enum_field<T: std::str::FromStr>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    let value: String = row.get(column)?;
    value.parse().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, "invalid enum value".into())
    })
}

fn page<T>(
    rows: impl Iterator<Item = rusqlite::Result<(T, i64)>>,
    limit: u16,
) -> rusqlite::Result<Page<T>> {
    let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let next_cursor = if entries.len() > usize::from(limit) {
        entries.pop();
        entries.last().map(|(_, rowid)| rowid.to_string())
    } else {
        None
    };
    Ok(Page {
        items: entries.into_iter().map(|(item, _)| item).collect(),
        next_cursor,
    })
}
