//! Opencode session storage layer (SQLite).
//!
//! Opencode 1.x stores all session state in a single SQLite database at
//! `<opencode_home>/opencode.db`. Older releases used a file tree under
//! `<opencode_home>/storage/{session,message,part}/...`; ccs no longer reads
//! that legacy layout.
//!
//! 1.x database schema (relevant subset):
//!
//! ```sql
//! CREATE TABLE session (
//!     id, project_id, slug, directory, title,
//!     time_created INTEGER, time_updated INTEGER,
//!     ...
//! );
//! CREATE TABLE message (
//!     id, session_id, time_created INTEGER, time_updated INTEGER,
//!     data TEXT  -- JSON: {role, parentID?, time:{created,...}, ...}
//! );
//! CREATE TABLE part (
//!     id, message_id, session_id, time_created INTEGER, time_updated INTEGER,
//!     data TEXT  -- JSON: {type, text?, state?, ...}
//! );
//! CREATE TABLE project ( id, worktree, vcs, name, ... );
//! ```
//!
//! Opencode 2.x writes to new tables and keeps the 1.x ones, frozen:
//!
//! ```sql
//! CREATE TABLE session_v2 ( id, project_id, directory, title NULL, time_created, time_updated, ... );
//! CREATE TABLE session_message (
//!     id, session_id, type, seq, time_created,
//!     data TEXT  -- JSON: user {text}, assistant {content:[...]}, other types ccs skips
//! );
//! CREATE TABLE session_part (  -- since 2.2.2
//!     message_id, session_id, ordinal, type, time_created,
//!     data TEXT  -- JSON part without `type`
//! );
//! ```
//!
//! On its first start 2.x copies 1.x sessions into the new tables in the
//! background, one session at a time, and skips the messages it can't
//! decode. So in a 2.x database ccs lists `session_v2` plus the 1.x sessions
//! not copied yet, and reads each session's messages from its 2.x rows when
//! it has user or assistant rows there, else from its 1.x rows. 2.x rows are
//! reshaped in SQL into the 1.x row shapes, so one loader and one search
//! filter serve both.
//!
//! Synthetic file paths: outside this module, sessions are identified by
//! `<opencode_home>/opencode.db#<session_id>`. The `#`-fragment encoding lets
//! the rest of ccs keep a single `file_path: String` field on every record
//! while routing back to the SQLite loader via `is_opencode_session_path`.

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OpenFlags, Row};
use serde_json::Value;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::session::record::{ContentBlock, ContentKind, MessageRole, SessionRecord};

const DB_FILENAME: &str = "opencode.db";

// Mirrors opencode's getChannelPath: `opencode.db` or `opencode-<channel>.db`.
pub(crate) fn is_opencode_db_filename(name: &str) -> bool {
    name.strip_suffix(".db")
        .map(|stem| stem == "opencode" || stem.starts_with("opencode-"))
        .unwrap_or(false)
}
const PATH_FRAGMENT_SEP: &str = "#";

/// Resolve the Opencode "home" directory (the parent of `opencode.db`).
///
/// Precedence:
/// 1. `$OPENCODE_DATA` if set and existing
/// 2. `$XDG_DATA_HOME/opencode` if set and existing (XDG Base Directory spec)
/// 3. `~/.local/share/opencode` (Linux/XDG default)
/// 4. `~/Library/Application Support/opencode` (macOS)
pub fn opencode_storage_root() -> Option<PathBuf> {
    storage_root_from(
        std::env::var("OPENCODE_DATA").ok(),
        std::env::var("XDG_DATA_HOME").ok(),
        dirs::home_dir(),
    )
}

/// [`opencode_storage_root`] with the two variables and the home directory
/// supplied by the caller.
fn storage_root_from(
    opencode_data: Option<String>,
    xdg_data_home: Option<String>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(custom) = opencode_data {
        let path = PathBuf::from(custom);
        if path.exists() {
            return Some(path);
        }
    }
    if let Some(xdg) = xdg_data_home
        && !xdg.is_empty()
    {
        let path = PathBuf::from(xdg).join("opencode");
        if path.exists() {
            return Some(path);
        }
    }
    let home = home?;
    let candidates = [
        home.join(".local/share/opencode"),
        home.join("Library/Application Support/opencode"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

/// Path to the Opencode database, if a home directory was found and the file
/// exists on disk.
pub fn opencode_database_path() -> Option<PathBuf> {
    let db = opencode_storage_root()?.join(DB_FILENAME);
    db.exists().then_some(db)
}

/// True when `path` looks like an Opencode synthetic path
/// (`<root>/opencode.db#<session_id>` or just `<root>/opencode.db`).
pub fn is_opencode_session_path(path: &str) -> bool {
    let normalized: std::borrow::Cow<'_, str> = if path.contains('\\') {
        std::borrow::Cow::Owned(path.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    let db_part = normalized
        .rsplit_once(PATH_FRAGMENT_SEP)
        .map(|(db, _)| db)
        .unwrap_or(normalized.as_ref());
    Path::new(db_part)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_opencode_db_filename)
}

/// Build the synthetic ccs path used to identify an Opencode session.
pub fn synthetic_session_path(db_path: &Path, session_id: &str) -> String {
    format!(
        "{}{}{}",
        db_path.to_string_lossy(),
        PATH_FRAGMENT_SEP,
        session_id
    )
}

/// Extract `(db_path, session_id)` from a synthetic path produced by
/// `synthetic_session_path`. Returns `None` if the path is not Opencode-shaped.
pub fn parse_session_path(path: &str) -> Option<(PathBuf, String)> {
    let (db, sid) = path.rsplit_once(PATH_FRAGMENT_SEP)?;
    let basename = Path::new(db).file_name().and_then(|n| n.to_str())?;
    if !is_opencode_db_filename(basename) {
        return None;
    }
    Some((PathBuf::from(db), sid.to_string()))
}

/// Open a read-only connection to the Opencode database.
///
/// We open `READ_ONLY | URI` and append `?mode=ro` so we never accidentally
/// write to the user's database, even when they have a hot Opencode running.
///
/// Returns `Result<_, String>` at the crate boundary per the project
/// convention; `rusqlite::Error` stays internal to this module.
pub(crate) fn open_db(db_path: &Path) -> Result<Connection, String> {
    let uri = format!("file:{}?mode=ro", db_path.to_string_lossy());
    Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("opencode open_db({}): {e}", db_path.display()))
}

/// Metadata for a single Opencode session as stored in the `session` table.
#[derive(Debug, Clone)]
pub struct OpencodeSession {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub directory: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Synthetic path identifying this session for the rest of ccs.
    pub session_file: PathBuf,
}

impl OpencodeSession {
    fn from_row(row: &Row<'_>, db_path: &Path) -> rusqlite::Result<Self> {
        let id: String = row.get("id")?;
        let project_id: String = row.get("project_id")?;
        let title: String = row.get("title")?;
        let directory: Option<String> = row.get("directory")?;
        let time_created: i64 = row.get("time_created")?;
        let time_updated: i64 = row.get("time_updated")?;
        let synthetic = synthetic_session_path(db_path, &id);
        Ok(OpencodeSession {
            id,
            project_id,
            title,
            directory: directory.filter(|s| !s.is_empty()),
            created_at: millis_to_datetime(time_created).unwrap_or_else(Utc::now),
            updated_at: millis_to_datetime(time_updated)
                .unwrap_or_else(|| millis_to_datetime(time_created).unwrap_or_else(Utc::now)),
            session_file: PathBuf::from(&synthetic),
        })
    }

    /// Load a single session by id. Returns `None` if the session does not
    /// exist or the database can't be opened.
    pub fn from_db(db_path: &Path, session_id: &str) -> Option<Self> {
        let conn = open_db(db_path).ok()?;
        let sql = match detect(&conn)? {
            Schema::V1 => "SELECT id, project_id, title, directory, time_created, time_updated \
                 FROM session WHERE id = ?1"
                .to_string(),
            Schema::V2 { v1_tables, .. } => format!(
                "SELECT id, project_id, title, directory, time_created, time_updated \
                 FROM ({}) WHERE id = ?1",
                v2_sessions(v1_tables)
            ),
        };
        let mut stmt = conn.prepare(&sql).ok()?;
        let mut rows = stmt.query([session_id]).ok()?;
        let row = rows.next().ok()??;
        Self::from_row(row, db_path).ok()
    }

    /// Resolve a session from the synthetic `file_path` representation.
    pub fn from_file(path: &Path) -> Option<Self> {
        let path_str = path.to_str()?;
        let (db, sid) = parse_session_path(path_str)?;
        Self::from_db(&db, &sid)
    }
}

/// Look up an Opencode project's display label.
///
/// Returns the project's `name` when set, otherwise the basename of the
/// `worktree` path, otherwise the raw worktree.
pub fn read_project_label(db_path: &Path, project_id: &str) -> Option<String> {
    let conn = open_db(db_path).ok()?;
    let mut stmt = conn
        .prepare("SELECT name, worktree FROM project WHERE id = ?1")
        .ok()?;
    let mut rows = stmt.query([project_id]).ok()?;
    let row = rows.next().ok()??;
    let name: Option<String> = row.get("name").ok();
    let worktree: Option<String> = row.get("worktree").ok();
    derive_project_label(name, worktree)
}

/// Pick a display label from a `(name, worktree)` pair using the same rules
/// as [`read_project_label`]. Extracted so the JOIN-based session-summary
/// query can reuse the precedence without re-querying the `project` table.
fn derive_project_label(name: Option<String>, worktree: Option<String>) -> Option<String> {
    if let Some(n) = name.filter(|s| !s.is_empty()) {
        return Some(n);
    }
    let worktree = worktree?;
    if let Some(base) = Path::new(&worktree)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
    {
        return Some(base.to_string());
    }
    Some(worktree)
}

/// Read the worktree path for a project (used as the resume cwd).
pub fn read_project_worktree(db_path: &Path, project_id: &str) -> Option<String> {
    let conn = open_db(db_path).ok()?;
    let mut stmt = conn
        .prepare("SELECT worktree FROM project WHERE id = ?1")
        .ok()?;
    let mut rows = stmt.query([project_id]).ok()?;
    let row = rows.next().ok()??;
    row.get::<_, String>("worktree").ok()
}

/// Compact session row used by the "recent sessions" and `ccs list` paths.
///
/// One JOIN against `session`/`project` populates every field the callers
/// need, so they avoid the per-session DB round-trips that
/// `OpencodeSession::from_db` + `read_project_label` + `load_messages` would
/// otherwise force.
#[derive(Debug, Clone)]
pub struct OpencodeSessionSummary {
    pub id: String,
    pub project_id: String,
    pub project_label: Option<String>,
    pub title: String,
    pub directory: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub message_count: usize,
    pub session_file: PathBuf,
}

/// Return the most-recently-updated Opencode sessions (with directory set),
/// enriched with project label and message count in a single query.
///
/// Skips sessions whose `directory` is empty (Opencode-internal global state,
/// equivalent to the old `session/global/` bucket).
pub fn list_sessions_for_recent(db_path: &Path, limit: usize) -> Vec<OpencodeSessionSummary> {
    if limit == 0 {
        return Vec::new();
    }
    let conn = match open_db(db_path) {
        Ok(c) => c,
        Err(e) => {
            crate::ccs_debug!("opencode list_sessions_for_recent open_db({db_path:?}): {e}");
            return Vec::new();
        }
    };
    let Some(schema) = detect(&conn) else {
        return Vec::new();
    };
    let sql = match schema {
        Schema::V1 => SQL_LIST_RECENT.to_string(),
        Schema::V2 { v1_tables, .. } => format!(
            "SELECT s.id AS id, s.project_id AS project_id, p.name AS project_name, \
                    p.worktree AS worktree, s.title AS title, s.directory AS directory, \
                    s.time_updated AS time_updated, {} AS msg_count \
             FROM ({}) s LEFT JOIN project p ON p.id = s.project_id \
             WHERE s.directory IS NOT NULL AND s.directory != '' \
             ORDER BY s.time_updated DESC LIMIT ?1",
            v2_message_count("s.id", v1_tables),
            v2_sessions(v1_tables)
        ),
    };
    let limit_i64: i64 = limit.try_into().unwrap_or(i64::MAX);
    query_rows(
        &conn,
        "list_sessions_for_recent",
        &sql,
        [limit_i64],
        |row| summary_from_row(db_path, row),
    )
}

/// Count the user and assistant messages of one session: what
/// [`load_messages`] yields. `None` when the database can't be read.
pub fn count_messages(db_path: &Path, session_id: &str) -> Option<usize> {
    let conn = open_db(db_path).ok()?;
    let sql = match detect(&conn)? {
        Schema::V1 => "SELECT COUNT(*) FROM message WHERE session_id = ?1".to_string(),
        Schema::V2 { v1_tables, .. } => format!("SELECT {}", v2_message_count("?1", v1_tables)),
    };
    let count: i64 = conn.query_row(&sql, [session_id], |row| row.get(0)).ok()?;
    Some(count.max(0) as usize)
}

/// The sessions of a 2.x database: `session_v2` rows plus, when the 1.x
/// tables exist, the 1.x sessions the copy has not reached. Columns as the
/// 1.x `session` table; a NULL 2.x title reads as empty.
fn v2_sessions(v1_tables: bool) -> String {
    let mut sql = "SELECT id, project_id, COALESCE(title, '') AS title, directory, \
                   time_created, time_updated FROM session_v2"
        .to_string();
    if v1_tables {
        sql.push_str(
            " UNION ALL SELECT id, project_id, title, directory, time_created, time_updated \
             FROM session WHERE id NOT IN (SELECT id FROM session_v2)",
        );
    }
    sql
}

/// SQL expression: the message count of the session `session_id_expr` in a
/// 2.x database, from the tables [`message_tables`] picks for it.
fn v2_message_count(session_id_expr: &str, v1_tables: bool) -> String {
    let v2 = format!(
        "(SELECT COUNT(*) FROM session_message c WHERE c.session_id = {session_id_expr} \
         AND c.type IN ('user','assistant') AND json_valid(c.data))"
    );
    if !v1_tables {
        return v2;
    }
    format!(
        "CASE WHEN {} THEN {v2} \
         ELSE (SELECT COUNT(*) FROM message m WHERE m.session_id = {session_id_expr}) END",
        has_v2_chat(session_id_expr)
    )
}

/// One `SQL_LIST_RECENT` row as a summary.
fn summary_from_row(db_path: &Path, row: &Row<'_>) -> rusqlite::Result<OpencodeSessionSummary> {
    let id: String = row.get("id")?;
    let project_id: String = row.get("project_id")?;
    let project_name: Option<String> = row.get("project_name")?;
    let worktree: Option<String> = row.get("worktree")?;
    let title: String = row.get("title")?;
    let directory: Option<String> = row.get("directory")?;
    let time_updated: i64 = row.get("time_updated")?;
    let msg_count: i64 = row.get("msg_count")?;
    let session_file = PathBuf::from(synthetic_session_path(db_path, &id));
    Ok(OpencodeSessionSummary {
        id,
        project_id,
        project_label: derive_project_label(project_name, worktree),
        title,
        directory: directory.filter(|s| !s.is_empty()),
        updated_at: millis_to_datetime(time_updated).unwrap_or_else(Utc::now),
        message_count: msg_count.max(0) as usize,
        session_file,
    })
}

/// Run `sql` and map each row. A failed prepare or query gives no rows and a
/// row that does not map is dropped, both logged under `what`: an unreadable
/// Opencode DB shows fewer sessions, never an error.
fn query_rows<T>(
    conn: &Connection,
    what: &str,
    sql: &str,
    params: impl rusqlite::Params,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Vec<T> {
    let mut stmt = match conn.prepare(sql) {
        Ok(stmt) => stmt,
        Err(e) => {
            crate::ccs_debug!("opencode {what} prepare failed: {e}");
            return Vec::new();
        }
    };
    let rows = match stmt.query_map(params, map) {
        Ok(rows) => rows,
        Err(e) => {
            crate::ccs_debug!("opencode {what} query_map failed: {e}");
            return Vec::new();
        }
    };
    rows.filter_map(|row| {
        row.map_err(|e| crate::ccs_debug!("opencode {what} row dropped: {e}"))
            .ok()
    })
    .collect()
}

const SQL_LIST_RECENT: &str = r#"
    SELECT s.id            AS id,
           s.project_id    AS project_id,
           p.name          AS project_name,
           p.worktree      AS worktree,
           s.title         AS title,
           s.directory     AS directory,
           s.time_updated  AS time_updated,
           (SELECT COUNT(*) FROM message m WHERE m.session_id = s.id) AS msg_count
    FROM   session s
    LEFT JOIN project p ON p.id = s.project_id
    WHERE  s.directory IS NOT NULL AND s.directory != ''
    ORDER  BY s.time_updated DESC
    LIMIT  ?1
"#;

/// Which Opencode tables a database holds.
///
/// Opencode 2.x moved sessions to `session_v2` / `session_message` /
/// `session_part` and keeps the 1.x tables, frozen. `session_part` first
/// appears in 2.2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Schema {
    V1,
    V2 {
        /// `session_part` exists.
        session_part: bool,
        /// The 1.x tables `session`, `message` and `part` all exist.
        v1_tables: bool,
    },
}

/// Probe which tables the database holds. `None` when the probe fails: the
/// caller treats the database as unreadable rather than guessing 1.x, whose
/// tables a 2.x database still has with stale rows.
fn detect(conn: &Connection) -> Option<Schema> {
    let names = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' \
             AND name IN ('session_v2', 'session_part', 'session', 'message', 'part')",
        )
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<String>>>()
        });
    let names = match names {
        Ok(names) => names,
        Err(e) => {
            crate::ccs_debug!("opencode schema probe failed: {e}");
            return None;
        }
    };
    let has = |table: &str| names.iter().any(|n| n == table);
    if !has("session_v2") {
        return Some(Schema::V1);
    }
    Some(Schema::V2 {
        session_part: has("session_part"),
        v1_tables: has("session") && has("message") && has("part"),
    })
}

