//! Markdown to styled terminal lines, plus a word wrapper that keeps span
//! styles and supports hanging indents. Covers what models actually send:
//! headings, paragraphs, bullet and numbered lists, task lists, quotes,
//! fenced code, tables, rules, and inline code, bold, italic, strike and
//! links.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::theme::{bold, fg, theme};

pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

fn line_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| width(&s.content)).sum()
}

/// Wraps styled spans to `max` columns. `first` prefixes the first line,
/// `rest` every following line (hanging indent). Words longer than a line
/// are split.
pub fn wrap(
    spans: Vec<Span<'static>>,
    max: usize,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let max = max.max(4);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = first.clone();
    let mut cur_w = line_width(&cur);
    let mut base_w = cur_w;
    let mut pending_space: Option<Style> = None;
    let new_line = |lines: &mut Vec<Line<'static>>,
                    cur: &mut Vec<Span<'static>>,
                    cur_w: &mut usize,
                    base_w: &mut usize| {
        lines.push(Line::from(std::mem::take(cur)));
        *cur = rest.clone();
        *cur_w = line_width(cur);
        *base_w = *cur_w;
    };
    for span in spans {
        let style = span.style;
        let text = span.content.into_owned();
        let mut word = String::new();
        let flush_word = |word: &mut String,
                          cur: &mut Vec<Span<'static>>,
                          cur_w: &mut usize,
                          base_w: &mut usize,
                          lines: &mut Vec<Line<'static>>,
                          pending_space: &mut Option<Style>| {
            if word.is_empty() {
                return;
            }
            let ww = width(word);
            let space = usize::from(pending_space.is_some() && *cur_w > *base_w);
            if *cur_w + space + ww > max && *cur_w > *base_w {
                new_line(lines, cur, cur_w, base_w);
                *pending_space = None;
            } else if let Some(s) = pending_space.take()
                && *cur_w > *base_w
            {
                cur.push(Span::styled(" ", s));
                *cur_w += 1;
            }
            // Hard-split words that do not fit on an empty line.
            let mut chunk = String::new();
            let mut cw = *cur_w;
            for ch in word.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                if cw + w > max && cw > *base_w {
                    cur.push(Span::styled(std::mem::take(&mut chunk), style));
                    new_line(lines, cur, cur_w, base_w);
                    cw = *cur_w;
                }
                chunk.push(ch);
                cw += w;
            }
            if !chunk.is_empty() {
                cur.push(Span::styled(chunk, style));
            }
            *cur_w = cw;
            word.clear();
        };
        for ch in text.chars() {
            if ch == ' ' || ch == '\t' {
                flush_word(
                    &mut word,
                    &mut cur,
                    &mut cur_w,
                    &mut base_w,
                    &mut lines,
                    &mut pending_space,
                );
                pending_space = Some(style);
            } else {
                word.push(ch);
            }
        }
        flush_word(
            &mut word,
            &mut cur,
            &mut cur_w,
            &mut base_w,
            &mut lines,
            &mut pending_space,
        );
    }
    if cur_w > base_w || lines.is_empty() {
        lines.push(Line::from(cur));
    }
    lines
}

/// Hard-wraps one line by columns without word breaking (code, diffs).
pub fn hard_wrap(
    text: &str,
    style: Style,
    max: usize,
    prefix: Vec<Span<'static>>,
    cont: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let max = max.max(4);
    let mut out = Vec::new();
    let mut cur = prefix;
    let mut cw = line_width(&cur);
    let mut chunk = String::new();
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if cw + w > max {
            cur.push(Span::styled(std::mem::take(&mut chunk), style));
            out.push(Line::from(std::mem::replace(&mut cur, cont.clone())));
            cw = line_width(&cur);
        }
        chunk.push(ch);
        cw += w;
    }
    cur.push(Span::styled(chunk, style));
    out.push(Line::from(cur));
    out
}

