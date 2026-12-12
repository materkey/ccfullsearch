# Opencode 2.x Schema Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** ccs finds, lists, counts, shows and opens Opencode 2.x sessions (tables `session_v2`, `session_message`, `session_part`), including the 1.x sessions the 1.x→2.x copy skipped or has not reached yet, and keeps reading 1.x databases as now.

**Architecture:** One `Schema` value per connection (`session_v2` exists → `V2 { session_part, v1_tables }`). In a 2.x database a session reads its 2.x rows when it has a `user`/`assistant` row in `session_message`, else its 1.x rows; one session never mixes the two. For 2.x rows the SQL itself reshapes them into the 1.x row shapes the Rust code already consumes (message envelope `{"role": <type>}`, part JSON with `type`), so row handling, bucketing, dedup, cancel and rendering stay shared. The 2.x part rows are one SQL fragment, used by load and both search modes. The renderers learn the 2.x tool part shape. All Opencode SQL lives in `src/session/opencode.rs`.

**Tech Stack:** Rust, rusqlite 0.39 (bundled SQLite, JSON functions built in).

**Spec:** `docs/superpowers/specs/2026-12-12-opencode-v2-schema-design.md`

## Global Constraints

- A 1.x database behaves exactly as before: same SQL text, every existing opencode test passes unchanged.
- In a 2.x database the sessions are the `session_v2` rows plus the 1.x `session` rows whose id is not in `session_v2`. A session's messages come from `session_message` (+ `session_part`) when it has a `user`/`assistant` row there, else from the 1.x `message` / `part` tables. Load, both counts and search apply this one rule, written once as a SQL fragment.
- `session_part` is read only when it exists (Opencode 2.2.2+). The 1.x tables are read only when `session`, `message` and `part` all exist.
- From the 2.x tables only message types `user` and `assistant` with valid JSON `data` are loaded, counted and searched. Rows read from the 1.x tables are handled as today.
- An unreadable row (bad JSON) drops that row only, never the session or the query. Every `json_*` call on stored data is guarded with `CASE WHEN json_valid(...)`, also when a `WHERE` already filters on `json_valid`.
- A failed schema probe is logged with `crate::ccs_debug!` and gives the unreadable-DB result (empty list, `None`, `Err`). It never falls back to `V1`.
- Test names follow given – when – then.
- `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test` pass.

## Review Focus

- Bad JSON in one `session_message.data` (user or assistant) or `session_part.data` row: the rest of the session still loads, counts the same and is still searchable in both modes. Tests in Tasks 2, 3 and 4.
- An assistant message with both `session_part` rows and inline `data.content`: part rows first, then inline items, nothing dropped. Test in Task 2.
- `session_v2.title` NULL: the session is still listed (TUI recent list too, with its first user text) and found by id, with an empty title. Tests in Task 3.
- A session in both schemas (`ses_OLD`, 1.x copy differs): it appears once and the 2.x side wins for title, count, content and search. Tests in Tasks 2, 3 and 4.
- A session the copy skipped (`ses_SKIP`: in `session_v2`, no `session_message` rows) or has not reached (`ses_UNCOPIED`: 1.x only): listed, counted, loaded and found from the 1.x tables. Tests in Tasks 2, 3 and 4.
- A 2.x database without `session_part` (written by 2.0.0–2.2.1): load, recent and search still work. Tests in Tasks 2, 3 and 4.
- A streaming tool part (`state.input` is a string) or a failed tool with only `state.error`: rendered, no panic. Test in Task 1.

---

### Task 1: Renderers accept the 2.x tool part

**Files:**
- Modify: `src/session/opencode.rs` (`push_tool_blocks`, `render_tool_state`; tests at the end of the module)

**Interfaces:**
- Produces: `fn tool_name(json: &Value) -> String` (`tool`, else `name`, else `"tool"`) and `fn tool_output(state: &Value) -> Option<String>` (`state.output` as now; else the `text` of every `{"type":"text"}` item of `state.content` joined by `\n`; else `state.error.message`). Both `push_tool_blocks` and `render_tool_state` use them.