/// SQL condition: the session `session_id_expr` has a chat row in
/// `session_message`. In a 2.x database such a session reads its 2.x rows,
/// any other its 1.x rows (the copy skipped it or has not reached it yet).
fn has_v2_chat(session_id_expr: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM session_message c WHERE c.session_id = {session_id_expr} \
         AND c.type IN ('user','assistant'))"
    )
}

/// Which tables one session's messages are read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageTables {
    V1,
    V2 { session_part: bool },
}

fn message_tables(conn: &Connection, schema: Schema, session_id: &str) -> MessageTables {
    let Schema::V2 {
        session_part,
        v1_tables,
    } = schema
    else {
        return MessageTables::V1;
    };
    if !v1_tables {
        return MessageTables::V2 { session_part };
    }
    let sql = format!("SELECT {}", has_v2_chat("?1"));
    match conn.query_row(&sql, [session_id], |row| row.get::<_, bool>(0)) {
        Ok(false) => MessageTables::V1,
        Ok(true) => MessageTables::V2 { session_part },
        Err(e) => {
            crate::ccs_debug!("opencode message_tables({session_id}) failed: {e}");
            MessageTables::V2 { session_part }
        }
    }
}

/// Where [`v2_part_rows`] narrows each of its arms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowFilter {
    All,
    /// `session_id = ?1`.
    Session,
    /// `LOWER(data) LIKE ?1` on the raw column, before any reshaping.
    Like,
}

impl RowFilter {
    fn on(self, alias: &str) -> String {
        match self {
            RowFilter::All => String::new(),
            RowFilter::Session => format!(" AND {alias}.session_id = ?1"),
            RowFilter::Like => format!(" AND LOWER({alias}.data) LIKE ?1 ESCAPE '\\'"),
        }
    }
}

/// The 2.x message content as 1.x-shaped part rows
/// `(session_id, message_id, src, pos, data)`: user text (src 0), assistant
/// `session_part` rows (src 1, when the table exists) and inline assistant
/// `data.content` items (src 2). `data` is part JSON with a `type`, as 1.x
/// part rows have it. Every JSON function on stored data sits behind a
/// `json_valid` check, so one bad row drops only itself.
fn v2_part_rows(session_part: bool, filter: RowFilter) -> String {
    let mut arms = vec![format!(
        "SELECT u.session_id AS session_id, u.id AS message_id, 0 AS src, 0 AS pos, \
         CASE WHEN json_valid(u.data) \
              THEN json_object('type', 'text', 'text', json_extract(u.data, '$.text')) END AS data \
         FROM session_message u WHERE u.type = 'user' AND json_valid(u.data){}",
        filter.on("u")
    )];
    if session_part {
        arms.push(format!(
            "SELECT p.session_id, p.message_id, 1, p.ordinal, \
             CASE WHEN json_valid(p.data) THEN json_set(p.data, '$.type', p.type) ELSE p.data END \
             FROM session_part p WHERE 1 = 1{}",
            filter.on("p")
        ));
    }
    arms.push(format!(
        "SELECT a.session_id, a.id, 2, j.key, j.value \
         FROM session_message a, \
              json_each(CASE WHEN json_valid(a.data) THEN a.data ELSE '{{}}' END, '$.content') j \
         WHERE a.type = 'assistant' AND j.type = 'object'{}",
        filter.on("a")
    ));
    arms.join(" UNION ALL ")
}

/// A single rendered message from an Opencode session.
#[derive(Debug, Clone)]
pub struct OpencodeMessage {
    pub id: String,
    pub session_id: String,
    pub role: MessageRole,
    pub parent_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub content_blocks: Vec<ContentBlock>,
}

/// A raw `message` table row: `(id, session_id, time_created, data)`.
type MessageRow = (String, String, i64, String);

/// Load every message + part for a given session, ordered chronologically.
///
/// Fetches messages first, then fetches parts in a single query and buckets
/// them by message_id. Doing this in two passes (instead of N+1 queries)
/// keeps tree loads fast even for sessions with hundreds of messages.
pub fn load_messages(db_path: &Path, session_id: &str) -> Vec<OpencodeMessage> {
    let Ok(conn) = open_db(db_path) else {
        return Vec::new();
    };
    let Some(schema) = detect(&conn) else {
        return Vec::new();
    };
    let tables = message_tables(&conn, schema, session_id);

    let msg_rows = fetch_message_rows(&conn, tables, session_id);
    if msg_rows.is_empty() {
        return Vec::new();
    }

    let mut parts_by_msg = bucket_parts_by_message(fetch_part_rows(&conn, tables, session_id));

    let mut out = Vec::with_capacity(msg_rows.len());
    for row in msg_rows {
        if let Some(msg) = build_message(row, &mut parts_by_msg) {
            out.push(msg);
        }
    }
    out
}

