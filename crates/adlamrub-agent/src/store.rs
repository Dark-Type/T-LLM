use std::{
    error::Error,
    path::Path,
    sync::{Arc, Mutex},
};

use adlamrub_contracts::{
    Channel, ControlSelection, ControlSession, CreateRun, CreateSession, LocalBleDevice, Page,
    Problem, Run, RunStatus, Session, ToolAccess,
};
use chrono::{SecondsFormat, Utc};
use opentelemetry::KeyValue;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params, types::Type,
};
use uuid::Uuid;

use crate::{
    agent::Message,
    computer::{ComputerAdapter, ControlBroker},
};

pub(crate) type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

const RUN_FIELDS: &str =
    "id, session_id, input, channel, status, output, error_code, error_message,
     created_at, started_at, finished_at";
const QUEUE_LIMIT: u32 = 64;

#[cfg(unix)]
fn private_database_files(path: &Path) -> std::io::Result<()> {
    use std::{
        fs::{self, OpenOptions},
        io::{Error, ErrorKind},
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        path::PathBuf,
    };

    let invalid = || {
        Error::new(
            ErrorKind::InvalidInput,
            "Use a regular, private SQLite database and sidecars in a trusted directory.",
        )
    };
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file_path = path.as_os_str().to_owned();
        file_path.push(suffix);
        let file_path = PathBuf::from(file_path);
        let metadata = match fs::symlink_metadata(&file_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound && !suffix.is_empty() => continue,
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(invalid());
        }
        if metadata.mode() & 0o077 != 0 {
            let file = fs::File::open(file_path)?;
            let opened = file.metadata()?;
            if opened.ino() != metadata.ino()
                || opened.dev() != metadata.dev()
                || opened.nlink() != 1
            {
                return Err(invalid());
            }
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

fn tool_access(db: &Connection, id: Uuid) -> rusqlite::Result<ToolAccess> {
    db.query_row(
        "SELECT scopes FROM run_tool_access WHERE run_id = ?1",
        [id],
        |row| row.get::<_, u16>(0).map(ToolAccess::from_bits),
    )
    .optional()
    .map(Option::unwrap_or_default)
}

fn control_binding(db: &Connection, run: Uuid) -> rusqlite::Result<Option<ControlSession>> {
    db.query_row(
        "SELECT session FROM run_control_sessions WHERE run_id = ?1",
        [run],
        |row| {
            let session: String = row.get(0)?;
            serde_json::from_str(&session).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
            })
        },
    )
    .optional()
}

fn replay_submission(
    db: &Connection,
    session_id: Uuid,
    key: &str,
    data: &CreateRun,
    access: ToolAccess,
    selection: Option<ControlSelection>,
    client_device: Option<&LocalBleDevice>,
) -> rusqlite::Result<Option<Submission<Run>>> {
    let saved = db
        .query_row(
            &format!("SELECT {RUN_FIELDS} FROM runs WHERE session_id = ?1 AND request_key = ?2"),
            params![session_id, key],
            run_row,
        )
        .optional()?;
    let Some(saved) = saved else {
        return Ok(None);
    };
    let result = if data.input == saved.input
        && data.channel == saved.channel
        && access == tool_access(db, saved.id)?
        && selection == control_binding(db, saved.id)?.map(|session| session.target.selection)
        && client_device == crate::client_press::binding(db, saved.id)?.as_ref()
    {
        Submission::Accepted(saved)
    } else {
        Submission::Conflict
    };
    Ok(Some(result))
}

#[derive(Clone)]
pub struct Store(Arc<Mutex<Connection>>, ControlBroker);

pub(crate) struct Turn {
    pub seq: i64,
    pub messages: Vec<Message>,
}

#[derive(Default)]
pub(crate) struct Summary {
    pub through: i64,
    pub text: String,
}

pub(crate) struct MemorySource {
    pub id: Uuid,
    pub text: String,
}