- [ ] Write failing tests:
  - `v2 completed tool part - render part text - input and content text one per line`: `{"type":"tool","name":"bash","state":{"status":"completed","input":{"cmd":"ls"},"content":[{"type":"text","text":"a.txt"},{"type":"file","uri":"media:x","mime":"image/png"}]}}` → `Some("{\"cmd\":\"ls\"}\na.txt")`.
  - `v2 failed tool part without content - render part text - error message is the output`: state `{"status":"error","input":{},"error":{"type":"x","message":"boom"}}` → text ends with `"boom"`.
  - `v2 streaming tool part - push blocks - string input kept and no result block`: state `{"status":"streaming","input":"{\"cm"}` → blocks `[ToolUse { name: "bash", input: "{\"cm" }]`.
  - `v2 completed tool part - push blocks - tool use named from name and result from content`: blocks `ToolUse { name: "bash", .. }`, `ToolResult("a.txt")`.
- [ ] Run `cargo test session::opencode` → the new tests fail.
- [ ] Implement the two helpers and use them.
- [ ] Run `cargo test session::opencode` → pass. Commit `Render Opencode 2.x tool parts`.

### Task 2: Detect the schema and load messages on 2.x

Loading goes live before listing (Task 3). In this commit the recent list and session lookup still read the 1.x tables; every session they list also loads, from its 2.x rows once copied. The reverse order would list new 2.x sessions that open empty.

**Files:**
- Modify: `src/session/opencode.rs` (new `Schema`, `detect`, `has_v2_chat`, `MessageTables`, `message_tables`, `RowFilter`, `v2_part_rows`; `load_messages`, `fetch_message_rows`, `fetch_part_rows`; new `#[cfg(test)] pub(crate) mod test_support`)

**Interfaces:**
- Consumes: tool rendering from Task 1.
- Produces:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] enum Schema { V1, V2 { session_part: bool, v1_tables: bool } }` and `fn detect(conn: &Connection) -> Option<Schema>`: one `sqlite_master` query for the tables `session_v2`, `session_part`, `session`, `message`, `part`. No `session_v2` → `V1`. Else `V2`, with `session_part` = that table exists and `v1_tables` = all three 1.x tables exist. Query error → `None`, logged.
  - The chat-row check is one fragment, `fn has_v2_chat(session_id_expr: &str) -> String` = `EXISTS (SELECT 1 FROM session_message c WHERE c.session_id = <expr> AND c.type IN ('user','assistant'))`. `message_tables` runs it with `?1`; the Task 3 counts and the Task 4 search reuse it.
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] enum MessageTables { V1, V2 { session_part: bool } }` and `fn message_tables(conn: &Connection, schema: Schema, session_id: &str) -> MessageTables`: `Schema::V1` → `V1`. `Schema::V2` → `V2` when `has_v2_chat` holds or `!v1_tables`, else `V1`. A failed check is logged and gives `V2`.
  - `enum RowFilter { All, Session, Like }` and `fn v2_part_rows(session_part: bool, filter: RowFilter) -> String`: columns `(session_id, message_id, src, pos, data)`, three arms joined by `UNION ALL`, written once:
    - src 0, user text: `session_message u WHERE u.type = 'user' AND json_valid(u.data)`, pos 0, data `CASE WHEN json_valid(u.data) THEN json_object('type','text','text', json_extract(u.data,'$.text')) END`.
    - src 1, part rows (only when `session_part`): `session_part p`, pos `p.ordinal`, data `CASE WHEN json_valid(p.data) THEN json_set(p.data,'$.type',p.type) ELSE p.data END`.
    - src 2, inline items: `session_message a, json_each(CASE WHEN json_valid(a.data) THEN a.data ELSE '{}' END, '$.content') j WHERE a.type = 'assistant' AND j.type = 'object'`, pos `j.key`, data `j.value`.
    - The filter goes inside each arm, on the arm's own table: `Session` → `<alias>.session_id = ?1`; `Like` → `LOWER(<alias>.data) LIKE ?1 ESCAPE '\'` on the raw column, before reshaping or `json_each`; `All` → nothing.
  - `load_messages` unchanged in signature. It runs `detect` (`None` → empty) and `message_tables`, then `fetch_message_rows(conn, tables, session_id)` and `fetch_part_rows(conn, tables, session_id)`, which return the same row types as now. `MessageTables::V1` runs today's SQL unchanged.
  - `MessageTables::V2` SQL:
    - messages: `SELECT id, session_id, json_object('role', type) AS data, time_created FROM session_message WHERE session_id = ?1 AND type IN ('user','assistant') AND json_valid(data) ORDER BY seq`.
    - parts: `SELECT message_id, data FROM (<v2_part_rows(session_part, Session)>) ORDER BY message_id, src, pos`.
  - `test_support::build_v2_db_fixture() -> (TempDir, PathBuf)` (a module like `codex_history::test_support`, so `group.rs` and `recent.rs` tests reach it). It holds `project` (`projAAA`, `/tmp/myproj`, name `myproj`), the 2.5.1 columns ccs reads of `session_v2` (`id, project_id, directory, title` NULL-able, `time_created, time_updated`), `session_message` (`id, session_id, type, seq, time_created, data`) and `session_part` (`message_id, session_id, ordinal, type, time_created, data`), and the 1.x tables with the columns of `build_db_fixture`. 1.x part times equal their message times. Sessions:
    - `ses_NEW` (2.x only, dir `/tmp/myproj`, title NULL, updated 3000): user `msg_n1` seq 0 t 2100 text `new question`; assistant `msg_n2` seq 1 t 2200 content `[]` with parts ordinal 0 reasoning `thinking hard`, 1 text `new answer`, 2 tool `bash` completed with input `{"cmd":"ls"}` and content text `ran ls`; `msg_n3` seq 2 t 2300 type `idle`.
    - `ses_OLD` (copied, title `Migrated`, updated 2000): user `msg_o1` seq 0 t 1100 text `old question`; assistant `msg_o2` seq 1 t 1200 inline content `[{"type":"text","text":"old answer"}]`. Its 1.x copy differs on purpose: title `Stale v1`, updated 2500, `msg_o1` text `old question`, `msg_o2` text `stale v1 answer`, extra `msg_o3` text `stale v1 extra`.
    - `ses_SKIP` (the copy skipped its messages: in `session_v2` and 1.x `session`, title `Skipped copy`, updated 1500, no `session_message` rows): 1.x user `msg_s1` t 1300 `skipped question`, assistant `msg_s2` t 1400 `skipped answer`.
    - `ses_UNCOPIED` (not copied yet: 1.x `session` only, title `Not copied yet`, updated 1000): user `msg_u1` t 900 `uncopied question`, assistant `msg_u2` t 950 `uncopied answer`.
    - `ses_GLOBAL` (in `session_v2`, dir `''`).

