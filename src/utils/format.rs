//! Time parsing (`parse_rfc3339`, an RFC 3339 timestamp in UTC), ANSI
//! formatting, string truncation (`truncate`, which sanitizes untrusted text),
//! `displayable` (text being edited as drawn, with tabs and carriage returns as
//! one space so byte offsets hold), tab expansion (`expand_tabs`), text wrapping
//! (`wrap_text`, and `wrap_ranges`, which keeps whitespace, measures display
//! columns like `Span::width` so a CJK row fits the box it is drawn in, and
//! returns byte ranges so an editing cursor maps to its row).
//!
//! `trace_line_content` strips the GitLab Runner timestamp, GitLab section
//! markers (`section_start:`/`section_end:`, with any leading CSI sequences), or
//! the `<job>\t<step>\t` prefix of `gh run view --log` (only when a GitHub
//! timestamp follows it) — the same split `parse_ansi_trace` renders and
//! `JobTrace::next_failure_line` searches.

use std::borrow::Cow;
use std::iter::Peekable;
use std::str::Chars;

use chrono::{DateTime, Utc};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

/// Replaces tab characters with spaces, advancing to the next `tab_width`
/// column each time.
///
/// Tab stops rather than a fixed number of spaces per tab, because a tab in the
/// middle of a line is an alignment request, not an indent: `gofmt` lines up
/// consecutive struct fields and their tags that way, and expanding each tab to
/// the same width would leave those columns ragged.
pub fn expand_tabs(text: &str, tab_width: usize) -> String {
    if !text.contains('\t') {
        return text.to_string();
    }
    let tab_width = tab_width.max(1);
    let mut out = String::with_capacity(text.len() + tab_width);
    let mut column = 0usize;
    for ch in text.chars() {
        if ch == '\t' {
            let pad = tab_width - (column % tab_width);
            out.push_str(&" ".repeat(pad));
            column += pad;
        } else {
            out.push(ch);
            column += 1;
        }
    }
    out
}

/// `s` through `sanitize_untrusted`, cut to `max_chars` characters plus `...`.
/// Sanitizing first keeps escape sequences out of the count, and keeps a
/// sequence cut in half from swallowing the `...` or the rest of the text.
pub fn truncate(s: &str, max_chars: usize) -> String {
    let s = sanitize_untrusted(s);
    match s.char_indices().nth(max_chars) {
        None => s.into_owned(),
        Some((idx, _)) => {
            let mut truncated = String::from(&s[..idx]);
            truncated.push_str("...");
            truncated
        }
    }
}

/// Word-wrap `text` to `width` columns, preserving blank lines between
/// paragraphs (separated by `\n`). Words are never broken mid-word.
pub fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![text.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            if current.is_empty() {
                current.push_str(word);
            } else if current.len() + 1 + word.len() <= width {
                current.push(' ');
                current.push_str(word);
            } else {
                out.push(std::mem::take(&mut current));
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out
}

/// Splits `text` into rows of at most `width` display columns, as byte ranges
/// of `text`. Unlike `wrap_text` it keeps runs of whitespace, so every byte
/// offset (a cursor) falls in one row. Each `\n` ends a row and belongs to
/// none, and a word longer than `width` is split between two grapheme
/// clusters, measured whole so an emoji sequence takes the columns it is
/// drawn in. A cluster wider than `width` takes a row of its own.
pub fn wrap_ranges(text: &str, width: usize) -> Vec<std::ops::Range<usize>> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut line_start = 0;
    for line in text.split('\n') {
        let mut row_start = line_start;
        let mut row_columns = 0;
        let mut follows_whitespace = true;
        for (offset, cluster) in line.grapheme_indices(true) {
            let at = line_start + offset;
            let is_whitespace = cluster.chars().next().is_some_and(char::is_whitespace);
            if !is_whitespace && follows_whitespace && row_columns > 0 {
                let word_columns = line[offset..]
                    .split(char::is_whitespace)
                    .next()
                    .map_or(0, |word| Span::raw(word).width());
                if row_columns + word_columns > width {
                    rows.push(row_start..at);
                    row_start = at;
                    row_columns = 0;
                }
            }
            let columns = Span::raw(cluster).width();
            if row_columns > 0 && row_columns + columns > width {
                rows.push(row_start..at);
                row_start = at;
                row_columns = 0;
            }
            row_columns += columns;
            follows_whitespace = is_whitespace;
        }
        rows.push(row_start..line_start + line.len());
        line_start += line.len() + 1;
    }
    rows
}

