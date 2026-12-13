use crate::session;
use std::borrow::Cow;

/// Role of a message in the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Assistant,
}

/// A single content block within a message.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentBlock {
    Text(String),
    ToolUse { name: String, input: String },
    ToolResult(String),
    Thinking(String),
}

/// Provenance of the rendered content. In Claude transcripts a tool result
/// can have the user role, and a message can contain several kinds of blocks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentKind {
    Text,
    Tool,
    Thinking,
    Mixed,
    #[default]
    Unknown,
}

impl ContentKind {
    pub fn of(blocks: &[ContentBlock]) -> Self {
        blocks
            .iter()
            .map(|block| match block {
                ContentBlock::Text(_) => Self::Text,
                ContentBlock::ToolUse { .. } | ContentBlock::ToolResult(_) => Self::Tool,
                ContentBlock::Thinking(_) => Self::Thinking,
            })
            .reduce(|a, b| if a == b { a } else { Self::Mixed })
            .unwrap_or_default()
    }
}

/// Controls how content blocks are rendered to a string.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentMode {
    /// All block types, newline-joined (for search).
    Full,
    /// Truncated with placeholders for tools, space-joined, XML-stripped (for tree preview).
    Preview { max_chars: usize },
    /// Text blocks only, space-joined (for title extraction).
    TextOnly,
}

/// A parsed JSONL record from a Claude session file.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionRecord {
    Message {
        role: MessageRole,
        content_blocks: Vec<ContentBlock>,
        uuid: Option<String>,
        parent_uuid: Option<String>,
        is_sidechain: bool,
    },
    Summary {
        text: String,
        is_compaction: bool,
        uuid: Option<String>,
        parent_uuid: Option<String>,
        leaf_uuid: Option<String>,
        is_sidechain: bool,
    },
    CustomTitle(String),
    AiTitle(String),
    AgentName(String),
    LastPrompt(String),
    CompactBoundary {
        uuid: Option<String>,
        parent_uuid: Option<String>,
        logical_parent_uuid: Option<String>,
        is_sidechain: bool,
    },
    /// Known record with type field but no specific handling (e.g. system without compact_boundary).
    /// Carries uuid/parent_uuid so it still participates in the DAG as a bridge node.
    Metadata {
        uuid: Option<String>,
        parent_uuid: Option<String>,
        is_sidechain: bool,
    },
    /// Unrecognized record type (e.g. progress, attachment).
    /// Carries uuid/parent_uuid so it still participates in the DAG as a bridge node.
    Other {
        uuid: Option<String>,
        parent_uuid: Option<String>,
        is_sidechain: bool,
    },
}

impl SessionRecord {
    /// Parse a single JSONL line into a typed SessionRecord.
    /// Returns `None` if the line is not valid JSON.
    pub fn from_jsonl(line: &str) -> Option<Self> {
        let json: serde_json::Value = serde_json::from_str(line).ok()?;
        Self::from_value(&json)
    }

    /// Parse a pre-parsed JSON value into a typed SessionRecord.
    /// Returns `None` if the value has no recognized `type` field.
    pub fn from_value(json: &serde_json::Value) -> Option<Self> {
        let record_type = session::extract_record_type(json)?;

        match record_type {
            "response_item" => parse_codex_response_item(json).or_else(|| Some(other_record(json))),
            "compacted" => Some(parse_compacted_record(json)),
            "user" | "assistant" => Some(parse_message_record(json, record_type)),
            "summary" | "compaction" => Some(parse_summary_record(json, record_type)),
            "custom-title" | "ai-title" | "agent-name" | "last-prompt" => {
                Some(parse_named_string_record(json, record_type))
            }
            "system" => Some(parse_system_record(json)),
            _ => Some(other_record(json)),
        }
    }

    /// Render content blocks to a string according to the given mode.
    pub fn render_content(blocks: &[ContentBlock], mode: &ContentMode) -> String {
        match mode {
            ContentMode::Full => render_full(blocks),
            ContentMode::TextOnly => render_text_only(blocks),
            ContentMode::Preview { max_chars } => render_preview(blocks, *max_chars),
        }
    }

    /// Get the DAG uuid for records that participate in the conversation DAG.
    pub fn dag_uuid(&self) -> Option<&str> {
        match self {
            SessionRecord::Message { uuid, .. }
            | SessionRecord::Summary { uuid, .. }
            | SessionRecord::CompactBoundary { uuid, .. }
            | SessionRecord::Metadata { uuid, .. }
            | SessionRecord::Other { uuid, .. } => uuid.as_deref(),
            _ => None,
        }
    }

    /// Get the DAG parent uuid for records that participate in the conversation DAG.
    /// For CompactBoundary, falls back to logical_parent_uuid when parent_uuid is None.
    pub fn dag_parent_uuid(&self) -> Option<&str> {
        match self {
            SessionRecord::Message { parent_uuid, .. }
            | SessionRecord::Summary { parent_uuid, .. }
            | SessionRecord::Metadata { parent_uuid, .. }
            | SessionRecord::Other { parent_uuid, .. } => parent_uuid.as_deref(),
            SessionRecord::CompactBoundary {
                parent_uuid,
                logical_parent_uuid,
                ..
            } => parent_uuid.as_deref().or(logical_parent_uuid.as_deref()),
            _ => None,
        }
    }

    /// Returns true if this record is marked as a sidechain (subagent) message.
    pub fn is_sidechain(&self) -> bool {
        match self {
            SessionRecord::Message { is_sidechain, .. }
            | SessionRecord::Summary { is_sidechain, .. }
            | SessionRecord::CompactBoundary { is_sidechain, .. }
            | SessionRecord::Metadata { is_sidechain, .. }
            | SessionRecord::Other { is_sidechain, .. } => *is_sidechain,
            _ => false,
        }
    }

    /// Get the content blocks for Message records. Returns empty slice for other types.
    pub fn content_blocks(&self) -> &[ContentBlock] {
        match self {
            SessionRecord::Message { content_blocks, .. } => content_blocks,
            _ => &[],
        }
    }
}

