use crate::config::{ID, Model, Result};
use serde_json::Value;

fn blocks(value: &Value, system: bool) -> Result<()> {
    if value.is_string() {
        return Ok(());
    }
    let items = value.as_array().ok_or("expected text or content blocks")?;
    for block in items {
        match block["type"].as_str() {
            Some("text") if block["text"].is_string() => (),
            Some("thinking") if !system && block["thinking"].is_string() => (),
            Some("tool_use")
                if !system
                    && block["name"].is_string()
                    && block["input"].is_object()
                    && block["id"].is_string() => {}
            Some("tool_result") if !system && block["tool_use_id"].is_string() => {
                if let Some(content) = block.get("content") {
                    blocks(content, true)?;
                }
            }
            _ => {
                return Err(
                    "only text, thinking and local tool blocks are supported; images and documents are disabled",
                );
            }
        }
    }
    Ok(())
}
pub fn validate(body: &mut Value, model: &Model, count: bool) -> Result<(u64, bool)> {
    if body["model"] != ID {
        return Err("unknown model; use swift-qwen4-35b-a3b");
    }
    let fields = body.as_object_mut().ok_or("expected JSON object")?;
    for key in fields.keys() {
        if !matches!(
            key.as_str(),
            "model"
                | "messages"
                | "system"
                | "tools"
                | "tool_choice"
                | "thinking"
                | "max_tokens"
                | "stream"
                | "temperature"
                | "top_k"
                | "top_p"
                | "stop_sequences"
                | "metadata"
                | "reasoning_budget_tokens"
                | "cache_control"
                | "output_config"
        ) {
            return Err("unsupported Messages option; use native text and local tools");
        }
    }
    // The gateway accepts adaptive thinking. On Swift Qwen4 its default is high.
    // Preserve explicit thinking instructions and reject unsupported output formats.
    if let Some(config) = fields.remove("output_config") {
        if config != serde_json::json!({"effort":"high"}) {
            return Err("unsupported output_config; only default high effort is available");
        }
        fields
            .entry("thinking")
            .or_insert_with(|| serde_json::json!({"type":"adaptive"}));
    }
    fields.remove("metadata");
    if let Some(system) = body.get("system") {
        blocks(system, true)?;
    }
    let messages = body["messages"]
        .as_array_mut()
        .filter(|m| !m.is_empty())
        .ok_or("messages must be a nonempty array")?;
    for (index, message) in messages.iter_mut().enumerate() {
        // Match Strata's late system handling for Claude Code hook context.
        if index > 0
            && message["role"] == "system"
            && message["content"].is_string()
            && message.as_object().is_some_and(|m| m.len() == 2)
        {
            message["role"] = Value::from("user");
        }
        if !matches!(message["role"].as_str(), Some("user" | "assistant")) {
            return Err("invalid message role");
        }
        blocks(&message["content"], false)?;
    }
    if let Some(tools) = body.get("tools") {
        for tool in tools.as_array().ok_or("expected tools array")? {
            if !tool["name"].is_string()
                || !tool["input_schema"].is_object()
                || tool.get("type").is_some_and(|t| t != "custom")
                || tool.get("defer_loading").is_some()
            {
                return Err("only local custom tools are supported");
            }
        }
    }
    if let Some(t) = body.get("thinking")
        && !matches!(
            t["type"].as_str(),
            Some("enabled" | "disabled" | "adaptive")
        )
    {
        return Err("unsupported thinking mode");
    }
    if let Some(choice) = body.get("tool_choice")
        && !matches!(
            choice["type"].as_str(),
            Some("auto" | "any" | "tool" | "none")
        )
    {
        return Err("unsupported tool_choice");
    }
    if count {
        return Ok((0, false));
    }
    let max = body["max_tokens"]
        .as_u64()
        .filter(|v| (1..=model.max_output_tokens).contains(v))
        .ok_or("max_tokens must be an integer from 1 through 49152")?;
    let stream = body
        .get("stream")
        .map_or(Some(false), Value::as_bool)
        .ok_or("stream must be boolean")?;
    Ok((max, stream))
}

// Inspect only complete SSE data lines. Forward the original bytes, including partial UTF-8.
#[derive(Default)]
pub struct Events {
    line: Vec<u8>,
    pub stopped: bool,
    pub failed: bool,
    pub first: bool,
    pub output: Option<u64>,
}
impl Events {
    pub fn accept(&mut self, bytes: &[u8], max: usize) -> Result<()> {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if part.len() > max - self.line.len() {
                return Err("SSE line too large");
            }
            self.line.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let line = self.line.trim_ascii_end();
            if line.is_empty() {
                self.first = true;
            }
            if let Some(data) = line.strip_prefix(b"data:") {
                let event: Value = serde_json::from_slice(data).map_err(|_| "invalid SSE data")?;
                match event["type"].as_str() {
                    Some("message_stop") => self.stopped = true,
                    Some("error") => self.failed = true,
                    Some("message_delta") => self.output = event["usage"]["output_tokens"].as_u64(),
                    _ => (),
                }
            }
            self.line.clear();
        }
        Ok(())
    }
}
