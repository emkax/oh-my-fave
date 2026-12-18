//! `read`: file contents with line numbers, paging and image support.

use std::io::Read;

use serde_json::{Value, json};

use super::{
    MAX_LINE_CHARS, MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES, Progress, Tool, ToolContext, ToolKind,
    ToolOutput, arg_u64, clip_line, require_str,
};
use crate::abort::AbortSignal;
use crate::provider::BoxFuture;
use crate::types::Content;

pub struct ReadTool;

const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

fn image_mime(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

impl Tool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }

    fn description(&self) -> String {
        "Read a file. Text is returned with line numbers (`N\\tline`); use offset (1-based line) and limit to page through large \
         files. Up to 2000 lines or 50 KB are returned per call. PNG, JPEG, GIF and WebP images are returned as images. Read a \
         file before editing it."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path, relative to the working directory or absolute"},
                "offset": {"type": "integer", "description": "1-based line to start from", "minimum": 1},
                "limit": {"type": "integer", "description": "Maximum number of lines", "minimum": 1}
            },
            "required": ["path"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        let path = args["path"].as_str().unwrap_or("?");
        match (arg_u64(args, "offset"), arg_u64(args, "limit")) {
            (Some(o), Some(l)) => format!("{path}:{o}-{}", o + l.saturating_sub(1)),
            (Some(o), None) => format!("{path}:{o}-"),
            _ => path.to_string(),
        }
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let raw = match require_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolOutput::error(e),
            };
            let path = ctx.resolve(raw);
            let shown = ctx.display(&path);
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return ToolOutput::error(format!("File not found: {shown}"));
                }
                Err(e) => return ToolOutput::error(format!("Cannot read {shown}: {e}")),
            };
            if meta.is_dir() {
                return ToolOutput::error(format!("{shown} is a directory. Use ls to list it."));
            }
            if let Some(mime) = image_mime(raw) {
                if meta.len() > MAX_IMAGE_BYTES {
                    return ToolOutput::error(format!(
                        "Image {shown} is {} bytes; the limit is 5 MB.",
                        meta.len()
                    ));
                }
                return match std::fs::read(&path) {
                    Ok(bytes) => {
                        use base64::Engine;
                        ctx.mark_read(&path, &meta);
                        ToolOutput {
                            content: vec![
                                Content::text(format!(
                                    "Image {shown} ({} bytes, {mime})",
                                    bytes.len()
                                )),
                                Content::Image {
                                    data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                                    mime_type: mime.into(),
                                },
                            ],
                            is_error: false,
                            details: Some(
                                json!({"path": shown, "image": true, "bytes": bytes.len()}),
                            ),
                        }
                    }
                    Err(e) => ToolOutput::error(format!("Cannot read {shown}: {e}")),
                };
            }
            let mut file = match std::fs::File::open(&path) {
                Ok(f) => f,
                Err(e) => return ToolOutput::error(format!("Cannot read {shown}: {e}")),
            };
            let mut head = vec![0u8; 8192];
            let n = file.read(&mut head).unwrap_or(0);
            if head[..n].contains(&0) {
                return ToolOutput::error(format!(
                    "{shown} looks like a binary file ({} bytes); not shown.",
                    meta.len()
                ));
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => return ToolOutput::error(format!("Cannot read {shown}: {e}")),
            };
            ctx.mark_read(&path, &meta);
            let text = String::from_utf8_lossy(&bytes);
            if text.is_empty() {
                return ToolOutput::text(format!("{shown} is empty."))
                    .with_details(json!({"path": shown, "lines": 0}));
            }
            let lines: Vec<&str> = text.split_terminator('\n').collect();
            let total = lines.len();
            let offset = arg_u64(&args, "offset").unwrap_or(1).max(1) as usize;
            if offset > total {
                return ToolOutput::error(format!(
                    "offset {offset} is past the end of {shown} ({total} lines)"
                ));
            }
            let limit = arg_u64(&args, "limit")
                .map_or(MAX_OUTPUT_LINES, |l| (l as usize).max(1))
                .min(MAX_OUTPUT_LINES);
            let mut out = String::new();
            let mut last = offset - 1;
            let mut byte_cut = false;
            for (i, line) in lines.iter().enumerate().skip(offset - 1).take(limit) {
                let entry = format!(
                    "{}\t{}\n",
                    i + 1,
                    clip_line(line.trim_end_matches('\r'), MAX_LINE_CHARS)
                );
                if out.len() + entry.len() > MAX_OUTPUT_BYTES {
                    byte_cut = true;
                    break;
                }
                out.push_str(&entry);
                last = i + 1;
            }
            if last < total {
                let why = if byte_cut {
                    "50 KB limit"
                } else {
                    "line limit"
                };
                out.push_str(&format!("\n[Showing lines {offset}-{last} of {total} ({why}). Use offset={} to continue.]", last + 1));
            }
            ToolOutput::text(ctx.redactor.redact(&out))
                .with_details(json!({"path": shown, "from": offset, "to": last, "lines": total}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn reads_with_line_numbers_paging_and_errors() {
        let ws = TempWs::new("read");
        let body: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        ws.write("src/a.txt", &body);
        ws.write("bin.dat", "ab\0cd");
        ws.write("empty.txt", "");
        let ctx = ws.ctx();
        let out = run(
            &ReadTool,
            json!({"path": "src/a.txt", "offset": 5, "limit": 3}),
            &ctx,
        )
        .await;
        assert!(!out.is_error);
        assert_eq!(
            out.text_content().lines().take(3).collect::<Vec<_>>(),
            ["5\tline 5", "6\tline 6", "7\tline 7"]
        );
        assert!(out.text_content().contains("Use offset=8 to continue"));
        assert!(ctx.last_read(&ws.root.join("src/a.txt")).is_some());
        assert!(
            run(&ReadTool, json!({"path": "nope.txt"}), &ctx)
                .await
                .text_content()
                .contains("File not found")
        );
        assert!(
            run(&ReadTool, json!({"path": "bin.dat"}), &ctx)
                .await
                .text_content()
                .contains("binary")
        );
        assert!(run(&ReadTool, json!({"path": "src"}), &ctx).await.is_error);
        assert!(
            run(&ReadTool, json!({"path": "empty.txt"}), &ctx)
                .await
                .text_content()
                .contains("empty")
        );
        assert!(
            run(&ReadTool, json!({"path": "src/a.txt", "offset": 99}), &ctx)
                .await
                .is_error
        );
        assert!(run(&ReadTool, json!({}), &ctx).await.is_error);
    }

    #[tokio::test]
    async fn returns_images_as_image_content() {
        let ws = TempWs::new("read-img");
        std::fs::write(ws.root.join("p.png"), [0x89, b'P', b'N', b'G', 0, 1, 2]).unwrap();
        let out = run(&ReadTool, json!({"path": "p.png"}), &ws.ctx()).await;
        assert!(
            matches!(&out.content[1], Content::Image { mime_type, .. } if mime_type == "image/png")
        );
    }

    #[test]
    fn summary_shows_range() {
        assert_eq!(
            ReadTool.summary(&json!({"path": "a.rs", "offset": 10, "limit": 5})),
            "a.rs:10-14"
        );
    }
}