/// Codex `compacted` records carry the summary text in `payload.message`.
fn parse_compacted_record(json: &serde_json::Value) -> SessionRecord {
    let text = json
        .get("payload")
        .and_then(|p| p.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    SessionRecord::Summary {
        text,
        is_compaction: true,
        uuid: session::extract_uuid(json),
        parent_uuid: session::extract_parent_uuid_or_logical(json),
        leaf_uuid: session::extract_leaf_uuid(json),
        is_sidechain: session::is_sidechain(json),
    }
}

fn parse_message_record(json: &serde_json::Value, record_type: &str) -> SessionRecord {
    let role = if record_type == "user" {
        MessageRole::User
    } else {
        MessageRole::Assistant
    };
    let content_blocks = json
        .get("message")
        .and_then(|m| m.get("content"))
        .map(parse_content_blocks)
        .unwrap_or_default();
    SessionRecord::Message {
        role,
        content_blocks,
        uuid: session::extract_uuid(json),
        parent_uuid: session::extract_parent_uuid_or_logical(json),
        is_sidechain: session::is_sidechain(json),
    }
}

fn parse_summary_record(json: &serde_json::Value, record_type: &str) -> SessionRecord {
    let text = json
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    SessionRecord::Summary {
        text,
        is_compaction: record_type == "compaction",
        uuid: session::extract_uuid(json),
        parent_uuid: session::extract_parent_uuid_or_logical(json),
        leaf_uuid: session::extract_leaf_uuid(json),
        is_sidechain: session::is_sidechain(json),
    }
}

/// Records that wrap a single string field (titles, agent name, last prompt).
fn parse_named_string_record(json: &serde_json::Value, record_type: &str) -> SessionRecord {
    match record_type {
        "custom-title" => string_field_record(json, "customTitle", SessionRecord::CustomTitle),
        "ai-title" => string_field_record(json, "aiTitle", SessionRecord::AiTitle),
        "agent-name" => string_field_record(json, "agentName", SessionRecord::AgentName),
        _ => string_field_record(json, "lastPrompt", SessionRecord::LastPrompt),
    }
}

fn string_field_record(
    json: &serde_json::Value,
    field: &str,
    make: fn(String) -> SessionRecord,
) -> SessionRecord {
    let value = json
        .get(field)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    make(value)
}

fn parse_system_record(json: &serde_json::Value) -> SessionRecord {
    let subtype = json.get("subtype").and_then(|v| v.as_str());
    if subtype == Some("compact_boundary") {
        SessionRecord::CompactBoundary {
            uuid: session::extract_uuid(json),
            parent_uuid: session::extract_parent_uuid(json),
            logical_parent_uuid: json
                .get("logicalParentUuid")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            is_sidechain: session::is_sidechain(json),
        }
    } else {
        SessionRecord::Metadata {
            uuid: session::extract_uuid(json),
            parent_uuid: session::extract_parent_uuid_or_logical(json),
            is_sidechain: session::is_sidechain(json),
        }
    }
}

/// Fallback for unrecognized record types; keeps uuid/parent_uuid so the
/// record still participates in the DAG as a bridge node.
fn other_record(json: &serde_json::Value) -> SessionRecord {
    SessionRecord::Other {
        uuid: session::extract_uuid(json),
        parent_uuid: session::extract_parent_uuid_or_logical(json),
        is_sidechain: session::is_sidechain(json),
    }
}

fn parse_codex_response_item(json: &serde_json::Value) -> Option<SessionRecord> {
    let payload = json.get("payload")?;
    let payload_type = payload.get("type").and_then(|v| v.as_str())?;

    match payload_type {
        "message" => parse_codex_chat_message(json, payload),
        "function_call"
        | "local_shell_call"
        | "custom_tool_call"
        | "tool_search_call"
        | "web_search_call"
        | "image_generation_call" => parse_codex_tool_call(payload_type, payload),
        "function_call_output" | "custom_tool_call_output" | "tool_search_output" => {
            Some(parse_codex_tool_result(payload_type, payload))
        }
        "reasoning" => parse_codex_reasoning(payload),
        _ => None,
    }
}

fn parse_codex_chat_message(
    json: &serde_json::Value,
    payload: &serde_json::Value,
) -> Option<SessionRecord> {
    let role = match payload.get("role").and_then(|v| v.as_str())? {
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        // Developer/system rollout entries are context metadata, not user-visible
        // conversation rows for search/recent summaries.
        _ => return None,
    };
    let content_blocks = payload
        .get("content")
        .map(parse_content_blocks)
        .unwrap_or_default();
    Some(SessionRecord::Message {
        role,
        content_blocks,
        uuid: session::extract_uuid(json),
        parent_uuid: session::extract_parent_uuid_or_logical(json),
        is_sidechain: session::is_sidechain(json),
    })
}

fn parse_codex_tool_call(payload_type: &str, payload: &serde_json::Value) -> Option<SessionRecord> {
    let (name, input) = match payload_type {
        "function_call" => (
            codex_call_name(payload, "function_call"),
            codex_field_string(payload, "arguments"),
        ),
        "local_shell_call" => (
            "local_shell".to_string(),
            codex_field_json(payload, "action"),
        ),
        "custom_tool_call" => (
            codex_call_name(payload, "custom_tool"),
            codex_field_string(payload, "input"),
        ),
        "tool_search_call" => (
            "tool_search".to_string(),
            codex_field_json(payload, "arguments"),
        ),
        "web_search_call" => (
            "web_search".to_string(),
            codex_field_json(payload, "action"),
        ),
        "image_generation_call" => ("image_generation".to_string(), json_to_string(payload)),
        _ => return None,
    };
    Some(codex_assistant_message(vec![ContentBlock::ToolUse {
        name,
        input,
    }]))
}

fn parse_codex_tool_result(payload_type: &str, payload: &serde_json::Value) -> SessionRecord {
    // tool_search_output has no single `output` field; keep the whole payload.
    let content = if payload_type == "tool_search_output" {
        json_to_string(payload)
    } else {
        payload
            .get("output")
            .map(render_codex_tool_output)
            .unwrap_or_default()
    };
    codex_assistant_message(vec![ContentBlock::ToolResult(content)])
}

fn parse_codex_reasoning(payload: &serde_json::Value) -> Option<SessionRecord> {
    let mut parts = Vec::new();
    collect_codex_reasoning_text(payload.get("summary"), &mut parts);
    collect_codex_reasoning_text(payload.get("content"), &mut parts);
    if parts.is_empty() {
        return None;
    }
    Some(codex_assistant_message(
        parts.into_iter().map(ContentBlock::Thinking).collect(),
    ))
}

/// Tool name from the payload, or the given fallback when absent.
fn codex_call_name(payload: &serde_json::Value, fallback: &str) -> String {
    payload
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback)
        .to_string()
}

/// Payload field as a plain string when it is one, else as raw JSON, else empty.
fn codex_field_string(payload: &serde_json::Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| payload.get(key).map(json_to_string))
        .unwrap_or_default()
}

/// Payload field rendered as raw JSON, or empty when absent.
fn codex_field_json(payload: &serde_json::Value, key: &str) -> String {
    payload.get(key).map(json_to_string).unwrap_or_default()
}

fn codex_assistant_message(content_blocks: Vec<ContentBlock>) -> SessionRecord {
    SessionRecord::Message {
        role: MessageRole::Assistant,
        content_blocks,
        uuid: None,
        parent_uuid: None,
        is_sidechain: false,
    }
}

