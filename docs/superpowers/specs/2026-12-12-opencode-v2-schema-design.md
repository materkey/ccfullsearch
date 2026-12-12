# Read the Opencode 2.x database schema

## Why

Opencode 2.x (checked on v2.5.1, the latest release, 2026-12-09) moved
sessions to new tables in the same `opencode.db`. It writes nothing new to
the old tables. ccs reads only the old tables, so every session made after
the upgrade is missing from search, the recent list, the tree, `ccs show` and
message counts. Checked on Z270XX: a session made on 2.5.1 is not found by
`ccs search`; the three migrated 1.x sessions are.

The old tables can't simply be dropped from ccs either. Opencode copies 1.x
sessions into the new tables in a background job (`v1-migration.bun.ts`,
started with `Effect.forkScoped` on each start until it finishes): one
session per transaction, resumable from a cursor, and it can fail and retry
on the next start. Until it finishes, some 1.x sessions are not in the new
tables at all. It also skips rows it cannot decode (it logs
`Skipped V1 migration row`) and still marks the copy completed
(`kv['migration.v1-v2'] = {"phase":"completed"}`). On Z270XX two copied
sessions have no messages in the new tables:
`ses_5d9ec39bdffeqsL3OVeoxtVaVg` (Opencode 0.15.18) has 31 `message` and 113
`part` rows in 1.x and 0 `session_message` rows;
`ses_5d9fb13bdffeiaoDcQClMxjiff` has 2 and 4 and 0. Opencode 2.x reads only
the new tables, so it shows them empty. ccs shows all 31 messages today and
must keep doing so.

## Goals

- With an Opencode 2.x database, ccs finds, lists, counts, shows and opens
  every session in it: ones made after the upgrade, copied ones, and 1.x ones
  the copy skipped or has not reached yet.
- A 1.x database works exactly as now.
- Resume is unchanged: `opencode --session <id>` still works in 2.x.

## Non-goals

- Message types other than `user` and `assistant` (`system`, `synthetic`,
  `skill`, `shell`, `compaction`, `idle`, `*-switched`). The 1.x reader
  skipped non-chat records too.
- User file attachments and tool result files (bytes live in `blob`).
- Using Opencode's own FTS index (`session_search*`): it may be missing
  (old SQLite) and it does not index tool calls.
- Merging the two schemas inside one session. A session reads either its 2.x
  or its 1.x messages, never both. Not covered: 1.x writes to a copied
  session after a downgrade, and messages the copy dropped from a session
  that kept other user or assistant messages (Opencode 2.x does not show
  those either).

## The 2.x schema (from opencode `packages/core/src/session/sql.ts`)

- `session_v2`: same columns ccs uses (`id`, `project_id`, `directory`,
  `title`, `time_created`, `time_updated`), but `title` may be NULL.
- `session_message (id, session_id, type, seq, time_created, data)`. `type`
  is the message kind (`user`, `assistant`, …); `seq` is the order;
  `time_created` equals `data.time.created`.
  - user: `data.text` is the prompt.
  - assistant: `data.content[]` holds the parts inline (copied and older
    2.x rows), or is `[]` with the parts in `session_part`.
- `session_part (message_id, session_id, ordinal, type, data)`: one
  assistant part per row, ordered by `ordinal`. A message can have both part
  rows and inline content; Opencode reads them as part rows first, then the
  inline content (`history.ts` `withParts`). The table first appears in
  2.2.2 (migration `20261029002625_session_part`); databases written by
  2.0.0–2.2.1 have `session_v2` and `session_message` but no `session_part`.
- Part shapes: `text {text}`, `reasoning {text}`,
  `tool {name, state: {status, input, content?: [{type:"text",text}|{type:"file",…}], error?: {message}}}`.
  1.x tool parts were `{tool, state: {input, output}}`.
- `project` is unchanged.
- The 1.x tables `session`, `message`, `part` stay in every 2.x database.
  The first migration creates them, so a fresh 2.x install has them empty.
  The copy leaves the 1.x rows in place.

## Design

- Detect the schema per connection: the table `session_v2` exists → 2.x,
  else 1.x. For 2.x, also record whether `session_part` exists and whether
  the 1.x tables `session`, `message` and `part` exist. A failed probe is
  logged and treated as an unreadable database, never as 1.x.
- In a 2.x database:
  - sessions: the `session_v2` rows, plus the 1.x `session` rows whose id is
    not in `session_v2` (not copied yet). For a copied session the 2.x row
    wins.
  - a session's messages come from `session_message` (and `session_part`)
    when it has a `user` or `assistant` row there; otherwise from the 1.x
    `message` and `part` tables, read as today. Load, message count and
    search use this one rule.
- All schema knowledge stays in `src/session/opencode.rs`. The message count
  in `src/search/group.rs` moves there as a function, so no SQL on Opencode
  tables is left outside the module.
- 2.x mapping to the existing types:
  - session row: NULL title read as empty.
  - messages: `type IN ('user','assistant')` with valid JSON `data`, ordered
    by `seq`; role from `type`; time from `time_created`; no parent id.
  - user content: a text block from `data.text`.
  - assistant content: `session_part` rows by `ordinal` (when the table
    exists), then inline `data.content[]`.
  - message count: user + assistant rows with valid JSON (what the loader
    yields).
  - search: user text, part rows and inline content items, each matched like
    a 1.x part, one hit per message, newest first, same cancel and break
    behaviour. Sessions read from the 1.x tables are searched in the same
    statement.
- The 2.x reshaping of user text, part rows and inline items is one SQL
  fragment, used by load and both search modes. Every JSON function on
  stored data is guarded with `json_valid`, so one bad row drops only
  itself.
- The part renderers accept both tool shapes: name from `tool` or `name`;
  output from `state.output`, else the text items of `state.content`, else
  `state.error.message`.

## Testing

- A 2.x fixture database shared by the opencode, `group.rs` and `recent.rs`
  tests: a copied session with inline content and a different, stale 1.x
  copy; a new-style session with `session_part` rows (text, reasoning, tool),
  a non-chat message (`idle`) and a NULL title; a session in `session_v2`
  with no `session_message` rows whose messages are in the 1.x tables; a 1.x
  session not in `session_v2`; a no-directory session. A variant without
  `session_part`.
- Each reader (session lookup, recent list, message count, load, search in
  both modes, cancel/break) is tested on it, including bad JSON rows; the
  TUI recent list is tested on the NULL-title session; existing 1.x tests
  stay.
- Manual check on Z270XX: `ccs search` finds the 2.5.1 session, `ccs show`
  prints it; `ccs list` counts 31 messages for
  `ses_5d9ec39bdffeqsL3OVeoxtVaVg` and `ccs show` prints its messages.