pub fn parse_rfc3339(timestamp: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

pub fn time_ago(date_str: &str) -> String {
    if let Ok(parsed_time) = date_str.parse::<DateTime<Utc>>() {
        let now = Utc::now();
        let duration = now.signed_duration_since(parsed_time);

        let days = duration.num_days();
        if days > 0 {
            if days == 1 {
                return "1 day ago".to_string();
            }
            return format!("{days} days ago");
        }

        let hours = duration.num_hours();
        if hours > 0 {
            if hours == 1 {
                return "1 hr ago".to_string();
            }
            return format!("{hours} hrs ago");
        }

        let minutes = duration.num_minutes();
        if minutes > 0 {
            if minutes == 1 {
                return "1 min ago".to_string();
            }
            return format!("{minutes} mins ago");
        }

        "just now".to_string()
    } else {
        date_str.to_string()
    }
}

/// How long before `now` an RFC 3339 `timestamp` was, in the shortest unit
/// that is at least one: `5m`, `2h`, `3d`, `2w`, `4mo`, `1y`. Empty for text
/// that is no timestamp, and `now` for one in the last minute or the future.
pub fn compact_age(timestamp: &str, now: DateTime<Utc>) -> String {
    const DAYS_PER_WEEK: i64 = 7;
    const DAYS_PER_MONTH: i64 = 30;
    const DAYS_PER_YEAR: i64 = 365;
    let Some(then) = parse_rfc3339(timestamp) else {
        return String::new();
    };
    let elapsed = now.signed_duration_since(then);
    let days = elapsed.num_days();
    if days >= DAYS_PER_YEAR {
        format!("{}y", days / DAYS_PER_YEAR)
    } else if days >= DAYS_PER_MONTH {
        format!("{}mo", days / DAYS_PER_MONTH)
    } else if days >= DAYS_PER_WEEK {
        format!("{}w", days / DAYS_PER_WEEK)
    } else if days >= 1 {
        format!("{days}d")
    } else if elapsed.num_hours() >= 1 {
        format!("{}h", elapsed.num_hours())
    } else if elapsed.num_minutes() >= 1 {
        format!("{}m", elapsed.num_minutes())
    } else {
        "now".to_string()
    }
}

/// How long a command ran: `850ms`, `2.4s`, `3m 05s`.
pub fn format_elapsed(duration: std::time::Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1000 {
        return format!("{millis}ms");
    }
    let seconds = duration.as_secs();
    if seconds < 60 {
        return format!("{:.1}s", duration.as_secs_f64());
    }
    format!("{}m {:02}s", seconds / 60, seconds % 60)
}

pub fn format_ref(r#ref: &str) -> String {
    if let Some(pr_id) = r#ref
        .strip_prefix("refs/pull/")
        .and_then(|s| s.strip_suffix("/merge"))
    {
        format!("PR #{pr_id}")
    } else if let Some(pr_id) = r#ref
        .strip_prefix("refs/pull/")
        .and_then(|s| s.strip_suffix("/head"))
    {
        format!("PR #{pr_id}")
    } else if let Some(pr_id) = r#ref
        .strip_prefix("refs/pull/")
        .and_then(|s| s.split('/').next())
    {
        format!("PR #{pr_id}")
    } else if let Some(mr_id) = r#ref
        .strip_prefix("refs/merge-requests/")
        .and_then(|s| s.strip_suffix("/merge"))
    {
        format!("MR !{mr_id}")
    } else if let Some(mr_id) = r#ref
        .strip_prefix("refs/merge-requests/")
        .and_then(|s| s.split('/').next())
    {
        format!("MR !{mr_id}")
    } else if let Some(branch) = r#ref.strip_prefix("refs/heads/") {
        branch.to_string()
    } else if let Some(tag) = r#ref.strip_prefix("refs/tags/") {
        tag.to_string()
    } else {
        r#ref.to_string()
    }
}

fn extract_quotes(s: &str) -> String {
    let s = s.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
            return inner.trim().to_string();
        }
    }
    s.to_string()
}

/// Extracts a status prefix (like Draft:, Resolve:, WIP:) from a Merge Request title.
/// Returns a tuple of (ExtractedPrefix, CleanedTitle).
pub fn parse_mr_title_prefix(title: &str) -> (String, String) {
    let title_trimmed = title.trim();
    let prefixes = [
        "draft:",
        "wip:",
        "resolve:",
        "resolves:",
        "[draft]",
        "[wip]",
        "[resolve]",
        "draft ",
        "wip ",
        "resolve ",
        "resolves ",
    ];

    let title_lower = title_trimmed.to_lowercase();
    for p in prefixes {
        if title_lower.starts_with(p) {
            let prefix_len = p.len();
            let mut prefix = title_trimmed[..prefix_len].trim().to_string();
            prefix = prefix
                .trim_end_matches(':')
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_string();
            let remaining = title_trimmed[prefix_len..].trim();
            return (prefix, extract_quotes(remaining));
        }
    }

    (String::new(), extract_quotes(title_trimmed))
}

/// Text from GitLab/GitHub (titles, descriptions, comments, job names) is
/// authored by third parties. Returns it unchanged when it holds no control
/// characters, so the common case costs one scan and no allocation.
pub fn sanitize_untrusted(s: &str) -> Cow<'_, str> {
    if s.chars().any(is_stripped_control) {
        Cow::Owned(strip_ansi_escapes(s))
    } else {
        Cow::Borrowed(s)
    }
}

/// Text a user edits, as drawn: escape sequences removed, and tabs and
/// carriage returns shown as one space so byte offsets past them do not move.
pub fn displayable(text: &str) -> String {
    sanitize_untrusted(text).replace(['\t', '\r'], " ")
}

/// Removes ECMA-48 escape sequences (CSI, OSC, DCS/SOS/PM/APC strings and
/// short escapes, in 7-bit `ESC x` and 8-bit C1 form) and every remaining
/// control character except `\n`, `\r` and `\t`.
pub fn strip_ansi_escapes(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let introducer = match c {
            '\u{1b}' => skip_escape_prefix(&mut chars),
            // C1 controls are the 8-bit spelling of `ESC` + (byte - 0x40).
            '\u{80}'..='\u{9f}' => char::from_u32(c as u32 - 0x40),
            _ if is_stripped_control(c) => None,
            _ => {
                result.push(c);
                continue;
            }
        };
        match introducer {
            Some('[') => skip_csi_body(&mut chars),
            Some(']' | 'P' | 'X' | '^' | '_') => skip_control_string(&mut chars),
            _ => {}
        }
    }
    result
}

fn is_stripped_control(c: char) -> bool {
    c.is_control() && !matches!(c, '\n' | '\r' | '\t')
}

/// Consumes what follows an `ESC`: intermediates (0x20–0x2F) and the final
/// byte (0x30–0x7E). Returns the final byte when it introduces a C1 control
/// (0x40–0x5F) whose body still needs skipping.
fn skip_escape_prefix(chars: &mut Peekable<Chars<'_>>) -> Option<char> {
    while chars
        .next_if(|c| ('\u{20}'..='\u{2f}').contains(c))
        .is_some()
    {}
    let last = chars.next_if(|c| ('\u{30}'..='\u{7e}').contains(c))?;
    ('\u{40}'..='\u{5f}').contains(&last).then_some(last)
}