fn json_to_string(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn render_codex_tool_output(value: &serde_json::Value) -> String {
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    if value.as_array().is_some() {
        let blocks = parse_content_blocks(value);
        let rendered = SessionRecord::render_content(&blocks, &ContentMode::Full);
        if !rendered.is_empty() {
            return rendered;
        }
    }
    json_to_string(value)
}

fn collect_codex_reasoning_text(value: Option<&serde_json::Value>, out: &mut Vec<String>) {
    let Some(value) = value else {
        return;
    };
    if let Some(s) = value.as_str() {
        push_reasoning_part(s, out);
        return;
    }
    if let Some(arr) = value.as_array() {
        for item in arr {
            if let Some(text) = item
                .get("text")
                .or_else(|| item.get("summary"))
                .and_then(|v| v.as_str())
            {
                push_reasoning_part(text, out);
            }
        }
    }
}

fn push_reasoning_part(text: &str, out: &mut Vec<String>) {
    if !text.trim().is_empty() {
        out.push(text.to_string());
    }
}

/// Parse raw JSON content value into typed ContentBlocks.
pub(crate) fn parse_content_blocks(raw: &serde_json::Value) -> Vec<ContentBlock> {
    if let Some(s) = raw.as_str() {
        return vec![ContentBlock::Text(s.to_string())];
    }
    match raw.as_array() {
        Some(arr) => arr.iter().filter_map(parse_content_block_item).collect(),
        None => Vec::new(),
    }
}

/// Parse a single content-array item into a ContentBlock.
/// Returns `None` for unknown block types and text blocks without text.
fn parse_content_block_item(item: &serde_json::Value) -> Option<ContentBlock> {
    let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match item_type {
        // connector_text carries plain text just like a regular text block.
        "text" | "input_text" | "output_text" | "connector_text" => parse_text_block(item),
        "tool_use" => Some(parse_tool_use_block(item)),
        "tool_result" => Some(parse_tool_result_block(item)),
        "thinking" => parse_thinking_block(item),
        "server_tool_use" => Some(parse_server_tool_use_block(item)),
        _ => placeholder_block(item_type),
    }
}

/// The fixed placeholder for a block whose payload is not text (images,
/// documents, redacted thinking); `None` for unknown block types.
fn placeholder_block(item_type: &str) -> Option<ContentBlock> {
    match item_type {
        "image" | "input_image" => Some(ContentBlock::Text("[image]".to_string())),
        "document" => Some(ContentBlock::Text("[document]".to_string())),
        "redacted_thinking" => Some(ContentBlock::Thinking("[redacted]".to_string())),
        _ => None,
    }
}

fn parse_text_block(item: &serde_json::Value) -> Option<ContentBlock> {
    item.get("text")
        .and_then(|t| t.as_str())
        .map(|text| ContentBlock::Text(text.to_string()))
}

fn parse_tool_use_block(item: &serde_json::Value) -> ContentBlock {
    let name = item
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("unknown")
        .to_string();
    let input = item
        .get("input")
        .map(|i| serde_json::to_string(i).unwrap_or_default())
        .unwrap_or_default();
    ContentBlock::ToolUse { name, input }
}

fn parse_tool_result_block(item: &serde_json::Value) -> ContentBlock {
    let content = match item.get("content") {
        Some(c) => render_tool_result_content(c),
        None => String::new(),
    };
    ContentBlock::ToolResult(content)
}

fn render_tool_result_content(content: &serde_json::Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    match content.as_array() {
        Some(arr) => arr
            .iter()
            .filter_map(tool_result_entry_text)
            .collect::<Vec<_>>()
            .join("\n"),
        None => serde_json::to_string(content).unwrap_or_default(),
    }
}

fn tool_result_entry_text(entry: &serde_json::Value) -> Option<String> {
    let entry_type = entry.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match entry_type {
        "text" => entry
            .get("text")
            .and_then(|t| t.as_str())
            .map(|t| t.to_string()),
        "image" => Some("[image]".to_string()),
        "document" => Some("[document]".to_string()),
        _ => None,
    }
}

fn parse_thinking_block(item: &serde_json::Value) -> Option<ContentBlock> {
    item.get("thinking")
        .and_then(|t| t.as_str())
        .map(|t| ContentBlock::Thinking(t.to_string()))
}

fn parse_server_tool_use_block(item: &serde_json::Value) -> ContentBlock {
    let name = item
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("unknown")
        .to_string();
    ContentBlock::ToolUse {
        name,
        input: String::new(),
    }
}

/// Full mode: all block types, newline-joined (matches extract_message_content behavior).
fn render_full(blocks: &[ContentBlock]) -> String {
    let parts: Vec<String> = blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text(t) => normalize_command_markup(t).into_owned(),
            ContentBlock::ToolUse { name, input } => {
                if input.is_empty() {
                    name.clone()
                } else {
                    input.clone()
                }
            }
            ContentBlock::ToolResult(c) => c.clone(),
            ContentBlock::Thinking(t) => t.clone(),
        })
        .collect();
    parts.join("\n")
}

/// TextOnly mode: text blocks only, space-joined (matches extract_text_content behavior).
fn render_text_only(blocks: &[ContentBlock]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        let ContentBlock::Text(text) = block else {
            continue;
        };
        let normalized = normalize_command_markup(text);
        let trimmed = normalized.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    parts.join(" ")
}

/// Preview mode: all types with placeholders, space-joined, XML-stripped, truncated.
/// Matches extract_preview behavior from tree/mod.rs.
fn render_preview(blocks: &[ContentBlock], max_chars: usize) -> String {
    let parts: Vec<String> = blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text(t) => normalize_command_markup(t).into_owned(),
            ContentBlock::ToolUse { name, .. } => format!("[tool: {}]", name),
            ContentBlock::ToolResult(_) => "[tool_result]".to_string(),
            ContentBlock::Thinking(t) => t.clone(),
        })
        .collect();
    let joined = parts.join(" ");

    let stripped = strip_xml_tags(&joined);
    let sanitized = stripped
        .replace('\n', " ")
        .replace('\r', "")
        .replace('\t', " ");

    let collapsed = collapse_spaces(&sanitized);

    if collapsed.chars().count() > max_chars {
        collapsed.chars().take(max_chars).collect::<String>() + "..."
    } else {
        collapsed
    }
}

/// Strip XML/HTML-like tags from text, replacing them with spaces.
fn strip_xml_tags(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                result.push(' ');
            }
            _ if !in_tag => result.push(ch),
            _ => {}
        }
    }
    result
}

const COMMAND_NAME_OPEN: &str = "<command-name>";
const COMMAND_NAME_CLOSE: &str = "</command-name>";
const COMMAND_MESSAGE_OPEN: &str = "<command-message>";
const COMMAND_MESSAGE_CLOSE: &str = "</command-message>";
const COMMAND_ARGS_OPEN: &str = "<command-args>";
const COMMAND_ARGS_CLOSE: &str = "</command-args>";

fn normalize_command_markup(text: &str) -> Cow<'_, str> {
    if !text.contains("<command-") {
        return Cow::Borrowed(text);
    }

    let mut output = String::with_capacity(text.len());
    let mut rest = text;

    while let Some((tag_start, tag_kind)) = next_command_tag(rest) {
        output.push_str(&rest[..tag_start]);
        rest = &rest[tag_start..];

        let Some((rendered, after_tag)) = render_command_tag(rest, tag_kind) else {
            output.push_str(rest);
            return Cow::Owned(output);
        };
        output.push_str(&rendered);
        rest = after_tag;
    }

    output.push_str(rest);
    Cow::Owned(output)
}

