use super::RipgrepMatch;
use crate::remote::{Host, SessionRef};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

/// A group of matches from the same session
#[derive(Debug, Clone)]
pub struct SessionGroup {
    pub session_id: String,
    pub file_path: String,
    pub matches: Vec<RipgrepMatch>,
    pub automation: Option<String>,
    /// Total user+assistant messages in the session file. None = not yet loaded.
    pub message_count: Option<usize>,
    /// Whether the session was compacted (pre-compaction messages absent from file).
    pub message_count_compacted: bool,
    /// Machine the session file lives on.
    pub host: Host,
    /// Project label sent by a remote host; `None` for local groups, whose
    /// label is derived from the file path.
    pub project_label: Option<String>,
    /// Matches the remote host found before capping `matches`; `None` for
    /// local groups.
    pub matches_total: Option<usize>,
}

impl SessionGroup {
    /// Matches found in the session: the host's count for a remote group,
    /// which may have sent fewer than it found.
    pub fn total_matches(&self) -> usize {
        self.matches_total.unwrap_or(self.matches.len())
    }

    /// The host found more matches than it sent.
    pub fn capped(&self) -> bool {
        self.total_matches() > self.matches.len()
    }

    /// The session file this group was found in, on its host.
    pub fn session_ref(&self) -> SessionRef {
        SessionRef::new(self.host.clone(), self.file_path.clone())
    }

    /// Returns the most recent timestamp in the group
    pub fn latest_timestamp(&self) -> Option<DateTime<Utc>> {
        self.matches
            .iter()
            .filter_map(|m| m.message.as_ref())
            .map(|msg| msg.timestamp)
            .max()
    }

    /// Returns the first match in the group
    pub fn first_match(&self) -> Option<&RipgrepMatch> {
        self.matches.first()
    }
}

/// Group matches by session ID, sorted by newest first
pub fn group_by_session(results: Vec<RipgrepMatch>) -> Vec<SessionGroup> {
    if results.is_empty() {
        return vec![];
    }

    let mut group_map: HashMap<String, SessionGroup> = HashMap::new();

    for m in results {
        let Some(ref msg) = m.message else {
            continue;
        };

        let session_id = msg.session_id.clone();

        if let Some(group) = group_map.get_mut(&session_id) {
            group.matches.push(m);
        } else {
            group_map.insert(
                session_id.clone(),
                SessionGroup {
                    host: Host::Local,
                    matches_total: None,
                    project_label: None,
                    session_id,
                    file_path: m.file_path.clone(),
                    matches: vec![m],
                    automation: None,
                    message_count: None,
                    message_count_compacted: false,
                },
            );
        }
    }

    // Convert to vec and sort matches within each group (newest first). Automation is
    // resolved later from the full session file because partial search hits are not enough
    // to classify session origin reliably.
    let mut groups: Vec<SessionGroup> = group_map.into_values().collect();

    for group in &mut groups {
        group.matches.sort_by(|a, b| {
            let ta = a.message.as_ref().map(|m| m.timestamp);
            let tb = b.message.as_ref().map(|m| m.timestamp);
            tb.cmp(&ta) // Newest first
        });
    }

    groups.sort_by(|a, b| {
        let ta = a.latest_timestamp();
        let tb = b.latest_timestamp();
        tb.cmp(&ta) // Newest first
    });

    groups
}

/// Count user + assistant messages in a JSONL session's history (for Codex,
/// including what it inherits through `history_base`).
/// Returns (count, compacted) — compacted=true if summary/compact_boundary records found.
/// For compacted sessions, count reflects only post-compaction messages.
pub fn count_session_messages(file_path: &str) -> (usize, bool) {
    // Opencode session paths are synthetic (`<db>#<session_id>`) — there's
    // no JSONL file to open. Count via SQLite instead so search headers
    // don't show "N/0 matches" for Opencode sessions.
    if let Some(count) = count_opencode_session_messages(file_path) {
        return (count, false);
    }

    let mut count = 0usize;
    let mut compacted = false;

    for line in
        crate::session::codex_history::history_lines(std::path::Path::new(file_path)).map(|l| l.raw)
    {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        match counted_line(&json) {
            CountedLine::Message => count += 1,
            CountedLine::Compaction => compacted = true,
            CountedLine::Other => {}
        }
    }
    (count, compacted)
}

