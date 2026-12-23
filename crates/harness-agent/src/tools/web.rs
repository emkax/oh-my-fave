//! `web_fetch`: GET a public http(s) URL and return its content as text
//! (HTML converted to Markdown-like text) or as an image.
//!
//! Guard against server-side request forgery:
//! - only `http` and `https`; URLs with user info are refused;
//! - every address the host resolves to must be public (no loopback,
//!   private, link-local, CGNAT, documentation, multicast or reserved
//!   ranges, including IPv4-mapped and NAT64 forms of them), otherwise the
//!   request is refused;
//! - the connection is pinned to the addresses that were checked, so DNS
//!   rebinding between the check and the connect cannot redirect it, and
//!   the peer address is checked again after connecting;
//! - proxies from the environment are not used (they would resolve the
//!   host themselves);
//! - redirects are followed by hand, at most 5, and only within the same
//!   host. A redirect to another host is returned to the model, so the new
//!   host goes through the permission gate as a new call.
//!
//! The gate asks before every call except in yolo mode (or with a host
//! rule such as `web_fetch(docs.rs)`) and refuses URLs that contain a known
//! secret. No cookies, credentials or custom headers are sent.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use serde_json::{Value, json};

use super::{
    MAX_LINE_CHARS, MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES, Progress, Tool, ToolContext, ToolKind,
    ToolOutput, arg_str, arg_u64, clip_line,
};
use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;
use crate::types::Content;

const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_TIMEOUT_SECS: u64 = 120;

#[derive(Default)]
pub struct WebFetchTool {
    /// Tests only: allow loopback and private addresses.
    allow_private: bool,
}

/// Whether `ip` is a publicly routable unicast address.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => is_public_v4(a),
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            let s = a.segments();
            let embedded = |hi: u16, lo: u16| {
                Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
            };
            // NAT64 (64:ff9b::/96) and 6to4 (2002::/16) carry an IPv4 address.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                return is_public_v4(embedded(s[6], s[7]));
            }
            if s[0] == 0x2002 {
                return is_public_v4(embedded(s[1], s[2]));
            }
            !(a.is_unspecified()
                || a.is_loopback()
                || a.is_multicast()
                || s[0..6] == [0, 0, 0, 0, 0, 0] // IPv4-compatible (deprecated)
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link local
                || (s[0] & 0xffc0) == 0xfec0 // site local
                || (s[0] == 0x2001 && s[1] == 0x0db8)) // documentation
        }
    }
}

fn is_public_v4(a: Ipv4Addr) -> bool {
    let o = a.octets();
    !(a.is_unspecified()
        || a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_broadcast()
        || a.is_documentation()
        || a.is_multicast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // CGNAT 100.64/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking 198.18/15
        || o[0] >= 240) // reserved
}

/// Checks scheme, user info and host. Returns the parsed URL.
pub fn validate_url(raw: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "only http and https URLs can be fetched (got {}:)",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with a user name or password are not allowed".into());
    }
    if url.host().is_none() {
        return Err("the URL has no host".into());
    }
    Ok(url)
}