/// Renders the `tag_kind` tag at the start of `text` (with the tags that
/// belong to it) and returns the rendering and the text after it; `None` when
/// the tag is not closed.
fn render_command_tag(text: &str, tag_kind: CommandTag) -> Option<(String, &str)> {
    match tag_kind {
        CommandTag::Message => render_command_message_tag(text),
        CommandTag::Name => render_command_name_tag(text),
        CommandTag::Args => {
            let (args, after_args) = parse_tag_at(text, COMMAND_ARGS_OPEN, COMMAND_ARGS_CLOSE)?;
            Some((args.trim().to_string(), after_args))
        }
    }
}

/// `<command-message>`, swallowing the `<command-name>` paired with it, then
/// optional `<command-args>`.
fn render_command_message_tag(text: &str) -> Option<(String, &str)> {
    let (value, after_message) = parse_tag_at(text, COMMAND_MESSAGE_OPEN, COMMAND_MESSAGE_CLOSE)?;

    // Claude Code emits <command-message>name</command-message> and
    // <command-name>/name</command-name> as a pair for one slash
    // invocation (processSlashCommand.tsx). Swallow the trailing
    // <command-name> so the preview doesn't render "/foo /foo".
    let after_message = match parse_tag_at(
        after_message.trim_start(),
        COMMAND_NAME_OPEN,
        COMMAND_NAME_CLOSE,
    ) {
        Some((_, after_name)) => after_name,
        None => after_message,
    };

    Some(render_command_with_optional_args(value, after_message))
}

/// `<command-name>`, or the `<command-message>` right after it when there is
/// one, then optional `<command-args>`.
fn render_command_name_tag(text: &str) -> Option<(String, &str)> {
    let (name, after_name) = parse_tag_at(text, COMMAND_NAME_OPEN, COMMAND_NAME_CLOSE)?;

    let after_gap = after_name.trim_start();
    if !after_gap.starts_with(COMMAND_MESSAGE_OPEN) {
        return Some(render_command_with_optional_args(name, after_name));
    }
    match parse_tag_at(after_gap, COMMAND_MESSAGE_OPEN, COMMAND_MESSAGE_CLOSE) {
        Some((message, after_message)) => {
            Some(render_command_with_optional_args(message, after_message))
        }
        // An unclosed message after the name: render the name, keep the rest.
        None => Some((slash_command(name), after_name)),
    }
}

#[derive(Clone, Copy)]
enum CommandTag {
    Name,
    Message,
    Args,
}

fn next_command_tag(text: &str) -> Option<(usize, CommandTag)> {
    [
        text.find(COMMAND_NAME_OPEN)
            .map(|idx| (idx, CommandTag::Name)),
        text.find(COMMAND_MESSAGE_OPEN)
            .map(|idx| (idx, CommandTag::Message)),
        text.find(COMMAND_ARGS_OPEN)
            .map(|idx| (idx, CommandTag::Args)),
    ]
    .into_iter()
    .flatten()
    .min_by_key(|(idx, _)| *idx)
}

fn parse_tag_at<'a>(text: &'a str, open: &str, close: &str) -> Option<(&'a str, &'a str)> {
    let body = text.strip_prefix(open)?;
    let close_start = body.find(close)?;
    let value = &body[..close_start];
    let rest = &body[close_start + close.len()..];
    Some((value, rest))
}

fn render_command_with_optional_args<'a>(
    command: &str,
    after_command: &'a str,
) -> (String, &'a str) {
    let mut rendered = slash_command(command);
    let after_gap = after_command.trim_start();

    if let Some((args, after_args)) = parse_tag_at(after_gap, COMMAND_ARGS_OPEN, COMMAND_ARGS_CLOSE)
    {
        append_command_args(&mut rendered, args);
        (rendered, after_args)
    } else {
        (rendered, after_command)
    }
}

fn append_command_args(rendered: &mut String, args: &str) {
    let args = args.trim();
    if args.is_empty() {
        return;
    }
    if rendered.trim().is_empty() {
        rendered.push_str(args);
    } else {
        rendered.push(' ');
        rendered.push_str(args);
    }
}

