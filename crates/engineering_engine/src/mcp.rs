use anyhow::{Result, anyhow, ensure};
use futures::{FutureExt as _, future::BoxFuture};
use gpui::SharedString;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use crate::{CommandDefinition, Connection, Picture, connection::Requests};

/// What an engine with an MCP interface answers to a tool call.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolReply {
    #[serde(default)]
    content: Vec<ToolContent>,
    structured_content: Option<StructuredContent>,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolContent {
    #[serde(default)]
    text: String,
    data: Option<String>,
    mime_type: Option<String>,
}

#[derive(Deserialize)]
struct StructuredContent {
    result: Option<Box<RawValue>>,
}

#[derive(Deserialize)]
struct ToolPage {
    tools: Vec<Tool>,
    #[serde(rename = "nextCursor")]
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tool {
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    input_schema: Value,
    #[serde(default)]
    annotations: ToolAnnotations,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ToolAnnotations {
    read_only_hint: bool,
}

impl ToolReply {
    pub fn into_text(self) -> Result<String> {
        let text = self
            .content
            .into_iter()
            .next()
            .map(|content| content.text)
            .unwrap_or_default();
        if self.is_error {
            return Err(anyhow!(text));
        }
        Ok(text)
    }

    /// The pictures, each with the text that comes before it.
    pub fn into_pictures(self) -> Result<Vec<Picture>> {
        if self.is_error {
            return Err(anyhow!(self.into_text()?));
        }
        let mut pictures = Vec::new();
        let mut label = String::new();
        for content in self.content {
            match (content.data, content.mime_type) {
                (Some(data), Some(mime_type)) => pictures.push(Picture {
                    label: std::mem::take(&mut label),
                    mime_type,
                    data,
                }),
                _ => label = content.text,
            }
        }
        Ok(pictures)
    }

    /// The reply as data, without the notes that the text has for an agent.
    pub fn into_result(self) -> Result<String> {
        let result = self
            .structured_content
            .as_ref()
            .filter(|_| !self.is_error)
            .and_then(|content| content.result.as_deref())
            .map(|result| result.get().to_owned());
        match result {
            Some(result) => Ok(result),
            None => self.into_text(),
        }
    }
}

pub async fn handshake(connection: &Connection) -> Result<()> {
    connection
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "zee", "version": env!("CARGO_PKG_VERSION") },
            }),
        )
        .await?;
    connection.notify("notifications/initialized", json!({}))
}

/// All tools of an engine, as its commands. Some engines take limits in `meta`.
pub async fn commands(connection: &Connection, meta: Value) -> Result<Vec<CommandDefinition>> {
    let mut commands = Vec::new();
    let mut cursor = None;
    loop {
        let mut params = json!({ "_meta": meta });
        if let Some(cursor) = &cursor {
            params["cursor"] = json!(cursor);
        }
        let reply = connection.request("tools/list", params).await?;
        let page: ToolPage = serde_json::from_str(reply.get())?;
        commands.extend(page.tools.into_iter().map(|tool| CommandDefinition {
            name: tool.name.into(),
            title: tool.title.into(),
            description: tool.description.into(),
            group: SharedString::default(),
            arguments: tool.input_schema,
            read_only: tool.annotations.read_only_hint,
        }));
        ensure!(
            page.next_cursor.is_none() || page.next_cursor != cursor,
            "the engine repeated a page of its commands"
        );
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(commands);
        }
    }
}

pub fn call(
    requests: &Requests,
    tool: &str,
    arguments: Value,
) -> BoxFuture<'static, Result<ToolReply>> {
    let reply = requests.request(
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    );
    async move { Ok(serde_json::from_str(reply.await?.get())?) }.boxed()
}
