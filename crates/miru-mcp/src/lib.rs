//! MCP server library.

pub mod local_bridge;
pub mod remote_bridge;
pub mod parent_check;
pub mod protocol;
pub mod rate_limit;
pub mod replay;
pub mod server;
pub mod tools;

use anyhow::Result;
use protocol::{
    errors, InitializeResult, JsonRpcRequest, JsonRpcResponse, ServerCapabilities, ServerInfo,
    ToolCallParams, ToolListResult, ToolsCapability, PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use server::McpServer;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{debug, error, info, warn};

/// Maximum accepted length of one stdio input line, in bytes.
///
/// The largest legitimate payload is `clipboard_write`'s `text` field
/// (JSON schema `maxLength` 1048576 = 1 MiB). 8 MiB leaves ample room for
/// JSON escaping plus the request envelope, while still bounding the memory
/// a peer can make us allocate for a single newline-free write.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Outcome of [`read_line_capped`].
enum LineRead {
    /// A full line (terminating `\n` included when present).
    Line(Vec<u8>),
    /// The line exceeded `MAX_LINE_BYTES`; it was consumed up to and
    /// including its terminating newline so the stream stays in sync.
    /// `bytes` is the total line length including the newline.
    TooLong { bytes: usize },
    /// Clean end of stream (no bytes pending).
    Eof,
}

/// Read one `\n`-terminated line from `reader` without unbounded buffering.
///
/// Uses `fill_buf`/`consume` so at most `MAX_LINE_BYTES` are retained. A
/// line longer than the cap is drained to its newline and reported as
/// `LineRead::TooLong`, letting the caller reject just that line and
/// resynchronize on the next one.
async fn read_line_capped<R>(reader: &mut R) -> std::io::Result<LineRead>
where
    R: AsyncBufRead + Unpin,
{
    let mut buf: Vec<u8> = Vec::new();
    // Total line bytes seen once we are over the cap (draining phase).
    let mut oversized: Option<usize> = None;
    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            return Ok(match oversized {
                Some(n) => LineRead::TooLong { bytes: n },
                None if buf.is_empty() => LineRead::Eof,
                None => LineRead::Line(buf),
            });
        }
        let (take, hit_newline) = match avail.iter().position(|&b| b == b'\n') {
            Some(p) => (p + 1, true),
            None => (avail.len(), false),
        };
        if let Some(n) = oversized.as_mut() {
            *n += take;
        } else if buf.len() + take > MAX_LINE_BYTES {
            oversized = Some(buf.len() + take);
            buf.clear();
        } else {
            buf.extend_from_slice(&avail[..take]);
        }
        reader.consume(take);
        if hit_newline {
            return Ok(match oversized {
                Some(n) => LineRead::TooLong { bytes: n },
                None => LineRead::Line(buf),
            });
        }
    }
}