/// The URL's host as an IP address when it is an IP literal. The URL parser
/// already normalizes decimal, hex and short IPv4 forms (`2130706433`,
/// `0x7f.1`) to dotted quads for http(s).
fn host_ip(url: &reqwest::Url) -> Option<IpAddr> {
    url.host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

impl WebFetchTool {
    /// Addresses to connect to, after checking that all of them are public.
    async fn resolve(&self, url: &reqwest::Url) -> Result<Vec<SocketAddr>, String> {
        let port = url.port_or_known_default().unwrap_or(443);
        let host = url.host_str().ok_or("the URL has no host")?;
        let addrs: Vec<SocketAddr> = match host_ip(url) {
            Some(ip) => vec![SocketAddr::new(ip, port)],
            None => tokio::net::lookup_host((host, port))
                .await
                .map_err(|e| format!("cannot resolve {host}: {e}"))?
                .collect(),
        };
        if addrs.is_empty() {
            return Err(format!(
                "{} did not resolve to any address",
                url.host_str().unwrap_or("")
            ));
        }
        if !self.allow_private
            && let Some(bad) = addrs.iter().find(|a| !is_public_ip(a.ip()))
        {
            return Err(format!(
                "{} resolves to {}, which is not a public address. web_fetch only contacts public hosts; use bash for local servers",
                url.host_str().unwrap_or(""),
                bad.ip()
            ));
        }
        Ok(addrs)
    }

    async fn fetch(&self, start: reqwest::Url, timeout: Duration) -> Result<Fetched, String> {
        let mut url = start;
        for hop in 0..=MAX_REDIRECTS {
            let addrs = self.resolve(&url).await?;
            let mut builder = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(10))
                .timeout(timeout)
                .user_agent(format!("ohmyfave-agent/{} (web_fetch)", crate::VERSION));
            if host_ip(&url).is_none()
                && let Some(d) = url.host_str()
            {
                builder = builder.resolve_to_addrs(d, &addrs);
            }
            let client = builder.build().map_err(|e| format!("http client: {e}"))?;
            let mut resp = client
                .get(url.clone())
                .header(
                    reqwest::header::ACCEPT,
                    "text/html, text/markdown, text/plain;q=0.9, application/json;q=0.9, */*;q=0.5",
                )
                .send()
                .await
                .map_err(|e| describe(&e))?;
            if let Some(peer) = resp.remote_addr()
                && !self.allow_private
                && !is_public_ip(peer.ip())
            {
                return Err(format!(
                    "connected to {}, which is not a public address",
                    peer.ip()
                ));
            }
            let status = resp.status();
            if status.is_redirection()
                && let Some(loc) = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
            {
                let next = url
                    .join(loc)
                    .map_err(|e| format!("bad redirect location {loc:?}: {e}"))
                    .and_then(|u| validate_url(u.as_str()))?;
                if next.host_str() != url.host_str() {
                    return Ok(Fetched::OtherHost {
                        from: url.to_string(),
                        to: next.to_string(),
                        status: status.as_u16(),
                    });
                }
                if hop == MAX_REDIRECTS {
                    return Err(format!("more than {MAX_REDIRECTS} redirects"));
                }
                url = next;
                continue;
            }
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            let mut body = Vec::new();
            let mut truncated = false;
            while let Some(chunk) = resp.chunk().await.map_err(|e| describe(&e))? {
                let room = MAX_BODY_BYTES - body.len();
                if chunk.len() > room {
                    body.extend_from_slice(&chunk[..room]);
                    truncated = true;
                    break;
                }
                body.extend_from_slice(&chunk);
            }
            return Ok(Fetched::Page {
                url: url.to_string(),
                status: status.as_u16(),
                reason: status.canonical_reason().unwrap_or("").to_string(),
                content_type,
                body,
                truncated,
                redirects: hop,
            });
        }
        Err(format!("more than {MAX_REDIRECTS} redirects"))
    }
}

fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".into()
    } else if e.is_connect() {
        format!("cannot connect: {e}")
    } else {
        format!("request failed: {e}")
    }
}

enum Fetched {
    Page {
        url: String,
        status: u16,
        reason: String,
        content_type: String,
        body: Vec<u8>,
        truncated: bool,
        redirects: usize,
    },
    OtherHost {
        from: String,
        to: String,
        status: u16,
    },
}

