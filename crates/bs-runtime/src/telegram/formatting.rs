//! Bidirectional text, mention, URL, and image formatting between Telegram and Bot Swarm.

use crate::telegram::api::TgMessageEntity;
use std::collections::{HashMap, HashSet};

/// Safe chunk size for Telegram `sendMessage` (hard API limit is 4096 UTF-16 code units).
pub const TELEGRAM_MAX_MESSAGE_CHARS: usize = 3800;
/// Safe caption length for Telegram `sendPhoto` (hard API limit is 1024 UTF-16 code units).
pub const TELEGRAM_MAX_CAPTION_CHARS: usize = 950;

/// One Markdown image reference extracted from an outbound Bot Swarm message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedImage {
    pub alt: String,
    pub src: String,
}

/// Converts a Telegram message's text + UTF-16 `entities` into Bot Swarm Markdown text and a
/// list of resolved Bot Swarm mention slugs (`extra_mentions`).
///
/// - `text_link` entities (hidden clickable URLs) become `[anchor](url)` so URLs are never lost.
/// - `mention` entities (`@bot_tg_username`) that match a linked Bot Swarm bot are rewritten to
///   `@<bs_slug>` and added to `extra_mentions` so `GroupChatRouter` wakes that exact Bot.
pub fn convert_telegram_text_to_markdown(
    text: &str,
    entities: &[TgMessageEntity],
    tg_username_to_bs_slug: &HashMap<String, String>,
) -> (String, Vec<String>) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut extra_mentions: Vec<String> = Vec::new();
    let mut seen_mentions: HashSet<String> = HashSet::new();

    // Sort non-overlapping entities we rewrite by UTF-16 offset.
    let mut relevant: Vec<&TgMessageEntity> = entities
        .iter()
        .filter(|e| matches!(e.kind.as_str(), "text_link" | "mention"))
        .filter(|e| e.offset + e.length <= utf16.len() && e.length > 0)
        .collect();
    relevant.sort_by_key(|e| (e.offset, std::cmp::Reverse(e.length)));

    let mut out = String::with_capacity(text.len() + 32);
    let mut cursor = 0usize;

    for entity in relevant {
        if entity.offset < cursor {
            continue;
        }
        if entity.offset > cursor {
            out.push_str(&String::from_utf16_lossy(&utf16[cursor..entity.offset]));
        }
        let slice = String::from_utf16_lossy(&utf16[entity.offset..entity.offset + entity.length]);
        match entity.kind.as_str() {
            "text_link" => {
                if let Some(url) = entity
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                {
                    let label = slice.replace(['[', ']'], "");
                    if label.is_empty() {
                        out.push_str(url);
                    } else {
                        out.push_str(&format!("[{label}]({url})"));
                    }
                } else {
                    out.push_str(&slice);
                }
            }
            "mention" => {
                let raw = slice.trim_start_matches('@').to_ascii_lowercase();
                if let Some(slug) = tg_username_to_bs_slug.get(&raw) {
                    out.push('@');
                    out.push_str(slug);
                    if seen_mentions.insert(slug.clone()) {
                        extra_mentions.push(slug.clone());
                    }
                } else {
                    out.push_str(&slice);
                }
            }
            _ => out.push_str(&slice),
        }
        cursor = entity.offset + entity.length;
    }

    if cursor < utf16.len() {
        out.push_str(&String::from_utf16_lossy(&utf16[cursor..]));
    }

    // Fallback scan for `@tg_username` mentions even when entities were omitted.
    if !tg_username_to_bs_slug.is_empty() {
        let rewritten = rewrite_mentions_outside_code(&out, tg_username_to_bs_slug, |slug| {
            if seen_mentions.insert(slug.to_owned()) {
                extra_mentions.push(slug.to_owned());
            }
        });
        out = rewritten;
    }

    (out, extra_mentions)
}