/// Run the MCP server over stdio (one JSON message per line).
pub async fn run_stdio(server: Arc<McpServer>) -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin);

    info!("MCP server ready (stdio transport)");

    loop {
        let line = match read_line_capped(&mut reader).await {
            Ok(LineRead::Eof) => break,
            Ok(LineRead::TooLong { bytes }) => {
                warn!(
                    "MCP: rejecting oversized input line ({} bytes > {} byte cap)",
                    bytes, MAX_LINE_BYTES
                );
                JsonRpcResponse::err(
                    Value::Null,
                    errors::PARSE_ERROR,
                    format!("input line exceeds {MAX_LINE_BYTES} byte limit"),
                )
            }
            Ok(LineRead::Line(bytes)) => {
                // Match BufRead::lines(): strip the terminator (and a
                // preceding CR), and treat invalid UTF-8 as end of input.
                let mut bytes = bytes;
                if bytes.last() == Some(&b'\n') {
                    bytes.pop();
                    if bytes.last() == Some(&b'\r') {
                        bytes.pop();
                    }
                }
                let line = match String::from_utf8(bytes) {
                    Ok(l) => l,
                    Err(e) => {
                        error!("input line is not valid UTF-8: {e}");
                        break;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<JsonRpcRequest>(&line) {
                    Ok(req) => match handle_request(&server, req).await {
                        Some(resp) => resp,
                        None => continue,
                    },
                    Err(e) => {
                        error!("parse error: {} ({} byte line)", e, line.len());
                        JsonRpcResponse::err(
                            Value::Null,
                            errors::PARSE_ERROR,
                            format!("parse error: {e}"),
                        )
                    }
                }
            }
            Err(e) => {
                error!("stdin read error: {e}");
                break;
            }
        };

        let line = serde_json::to_string(&line)?;
        stdout.write_all(line.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }

    info!("MCP server: stdin closed, exiting");
    Ok(())
}

async fn handle_request(server: &Arc<McpServer>, req: JsonRpcRequest) -> Option<JsonRpcResponse> {
    let id = req.id.clone().unwrap_or(Value::Null);
    let is_notification = req.id.is_none();

    debug!("MCP <- {}", req.method);

    let result: anyhow::Result<Value> = match req.method.as_str() {
        "initialize" => serde_json::to_value(InitializeResult {
            protocol_version: PROTOCOL_VERSION,
            capabilities: ServerCapabilities {
                tools: ToolsCapability {
                    list_changed: false,
                },
            },
            server_info: ServerInfo {
                name: "miru-mcp",
                version: env!("CARGO_PKG_VERSION"),
            },
        })
        .map_err(anyhow::Error::from),

        "initialized" | "notifications/initialized" => {
            // Notification — no response
            return None;
        }

        "tools/list" => serde_json::to_value(ToolListResult {
            tools: tools::definitions(),
        })
        .map_err(anyhow::Error::from),

        "tools/call" => {
            let params: ToolCallParams = match req.params {
                Some(p) => match serde_json::from_value(p) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some(JsonRpcResponse::err(
                            id,
                            errors::INVALID_PARAMS,
                            format!("bad params: {e}"),
                        ));
                    }
                },
                None => {
                    return Some(JsonRpcResponse::err(
                        id,
                        errors::INVALID_PARAMS,
                        "missing params",
                    ))
                }
            };
            let result = server.handle_tool_call(params).await;
            serde_json::to_value(result).map_err(anyhow::Error::from)
        }

        "ping" => Ok(json!({})),

        _ => {
            warn!("unknown MCP method: {}", req.method);
            return Some(JsonRpcResponse::err(
                id,
                errors::METHOD_NOT_FOUND,
                format!("method not found: {}", req.method),
            ));
        }
    };

    if is_notification {
        return None;
    }

    Some(match result {
        Ok(r) => JsonRpcResponse::ok(id, r),
        Err(e) => JsonRpcResponse::err(id, errors::INTERNAL_ERROR, e.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drain `data` through `read_line_capped` until EOF.
    async fn drain(data: &[u8]) -> Vec<LineRead> {
        let mut reader = BufReader::new(data);
        let mut out = Vec::new();
        loop {
            match read_line_capped(&mut reader).await.unwrap() {
                LineRead::Eof => break,
                r => out.push(r),
            }
        }
        out
    }

    fn line_bytes(r: &LineRead) -> &[u8] {
        match r {
            LineRead::Line(b) => b,
            _ => panic!("expected LineRead::Line"),
        }
    }

    #[tokio::test]
    async fn lines_within_cap_are_read() {
        let reads = drain(b"hello\nworld\r\nlast-no-newline").await;
        assert_eq!(reads.len(), 3);
        assert_eq!(line_bytes(&reads[0]), b"hello\n");
        assert_eq!(line_bytes(&reads[1]), b"world\r\n");
        assert_eq!(line_bytes(&reads[2]), b"last-no-newline");
    }

    #[tokio::test]
    async fn oversized_line_is_drained_and_stream_resyncs() {
        let mut data = vec![b'x'; MAX_LINE_BYTES + 10];
        data.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\"}\n");
        let reads = drain(&data).await;
        assert_eq!(reads.len(), 2);
        match &reads[0] {
            LineRead::TooLong { bytes } => assert_eq!(*bytes, MAX_LINE_BYTES + 11),
            _ => panic!("expected LineRead::TooLong"),
        }
        assert_eq!(line_bytes(&reads[1]), b"{\"jsonrpc\":\"2.0\"}\n");
    }

    #[tokio::test]
    async fn oversized_line_at_eof_still_reports_too_long() {
        let data = vec![b'x'; MAX_LINE_BYTES + 1];
        let reads = drain(&data).await;
        assert_eq!(reads.len(), 1);
        match &reads[0] {
            LineRead::TooLong { bytes } => assert_eq!(*bytes, MAX_LINE_BYTES + 1),
            _ => panic!("expected LineRead::TooLong"),
        }
    }

    #[tokio::test]
    async fn line_exactly_at_cap_is_accepted() {
        let mut data = vec![b'y'; MAX_LINE_BYTES - 1];
        data.push(b'\n');
        let reads = drain(&data).await;
        assert_eq!(reads.len(), 1);
        assert_eq!(line_bytes(&reads[0]).len(), MAX_LINE_BYTES);
    }

    #[tokio::test]
    async fn empty_input_is_eof() {
        let reads = drain(b"").await;
        assert!(reads.is_empty());
    }
}