/// Fetch all message rows for a session, ordered chronologically. A 2.x row
/// gets the 1.x envelope `{"role": <type>}`; its time is the row's.
fn fetch_message_rows(
    conn: &Connection,
    tables: MessageTables,
    session_id: &str,
) -> Vec<MessageRow> {
    let sql = match tables {
        MessageTables::V1 => {
            "SELECT id, session_id, data, time_created \
             FROM message WHERE session_id = ?1 \
             ORDER BY time_created ASC, id ASC"
        }
        MessageTables::V2 { .. } => {
            "SELECT id, session_id, json_object('role', type) AS data, time_created \
             FROM session_message WHERE session_id = ?1 \
             AND type IN ('user','assistant') AND json_valid(data) \
             ORDER BY seq"
        }
    };
    query_rows(conn, "load_messages(message)", sql, [session_id], |row| {
        Ok((
            row.get::<_, String>("id")?,
            row.get::<_, String>("session_id")?,
            row.get::<_, i64>("time_created")?,
            row.get::<_, String>("data")?,
        ))
    })
}

/// Fetch all `(message_id, data)` part rows for a session in one query,
/// sorted by (message_id, time_created, id) so blocks within a message stay
/// in creation order. In 2.x: user text, then part rows by ordinal, then
/// inline items, as Opencode reads them.
fn fetch_part_rows(
    conn: &Connection,
    tables: MessageTables,
    session_id: &str,
) -> Vec<(String, String)> {
    let sql = match tables {
        MessageTables::V1 => "SELECT message_id, data \
             FROM part WHERE session_id = ?1 \
             ORDER BY message_id ASC, time_created ASC, id ASC"
            .to_string(),
        MessageTables::V2 { session_part } => format!(
            "SELECT message_id, data FROM ({}) ORDER BY message_id, src, pos",
            v2_part_rows(session_part, RowFilter::Session)
        ),
    };
    query_rows(conn, "load_messages(part)", &sql, [session_id], |row| {
        Ok((
            row.get::<_, String>("message_id")?,
            row.get::<_, String>("data")?,
        ))
    })
}

/// Parse each part's JSON payload and bucket its content blocks by
/// message_id. Malformed part rows are skipped.
fn bucket_parts_by_message(
    part_rows: Vec<(String, String)>,
) -> std::collections::HashMap<String, Vec<ContentBlock>> {
    let mut parts_by_msg: std::collections::HashMap<String, Vec<ContentBlock>> =
        std::collections::HashMap::new();
    for (msg_id, data) in part_rows {
        let Ok(json) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        push_blocks_from_part(&json, parts_by_msg.entry(msg_id).or_default());
    }
    parts_by_msg
}

/// Assemble one `OpencodeMessage` from a raw message row plus its bucketed
/// content blocks. Returns `None` for malformed JSON or non-user/assistant
/// roles so callers skip system/meta records.
fn build_message(
    row: MessageRow,
    parts_by_msg: &mut std::collections::HashMap<String, Vec<ContentBlock>>,
) -> Option<OpencodeMessage> {
    let (id, session_id, time_created, data) = row;
    let meta = serde_json::from_str::<Value>(&data).ok()?;
    let role = parse_message_role(&meta)?;
    let parent_id = meta
        .get("parentID")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let created_at = message_created_at(&meta, time_created);
    let content_blocks = parts_by_msg.remove(&id).unwrap_or_default();
    Some(OpencodeMessage {
        id,
        session_id,
        role,
        parent_id,
        created_at,
        content_blocks,
    })
}

/// Parse the `role` field of a message's JSON envelope. Returns `None` for
/// anything other than user/assistant.
fn parse_message_role(meta: &Value) -> Option<MessageRole> {
    match meta.get("role").and_then(|v| v.as_str()) {
        Some("user") => Some(MessageRole::User),
        Some("assistant") => Some(MessageRole::Assistant),
        _ => None,
    }
}

/// Resolve a message's creation time from its JSON envelope
/// (`time.created`), falling back to the row's `time_created` column, then
/// to `Utc::now`.
fn message_created_at(meta: &Value, fallback_ms: i64) -> DateTime<Utc> {
    meta.get("time")
        .and_then(|t| t.get("created"))
        .and_then(|v| v.as_i64())
        .and_then(millis_to_datetime)
        .unwrap_or_else(|| millis_to_datetime(fallback_ms).unwrap_or_else(Utc::now))
}

fn push_blocks_from_part(json: &Value, blocks: &mut Vec<ContentBlock>) {
    let Some(part_type) = json.get("type").and_then(|v| v.as_str()) else {
        return;
    };
    match part_type {
        "text" => blocks.extend(visible_text(json).map(ContentBlock::Text)),
        "reasoning" => blocks.extend(visible_text(json).map(ContentBlock::Thinking)),
        "tool" => push_tool_blocks(json, blocks),
        // step-start / step-finish / patch / snapshot are structural,
        // not user-visible content.
        _ => {}
    }
}

/// The part's `text`, unless it is missing or only whitespace.
fn visible_text(json: &Value) -> Option<String> {
    json.get("text")
        .and_then(|v| v.as_str())
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string)
}

fn push_tool_blocks(json: &Value, blocks: &mut Vec<ContentBlock>) {
    let name = tool_name(json);
    let state = json.get("state");
    let input = state
        .and_then(|s| s.get("input"))
        .map(|v| match v.as_str() {
            Some(s) => s.to_string(),
            None => serde_json::to_string(v).unwrap_or_default(),
        })
        .unwrap_or_default();
    blocks.push(ContentBlock::ToolUse { name, input });

    if let Some(text) = state.and_then(tool_output) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            blocks.push(ContentBlock::ToolResult(text));
        }
    }
}

/// A tool part's name: `tool` in Opencode 1.x, `name` in 2.x.
fn tool_name(json: &Value) -> String {
    json.get("tool")
        .or_else(|| json.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("tool")
        .to_string()
}

/// A tool part's output: 1.x `state.output`, else the text items of 2.x
/// `state.content` one per line, else the 2.x `state.error.message`.
fn tool_output(state: &Value) -> Option<String> {
    if let Some(output) = state.get("output") {
        return Some(tool_value_text(output));
    }
    let texts: Vec<&str> = state
        .get("content")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
        .collect();
    if !texts.is_empty() {
        return Some(texts.join("\n"));
    }
    state
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
        .map(str::to_string)
}

/// A record paired with its position and timestamp, in the shape expected by
/// `SessionDag::from_records`.
pub type MaterializedRecord = (SessionRecord, usize, Option<DateTime<Utc>>);

/// Materialize an Opencode session as an ordered list of `SessionRecord`s
/// compatible with the existing DAG engine and tree renderer.
///
/// Synthetic chain: Opencode does not branch the way Claude Code does — each
/// assistant turn references the same prior user message via `parentID`. To
/// produce a linear chain that the existing DAG flattener can render as a
/// tree, we link every message to its immediate predecessor in `time.created`
/// order rather than using the recorded `parentID`.
pub fn materialize_session(session: &OpencodeSession) -> Option<(String, Vec<MaterializedRecord>)> {
    let (db, _) = parse_session_path(session.session_file.to_str()?)?;
    let messages = load_messages(&db, &session.id);
    let mut records = Vec::with_capacity(messages.len());
    let mut prev_uuid: Option<String> = None;
    for (idx, msg) in messages.into_iter().enumerate() {
        let parent_uuid = prev_uuid.take();
        let record = SessionRecord::Message {
            role: msg.role,
            content_blocks: msg.content_blocks,
            uuid: Some(msg.id.clone()),
            parent_uuid,
            is_sidechain: false,
        };
        records.push((record, idx, Some(msg.created_at)));
        prev_uuid = Some(msg.id);
    }
    Some((session.id.clone(), records))
}

/// What kind of search the caller wants to run.
///
/// Fixed-string queries use a SQL `LIKE` prefilter so SQLite can drop
/// non-matching rows inside the engine before we ever JSON-parse them —
/// meaningfully faster than streaming every row into Rust just to discard
/// it. There is no index on `part.data` (and `LOWER(data) LIKE '%q%'`
/// couldn't use one anyway); both modes are full table scans, Fixed just
/// gets a cheaper per-row filter. Regex queries can't be expressed as a
/// single `LIKE`, so we let the Rust regex engine do the matching: SQLite
/// has no portable regex operator across builds, and the bundled SQLite
/// we link doesn't load the optional `regex` extension.
#[derive(Debug, Clone, Copy)]
pub enum SearchMode<'a> {
    /// Case-insensitive substring match.
    Fixed,
    /// Full part scan; the caller supplies the compiled regex so we don't
    /// recompile it per row.
    Regex(&'a regex::Regex),
}

/// A single streaming match row from the part-search JOIN. Carries every
/// field [`search_parts_streaming`] callers need to build a `RipgrepMatch`
/// without any further DB round-trips.
#[derive(Debug, Clone)]
pub struct OpencodeMatchRow {
    pub session_id: String,
    pub message_id: String,
    pub role: MessageRole,
    pub timestamp: DateTime<Utc>,
    pub text: String,
    pub content_kind: ContentKind,
    pub session_file: PathBuf,
}

/// How often to poll the cancel token while iterating SQL rows. Checked once
/// per `CANCEL_POLL_INTERVAL` rows — frequent enough to abort within a few
/// hundred microseconds, rare enough that the atomic load is amortised.
const CANCEL_POLL_INTERVAL: usize = 64;

/// Stream matching `part` rows via a single JOIN against `message`/`session`.
///
/// One row per matching part is yielded to `on_match`, deduped so the
/// callback only sees the first hit per `(session_id, message_id)` pair —
/// matches the per-session/per-message granularity the rest of ccs expects.
/// Structural part types (`step-start`, `snapshot`, …) are filtered via
/// [`render_part_text`] before the callback fires.
///
/// Cancellation: the supplied flag is polled every `CANCEL_POLL_INTERVAL`
/// rows so mid-stream cancels are honoured without per-row atomic traffic.
/// The callback returns `ControlFlow::Break(())` to stop iteration early —
/// e.g. when the caller has hit its own result cap.
///
/// Errors:
/// * `Err("cancelled")` if the cancel token flips during iteration.
/// * `Err(...)` for SQL/connection failures.
pub fn search_parts_streaming<F>(
    db_path: &Path,
    query: &str,
    mode: SearchMode<'_>,
    cancel: &AtomicBool,
    on_match: F,
) -> Result<(), String>
where
    F: FnMut(OpencodeMatchRow) -> ControlFlow<()>,
{
    search_parts_filtered(db_path, query, mode, false, cancel, on_match)
}

pub(crate) fn search_parts_filtered<F>(
    db_path: &Path,
    query: &str,
    mode: SearchMode<'_>,
    text_only: bool,
    cancel: &AtomicBool,
    mut on_match: F,
) -> Result<(), String>
where
    F: FnMut(OpencodeMatchRow) -> ControlFlow<()>,
{
    if cancel.load(Ordering::Relaxed) {
        return Err(crate::search::CANCELLED_ERR.into());
    }

    let conn =
        open_db(db_path).map_err(|e| format!("opencode db open failed ({db_path:?}): {e}"))?;

    let schema =
        detect(&conn).ok_or_else(|| format!("opencode schema probe failed ({db_path:?})"))?;
    let plan = plan_part_search(query, mode, schema);
    let mut stmt = conn
        .prepare(&plan.sql)
        .map_err(|e| format!("opencode search prepare failed: {e}"))?;
    let rows = stmt
        .query(rusqlite::params_from_iter(plan.params.iter()))
        .map_err(|e| format!("opencode search query failed: {e}"))?;

    stream_match_rows(
        rows,
        mode,
        plan.lower_query.as_deref(),
        text_only,
        cancel,
        db_path,
        &mut on_match,
    )
}

/// SQL text + bind params + lowercase needle for one part search.
struct PartSearchPlan {
    sql: String,
    params: Vec<String>,
    /// Lowercased query for the Fixed-mode post-filter; `None` in Regex
    /// mode, which matches case-sensitively against the original text.
    lower_query: Option<String>,
}

fn plan_part_search(query: &str, mode: SearchMode<'_>, schema: Schema) -> PartSearchPlan {
    let fixed = matches!(mode, SearchMode::Fixed);
    let sql = match schema {
        Schema::V1 if fixed => SQL_PART_SEARCH_FIXED.to_string(),
        Schema::V1 => SQL_PART_SEARCH_REGEX.to_string(),
        Schema::V2 {
            session_part,
            v1_tables,
        } => v2_search_sql(session_part, v1_tables, fixed),
    };
    if fixed {
        let lower = query.to_lowercase();
        let params = vec![format!("%{}%", escape_like(&lower))];
        PartSearchPlan {
            sql,
            params,
            lower_query: Some(lower),
        }
    } else {
        PartSearchPlan {
            sql,
            params: Vec::new(),
            lower_query: None,
        }
    }
}

/// The search statement for a 2.x database, rows in the 1.x column order
/// `(session_id, message_id, part_data, message_data, message_time)`.
///
/// The 2.x arm reads the [`v2_part_rows`] of every session, with the message
/// envelope `{"role": <type>}`. The 1.x arm reads the 1.x rows of the
/// sessions without 2.x chat rows, as the 1.x search does. Rows come newest
/// first; within one 2.x message the last part in reading order comes first,
/// as 1.x part times give it. Fixed mode filters each arm's raw column with
/// `LIKE ?1` before any reshaping; the caller's post-filter does the rest.
fn v2_search_sql(session_part: bool, v1_tables: bool, fixed: bool) -> String {
    let filter = if fixed {
        RowFilter::Like
    } else {
        RowFilter::All
    };
    let mut arms = vec![format!(
        "SELECT x.session_id AS session_id, x.message_id AS message_id, x.data AS part_data, \
                json_object('role', m.type) AS message_data, m.time_created AS message_time, \
                m.time_created AS sort_time, x.src AS src, x.pos AS pos \
         FROM ({}) x \
         JOIN session_message m ON m.id = x.message_id AND m.session_id = x.session_id \
              AND m.type IN ('user','assistant') AND json_valid(m.data) \
         JOIN session_v2 s ON s.id = x.session_id",
        v2_part_rows(session_part, filter)
    )];
    if v1_tables {
        arms.push(format!(
            "SELECT p.session_id, p.message_id, p.data, m.data, m.time_created, \
                    p.time_created, 0, 0 \
             FROM part p \
             JOIN message m ON m.id = p.message_id AND m.session_id = p.session_id \
             JOIN session s ON s.id = p.session_id \
             WHERE NOT {}{}",
            has_v2_chat("p.session_id"),
            filter.on("p")
        ));
    }
    format!(
        "SELECT session_id, message_id, part_data, message_data, message_time \
         FROM ({}) ORDER BY sort_time DESC, src DESC, pos DESC",
        arms.join(" UNION ALL ")
    )
}

/// Drive the row loop of [`search_parts_streaming`]: poll the cancel token,
/// filter each raw row into a match, and feed hits to the callback.
fn stream_match_rows<F>(
    mut rows: rusqlite::Rows<'_>,
    mode: SearchMode<'_>,
    lower_query: Option<&str>,
    text_only: bool,
    cancel: &AtomicBool,
    db_path: &Path,
    on_match: &mut F,
) -> Result<(), String>
where
    F: FnMut(OpencodeMatchRow) -> ControlFlow<()>,
{
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut row_count: usize = 0;

    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(e) => return Err(format!("opencode search row failed: {e}")),
        };

        row_count += 1;
        poll_cancel(row_count, cancel)?;

        let raw = read_part_row(row)?;
        let Some(hit) = filter_match_row(raw, mode, lower_query, text_only, &mut seen, db_path)
        else {
            continue;
        };

        if let ControlFlow::Break(()) = on_match(hit) {
            return Ok(());
        }
    }

    Ok(())
}