- [ ] Write failing tests:
  - `v2 db - detect - v2 with session part and 1.x tables`; `v2 db without session part - detect - session part false`; `v1 db - detect - v1` (existing `build_db_fixture`); `file that is not a database - detect - none`.
  - `v2 session with part rows - load messages - user text then reasoning text and tool blocks`: `ses_NEW` → 2 messages; roles `[User, Assistant]`; user blocks `[Text("new question")]`; assistant blocks `[Thinking("thinking hard"), Text("new answer"), ToolUse{name:"bash",..}, ToolResult("ran ls")]`; `idle` absent.
  - `v2 migrated session with a stale 1.x copy - load messages - 2.x content only`: `ses_OLD` → 2 messages, assistant blocks `[Text("old answer")]`, no block contains `stale v1`.
  - `v2 session the copy skipped - load messages - 1.x messages`: `ses_SKIP` → user `[Text("skipped question")]`, assistant `[Text("skipped answer")]`.
  - `1.x session not copied yet - load messages - 1.x messages`: `ses_UNCOPIED` → user `[Text("uncopied question")]`.
  - `v2 assistant with part rows and inline content - load messages - parts first then inline`: add to a fixture copy an assistant whose part row is text `p` and inline content text `i` → `[Text("p"), Text("i")]`.
  - `v2 rows with bad json - load messages - bad rows skipped and the rest kept`: add to `ses_NEW` a user `msg_bad_u` (seq 3) and an assistant `msg_bad_a` (seq 4) with `data = 'not json'`, and a `msg_n2` part (ordinal 3) with `data = 'not json'` → message ids `["msg_n1", "msg_n2"]`, `msg_n2` keeps its 4 blocks.
  - `v2 db without session part - load messages - user text and inline content kept`: fixture copy with `DROP TABLE session_part` → `ses_NEW` user `[Text("new question")]`, assistant `[]`; `ses_OLD` assistant `[Text("old answer")]`.
- [ ] Run `cargo test session::opencode` → fail.
- [ ] Implement.
- [ ] Run `cargo test` → pass. Commit `Load Opencode 2.x messages`.

### Task 3: Session lookup, recent list and message count on 2.x

**Files:**
- Modify: `src/session/opencode.rs` (`OpencodeSession::from_db`, `list_sessions_for_recent`; new `count_messages`)
- Modify: `src/search/group.rs:175-187` (`count_opencode_session_messages` calls `opencode::count_messages`, no SQL left there; one test)
- Modify: `src/recent.rs` (tests only)