/// Inline markdown: `code`, **bold**, *italic* / _italic_, ~~strike~~, [text](url).
pub fn inline(s: &str, base: Style) -> Vec<Span<'static>> {
    let t = theme();
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let (mut b, mut it, mut st) = (false, false, false);
    let style = |b: bool, it: bool, st: bool| {
        let mut s = base;
        if b {
            s = s.add_modifier(Modifier::BOLD);
        }
        if it {
            s = s.add_modifier(Modifier::ITALIC);
        }
        if st {
            s = s.add_modifier(Modifier::CROSSED_OUT);
        }
        s
    };
    let flush = |buf: &mut String, out: &mut Vec<Span<'static>>, s: Style| {
        if !buf.is_empty() {
            out.push(Span::styled(std::mem::take(buf), s));
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let prev = if i > 0 { chars[i - 1] } else { ' ' };
        let next = chars.get(i + 1).copied().unwrap_or(' ');
        match c {
            '\\' if i + 1 < chars.len() && "\\`*_~[]()#".contains(next) => {
                buf.push(next);
                i += 2;
                continue;
            }
            '`' => {
                if let Some(end) = chars[i + 1..].iter().position(|&x| x == '`') {
                    flush(&mut buf, &mut out, style(b, it, st));
                    let code: String = chars[i + 1..i + 1 + end].iter().collect();
                    out.push(Span::styled(code, Style::new().fg(t.orange).bg(t.code_bg)));
                    i += end + 2;
                    continue;
                }
            }
            '*' | '_' if next == c => {
                flush(&mut buf, &mut out, style(b, it, st));
                b = !b;
                i += 2;
                continue;
            }
            '*' if (!it && !next.is_whitespace()) || (it && !prev.is_whitespace()) => {
                flush(&mut buf, &mut out, style(b, it, st));
                it = !it;
                i += 1;
                continue;
            }
            '_' if (!it && !prev.is_alphanumeric() && !next.is_whitespace())
                || (it && !next.is_alphanumeric() && !prev.is_whitespace()) =>
            {
                flush(&mut buf, &mut out, style(b, it, st));
                it = !it;
                i += 1;
                continue;
            }
            '~' if next == '~' => {
                flush(&mut buf, &mut out, style(b, it, st));
                st = !st;
                i += 2;
                continue;
            }
            '[' => {
                let rest: String = chars[i..].iter().collect();
                if let Some(close) = rest.find("](")
                    && let Some(end) = rest[close + 2..].find(')')
                {
                    flush(&mut buf, &mut out, style(b, it, st));
                    let label = &rest[1..close];
                    let url = &rest[close + 2..close + 2 + end];
                    out.push(Span::styled(
                        label.to_string(),
                        style(b, it, st)
                            .fg(t.accent)
                            .add_modifier(Modifier::UNDERLINED),
                    ));
                    if !url.is_empty() && url != label {
                        out.push(Span::styled(format!(" ({url})"), fg(t.faint)));
                    }
                    i += rest[..close + 2 + end + 1].chars().count();
                    continue;
                }
            }
            _ => {}
        }
        buf.push(c);
        i += 1;
    }
    flush(&mut buf, &mut out, style(b, it, st));
    out
}

fn list_marker(line: &str) -> Option<(usize, String, &str)> {
    let indent = line.len() - line.trim_start().len();
    let t = line.trim_start();
    for m in ["- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] "] {
        if let Some(rest) = t.strip_prefix(m) {
            let done = m.contains('x') || m.contains('X');
            return Some((indent, if done { "✔ ".into() } else { "☐ ".into() }, rest));
        }
    }
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(m) {
            return Some((indent, "• ".into(), rest));
        }
    }
    let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
    if !digits.is_empty()
        && digits.len() <= 3
        && let Some(rest) = t[digits.len()..]
            .strip_prefix(". ")
            .or_else(|| t[digits.len()..].strip_prefix(") "))
    {
        return Some((indent, format!("{digits}. "), rest));
    }
    None
}

fn is_rule(t: &str) -> bool {
    let t = t.trim();
    t.len() >= 3
        && (t.chars().all(|c| c == '-')
            || t.chars().all(|c| c == '*')
            || t.chars().all(|c| c == '_'))
}