/// Return `Err("cancelled")` when the cancel token is set on a poll boundary
/// (every `CANCEL_POLL_INTERVAL` rows).
fn poll_cancel(row_count: usize, cancel: &AtomicBool) -> Result<(), String> {
    if row_count.is_multiple_of(CANCEL_POLL_INTERVAL) && cancel.load(Ordering::Relaxed) {
        return Err(crate::search::CANCELLED_ERR.into());
    }
    Ok(())
}

/// One raw row from the part-search JOIN, prior to JSON parsing/filtering.
struct RawPartRow {
    session_id: String,
    message_id: String,
    part_data: String,
    message_data: String,
    message_time: i64,
}

fn read_part_row(row: &Row<'_>) -> Result<RawPartRow, String> {
    Ok(RawPartRow {
        session_id: row.get(0).map_err(|e| format!("row get session_id: {e}"))?,
        message_id: row.get(1).map_err(|e| format!("row get message_id: {e}"))?,
        part_data: row.get(2).map_err(|e| format!("row get part_data: {e}"))?,
        message_data: row
            .get(3)
            .map_err(|e| format!("row get message_data: {e}"))?,
        message_time: row
            .get(4)
            .map_err(|e| format!("row get message_time: {e}"))?,
    })
}

/// JSON-parse, render, match, and dedup one raw row. Returns `None` when the
/// part is structural, doesn't match the query, repeats an already-seen
/// `(session_id, message_id)` pair, or has a malformed message envelope.
fn filter_match_row(
    raw: RawPartRow,
    mode: SearchMode<'_>,
    lower_query: Option<&str>,
    text_only: bool,
    seen: &mut std::collections::HashSet<String>,
    db_path: &Path,
) -> Option<OpencodeMatchRow> {
    let part_json = serde_json::from_str::<Value>(&raw.part_data).ok()?;
    // Filter before deduplication: a later tool part can match the same
    // query as an earlier text part of this message.
    let (kind, text) = render_search_part(&part_json)?;
    if text_only && kind != ContentKind::Text {
        return None;
    }
    if !part_text_matches(&text, mode, lower_query) {
        return None;
    }

    // Collapse multiple parts of the same message into one hit to mirror
    // ripgrep's behaviour (one match per session/message pair surfaces in
    // the UI; users expand the session to see all hits).
    if !seen.insert(format!("{}:{}", raw.session_id, raw.message_id)) {
        return None;
    }

    build_match_row(raw, text, kind, db_path)
}

fn part_text_matches(text: &str, mode: SearchMode<'_>, lower_query: Option<&str>) -> bool {
    match mode {
        SearchMode::Fixed => text.to_lowercase().contains(lower_query.unwrap_or("")),
        SearchMode::Regex(re) => re.is_match(text),
    }
}

/// Parse the message envelope and assemble the final match row. Returns
/// `None` when the envelope is malformed or the role is not user/assistant.
fn build_match_row(
    raw: RawPartRow,
    text: String,
    content_kind: ContentKind,
    db_path: &Path,
) -> Option<OpencodeMatchRow> {
    let msg_json = serde_json::from_str::<Value>(&raw.message_data).ok()?;
    let role = parse_message_role(&msg_json)?;
    let timestamp = message_created_at(&msg_json, raw.message_time);
    let session_file = PathBuf::from(synthetic_session_path(db_path, &raw.session_id));
    Some(OpencodeMatchRow {
        session_id: raw.session_id,
        message_id: raw.message_id,
        role,
        timestamp,
        text,
        content_kind,
        session_file,
    })
}

// Both queries inner-join `session` so orphaned `message`/`part` rows whose
// `session_id` has no corresponding `session` row are filtered out at the SQL
// layer. The previous code path looked up `OpencodeSession::from_db` per hit
// and `continue`d on None; the streaming path no longer does that lookup, so
// without this join we'd emit `<db>#<missing_session>` results that fail to
// open in tree mode. The `m.session_id = p.session_id` predicate also guards
// against the rare case where a part's `session_id` disagrees with its
// message's `session_id`.
const SQL_PART_SEARCH_FIXED: &str = r#"
    SELECT p.session_id   AS session_id,
           p.message_id   AS message_id,
           p.data         AS part_data,
           m.data         AS message_data,
           m.time_created AS message_time
    FROM   part p
    JOIN   message m ON m.id = p.message_id AND m.session_id = p.session_id
    JOIN   session s ON s.id = p.session_id
    WHERE  LOWER(p.data) LIKE ?1 ESCAPE '\'
    ORDER  BY p.time_created DESC
"#;

const SQL_PART_SEARCH_REGEX: &str = r#"
    SELECT p.session_id   AS session_id,
           p.message_id   AS message_id,
           p.data         AS part_data,
           m.data         AS message_data,
           m.time_created AS message_time
    FROM   part p
    JOIN   message m ON m.id = p.message_id AND m.session_id = p.session_id
    JOIN   session s ON s.id = p.session_id
    ORDER  BY p.time_created DESC
"#;

/// Render the user-visible text of a part for the search post-filter.
/// Returns `None` for structural parts (`step-start`, `step-finish`,
/// `snapshot`, `patch`) so they're skipped as match candidates.
pub fn render_part_text(json: &Value) -> Option<String> {
    render_search_part(json).map(|(_, text)| text)
}

fn render_search_part(json: &Value) -> Option<(ContentKind, String)> {
    let kind = match json.get("type")?.as_str()? {
        "text" => ContentKind::Text,
        "reasoning" => ContentKind::Thinking,
        "tool" => {
            return render_tool_state(json.get("state")?).map(|text| (ContentKind::Tool, text));
        }
        _ => return None,
    };
    json.get("text")
        .and_then(Value::as_str)
        .map(|text| (kind, text.to_string()))
}

/// A tool part's `input` and `output`, one per line; `None` when both are
/// missing or render empty.
fn render_tool_state(state: &Value) -> Option<String> {
    let mut out = String::new();
    if let Some(input) = state.get("input") {
        out.push_str(&tool_value_text(input));
    }
    if let Some(output) = tool_output(state) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&output);
    }
    (!out.is_empty()).then_some(out)
}