**Interfaces:**
- Consumes: `Schema`, `detect`, `has_v2_chat`, `test_support::build_v2_db_fixture` from Task 2.
- Produces:
  - Sessions source for `V2`: `SELECT id, project_id, COALESCE(title,'') AS title, directory, time_created, time_updated FROM session_v2`, plus, when `v1_tables`, `UNION ALL` the same columns `FROM session WHERE id NOT IN (SELECT id FROM session_v2)`. `from_db` selects from it `WHERE id = ?1`; the `V2` recent SQL uses it in place of `session`. For `V1`, `from_db` and `SQL_LIST_RECENT` keep today's SQL text.
  - Count expression for `V2`, per session id expression `<sid>`: `CASE WHEN <has_v2_chat(sid)> THEN (SELECT COUNT(*) FROM session_message c WHERE c.session_id = <sid> AND c.type IN ('user','assistant') AND json_valid(c.data)) ELSE (SELECT COUNT(*) FROM message m WHERE m.session_id = <sid>) END`. Without `v1_tables` only the first count. The recent SQL uses it as `msg_count`.
  - `pub fn count_messages(db_path: &Path, session_id: &str) -> Option<usize>`: `None` when the DB can't be opened, probed or queried. `V1` runs today's `SELECT COUNT(*) FROM message WHERE session_id = ?1`; `V2` the count expression with `?1`.
  - `detect` → `None`: `from_db` → `None`, `list_sessions_for_recent` → empty.

- [ ] Write failing tests on the 2.x fixture:
  - `v2 db with null title - session from db - found with empty title`: `OpencodeSession::from_db(db, "ses_NEW")` is `Some`, `title == ""`, `directory == Some("/tmp/myproj")`.
  - `v2 migrated session with a stale 1.x copy - session from db - 2.x row wins`: `ses_OLD` title `Migrated`.
  - `1.x session not copied yet - session from db - found`: `ses_UNCOPIED` title `Not copied yet`.
  - `v2 db - list sessions for recent - newest first without global and without duplicates`: ids `["ses_NEW", "ses_OLD", "ses_SKIP", "ses_UNCOPIED"]`, `message_count` `[2, 2, 2, 2]`, `project_label` `Some("myproj")`.
  - `v2 db - count messages - per-session source`: `ses_NEW`, `ses_OLD`, `ses_SKIP`, `ses_UNCOPIED` → `Some(2)` each; on the 1.x fixture `count_messages(db, "ses_TEST") == Some(2)`; missing DB → `None`.
  - `v2 rows with bad json - count messages and recent count - equal to loaded messages`: the bad rows of Task 2 → `count_messages(db, "ses_NEW") == Some(2)`, the recent `message_count` of `ses_NEW` is 2, both equal `load_messages(db, "ses_NEW").len()`.
  - In `group.rs`: `v2 db - count session messages - counted from session message`: `count_session_messages("<db>#ses_NEW") == (2, false)`; the 1.x `message` table has no `ses_NEW` rows.
  - In `recent.rs`: `v2 db with null title - collect opencode recent sessions - listed with first user text`: `collect_opencode_recent_sessions(&[<db path>], 10)` lists `ses_NEW` with summary `new question`.
  - In `recent.rs`: `v2 db without session part - collect opencode recent sessions - untitled session still listed`: same after `DROP TABLE session_part`.
- [ ] Run `cargo test` → fail.
- [ ] Implement: the `V2` session and recent SQL, `count_messages`, `group.rs` delegates.
- [ ] Run `cargo test` → pass. Commit `Read Opencode 2.x sessions and message counts`.

### Task 4: Search on 2.x

**Files:**
- Modify: `src/session/opencode.rs` (`search_parts_streaming`, `plan_part_search`, `PartSearchPlan`)

**Interfaces:**
- Consumes: `Schema`, `detect`, `has_v2_chat`, `v2_part_rows`, fixture from Task 2.
- Produces: `search_parts_streaming` unchanged in signature; `detect` → `None` gives `Err("opencode schema probe failed: …")`. `plan_part_search(query, mode, schema)`; `PartSearchPlan.sql` becomes a `String`. `V1` uses `SQL_PART_SEARCH_FIXED` / `SQL_PART_SEARCH_REGEX` unchanged.