impl Tool for WebFetchTool {
    fn name(&self) -> &'static str {
        "web_fetch"
    }

    fn description(&self) -> String {
        "Fetch a public web page or file over http(s) with GET and return it as text. HTML is converted to Markdown-like text; \
         JSON, plain text and other text types are returned as they are; PNG, JPEG, GIF and WebP are returned as images. Use it \
         for documentation, API references, issues and release notes. Up to 2000 lines or 50 KB per call: use offset (1-based \
         line) to read further. Only public hosts can be reached (no localhost or private networks), redirects to another host \
         are reported instead of followed, and nothing is sent besides the URL. The user is usually asked to approve each host."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Full http:// or https:// URL"},
                "format": {"type": "string", "enum": ["text", "raw"], "description": "text (default): convert HTML to text; raw: return the response body unchanged"},
                "offset": {"type": "integer", "minimum": 1, "description": "1-based line of the converted text to start from"},
                "timeout": {"type": "integer", "minimum": 1, "description": "Seconds (default 30, max 120)"}
            },
            "required": ["url"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Network
    }

    fn summary(&self, args: &Value) -> String {
        let url = arg_str(args, "url").unwrap_or("?");
        match arg_u64(args, "offset") {
            Some(o) if o > 1 => format!("{} (from line {o})", clip_line(url, 120)),
            _ => clip_line(url, 120),
        }
    }

    fn target_url(&self, args: &Value) -> Option<String> {
        arg_str(args, "url").map(|u| u.trim().to_string())
    }

    fn parallel_safe(&self, _args: &Value, _mode: Mode) -> bool {
        // Changes nothing locally; approvals queue up in the UI.
        true
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(raw) = arg_str(&args, "url") else {
                return ToolOutput::error("missing required string argument 'url'");
            };
            let url = match validate_url(raw) {
                Ok(u) => u,
                Err(e) => return ToolOutput::error(format!("Cannot fetch: {e}.")),
            };
            let raw_format = matches!(arg_str(&args, "format"), Some("raw"));
            let offset = arg_u64(&args, "offset").unwrap_or(1).max(1) as usize;
            let timeout = Duration::from_secs(
                arg_u64(&args, "timeout")
                    .unwrap_or(DEFAULT_TIMEOUT_SECS)
                    .clamp(1, MAX_TIMEOUT_SECS),
            );
            let fetched = tokio::select! {
                r = self.fetch(url, timeout) => r,
                () = abort.cancelled() => return ToolOutput::error("Fetch aborted by the user."),
            };
            match fetched {
                Err(e) => ToolOutput::error(format!("Cannot fetch {raw}: {e}.")),
                Ok(Fetched::OtherHost { from, to, status }) => ToolOutput::text(format!(
                    "{from} redirects (HTTP {status}) to another host: {to}\nThe redirect was not followed. Call web_fetch with that URL if you still want it."
                ))
                .with_details(json!({"url": from, "redirectTo": to, "status": status})),
                Ok(Fetched::Page {
                    url,
                    status,
                    reason,
                    content_type,
                    body,
                    truncated,
                    redirects,
                }) => render(
                    ctx,
                    Page {
                        url,
                        status,
                        reason,
                        content_type,
                        body,
                        truncated,
                        redirects,
                    },
                    raw_format,
                    offset,
                ),
            }
        })
    }
}

struct Page {
    url: String,
    status: u16,
    reason: String,
    content_type: String,
    body: Vec<u8>,
    truncated: bool,
    redirects: usize,
}

fn render(ctx: &ToolContext, p: Page, raw_format: bool, offset: usize) -> ToolOutput {
    let mime = p
        .content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let failed = !(200..300).contains(&p.status);
    let details = json!({
        "url": p.url, "status": p.status, "contentType": mime, "bytes": p.body.len(),
        "truncated": p.truncated, "redirects": p.redirects,
    });
    if matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) {
        if p.truncated {
            return ToolOutput::error(format!("The image at {} is larger than 5 MB.", p.url))
                .with_details(details);
        }
        use base64::Engine;
        return ToolOutput {
            content: vec![
                Content::text(format!("Image {} ({} bytes, {mime})", p.url, p.body.len())),
                Content::Image {
                    data: base64::engine::general_purpose::STANDARD.encode(&p.body),
                    mime_type: mime,
                },
            ],
            is_error: failed,
            details: Some(details),
        };
    }
    let textual = mime.is_empty()
        || mime.starts_with("text/")
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || matches!(
            mime.as_str(),
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-javascript"
                | "application/ecmascript"
                | "application/x-yaml"
                | "application/yaml"
                | "application/toml"
                | "application/x-sh"
        );
    if !textual || (mime.is_empty() && std::str::from_utf8(&p.body).is_err() && !p.truncated) {
        return ToolOutput::error(format!(
            "{} returned {} ({} bytes). web_fetch returns text and PNG/JPEG/GIF/WebP images only.",
            p.url,
            if mime.is_empty() {
                "binary data"
            } else {
                &mime
            },
            p.body.len()
        ))
        .with_details(details);
    }
    let body = String::from_utf8_lossy(&p.body);
    let html = matches!(mime.as_str(), "text/html" | "application/xhtml+xml")
        || (mime.is_empty()
            && body
                .trim_start()
                .get(..15)
                .is_some_and(|h| h.eq_ignore_ascii_case("<!doctype html")));
    let (title, text) = if html && !raw_format {
        html_to_text(&body)
    } else {
        (None, body.into_owned())
    };
    let text = ctx.redactor.redact(&text);
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let start = offset.min(total.max(1));
    let mut out = String::new();
    let mut shown_to = start.saturating_sub(1);
    for line in lines.iter().skip(start - 1) {
        let l = clip_line(line, MAX_LINE_CHARS);
        if shown_to - (start - 1) >= MAX_OUTPUT_LINES || out.len() + l.len() + 1 > MAX_OUTPUT_BYTES
        {
            break;
        }
        out.push_str(&l);
        out.push('\n');
        shown_to += 1;
    }
    let mut head = format!("URL: {}\nHTTP {} {}", p.url, p.status, p.reason);
    if !mime.is_empty() {
        head.push_str(&format!(" · {mime}"));
    }
    head.push_str(&format!(" · {} bytes", p.body.len()));
    if let Some(t) = title {
        head.push_str(&format!("\nTitle: {}", ctx.redactor.redact(&t)));
    }
    let mut msg = format!("{head}\n\n{}", out.trim_end());
    if total == 0 {
        msg.push_str("(empty response)");
    }
    if shown_to < total {
        msg.push_str(&format!(
            "\n\n[Showing lines {start}–{shown_to} of {total}. Call web_fetch again with offset={} for more.]",
            shown_to + 1
        ));
    }
    if p.truncated {
        msg.push_str("\n[The response was larger than 5 MB; only the first 5 MB were read.]");
    }
    let mut details = details;
    details["lines"] = json!(total);
    details["from"] = json!(start);
    details["to"] = json!(shown_to);
    ToolOutput {
        content: vec![Content::text(msg)],
        is_error: failed,
        details: Some(details),
    }
}