/// Parameters and intermediates span 0x20–0x3F, the final byte 0x40–0x7E.
/// Any other character ends the sequence and is kept, so a stray `ESC[`
/// cannot swallow the text after it.
fn skip_csi_body(chars: &mut Peekable<Chars<'_>>) {
    while chars
        .next_if(|c| ('\u{20}'..='\u{3f}').contains(c))
        .is_some()
    {}
    chars.next_if(|c| ('\u{40}'..='\u{7e}').contains(c));
}

/// Strings end at BEL or ST (`ESC \` / U+009C). An unterminated one stops at
/// the line break so the rest of the text stays readable.
fn skip_control_string(chars: &mut Peekable<Chars<'_>>) {
    while let Some(c) = chars.next_if(|&c| c != '\n') {
        match c {
            '\u{07}' | '\u{9c}' => return,
            '\u{1b}' if chars.next_if_eq(&'\\').is_some() => return,
            _ => {}
        }
    }
}

pub fn parse_ansi_trace(trace: &str, theme: &crate::config::Theme) -> Vec<Line<'static>> {
    trace
        .lines()
        .map(|raw_line| {
            let TraceLine {
                gl_ts,
                gh_prefix,
                content,
            } = TraceLine::split(raw_line);

            let content_spans = if content.contains('\x1b') {
                parse_ansi_line(content, theme)
            } else {
                format_plain_line(content, theme)
            };

            let mut spans: Vec<Span<'static>> = Vec::new();
            if let Some(ts) = gl_ts {
                spans.push(Span::styled(
                    format!("{ts} "),
                    Style::default()
                        .fg(theme.text_muted)
                        .add_modifier(Modifier::ITALIC),
                ));
            }
            if let Some(p) = gh_prefix {
                spans.push(Span::styled(
                    p.to_string(),
                    Style::default().fg(theme.text_muted),
                ));
            }
            spans.extend(content_spans);
            Line::from(spans)
        })
        .collect()
}

/// A job log line apart from what the runner or `gh` put before it.
struct TraceLine<'a> {
    gl_ts: Option<&'a str>,
    gh_prefix: Option<&'a str>,
    content: &'a str,
}

impl<'a> TraceLine<'a> {
    fn split(line: &'a str) -> Self {
        let (gl_ts, line) = strip_gl_ts(line);
        let line = strip_section_marker(line);
        let (gh_prefix, content) = split_gh_prefix(line);
        Self {
            gl_ts,
            gh_prefix,
            content,
        }
    }
}

/// What the job printed on `line`, without the GitLab Runner timestamp, the
/// GitLab section markers (and the escape sequences in front of them) or the
/// `<job>\t<step>\t` prefix `gh run view --log` adds.
pub fn trace_line_content(line: &str) -> &str {
    TraceLine::split(line).content
}

/// Strips the `gh run view --log` prefix `<job_name>\t<step_name>\t`. `gh`
/// always follows it with the line's timestamp (on a job's first line after a
/// byte order mark), which keeps tab-separated output such as Go's
/// `FAIL\t<pkg>\t0.01s` whole. Returns `(Some(prefix), content)` or
/// `(None, whole_line)`.
fn split_gh_prefix(line: &str) -> (Option<&str>, &str) {
    let Some((second_tab, _)) = line.match_indices('\t').nth(1) else {
        return (None, line);
    };
    let (prefix, content) = line.split_at(second_tab + 1);
    if strip_gh_ts(content.trim_start_matches('\u{feff}'))
        .0
        .is_some()
    {
        (Some(prefix), content)
    } else {
        (None, line)
    }
}

fn parse_ansi_line(line: &str, theme: &crate::config::Theme) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut current_style = Style::default().fg(theme.text_normal);
    let mut current_text = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\u{1b}' && i + 1 < chars.len() && chars[i + 1] == '[' {
            if !current_text.is_empty() {
                spans.push(Span::styled(
                    std::mem::take(&mut current_text),
                    current_style,
                ));
            }
            i += 2;
            let mut params = Vec::new();
            let mut num_buf = String::new();
            loop {
                if i >= chars.len() {
                    break;
                }
                let c = chars[i];
                i += 1;
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    if c == 'm' {
                        if !num_buf.is_empty() {
                            params.push(num_buf);
                        }
                        current_style = apply_sgr(&params, current_style, theme);
                    }
                    break;
                }
                match c {
                    ';' => {
                        if !num_buf.is_empty() {
                            params.push(std::mem::take(&mut num_buf));
                        } else {
                            params.push("0".to_string());
                        }
                    }
                    '0'..='9' => {
                        num_buf.push(c);
                    }
                    _ => {
                        num_buf.push(c);
                    }
                }
            }
        } else {
            current_text.push(ch);
            i += 1;
        }
    }
    if !current_text.is_empty() {
        spans.push(Span::styled(current_text, current_style));
    }
    spans
}