`V2` search is one statement. Rows keep the 1.x column order `(session_id, message_id, part_data, message_data, message_time)`:
- 2.x arm: `v2_part_rows(session_part, Like)` in Fixed mode, `All` in Regex mode, as `x`; `JOIN session_message m ON m.id = x.message_id AND m.session_id = x.session_id AND m.type IN ('user','assistant') AND json_valid(m.data)`; `JOIN session_v2 s ON s.id = x.session_id`; `message_data = json_object('role', m.type)`, `message_time = m.time_created`, `sort_time = m.time_created`, plus `x.src`, `x.pos`.
- 1.x arm, only when `v1_tables`: today's 1.x search SELECT for the mode (Fixed keeps `LOWER(p.data) LIKE ?1 ESCAPE '\'`), plus the condition `NOT <has_v2_chat(p.session_id)>`; `sort_time = p.time_created`, `0 AS src`, `0 AS pos`.
- Outer: `SELECT session_id, message_id, part_data, message_data, message_time FROM (<2.x arm> UNION ALL <1.x arm>) ORDER BY sort_time DESC, src DESC, pos DESC`. The tiebreakers keep "newest part wins": within one 2.x message the last item in reading order comes first. The Rust post-filter is unchanged.

- [ ] Write failing tests on the 2.x fixture:
  - `v2 db - fixed search for user text - hit in new session as user`: `"new question"` → one row, `session_id == "ses_NEW"`, `role == User`.
  - `v2 db - fixed search for part text - hit as assistant`: `"NEW ANSWER"` → `ses_NEW`, `Assistant`.
  - `v2 db - fixed search for tool content - hit`: `"ran ls"` → `ses_NEW`.
  - `v2 db - fixed search for inline content - hit in migrated session once`: `"old answer"` → exactly one row, `ses_OLD`.
  - `v2 migrated session with a stale 1.x copy - fixed search for stale text - no hit`: `"stale v1"` → no rows.
  - `v2 session the copy skipped - fixed search - hit from 1.x tables`: `"skipped answer"` → `ses_SKIP`, `Assistant`.
  - `1.x session not copied yet - fixed search - hit`: `"uncopied question"` → `ses_UNCOPIED`, `User`.
  - `v2 db - regex search - hits newest first`: regex `question` → session ids `["ses_NEW", "ses_SKIP", "ses_OLD", "ses_UNCOPIED"]`.
  - `v2 db - regex search for part text and inline content - both found`: regex `(new|old) answer` → session ids `["ses_NEW", "ses_OLD"]`.
  - `v2 message with several matching parts - fixed search - text of the last part`: `"an"` → the `ses_NEW` row's text ends with `ran ls`.
  - `v2 db - search text of idle message - no hit`: put `"idle words"` in the idle row's data → no rows.
  - `v2 rows with bad json - fixed and regex search - other rows still found`: the bad rows of Task 2 → `"new answer"` still found in both modes.
  - `v2 db without session part - fixed search - user text and inline content found`: after `DROP TABLE session_part`, `"new question"` → `ses_NEW`, `"old answer"` → `ses_OLD`.
  - `v2 db - search with break after first hit - one callback`; `v2 db - search with cancel set - cancelled error` (mirror the 1.x tests).
- [ ] Run → fail.
- [ ] Implement.
- [ ] Run `cargo test` → pass. Commit `Search Opencode 2.x sessions`.

### Task 5: Docs and the real database

**Files:**
- Modify: `src/session/opencode.rs` (module doc: both schemas and the per-session rule)
- Modify: `src/search/ripgrep.rs` (`search_opencode_storage` doc: rows come newest first; 1.x by part time, 2.x by message time, last part first)
- Modify: `README.md` (Opencode rows of the storage table: note 1.x and 2.x databases are read)

- [ ] Update the module doc, the `search_opencode_storage` doc and README.
- [ ] `cargo fmt --check && cargo clippy --all-targets --all-features -- -D warnings && cargo test` → pass.
- [ ] Build the branch on Z270XX in a temp clone (never touch `~/projects/claude-code-fullsearch-rust` there), run with `CCFS_SEARCH_PATH=$HOME/.local/share/opencode/opencode.db`:
  - `search "hi"` lists `ses_d98f12c24ffee73vzgbkmkCsRS`; `show '<db>#ses_d98f12c24ffee73vzgbkmkCsRS'` prints the user `hi` and the assistant `Hi.`.
  - `list --limit 500` shows the four 2.x sessions, and `ses_5d9ec39bdffeqsL3OVeoxtVaVg` and `ses_5d9fb13bdffeiaoDcQClMxjiff` with `message_count` 31 and 2, as the installed ccs reports them today.
  - `show '<db>#ses_5d9ec39bdffeqsL3OVeoxtVaVg'` prints its last messages, not an empty session.
  - Remove the temp clone.
- [ ] Commit `Document Opencode 2.x support`.