// ---- HTML to text -----------------------------------------------------------------

const SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "svg", "template", "iframe", "object", "canvas", "head",
];
const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "main",
    "aside",
    "br",
    "hr",
    "tr",
    "table",
    "ul",
    "ol",
    "dl",
    "dt",
    "dd",
    "blockquote",
    "form",
    "figure",
    "figcaption",
    "details",
    "summary",
    "body",
    "html",
];

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..]
            .find(|c: char| c == ';' || c == '&' || c.is_whitespace())
            .map(|e| e + 1);
        let decoded = end
            .filter(|e| rest.as_bytes().get(*e) == Some(&b';'))
            .and_then(|e| {
                let name = &rest[1..e];
                let ch = if let Some(num) = name.strip_prefix('#') {
                    let n = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => num.parse().ok(),
                    };
                    n.and_then(char::from_u32).map(String::from)
                } else {
                    Some(
                        match name {
                            "amp" => "&",
                            "lt" => "<",
                            "gt" => ">",
                            "quot" => "\"",
                            "apos" | "#39" => "'",
                            "nbsp" => " ",
                            "ndash" => "–",
                            "mdash" => "—",
                            "hellip" => "…",
                            "copy" => "©",
                            "reg" => "®",
                            "trade" => "™",
                            "laquo" => "«",
                            "raquo" => "»",
                            "lsquo" => "‘",
                            "rsquo" => "’",
                            "ldquo" => "“",
                            "rdquo" => "”",
                            "bull" => "•",
                            "middot" => "·",
                            "times" => "×",
                            "rarr" => "→",
                            "larr" => "←",
                            _ => return None,
                        }
                        .to_string(),
                    )
                }?;
                Some((ch, e + 1))
            });
        match decoded {
            Some((ch, used)) => {
                out.push_str(&ch);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let after = lower[at + name.len()..].trim_start();
        if before_ok && let Some(v) = after.strip_prefix('=') {
            let offset = tag.len() - v.len();
            let v = tag[offset..].trim_start();
            let value = match v.chars().next() {
                Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or(""),
                _ => v
                    .split(|c: char| c.is_whitespace() || c == '>')
                    .next()
                    .unwrap_or(""),
            };
            return Some(decode_entities(value));
        }
        from = at + name.len();
    }
    None
}