pub enum Submission<T> {
    Accepted(T),
    Conflict,
    MissingSession,
    QueueFull,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> StoreResult<Self> {
        let path = path.as_ref();
        #[cfg(unix)]
        let disk_path = if path == Path::new(":memory:") || path.as_os_str().is_empty() {
            None
        } else {
            // SQLite's NOFOLLOW also rejects symlinked ancestors, including macOS /var.
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let name = path.file_name().ok_or("Expected a database filename.")?;
            let path = parent.canonicalize()?.join(name);
            private_database_files(&path)?;
            Some(path)
        };
        #[cfg(unix)]
        let path = disk_path.as_deref().unwrap_or(path);
        let flags = OpenFlags::default() & !OpenFlags::SQLITE_OPEN_URI;
        let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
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
             CREATE INDEX IF NOT EXISTS runs_session ON runs(session_id);
             CREATE TABLE IF NOT EXISTS run_tool_access (
                run_id BLOB PRIMARY KEY REFERENCES runs(id), scopes INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS run_control_sessions (
                run_id BLOB PRIMARY KEY REFERENCES runs(id), session TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS run_tool_rounds (
                run_id BLOB NOT NULL REFERENCES runs(id), round INTEGER NOT NULL,
                messages TEXT NOT NULL, PRIMARY KEY (run_id, round)
             );
             CREATE TABLE IF NOT EXISTS session_summaries (
                session_id BLOB PRIMARY KEY REFERENCES sessions(id),
                through_seq INTEGER NOT NULL, text TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS memory_vectors (
                run_id BLOB NOT NULL REFERENCES runs(id), model_id TEXT NOT NULL,
                vector BLOB NOT NULL, PRIMARY KEY (model_id, run_id)
             );",
        )?;
        crate::reminders::init(&db)?;
        crate::approvals::init(&db)?;
        crate::client_press::init(&db)?;
        db.execute(
            "UPDATE runs SET status = 'failed', error_code = 'interrupted',
                 error_message = 'The worker restarted during this run.', finished_at = ?1
             WHERE status IN ('running', 'cancelling')",
            [now()],
        )?;
        db.execute(
            "UPDATE action_approvals SET status = 'voided' WHERE status IN ('pending', 'approved')",
            [],
        )?;
        Ok(Self(Arc::new(Mutex::new(db)), ControlBroker::default()))
    }

    pub fn with_computer_adapter(mut self, adapter: Arc<dyn ComputerAdapter>) -> Self {
        self.1 = ControlBroker::new(adapter);
        self
    }

    pub(crate) fn control(&self) -> &ControlBroker {
        &self.1
    }

    pub(crate) async fn control_binding(&self, run: Uuid) -> StoreResult<Option<ControlSession>> {
        self.query(move |db| control_binding(db, run)).await
    }

    pub(crate) async fn query<T: Send + 'static>(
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
        self.enqueue_with_access(session_id, key, data, ToolAccess::default())
            .await
    }

    pub async fn enqueue_with_access(
        &self,
        session_id: Uuid,
        key: String,
        data: CreateRun,
        access: ToolAccess,
    ) -> StoreResult<Submission<Run>> {
        self.enqueue_bound(session_id, key, data, access, None, None)
            .await
    }

    pub(crate) async fn enqueue_bound(
        &self,
        session_id: Uuid,
        key: String,
        data: CreateRun,
        access: ToolAccess,
        control: Option<ControlSession>,
        client_device: Option<LocalBleDevice>,
    ) -> StoreResult<Submission<Run>> {
        let selection = control.as_ref().map(|session| session.target.selection);
        self.query(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                [session_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(Submission::MissingSession);
            }
            if let Some(saved) = replay_submission(
                &tx,
                session_id,
                &key,
                &data,
                access,
                selection,
                client_device.as_ref(),
            )? {
                return Ok(saved);
            }
            let queued: u32 = tx.query_row(
                "SELECT count(*) FROM runs WHERE status = 'queued'",
                [],
                |row| row.get(0),
            )?;
            if queued >= QUEUE_LIMIT {
                return Ok(Submission::QueueFull);
            }
            let id = control
                .as_ref()
                .map_or_else(Uuid::new_v4, |session| session.run_id);
            let saved = tx.query_row(
                &format!(
                "INSERT INTO runs (id, session_id, request_key, input, channel, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6) RETURNING {RUN_FIELDS}"
                ),
                params![
                    id,
                    session_id,
                    key,
                    data.input,
                    data.channel.as_str(),
                    now()
                ],
                run_row,
            )?;
            if access != ToolAccess::default() {
                tx.execute(
                    "INSERT INTO run_tool_access (run_id, scopes) VALUES (?1, ?2)",
                    params![id, access.bits()],
                )?;
            }
            if let Some(session) = control {
                let session = serde_json::to_string(&session)
                    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
                tx.execute(
                    "INSERT INTO run_control_sessions (run_id, session) VALUES (?1, ?2)",
                    params![id, session],
                )?;
            }
            if let Some(device) = client_device {
                let device = serde_json::to_string(&device)
                    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
                tx.execute(
                    "INSERT INTO run_client_devices (run_id, device) VALUES (?1, ?2)",
                    params![id, device],
                )?;
            }
            tx.commit()?;
            Ok(Submission::Accepted(saved))
        })
        .await
    }