/// Rewrites Bot Swarm `@<slug>` / `@<bot_id>` mentions into Telegram `@<tg_username>` mentions
/// (skipping fenced code blocks and inline code).
pub fn rewrite_mentions_for_telegram(
    text: &str,
    bs_mention_to_tg_username: &HashMap<String, String>,
) -> String {
    if bs_mention_to_tg_username.is_empty() {
        return text.to_owned();
    }
    rewrite_mentions_outside_code(text, bs_mention_to_tg_username, |_| {})
}

fn rewrite_mentions_outside_code(
    text: &str,
    mapping: &HashMap<String, String>,
    mut on_match: impl FnMut(&str),
) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut in_fence = false;
    let mut in_inline_code = false;

    while i < bytes.len() {
        if !in_inline_code && text[i..].starts_with("```") {
            in_fence = !in_fence;
            out.push_str("```");
            i += 3;
            continue;
        }
        if !in_fence && bytes[i] == b'`' {
            in_inline_code = !in_inline_code;
            out.push('`');
            i += 1;
            continue;
        }
        if !in_fence && !in_inline_code && bytes[i] == b'@' {
            let valid_boundary = i == 0 || is_mention_boundary(bytes[i - 1]);
            if valid_boundary {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_mention_ident(bytes[end]) {
                    end += 1;
                }
                if end > start {
                    let token = text[start..end].to_ascii_lowercase();
                    if let Some(mapped) = mapping.get(&token) {
                        out.push('@');
                        out.push_str(mapped);
                        on_match(mapped);
                        i = end;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_mention_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'(' | b'[' | b'{' | b'"' | b'\'' | b',' | b';' | b':')
}

fn is_mention_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Extracts Markdown image references `![alt](src)` from `text` (outside fenced code blocks)
/// and returns `(text_without_image_tags, extracted_images)`.
pub fn extract_markdown_images(text: &str) -> (String, Vec<ExtractedImage>) {
    let mut out = String::with_capacity(text.len());
    let mut images = Vec::new();
    let mut in_fence = false;

    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let mut cursor = 0usize;
        let bytes = line.as_bytes();
        while cursor < bytes.len() {
            if bytes[cursor] == b'!' && cursor + 1 < bytes.len() && bytes[cursor + 1] == b'[' {
                if let Some((alt, src, end)) = parse_md_image(&line[cursor..]) {
                    images.push(ExtractedImage { alt, src });
                    cursor += end;
                    continue;
                }
            }
            if let Some(ch) = line[cursor..].chars().next() {
                out.push(ch);
                cursor += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    // Collapse excessive blank lines left behind after stripping standalone image lines.
    let cleaned = collapse_blank_lines(out.trim());
    (cleaned, images)
}

fn parse_md_image(s: &str) -> Option<(String, String, usize)> {
    let rest = s.strip_prefix("![")?;
    let close_bracket = rest.find(']')?;
    let alt = rest[..close_bracket].to_owned();
    let after_bracket = &rest[close_bracket + 1..];
    let after_paren = after_bracket.strip_prefix('(')?;
    let close_paren = after_paren.find(')')?;
    let raw_src = after_paren[..close_paren].trim();
    if raw_src.is_empty() {
        return None;
    }
    // Strip optional Markdown title (`url "title"`).
    let src = raw_src
        .split_whitespace()
        .next()
        .unwrap_or(raw_src)
        .trim_matches(['<', '>'])
        .to_owned();
    let total_len = 2 + close_bracket + 1 + 1 + close_paren + 1;
    Some((alt, src, total_len))
}

fn collapse_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank_run = 0usize;
    for (i, line) in s.lines().enumerate() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 && i > 0 {
                out.push('\n');
            }
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            blank_run = 0;
            out.push_str(line);
        }
    }
    out
}

/// Escapes plain text for Telegram's `HTML` parse mode.
pub fn escape_telegram_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_html_attr(text: &str) -> String {
    escape_telegram_html(text).replace('"', "&quot;")
}

/// Converts common Bot Swarm Markdown into Telegram-safe HTML (`parse_mode = "HTML"`).
///
/// Supports fenced code blocks, inline code, links `[label](https://...)`, bold (`**...**`),
/// italic (`*...*`), strikethrough (`~~...~~`), ATX headings, and blockquotes.
pub fn markdown_to_telegram_html(md: &str) -> String {
    let normalized = md.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            let lang = rest.trim();
            let mut code = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                code.push(lines[i]);
                i += 1;
            }
            let escaped = escape_telegram_html(&code.join("\n"));
            if !lang.is_empty() && lang.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.')) {
                out_lines.push(format!(
                    "<pre><code class=\"language-{lang}\">{escaped}</code></pre>"
                ));
            } else {
                out_lines.push(format!("<pre>{escaped}</pre>"));
            }
            i += 1;
            continue;
        }

        if let Some(heading_text) = strip_atx_heading(line) {
            out_lines.push(format!("<b>{}</b>", inline_markdown_to_html(heading_text)));
            i += 1;
            continue;
        }

        if let Some(quote) = line.trim_start().strip_prefix("> ") {
            let mut quote_lines = vec![inline_markdown_to_html(quote)];
            i += 1;
            while i < lines.len() {
                if let Some(q) = lines[i].trim_start().strip_prefix("> ") {
                    quote_lines.push(inline_markdown_to_html(q));
                    i += 1;
                } else {
                    break;
                }
            }
            out_lines.push(format!("<blockquote>{}</blockquote>", quote_lines.join("\n")));
            continue;
        }

        out_lines.push(inline_markdown_to_html(line));
        i += 1;
    }

    out_lines.join("\n")
}