/// Converts HTML to Markdown-like text. Returns (title, text).
pub fn html_to_text(html: &str) -> (Option<String>, String) {
    let mut out = String::new();
    let mut title: Option<String> = None;
    let mut in_title = false;
    let mut skip: Option<String> = None;
    let mut pre = 0usize;
    let mut href: Option<String> = None;
    let mut rest = html;
    let newline = |out: &mut String, n: usize| {
        while out.ends_with(' ') {
            out.pop();
        }
        let have = out.len() - out.trim_end_matches('\n').len();
        if !out.is_empty() {
            for _ in have..n {
                out.push('\n');
            }
        }
    };
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if skip.is_none() {
                push_text(&mut out, rest, pre > 0);
            }
            break;
        };
        let text = &rest[..lt];
        if in_title {
            title
                .get_or_insert_with(String::new)
                .push_str(&decode_entities(text));
        } else if skip.is_none() && !text.is_empty() {
            push_text(&mut out, text, pre > 0);
        }
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |e| &after[e + 3..]);
            continue;
        }
        let Some(gt) = rest.find('>') else {
            break;
        };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        if name == "title" {
            in_title = !closing && skip.as_deref().is_none_or(|s| s == "head");
            continue;
        }
        if let Some(s) = &skip {
            if closing && *s == name {
                skip = None;
            }
            continue;
        }
        if !closing && SKIP_TAGS.contains(&name.as_str()) && !tag.trim_end().ends_with('/') {
            skip = Some(name);
            continue;
        }
        match (name.as_str(), closing) {
            ("pre", false) => {
                newline(&mut out, 2);
                out.push_str("```\n");
                pre += 1;
            }
            ("pre", true) => {
                pre = pre.saturating_sub(1);
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("```");
                newline(&mut out, 2);
            }
            ("code", _) if pre == 0 => out.push('`'),
            ("li", false) => {
                newline(&mut out, 1);
                out.push_str("- ");
            }
            ("a", false) => {
                href = attr(tag, "href").filter(|h| {
                    !h.is_empty()
                        && !h.starts_with('#')
                        && !h.to_ascii_lowercase().starts_with("javascript:")
                });
                if href.is_some() {
                    out.push('[');
                }
            }
            ("a", true) => {
                if let Some(h) = href.take() {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push_str(&format!("]({h})"));
                }
            }
            ("img", _) => {
                if let Some(alt) = attr(tag, "alt").filter(|a| !a.trim().is_empty()) {
                    out.push_str(&format!("[image: {}]", alt.trim()));
                }
            }
            ("td" | "th", false) => {
                if !out.ends_with('\n') && !out.is_empty() {
                    out.push_str(" | ");
                }
            }
            (h, false)
                if h.len() == 2 && h.starts_with('h') && h.as_bytes()[1].is_ascii_digit() =>
            {
                newline(&mut out, 2);
                let level = (h.as_bytes()[1] - b'0').clamp(1, 6) as usize;
                out.push_str(&"#".repeat(level));
                out.push(' ');
            }
            (h, true) if h.len() == 2 && h.starts_with('h') && h.as_bytes()[1].is_ascii_digit() => {
                newline(&mut out, 2);
            }
            ("br", _) => newline(&mut out, 1),
            (b, _) if BLOCK_TAGS.contains(&b) => newline(&mut out, 2),
            _ => {}
        }
    }
    let mut clean = String::with_capacity(out.len());
    let mut blank = 0;
    for line in out.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        clean.push_str(line);
        clean.push('\n');
    }
    let title = title
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty());
    (title, clean.trim().to_string())
}