fn is_table_sep(t: &str) -> bool {
    let t = t.trim();
    t.starts_with('|') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

/// Renders markdown into lines no wider than `max` columns.
pub fn render(src: &str, max: usize) -> Vec<Line<'static>> {
    let t = theme();
    let text = fg(t.text);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut code: Option<String> = None;
    let mut prev_blank = true;
    for raw in src.lines() {
        let trimmed = raw.trim_start();
        if let Some(fence) = trimmed
            .strip_prefix("```")
            .or_else(|| trimmed.strip_prefix("~~~"))
        {
            match code.take() {
                Some(_) => {
                    out.push(Line::from(Span::styled(
                        format!("╰{}", "─".repeat(max.saturating_sub(1).min(40))),
                        fg(t.border),
                    )));
                }
                None => {
                    let lang = fence.trim().to_string();
                    let label = if lang.is_empty() {
                        "code".to_string()
                    } else {
                        lang.clone()
                    };
                    out.push(Line::from(vec![
                        Span::styled("╭─ ", fg(t.border)),
                        Span::styled(label, fg(t.muted).add_modifier(Modifier::ITALIC)),
                    ]));
                    code = Some(lang);
                }
            }
            prev_blank = false;
            continue;
        }
        if code.is_some() {
            let style = Style::new().fg(t.text).bg(t.code_bg);
            let line = raw.replace('\t', "    ");
            out.extend(hard_wrap(
                &line,
                style,
                max,
                vec![Span::styled("│ ", fg(t.border))],
                vec![Span::styled("│ ", fg(t.border))],
            ));
            continue;
        }
        if trimmed.is_empty() {
            if !prev_blank {
                out.push(Line::default());
            }
            prev_blank = true;
            continue;
        }
        prev_blank = false;
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            let title = trimmed[hashes..].trim();
            let style = match hashes {
                1 => bold(t.accent).add_modifier(Modifier::UNDERLINED),
                2 => bold(t.accent),
                _ => bold(t.accent2),
            };
            out.extend(wrap(inline(title, style), max, vec![], vec![]));
            continue;
        }
        if is_rule(trimmed) {
            out.push(Line::from(Span::styled(
                "─".repeat(max.min(60)),
                fg(t.border),
            )));
            continue;
        }
        if let Some(q) = trimmed.strip_prefix('>') {
            let style = fg(t.muted).add_modifier(Modifier::ITALIC);
            out.extend(wrap(
                inline(q.trim_start(), style),
                max,
                vec![Span::styled("▎ ", fg(t.accent2))],
                vec![Span::styled("▎ ", fg(t.accent2))],
            ));
            continue;
        }
        if trimmed.starts_with('|') {
            if is_table_sep(trimmed) {
                let w = width(raw.trim()).min(max);
                out.push(Line::from(Span::styled("─".repeat(w), fg(t.border))));
            } else {
                let cells: Vec<&str> = trimmed.trim_matches('|').split('|').collect();
                let mut spans = Vec::new();
                for (n, cell) in cells.iter().enumerate() {
                    if n > 0 {
                        spans.push(Span::styled(" │ ", fg(t.border)));
                    }
                    spans.extend(inline(cell.trim(), text));
                }
                out.extend(wrap(spans, max, vec![], vec![]));
            }
            continue;
        }
        if let Some((indent, marker, rest)) = list_marker(raw) {
            let pad = " ".repeat(indent.min(12));
            let mstyle = if marker.starts_with('✔') {
                fg(t.ok)
            } else {
                fg(t.accent)
            };
            let hang = " ".repeat(indent.min(12) + width(&marker));
            out.extend(wrap(
                inline(rest, text),
                max,
                vec![Span::raw(pad), Span::styled(marker, mstyle)],
                vec![Span::raw(hang)],
            ));
            continue;
        }
        out.extend(wrap(inline(trimmed, text), max, vec![], vec![]));
    }
    while out.last().is_some_and(|l| l.spans.is_empty()) {
        out.pop();
    }
    out
}

pub fn plain(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_with_hanging_indent_and_splits_long_words() {
        let lines = wrap(
            vec![Span::raw("alpha beta gamma delta epsilon")],
            12,
            vec![Span::raw("• ")],
            vec![Span::raw("  ")],
        );
        assert_eq!(plain(&lines), "• alpha beta\n  gamma\n  delta\n  epsilon");
        let long = wrap(
            vec![Span::raw("abcdefghijklmnopqrstuvwxyz")],
            10,
            vec![],
            vec![],
        );
        assert!(long.iter().all(|l| line_width(&l.spans) <= 10));
        assert_eq!(plain(&long).replace('\n', ""), "abcdefghijklmnopqrstuvwxyz");
        let wide = wrap(vec![Span::raw("日本語のテキストです")], 8, vec![], vec![]);
        assert!(
            wide.iter().all(|l| line_width(&l.spans) <= 8),
            "{:?}",
            plain(&wide)
        );
    }

    #[test]
    fn renders_common_markdown() {
        let md = "# Title\n\nSome **bold** and `code` and *it* and [docs](https://x.dev).\n\n- one\n- two\n  1. nested\n- [x] done\n\n> quote\n\n```rust\nfn main() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---";
        let lines = render(md, 60);
        let text = plain(&lines);
        assert!(text.contains("Title"));
        assert!(text.contains("Some bold and code and it and docs (https://x.dev)."));
        assert!(text.contains("• one\n• two\n  1. nested\n✔ done"));
        assert!(text.contains("▎ quote"));
        assert!(text.contains("╭─ rust\n│ fn main() {}\n╰"));
        assert!(text.contains("a │ b"));
        let bold_span = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content == "bold")
            .unwrap();
        assert!(bold_span.style.add_modifier.contains(Modifier::BOLD));
        let code_span = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content == "code")
            .unwrap();
        assert_eq!(code_span.style.bg, Some(theme().code_bg));
        assert_eq!(
            plain(
                &inline("2 * 3 * 4 and snake_case_name", Style::new())
                    .into_iter()
                    .map(Line::from)
                    .collect::<Vec<_>>()
            )
            .replace('\n', ""),
            "2 * 3 * 4 and snake_case_name"
        );
    }
}