fn strip_atx_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if let Some(content) = rest.strip_prefix(' ') {
            return Some(content.trim_end_matches('#').trim());
        }
    }
    None
}

fn inline_markdown_to_html(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 16);
    let bytes = line.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Inline code: `...`
        if bytes[i] == b'`' {
            if let Some(end) = line[i + 1..].find('`') {
                let code = &line[i + 1..i + 1 + end];
                out.push_str("<code>");
                out.push_str(&escape_telegram_html(code));
                out.push_str("</code>");
                i += end + 2;
                continue;
            }
        }
        // Markdown link: [label](url)
        if bytes[i] == b'[' {
            if let Some((label, url, consumed)) = parse_md_link(&line[i..]) {
                out.push_str("<a href=\"");
                out.push_str(&escape_html_attr(&url));
                out.push_str("\">");
                out.push_str(&escape_telegram_html(&label));
                out.push_str("</a>");
                i += consumed;
                continue;
            }
        }
        // Bold: **...**
        if line[i..].starts_with("**") {
            if let Some(end) = line[i + 2..].find("**") {
                if end > 0 {
                    let inner = &line[i + 2..i + 2 + end];
                    out.push_str("<b>");
                    out.push_str(&inline_markdown_to_html(inner));
                    out.push_str("</b>");
                    i += end + 4;
                    continue;
                }
            }
        }
        // Strikethrough: ~~...~~
        if line[i..].starts_with("~~") {
            if let Some(end) = line[i + 2..].find("~~") {
                if end > 0 {
                    let inner = &line[i + 2..i + 2 + end];
                    out.push_str("<s>");
                    out.push_str(&inline_markdown_to_html(inner));
                    out.push_str("</s>");
                    i += end + 4;
                    continue;
                }
            }
        }
        // Italic: *...* (single asterisk, not followed by whitespace)
        if bytes[i] == b'*' && i + 1 < bytes.len() && !bytes[i + 1].is_ascii_whitespace() {
            if let Some(end) = line[i + 1..].find('*') {
                if end > 0 && !line[i + 1..i + 1 + end].ends_with(char::is_whitespace) {
                    let inner = &line[i + 1..i + 1 + end];
                    out.push_str("<i>");
                    out.push_str(&escape_telegram_html(inner));
                    out.push_str("</i>");
                    i += end + 2;
                    continue;
                }
            }
        }

        if let Some(ch) = line[i..].chars().next() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                _ => out.push(ch),
            }
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn parse_md_link(s: &str) -> Option<(String, String, usize)> {
    let rest = s.strip_prefix('[')?;
    let close_bracket = rest.find(']')?;
    let label = &rest[..close_bracket];
    let after_bracket = &rest[close_bracket + 1..];
    let after_paren = after_bracket.strip_prefix('(')?;
    let close_paren = after_paren.find(')')?;
    let url = after_paren[..close_paren].trim();
    if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")) {
        return None;
    }
    let consumed = 1 + close_bracket + 1 + 1 + close_paren + 1;
    Some((label.to_owned(), url.to_owned(), consumed))
}