fn push_text(out: &mut String, text: &str, pre: bool) {
    let text = decode_entities(text);
    if pre {
        out.push_str(&text);
        return;
    }
    for (i, word) in text.split_whitespace().enumerate() {
        let starts_with_space = i == 0 && text.starts_with(char::is_whitespace);
        if (i > 0 || starts_with_space) && !out.is_empty() && !out.ends_with([' ', '\n', '[', '`'])
        {
            out.push(' ');
        }
        out.push_str(word);
    }
    if text.ends_with(char::is_whitespace) && !text.trim().is_empty() {
        out.push(' ');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::TempWs;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// One canned HTTP response per connection, keyed by request path.
    async fn server(routes: Vec<(&'static str, String)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let reply = routes
                        .iter()
                        .find(|(p, _)| *p == path)
                        .map(|(_, r)| r.clone())
                        .unwrap_or_else(|| {
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nnot found".into()
                        });
                    if reply == "HANG" {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        return;
                    }
                    let _ = sock.write_all(reply.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn ok(ct: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn redirect(to: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    async fn fetch(tool: &WebFetchTool, args: Value) -> ToolOutput {
        let ws = TempWs::new("web");
        tool.execute(args, &ws.ctx(), &AbortSignal::new(), &|_| {})
            .await
    }

    #[test]
    fn public_address_classification() {
        let public = [
            "8.8.8.8",
            "1.1.1.1",
            "140.82.112.3",
            "2606:4700:4700::1111",
            "2a00:1450::1",
        ];
        let private = [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "0.1.2.3",
            "100.64.0.1",
            "100.127.255.254",
            "192.0.0.8",
            "192.0.2.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::127.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::1",
            "2002:c0a8:101::1",
        ];
        for ip in public {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be public");
        }
        for ip in private {
            assert!(
                !is_public_ip(ip.parse().unwrap()),
                "{ip} should not be public"
            );
        }
        assert!(is_public_ip("::ffff:8.8.8.8".parse().unwrap()));
        assert!(is_public_ip("64:ff9b::808:808".parse().unwrap()));
    }

    #[test]
    fn url_validation() {
        assert!(validate_url("https://docs.rs/tokio").is_ok());
        for (bad, want) in [
            ("file:///etc/passwd", "only http and https"),
            ("ftp://x.dev/a", "only http and https"),
            ("gopher://x.dev", "only http and https"),
            ("https://user:pw@x.dev/", "user name or password"),
            ("https://token@x.dev/", "user name or password"),
            ("not a url", "invalid URL"),
            ("http://", "invalid URL"),
        ] {
            let e = validate_url(bad).unwrap_err();
            assert!(e.contains(want), "{bad}: {e}");
        }
    }

    #[tokio::test]
    async fn refuses_loopback_private_and_obfuscated_hosts() {
        let base = server(vec![("/", ok("text/plain", "secret internal data"))]).await;
        let port = base.rsplit(':').next().unwrap();
        let tool = WebFetchTool::default();
        for url in [
            format!("http://127.0.0.1:{port}/"),
            format!("http://localhost:{port}/"),
            format!("http://[::1]:{port}/"),
            format!("http://2130706433:{port}/"),
            format!("http://0x7f.1:{port}/"),
            format!("http://[::ffff:127.0.0.1]:{port}/"),
            "http://169.254.169.254/latest/meta-data/".to_string(),
            "http://10.0.0.1/".to_string(),
        ] {
            let out = fetch(&tool, json!({"url": url})).await;
            assert!(out.is_error, "{url}");
            let text = out.text_content();
            assert!(text.contains("not a public address"), "{url}: {text}");
            assert!(!text.contains("secret internal data"));
        }
    }

    #[tokio::test]
    async fn converts_html_pages_and_follows_same_host_redirects() {
        let html = "<!doctype html><html><head><title>Tokio &amp; friends</title><style>body{}</style>\
            <script>alert('x')</script></head><body><h1>Guide</h1><p>Hello <b>world</b>, see \
            <a href=\"/docs\">the docs</a>.</p><ul><li>one</li><li>two</li></ul>\
            <pre><code>fn main() {\n    run();\n}</code></pre><p>&lt;tag&gt; &#169; &#x2014;</p></body></html>";
        let base = server(vec![
            ("/page", ok("text/html; charset=utf-8", html)),
            ("/start", redirect("/page")),
            ("/away", redirect("http://localhost:1/elsewhere")),
            ("/json", ok("application/json", "{\"a\": 1}")),
            ("/bin", ok("application/octet-stream", "\u{1}\u{2}")),
            (
                "/leak",
                ok("text/plain", "key sk-ant-api03-abcdefghijklmnopqrstuv end"),
            ),
        ])
        .await;
        let tool = WebFetchTool {
            allow_private: true,
        };
        let out = fetch(&tool, json!({"url": format!("{base}/start")})).await;
        assert!(!out.is_error, "{}", out.text_content());
        let text = out.text_content();
        assert!(text.contains(&format!("URL: {base}/page")), "{text}");
        assert!(text.contains("Title: Tokio & friends"), "{text}");
        assert!(text.contains("# Guide"), "{text}");
        assert!(
            text.contains("Hello world, see [the docs](/docs)."),
            "{text}"
        );
        assert!(text.contains("- one\n- two"), "{text}");
        assert!(
            text.contains("```\nfn main() {\n    run();\n}\n```"),
            "{text}"
        );
        assert!(text.contains("<tag> © —"), "{text}");
        assert!(
            !text.contains("alert") && !text.contains("body{}"),
            "{text}"
        );
        assert_eq!(out.details.as_ref().unwrap()["redirects"], 1);

        let raw = fetch(
            &tool,
            json!({"url": format!("{base}/page"), "format": "raw"}),
        )
        .await;
        assert!(raw.text_content().contains("<h1>Guide</h1>"));

        let away = fetch(&tool, json!({"url": format!("{base}/away")})).await;
        assert!(!away.is_error);
        assert!(
            away.text_content()
                .contains("redirects (HTTP 302) to another host: http://localhost:1/elsewhere")
        );

        let json_out = fetch(&tool, json!({"url": format!("{base}/json")})).await;
        assert!(json_out.text_content().contains("{\"a\": 1}"));
        let bin = fetch(&tool, json!({"url": format!("{base}/bin")})).await;
        assert!(bin.is_error && bin.text_content().contains("application/octet-stream"));
        let missing = fetch(&tool, json!({"url": format!("{base}/nope")})).await;
        assert!(missing.is_error && missing.text_content().contains("HTTP 404"));
        let leak = fetch(&tool, json!({"url": format!("{base}/leak")})).await;
        assert!(
            !leak.text_content().contains("abcdefghijklmnop"),
            "{}",
            leak.text_content()
        );
    }

    #[tokio::test]
    async fn pages_long_text_and_honors_abort_and_timeout() {
        let long: String = (1..=3000).map(|i| format!("line {i}\n")).collect();
        let base = server(vec![
            ("/long", ok("text/plain", &long)),
            ("/hang", "HANG".into()),
        ])
        .await;
        let tool = WebFetchTool {
            allow_private: true,
        };
        let first = fetch(&tool, json!({"url": format!("{base}/long")})).await;
        let t = first.text_content();
        assert!(t.contains("line 1\n") && t.contains("line 2000\n") && !t.contains("line 2001\n"));
        assert!(t.contains("offset=2001"), "{t}");
        let second = fetch(
            &tool,
            json!({"url": format!("{base}/long"), "offset": 2001}),
        )
        .await;
        let t = second.text_content();
        assert!(
            t.contains("line 2001\n") && t.contains("line 3000") && !t.contains("offset="),
            "{t}"
        );

        let ws = TempWs::new("web-abort");
        let abort = AbortSignal::new();
        let a2 = abort.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            a2.abort();
        });
        let start = std::time::Instant::now();
        let out = tool
            .execute(
                json!({"url": format!("{base}/hang")}),
                &ws.ctx(),
                &abort,
                &|_| {},
            )
            .await;
        assert!(out.text_content().contains("aborted"));
        assert!(start.elapsed() < Duration::from_secs(3));
        let out = fetch(&tool, json!({"url": format!("{base}/hang"), "timeout": 1})).await;
        assert!(
            out.text_content().contains("timed out"),
            "{}",
            out.text_content()
        );
    }

    #[test]
    fn html_edge_cases() {
        let (t, s) = html_to_text(
            "<p>a&nbsp;b &unknown; &amp</p><!-- hidden --><p>c</p><a href=\"javascript:x()\">j</a>",
        );
        assert_eq!(t, None);
        assert_eq!(s, "a b &unknown; &amp\n\nc\n\nj");
        let (_, s) = html_to_text(
            "<table><tr><th>k</th><th>v</th></tr><tr><td>a</td><td>1</td></tr></table>",
        );
        assert_eq!(s, "k | v\n\na | 1");
        let (_, s) =
            html_to_text("<p>x<br>y</p><img alt=\"logo\" src=a.png><svg><text>no</text></svg>");
        assert_eq!(s, "x\ny\n\n[image: logo]");
        assert_eq!(attr("a HREF='/x' class=y", "href").as_deref(), Some("/x"));
        assert_eq!(
            attr("a data-href=\"/no\" href=/yes", "href").as_deref(),
            Some("/yes")
        );
    }
}