    pub(crate) async fn replay_computer_submission(
        &self,
        session_id: Uuid,
        key: String,
        data: CreateRun,
        selection: ControlSelection,
    ) -> StoreResult<Option<Submission<Run>>> {
        self.query(move |db| {
            replay_submission(
                db,
                session_id,
                &key,
                &data,
                ToolAccess::default(),
                Some(selection),
                None,
            )
        })
        .await
    }

    pub(crate) async fn tool_access(&self, id: Uuid) -> StoreResult<ToolAccess> {
        self.query(move |db| tool_access(db, id)).await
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
        self.control().cancel(id);
        let (run, changed) = self.query(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE runs SET status = CASE status WHEN 'queued' THEN 'cancelled' ELSE 'cancelling' END,
                     finished_at = CASE status WHEN 'queued' THEN ?2 ELSE NULL END
                 WHERE id = ?1 AND status IN ('queued', 'running')",
                params![id, now()],
            )?;
            if changed != 0 { crate::approvals::invalidate(&tx, id)?; }
            let run = by_id(&tx, id)?;
            tx.commit()?;
            Ok((run, changed != 0))
        }).await?;
        if changed {
            self.control().stop(id).await;
        }
        if changed
            && let Some(run) = &run
            && run.status == RunStatus::Cancelled
            && run.started_at.is_none()
        {
            let trace = crate::telemetry::start_run(run);
            trace.attribute(KeyValue::new("adlamrub.run.status", "cancelled"));
            trace.finish(Some("cancelled"));
        }
        Ok(run)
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
        if self
            .control()
            .get(id)
            .is_some_and(|lease| lease.cancel_requested())
        {
            return Ok(true);
        }
        self.query(move |db| {
            db.query_row(
                "SELECT status = 'cancelling' FROM runs WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
        })
        .await
    }

    pub(crate) async fn summary(&self, session_id: Uuid) -> StoreResult<Summary> {
        self.query(move |db| {
            Ok(db
                .query_row(
                    "SELECT through_seq, text FROM session_summaries WHERE session_id = ?1",
                    [session_id],
                    |row| {
                        Ok(Summary {
                            through: row.get(0)?,
                            text: row.get(1)?,
                        })
                    },
                )
                .optional()?
                .unwrap_or_default())
        })
        .await
    }

    pub(crate) async fn save_summary(
        &self,
        session_id: Uuid,
        summary: &Summary,
    ) -> StoreResult<()> {
        let (through, text) = (summary.through, summary.text.clone());
        self.query(move |db| {
            db.execute(
                "INSERT INTO session_summaries VALUES (?1, ?2, ?3)
                 ON CONFLICT (session_id) DO UPDATE SET through_seq = ?2, text = ?3
                 WHERE session_summaries.through_seq < ?2",
                params![session_id, through, text],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn recent_turns(
        &self,
        run: &Run,
        after: i64,
        limit: i64,
    ) -> StoreResult<Vec<Turn>> {
        let (id, session_id) = (run.id, run.session_id);
        self.query(move |db| {
            let mut turns = read_turns(db,
                "SELECT seq, id, input, output FROM runs WHERE session_id = ?1 AND status = 'succeeded'
                 AND seq > ?2 AND seq < (SELECT seq FROM runs WHERE id = ?3) ORDER BY seq DESC LIMIT ?4",
                params![session_id, after, id, limit],
            )?;
            turns.reverse();
            Ok(turns)
        }).await
    }

    pub(crate) async fn older_turns(
        &self,
        session_id: Uuid,
        after: i64,
        through: i64,
    ) -> StoreResult<Vec<Turn>> {
        self.query(move |db| {
            read_turns(db,
            "SELECT seq, id, input, output FROM runs WHERE session_id = ?1 AND status = 'succeeded'
             AND seq > ?2 AND seq <= ?3 ORDER BY seq LIMIT 8",
            params![session_id, after, through],
        )
        })
        .await
    }

    pub(crate) async fn save_tool_round(
        &self,
        id: Uuid,
        round: usize,
        messages: &[Message],
    ) -> StoreResult<()> {
        let messages = serde_json::to_string(messages)?;
        self.query(move |db| {
            db.execute(
                "INSERT INTO run_tool_rounds VALUES (?1, ?2, ?3)
                 ON CONFLICT (run_id, round) DO UPDATE SET messages = excluded.messages",
                params![id, round as i64, messages],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn memory_sources(
        &self,
        run: &Run,
        through: i64,
        model: &str,
    ) -> StoreResult<(Vec<MemorySource>, bool)> {
        let (id, session, model) = (run.id, run.session_id, model.to_owned());
        let across_sessions = run.channel != Channel::Telegram;
        self.query(move |db| {
            let mut statement = db.prepare(
                "SELECT r.id, r.input, v.run_id IS NOT NULL FROM runs r
                 LEFT JOIN memory_vectors v ON v.run_id = r.id AND v.model_id = ?4
                 WHERE r.status = 'succeeded' AND r.seq < (SELECT seq FROM runs WHERE id = ?1)
                   AND ((r.session_id = ?2 AND r.seq <= ?3) OR (r.session_id != ?2 AND ?5))
                 ORDER BY v.run_id IS NOT NULL, r.seq DESC LIMIT 9",
            )?;
            let rows = statement.query_map(
                params![id, session, through, model, across_sessions],
                |row| {
                    Ok((
                        MemorySource {
                            id: row.get(0)?,
                            text: row.get(1)?,
                        },
                        row.get::<_, bool>(2)?,
                    ))
                },
            )?;
            let mut sources = Vec::new();
            let mut any = false;
            for row in rows {
                let (source, indexed) = row?;
                any = true;
                if !indexed && sources.len() < 8 {
                    sources.push(source);
                }
            }
            Ok((sources, any))
        })
        .await
    }

    pub(crate) async fn save_vectors(
        &self,
        model: &str,
        vectors: Vec<(Uuid, Vec<f32>)>,
    ) -> StoreResult<()> {
        let model = model.to_owned();
        self.query(move |db| {
            let tx = db.transaction()?;
            for (id, values) in vectors {
                let bytes: Vec<_> = values.into_iter().flat_map(f32::to_le_bytes).collect();
                tx.execute(
                    "INSERT OR IGNORE INTO memory_vectors VALUES (?1, ?2, ?3)",
                    params![id, model, bytes],
                )?;
            }
            tx.commit()
        })
        .await
    }

    pub(crate) async fn recall(
        &self,
        run: &Run,
        through: i64,
        model: &str,
        query: Vec<f32>,
    ) -> StoreResult<Vec<String>> {
        let (id, session, model) = (run.id, run.session_id, model.to_owned());
        let across_sessions = run.channel != Channel::Telegram;
        self.query(move |db| {
            let mut statement = db.prepare(
                "SELECT v.vector, r.input FROM memory_vectors v JOIN runs r ON r.id = v.run_id
                 WHERE v.model_id = ?4 AND r.seq < (SELECT seq FROM runs WHERE id = ?1)
                   AND ((r.session_id = ?2 AND r.seq <= ?3) OR (r.session_id != ?2 AND ?5))",
            )?;
            let mut rows =
                statement.query(params![id, session, through, model, across_sessions])?;
            let query_norm = query
                .iter()
                .map(|&value| f64::from(value).powi(2))
                .sum::<f64>()
                .sqrt();
            let mut best: Vec<(f64, String)> = Vec::new();
            while let Some(row) = rows.next()? {
                let bytes: Vec<u8> = row.get(0)?;
                if bytes.len() != query.len() * 4 {
                    continue;
                }
                let (dot, norm) = bytes.as_chunks::<4>().0.iter().zip(&query).fold(
                    (0.0, 0.0),
                    |(dot, norm), (bytes, &q)| {
                        let value = f64::from(f32::from_le_bytes(*bytes));
                        (dot + value * f64::from(q), norm + value * value)
                    },
                );
                let score = dot / (query_norm * norm.sqrt());
                if score.is_finite() && score >= 0.35 {
                    let rank = best.partition_point(|(previous, _)| *previous >= score);
                    if rank < 3 {
                        best.insert(rank, (score, row.get(1)?));
                        best.truncate(3);
                    }
                }
            }
            Ok(best.into_iter().map(|(_, text)| text).collect())
        })
        .await
    }

    pub async fn finish(
        &self,
        id: Uuid,
        result: Result<String, Problem>,
    ) -> StoreResult<RunStatus> {
        let control = self.control().get(id);
        let (status, output, code, message) = match result {
            Ok(output) => ("succeeded", Some(output), None, None),
            Err(error) => ("failed", None, Some(error.code), Some(error.message)),
        };
        self.query(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (status, output, code, message) =
                if control.is_some_and(|lease| lease.cancel_requested()) {
                    ("cancelled", None, None, None)
                } else {
                    (status, output, code, message)
                };
            let status = tx.query_row(
                "UPDATE runs SET
                    status = CASE status WHEN 'cancelling' THEN 'cancelled' ELSE ?2 END,
                    output = CASE status WHEN 'cancelling' THEN NULL ELSE ?3 END,
                    error_code = CASE status WHEN 'cancelling' THEN NULL ELSE ?4 END,
                    error_message = CASE status WHEN 'cancelling' THEN NULL ELSE ?5 END,
                    finished_at = ?6
                 WHERE id = ?1 AND status IN ('running', 'cancelling') RETURNING status",
                params![id, status, output, code, message, now()],
                |row| enum_field(row, 0),
            )?;
            crate::approvals::invalidate(&tx, id)?;
            tx.commit()?;
            Ok(status)
        })
        .await
    }
}

fn read_turns(
    db: &Connection,
    sql: &str,
    parameters: impl rusqlite::Params,
) -> rusqlite::Result<Vec<Turn>> {
    let mut statement = db.prepare(sql)?;
    let mut rounds =
        db.prepare("SELECT messages FROM run_tool_rounds WHERE run_id = ?1 ORDER BY round")?;
    statement
        .query_map(parameters, |row| {
            let id: Uuid = row.get(1)?;
            let mut messages = vec![Message::User {
                content: row.get(2)?,
            }];
            let mut rows = rounds.query([id])?;
            while let Some(round) = rows.next()? {
                let text: String = round.get(0)?;
                let group: Vec<Message> = serde_json::from_str(&text).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
                })?;
                messages.extend(group);
            }
            messages.push(Message::Assistant {
                content: Some(row.get(3)?),
                tool_calls: vec![],
            });
            Ok(Turn {
                seq: row.get(0)?,
                messages,
            })
        })?
        .collect()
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