/// What one session record adds to [`count_session_messages`].
enum CountedLine {
    Message,
    Compaction,
    Other,
}

/// A Claude user/assistant record or a Codex chat `response_item` is a
/// message; summary and compaction records mark the session compacted.
fn counted_line(json: &serde_json::Value) -> CountedLine {
    match json.get("type").and_then(|v| v.as_str()) {
        Some("user") | Some("assistant") => CountedLine::Message,
        Some("summary") | Some("compaction") | Some("compact_boundary") | Some("compacted") => {
            CountedLine::Compaction
        }
        Some("response_item") => {
            let payload = json.get("payload");
            let payload_type = payload.and_then(|p| p.get("type")).and_then(|v| v.as_str());
            let role = payload.and_then(|p| p.get("role")).and_then(|v| v.as_str());
            if payload_type == Some("message") && matches!(role, Some("user" | "assistant")) {
                CountedLine::Message
            } else {
                CountedLine::Other
            }
        }
        _ => CountedLine::Other,
    }
}

/// Count messages on an Opencode session through its SQLite database.
/// Returns `None` when `file_path` isn't an Opencode synthetic path so the
/// caller can fall through to the JSONL counter.
fn count_opencode_session_messages(file_path: &str) -> Option<usize> {
    use crate::session::opencode::{count_messages, parse_session_path};
    let (db_path, session_id) = parse_session_path(file_path)?;
    count_messages(&db_path, &session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_matches_when_host_capped_then_host_count() {
        let mut group = group_by_session(vec![])
            .pop()
            .unwrap_or_else(|| SessionGroup {
                session_id: "s".into(),
                file_path: "/f".into(),
                matches: vec![],
                automation: None,
                message_count: None,
                message_count_compacted: false,
                host: Host::Remote("Z".into()),
                project_label: None,
                matches_total: Some(25),
            });
        assert_eq!(group.total_matches(), 25);
        assert!(group.capped());
        group.matches_total = None;
        assert_eq!(group.total_matches(), 0);
        assert!(!group.capped());
    }
    use crate::search::Message;
    use crate::session::SessionSource;
    use chrono::TimeZone;
    use std::fs;
    use std::io::Write;
    use tempfile::TempDir;

    fn make_match(session_id: &str, timestamp_mins: i64) -> RipgrepMatch {
        RipgrepMatch {
            content_truncated: false,
            file_path: format!("/path/to/{}.jsonl", session_id),
            message: Some(Message {
                session_id: session_id.to_string(),
                role: "user".to_string(),
                content: "test content".to_string(),
                timestamp: Utc
                    .with_ymd_and_hms(2025, 1, 9, 10, timestamp_mins as u32, 0)
                    .unwrap(),
                line_number: 1,
                ..Default::default()
            }),
            source: SessionSource::CLI,
        }
    }

    #[test]
    fn test_group_by_session_empty() {
        let results: Vec<RipgrepMatch> = vec![];
        let groups = group_by_session(results);

        assert!(groups.is_empty(), "Should return empty for empty input");
    }

    #[test]
    fn test_group_by_session_single_session() {
        let results = vec![
            make_match("session-1", 0),
            make_match("session-1", 1),
            make_match("session-1", 2),
        ];

        let groups = group_by_session(results);

        assert_eq!(groups.len(), 1, "Should have 1 group");
        assert_eq!(groups[0].session_id, "session-1");
        assert_eq!(groups[0].matches.len(), 3, "Should have 3 matches");
    }

    #[test]
    fn test_group_by_session_multiple_sessions() {
        let results = vec![
            make_match("session-1", 0),
            make_match("session-2", 1),
            make_match("session-1", 2),
            make_match("session-3", 3),
            make_match("session-2", 4),
        ];

        let groups = group_by_session(results);

        assert_eq!(groups.len(), 3, "Should have 3 groups");

        // Find each session and check match count
        let session_counts: HashMap<_, _> = groups
            .iter()
            .map(|g| (g.session_id.clone(), g.matches.len()))
            .collect();

        assert_eq!(session_counts.get("session-1"), Some(&2));
        assert_eq!(session_counts.get("session-2"), Some(&2));
        assert_eq!(session_counts.get("session-3"), Some(&1));
    }

    #[test]
    fn test_group_by_session_sorted_by_newest() {
        let results = vec![
            make_match("old-session", 0),  // oldest
            make_match("new-session", 59), // newest
            make_match("mid-session", 30), // middle
        ];

        let groups = group_by_session(results);

        assert_eq!(groups.len(), 3);
        assert_eq!(
            groups[0].session_id, "new-session",
            "Newest should be first"
        );
        assert_eq!(
            groups[1].session_id, "mid-session",
            "Middle should be second"
        );
        assert_eq!(groups[2].session_id, "old-session", "Oldest should be last");
    }

    #[test]
    fn test_group_by_session_matches_sorted_within_group() {
        let results = vec![
            make_match("session-1", 0),
            make_match("session-1", 30),
            make_match("session-1", 15),
        ];

        let groups = group_by_session(results);

        assert_eq!(groups.len(), 1);
        let matches = &groups[0].matches;
        assert_eq!(matches.len(), 3);

        // Matches within group should be sorted by timestamp (newest first)
        let t0 = matches[0].message.as_ref().unwrap().timestamp;
        let t1 = matches[1].message.as_ref().unwrap().timestamp;
        let t2 = matches[2].message.as_ref().unwrap().timestamp;

        assert!(t0 >= t1, "First should be newest");
        assert!(t1 >= t2, "Second should be before third");
    }

    #[test]
    fn test_latest_timestamp() {
        let group = SessionGroup {
            host: Host::Local,
            matches_total: None,
            project_label: None,
            session_id: "test".to_string(),
            file_path: "/path/to/test.jsonl".to_string(),
            matches: vec![
                make_match("test", 0),
                make_match("test", 30), // latest
                make_match("test", 15),
            ],
            automation: None,
            message_count: None,
            message_count_compacted: false,
        };

        let latest = group.latest_timestamp();

        assert!(latest.is_some());
        let expected = Utc.with_ymd_and_hms(2025, 1, 9, 10, 30, 0).unwrap();
        assert_eq!(latest.unwrap(), expected);
    }

    #[test]
    fn test_first_match() {
        let group = SessionGroup {
            host: Host::Local,
            matches_total: None,
            project_label: None,
            session_id: "test".to_string(),
            file_path: "/path/to/test.jsonl".to_string(),
            matches: vec![make_match("test", 0), make_match("test", 1)],
            automation: None,
            message_count: None,
            message_count_compacted: false,
        };

        let first = group.first_match();

        assert!(first.is_some());
        assert_eq!(
            first.unwrap().message.as_ref().unwrap().timestamp,
            Utc.with_ymd_and_hms(2025, 1, 9, 10, 0, 0).unwrap()
        );
    }

    #[test]
    fn test_first_match_empty() {
        let group = SessionGroup {
            host: Host::Local,
            matches_total: None,
            project_label: None,
            session_id: "test".to_string(),
            file_path: "/path/to/test.jsonl".to_string(),
            matches: vec![],
            automation: None,
            message_count: None,
            message_count_compacted: false,
        };

        let first = group.first_match();

        assert!(first.is_none());
    }

    fn make_match_with_content(
        session_id: &str,
        role: &str,
        content: &str,
        timestamp_mins: i64,
    ) -> RipgrepMatch {
        RipgrepMatch {
            content_truncated: false,
            file_path: format!("/path/to/{}.jsonl", session_id),
            message: Some(Message {
                session_id: session_id.to_string(),
                role: role.to_string(),
                content: content.to_string(),
                timestamp: Utc
                    .with_ymd_and_hms(2025, 1, 9, 10, timestamp_mins as u32, 0)
                    .unwrap(),
                line_number: 1,
                ..Default::default()
            }),
            source: SessionSource::CLI,
        }
    }

    #[test]
    fn test_group_leaves_automation_unset_without_session_scan() {
        let results = vec![
            make_match_with_content(
                "rx-session",
                "user",
                "Do task. Output <<<RALPHEX:ALL_TASKS_DONE>>>",
                0,
            ),
            make_match_with_content("rx-session", "assistant", "Working on it.", 1),
        ];

        let groups = group_by_session(results);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].automation, None);
    }

    #[test]
    fn test_group_manual_session_no_automation() {
        let results = vec![
            make_match_with_content("manual-session", "user", "How do I sort a list?", 0),
            make_match_with_content("manual-session", "assistant", "Use sorted()", 1),
        ];

        let groups = group_by_session(results);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].automation, None);
    }

    #[test]
    fn test_group_marker_in_assistant_not_detected() {
        let results = vec![
            make_match_with_content("chat-session", "user", "Tell me about ralphex", 0),
            make_match_with_content(
                "chat-session",
                "assistant",
                "Ralphex uses <<<RALPHEX:ALL_TASKS_DONE>>> signals",
                1,
            ),
        ];

        let groups = group_by_session(results);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].automation, None);
    }

    #[test]
    fn test_group_does_not_scan_session_file_when_hits_miss_marker() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut f = fs::File::create(&path).unwrap();

        writeln!(
            f,
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"Bootstrap <<<RALPHEX:ALL_TASKS_DONE>>>"}}]}},"sessionId":"auto-session","timestamp":"2025-01-09T10:00:00Z"}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"Later answer"}}]}},"sessionId":"auto-session","timestamp":"2025-01-09T10:01:00Z"}}"#
        )
        .unwrap();

        let results = vec![RipgrepMatch {
            content_truncated: false,
            file_path: path.to_string_lossy().to_string(),
            message: Some(Message {
                session_id: "auto-session".to_string(),
                role: "assistant".to_string(),
                content: "Later answer".to_string(),
                timestamp: Utc.with_ymd_and_hms(2025, 1, 9, 10, 1, 0).unwrap(),
                line_number: 2,
                ..Default::default()
            }),
            source: SessionSource::CLI,
        }];

        let groups = group_by_session(results);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].automation, None);
    }

    #[test]
    fn test_group_does_not_scan_parent_session_when_hit_is_auxiliary_file() {
        let dir = TempDir::new().unwrap();
        let parent_path = dir.path().join("auto-session.jsonl");
        let aux_path = dir.path().join("agent-abc123.jsonl");

        fs::write(
            &parent_path,
            concat!(
                r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Bootstrap <<<RALPHEX:ALL_TASKS_DONE>>>"}]},"sessionId":"auto-session","timestamp":"2025-01-09T10:00:00Z"}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Parent answer"}]},"sessionId":"auto-session","timestamp":"2025-01-09T10:01:00Z"}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(
            &aux_path,
            concat!(
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Auxiliary answer"}]},"sessionId":"auto-session","timestamp":"2025-01-09T10:02:00Z"}"#,
                "\n"
            ),
        )
        .unwrap();

        let results = vec![RipgrepMatch {
            content_truncated: false,
            file_path: aux_path.to_string_lossy().to_string(),
            message: Some(Message {
                session_id: "auto-session".to_string(),
                role: "assistant".to_string(),
                content: "Auxiliary answer".to_string(),
                timestamp: Utc.with_ymd_and_hms(2025, 1, 9, 10, 2, 0).unwrap(),
                line_number: 1,
                ..Default::default()
            }),
            source: SessionSource::CLI,
        }];

        let groups = group_by_session(results);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].automation, None);
    }

    #[test]
    fn test_group_skips_none_messages() {
        let results = vec![
            RipgrepMatch {
                content_truncated: false,
                file_path: "/path/to/session.jsonl".to_string(),
                message: None, // Should be skipped
                source: SessionSource::CLI,
            },
            make_match("session-1", 0),
        ];

        let groups = group_by_session(results);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].matches.len(), 1, "Should skip None messages");
    }

    #[test]
    fn test_count_session_messages_normal() {
        use tempfile::NamedTempFile;

        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":"q1"}},"sessionId":"s1","timestamp":"2025-01-01T00:00:00Z"}}"#).unwrap();
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","content":"a1"}},"sessionId":"s1","timestamp":"2025-01-01T00:01:00Z"}}"#).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":"q2"}},"sessionId":"s1","timestamp":"2025-01-01T00:02:00Z"}}"#).unwrap();

        let (count, compacted) = count_session_messages(f.path().to_str().unwrap());
        assert_eq!(count, 3);
        assert!(!compacted);
    }

    #[test]
    fn test_count_session_messages_compacted() {
        use tempfile::NamedTempFile;

        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":"q1"}},"sessionId":"s1","timestamp":"2025-01-01T00:00:00Z"}}"#).unwrap();
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","content":"a1"}},"sessionId":"s1","timestamp":"2025-01-01T00:01:00Z"}}"#).unwrap();
        writeln!(f, r#"{{"type":"summary","summary":"conversation summary","sessionId":"s1","timestamp":"2025-01-01T00:02:00Z"}}"#).unwrap();
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":"q2"}},"sessionId":"s1","timestamp":"2025-01-01T00:03:00Z"}}"#).unwrap();
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","content":"a2"}},"sessionId":"s1","timestamp":"2025-01-01T00:04:00Z"}}"#).unwrap();
        writeln!(f, r#"{{"type":"progress","uuid":"p1","sessionId":"s1","timestamp":"2025-01-01T00:05:00Z"}}"#).unwrap();

        let (count, compacted) = count_session_messages(f.path().to_str().unwrap());
        assert_eq!(count, 4);
        assert!(compacted);
    }

    #[test]
    fn count_session_messages_when_codex_revert_then_kept_prefix_and_own() {
        use crate::session::codex_history::test_support::{meta, msg, write_rollout};
        let dir = tempfile::TempDir::new().unwrap();
        let thread = "01a00000-0000-7000-8000-000000000001";
        let (_, end) = write_rollout(
            dir.path(),
            "sessions",
            "2026-10-26T10-00-00",
            thread,
            None,
            &[
                meta(thread, None),
                msg("user", "q1"),
                msg("assistant", "a1"),
                msg("user", "discarded"),
            ],
            3,
        );
        let (cont, _) = write_rollout(
            dir.path(),
            "sessions",
            "2026-10-26T11-00-00",
            thread,
            Some("01a00000-0000-7000-8000-000000000002"),
            &[meta(thread, Some((thread, 3, end))), msg("user", "own")],
            2,
        );
        assert_eq!(count_session_messages(cont.to_str().unwrap()), (3, false));
    }

    #[test]
    fn count_session_messages_when_fork_of_fork_then_both_inherited_parts() {
        use crate::session::codex_history::test_support::{meta, msg, write_rollout};
        let dir = tempfile::TempDir::new().unwrap();
        let ids = [
            "01a00000-0000-7000-8000-000000000001",
            "01a00000-0000-7000-8000-000000000003",
            "01a00000-0000-7000-8000-000000000004",
        ];
        let (_, root_end) = write_rollout(
            dir.path(),
            "sessions",
            "2026-10-26T10-00-00",
            ids[0],
            None,
            &[meta(ids[0], None), msg("user", "r")],
            2,
        );
        let (_, f1_end) = write_rollout(
            dir.path(),
            "sessions",
            "2026-10-26T11-00-00",
            ids[1],
            None,
            &[meta(ids[1], Some((ids[0], 2, root_end))), msg("user", "f1")],
            2,
        );
        let (f2, _) = write_rollout(
            dir.path(),
            "sessions",
            "2026-10-26T12-00-00",
            ids[2],
            None,
            &[meta(ids[2], Some((ids[1], 4, f1_end))), msg("user", "f2")],
            2,
        );
        assert_eq!(count_session_messages(f2.to_str().unwrap()).0, 3);
    }

    #[test]
    fn test_count_session_messages_codex_response_items() {
        use tempfile::NamedTempFile;

        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, r#"{{"timestamp":"2026-05-01T10:00:00.000Z","type":"session_meta","payload":{{"id":"codex-session"}}}}"#).unwrap();
        writeln!(f, r#"{{"timestamp":"2026-05-01T10:00:01.000Z","type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"q1"}}]}}}}"#).unwrap();
        writeln!(f, r#"{{"timestamp":"2026-05-01T10:00:02.000Z","type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"a1"}}]}}}}"#).unwrap();
        writeln!(f, r#"{{"timestamp":"2026-05-01T10:00:03.000Z","type":"response_item","payload":{{"type":"function_call_output","call_id":"call_1","output":"tool output"}}}}"#).unwrap();
        writeln!(f, r#"{{"timestamp":"2026-05-01T10:00:04.000Z","type":"compacted","payload":{{"message":"summary"}}}}"#).unwrap();

        let (count, compacted) = count_session_messages(f.path().to_str().unwrap());
        assert_eq!(count, 2);
        assert!(compacted);
    }

    #[test]
    fn count_session_messages_when_line_not_json_then_skipped() {
        use tempfile::NamedTempFile;

        let mut f = NamedTempFile::new().unwrap();
        writeln!(
            f,
            r#"{{"type":"user","message":{{"role":"user","content":"q1"}}}}"#
        )
        .unwrap();
        writeln!(f, r#"{{"type":"assistant","message":"#).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":"a1"}}}}"#
        )
        .unwrap();

        assert_eq!(
            count_session_messages(f.path().to_str().unwrap()),
            (2, false)
        );
    }

    #[test]
    fn test_count_session_messages_nonexistent_file() {
        let (count, compacted) = count_session_messages("/nonexistent/file.jsonl");
        assert_eq!(count, 0);
        assert!(!compacted);
    }

    #[test]
    fn v2_db_count_session_messages_counted_from_session_message() {
        let (_dir, db) = crate::session::opencode::test_support::build_v2_db_fixture();
        let synthetic = format!("{}#ses_NEW", db.to_string_lossy());
        assert_eq!(count_session_messages(&synthetic), (2, false));
    }

    #[test]
    fn test_count_session_messages_opencode_synthetic_path() {
        // Set up a tiny Opencode-shaped SQLite database with two messages on
        // one session. The count helper should follow the synthetic path
        // back to SQLite instead of trying to File::open it (which returned
        // (0, false) before this branch existed and produced bogus "1/0
        // matches" labels in the TUI).
        use rusqlite::Connection;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("opencode.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
            INSERT INTO message VALUES ('m1', 'ses_OC1', 1, 1, '{}');
            INSERT INTO message VALUES ('m2', 'ses_OC1', 2, 2, '{}');
            INSERT INTO message VALUES ('m3', 'ses_OTHER', 3, 3, '{}');
            "#,
        )
        .unwrap();

        let synthetic = format!("{}#ses_OC1", db_path.to_string_lossy());
        let (count, compacted) = count_session_messages(&synthetic);
        assert_eq!(count, 2, "should count only messages for ses_OC1");
        assert!(!compacted);

        // Unknown session id under the same DB should return 0 (not a fall-
        // through to the JSONL File::open path).
        let synthetic_missing = format!("{}#ses_DOES_NOT_EXIST", db_path.to_string_lossy());
        let (count, _) = count_session_messages(&synthetic_missing);
        assert_eq!(count, 0);
    }

    #[test]
    fn count_session_messages_when_codex_has_developer_and_tool_items_then_only_user_and_assistant_count()
     {
        use tempfile::NamedTempFile;

        let mut f = NamedTempFile::new().unwrap();
        for line in [
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","role":"assistant","name":"shell"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[]}}"#,
        ] {
            writeln!(f, "{line}").unwrap();
        }

        assert_eq!(
            count_session_messages(f.path().to_str().unwrap()),
            (2, false)
        );
    }
}