/// A string as is, any other JSON value serialized.
fn tool_value_text(value: &Value) -> String {
    match value.as_str() {
        Some(s) => s.to_string(),
        None => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn millis_to_datetime(ms: i64) -> Option<DateTime<Utc>> {
    if ms < 0 {
        return None;
    }
    let secs = ms / 1000;
    let nanos = ((ms % 1000) * 1_000_000) as u32;
    Utc.timestamp_opt(secs, nanos).single()
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod test_support {
    use rusqlite::Connection;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// An Opencode 2.x database: the 2.x tables ccs reads plus the 1.x tables
    /// every 2.x database keeps. Sessions:
    /// - `ses_NEW`: 2.x only, NULL title, assistant parts in `session_part`,
    ///   an `idle` message.
    /// - `ses_OLD`: copied, inline assistant content; its 1.x copy differs
    ///   (`Stale v1`) so a test can tell which side was read.
    /// - `ses_SKIP`: in `session_v2`, but the copy skipped its messages; they
    ///   are only in the 1.x tables.
    /// - `ses_UNCOPIED`: 1.x only, not copied yet.
    /// - `ses_GLOBAL`: no directory.
    pub(crate) fn build_v2_db_fixture() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("opencode.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE project (
                id TEXT PRIMARY KEY, worktree TEXT NOT NULL, vcs TEXT, name TEXT,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
            );
            CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, directory TEXT NOT NULL,
                title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
            );
            CREATE TABLE session_message (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL,
                seq INTEGER NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL
            );
            CREATE TABLE session_part (
                message_id TEXT NOT NULL, session_id TEXT NOT NULL, ordinal INTEGER NOT NULL,
                type TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL,
                PRIMARY KEY (message_id, ordinal)
            );
            CREATE TABLE session (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, slug TEXT NOT NULL DEFAULT '',
                directory TEXT, title TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
            );

            INSERT INTO project VALUES ('projAAA', '/tmp/myproj', 'git', 'myproj', 1, 2);

            INSERT INTO session_v2 VALUES ('ses_NEW', 'projAAA', '/tmp/myproj', NULL, 2050, 3000);
            INSERT INTO session_message VALUES
                ('msg_n1', 'ses_NEW', 'user', 0, 2100,
                 '{"text":"new question","time":{"created":2100}}'),
                ('msg_n2', 'ses_NEW', 'assistant', 1, 2200,
                 '{"agent":"build","content":[],"time":{"created":2200}}'),
                ('msg_n3', 'ses_NEW', 'idle', 2, 2300,
                 '{"outcome":"succeeded","time":{"created":2300}}');
            INSERT INTO session_part VALUES
                ('msg_n2', 'ses_NEW', 0, 'reasoning', 2200,
                 '{"type":"reasoning","text":"thinking hard"}'),
                ('msg_n2', 'ses_NEW', 1, 'text', 2200, '{"type":"text","text":"new answer"}'),
                ('msg_n2', 'ses_NEW', 2, 'tool', 2200,
                 '{"type":"tool","id":"call_1","name":"bash","state":{"status":"completed","input":{"cmd":"ls"},"content":[{"type":"text","text":"ran ls"}]}}');

            INSERT INTO session_v2 VALUES ('ses_OLD', 'projAAA', '/tmp/myproj', 'Migrated', 1050, 2000);
            INSERT INTO session_message VALUES
                ('msg_o1', 'ses_OLD', 'user', 0, 1100,
                 '{"text":"old question","time":{"created":1100}}'),
                ('msg_o2', 'ses_OLD', 'assistant', 1, 1200,
                 '{"content":[{"type":"text","text":"old answer"}],"time":{"created":1200}}');
            INSERT INTO session VALUES ('ses_OLD', 'projAAA', 'o', '/tmp/myproj', 'Stale v1', 1050, 2500);
            INSERT INTO message VALUES
                ('msg_o1', 'ses_OLD', 1100, 1100, '{"role":"user","time":{"created":1100}}'),
                ('msg_o2', 'ses_OLD', 1200, 1200, '{"role":"assistant","time":{"created":1200}}'),
                ('msg_o3', 'ses_OLD', 1250, 1250, '{"role":"assistant","time":{"created":1250}}');
            INSERT INTO part VALUES
                ('prt_o1', 'msg_o1', 'ses_OLD', 1100, 1100, '{"type":"text","text":"old question"}'),
                ('prt_o2', 'msg_o2', 'ses_OLD', 1200, 1200, '{"type":"text","text":"stale v1 answer"}'),
                ('prt_o3', 'msg_o3', 'ses_OLD', 1250, 1250, '{"type":"text","text":"stale v1 extra"}');

            INSERT INTO session_v2 VALUES ('ses_SKIP', 'projAAA', '/tmp/myproj', 'Skipped copy', 1250, 1500);
            INSERT INTO session VALUES ('ses_SKIP', 'projAAA', 's', '/tmp/myproj', 'Skipped copy', 1250, 1500);
            INSERT INTO message VALUES
                ('msg_s1', 'ses_SKIP', 1300, 1300, '{"role":"user","time":{"created":1300}}'),
                ('msg_s2', 'ses_SKIP', 1400, 1400, '{"role":"assistant","time":{"created":1400}}');
            INSERT INTO part VALUES
                ('prt_s1', 'msg_s1', 'ses_SKIP', 1300, 1300, '{"type":"text","text":"skipped question"}'),
                ('prt_s2', 'msg_s2', 'ses_SKIP', 1400, 1400, '{"type":"text","text":"skipped answer"}');

            INSERT INTO session VALUES ('ses_UNCOPIED', 'projAAA', 'u', '/tmp/myproj', 'Not copied yet', 850, 1000);
            INSERT INTO message VALUES
                ('msg_u1', 'ses_UNCOPIED', 900, 900, '{"role":"user","time":{"created":900}}'),
                ('msg_u2', 'ses_UNCOPIED', 950, 950, '{"role":"assistant","time":{"created":950}}');
            INSERT INTO part VALUES
                ('prt_u1', 'msg_u1', 'ses_UNCOPIED', 900, 900, '{"type":"text","text":"uncopied question"}'),
                ('prt_u2', 'msg_u2', 'ses_UNCOPIED', 950, 950, '{"type":"text","text":"uncopied answer"}');

            INSERT INTO session_v2 VALUES ('ses_GLOBAL', 'projAAA', '', 'global noise', 1, 2);
            "#,
        )
        .unwrap();
        (dir, db_path)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::build_v2_db_fixture;
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;

    /// Build a minimal Opencode SQLite database on disk and return
    /// `(tempdir, db_path)`.
    pub(crate) fn build_db_fixture() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("opencode.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE project (
                id TEXT PRIMARY KEY,
                worktree TEXT NOT NULL,
                vcs TEXT,
                name TEXT,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                slug TEXT NOT NULL DEFAULT '',
                directory TEXT,
                title TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            "#,
        )
        .unwrap();

        // One project with two sessions; one of those is a no-directory
        // "global" session that list_sessions_for_recent must skip.
        conn.execute(
            "INSERT INTO project VALUES ('projAAA', '/tmp/myproj', 'git', 'myproj', 1, 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('ses_TEST', 'projAAA', 'curious-star', '/tmp/myproj', \
             'Test conversation', 1769762431585, 1769762509666)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('ses_GLOBAL', 'projAAA', 'g', '', 'global noise', 1, 2)",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO message VALUES ('msg_user1', 'ses_TEST', 1769762431591, 1769762431591, ?1)",
            [r#"{"role":"user","time":{"created":1769762431591}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_asst1', 'ses_TEST', 1769762431596, 1769762431596, ?1)",
            [r#"{"role":"assistant","parentID":"msg_user1","time":{"created":1769762431596}}"#],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO part VALUES ('prt_001', 'msg_user1', 'ses_TEST', 1, 1, ?1)",
            [r#"{"type":"text","text":"Hello opencode"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('prt_002', 'msg_asst1', 'ses_TEST', 2, 2, ?1)",
            [r#"{"type":"step-start","snapshot":"abc"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('prt_003', 'msg_asst1', 'ses_TEST', 3, 3, ?1)",
            [r#"{"type":"text","text":"Sure thing"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('prt_004', 'msg_asst1', 'ses_TEST', 4, 4, ?1)",
            [r#"{"type":"tool","tool":"grep","state":{"input":{"pattern":"foo"},"output":"matched 3 lines"}}"#],
        )
        .unwrap();

        (dir, db_path)
    }

    #[test]
    fn test_is_opencode_session_path_detects_db() {
        assert!(is_opencode_session_path(
            "/home/u/.local/share/opencode/opencode.db#ses_x"
        ));
        assert!(is_opencode_session_path(
            "/home/u/.local/share/opencode/opencode.db"
        ));
        assert!(!is_opencode_session_path(
            "/home/u/.claude/projects/foo/abc.jsonl"
        ));
    }

    #[test]
    fn test_is_opencode_db_filename_accepts_channel_suffixed_names() {
        assert!(is_opencode_db_filename("opencode.db"));
        assert!(is_opencode_db_filename("opencode-dev.db"));
        assert!(is_opencode_db_filename("opencode-canary.db"));
        assert!(is_opencode_db_filename("opencode-feature.branch.db"));
        assert!(!is_opencode_db_filename("opencode.db.backup"));
        assert!(!is_opencode_db_filename("opencode.dbtest"));
        assert!(!is_opencode_db_filename("my-opencode.db"));
        assert!(!is_opencode_db_filename("opencode2.db"));
        assert!(!is_opencode_db_filename(".db"));
    }

    #[test]
    fn test_is_opencode_session_path_accepts_channel_suffixed_db() {
        assert!(is_opencode_session_path(
            "/home/u/.local/share/opencode/opencode-dev.db#ses_x"
        ));
        assert!(is_opencode_session_path(
            "/home/u/.local/share/opencode/opencode-beta.db"
        ));
    }

    #[test]
    fn test_is_opencode_session_path_rejects_substring_lookalikes() {
        assert!(!is_opencode_session_path(
            "/home/u/.local/share/opencode/opencode.db.backup"
        ));
        assert!(!is_opencode_session_path(
            "/home/u/.local/share/opencode/opencode.dbtest"
        ));
        assert!(!is_opencode_session_path(
            "/home/u/.local/share/opencode/opencode.db.backup#ses_x"
        ));
        assert!(!is_opencode_session_path(
            "/home/u/my-opencode.db-archive/notes.txt"
        ));
    }

    #[test]
    fn test_parse_session_path_rejects_substring_lookalikes() {
        assert!(parse_session_path("/x/prefix-opencode.db#ses_x").is_none());
        assert!(parse_session_path("/x/opencode.db.backup#ses_x").is_none());
    }

    #[test]
    fn test_parse_session_path_round_trip() {
        let db = PathBuf::from("/x/opencode.db");
        let synth = synthetic_session_path(&db, "ses_42");
        let (parsed_db, sid) = parse_session_path(&synth).unwrap();
        assert_eq!(parsed_db, db);
        assert_eq!(sid, "ses_42");
        assert!(parse_session_path("/not/even/a/db.jsonl#abc").is_none());
    }

    fn path_string(path: &Path) -> String {
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn test_storage_root_honours_xdg_data_home() {
        let tmp = TempDir::new().unwrap();
        let opencode_dir = tmp.path().join("opencode");
        std::fs::create_dir_all(&opencode_dir).unwrap();
        std::fs::write(opencode_dir.join("opencode.db"), b"").unwrap();

        let resolved = storage_root_from(None, Some(path_string(tmp.path())), None);
        assert_eq!(
            resolved.as_deref(),
            Some(opencode_dir.as_path()),
            "XDG_DATA_HOME should resolve to <xdg>/opencode when that directory exists"
        );
    }

    #[test]
    fn test_storage_root_opencode_data_wins_over_xdg() {
        let xdg_tmp = TempDir::new().unwrap();
        let xdg_opencode = xdg_tmp.path().join("opencode");
        std::fs::create_dir_all(&xdg_opencode).unwrap();
        std::fs::write(xdg_opencode.join("opencode.db"), b"").unwrap();

        let oc_tmp = TempDir::new().unwrap();
        std::fs::write(oc_tmp.path().join("opencode.db"), b"").unwrap();

        let resolved = storage_root_from(
            Some(path_string(oc_tmp.path())),
            Some(path_string(xdg_tmp.path())),
            None,
        );
        assert_eq!(
            resolved.as_deref(),
            Some(oc_tmp.path()),
            "OPENCODE_DATA must take precedence over XDG_DATA_HOME"
        );
    }

    #[test]
    fn test_list_sessions_for_recent_skips_empty_directory() {
        let (_dir, db) = build_db_fixture();
        let sessions = list_sessions_for_recent(&db, 10);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "ses_TEST");
        assert_eq!(sessions[0].title, "Test conversation");
        assert_eq!(sessions[0].directory.as_deref(), Some("/tmp/myproj"));
    }

    #[test]
    fn test_session_from_file_uses_synthetic_path() {
        let (_dir, db) = build_db_fixture();
        let synth = synthetic_session_path(&db, "ses_TEST");
        let session = OpencodeSession::from_file(Path::new(&synth)).unwrap();
        assert_eq!(session.id, "ses_TEST");
        assert_eq!(session.project_id, "projAAA");
        assert_eq!(session.title, "Test conversation");
    }

    #[test]
    fn test_read_project_label_prefers_name() {
        let (_dir, db) = build_db_fixture();
        // name was inserted as 'myproj' so it should win over the worktree basename
        assert_eq!(
            read_project_label(&db, "projAAA").as_deref(),
            Some("myproj")
        );
    }

    #[test]
    fn test_load_messages_orders_by_time_and_renders_parts() {
        let (_dir, db) = build_db_fixture();
        let messages = load_messages(&db, "ses_TEST");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].id, "msg_user1");
        assert_eq!(messages[0].role, MessageRole::User);
        assert_eq!(
            messages[0].content_blocks,
            vec![ContentBlock::Text("Hello opencode".to_string())]
        );
        assert_eq!(messages[1].id, "msg_asst1");
        assert!(matches!(
            messages[1].content_blocks.first(),
            Some(ContentBlock::Text(_))
        ));
        // tool + tool_result emitted from a single tool part
        assert!(
            messages[1]
                .content_blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { name, .. } if name == "grep"))
        );
        assert!(
            messages[1]
                .content_blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolResult(_)))
        );
    }

    #[test]
    fn reasoning_and_blank_parts_load_messages_keeps_only_visible_text() {
        let (_dir, db) = build_db_fixture();
        let conn = Connection::open(&db).unwrap();
        for (id, data) in [
            (
                "prt_r1",
                r#"{"type":"reasoning","text":"weighing options"}"#,
            ),
            ("prt_r2", r#"{"type":"reasoning","text":"  \n"}"#),
            ("prt_t2", r#"{"type":"text","text":"   "}"#),
            ("prt_nt", r#"{"text":"typeless"}"#),
        ] {
            conn.execute(
                "INSERT INTO part VALUES (?1, 'msg_asst1', 'ses_TEST', 9, 9, ?2)",
                [id, data],
            )
            .unwrap();
        }

        let messages = load_messages(&db, "ses_TEST");
        let blocks = &messages[1].content_blocks;
        assert!(blocks.contains(&ContentBlock::Thinking("weighing options".to_string())));
        assert_eq!(
            blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::Thinking(_)))
                .count(),
            1,
            "{blocks:?}"
        );
        assert_eq!(
            blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::Text(_)))
                .collect::<Vec<_>>(),
            [&ContentBlock::Text("Sure thing".to_string())]
        );
    }

    #[test]
    fn test_load_messages_missing_db_returns_empty() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("opencode.db"); // never created on disk
        assert!(load_messages(&db, "ses_TEST").is_empty());
    }

    #[test]
    fn test_load_messages_unknown_session_returns_empty() {
        let (_dir, db) = build_db_fixture();
        assert!(load_messages(&db, "ses_NOPE").is_empty());
    }

    #[test]
    fn test_load_messages_skips_malformed_and_non_chat_rows() {
        // A message with invalid JSON data, a message with a non-user/assistant
        // role, and a part with invalid JSON must all be dropped without
        // affecting the well-formed rows.
        let (_dir, db) = build_db_fixture();
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_bad', 'ses_TEST', 5, 5, 'not-json')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_sys', 'ses_TEST', 6, 6, ?1)",
            [r#"{"role":"system","time":{"created":6}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('prt_bad', 'msg_user1', 'ses_TEST', 9, 9, 'not-json')",
            [],
        )
        .unwrap();

        let messages = load_messages(&db, "ses_TEST");
        assert_eq!(
            messages.len(),
            2,
            "malformed and non-user/assistant rows must be skipped"
        );
        assert!(
            messages
                .iter()
                .all(|m| m.id != "msg_bad" && m.id != "msg_sys")
        );
    }

    #[test]
    fn test_load_messages_falls_back_to_row_timestamp() {
        // A message whose JSON envelope has no `time.created` must fall back
        // to the row's `time_created` column.
        let (_dir, db) = build_db_fixture();
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_late', 'ses_TEST', 1769762600000, 1769762600000, ?1)",
            [r#"{"role":"user"}"#],
        )
        .unwrap();

        let messages = load_messages(&db, "ses_TEST");
        let late = messages.iter().find(|m| m.id == "msg_late").unwrap();
        assert_eq!(late.created_at, millis_to_datetime(1769762600000).unwrap());
    }

    #[test]
    fn test_materialize_session_builds_linear_chain() {
        let (_dir, db) = build_db_fixture();
        let session =
            OpencodeSession::from_file(Path::new(&synthetic_session_path(&db, "ses_TEST")))
                .unwrap();
        let (sid, records) = materialize_session(&session).unwrap();
        assert_eq!(sid, "ses_TEST");
        assert_eq!(records.len(), 2);

        match &records[1].0 {
            SessionRecord::Message {
                uuid, parent_uuid, ..
            } => {
                assert_eq!(uuid.as_deref(), Some("msg_asst1"));
                assert_eq!(
                    parent_uuid.as_deref(),
                    Some("msg_user1"),
                    "second message must chain to the first"
                );
            }
            other => panic!("expected Message, got {:?}", other),
        }
    }

    /// Drain `search_parts_streaming` into a `Vec` for test assertions.
    fn collect_search(db: &Path, query: &str, mode: SearchMode<'_>) -> Vec<OpencodeMatchRow> {
        let cancel = AtomicBool::new(false);
        let mut out = Vec::new();
        search_parts_streaming(db, query, mode, &cancel, |row| {
            out.push(row);
            ControlFlow::Continue(())
        })
        .expect("search_parts_streaming failed");
        out
    }

    #[test]
    fn test_search_parts_returns_text_hits() {
        let (_dir, db) = build_db_fixture();
        let hits = collect_search(&db, "Hello opencode", SearchMode::Fixed);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "ses_TEST");
        assert_eq!(hits[0].message_id, "msg_user1");
        assert!(hits[0].text.contains("Hello opencode"));
        assert_eq!(hits[0].role, MessageRole::User);
        // Synthetic path is built from the DB path + session id.
        assert!(
            hits[0]
                .session_file
                .to_string_lossy()
                .ends_with("#ses_TEST")
        );
    }

    #[test]
    fn test_search_parts_finds_tool_output() {
        let (_dir, db) = build_db_fixture();
        let hits = collect_search(&db, "matched 3 lines", SearchMode::Fixed);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "msg_asst1");
        assert_eq!(hits[0].role, MessageRole::Assistant);
    }

    #[test]
    fn test_search_parts_ignores_structural_match() {
        // The step-start part has snapshot=abc; a query for "abc" hits the
        // JSON envelope via LIKE but render_part_text returns None for
        // step-start, so the post-filter drops it.
        let (_dir, db) = build_db_fixture();
        let hits = collect_search(&db, "abc", SearchMode::Fixed);
        assert!(hits.is_empty());
    }

    #[test]
    fn test_search_parts_case_insensitive() {
        let (_dir, db) = build_db_fixture();
        let hits = collect_search(&db, "HELLO OPENCODE", SearchMode::Fixed);
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn test_search_parts_regex_matches_whitespace_pattern() {
        // The regression the LIKE-only prefilter caused: `hello\s+opencode`
        // would be turned into a literal LIKE pattern and never match the
        // text `Hello opencode` (which has a real space, not `\s+`).
        let (_dir, db) = build_db_fixture();
        let re = regex::RegexBuilder::new(r"hello\s+opencode")
            .case_insensitive(true)
            .build()
            .unwrap();
        let hits = collect_search(&db, r"hello\s+opencode", SearchMode::Regex(&re));
        assert_eq!(hits.len(), 1, "regex must match across the whitespace");
        assert_eq!(hits[0].session_id, "ses_TEST");
    }

    #[test]
    fn test_search_parts_regex_does_not_short_circuit_on_envelope() {
        // The LIKE prefilter happens to match JSON keys like `"text"` for the
        // query `text`, but a regex search should rely on render_part_text
        // (user-visible content) — not on envelope substrings. Pattern
        // `^Hello` should match only the user message, not the assistant's
        // `Sure thing` or the tool output.
        let (_dir, db) = build_db_fixture();
        let re = regex::Regex::new("^Hello").unwrap();
        let hits = collect_search(&db, "^Hello", SearchMode::Regex(&re));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "msg_user1");
    }

    #[test]
    fn test_search_parts_streaming_honours_break() {
        // Build a DB with multiple matching messages and assert the callback
        // can stop iteration early via `ControlFlow::Break`.
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("opencode.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL, vcs TEXT,
                name TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
            CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                slug TEXT NOT NULL DEFAULT '', directory TEXT, title TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
            CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
            CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL, data TEXT NOT NULL);
            INSERT INTO project VALUES ('p', '/tmp/p', 'git', 'p', 1, 2);
            INSERT INTO session VALUES ('s', 'p', '', '/tmp/p', 't', 1, 2);
            "#,
        )
        .unwrap();
        for i in 0..5 {
            let mid = format!("m{i}");
            conn.execute(
                "INSERT INTO message VALUES (?1, 's', ?2, ?2, ?3)",
                rusqlite::params![mid, 100 + i, r#"{"role":"user","time":{"created":100}}"#],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part VALUES (?1, ?2, 's', ?3, ?3, ?4)",
                rusqlite::params![
                    format!("p{i}"),
                    mid,
                    100 + i,
                    r#"{"type":"text","text":"findme"}"#
                ],
            )
            .unwrap();
        }

        let cancel = AtomicBool::new(false);
        let mut seen = 0usize;
        search_parts_streaming(&db_path, "findme", SearchMode::Fixed, &cancel, |_row| {
            seen += 1;
            if seen >= 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .expect("streaming should succeed");
        assert_eq!(seen, 2, "callback must stop after Break");
    }

    #[test]
    fn test_list_sessions_for_recent_msg_count_matches_load_messages() {
        let (_dir, db) = build_db_fixture();
        let summaries = list_sessions_for_recent(&db, 10);
        assert_eq!(
            summaries.len(),
            1,
            "global-directory session must be skipped"
        );
        let summary = &summaries[0];
        assert_eq!(summary.id, "ses_TEST");
        assert_eq!(summary.project_label.as_deref(), Some("myproj"));
        assert_eq!(summary.directory.as_deref(), Some("/tmp/myproj"));

        let loaded = load_messages(&db, "ses_TEST");
        assert_eq!(
            summary.message_count,
            loaded.len(),
            "msg_count from list_sessions_for_recent must match load_messages.len()"
        );
    }

    #[test]
    fn unreadable_rows_list_and_load_skip_them_and_keep_the_rest() {
        let (_dir, db) = build_db_fixture();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO session VALUES ('ses_BROKEN', 'projAAA', '', '/tmp/myproj', 't', 1, 'soon');
             INSERT INTO message VALUES ('msg_broken', 'ses_TEST', 'soon', 1, '{\"role\":\"user\"}');
             INSERT INTO part VALUES ('prt_blob', 'msg_user1', 'ses_TEST', 9, 9, X'00');",
        )
        .unwrap();

        let ids: Vec<String> = list_sessions_for_recent(&db, 10)
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["ses_TEST"]);

        let messages = load_messages(&db, "ses_TEST");
        let ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["msg_user1", "msg_asst1"]);
        assert_eq!(
            messages[0].content_blocks,
            vec![ContentBlock::Text("Hello opencode".to_string())]
        );
    }

    #[test]
    fn db_without_tables_list_and_load_return_nothing() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("opencode.db");
        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TABLE other (x INTEGER);")
            .unwrap();
        assert!(list_sessions_for_recent(&db, 10).is_empty());
        assert!(load_messages(&db, "ses_TEST").is_empty());
    }

    #[test]
    fn db_without_part_table_load_messages_keeps_messages_without_content() {
        let (_dir, db) = build_db_fixture();
        Connection::open(&db)
            .unwrap()
            .execute_batch("DROP TABLE part;")
            .unwrap();
        let messages = load_messages(&db, "ses_TEST");
        assert_eq!(messages.len(), 2);
        assert!(messages.iter().all(|m| m.content_blocks.is_empty()));
    }

    #[test]
    fn test_list_sessions_for_recent_honours_limit() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("opencode.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL, vcs TEXT,
                name TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
            CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                slug TEXT NOT NULL DEFAULT '', directory TEXT, title TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
            CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
            CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL, data TEXT NOT NULL);
            INSERT INTO project VALUES ('p', '/tmp/p', 'git', 'p', 1, 2);
            "#,
        )
        .unwrap();
        for i in 0..5 {
            conn.execute(
                "INSERT INTO session VALUES (?1, 'p', '', '/tmp/p', ?2, ?3, ?3)",
                rusqlite::params![format!("ses_{i}"), format!("title-{i}"), 1_000 + i as i64],
            )
            .unwrap();
        }

        let summaries = list_sessions_for_recent(&db_path, 2);
        assert_eq!(summaries.len(), 2, "LIMIT must cap the returned rows");
        // ORDER BY time_updated DESC — the newest two are ses_4 and ses_3.
        assert_eq!(summaries[0].id, "ses_4");
        assert_eq!(summaries[1].id, "ses_3");
    }

    #[test]
    fn test_search_parts_streaming_skips_orphaned_session_rows() {
        // Build a DB with two messages whose `session_id` references a
        // non-existent session row, plus one message tied to a real session.
        // Only the real-session hit must surface — the orphans would later
        // fail to open in tree mode (OpencodeSession::from_file would return
        // None) and produce a "Failed to load Opencode session" error.
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("opencode.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL, vcs TEXT,
                name TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
            CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                slug TEXT NOT NULL DEFAULT '', directory TEXT, title TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
            CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
            CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL, data TEXT NOT NULL);
            INSERT INTO project VALUES ('p', '/tmp/p', 'git', 'p', 1, 2);
            INSERT INTO session VALUES ('ses_REAL', 'p', '', '/tmp/p', 't', 1, 2);
            -- Orphan: references ses_GHOST which has no row in `session`.
            INSERT INTO message VALUES ('m_orphan', 'ses_GHOST', 100, 100,
                '{"role":"user","time":{"created":100}}');
            INSERT INTO part VALUES ('p_orphan', 'm_orphan', 'ses_GHOST', 100, 100,
                '{"type":"text","text":"findme"}');
            -- Real hit: session row exists, so it must surface.
            INSERT INTO message VALUES ('m_real', 'ses_REAL', 200, 200,
                '{"role":"user","time":{"created":200}}');
            INSERT INTO part VALUES ('p_real', 'm_real', 'ses_REAL', 200, 200,
                '{"type":"text","text":"findme"}');
            "#,
        )
        .unwrap();

        let hits = collect_search(&db_path, "findme", SearchMode::Fixed);
        assert_eq!(
            hits.len(),
            1,
            "orphaned session_id must be filtered out by the session JOIN"
        );
        assert_eq!(hits[0].session_id, "ses_REAL");
    }

    #[test]
    fn test_search_parts_streaming_respects_cancel() {
        let (_dir, db) = build_db_fixture();
        let cancel = AtomicBool::new(true);
        let err = search_parts_streaming(&db, "Hello", SearchMode::Fixed, &cancel, |_row| {
            ControlFlow::Continue(())
        });
        assert_eq!(err.err().as_deref(), Some("cancelled"));
    }

    #[test]
    fn render_part_text_when_tool_input_and_output_then_one_per_line() {
        let part = serde_json::json!({
            "type": "tool",
            "state": {"input": {"pattern": "foo"}, "output": ["a", 1]}
        });
        assert_eq!(
            render_part_text(&part).as_deref(),
            Some("{\"pattern\":\"foo\"}\n[\"a\",1]")
        );
        let output_only = serde_json::json!({"type": "tool", "state": {"output": "done"}});
        assert_eq!(render_part_text(&output_only).as_deref(), Some("done"));
    }

    #[test]
    fn render_part_text_when_tool_state_empty_or_structural_part_then_none() {
        let empty = serde_json::json!({"type": "tool", "state": {}});
        assert_eq!(render_part_text(&empty), None);
        let no_state = serde_json::json!({"type": "tool"});
        assert_eq!(render_part_text(&no_state), None);
        let step = serde_json::json!({"type": "step-start"});
        assert_eq!(render_part_text(&step), None);
    }

    fn v2_completed_bash_part() -> Value {
        serde_json::json!({
            "type": "tool",
            "name": "bash",
            "state": {
                "status": "completed",
                "input": {"cmd": "ls"},
                "content": [
                    {"type": "text", "text": "a.txt"},
                    {"type": "file", "uri": "media:x", "mime": "image/png"}
                ]
            }
        })
    }

    #[test]
    fn v2_completed_tool_part_render_part_text_input_and_content_text_one_per_line() {
        assert_eq!(
            render_part_text(&v2_completed_bash_part()).as_deref(),
            Some("{\"cmd\":\"ls\"}\na.txt")
        );
    }

    #[test]
    fn v2_failed_tool_part_without_content_render_part_text_error_message_is_the_output() {
        let part = serde_json::json!({
            "type": "tool",
            "name": "bash",
            "state": {"status": "error", "input": {}, "error": {"type": "x", "message": "boom"}}
        });
        let text = render_part_text(&part).unwrap();
        assert!(text.ends_with("boom"), "{text}");
    }

    #[test]
    fn v2_streaming_tool_part_push_blocks_string_input_kept_and_no_result_block() {
        let part = serde_json::json!({
            "type": "tool",
            "name": "bash",
            "state": {"status": "streaming", "input": "{\"cm"}
        });
        let mut blocks = Vec::new();
        push_blocks_from_part(&part, &mut blocks);
        assert_eq!(
            blocks,
            vec![ContentBlock::ToolUse {
                name: "bash".into(),
                input: "{\"cm".into()
            }]
        );
    }

    fn write_conn(db: &Path) -> Connection {
        Connection::open(db).unwrap()
    }

    fn detect_at(db: &Path) -> Option<Schema> {
        detect(&open_db(db).unwrap())
    }

    fn block_texts(messages: &[OpencodeMessage]) -> Vec<String> {
        messages
            .iter()
            .flat_map(|m| m.content_blocks.iter())
            .map(|b| format!("{b:?}"))
            .collect()
    }

    #[test]
    fn v2_db_detect_v2_with_session_part_and_v1_tables() {
        let (_dir, db) = build_v2_db_fixture();
        assert_eq!(
            detect_at(&db),
            Some(Schema::V2 {
                session_part: true,
                v1_tables: true
            })
        );
    }

    #[test]
    fn v2_db_without_session_part_detect_session_part_false() {
        let (_dir, db) = build_v2_db_fixture();
        write_conn(&db)
            .execute_batch("DROP TABLE session_part")
            .unwrap();
        assert_eq!(
            detect_at(&db),
            Some(Schema::V2 {
                session_part: false,
                v1_tables: true
            })
        );
    }

    #[test]
    fn v1_db_detect_v1() {
        let (_dir, db) = build_db_fixture();
        assert_eq!(detect_at(&db), Some(Schema::V1));
    }

    #[test]
    fn file_that_is_not_a_database_detect_none() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("opencode.db");
        std::fs::write(&db, "this is not a sqlite database, just some text").unwrap();
        assert_eq!(detect_at(&db), None);
    }

    #[test]
    fn v2_session_with_part_rows_load_messages_user_text_then_reasoning_text_and_tool_blocks() {
        let (_dir, db) = build_v2_db_fixture();
        let messages = load_messages(&db, "ses_NEW");
        let ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["msg_n1", "msg_n2"]);
        assert_eq!(messages[0].role, MessageRole::User);
        assert_eq!(messages[1].role, MessageRole::Assistant);
        assert_eq!(
            messages[0].content_blocks,
            vec![ContentBlock::Text("new question".into())]
        );
        assert_eq!(
            messages[1].content_blocks,
            vec![
                ContentBlock::Thinking("thinking hard".into()),
                ContentBlock::Text("new answer".into()),
                ContentBlock::ToolUse {
                    name: "bash".into(),
                    input: "{\"cmd\":\"ls\"}".into()
                },
                ContentBlock::ToolResult("ran ls".into()),
            ]
        );
    }

    #[test]
    fn v2_migrated_session_with_a_stale_v1_copy_load_messages_v2_content_only() {
        let (_dir, db) = build_v2_db_fixture();
        let messages = load_messages(&db, "ses_OLD");
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[1].content_blocks,
            vec![ContentBlock::Text("old answer".into())]
        );
        assert!(
            block_texts(&messages)
                .iter()
                .all(|b| !b.contains("stale v1")),
            "{messages:?}"
        );
    }

    #[test]
    fn v2_session_the_copy_skipped_load_messages_v1_messages() {
        let (_dir, db) = build_v2_db_fixture();
        let messages = load_messages(&db, "ses_SKIP");
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[0].content_blocks,
            vec![ContentBlock::Text("skipped question".into())]
        );
        assert_eq!(
            messages[1].content_blocks,
            vec![ContentBlock::Text("skipped answer".into())]
        );
    }

    #[test]
    fn v1_session_not_copied_yet_load_messages_v1_messages() {
        let (_dir, db) = build_v2_db_fixture();
        let messages = load_messages(&db, "ses_UNCOPIED");
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[0].content_blocks,
            vec![ContentBlock::Text("uncopied question".into())]
        );
    }

    #[test]
    fn v2_assistant_with_part_rows_and_inline_content_load_messages_parts_first_then_inline() {
        let (_dir, db) = build_v2_db_fixture();
        write_conn(&db)
            .execute_batch(
                r#"
                INSERT INTO session_message VALUES ('msg_n4', 'ses_NEW', 'assistant', 3, 2400,
                    '{"content":[{"type":"text","text":"i"}],"time":{"created":2400}}');
                INSERT INTO session_part VALUES ('msg_n4', 'ses_NEW', 0, 'text', 2400,
                    '{"type":"text","text":"p"}');
                "#,
            )
            .unwrap();
        let messages = load_messages(&db, "ses_NEW");
        assert_eq!(messages.len(), 3);
        assert_eq!(
            messages[2].content_blocks,
            vec![
                ContentBlock::Text("p".into()),
                ContentBlock::Text("i".into())
            ]
        );
    }

    fn add_bad_v2_rows(db: &Path) {
        write_conn(db)
            .execute_batch(
                r#"
                INSERT INTO session_message VALUES
                    ('msg_bad_u', 'ses_NEW', 'user', 3, 2400, 'not json'),
                    ('msg_bad_a', 'ses_NEW', 'assistant', 4, 2500, 'not json');
                INSERT INTO session_part VALUES ('msg_n2', 'ses_NEW', 3, 'text', 2200, 'not json');
                "#,
            )
            .unwrap();
    }

    #[test]
    fn v2_rows_with_bad_json_load_messages_bad_rows_skipped_and_the_rest_kept() {
        let (_dir, db) = build_v2_db_fixture();
        add_bad_v2_rows(&db);
        let messages = load_messages(&db, "ses_NEW");
        let ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["msg_n1", "msg_n2"]);
        assert_eq!(messages[1].content_blocks.len(), 4);
    }

    #[test]
    fn v2_db_without_session_part_load_messages_user_text_and_inline_content_kept() {
        let (_dir, db) = build_v2_db_fixture();
        write_conn(&db)
            .execute_batch("DROP TABLE session_part")
            .unwrap();
        let new = load_messages(&db, "ses_NEW");
        assert_eq!(
            new[0].content_blocks,
            vec![ContentBlock::Text("new question".into())]
        );
        assert_eq!(new[1].content_blocks, vec![]);
        let old = load_messages(&db, "ses_OLD");
        assert_eq!(
            old[1].content_blocks,
            vec![ContentBlock::Text("old answer".into())]
        );
    }

    #[test]
    fn v2_db_with_null_title_session_from_db_found_with_empty_title() {
        let (_dir, db) = build_v2_db_fixture();
        let session = OpencodeSession::from_db(&db, "ses_NEW").unwrap();
        assert_eq!(session.title, "");
        assert_eq!(session.directory.as_deref(), Some("/tmp/myproj"));
    }

    #[test]
    fn v2_migrated_session_with_a_stale_v1_copy_session_from_db_v2_row_wins() {
        let (_dir, db) = build_v2_db_fixture();
        let session = OpencodeSession::from_db(&db, "ses_OLD").unwrap();
        assert_eq!(session.title, "Migrated");
    }

    #[test]
    fn v1_session_not_copied_yet_session_from_db_found() {
        let (_dir, db) = build_v2_db_fixture();
        let session = OpencodeSession::from_db(&db, "ses_UNCOPIED").unwrap();
        assert_eq!(session.title, "Not copied yet");
    }

    #[test]
    fn v2_db_list_sessions_for_recent_newest_first_without_global_and_without_duplicates() {
        let (_dir, db) = build_v2_db_fixture();
        let sessions = list_sessions_for_recent(&db, 10);
        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["ses_NEW", "ses_OLD", "ses_SKIP", "ses_UNCOPIED"]);
        let counts: Vec<usize> = sessions.iter().map(|s| s.message_count).collect();
        assert_eq!(counts, [2, 2, 2, 2]);
        assert!(
            sessions
                .iter()
                .all(|s| s.project_label.as_deref() == Some("myproj"))
        );
    }

    #[test]
    fn v2_db_count_messages_per_session_source() {
        let (_dir, db) = build_v2_db_fixture();
        for id in ["ses_NEW", "ses_OLD", "ses_SKIP", "ses_UNCOPIED"] {
            assert_eq!(count_messages(&db, id), Some(2), "{id}");
        }
        let (_dir1, v1_db) = build_db_fixture();
        assert_eq!(count_messages(&v1_db, "ses_TEST"), Some(2));
        assert_eq!(
            count_messages(Path::new("/definitely/missing/opencode.db"), "x"),
            None
        );
    }

    #[test]
    fn v2_rows_with_bad_json_count_messages_and_recent_count_equal_to_loaded_messages() {
        let (_dir, db) = build_v2_db_fixture();
        add_bad_v2_rows(&db);
        let loaded = load_messages(&db, "ses_NEW").len();
        assert_eq!(loaded, 2);
        assert_eq!(count_messages(&db, "ses_NEW"), Some(loaded));
        let recent = list_sessions_for_recent(&db, 10);
        let new = recent.iter().find(|s| s.id == "ses_NEW").unwrap();
        assert_eq!(new.message_count, loaded);
    }

    fn session_ids(rows: &[OpencodeMatchRow]) -> Vec<&str> {
        rows.iter().map(|r| r.session_id.as_str()).collect()
    }

    fn regex_search(db: &Path, pattern: &str) -> Vec<OpencodeMatchRow> {
        let re = regex::Regex::new(pattern).unwrap();
        collect_search(db, pattern, SearchMode::Regex(&re))
    }

    #[test]
    fn v2_db_fixed_search_for_user_text_hit_in_new_session_as_user() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = collect_search(&db, "new question", SearchMode::Fixed);
        assert_eq!(session_ids(&rows), ["ses_NEW"]);
        assert_eq!(rows[0].role, MessageRole::User);
    }

    #[test]
    fn v2_db_fixed_search_for_part_text_hit_as_assistant() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = collect_search(&db, "NEW ANSWER", SearchMode::Fixed);
        assert_eq!(session_ids(&rows), ["ses_NEW"]);
        assert_eq!(rows[0].role, MessageRole::Assistant);
    }

    #[test]
    fn v2_tool_and_text_both_match_when_text_only_then_text_survives_deduplication() {
        let (_dir, db) = build_v2_db_fixture();
        let re = regex::Regex::new("new answer|ran ls|thinking hard").unwrap();
        let cancel = AtomicBool::new(false);
        let mut hits = Vec::new();
        search_parts_filtered(&db, "", SearchMode::Regex(&re), true, &cancel, |row| {
            hits.push(row);
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "new answer");
        assert_eq!(hits[0].content_kind, ContentKind::Text);
    }

    #[test]
    fn v2_db_fixed_search_for_tool_content_hit() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = collect_search(&db, "ran ls", SearchMode::Fixed);
        assert_eq!(session_ids(&rows), ["ses_NEW"]);
    }

    #[test]
    fn v2_db_fixed_search_for_inline_content_hit_in_migrated_session_once() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = collect_search(&db, "old answer", SearchMode::Fixed);
        assert_eq!(session_ids(&rows), ["ses_OLD"]);
    }

    #[test]
    fn v2_migrated_session_with_a_stale_v1_copy_fixed_search_for_stale_text_no_hit() {
        let (_dir, db) = build_v2_db_fixture();
        assert!(collect_search(&db, "stale v1", SearchMode::Fixed).is_empty());
    }

    #[test]
    fn v2_session_the_copy_skipped_fixed_search_hit_from_v1_tables() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = collect_search(&db, "skipped answer", SearchMode::Fixed);
        assert_eq!(session_ids(&rows), ["ses_SKIP"]);
        assert_eq!(rows[0].role, MessageRole::Assistant);
    }

    #[test]
    fn v1_session_not_copied_yet_fixed_search_hit() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = collect_search(&db, "uncopied question", SearchMode::Fixed);
        assert_eq!(session_ids(&rows), ["ses_UNCOPIED"]);
        assert_eq!(rows[0].role, MessageRole::User);
    }

    #[test]
    fn v2_db_regex_search_hits_newest_first() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = regex_search(&db, "question");
        assert_eq!(
            session_ids(&rows),
            ["ses_NEW", "ses_SKIP", "ses_OLD", "ses_UNCOPIED"]
        );
    }

    #[test]
    fn v2_db_regex_search_for_part_text_and_inline_content_both_found() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = regex_search(&db, "(new|old) answer");
        assert_eq!(session_ids(&rows), ["ses_NEW", "ses_OLD"]);
    }

    #[test]
    fn v2_message_with_several_matching_parts_fixed_search_text_of_the_last_part() {
        let (_dir, db) = build_v2_db_fixture();
        let rows = collect_search(&db, "an", SearchMode::Fixed);
        let new = rows.iter().find(|r| r.session_id == "ses_NEW").unwrap();
        assert!(new.text.ends_with("ran ls"), "{}", new.text);
    }

    #[test]
    fn v2_db_search_text_of_idle_message_no_hit() {
        let (_dir, db) = build_v2_db_fixture();
        write_conn(&db)
            .execute(
                "UPDATE session_message SET data = ?1 WHERE id = 'msg_n3'",
                [r#"{"text":"idle words","outcome":"succeeded"}"#],
            )
            .unwrap();
        assert!(collect_search(&db, "idle words", SearchMode::Fixed).is_empty());
        assert!(regex_search(&db, "idle words").is_empty());
    }

    #[test]
    fn v2_rows_with_bad_json_fixed_and_regex_search_other_rows_still_found() {
        let (_dir, db) = build_v2_db_fixture();
        add_bad_v2_rows(&db);
        let fixed = collect_search(&db, "new answer", SearchMode::Fixed);
        assert_eq!(session_ids(&fixed), ["ses_NEW"]);
        let regex = regex_search(&db, "new answer");
        assert_eq!(session_ids(&regex), ["ses_NEW"]);
    }

    #[test]
    fn v2_db_without_session_part_fixed_search_user_text_and_inline_content_found() {
        let (_dir, db) = build_v2_db_fixture();
        write_conn(&db)
            .execute_batch("DROP TABLE session_part")
            .unwrap();
        let new = collect_search(&db, "new question", SearchMode::Fixed);
        assert_eq!(session_ids(&new), ["ses_NEW"]);
        let old = collect_search(&db, "old answer", SearchMode::Fixed);
        assert_eq!(session_ids(&old), ["ses_OLD"]);
    }

    #[test]
    fn v2_db_search_with_break_after_first_hit_one_callback() {
        let (_dir, db) = build_v2_db_fixture();
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        search_parts_streaming(&db, "question", SearchMode::Fixed, &cancel, |_row| {
            calls += 1;
            ControlFlow::Break(())
        })
        .unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn v2_db_search_with_cancel_set_cancelled_error() {
        let (_dir, db) = build_v2_db_fixture();
        let cancel = AtomicBool::new(true);
        let err = search_parts_streaming(&db, "question", SearchMode::Fixed, &cancel, |_row| {
            ControlFlow::Continue(())
        });
        assert_eq!(err.err().as_deref(), Some("cancelled"));
    }

    #[test]
    fn v2_completed_tool_part_push_blocks_tool_use_named_from_name_and_result_from_content() {
        let mut blocks = Vec::new();
        push_blocks_from_part(&v2_completed_bash_part(), &mut blocks);
        assert_eq!(
            blocks,
            vec![
                ContentBlock::ToolUse {
                    name: "bash".into(),
                    input: "{\"cmd\":\"ls\"}".into()
                },
                ContentBlock::ToolResult("a.txt".into())
            ]
        );
    }
}