fn apply_sgr(params: &[String], current: Style, theme: &crate::config::Theme) -> Style {
    let mut style = current;
    let mut i = 0;
    while i < params.len() {
        let p: u8 = params[i].parse().unwrap_or(0);
        match p {
            0 => {
                style = Style::default().fg(theme.text_normal);
            }
            1 => {
                style = style.add_modifier(Modifier::BOLD);
            }
            3 => {
                style = style.add_modifier(Modifier::ITALIC);
            }
            4 => {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            7 => {
                style = style.add_modifier(Modifier::REVERSED);
            }
            22 => {
                style = style.remove_modifier(Modifier::BOLD);
            }
            23 => {
                style = style.remove_modifier(Modifier::ITALIC);
            }
            24 => {
                style = style.remove_modifier(Modifier::UNDERLINED);
            }
            27 => {
                style = style.remove_modifier(Modifier::REVERSED);
            }
            30..=37 => {
                let c = match p {
                    30 => Color::Black,
                    31 => Color::Red,
                    32 => Color::Green,
                    33 => Color::Yellow,
                    34 => Color::Blue,
                    35 => Color::Magenta,
                    36 => Color::Cyan,
                    37 => Color::Gray,
                    _ => Color::Reset,
                };
                style = style.fg(c);
            }
            38 => {
                i += 1;
                continue;
            }
            39 => {
                style = style.fg(theme.text_normal);
            }
            40..=47 => {
                let c = match p {
                    40 => Color::Black,
                    41 => Color::Red,
                    42 => Color::Green,
                    43 => Color::Yellow,
                    44 => Color::Blue,
                    45 => Color::Magenta,
                    46 => Color::Cyan,
                    47 => Color::Gray,
                    _ => Color::Reset,
                };
                style = style.bg(c);
            }
            48 => {
                i += 1;
                continue;
            }
            49 => {
                style = style.bg(Color::Reset);
            }
            90..=97 => {
                let c = match p {
                    90 => Color::DarkGray,
                    91 => Color::LightRed,
                    92 => Color::LightGreen,
                    93 => Color::LightYellow,
                    94 => Color::LightBlue,
                    95 => Color::LightMagenta,
                    96 => Color::LightCyan,
                    97 => Color::White,
                    _ => Color::Reset,
                };
                style = style.fg(c);
            }
            100..=107 => {
                let c = match p {
                    100 => Color::DarkGray,
                    101 => Color::LightRed,
                    102 => Color::LightGreen,
                    103 => Color::LightYellow,
                    104 => Color::LightBlue,
                    105 => Color::LightMagenta,
                    106 => Color::LightCyan,
                    107 => Color::White,
                    _ => Color::Reset,
                };
                style = style.bg(c);
            }
            _ => {}
        }
        i += 1;
    }
    style
}

fn format_plain_line(line: &str, theme: &crate::config::Theme) -> Vec<Span<'static>> {
    // Strip GitHub Actions timestamp if present: YYYY-MM-DDTHH:MM:SS.fffffffZ
    let (ts, rest) = strip_gh_ts(line);
    let body = rest.trim_start();

    let body_style = classify_line(body, &body.to_lowercase(), theme);

    let mut spans = Vec::new();
    if let Some(timestamp) = ts {
        spans.push(Span::styled(
            timestamp.to_string(),
            Style::default()
                .fg(theme.text_muted)
                .add_modifier(Modifier::ITALIC),
        ));
        if rest.len() > body.len() {
            // space between timestamp and body
            let space_len = rest.len() - body.len();
            spans.push(Span::styled(
                rest[..space_len].to_string(),
                Style::default().fg(theme.text_normal),
            ));
        }
    }
    spans.push(Span::styled(body.to_string(), body_style));
    spans
}

/// Strips a GitLab Runner timestamped-log prefix (`FF_TIMESTAMPS`), which
/// prepends every line with an ISO 8601 timestamp, a space, and a 4-character
/// metadata field: two hex flag digits, a stream indicator (`O` stdout, `E`
/// stderr) and an append flag (`+` when the line continues the previous one, a
/// space otherwise) — e.g. `2024-05-14T11:19:20.000000Z 00O+`.
///
/// Returns `(Some(timestamp), content)`, dropping the metadata field the same
/// way GitLab's own log viewer does, or `(None, original)` when the prefix is
/// absent — which leaves GitHub Actions timestamps to `strip_gh_ts`.
fn strip_gl_ts(line: &str) -> (Option<&str>, &str) {
    let (Some(ts), rest) = strip_gh_ts(line) else {
        return (None, line);
    };
    let meta = rest.as_bytes();
    if meta.len() >= 5
        && meta[0] == b' '
        && meta[1].is_ascii_hexdigit()
        && meta[2].is_ascii_hexdigit()
        && (meta[3] == b'O' || meta[3] == b'E')
        && (meta[4] == b' ' || meta[4] == b'+')
    {
        return (Some(ts), &rest[5..]);
    }
    (None, line)
}

/// Strips the markers GitLab Runner puts where a log section begins or ends:
/// `section_start:<unix ts>:<name>[<options>]` or `section_end:<unix ts>:<name>`,
/// each followed by `\r\x1b[0K`. Several markers can follow one another on a
/// line, and escape sequences such as `\x1b[0K` or `\x1b[0;m` can come before
/// each; those are dropped with the marker. Text and escape sequences after the
/// last marker are kept. A line without a complete marker is returned unchanged.
fn strip_section_marker(line: &str) -> &str {
    let mut rest = line;
    let mut stripped = line;
    while let Some(after) = section_marker_tail(skip_csi_sequences(rest)) {
        rest = after;
        stripped = after;
    }
    stripped
}

/// Skips the CSI escape sequences (`\x1b[` parameters, final byte) at the start
/// of `text`.
fn skip_csi_sequences(mut text: &str) -> &str {
    while let Some(body) = text.strip_prefix("\x1b[") {
        let Some(end) = body.find(|c: char| ('\u{40}'..='\u{7e}').contains(&c)) else {
            break;
        };
        text = &body[end + 1..];
    }
    text
}

/// What follows the complete section marker at the start of `text`, or `None`
/// when `text` does not start with one.
fn section_marker_tail(text: &str) -> Option<&str> {
    let rest = text
        .strip_prefix("section_start:")
        .or_else(|| text.strip_prefix("section_end:"))?;
    let after_ts = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    if after_ts.len() == rest.len() {
        return None;
    }
    let after_colon = after_ts.strip_prefix(':')?;
    let end = after_colon.find('\r')?;
    let (marker, tail) = after_colon.split_at(end);
    if marker.is_empty() || marker.contains(char::is_whitespace) {
        return None;
    }
    tail.strip_prefix("\r\x1b[0K")
}