/// Splits text into chunks of at most `max_chars` characters, preferring paragraph and newline
/// boundaries.
pub fn split_telegram_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let max_chars = max_chars.max(64);
    if trimmed.chars().count() <= max_chars {
        return vec![trimmed.to_owned()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for line in trimmed.split('\n') {
        let line_len = line.chars().count();
        let needed = if current.is_empty() {
            line_len
        } else {
            line_len + 1
        };
        if current_len + needed <= max_chars {
            if !current.is_empty() {
                current.push('\n');
                current_len += 1;
            }
            current.push_str(line);
            current_len += line_len;
        } else {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            if line_len <= max_chars {
                current.push_str(line);
                current_len = line_len;
            } else {
                // Hard-wrap a very long single line on char boundaries.
                let mut part = String::new();
                let mut part_len = 0usize;
                for ch in line.chars() {
                    if part_len >= max_chars {
                        chunks.push(std::mem::take(&mut part));
                        part_len = 0;
                    }
                    part.push(ch);
                    part_len += 1;
                }
                if !part.is_empty() {
                    current = part;
                    current_len = part_len;
                }
            }
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_utf16_text_links_and_bot_mentions() {
        let mut map = HashMap::new();
        map.insert("acme_dev_bot".to_owned(), "developer".to_owned());
        // Leading emoji is 2 UTF-16 code units!
        let text = "🚀 @acme_dev_bot check docs please";
        let entities = vec![
            TgMessageEntity {
                kind: "mention".to_owned(),
                offset: 3, // "🚀 " = 2 + 1 UTF-16 units
                length: 13,
                url: None,
            },
            TgMessageEntity {
                kind: "text_link".to_owned(),
                offset: 23, // "docs"
                length: 4,
                url: Some("https://example.com/guide".to_owned()),
            },
        ];
        let (md, mentions) = convert_telegram_text_to_markdown(text, &entities, &map);
        assert_eq!(
            md,
            "🚀 @developer check [docs](https://example.com/guide) please"
        );
        assert_eq!(mentions, vec!["developer".to_owned()]);
    }

    #[test]
    fn rewrites_outbound_mentions_outside_code_only() {
        let mut map = HashMap::new();
        map.insert("developer".to_owned(), "acme_dev_bot".to_owned());
        let text = "Ask @developer about `@developer` and:\n```\n@developer\n```\ncc @developer!";
        let out = rewrite_mentions_for_telegram(text, &map);
        assert_eq!(
            out,
            "Ask @acme_dev_bot about `@developer` and:\n```\n@developer\n```\ncc @acme_dev_bot!"
        );
    }

    #[test]
    fn extracts_markdown_images_and_renders_html() {
        let text = "Here is the **chart** & [report](https://example.com/r):\n![sales](/tmp/sales.png)\nCheck `x < y`.";
        let (clean, images) = extract_markdown_images(text);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].alt, "sales");
        assert_eq!(images[0].src, "/tmp/sales.png");
        let html = markdown_to_telegram_html(&clean);
        assert!(html.contains("<b>chart</b>"));
        assert!(html.contains("&amp;"));
        assert!(html.contains("<a href=\"https://example.com/r\">report</a>"));
        assert!(html.contains("<code>x &lt; y</code>"));
    }
}