fn slash_command(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

/// Parse a raw JSON content value and render it as text-only (TextOnly mode).
/// Returns None if the result is empty.
pub fn render_text_content(content: &serde_json::Value) -> Option<String> {
    let blocks = parse_content_blocks(content);
    let text = SessionRecord::render_content(&blocks, &ContentMode::TextOnly);
    if text.is_empty() { None } else { Some(text) }
}

/// Collapse runs of multiple spaces into single spaces.
fn collapse_spaces(text: &str) -> String {
    let mut prev_space = false;
    text.chars()
        .filter(|c| {
            if *c == ' ' {
                if prev_space {
                    return false;
                }
                prev_space = true;
            } else {
                prev_space = false;
            }
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- from_jsonl tests ---

    #[test]
    fn test_from_jsonl_user_message() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Hello"}]},"sessionId":"s1","uuid":"u1","timestamp":"2025-01-01T00:00:00Z"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::Message {
                role,
                content_blocks,
                uuid,
                ..
            } => {
                assert_eq!(role, MessageRole::User);
                assert_eq!(content_blocks.len(), 1);
                assert_eq!(content_blocks[0], ContentBlock::Text("Hello".into()));
                assert_eq!(uuid, Some("u1".into()));
            }
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_from_jsonl_assistant_message() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Hi there"}]},"sessionId":"s1","uuid":"u2","parentUuid":"u1","timestamp":"2025-01-01T00:01:00Z"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::Message {
                role,
                uuid,
                parent_uuid,
                ..
            } => {
                assert_eq!(role, MessageRole::Assistant);
                assert_eq!(uuid, Some("u2".into()));
                assert_eq!(parent_uuid, Some("u1".into()));
            }
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_from_jsonl_summary() {
        let line = r#"{"type":"summary","summary":"A discussion about Rust","sessionId":"s1","uuid":"su1","parentUuid":"u2","leafUuid":"u2"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::Summary {
                text,
                is_compaction,
                uuid,
                leaf_uuid,
                ..
            } => {
                assert_eq!(text, "A discussion about Rust");
                assert!(!is_compaction);
                assert_eq!(uuid, Some("su1".into()));
                assert_eq!(leaf_uuid, Some("u2".into()));
            }
            other => panic!("Expected Summary, got {:?}", other),
        }
    }

    #[test]
    fn test_from_jsonl_compaction() {
        let line = r#"{"type":"compaction","summary":"Compacted context","sessionId":"s1","uuid":"c1","parentUuid":"u3"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::Summary {
                text,
                is_compaction,
                ..
            } => {
                assert_eq!(text, "Compacted context");
                assert!(is_compaction);
            }
            other => panic!("Expected Summary (compaction), got {:?}", other),
        }
    }

    #[test]
    fn test_from_jsonl_custom_title() {
        let line = r#"{"type":"custom-title","customTitle":"My Session Title","sessionId":"s1"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        assert_eq!(
            record,
            SessionRecord::CustomTitle("My Session Title".into())
        );
    }

    #[test]
    fn test_from_jsonl_ai_title() {
        let line = r#"{"type":"ai-title","aiTitle":"AI Generated Title","sessionId":"s1"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        assert_eq!(record, SessionRecord::AiTitle("AI Generated Title".into()));
    }

    #[test]
    fn test_from_jsonl_agent_name() {
        let line = r#"{"type":"agent-name","agentName":"code-reviewer","sessionId":"s1"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        assert_eq!(record, SessionRecord::AgentName("code-reviewer".into()));
    }

    #[test]
    fn test_from_jsonl_last_prompt() {
        let line =
            r#"{"type":"last-prompt","lastPrompt":"Fix the bug in parser","sessionId":"s1"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        assert_eq!(
            record,
            SessionRecord::LastPrompt("Fix the bug in parser".into())
        );
    }

    #[test]
    fn test_from_jsonl_compact_boundary() {
        let line = r#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","logicalParentUuid":"u2","sessionId":"s1","timestamp":"2025-01-01T00:03:00Z"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::CompactBoundary {
                uuid,
                parent_uuid,
                logical_parent_uuid,
                ..
            } => {
                assert_eq!(uuid, Some("cb1".into()));
                assert_eq!(parent_uuid, None);
                assert_eq!(logical_parent_uuid, Some("u2".into()));
            }
            other => panic!("Expected CompactBoundary, got {:?}", other),
        }
    }

    #[test]
    fn test_from_jsonl_unknown_type() {
        let line = r#"{"type":"unknown-future-type","data":"something"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        assert!(matches!(record, SessionRecord::Other { .. }));
    }

    #[test]
    fn test_from_jsonl_invalid_json() {
        let line = "not valid json at all";
        assert!(SessionRecord::from_jsonl(line).is_none());
    }

    #[test]
    fn test_from_jsonl_system_non_compact_boundary() {
        let line = r#"{"type":"system","subtype":"other_subtype","sessionId":"s1"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        assert!(matches!(record, SessionRecord::Metadata { .. }));
    }

    #[test]
    fn test_from_jsonl_sidechain_message() {
        let line = r#"{"type":"user","message":{"role":"user","content":"sub-task"},"sessionId":"s1","uuid":"su1","isSidechain":true}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        assert!(record.is_sidechain());
    }

    #[test]
    fn test_from_jsonl_message_plain_string_content() {
        let line = r#"{"type":"user","message":{"role":"user","content":"plain text"},"sessionId":"s1","uuid":"u1"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::Message { content_blocks, .. } => {
                assert_eq!(
                    content_blocks,
                    vec![ContentBlock::Text("plain text".into())]
                );
            }
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_from_jsonl_message_with_tool_use() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Read","input":{"file_path":"/tmp/test.txt"}}]},"sessionId":"s1","uuid":"u1"}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::Message { content_blocks, .. } => {
                assert_eq!(content_blocks.len(), 1);
                match &content_blocks[0] {
                    ContentBlock::ToolUse { name, input } => {
                        assert_eq!(name, "Read");
                        assert!(input.contains("file_path"));
                    }
                    other => panic!("Expected ToolUse, got {:?}", other),
                }
            }
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_from_jsonl_no_type_field() {
        let line = r#"{"data":"no type field here"}"#;
        assert!(SessionRecord::from_jsonl(line).is_none());
    }

    // --- render_content tests ---

    #[test]
    fn test_render_full_text_and_tool_use_and_thinking() {
        let blocks = vec![
            ContentBlock::Thinking("Let me think...".into()),
            ContentBlock::Text("Here is the answer".into()),
            ContentBlock::ToolUse {
                name: "Bash".into(),
                input: r#"{"command":"ls"}"#.into(),
            },
            ContentBlock::ToolResult("file1.txt\nfile2.txt".into()),
        ];
        let result = SessionRecord::render_content(&blocks, &ContentMode::Full);
        assert!(result.contains("Let me think..."));
        assert!(result.contains("Here is the answer"));
        assert!(result.contains(r#"{"command":"ls"}"#));
        assert!(result.contains("file1.txt"));
        // Full mode joins with newlines
        assert!(result.contains('\n'));
    }

    #[test]
    fn test_render_text_only() {
        let blocks = vec![
            ContentBlock::Thinking("internal thought".into()),
            ContentBlock::Text("Hello world".into()),
            ContentBlock::ToolUse {
                name: "Read".into(),
                input: "{}".into(),
            },
            ContentBlock::Text("Goodbye".into()),
        ];
        let result = SessionRecord::render_content(&blocks, &ContentMode::TextOnly);
        assert_eq!(result, "Hello world Goodbye");
    }

    #[test]
    fn test_render_text_only_trims_whitespace() {
        let blocks = vec![
            ContentBlock::Text("  spaced  ".into()),
            ContentBlock::Text("".into()),
            ContentBlock::Text("end".into()),
        ];
        let result = SessionRecord::render_content(&blocks, &ContentMode::TextOnly);
        assert_eq!(result, "spaced end");
    }

    #[test]
    fn test_render_command_message_as_slash_command() {
        let blocks = vec![ContentBlock::Text(
            "<command-message>revdiff:revdiff</command-message>".into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::Full),
            "/revdiff:revdiff"
        );
        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/revdiff:revdiff"
        );
        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::Preview { max_chars: 200 }),
            "/revdiff:revdiff"
        );
    }

    #[test]
    fn test_render_command_message_preserves_existing_slash() {
        let blocks = vec![ContentBlock::Text(
            "<command-message>/login</command-message>".into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/login"
        );
    }

    #[test]
    fn test_render_command_name_suppressed_when_message_follows() {
        let blocks = vec![ContentBlock::Text(
            "<command-name>revdiff</command-name><command-message>revdiff:revdiff</command-message>"
                .into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/revdiff:revdiff"
        );
    }

    #[test]
    fn test_render_command_message_suppresses_following_name() {
        // Claude Code emits both tags as a pair for one slash invocation
        // (processSlashCommand.tsx -> formatSlashCommandLoadingMetadata).
        // The trailing <command-name> must be swallowed, not rendered twice.
        let blocks = vec![ContentBlock::Text(
            "<command-message>fpf</command-message>\n<command-name>/fpf</command-name>".into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/fpf"
        );
        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::Preview { max_chars: 200 }),
            "/fpf"
        );
    }

    #[test]
    fn test_render_command_message_suppresses_following_name_with_args() {
        let blocks = vec![ContentBlock::Text(
            "<command-message>foo</command-message>\n<command-name>/foo</command-name>\n<command-args>bar baz</command-args>".into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/foo bar baz"
        );
    }

    #[test]
    fn test_render_command_name_only_as_slash_command() {
        let blocks = vec![ContentBlock::Text(
            "<command-name>status</command-name>".into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/status"
        );
    }

    #[test]
    fn test_render_empty_command_args_are_suppressed() {
        let blocks = vec![ContentBlock::Text(
            "<command-message>revdiff:revdiff</command-message><command-args></command-args>"
                .into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/revdiff:revdiff"
        );
    }

    #[test]
    fn test_render_command_message_with_args() {
        let blocks = vec![ContentBlock::Text(
            "<command-message>foo</command-message><command-args>bar baz</command-args>".into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::Full),
            "/foo bar baz"
        );
        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::Preview { max_chars: 200 }),
            "/foo bar baz"
        );
    }

    #[test]
    fn test_render_command_name_with_args() {
        let blocks = vec![ContentBlock::Text(
            "<command-name>foo</command-name><command-args>bar baz</command-args>".into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/foo bar baz"
        );
    }

    #[test]
    fn test_render_command_message_beats_name_and_keeps_args() {
        let blocks = vec![ContentBlock::Text(
            "<command-name>ignored</command-name><command-message>foo</command-message><command-args>bar baz</command-args>"
                .into(),
        )];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::TextOnly),
            "/foo bar baz"
        );
    }

    #[test]
    fn test_render_standalone_command_args() {
        let empty = vec![ContentBlock::Text("<command-args></command-args>".into())];
        assert_eq!(
            SessionRecord::render_content(&empty, &ContentMode::TextOnly),
            ""
        );

        let non_empty = vec![ContentBlock::Text(
            "<command-args>bar baz</command-args>".into(),
        )];
        assert_eq!(
            SessionRecord::render_content(&non_empty, &ContentMode::TextOnly),
            "bar baz"
        );
    }

    #[test]
    fn test_render_malformed_command_tag_unchanged() {
        let blocks = vec![ContentBlock::Text("<command-message>revdiff".into())];

        assert_eq!(
            SessionRecord::render_content(&blocks, &ContentMode::Full),
            "<command-message>revdiff"
        );
    }

    #[test]
    fn render_command_markup_when_paired_tag_unclosed_then_kept_as_text() {
        let render = |text: &str| {
            SessionRecord::render_content(&[ContentBlock::Text(text.into())], &ContentMode::Full)
        };

        assert_eq!(render("say <command-name>foo"), "say <command-name>foo");
        assert_eq!(
            render("<command-message>foo</command-message> <command-name>/foo"),
            "/foo <command-name>/foo"
        );
        assert_eq!(
            render("<command-name>foo</command-name><command-message>bar"),
            "/foo<command-message>bar"
        );
    }

    #[test]
    fn test_render_preview_truncated() {
        let blocks = vec![ContentBlock::Text(
            "This is a very long message that should be truncated".into(),
        )];
        let result =
            SessionRecord::render_content(&blocks, &ContentMode::Preview { max_chars: 20 });
        assert!(result.ends_with("..."));
        // 20 chars + "..."
        assert!(result.chars().count() <= 23);
    }

    #[test]
    fn test_render_preview_tool_placeholders() {
        let blocks = vec![
            ContentBlock::Text("Running command".into()),
            ContentBlock::ToolUse {
                name: "Bash".into(),
                input: r#"{"command":"ls -la"}"#.into(),
            },
            ContentBlock::ToolResult("output here".into()),
        ];
        let result =
            SessionRecord::render_content(&blocks, &ContentMode::Preview { max_chars: 200 });
        assert!(result.contains("Running command"));
        assert!(result.contains("[tool: Bash]"));
        assert!(result.contains("[tool_result]"));
    }

    #[test]
    fn test_render_preview_strips_xml() {
        let blocks = vec![ContentBlock::Text(
            "<system-reminder>hidden</system-reminder>visible".into(),
        )];
        let result =
            SessionRecord::render_content(&blocks, &ContentMode::Preview { max_chars: 200 });
        assert!(!result.contains("<system-reminder>"));
        assert!(result.contains("visible"));
    }

    #[test]
    fn test_render_preview_collapses_whitespace() {
        let blocks = vec![ContentBlock::Text("word1   word2\n\nword3".into())];
        let result =
            SessionRecord::render_content(&blocks, &ContentMode::Preview { max_chars: 200 });
        assert!(!result.contains("  "));
        assert!(!result.contains('\n'));
    }

    #[test]
    fn test_render_full_empty_blocks() {
        let result = SessionRecord::render_content(&[], &ContentMode::Full);
        assert_eq!(result, "");
    }

    #[test]
    fn test_render_text_only_no_text_blocks() {
        let blocks = vec![
            ContentBlock::ToolUse {
                name: "Read".into(),
                input: "{}".into(),
            },
            ContentBlock::Thinking("thought".into()),
        ];
        let result = SessionRecord::render_content(&blocks, &ContentMode::TextOnly);
        assert_eq!(result, "");
    }

    // --- convenience method tests ---

    #[test]
    fn test_dag_uuid_message() {
        let record = SessionRecord::Message {
            role: MessageRole::User,
            content_blocks: vec![],
            uuid: Some("u1".into()),
            parent_uuid: None,
            is_sidechain: false,
        };
        assert_eq!(record.dag_uuid(), Some("u1"));
    }

    #[test]
    fn test_dag_uuid_summary() {
        let record = SessionRecord::Summary {
            text: "test".into(),
            is_compaction: false,
            uuid: Some("su1".into()),
            parent_uuid: None,
            leaf_uuid: None,
            is_sidechain: false,
        };
        assert_eq!(record.dag_uuid(), Some("su1"));
    }

    #[test]
    fn test_dag_uuid_compact_boundary() {
        let record = SessionRecord::CompactBoundary {
            uuid: Some("cb1".into()),
            parent_uuid: None,
            logical_parent_uuid: Some("u2".into()),
            is_sidechain: false,
        };
        assert_eq!(record.dag_uuid(), Some("cb1"));
    }

    #[test]
    fn test_dag_uuid_metadata_without_uuid_returns_none() {
        let meta = SessionRecord::Metadata {
            uuid: None,
            parent_uuid: None,
            is_sidechain: false,
        };
        let other = SessionRecord::Other {
            uuid: None,
            parent_uuid: None,
            is_sidechain: false,
        };
        assert_eq!(meta.dag_uuid(), None);
        assert_eq!(other.dag_uuid(), None);
        assert_eq!(SessionRecord::CustomTitle("t".into()).dag_uuid(), None);
    }

    #[test]
    fn test_dag_uuid_metadata_with_uuid_returns_it() {
        let meta = SessionRecord::Metadata {
            uuid: Some("m1".into()),
            parent_uuid: None,
            is_sidechain: false,
        };
        let other = SessionRecord::Other {
            uuid: Some("o1".into()),
            parent_uuid: None,
            is_sidechain: false,
        };
        assert_eq!(meta.dag_uuid(), Some("m1"));
        assert_eq!(other.dag_uuid(), Some("o1"));
    }

    #[test]
    fn test_dag_parent_uuid_compact_boundary_logical_fallback() {
        let record = SessionRecord::CompactBoundary {
            uuid: Some("cb1".into()),
            parent_uuid: None,
            logical_parent_uuid: Some("u2".into()),
            is_sidechain: false,
        };
        assert_eq!(record.dag_parent_uuid(), Some("u2"));
    }

    #[test]
    fn test_dag_parent_uuid_compact_boundary_prefers_parent() {
        let record = SessionRecord::CompactBoundary {
            uuid: Some("cb1".into()),
            parent_uuid: Some("p1".into()),
            logical_parent_uuid: Some("u2".into()),
            is_sidechain: false,
        };
        assert_eq!(record.dag_parent_uuid(), Some("p1"));
    }

    #[test]
    fn test_content_blocks_non_message_returns_empty() {
        let record = SessionRecord::Summary {
            text: "test".into(),
            is_compaction: false,
            uuid: None,
            parent_uuid: None,
            leaf_uuid: None,
            is_sidechain: false,
        };
        assert!(record.content_blocks().is_empty());
    }

    #[test]
    fn test_is_sidechain_false_by_default() {
        let other = SessionRecord::Other {
            uuid: None,
            parent_uuid: None,
            is_sidechain: false,
        };
        assert!(!other.is_sidechain());
        assert!(!SessionRecord::CustomTitle("t".into()).is_sidechain());
    }

    // --- parse_content_blocks new block types ---

    #[test]
    fn test_parse_tool_result_with_array_content() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "tool_result", "content": [
                {"type": "text", "text": "file output"},
                {"type": "image"},
                {"type": "document"}
            ]}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            ContentBlock::ToolResult(c) => {
                assert!(c.contains("file output"));
                assert!(c.contains("[image]"));
                assert!(c.contains("[document]"));
            }
            other => panic!("Expected ToolResult, got {:?}", other),
        }
    }

    #[test]
    fn test_parse_tool_result_with_array_unknown_entry_type() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "tool_result", "content": [
                {"type": "text", "text": "hello"},
                {"type": "unknown_future_type", "data": "ignored"}
            ]}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            ContentBlock::ToolResult(c) => {
                assert_eq!(c, "hello");
            }
            other => panic!("Expected ToolResult, got {:?}", other),
        }
    }

    #[test]
    fn test_parse_tool_result_string_and_json_content() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "tool_result", "content": "plain output"},
            {"type": "tool_result", "content": {"status": "ok"}},
            {"type": "tool_result"}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0], ContentBlock::ToolResult("plain output".into()));
        match &blocks[1] {
            ContentBlock::ToolResult(c) => assert!(c.contains("status")),
            other => panic!("Expected ToolResult, got {:?}", other),
        }
        assert_eq!(blocks[2], ContentBlock::ToolResult(String::new()));
    }

    #[test]
    fn test_parse_image_block() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "image", "source": {"type": "base64", "data": "..."}}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0], ContentBlock::Text("[image]".to_string()));
    }

    #[test]
    fn test_parse_document_block() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "document", "source": {"type": "base64", "data": "..."}}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0], ContentBlock::Text("[document]".to_string()));
    }

    #[test]
    fn test_parse_redacted_thinking_block() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "redacted_thinking"}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0], ContentBlock::Thinking("[redacted]".to_string()));
    }

    #[test]
    fn parse_content_blocks_when_unknown_or_untyped_item_then_skipped() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "future_block", "text": "hidden"},
            {"text": "no type"},
            {"type": "text", "text": "kept"}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks, vec![ContentBlock::Text("kept".to_string())]);
    }

    #[test]
    fn test_parse_server_tool_use_block() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "server_tool_use", "name": "web_search", "id": "srvtu_123"}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            ContentBlock::ToolUse { name, input } => {
                assert_eq!(name, "web_search");
                assert_eq!(input, "");
            }
            other => panic!("Expected ToolUse, got {:?}", other),
        }
    }

    #[test]
    fn test_parse_server_tool_use_without_name() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "server_tool_use", "id": "srvtu_123"}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            ContentBlock::ToolUse { name, .. } => {
                assert_eq!(name, "unknown");
            }
            other => panic!("Expected ToolUse, got {:?}", other),
        }
    }

    #[test]
    fn test_parse_connector_text_block() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "connector_text", "text": "Connected output"}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0],
            ContentBlock::Text("Connected output".to_string())
        );
    }

    #[test]
    fn test_parse_connector_text_without_text_field() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "connector_text"}
        ]);
        let blocks = parse_content_blocks(&raw);
        assert!(blocks.is_empty());
    }

    #[test]
    fn test_parse_image_block_visible_in_text_only_mode() {
        let raw: serde_json::Value = serde_json::json!([
            {"type": "text", "text": "See this:"},
            {"type": "image", "source": {"type": "base64", "data": "..."}}
        ]);
        let blocks = parse_content_blocks(&raw);
        let text_only = SessionRecord::render_content(&blocks, &ContentMode::TextOnly);
        assert!(text_only.contains("See this:"));
        assert!(text_only.contains("[image]"));
    }

    #[test]
    fn test_render_full_server_tool_use_uses_name() {
        let blocks = vec![ContentBlock::ToolUse {
            name: "web_search".into(),
            input: String::new(),
        }];
        let result = SessionRecord::render_content(&blocks, &ContentMode::Full);
        assert_eq!(result, "web_search");
    }

    #[test]
    fn test_render_full_tool_use_with_input_uses_input() {
        let blocks = vec![ContentBlock::ToolUse {
            name: "Read".into(),
            input: r#"{"file_path":"/tmp/test.txt"}"#.into(),
        }];
        let result = SessionRecord::render_content(&blocks, &ContentMode::Full);
        assert!(result.contains("file_path"));
        assert!(!result.contains("Read"));
    }

    // --- Codex response_item parsing ---

    fn codex_record(payload: serde_json::Value) -> SessionRecord {
        let json = serde_json::json!({"type": "response_item", "payload": payload});
        SessionRecord::from_value(&json).unwrap()
    }

    fn expect_tool_use(record: SessionRecord) -> (String, String) {
        match record {
            SessionRecord::Message {
                role,
                content_blocks,
                ..
            } => {
                assert_eq!(role, MessageRole::Assistant);
                match content_blocks.as_slice() {
                    [ContentBlock::ToolUse { name, input }] => (name.clone(), input.clone()),
                    other => panic!("Expected single ToolUse, got {:?}", other),
                }
            }
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    fn expect_tool_result(record: SessionRecord) -> String {
        match record {
            SessionRecord::Message { content_blocks, .. } => match content_blocks.as_slice() {
                [ContentBlock::ToolResult(content)] => content.clone(),
                other => panic!("Expected single ToolResult, got {:?}", other),
            },
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_codex_message_user() {
        let record = codex_record(serde_json::json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "Debug the parser"}]
        }));
        match record {
            SessionRecord::Message {
                role,
                content_blocks,
                ..
            } => {
                assert_eq!(role, MessageRole::User);
                assert_eq!(
                    content_blocks,
                    vec![ContentBlock::Text("Debug the parser".into())]
                );
            }
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_codex_message_assistant() {
        let record = codex_record(serde_json::json!({
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "Found the bug"}]
        }));
        match record {
            SessionRecord::Message { role, .. } => assert_eq!(role, MessageRole::Assistant),
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_codex_message_developer_role_falls_back_to_other() {
        // Developer/system rollout entries are context metadata, not conversation rows.
        let record = codex_record(serde_json::json!({
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": "instructions"}]
        }));
        assert!(matches!(record, SessionRecord::Other { .. }));
    }

    #[test]
    fn test_codex_function_call_string_arguments() {
        let record = codex_record(serde_json::json!({
            "type": "function_call",
            "name": "shell",
            "arguments": r#"{"cmd":"ls"}"#
        }));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "shell");
        assert_eq!(input, r#"{"cmd":"ls"}"#);
    }

    #[test]
    fn test_codex_function_call_object_arguments_and_default_name() {
        let record = codex_record(serde_json::json!({
            "type": "function_call",
            "arguments": {"cmd": "ls"}
        }));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "function_call");
        assert!(input.contains("cmd"));
    }

    #[test]
    fn test_codex_local_shell_call() {
        let record = codex_record(serde_json::json!({
            "type": "local_shell_call",
            "action": {"command": ["bash", "-lc", "ls"]}
        }));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "local_shell");
        assert!(input.contains("bash"));
    }

    #[test]
    fn test_codex_custom_tool_call() {
        let record = codex_record(serde_json::json!({
            "type": "custom_tool_call",
            "name": "apply_patch",
            "input": "*** Begin Patch"
        }));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "apply_patch");
        assert_eq!(input, "*** Begin Patch");
    }

    #[test]
    fn test_codex_custom_tool_call_defaults() {
        let record = codex_record(serde_json::json!({"type": "custom_tool_call"}));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "custom_tool");
        assert_eq!(input, "");
    }

    #[test]
    fn test_codex_tool_search_call() {
        let record = codex_record(serde_json::json!({
            "type": "tool_search_call",
            "arguments": {"query": "grep"}
        }));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "tool_search");
        assert!(input.contains("grep"));
    }

    #[test]
    fn test_codex_web_search_call() {
        let record = codex_record(serde_json::json!({
            "type": "web_search_call",
            "action": {"query": "rust crap metric"}
        }));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "web_search");
        assert!(input.contains("rust crap metric"));
    }

    #[test]
    fn test_codex_image_generation_call() {
        let record = codex_record(serde_json::json!({
            "type": "image_generation_call",
            "prompt": "a cat"
        }));
        let (name, input) = expect_tool_use(record);
        assert_eq!(name, "image_generation");
        assert!(input.contains("a cat"));
    }

    #[test]
    fn test_codex_function_call_output_string() {
        let record = codex_record(serde_json::json!({
            "type": "function_call_output",
            "call_id": "call_1",
            "output": "tool output from shell"
        }));
        assert_eq!(expect_tool_result(record), "tool output from shell");
    }

    #[test]
    fn test_codex_custom_tool_call_output_blocks() {
        let record = codex_record(serde_json::json!({
            "type": "custom_tool_call_output",
            "output": [{"type": "output_text", "text": "patched"}]
        }));
        assert_eq!(expect_tool_result(record), "patched");
    }

    #[test]
    fn test_codex_function_call_output_json_value() {
        let record = codex_record(serde_json::json!({
            "type": "function_call_output",
            "output": {"exit_code": 0}
        }));
        assert!(expect_tool_result(record).contains("exit_code"));
    }

    #[test]
    fn test_codex_function_call_output_missing_output() {
        let record = codex_record(serde_json::json!({"type": "function_call_output"}));
        assert_eq!(expect_tool_result(record), "");
    }

    #[test]
    fn test_codex_tool_search_output_keeps_whole_payload() {
        let record = codex_record(serde_json::json!({
            "type": "tool_search_output",
            "results": ["found_tool"]
        }));
        assert!(expect_tool_result(record).contains("found_tool"));
    }

    #[test]
    fn test_codex_reasoning_summary_and_content() {
        let record = codex_record(serde_json::json!({
            "type": "reasoning",
            "summary": [{"type": "summary_text", "text": "thought summary"}],
            "content": [{"type": "reasoning_text", "text": "deep thought"}]
        }));
        match record {
            SessionRecord::Message { content_blocks, .. } => {
                assert_eq!(
                    content_blocks,
                    vec![
                        ContentBlock::Thinking("thought summary".into()),
                        ContentBlock::Thinking("deep thought".into()),
                    ]
                );
            }
            other => panic!("Expected Message, got {:?}", other),
        }
    }

    #[test]
    fn test_codex_reasoning_empty_falls_back_to_other() {
        let record = codex_record(serde_json::json!({"type": "reasoning", "summary": []}));
        assert!(matches!(record, SessionRecord::Other { .. }));
    }

    #[test]
    fn test_codex_response_item_without_payload_is_other() {
        let json = serde_json::json!({"type": "response_item"});
        let record = SessionRecord::from_value(&json).unwrap();
        assert!(matches!(record, SessionRecord::Other { .. }));
    }

    #[test]
    fn test_codex_unknown_payload_type_is_other() {
        let record = codex_record(serde_json::json!({"type": "ghost"}));
        assert!(matches!(record, SessionRecord::Other { .. }));
    }

    #[test]
    fn test_from_jsonl_codex_compacted() {
        let line = r#"{"type":"compacted","payload":{"message":"Earlier turns summarized"}}"#;
        let record = SessionRecord::from_jsonl(line).unwrap();
        match record {
            SessionRecord::Summary {
                text,
                is_compaction,
                ..
            } => {
                assert_eq!(text, "Earlier turns summarized");
                assert!(is_compaction);
            }
            other => panic!("Expected Summary, got {:?}", other),
        }
    }

    // --- collect_codex_reasoning_text ---

    #[test]
    fn test_collect_reasoning_text_none_and_scalar() {
        let mut out = Vec::new();
        collect_codex_reasoning_text(None, &mut out);
        assert!(out.is_empty());
        // Non-string, non-array values are ignored.
        let num = serde_json::json!(42);
        collect_codex_reasoning_text(Some(&num), &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn test_collect_reasoning_text_string() {
        let mut out = Vec::new();
        let value = serde_json::json!("direct reasoning");
        collect_codex_reasoning_text(Some(&value), &mut out);
        assert_eq!(out, vec!["direct reasoning".to_string()]);
    }

    #[test]
    fn test_collect_reasoning_text_blank_string_skipped() {
        let mut out = Vec::new();
        let value = serde_json::json!("   ");
        collect_codex_reasoning_text(Some(&value), &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn test_collect_reasoning_text_array_items() {
        let mut out = Vec::new();
        let value = serde_json::json!([
            {"type": "summary_text", "text": "first"},
            {"summary": "second"},
            {"type": "summary_text", "text": "  "},
            {"other": "ignored"}
        ]);
        collect_codex_reasoning_text(Some(&value), &mut out);
        assert_eq!(out, vec!["first".to_string(), "second".to_string()]);
    }
}