/// Strips a GitHub Actions timestamp (`YYYY-MM-DDTHH:MM:SS.fffffffZ`) from
/// the start of a line. Returns `(Some(ts), rest)` or `(None, original)`.
fn strip_gh_ts(line: &str) -> (Option<&str>, &str) {
    let bytes = line.as_bytes();
    // Need at least: YYYY-MM-DDTHH:MM:SS (19) + .f (2 more) + Z (1) = 22 minimum
    if bytes.len() >= 22
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'.'
        && bytes[0].is_ascii_digit()
    {
        let mut end = 20;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end < bytes.len() && bytes[end] == b'Z' {
            end += 1;
            return (Some(&line[..end]), &line[end..]);
        }
    }
    (None, line)
}

fn classify_line(line: &str, lower: &str, theme: &crate::config::Theme) -> Style {
    // GitHub Actions section markers (checked first)
    if lower.starts_with("##[group]") {
        return Style::default().fg(theme.blue).add_modifier(Modifier::BOLD);
    }
    if lower.starts_with("##[endgroup]") {
        return Style::default().fg(theme.text_muted);
    }
    if lower.starts_with("##[command]") {
        return Style::default().fg(theme.purple);
    }
    if lower.starts_with("##[debug]") {
        return Style::default().fg(theme.text_muted);
    }
    if lower.starts_with("##[warning]") {
        return Style::default().fg(theme.yellow);
    }
    if lower.starts_with("##[error]") {
        return Style::default().fg(theme.red).add_modifier(Modifier::BOLD);
    }
    if lower.starts_with("##[section]") {
        return Style::default().fg(theme.blue);
    }

    // Error indicators (red bold)
    if lower.contains("error")
        || lower.contains("failed")
        || lower.contains("panic")
        || lower.contains("err!")
        || lower.contains("fail")
        || lower.contains("fatal")
        || lower.contains("aborted")
        || lower.contains("terminated")
        || lower.contains("traceback")
        || lower.contains("exception")
        || lower.contains("unresolved")
        || lower.contains("unstaged")
        || lower.starts_with("error[")
        || lower.starts_with("error:")
        || lower.contains("error code")
        || lower.contains("exit code")
        || lower.contains("exit status")
        || lower.contains("process completed with")
    {
        return Style::default().fg(theme.red).add_modifier(Modifier::BOLD);
    }
    // Rust compiler errors and backtraces
    if lower.starts_with("thread '") && lower.contains("panicked") {
        return Style::default().fg(theme.red).add_modifier(Modifier::BOLD);
    }
    if lower.starts_with("error[") || lower.starts_with("  --> ") {
        return Style::default().fg(theme.red);
    }

    // Warning indicators (yellow)
    if lower.contains("warning")
        || lower.contains("warn")
        || lower.contains("deprecated")
        || lower.contains("notice")
        || lower.starts_with("warning[")
        || lower.starts_with("warning:")
    {
        return Style::default().fg(theme.yellow);
    }

    // Success indicators (green)
    if lower.contains("success")
        || lower.contains("successfully")
        || lower.contains("completed")
        || lower.contains("finished")
        || lower.starts_with("pass")
        || lower.contains(" passed ")
        || lower.starts_with("ok ")
        || lower.starts_with("✓")
        || lower.contains("built")
        || lower.starts_with("--> using cache")
        || lower.starts_with("dependency successfully")
    {
        return Style::default().fg(theme.green);
    }

    // Shell commands (purple bold)
    if line.trim_start().starts_with('$') || line.trim_start().starts_with('>') {
        return Style::default()
            .fg(theme.purple)
            .add_modifier(Modifier::BOLD);
    }
    // GitLab CI section markers
    if lower.contains("section_start") || lower.contains("section_end") {
        return Style::default().fg(theme.blue);
    }

    // Info / informational (blue)
    if lower.contains("info")
        || lower.contains("running")
        || lower.contains("starting")
        || lower.contains("building")
        || lower.contains("compiling")
        || lower.contains("linking")
        || lower.contains("installing")
        || lower.contains("fetching")
        || lower.contains("cloning")
        || lower.contains("checking out")
        || lower.contains("downloading")
        || lower.contains("uploading")
        || lower.contains("pushing")
        || lower.contains("pulling")
        || lower.contains("syncing")
        || lower.contains("processing")
        || lower.contains("generating")
        || lower.contains("resolving")
    {
        return Style::default().fg(theme.blue);
    }

    // Debug / verbose (dim purple)
    if lower.contains("debug")
        || lower.contains("trace")
        || lower.contains("verbose")
        || lower.starts_with("+ ")
        || lower.starts_with("++ ")
    {
        return Style::default().fg(theme.purple);
    }

    // Test output patterns
    if lower.starts_with("not ok") {
        return Style::default().fg(theme.red).add_modifier(Modifier::BOLD);
    }
    if lower.starts_with("ok ") && !lower.contains("not ok") {
        return Style::default().fg(theme.green);
    }

    // Docker patterns
    if lower.starts_with("step ")
        || lower.starts_with("--->")
        || lower.starts_with("successfully tagged")
        || lower.starts_with("successfully built")
    {
        return Style::default().fg(theme.blue);
    }

    // Default
    Style::default().fg(theme.text_normal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_age_picks_the_shortest_unit_of_at_least_one() {
        let now = parse_rfc3339("2026-10-05T12:00:00Z").unwrap();
        let ages: Vec<String> = [
            "2026-10-05T11:59:30Z",
            "2026-10-05T11:55:00Z",
            "2026-10-05T10:00:00Z",
            "2026-10-02T12:00:00Z",
            "2026-09-21T12:00:00Z",
            "2026-07-05T12:00:00Z",
            "2024-10-05T12:00:00Z",
            "2026-10-06T12:00:00Z",
            "yesterday",
        ]
        .iter()
        .map(|timestamp| compact_age(timestamp, now))
        .collect();

        assert_eq!(
            ages,
            ["now", "5m", "2h", "3d", "2w", "3mo", "2y", "now", ""]
        );
    }

    #[test]
    fn truncate_does_not_count_escape_sequences_toward_the_width() {
        let text = format!("\u{1b}[31m{}", "a".repeat(10));
        assert_eq!(truncate(&text, 5), "aaaaa...");
    }

    #[test]
    fn truncate_keeps_text_behind_an_escape_sequence_longer_than_the_width() {
        let text = "\u{1b}]8;;https://example.com/a/long/link/target\u{1b}\\build-and-test";
        assert_eq!(truncate(text, 10), "build-and-...");
    }

    #[test]
    fn truncate_strips_escape_sequences_from_text_that_fits() {
        assert_eq!(truncate("\u{1b}[31mbuild", 10), "build");
    }

    fn wrapped(text: &str, width: usize) -> Vec<&str> {
        wrap_ranges(text, width)
            .into_iter()
            .map(|row| &text[row])
            .collect()
    }

    #[test]
    fn wrap_ranges_keeps_runs_of_spaces_and_moves_a_word_that_does_not_fit() {
        assert_eq!(wrapped("a   b", 10), ["a   b"]);
        assert_eq!(wrapped("one two three", 8), ["one two ", "three"]);
    }

    #[test]
    fn wrap_ranges_ends_a_row_at_each_newline_and_keeps_empty_lines() {
        assert_eq!(wrapped("- a\n\n  - b", 10), ["- a", "", "  - b"]);
        assert_eq!(wrapped("", 10), [""]);
        assert_eq!(wrapped("end\n", 10), ["end", ""]);
    }

    #[test]
    fn wrap_ranges_splits_a_long_multibyte_word_between_characters() {
        assert_eq!(wrapped("ééééé", 2), ["éé", "éé", "é"]);
        assert_eq!(
            wrapped("x https://example.com/a", 8),
            ["x ", "https://", "example.", "com/a"]
        );
    }

    #[test]
    fn wrap_ranges_measures_wide_characters_in_display_columns() {
        assert_eq!(wrapped("日本語", 4), ["日本", "語"]);
        assert_eq!(wrapped("ok 🎉🎉", 5), ["ok ", "🎉🎉"]);
        assert_eq!(wrapped("日本", 1), ["日", "本"]);
    }

    #[test]
    fn wrap_ranges_measures_emoji_sequences_as_one_cluster() {
        // Each "©️" is two columns as drawn, though its characters measure
        // 1 + 0 in isolation, so seven fit a 15-column row, not fifteen.
        let text = "©️".repeat(16);
        let rows = wrapped(&text, 15);
        assert_eq!(rows.concat(), text);
        assert!(rows.iter().all(|row| Span::raw(*row).width() <= 15));
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn wrap_ranges_treats_a_space_with_a_combining_mark_as_whitespace() {
        // The cluster " \u{301}" starts with whitespace, so the word after it
        // is measured at the boundary and moves whole to the next row.
        assert_eq!(wrapped("abcd \u{301}ef", 6), ["abcd \u{301}", "ef"]);
        assert_eq!(wrapped("abc  \u{301}de", 6), ["abc  \u{301}", "de"]);
    }

    #[test]
    fn format_elapsed_switches_units_at_a_second_and_a_minute() {
        use std::time::Duration;
        assert_eq!(format_elapsed(Duration::from_millis(999)), "999ms");
        assert_eq!(format_elapsed(Duration::from_millis(1000)), "1.0s");
        assert_eq!(format_elapsed(Duration::from_millis(2449)), "2.4s");
        assert_eq!(format_elapsed(Duration::from_secs(60)), "1m 00s");
        assert_eq!(format_elapsed(Duration::from_secs(185)), "3m 05s");
    }

    #[test]
    fn test_expand_tabs_indentation() {
        assert_eq!(expand_tabs("no tabs here", 4), "no tabs here");
        assert_eq!(expand_tabs("\tone", 4), "    one");
        assert_eq!(expand_tabs("\t\ttwo", 4), "        two");
        assert_eq!(expand_tabs("\tone", 8), "        one");
        assert_eq!(expand_tabs("", 4), "");
    }

    #[test]
    fn test_expand_tabs_advances_to_the_next_stop() {
        // Not a fixed width per tab: the pad is whatever reaches the next stop.
        assert_eq!(expand_tabs("ab\tc", 4), "ab  c");
        assert_eq!(expand_tabs("abc\td", 4), "abc d");
        assert_eq!(expand_tabs("abcd\te", 4), "abcd    e");
    }

    #[test]
    fn test_expand_tabs_keeps_a_column_grid() {
        // Two lines whose text lands in the same stop keep the same column
        // after a tab, which a fixed number of spaces per tab would not give.
        let a = expand_tabs("ab\tX", 4);
        let b = expand_tabs("abc\tX", 4);
        assert_eq!(a.find('X'), b.find('X'));
    }

    #[test]
    fn test_expand_tabs_treats_zero_width_as_one() {
        // A misconfigured width must not divide by zero or eat the tab.
        assert_eq!(expand_tabs("\tx", 0), " x");
    }

    #[test]
    fn test_expand_tabs_leaves_multibyte_text_intact() {
        assert_eq!(expand_tabs("\tπλ→", 4), "    πλ→");
    }

    #[test]
    fn test_format_ref() {
        assert_eq!(format_ref("refs/merge-requests/123/merge"), "MR !123");
        assert_eq!(format_ref("refs/merge-requests/456/head"), "MR !456");
        assert_eq!(format_ref("refs/pull/789/merge"), "PR #789");
        assert_eq!(format_ref("refs/pull/101/head"), "PR #101");
        assert_eq!(format_ref("refs/heads/feature/login"), "feature/login");
        assert_eq!(format_ref("refs/tags/v1.2.3"), "v1.2.3");
        assert_eq!(format_ref("main"), "main");
    }

    #[test]
    fn test_parse_mr_title_prefix() {
        assert_eq!(
            parse_mr_title_prefix("Draft: Implement user login"),
            ("Draft".to_string(), "Implement user login".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("resolve: fix connection leak"),
            ("resolve".to_string(), "fix connection leak".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("Resolve \"Fix connection leak\""),
            ("Resolve".to_string(), "Fix connection leak".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("Resolve: \"Fix connection leak\""),
            ("Resolve".to_string(), "Fix connection leak".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("Resolve: \"Fix connection leak\" in db"),
            (
                "Resolve".to_string(),
                "\"Fix connection leak\" in db".to_string()
            )
        );
        assert_eq!(
            parse_mr_title_prefix("[WIP] add new routes"),
            ("WIP".to_string(), "add new routes".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("Regular MR title without prefix"),
            (
                "".to_string(),
                "Regular MR title without prefix".to_string()
            )
        );
        assert_eq!(
            parse_mr_title_prefix("\"Title wrapped in quotes\""),
            ("".to_string(), "Title wrapped in quotes".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("Title with 'single quotes' in it"),
            (
                "".to_string(),
                "Title with 'single quotes' in it".to_string()
            )
        );
        assert_eq!(
            parse_mr_title_prefix("Fix \"bug\" in parser"),
            ("".to_string(), "Fix \"bug\" in parser".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("'wrapped in single quotes'"),
            ("".to_string(), "wrapped in single quotes".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("\"  padded  \""),
            ("".to_string(), "padded".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("  \"outer ws\"  "),
            ("".to_string(), "outer ws".to_string())
        );
        assert_eq!(
            parse_mr_title_prefix("\"\""),
            ("".to_string(), "".to_string())
        );
    }

    #[test]
    fn test_strip_ansi_escapes() {
        let input = "\u{1b}[32m[SUCCESS]\u{1b}[0m Job finished successfully";
        assert_eq!(
            strip_ansi_escapes(input),
            "[SUCCESS] Job finished successfully"
        );
    }

    #[test]
    fn test_strip_ansi_escapes_osc_sequences() {
        let input = "\u{1b}]0;title\u{07}clean text\u{1b}]8;;http://example.com\u{1b}\\link\u{1b}]8;;\u{1b}\\";
        assert_eq!(strip_ansi_escapes(input), "clean textlink");
    }

    #[test]
    fn test_strip_ansi_escapes_preserves_non_ascii() {
        let input = "\u{1b}[32m✓\u{1b}[0m src/lib.rs — 3 tests ✔";
        assert_eq!(strip_ansi_escapes(input), "✓ src/lib.rs — 3 tests ✔");
    }

    #[test]
    fn strip_ansi_escapes_removes_c1_and_string_sequences() {
        let input =
            "\u{9b}31mred\u{9b}0m \u{1b}P1$r0m\u{1b}\\dcs \u{1b}_apc\u{07}done \u{1b}(Bcharset";
        assert_eq!(strip_ansi_escapes(input), "red dcs done charset");
    }

    #[test]
    fn strip_ansi_escapes_keeps_text_after_malformed_sequences() {
        assert_eq!(strip_ansi_escapes("a\u{1b}[\nb"), "a\nb");
        assert_eq!(
            strip_ansi_escapes("\u{1b}]8;;unterminated\nnext line"),
            "\nnext line"
        );
    }

    #[test]
    fn strip_ansi_escapes_drops_controls_but_keeps_whitespace() {
        assert_eq!(
            strip_ansi_escapes("a\u{07}b\u{08}c\u{7f}\r\n\td\u{0}"),
            "abc\r\n\td"
        );
    }

    #[test]
    fn sanitize_untrusted_borrows_clean_text() {
        assert!(matches!(
            sanitize_untrusted("plain\r\n\ttitle ✓"),
            Cow::Borrowed("plain\r\n\ttitle ✓")
        ));
        assert_eq!(sanitize_untrusted("\u{1b}[1mbold\u{1b}[0m"), "bold");
    }

    #[test]
    fn test_parse_ansi_line_preserves_non_ascii() {
        let theme = crate::config::Theme::default();
        let spans = parse_ansi_line("\u{1b}[32m✓\u{1b}[0m tests passed — é 日本", &theme);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "✓ tests passed — é 日本");
    }

    #[test]
    fn test_strip_gl_ts_drops_metadata_field() {
        assert_eq!(
            strip_gl_ts("2024-05-14T11:19:20.000000Z 00O Preparing docker"),
            (Some("2024-05-14T11:19:20.000000Z"), "Preparing docker")
        );
        assert_eq!(
            strip_gl_ts("2024-05-14T11:19:20.000000Z 01E error: boom"),
            (Some("2024-05-14T11:19:20.000000Z"), "error: boom")
        );
        // `+` marks a line continuing the previous one
        assert_eq!(
            strip_gl_ts("2024-05-14T11:19:20.000000Z 00O+environment..."),
            (Some("2024-05-14T11:19:20.000000Z"), "environment...")
        );
    }

    #[test]
    fn test_strip_gl_ts_leaves_other_lines_untouched() {
        // GitHub Actions: same timestamp shape, no GitLab metadata field
        let gh = "2024-05-14T11:19:20.0000000Z Run actions/checkout@v4";
        assert_eq!(strip_gl_ts(gh), (None, gh));
        let plain = "$ cargo test";
        assert_eq!(strip_gl_ts(plain), (None, plain));
    }

    #[test]
    fn test_parse_ansi_trace_strips_gitlab_prefix() {
        let theme = crate::config::Theme::default();
        let trace =
            "2026-08-18T16:54:49.475670Z 01O \u{1b}[32m✓\u{1b}[0m src/foo.test.ts (19 tests)";
        let lines = parse_ansi_trace(trace, &theme);
        let text: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            text,
            "2026-08-18T16:54:49.475670Z ✓ src/foo.test.ts (19 tests)"
        );
    }

    fn rendered_trace_text(trace: &str) -> Vec<String> {
        let theme = crate::config::Theme::default();
        parse_ansi_trace(trace, &theme)
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn parse_ansi_trace_hides_gitlab_section_markers_and_keeps_the_text_after_them() {
        let trace = concat!(
            "section_start:1715685560:build_script\r\u{1b}[0K\u{1b}[36;1m$ cargo build\u{1b}[0m\n",
            "section_start:1715685561:prepare_executor[collapsed=true]\r\u{1b}[0K\u{1b}[0K\u{1b}[36;1mPreparing the executor\u{1b}[0m\n",
            "section_end:1715685562:build_script\r\u{1b}[0K\n",
            "section_end:1715685563:prepare_executor\r\u{1b}[0KJob succeeded",
        );
        assert_eq!(
            rendered_trace_text(trace),
            [
                "$ cargo build",
                "Preparing the executor",
                "",
                "Job succeeded"
            ]
        );
    }

    #[test]
    fn parse_ansi_trace_hides_a_gitlab_section_marker_after_the_runner_timestamp() {
        let trace = "2026-08-18T16:54:49.475670Z 00O section_start:1715685560:build_script\r\u{1b}[0K\u{1b}[36;1m$ cargo build\u{1b}[0m";
        assert_eq!(
            rendered_trace_text(trace),
            ["2026-08-18T16:54:49.475670Z $ cargo build"]
        );
    }

    #[test]
    fn trace_line_content_leaves_out_gitlab_section_markers() {
        for line in [
            "section_start:1715685560:build_script\r\u{1b}[0K\u{1b}[36;1m$ cargo build\u{1b}[0m",
            "section_start:1715685560:build_script[collapsed=true]\r\u{1b}[0K\u{1b}[36;1m$ cargo build\u{1b}[0m",
            "2026-08-18T16:54:49.475670Z 00O section_start:1715685560:build_script\r\u{1b}[0K\u{1b}[36;1m$ cargo build\u{1b}[0m",
        ] {
            let content = trace_line_content(line);
            assert!(
                !content.contains("section_start") && !content.contains('\r'),
                "{line:?} -> {content:?}"
            );
            assert!(
                content.ends_with("$ cargo build\u{1b}[0m"),
                "{line:?} -> {content:?}"
            );
        }
        for line in [
            "section_end:1715685562:build_script\r\u{1b}[0K",
            "2026-08-18T16:54:49.475670Z 00O section_end:1715685562:build_script\r\u{1b}[0K",
        ] {
            let content = trace_line_content(line);
            assert!(
                !content.contains("section_end") && !content.contains('\r'),
                "{line:?} -> {content:?}"
            );
        }
    }

    #[test]
    fn parse_ansi_trace_hides_every_gitlab_section_marker_chained_on_one_line() {
        let trace = concat!(
            "section_end:1506004957:prepare_script\r\u{1b}[0Ksection_start:1506004957:get_sources\r\u{1b}[0K\u{1b}[32;1mCloning repository...\u{1b}[0;m\n",
            "section_end:1506004958:get_sources\r\u{1b}[0Ksection_start:1506004958:restore_cache\r\u{1b}[0Ksection_end:1506004958:restore_cache\r\u{1b}[0Ksection_start:1506004958:step_script\r\u{1b}[0Krunning",
        );
        assert_eq!(
            rendered_trace_text(trace),
            ["Cloning repository...", "running"]
        );
    }

    #[test]
    fn parse_ansi_trace_hides_a_gitlab_section_marker_after_an_erase_line_sequence() {
        let trace = "\u{1b}[0Ksection_start:1715685560:my_section\r\u{1b}[0K\u{1b}[36;1mHeader\u{1b}[0m\n\u{1b}[0Ksection_end:1715685562:my_section\r\u{1b}[0K\n";
        assert_eq!(rendered_trace_text(trace), ["Header", ""]);
    }

    #[test]
    fn parse_ansi_trace_hides_a_gitlab_section_marker_after_a_reset_sequence() {
        let trace = "\u{1b}[0;msection_start:1506004957:prepare_executor\r\u{1b}[0K\u{1b}[0;m\u{1b}[36;1mPreparing the executor\u{1b}[0;m";
        assert_eq!(rendered_trace_text(trace), ["Preparing the executor"]);
    }

    #[test]
    fn trace_line_content_leaves_out_chained_and_escape_prefixed_gitlab_section_markers() {
        for line in [
            "section_end:1506004957:a\r\u{1b}[0Ksection_start:1506004957:b\r\u{1b}[0Ktext",
            "\u{1b}[0Ksection_start:1506004957:b\r\u{1b}[0Ktext",
            "\u{1b}[0;msection_start:1506004957:b\r\u{1b}[0Ktext",
            "2026-08-18T16:54:49.475670Z 00O \u{1b}[0Ksection_end:1506004957:a\r\u{1b}[0Ksection_start:1506004957:b\r\u{1b}[0Ktext",
        ] {
            assert_eq!(trace_line_content(line), "text", "{line:?}");
        }
    }

    #[test]
    fn trace_line_content_drops_the_runner_and_gh_prefixes() {
        assert_eq!(
            trace_line_content(
                "build\tUpload logs on failure\t2024-05-14T11:19:20.0000000Z Uploading"
            ),
            "2024-05-14T11:19:20.0000000Z Uploading"
        );
        assert_eq!(
            trace_line_content("build\tSet up job\t\u{feff}2024-05-14T11:19:20.0000000Z Runner"),
            "\u{feff}2024-05-14T11:19:20.0000000Z Runner"
        );
        assert_eq!(
            trace_line_content("2024-05-14T11:19:20.000000Z 01E error: boom"),
            "error: boom"
        );
    }

    #[test]
    fn trace_line_content_keeps_tab_separated_output_whole() {
        let go = "FAIL\texample.com/pkg\t0.012s";
        assert_eq!(trace_line_content(go), go);
        assert_eq!(
            trace_line_content(&format!("2024-05-14T11:19:20.000000Z 00O {go}")),
            go
        );
    }
}
