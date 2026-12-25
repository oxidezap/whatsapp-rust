//! Link previews generated through the primary phone (`GENERATE_LINK_PREVIEW`).
//!
//! The primary fetches the URL and answers over PDO, exactly as it does for
//! WA Web. Nothing here fetches anything itself, and nothing runs unless a
//! caller asks: pending asks and the cache live in a lazy cell the client
//! builds on first use, and the dispatch branch that completes a pending
//! ask only forwards the raw response into it.
//!
//! A pending ask is single-use. It is registered under its stanza ID before
//! the request goes out, answers only the waiters attached to it, and is
//! dropped when it is answered, when its owner fails to send, or when its
//! last waiter times out. Asks from a previous account or connection
//! generation never answer a later one.

use crate::client::Client;
use log::debug;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wa::message::peer_data_operation_request_response_message::peer_data_operation_result::LinkPreviewResponse as PdoLinkPreviewResponse;
use wacore::stats::HeapSize;
use wacore::types::link_preview::{
    FetchOptions, HqThumbnail, LinkPreview, LinkPreviewError, LinkPreviewGenerator,
};
use waproto::whatsapp as wa;

const MAX_PENDING_LINK_PREVIEWS: usize = 32;
const LINK_PREVIEW_CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_LINK_PREVIEW_CACHE_BYTES: usize = 4 * 1024 * 1024;
const MAX_LINK_PREVIEW_CACHE_ENTRIES: usize = 128;
const SETTINGS_BACKFILL_RETRY_COOLDOWN: Duration = Duration::from_secs(60);
const DEFAULT_LINK_PREVIEW_TIMEOUT_SECS: i64 = 7;
const MAX_LINK_PREVIEW_TIMEOUT_SECS: i64 = 30;

/// Per-call knobs for [`Client::generate_link_preview`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct LinkPreviewOptions {
    /// How long to wait for the primary. `None` reads the
    /// `link_preview_wait_time` AB prop (7s by default).
    pub timeout: Option<Duration>,
    /// Ask the primary for an HQ thumbnail as well as the small one.
    pub include_hq_thumbnail: bool,
    /// When the primary cannot answer, degrade to a minimal preview built
    /// from the URL alone instead of returning an error. A turned-off
    /// account setting is not a failure of the primary, so it never
    /// produces even a minimal preview.
    pub minimal_fallback: bool,
}

impl Default for LinkPreviewOptions {
    fn default() -> Self {
        Self {
            timeout: None,
            include_hq_thumbnail: true,
            minimal_fallback: false,
        }
    }
}

impl From<crate::client::ClientError> for LinkPreviewError {
    fn from(error: crate::client::ClientError) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<crate::send::SendError> for LinkPreviewError {
    fn from(error: crate::send::SendError) -> Self {
        Self::Failed(error.to_string())
    }
}

/// The smallest preview that still renders as a link card: the domain as
/// the title and the URL as the description. This is the whole fallback,
/// matching what WA Web attaches when generation fails.
fn minimal_link_preview(url: &str) -> LinkPreview {
    LinkPreview::builder()
        .url(url.to_string())
        .title(link_domain(url))
        .description(url.to_string())
        .build()
}

/// Byte ranges of `text` a link preview must not be generated for: code
/// spans and fences, and spoiler spans. A URL mentioned inside any of
/// these is quoted or hidden text, not a link the sender shared.
fn preview_excluded_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"```") {
            let content_start = i + 3;
            let end = text[content_start..]
                .find("```")
                .map_or(text.len(), |rel| content_start + rel + 3);
            spans.push((i, end));
            i = end;
        } else if bytes[i] == b'`' {
            match text[i + 1..].find('`') {
                Some(rel) => {
                    let end = i + 1 + rel + 1;
                    spans.push((i, end));
                    i = end;
                }
                // An unmatched delimiter is literal text. Stopping here
                // would leave later spans unscanned and expose whatever
                // they were hiding.
                None => i += 1,
            }
        } else if bytes[i..].starts_with(b"||") {
            match text[i + 2..].find("||") {
                Some(rel) => {
                    let end = i + 2 + rel + 2;
                    spans.push((i, end));
                    i = end;
                }
                None => i += 2,
            }
        } else {
            i += 1;
        }
    }
    spans
}

/// Whether the ASCII marker at byte `opener` unambiguously opens a span.
/// Allowlist only. Start of text, Unicode whitespace, and the opening
/// delimiters this tokenizer already knows (`(`, `[`, `{`, `<`, `"`, `'`)
/// qualify. Everything else stays literal, including letters, combining
/// marks, digits, `/`, `\`, `%`, adjacent markers, and other separators.
/// Nested marker runs are left intact too. This is deliberately narrower
/// than the full formatting grammar.
fn formatting_marker_opens_span(text: &str, opener: usize) -> bool {
    if opener == 0 {
        return true;
    }
    // `opener` is ASCII, so slicing before it ends on a char boundary and
    // `next_back` reads only the one char there, whatever its width.
    let Some(before) = text[..opener].chars().next_back() else {
        return false;
    };
    before.is_whitespace() || matches!(before, '(' | '[' | '{' | '<' | '"' | '\'')
}

/// The first scheme in the bracketed group opening at byte `opener`,
/// searching no further than byte `limit`, classified as standalone
/// (2), a glued address (1), or other query text such as an assignment
/// value (0), with where its segment ends. Only the segment up to the
/// group's closing bracket, whitespace or a delimiter is scanned, so
/// repeated `](` pairs cannot make the lookahead quadratic: each
/// lookahead covers a segment the token scan then traverses once.
fn group_segment_scheme(text: &str, opener: usize, limit: usize) -> (u8, usize) {
    let bytes = text.as_bytes();
    let opener_kind = match bytes[opener] {
        b'(' => 0,
        b'[' => 1,
        _ => 2,
    };
    let mut depths = [0usize; 3];
    depths[opener_kind] = 1;
    let mut scheme_kind = 0u8;
    let mut seen_scheme = false;
    let mut query_marker_depth = None::<usize>;
    for (offset, c) in text[opener + 1..limit].char_indices() {
        let i = opener + 1 + offset;
        if !seen_scheme {
            let rest = &bytes[i..limit];
            if rest
                .get(.."https://".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"https://"))
                || rest
                    .get(.."http://".len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"http://"))
            {
                let prev = bytes[i - 1];
                scheme_kind = if query_marker_depth.is_some() {
                    0
                } else if matches!(prev, b':' | b';') {
                    3
                } else if prev.is_ascii_alphanumeric() || prev == b'+' {
                    1
                } else {
                    2
                };
                if scheme_kind == 2 {
                    return (scheme_kind, i);
                }
                seen_scheme = true;
            }
        }
        if !seen_scheme && matches!(c, '=' | '?' | '#' | '&') {
            let depth = depths.iter().sum();
            query_marker_depth = Some(query_marker_depth.map_or(depth, |d| d.min(depth)));
        }
        match c {
            '(' => depths[0] += 1,
            '[' => depths[1] += 1,
            '{' => depths[2] += 1,
            ')' | ']' | '}' => {
                let kind = match c {
                    ')' => 0,
                    ']' => 1,
                    _ => 2,
                };
                if depths[kind] == 0 {
                    return (scheme_kind, i);
                }
                depths[kind] -= 1;
                if depths[opener_kind] == 0 {
                    return (scheme_kind, i);
                }
            }
            _ if c.is_whitespace()
                || c.is_control()
                || matches!(c, '<' | '>' | '"' | '\'' | '`') =>
            {
                return (scheme_kind, i);
            }
            _ => {}
        }
        if query_marker_depth.is_some_and(|depth| depths.iter().sum::<usize>() < depth) {
            query_marker_depth = None;
        }
    }
    (scheme_kind, limit)
}

/// How the bracketed group opening at byte `opener` separates a link
/// from a rejected token ending right before it: not at all (0), the
/// token ends before the group (1), or the token ends after the group
/// (2), with where the first group segment ends. A group holding a
/// standalone link (`(https://b)`, `(path/https://b)`) separates
/// before it. A chain of glued-address or other groups separates only
/// when it reaches a standalone link group or a bare link without a
/// query continuation, as in `](shttp://b)(https://c)`; inside a
/// query, as in `?q=:)(shttp://b)&docs=...`, it is query text. A
/// transparent first group ends the token after it so its own scheme
/// is not rescanned, and only when its closer matches its opener.
fn group_closer_end(
    text: &str,
    opener: usize,
    limit: usize,
    cache: &mut HashMap<(usize, usize), usize>,
) -> usize {
    if let Some(end) = cache.get(&(opener, limit)) {
        return *end;
    }
    let bytes = text.as_bytes();
    let opener_kind = match bytes[opener] {
        b'(' => 0,
        b'[' => 1,
        _ => 2,
    };
    let mut stacks: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    stacks[opener_kind].push(opener);
    for (offset, c) in text[opener + 1..limit].char_indices() {
        let i = opener + 1 + offset;
        match c {
            '(' => stacks[0].push(i),
            '[' => stacks[1].push(i),
            '{' => stacks[2].push(i),
            ')' | ']' | '}' => {
                let kind = match c {
                    ')' => 0,
                    ']' => 1,
                    _ => 2,
                };
                if let Some(open_pos) = stacks[kind].pop() {
                    cache.insert((open_pos, limit), i);
                    if open_pos == opener {
                        return i;
                    }
                }
            }
            _ if c.is_whitespace()
                || c.is_control()
                || matches!(c, '<' | '>' | '"' | '\'' | '`') =>
            {
                cache.insert((opener, limit), i);
                return i;
            }
            _ => {}
        }
    }
    cache.insert((opener, limit), limit);
    limit
}

fn continuation_after_group_chain(
    text: &str,
    mut end: usize,
    limit: usize,
    closer_cache: &mut HashMap<(usize, usize), usize>,
) -> bool {
    let bytes = text.as_bytes();
    loop {
        if end + 1 >= limit {
            return false;
        }
        let Some(next) = bytes.get(end + 1) else {
            return false;
        };
        if matches!(next, b'&' | b'?' | b'#' | b'=' | b'/') {
            return true;
        }
        if *next == b';' {
            return text[end + 2..]
                .chars()
                .next()
                .is_some_and(|next| !next.is_whitespace() && !next.is_control());
        }
        if !matches!(next, b'(' | b'[' | b'{') {
            return false;
        }
        let (kind, segment_end) = group_segment_scheme(text, end + 1, limit);
        let group_end = if segment_end < limit
            && matches!(
                (bytes[end + 1], bytes[segment_end]),
                (b'(', b')') | (b'[', b']') | (b'{', b'}')
            ) {
            segment_end
        } else {
            group_closer_end(text, end + 1, limit, closer_cache)
        };
        let matching_closer = group_end < limit
            && matches!(
                (bytes[end + 1], bytes[group_end]),
                (b'(', b')') | (b'[', b']') | (b'{', b'}')
            );
        if kind == 2 || kind == 3 || !matching_closer {
            return false;
        }
        end = group_end;
    }
}

struct GroupCaches {
    group: HashMap<(usize, bool, bool, bool), (u8, usize)>,
    closer: HashMap<(usize, usize), usize>,
}

fn bracket_group_separates_link(
    text: &str,
    opener: usize,
    limit: usize,
    token_query: bool,
    token_fragment: bool,
    candidate: bool,
    caches: &mut GroupCaches,
) -> (u8, usize) {
    let GroupCaches {
        group: cache,
        closer: closer_cache,
    } = caches;
    if let Some(result) = cache.get(&(opener, token_query, token_fragment, candidate)) {
        return *result;
    }
    let bytes = text.as_bytes();
    let mut current = opener;
    let mut first_kind = 0u8;
    let mut first_end = opener;
    let mut first = true;
    let mut chain_transparent = false;
    // Every group visited by this chain scan gets its own cached
    // result below, so later rejected schemes inside the chain do not
    // rescan the remaining groups.
    let mut visited = Vec::new();
    let result = loop {
        let (kind, end) = group_segment_scheme(text, current, limit);
        visited.push((current, kind, end));
        if first {
            first_kind = kind;
            first_end = end;
            first = false;
            if kind == 2 {
                break if candidate
                    && (token_query || token_fragment)
                    && continuation_after_group_chain(
                        text,
                        group_closer_end(text, current, limit, closer_cache),
                        limit,
                        closer_cache,
                    ) {
                    (0, end)
                } else {
                    (1, end)
                };
            }
            if kind == 3 {
                let continuation = (end < limit
                    && matches!(
                        (bytes[current], bytes[end]),
                        (b'(', b')') | (b'[', b']') | (b'{', b'}')
                    )
                    && (bytes.get(end + 1).is_some_and(|b| {
                        matches!(b, b'&' | b'?' | b'#' | b'=' | b'/')
                            || (*b == b';'
                                && text[end + 2..].chars().next().is_some_and(|next| {
                                    !next.is_whitespace() && !next.is_control()
                                }))
                    })
                        || continuation_after_group_chain(text, end, limit, closer_cache)))
                    || text[end..group_closer_end(text, current, limit, closer_cache)]
                        .chars()
                        .take_while(|c| !c.is_whitespace() && !c.is_control())
                        .any(|c| matches!(c, '&' | '?' | '#' | '=' | '/'));
                break if continuation && (token_query || token_fragment) {
                    (0, end)
                } else {
                    (1, end)
                };
            }
        } else {
            if kind == 2 {
                break if candidate
                    && (token_query || token_fragment)
                    && continuation_after_group_chain(
                        text,
                        group_closer_end(text, current, limit, closer_cache),
                        limit,
                        closer_cache,
                    ) {
                    (0, first_end)
                } else {
                    (if first_kind == 1 { 1 } else { 2 }, first_end)
                };
            }
            if kind == 3 {
                let continuation = (end < limit
                    && matches!(
                        (bytes[current], bytes[end]),
                        (b'(', b')') | (b'[', b']') | (b'{', b'}')
                    )
                    && (bytes.get(end + 1).is_some_and(|b| {
                        matches!(b, b'&' | b'?' | b'#' | b'=' | b'/')
                            || (*b == b';'
                                && text[end + 2..].chars().next().is_some_and(|next| {
                                    !next.is_whitespace() && !next.is_control()
                                }))
                    })
                        || continuation_after_group_chain(text, end, limit, closer_cache)))
                    || text[end..group_closer_end(text, current, limit, closer_cache)]
                        .chars()
                        .take_while(|c| !c.is_whitespace() && !c.is_control())
                        .any(|c| matches!(c, '&' | '?' | '#' | '=' | '/'));
                break if continuation && (token_query || token_fragment) {
                    (0, first_end)
                } else {
                    (if first_kind == 1 { 1 } else { 2 }, first_end)
                };
            }
            if kind == 0 {
                chain_transparent = true;
            }
        }
        let matching_closer = end < limit
            && matches!(
                (bytes[current], bytes[end]),
                (b'(', b')') | (b'[', b']') | (b'{', b'}')
            );
        if !matching_closer {
            break (0, first_end);
        }
        let mut next = end + 1;
        while next < limit && matches!(bytes[next], b',' | b';' | b':' | b'.' | b'!') {
            next += 1;
        }
        if next >= limit {
            break (0, first_end);
        }
        let rest = &bytes[next..limit];
        let bare_scheme = rest
            .get(.."https://".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"https://"))
            || rest
                .get(.."http://".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"http://"));
        if bare_scheme {
            if candidate && (token_query || token_fragment) {
                let mut bare_depths = [0usize; 3];
                let mut bare_continues = false;
                for (offset, c) in text[next..limit].char_indices() {
                    match c {
                        '[' if text[next..next + offset].ends_with("://") => {
                            bare_depths[1] += 1;
                        }
                        '(' | '[' | '{' => break,
                        ')' | ']' | '}' => {
                            let kind = match c {
                                ')' => 0,
                                ']' => 1,
                                _ => 2,
                            };
                            if bare_depths[kind] == 0 {
                                break;
                            }
                            bare_depths[kind] -= 1;
                        }
                        '&' if bare_depths == [0; 3] => {
                            bare_continues = true;
                            break;
                        }
                        '?' | '#' | ',' | ';' if bare_depths == [0; 3] => break,
                        _ if c.is_whitespace()
                            || c.is_control()
                            || matches!(c, '<' | '>' | '"' | '\'') =>
                        {
                            break;
                        }
                        _ => {}
                    }
                }
                if bare_continues {
                    break (0, first_end);
                }
                break (if first_kind == 1 { 1 } else { 2 }, first_end);
            }
            if (token_query || token_fragment) && (first_kind == 0 || chain_transparent) {
                break (0, first_end);
            }
            break (if first_kind == 1 { 1 } else { 2 }, first_end);
        }
        if !matches!(bytes[next], b'(' | b'[' | b'{') {
            break (0, first_end);
        }
        current = next;
    };
    for (visited_opener, visited_kind, visited_end) in visited {
        let action = if result.0 == 0 {
            0
        } else if visited_kind == 0 {
            2
        } else {
            1
        };
        cache.insert(
            (visited_opener, token_query, token_fragment, candidate),
            (action, visited_end),
        );
    }
    result
}

/// The first URL worth previewing in `text`: the first `http://` or
/// `https://` occurrence outside code and spoiler spans, cut at whitespace
/// and peeled of trailing sentence punctuation.
fn first_link_url(text: &str) -> Option<String> {
    let excluded = preview_excluded_spans(text);
    let bytes = text.as_bytes();
    let mut search_from = 0usize;
    // Excluded spans come out of the sweep in order and never overlap, so
    // one cursor advancing past finished spans replaces a fresh lookup
    // from the first span for every candidate.
    let mut span = 0usize;
    // Bracket depth of the text before the current candidate, advanced
    // lazily and only forward, so checking whether a closing bracket
    // closes a group enclosing a rejected token stays linear overall.
    let mut bracket_cursor = 0usize;
    let mut bracket_span = 0usize;
    let mut bracket_depths = [0usize; 3];
    let mut group_caches = GroupCaches {
        group: HashMap::new(),
        closer: HashMap::new(),
    };
    while search_from < bytes.len() {
        // One pass over the remaining bytes finds the next scheme
        // candidate of either form, instead of searching the suffix once
        // per scheme and restarting after every excluded span.
        let rel = bytes[search_from..]
            .iter()
            .position(|byte| *byte == b'h' || *byte == b'H')?;
        let start = search_from + rel;
        let rest = &text[start..];
        let scheme_len = if rest
            .get(.."https://".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        {
            "https://".len()
        } else if rest
            .get(.."http://".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        {
            "http://".len()
        } else {
            search_from = start + 1;
            continue;
        };
        while span < excluded.len() && start >= excluded[span].1 {
            span += 1;
        }
        if let Some((lo, hi)) = excluded.get(span)
            && start >= *lo
        {
            // Skip the whole span. Restarting one byte later would rescan
            // it for every URL-shaped word inside.
            search_from = *hi;
            continue;
        }
        // The next excluded span can begin inside the candidate with no
        // delimiter in between. Searching only up to its start keeps the
        // excluded text out of the candidate and keeps repeated rejected
        // candidates from rescanning the whole remaining suffix.
        let bound = excluded.get(span).map_or(rest.len(), |(lo, _)| {
            lo.saturating_sub(start).min(rest.len())
        });
        while bracket_cursor < start {
            // Brackets inside excluded spans are quoted or hidden
            // text, not grouping around the token.
            if let Some((lo, hi)) = excluded.get(bracket_span) {
                if bracket_cursor >= *hi {
                    bracket_span += 1;
                    continue;
                }
                if bracket_cursor >= *lo {
                    bracket_cursor = (*hi).min(start);
                    continue;
                }
            }
            if matches!(bytes[bracket_cursor], b'"' | b'\'')
                && (bracket_cursor == 0
                    || text[..bracket_cursor].chars().last().is_some_and(|prev| {
                        prev.is_whitespace()
                            || prev.is_control()
                            || matches!(
                                prev,
                                '(' | '[' | '{' | '<' | ':' | ';' | ',' | '?' | '!' | '.'
                            )
                    }))
                && bytes
                    .get(bracket_cursor + 1)
                    .is_some_and(|b| matches!(b, b'(' | b'[' | b'{' | b')' | b']' | b'}'))
                && bytes.get(bracket_cursor + 2) == Some(&bytes[bracket_cursor])
            {
                // A quoted bracket literal, as in `He typed "("`, does
                // not open a group around a later link.
                bracket_cursor += 3;
                continue;
            }
            if matches!(bytes[bracket_cursor], b'"' | b'\'')
                && (bracket_cursor == 0
                    || text[..bracket_cursor].chars().last().is_some_and(|prev| {
                        prev.is_whitespace()
                            || prev.is_control()
                            || matches!(prev, '(' | '[' | '{' | '<' | ':' | ';' | ',' | ')')
                    }))
            {
                // Brackets inside quoted prose do not open or close a
                // group, unless the quoted text itself contains an
                // address whose grouping brackets still matter.
                let quote = bytes[bracket_cursor];
                let span_end = bytes[bracket_cursor + 1..]
                    .iter()
                    .take(512)
                    .position(|b| *b == quote || *b == b'\n')
                    .map(|offset| bracket_cursor + 1 + offset)
                    .filter(|end| bytes[*end] == quote);
                if let Some(end) = span_end {
                    let span = &bytes[bracket_cursor + 1..end];
                    let contains_scheme = span.windows(7).any(|window| {
                        window.eq_ignore_ascii_case(b"http://")
                            || window.eq_ignore_ascii_case(b"https:/")
                    });
                    if !contains_scheme {
                        bracket_cursor = end + 1;
                        continue;
                    }
                }
            }
            match bytes[bracket_cursor] {
                b'(' => bracket_depths[0] += 1,
                b'[' => bracket_depths[1] += 1,
                b'{' => bracket_depths[2] += 1,
                b')' => bracket_depths[0] = bracket_depths[0].saturating_sub(1),
                b']' => bracket_depths[1] = bracket_depths[1].saturating_sub(1),
                b'}' => bracket_depths[2] = bracket_depths[2].saturating_sub(1),
                _ => {}
            }
            bracket_cursor += 1;
        }
        // A scheme glued to a preceding letter, digit or `+` belongs to a
        // longer token (`shttp://`, `git+https://`), not to an http(s) URL.
        // Skip the whole token: resuming after the scheme would preview a
        // URL nested in its query instead of the next standalone one. The
        // token ends at the same delimiters as a standalone candidate, at
        // the next excluded span (`bound`), or at a closing bracket that
        // closes a group enclosing the token or immediately precedes
        // another bracketed group, as in `(shttp://a)(https://b)` and
        // `shttp://a](https://b)`: the next group is a separate link, not
        // part of this token's query. Any other closing bracket with no
        // enclosing opener is literal query text and does not end it.
        if start > 0 {
            let prev = bytes[start - 1];
            if prev.is_ascii_alphanumeric() || prev == b'+' {
                let mut depths = [0usize; 3];
                let mut token_len = bound;
                let mut token_query = false;
                let mut token_fragment = false;
                let mut skipped_group = false;
                let mut consumed_enclosing = [0usize; 3];
                for (i, c) in rest[..bound].char_indices() {
                    if c == '?' && !token_fragment {
                        token_query = true;
                    }
                    if c == '#' {
                        token_fragment = true;
                    }
                    match c {
                        '(' => depths[0] += 1,
                        '[' => depths[1] += 1,
                        '{' => depths[2] += 1,
                        ')' | ']' | '}' => {
                            let kind = match c {
                                ')' => 0,
                                ']' => 1,
                                _ => 2,
                            };
                            if depths[kind] == 0 {
                                // An enclosing group already ends the token;
                                // scanning the next group then would rescan
                                // nested groups for every rejected address.
                                let (action, group_end) = if bracket_depths[kind] > 0 {
                                    // A transparent group chained to a link
                                    // is skipped whole, so its scheme is
                                    // not rescanned as a candidate.
                                    match bytes.get(start + i + 1) {
                                        Some(b'(' | b'[' | b'{')
                                            if group_segment_scheme(
                                                text,
                                                start + i + 1,
                                                start + bound,
                                            )
                                            .0 == 0 =>
                                        {
                                            // The enclosing group has ended,
                                            // so its query/fragment context
                                            // does not carry into the next
                                            // group.
                                            bracket_group_separates_link(
                                                text,
                                                start + i + 1,
                                                start + bound,
                                                false,
                                                false,
                                                false,
                                                &mut group_caches,
                                            )
                                        }
                                        _ => (1, start + i),
                                    }
                                } else if bytes
                                    .get(start + i + 1)
                                    .is_some_and(|b| matches!(b, b'(' | b'[' | b'{'))
                                {
                                    bracket_group_separates_link(
                                        text,
                                        start + i + 1,
                                        start + bound,
                                        token_query,
                                        token_fragment,
                                        false,
                                        &mut group_caches,
                                    )
                                } else {
                                    (0, start + i)
                                };
                                if action == 1 {
                                    token_len = i;
                                    break;
                                }
                                if action == 2 {
                                    token_len = group_end - start;
                                    skipped_group = true;
                                    if bracket_depths[kind] > 0 {
                                        consumed_enclosing[kind] += 1;
                                    }
                                    break;
                                }
                                if bracket_depths[kind] > 0 {
                                    consumed_enclosing[kind] += 1;
                                }
                            } else {
                                depths[kind] -= 1;
                            }
                        }
                        _ if c.is_whitespace()
                            || c.is_control()
                            || matches!(c, '<' | '>' | '"' | '\'') =>
                        {
                            token_len = i;
                            break;
                        }
                        _ => {}
                    }
                }
                // Brackets inside the rejected token are address text,
                // not grouping around later candidates. A transparent
                // group skipped whole is balanced, so its closer at
                // `token_len` must not be counted without its opener.
                for kind in 0..3 {
                    bracket_depths[kind] =
                        bracket_depths[kind].saturating_sub(consumed_enclosing[kind]);
                }
                bracket_cursor = start + token_len + usize::from(skipped_group);
                search_from = start + token_len;
                continue;
            }
        }
        // The candidate ends at the same delimiters, at the closing
        // bracket of a group enclosing it, or at a stray closing
        // bracket before another group, so adjacent bracketed links
        // are not concatenated. A stray closer inside its query is
        // literal address text.
        let mut end = bound;
        let mut candidate_depths = bracket_depths;
        let mut candidate_query = false;
        let mut candidate_fragment = false;
        let mut last_closer = [None::<usize>; 3];
        let mut seen_whitespace = false;
        for (pos, c) in rest[..bound].char_indices() {
            if c.is_whitespace() || c.is_control() {
                seen_whitespace = true;
            }
            let after_sentence = pos > 0 && matches!(rest.as_bytes()[pos - 1], b'.' | b'!' | b'?');
            if !seen_whitespace || after_sentence {
                match c {
                    ')' => last_closer[0] = Some(pos),
                    ']' => last_closer[1] = Some(pos),
                    '}' => last_closer[2] = Some(pos),
                    _ => {}
                }
            }
        }
        for (i, c) in rest[..bound].char_indices() {
            if c == '?' && !candidate_fragment {
                candidate_query = true;
            }
            if c == '#' {
                candidate_fragment = true;
            }
            match c {
                '(' => candidate_depths[0] += 1,
                '[' => candidate_depths[1] += 1,
                '{' => candidate_depths[2] += 1,
                ')' | ']' | '}' => {
                    let kind = match c {
                        ')' => 0,
                        ']' => 1,
                        _ => 2,
                    };
                    if candidate_depths[kind] == 0 {
                        if bytes
                            .get(start + i + 1)
                            .is_some_and(|b| matches!(b, b'(' | b'[' | b'{'))
                            && bracket_group_separates_link(
                                text,
                                start + i + 1,
                                start + bound,
                                candidate_query,
                                candidate_fragment,
                                true,
                                &mut group_caches,
                            )
                            .0 != 0
                        {
                            end = i;
                            break;
                        }
                    } else {
                        candidate_depths[kind] -= 1;
                        if candidate_depths[kind] < bracket_depths[kind] {
                            let continuation = (candidate_query || candidate_fragment)
                                && bytes
                                    .get(start + i + 1)
                                    .is_some_and(|b| matches!(b, b'&' | b'?' | b'#' | b'=' | b'/'))
                                && last_closer[kind].is_some_and(|pos| pos > i);
                            if continuation {
                                candidate_depths[kind] += 1;
                            } else {
                                end = i;
                                break;
                            }
                        }
                    }
                }
                _ if c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'') => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let mut candidate = &rest[..end];
        // Count each bracket kind once and decrement as trailing closers
        // come off. Recounting per removal makes a long run of unmatched
        // closers quadratic in the candidate length.
        let open_parens = candidate.matches('(').count();
        let mut close_parens = candidate.matches(')').count();
        let open_brackets = candidate.matches('[').count();
        let mut close_brackets = candidate.matches(']').count();
        let open_braces = candidate.matches('{').count();
        let mut close_braces = candidate.matches('}').count();
        // A closing formatting marker can sit outside sentence punctuation
        // (`*url*.`) or inside it (`*url.*`). Peel punctuation, then at most
        // one matching marker, then punctuation again.
        let mut peeled_marker = false;
        loop {
            while let Some(last) = candidate.chars().last() {
                let trim = match last {
                    '.' | ',' | ';' | ':' | '!' | '?' => true,
                    ')' => open_parens < close_parens,
                    ']' => open_brackets < close_brackets,
                    '}' => open_braces < close_braces,
                    _ => false,
                };
                if !trim {
                    break;
                }
                match last {
                    ')' => close_parens -= 1,
                    ']' => close_brackets -= 1,
                    '}' => close_braces -= 1,
                    _ => {}
                }
                candidate = &candidate[..candidate.len() - last.len_utf8()];
            }
            // WhatsApp formatting wraps a span in `*bold*`, `_italic_` or
            // `~strikethrough~`. The closing marker sits against the URL and
            // is not sentence punctuation, so it would otherwise stay in the
            // preview URL. Only a marker that also opens immediately before
            // the scheme is peeled, and only one, so a wrapped path that
            // itself ends in that character keeps it (`*https://x/**`).
            if peeled_marker || start == 0 || candidate.len() <= scheme_len {
                break;
            }
            let opener = bytes[start - 1];
            if matches!(opener, b'*' | b'_' | b'~')
                && candidate.as_bytes().last() == Some(&opener)
                && formatting_marker_opens_span(text, start - 1)
            {
                candidate = &candidate[..candidate.len() - 1];
                peeled_marker = true;
                continue;
            }
            break;
        }
        if candidate.len() > scheme_len {
            return Some(candidate.to_string());
        }
        search_from = start + 1;
    }
    None
}

fn link_domain(url: &str) -> String {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal: keep the brackets so truncation at ':' cannot mangle it.
        match rest.split(']').next() {
            Some(inner) if !inner.is_empty() => return format!("[{inner}]"),
            _ => host_port,
        }
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    if host.is_empty() {
        url.to_string()
    } else {
        host.to_string()
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct LinkPreviewKey {
    url: String,
    include_hq: bool,
}

impl LinkPreviewKey {
    /// Retained storage of one key copy, the struct plus its URL string.
    /// The cache stores two copies per entry, as the map key and as the
    /// eviction queue slot, and charges both to the byte budget.
    fn charged_bytes(&self) -> usize {
        size_of::<LinkPreviewKey>() + self.url.len()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct LinkPreviewScope {
    account: String,
    generation: u64,
    /// Phone-number user from the authenticated device record, when one
    /// is known. The account label flips from `pn:` to `lid:` when the
    /// record learns its LID, without changing identity or generation,
    /// so this is the only evidence accepted for treating the two
    /// labels as the same account. Absent on either side never matches.
    pn_user: Option<String>,
}

struct PendingInner {
    settled: bool,
    /// The owner finished sending the request to the phone. Before this,
    /// an owner leaving means the phone may never receive anything, so
    /// attached waiters fail fast. After it, the phone may still answer
    /// the original stanza, so the ask transfers to remaining waiters.
    sent: bool,
    /// The socket write itself succeeded, as opposed to merely starting.
    /// A handoff whose write then fails must settle the ask: no answer
    /// can arrive for a frame that never reached the phone.
    written: bool,
    response: Option<Arc<PdoLinkPreviewResponse>>,
    waiters: usize,
}

pub(crate) struct PendingLinkPreview {
    stanza_id: String,
    key: LinkPreviewKey,
    account: String,
    pn_user: Option<String>,
    generation: u64,
    inner: Mutex<PendingInner>,
    settled_event: event_listener::Event,
}

impl PendingLinkPreview {
    fn scope_matches(&self, scope: &LinkPreviewScope) -> bool {
        if self.generation != scope.generation {
            return false;
        }
        // When both sides know the phone identity it decides, even
        // under an equal label. Different labels are accepted only for
        // the one-way pn-to-lid label transition, never between two
        // distinct lid labels. Only an absent identity on either side
        // falls back to the account label, and an empty label never
        // counts as an identity.
        match (&self.pn_user, &scope.pn_user) {
            (Some(entry_pn), Some(scope_pn)) => {
                entry_pn == scope_pn
                    && (self.account == scope.account
                        || (self.account.starts_with("pn:") && scope.account.starts_with("lid:")))
            }
            _ => !self.account.is_empty() && self.account == scope.account,
        }
    }

    fn mark_sent(&self) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).sent = true;
    }

    fn mark_written(&self) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).written = true;
    }

    /// Settle empty when the socket dropped the frame after handoff but
    /// before a successful write. No answer can arrive for it, so waking
    /// attached waiters now beats their timeouts.
    fn settle_send_failed(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner.settled || !inner.sent || inner.written {
            return;
        }
        inner.settled = true;
        inner.response = None;
        drop(inner);
        self.settled_event.notify(usize::MAX);
    }

    /// Settle with no response: the owner could not send, the answer
    /// arrived for a retired scope, or the entry was evicted. Waiters wake
    /// and see a failure rather than hanging until their own timeout.
    fn settle_without_response(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.settled = true;
        inner.response = None;
        drop(inner);
        self.settled_event.notify(usize::MAX);
    }

    /// Settle with a response unless already settled. The claim stays in
    /// the pending map until cache publication, so a second result for
    /// the same stanza in one response must not replace the first answer
    /// a waiter may already be converting.
    fn settle_with(&self, response: Arc<PdoLinkPreviewResponse>) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner.settled {
            return;
        }
        inner.settled = true;
        inner.response = Some(response);
        drop(inner);
        self.settled_event.notify(usize::MAX);
    }
}

enum LinkPreviewClaim {
    Owner(Arc<PendingLinkPreview>),
    Attached(Arc<PendingLinkPreview>),
    /// The pending map is full. The caller must not send or wait: no
    /// entry exists for it, and admitted entries are never retired to
    /// make room.
    Rejected,
}

impl LinkPreviewClaim {
    fn entry(&self) -> Arc<PendingLinkPreview> {
        match self {
            Self::Owner(entry) | Self::Attached(entry) => Arc::clone(entry),
            Self::Rejected => unreachable!("rejected claims have no pending entry"),
        }
    }
}

#[derive(Default)]
struct PendingMap {
    by_stanza: HashMap<String, Arc<PendingLinkPreview>>,
}

struct CacheEntry {
    preview: Arc<LinkPreview>,
    bytes: usize,
    account: String,
    expires_at: wacore::time::Instant,
}

#[derive(Default)]
struct CacheInner {
    entries: HashMap<LinkPreviewKey, CacheEntry>,
    order: VecDeque<LinkPreviewKey>,
    total_bytes: usize,
}

impl CacheInner {
    fn remove(&mut self, key: &LinkPreviewKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
        }
        // One queue slot per live key, so the queue cannot outgrow the map
        // it indexes when a URL is refreshed over and over.
        self.order.retain(|queued| queued != key);
    }
}

/// Single-flight gate for the one-time settings backfill. `Arc`-shared so
/// the claim guard can outlive the borrow that took it: a backfill started
/// from a synchronous getter runs in a spawned task, and a cancelled owner
/// must still release the claim through the guard's drop.
#[derive(Default)]
struct SettingsBackfillGate {
    inner: Mutex<SettingsBackfillGateInner>,
    done: event_listener::Event,
}

#[derive(Default)]
struct SettingsBackfillGateInner {
    running: Option<u64>,
    next_claim: u64,
    retry_after: Option<wacore::time::Instant>,
}

enum SettingsBackfillClaim {
    Run(SettingsBackfillGuard),
    Wait(event_listener::EventListener),
    Skip,
}

/// Releases the backfill claim on drop, settled or not, so a cancelled
/// owner cannot strand every later first use behind a claim nobody holds.
struct SettingsBackfillGuard {
    gate: Arc<SettingsBackfillGate>,
    claim: u64,
    settled: bool,
    // Inline fallback only: dropping the caller mid-replay is its
    // choice, not a failed attempt, so the next use retries at once
    // instead of waiting out the failure cooldown. `settle` clears
    // it, so a completed unsettled run still cools down.
    cancelled_without_cooldown: bool,
    // The cooldown is measured from completion, sampled on the
    // runtime clock at drop: an attempt that itself outlasts the
    // cooldown must not wake its waiters into an immediate retry.
    runtime: Arc<dyn wacore::runtime::Runtime>,
}

impl SettingsBackfillGuard {
    fn settle(mut self, settled: bool) {
        self.settled = settled;
        self.cancelled_without_cooldown = false;
    }

    /// Release without a cooldown: the attempt never ran (no executor
    /// reachable from the calling thread), so a later use on a thread
    /// that can spawn must not wait out a failure that never happened.
    fn release_without_cooldown(self) {
        self.settle(true);
    }
}

impl Drop for SettingsBackfillGuard {
    fn drop(&mut self) {
        {
            let mut inner = self
                .gate
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.running == Some(self.claim) {
                inner.running = None;
                inner.retry_after = if self.settled || self.cancelled_without_cooldown {
                    None
                } else {
                    Some(self.runtime.monotonic_time() + SETTINGS_BACKFILL_RETRY_COOLDOWN)
                };
            }
        }
        self.gate.done.notify(usize::MAX);
    }
}

/// Pending asks and the preview cache, built on first use.
#[derive(Default)]
pub(crate) struct LinkPreviewState {
    pending: Mutex<PendingMap>,
    cache: Mutex<CacheInner>,
    settings_backfill: Arc<SettingsBackfillGate>,
}

impl LinkPreviewState {
    fn claim_settings_backfill(
        &self,
        now: wacore::time::Instant,
        runtime: &Arc<dyn wacore::runtime::Runtime>,
    ) -> SettingsBackfillClaim {
        let mut inner = self
            .settings_backfill
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.running.is_some() {
            // Listened under the lock: the owner's drop clears `running`
            // under the same lock before notifying, so this listener is
            // registered before that notify can fire.
            return SettingsBackfillClaim::Wait(self.settings_backfill.done.listen());
        }
        if inner
            .retry_after
            .is_some_and(|retry_after| retry_after > now)
        {
            return SettingsBackfillClaim::Skip;
        }
        let claim = inner.next_claim;
        inner.next_claim = inner.next_claim.wrapping_add(1);
        inner.running = Some(claim);
        SettingsBackfillClaim::Run(SettingsBackfillGuard {
            gate: Arc::clone(&self.settings_backfill),
            claim,
            settled: false,
            cancelled_without_cooldown: false,
            runtime: Arc::clone(runtime),
        })
    }

    fn claim(
        &self,
        key: LinkPreviewKey,
        stanza_id: String,
        scope: &LinkPreviewScope,
    ) -> LinkPreviewClaim {
        let mut map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let existing = map
            .by_stanza
            .values()
            .find(|entry| entry.key == key && entry.scope_matches(scope));
        if let Some(entry) = existing {
            let mut inner = entry.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.waiters = inner.waiters.saturating_add(1);
            return LinkPreviewClaim::Attached(Arc::clone(entry));
        }
        if map.by_stanza.len() >= MAX_PENDING_LINK_PREVIEWS {
            // Entries from an older generation can never complete
            // against this scope, so they stop counting toward the
            // limit here instead of blocking new work until their
            // waiters time out. Retire only those: a claimant whose own
            // scope is stale must never retire newer-generation work
            // that is still live on the current connection.
            let stale: Vec<String> = map
                .by_stanza
                .values()
                .filter(|entry| entry.generation < scope.generation)
                .map(|entry| entry.stanza_id.clone())
                .collect();
            for stanza_id in stale {
                if let Some(entry) = map.by_stanza.remove(&stanza_id) {
                    let settled = entry
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .settled;
                    if !settled {
                        entry.settle_without_response();
                    }
                }
            }
        }
        if map.by_stanza.len() >= MAX_PENDING_LINK_PREVIEWS {
            return LinkPreviewClaim::Rejected;
        }
        let entry = Arc::new(PendingLinkPreview {
            stanza_id: stanza_id.clone(),
            key,
            account: scope.account.clone(),
            pn_user: scope.pn_user.clone(),
            generation: scope.generation,
            inner: Mutex::new(PendingInner {
                settled: false,
                sent: false,
                written: false,
                response: None,
                waiters: 1,
            }),
            settled_event: event_listener::Event::new(),
        });
        map.by_stanza.insert(stanza_id, Arc::clone(&entry));
        LinkPreviewClaim::Owner(entry)
    }

    /// Forward a primary answer to its pending ask. The raw response is
    /// cloned only when a live ask in the current scope matches, so a stray
    /// or late answer costs a map lookup and nothing else.
    fn complete(
        &self,
        stanza_id: &str,
        response: &PdoLinkPreviewResponse,
        scope: &LinkPreviewScope,
    ) -> bool {
        let entry = {
            let map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            map.by_stanza.get(stanza_id).map(Arc::clone)
        };
        let Some(entry) = entry else {
            return false;
        };
        if !entry.scope_matches(scope) {
            self.remove_pending(&entry);
            entry.settle_without_response();
            return false;
        }
        // The claim stays in the map until a waiter publishes the cache
        // entry, so a caller arriving in between attaches to the answered
        // ask instead of sending a duplicate request to the phone.
        entry.settle_with(Arc::new(response.clone()));
        true
    }

    fn remove_pending(&self, entry: &Arc<PendingLinkPreview>) {
        let mut map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if map
            .by_stanza
            .get(&entry.stanza_id)
            .is_some_and(|current| Arc::ptr_eq(current, entry))
        {
            map.by_stanza.remove(&entry.stanza_id);
        }
    }

    /// Release one waiter's claim, as happens when its future is dropped
    /// or its wait times out. A settled ask only loses the waiter. An
    /// owner who leaves before the send completes settles the ask empty,
    /// waking attached waiters instead of stranding them behind a request
    /// the phone may never receive. An owner who leaves after sending
    /// transfers the ask: the phone may still answer the original stanza,
    /// so remaining waiters keep waiting on it. An unsettled ask whose
    /// last waiter leaves is removed along with it.
    fn abandon(&self, entry: &Arc<PendingLinkPreview>, owner: bool) {
        let notify = {
            let mut map = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            let mut inner = entry.inner.lock().unwrap_or_else(|p| p.into_inner());
            if inner.settled {
                inner.waiters = inner.waiters.saturating_sub(1);
                // The last waiter to leave retires the answered ask,
                // whoever owned it. Otherwise a caller that returns early
                // (the disabled recheck runs before cache publication)
                // would strand the response in the pending map past the
                // cache TTL, ready to be reused by a later claim.
                if inner.waiters == 0
                    && map
                        .by_stanza
                        .get(&entry.stanza_id)
                        .is_some_and(|current| Arc::ptr_eq(current, entry))
                {
                    map.by_stanza.remove(&entry.stanza_id);
                }
                false
            } else if owner && !inner.sent {
                if map
                    .by_stanza
                    .get(&entry.stanza_id)
                    .is_some_and(|current| Arc::ptr_eq(current, entry))
                {
                    map.by_stanza.remove(&entry.stanza_id);
                }
                inner.settled = true;
                inner.response = None;
                true
            } else {
                inner.waiters = inner.waiters.saturating_sub(1);
                if inner.waiters == 0
                    && map
                        .by_stanza
                        .get(&entry.stanza_id)
                        .is_some_and(|current| Arc::ptr_eq(current, entry))
                {
                    map.by_stanza.remove(&entry.stanza_id);
                }
                false
            }
        };
        if notify {
            entry.settled_event.notify(usize::MAX);
        }
    }

    fn cache_get(
        &self,
        key: &LinkPreviewKey,
        account: &str,
        now: wacore::time::Instant,
    ) -> Option<Arc<LinkPreview>> {
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        let expired = cache.entries.get(key).is_some_and(|entry| {
            entry.account != account || entry.expires_at.saturating_duration_since(now).is_zero()
        });
        if expired {
            cache.remove(key);
            return None;
        }
        cache
            .entries
            .get(key)
            .map(|entry| Arc::clone(&entry.preview))
    }

    fn cache_put(
        &self,
        key: LinkPreviewKey,
        account: String,
        preview: Arc<LinkPreview>,
        now: wacore::time::Instant,
    ) {
        let bytes = preview.heap_bytes() + size_of::<LinkPreview>() + 2 * key.charged_bytes();
        if bytes > MAX_LINK_PREVIEW_CACHE_BYTES {
            return;
        }
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        let is_new = !cache.entries.contains_key(&key);
        if let Some(old) = cache.entries.remove(&key) {
            cache.total_bytes = cache.total_bytes.saturating_sub(old.bytes);
        }
        cache.total_bytes = cache.total_bytes.saturating_add(bytes);
        if is_new {
            cache.order.push_back(key.clone());
        }
        cache.entries.insert(
            key,
            CacheEntry {
                preview,
                bytes,
                account,
                expires_at: now + LINK_PREVIEW_CACHE_TTL,
            },
        );
        while !cache.order.is_empty()
            && (cache.total_bytes > MAX_LINK_PREVIEW_CACHE_BYTES
                || cache.entries.len() > MAX_LINK_PREVIEW_CACHE_ENTRIES)
        {
            let Some(front) = cache.order.pop_front() else {
                break;
            };
            cache.remove(&front);
        }
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .by_stanza
            .len()
    }

    /// `(entries, charged bytes)` for the memory report. The charged
    /// bytes already cover both stored key copies, as charged at insert,
    /// so the report reads the budget counter directly.
    pub(crate) fn cache_stats(&self) -> (usize, usize) {
        let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        (cache.entries.len(), cache.total_bytes)
    }
}

enum LinkPreviewWait {
    Answered(Arc<PdoLinkPreviewResponse>),
    Failed,
    TimedOut,
    Shutdown,
}

/// Releases a pending claim when the claiming future ends for any reason,
/// including cancellation. Without it, a caller dropped mid-send would
/// strand its ask in the pending map, and later callers for the same URL
/// would attach to an ask nobody will ever answer.
struct PendingGuard<'a> {
    state: &'a LinkPreviewState,
    entry: Arc<PendingLinkPreview>,
    owner: bool,
}

/// Marks the ask sent when the socket queues the frame: the sender
/// task writes the queued frame even if this caller is cancelled
/// afterwards, so from that point the ask belongs to whoever is still
/// waiting on it. If the write then fails, dropping this observer
/// settles the ask empty so attached waiters wake at once instead of
/// waiting out their timeouts on a request that never reached the
/// phone.
struct SentMarkingObserver {
    entry: Arc<PendingLinkPreview>,
    client: std::sync::Weak<Client>,
}

impl wacore::socket::noise_socket::SendObserver for SentMarkingObserver {
    fn should_discard(&self) -> bool {
        // The frame is still queued but nobody is waiting for its
        // answer any more. Sending it would only spend a phone request
        // nobody can consume, and a later caller must start a fresh ask
        // instead of racing this orphaned frame.
        let no_waiter = {
            let inner = self
                .entry
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.waiters == 0 && inner.response.is_none() && !inner.written
        };
        if no_waiter {
            return true;
        }
        // Revalidated at dequeue, after preflight: a generation change
        // or an opt-out landing while sessions were established must
        // not let this frame reach the phone under the new connection.
        if let Some(client) = self.client.upgrade() {
            return client.link_previews_now_disabled()
                || client.link_preview_scope().generation != self.entry.generation;
        }
        false
    }

    fn queued(&self) {
        self.entry.mark_sent();
    }

    fn sending(&self) {
        self.entry.mark_sent();
    }

    fn sent(&self) {
        self.entry.mark_written();
    }
}

impl Drop for SentMarkingObserver {
    fn drop(&mut self) {
        self.entry.settle_send_failed();
    }
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.state.abandon(&self.entry, self.owner);
    }
}

fn link_preview_request_message(url: &str, include_hq: bool) -> wa::Message {
    let mut pdo_request = wa::message::PeerDataOperationRequestMessage::default();
    pdo_request.peer_data_operation_request_type =
        Some(wa::message::PeerDataOperationRequestType::GENERATE_LINK_PREVIEW);
    pdo_request.request_url_preview = vec![{
        let mut request =
            wa::message::peer_data_operation_request_message::RequestUrlPreview::default();
        request.url = Some(url.to_string());
        request.include_hq_thumbnail = Some(include_hq);
        request
    }];
    crate::pdo::pdo_request_message(pdo_request)
}

impl Client {
    fn link_preview_state(&self) -> &LinkPreviewState {
        self.lazy_caches
            .get_or_init(|| Box::new(crate::client::LazyClientCaches::default()))
            .link_preview
            .get_or_init(Box::default)
    }

    fn peek_link_preview_state(&self) -> Option<&LinkPreviewState> {
        self.lazy_caches
            .get()
            .and_then(|caches| caches.link_preview.get())
            .map(|boxed| &**boxed)
    }

    fn account_label(device: &crate::store::Device) -> String {
        if let Some(lid) = device.lid.as_ref() {
            format!("lid:{}", lid.user)
        } else if let Some(pn) = device.pn.as_ref() {
            format!("pn:{}", pn.user)
        } else {
            String::new()
        }
    }

    #[cfg(test)]
    fn link_preview_account(&self) -> String {
        Self::account_label(&self.persistence_manager.get_device_snapshot())
    }

    fn link_preview_scope(&self) -> LinkPreviewScope {
        // One authenticated snapshot feeds both fields, so the label
        // and the phone identity can never come from different device
        // versions straddling a SetLid update.
        let device = self.persistence_manager.get_device_snapshot();
        LinkPreviewScope {
            account: Self::account_label(&device),
            generation: self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
            pn_user: device.pn.as_ref().map(|pn| pn.user.to_string()),
        }
    }

    /// Forward one PDO link preview answer into its pending ask. Called from
    /// the always-live PDO dispatch, so it peeks at the lazy state instead
    /// of building it: a client that never asked has nothing to complete.
    /// Outlined so the dispatch closure stays a match, not a subroutine.
    #[inline(never)]
    pub(crate) fn complete_link_preview_request(
        &self,
        stanza_id: &str,
        response: &PdoLinkPreviewResponse,
    ) {
        let Some(state) = self.peek_link_preview_state() else {
            return;
        };
        let scope = self.link_preview_scope();
        if !state.complete(stanza_id, response, &scope) {
            debug!("Discarding a link preview answer that matches no pending ask");
        }
    }

    fn link_previews_now_disabled(&self) -> bool {
        self.app_state_settings().link_previews_disabled_snapshot() == Some(true)
    }

    pub(crate) fn link_preview_settings_bootstrapped(&self) -> bool {
        self.persistence_manager
            .link_preview_settings_snapshot()
            .is_some_and(|settings| settings.link_preview_bootstrapped())
    }

    pub(crate) fn link_preview_snapshot_pending(&self) -> bool {
        self.persistence_manager
            .link_preview_settings_snapshot()
            .is_some_and(|settings| settings.link_preview_snapshot_pending())
    }

    /// `regular` reached its head. If a snapshot page was applied
    /// earlier with pages owed, that settles the settings now; a
    /// resume sync that finished the tail must not leave the pending
    /// bit for first use to sync again.
    pub(crate) async fn note_regular_sync_completed(&self) {
        if self.link_preview_snapshot_pending() {
            self.note_regular_snapshot_applied().await;
        }
    }

    /// A whole `regular` replay applied its snapshot but later pages
    /// are still owed. Recorded so settling at first use only syncs
    /// incrementally to the head instead of replaying the snapshot
    /// again, while the bootstrapped mark itself waits for the final
    /// page that can still carry a newer setting.
    pub(crate) async fn note_regular_snapshot_page_applied(&self) {
        if self.link_preview_settings_bootstrapped() || self.link_preview_snapshot_pending() {
            return;
        }
        if let Err(error) = self
            .persistence_manager
            .mark_link_preview_snapshot_pending()
            .await
        {
            debug!("Link-preview snapshot-pending mark failed; first use will replay: {error}");
        }
    }

    /// A whole `regular` snapshot has been applied, so the settings it
    /// carries (or their absence) are already persisted and no backfill
    /// replay is owed. Called by every snapshot-apply path; the check
    /// first keeps it a snapshot read once the mark is set.
    #[inline(never)]
    pub(crate) async fn note_regular_snapshot_applied(&self) {
        if self.link_preview_settings_bootstrapped() {
            return;
        }
        if let Err(error) = self
            .persistence_manager
            .mark_link_preview_settings_bootstrapped()
            .await
        {
            debug!("Link-preview settings bootstrap mark failed; first use will retry: {error}");
        }
    }

    /// Replay `regular` once for an account that synced it before the
    /// persisted link-preview settings existed. Their saved cursor means
    /// incremental sync will never redeliver the unchanged setting or
    /// flag list. Returns whether the question is settled: the mark is
    /// set, so no later use replays again.
    ///
    /// Scope-bound to the connection that asked: a drop mid-replay
    /// reports retryable instead of parking on the next connection or
    /// rebuilding on a replacement. No stored version is not a reason
    /// to skip — it is also the state a failed rebuild leaves behind,
    /// and the snapshot this asks for is what settles either case. A
    /// snapshot already in flight is waited on, and the rebuild is
    /// skipped if it settled the mark while waiting.
    #[inline(never)]
    async fn run_link_preview_settings_backfill(&self) -> bool {
        if self.link_preview_settings_bootstrapped() {
            return true;
        }
        let account = Self::account_label(&self.persistence_manager.get_device_snapshot());
        if account.is_empty() || !self.can_reach_server() {
            return false;
        }
        // A snapshot already applied with pages still owed only needs
        // the incremental tail; rebuilding would replay what was
        // already delivered.
        let snapshot_pending = self.link_preview_snapshot_pending();
        let scope = self.sync_scope(None);
        let (outcome, error) = self
            .sync_collections_batched_plan_with_outcome(
                vec![wacore::appstate::patch_decode::WAPatchName::Regular],
                scope,
                crate::client::BatchedSyncPlan {
                    request: crate::client::BatchedSyncRequest {
                        rebuild: !snapshot_pending,
                        wait_for_holder: true,
                    },
                    skip_rebuild_if_link_preview_settled: true,
                },
            )
            .await;
        if error.is_none() && outcome.all_synced() {
            // The snapshot apply marks the bootstrap itself. The
            // account recheck keeps a mark earned by one account
            // from settling another that paired in between.
            if Self::account_label(&self.persistence_manager.get_device_snapshot()) != account {
                return false;
            }
            if snapshot_pending {
                // The snapshot was already applied and this sync
                // reached the head, so the settings are settled.
                self.note_regular_snapshot_applied().await;
            }
            // A patches-only answer to the snapshot request synced
            // without replaying the settings, so it leaves the mark
            // unset and this returns false: a later use retries.
            return self.link_preview_settings_bootstrapped();
        }
        debug!("Link-preview settings backfill did not settle; will retry on a later use");
        false
    }

    /// Spawn the claimed backfill detached from any caller, so dropping
    /// a preview call (a timeout, a plain-text send giving up) cannot
    /// interrupt the replay halfway through standing the collection
    /// down. On failure the claim is handed back still running, so
    /// waiters never observe a released claim before the caller
    /// decides what to do with it.
    fn spawn_link_preview_settings_backfill(
        &self,
        guard: SettingsBackfillGuard,
    ) -> Result<event_listener::EventListener, SettingsBackfillGuard> {
        let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade()) else {
            return Err(guard);
        };
        // Listened before spawning: the guard's drop notifies, and a
        // listener created after that notify would wait forever.
        let done = self.link_preview_state().settings_backfill.done.listen();
        // The guard rides in a slot the task empties when it starts:
        // a future dropped unspawned leaves the guard recoverable
        // instead of releasing the claim into a cooldown.
        let slot = Arc::new(Mutex::new(Some(guard)));
        let task_slot = Arc::clone(&slot);
        let spawned = self.runtime.try_spawn_detached(Box::pin(async move {
            let guard = task_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("backfill guard present until the task starts");
            let settled = client.run_link_preview_settings_backfill().await;
            guard.settle(settled);
        }));
        if spawned {
            Ok(done)
        } else {
            Err(slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
                .expect("unspawned backfill guard still in its slot"))
        }
    }

    /// Settle the settings before an async first use reads them. The
    /// replay runs detached; this waits for it, or for a concurrent
    /// one, instead of duplicating it. A failed replay cools down
    /// instead of running on every call, and the caller proceeds with
    /// whatever settings are already known.
    #[inline(never)]
    pub(crate) async fn ensure_link_preview_settings(&self) {
        if self.link_preview_settings_bootstrapped() || !self.can_reach_server() {
            return;
        }
        loop {
            match self
                .link_preview_state()
                .claim_settings_backfill(self.runtime.monotonic_time(), &self.runtime)
            {
                SettingsBackfillClaim::Run(guard) => {
                    match self.spawn_link_preview_settings_backfill(guard) {
                        Ok(done) => done.await,
                        // Detached first, so dropping this caller
                        // cannot interrupt the replay. A runtime that
                        // cannot spawn from here — this future is
                        // polled outside its executor — runs the replay
                        // inline under the same claim instead of
                        // leaving the settings stale or panicking in
                        // a guaranteed spawn. A panic from an
                        // executor-bound runtime polled outside its
                        // executor settles as a failed attempt; the
                        // next use inside it replays from the
                        // snapshot the stand-down left owed.
                        Err(mut guard) => {
                            use futures::FutureExt as _;
                            guard.cancelled_without_cooldown = true;
                            let settled = std::panic::AssertUnwindSafe(
                                self.run_link_preview_settings_backfill(),
                            )
                            .catch_unwind()
                            .await
                            .unwrap_or(false);
                            guard.settle(settled);
                        }
                    }
                }
                SettingsBackfillClaim::Wait(done) => done.await,
                SettingsBackfillClaim::Skip => return,
            }
            if self.link_preview_settings_bootstrapped() || !self.can_reach_server() {
                return;
            }
        }
    }

    /// Start the backfill behind a synchronous first read of the
    /// settings. The read itself answers from what is already known;
    /// the replay lands in the persisted record for the next one.
    /// Safe outside the executor's context: with no executor reachable
    /// from this thread the trigger is skipped, never a panic, and a
    /// later read retries.
    #[inline(never)]
    pub(crate) fn trigger_link_preview_settings_backfill(&self) {
        if self.link_preview_settings_bootstrapped() || !self.can_reach_server() {
            return;
        }
        let SettingsBackfillClaim::Run(guard) = self
            .link_preview_state()
            .claim_settings_backfill(self.runtime.monotonic_time(), &self.runtime)
        else {
            return;
        };
        if let Err(guard) = self.spawn_link_preview_settings_backfill(guard) {
            guard.release_without_cooldown();
        }
    }

    async fn wait_for_pending(
        &self,
        entry: &Arc<PendingLinkPreview>,
        deadline: wacore::time::Instant,
    ) -> LinkPreviewWait {
        use futures::FutureExt as _;
        loop {
            // Listen before peeking, so a settle landing between the peek
            // and the wait cannot be missed.
            let listen = entry.settled_event.listen();
            {
                let inner = entry.inner.lock().unwrap_or_else(|p| p.into_inner());
                if inner.settled {
                    return match &inner.response {
                        Some(response) => LinkPreviewWait::Answered(Arc::clone(response)),
                        None => LinkPreviewWait::Failed,
                    };
                }
            }
            let remaining = deadline.saturating_duration_since(self.runtime.monotonic_time());
            if remaining.is_zero() {
                return LinkPreviewWait::TimedOut;
            }
            let shutdown_signal = self.shutdown_signal();
            let shutdown = wacore::runtime::wait_for_shutdown(&shutdown_signal);
            let woke = wacore::runtime::timeout(&*self.runtime, remaining, async move {
                futures::select_biased! {
                    _ = listen.fuse() => true,
                    _ = shutdown.fuse() => false,
                }
            })
            .await;
            match woke {
                Ok(true) => continue,
                Ok(false) => return LinkPreviewWait::Shutdown,
                Err(_) => return LinkPreviewWait::TimedOut,
            }
        }
    }

    async fn resolve_link_preview_timeout(&self, options: &LinkPreviewOptions) -> Duration {
        if let Some(timeout) = options.timeout {
            return timeout;
        }
        let secs = self
            .ab_props()
            .get_int(wacore::iq::abprops::web::LINK_PREVIEW_WAIT_TIME)
            .await;
        let secs = if secs <= 0 {
            DEFAULT_LINK_PREVIEW_TIMEOUT_SECS
        } else {
            secs.min(MAX_LINK_PREVIEW_TIMEOUT_SECS)
        };
        Duration::from_secs(secs as u64)
    }

    /// Ask the primary phone to generate a preview for `url`.
    ///
    /// WA Web asks its primary the same way. The ask goes out only when the
    /// primary's synced flags allow it, answers are cached by URL for a few
    /// minutes, and a turned-off account setting refuses the ask outright.
    /// With [`LinkPreviewOptions::minimal_fallback`] a primary that cannot
    /// answer degrades to a domain-and-URL preview instead of an error.
    pub async fn generate_link_preview(
        self: &Arc<Self>,
        url: &str,
        options: LinkPreviewOptions,
    ) -> Result<LinkPreview, LinkPreviewError> {
        let url = url.trim();
        if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(LinkPreviewError::InvalidUrl(url.to_string()));
        }
        // Captured before the backfill await, like the timeout wait
        // below: a connection replaced while it runs must not receive
        // this ask, which was made under the old generation.
        let captured_generation = self.link_preview_scope().generation;
        self.ensure_link_preview_settings().await;
        if self.link_preview_scope().generation != captured_generation {
            return if self.link_previews_now_disabled() {
                Err(LinkPreviewError::Disabled)
            } else if options.minimal_fallback {
                Ok(minimal_link_preview(url))
            } else {
                Err(LinkPreviewError::Failed(
                    "connection changed while settling link preview settings".into(),
                ))
            };
        }
        if self.link_previews_now_disabled() {
            return Err(LinkPreviewError::Disabled);
        }

        // Synced flags gate the ask. Silence still proceeds: this client may
        // simply not be on the rollout that sends them, and a phone that
        // never synced flags must not read as one that refused. An explicit
        // list without the flag is the refusal.
        let support = self.primary_link_preview_support_snapshot();
        let primary_supports = support.is_none_or(|(link_preview, _)| link_preview);
        if !primary_supports {
            return if options.minimal_fallback {
                Ok(minimal_link_preview(url))
            } else {
                Err(LinkPreviewError::UnsupportedByPrimary)
            };
        }
        let include_hq =
            options.include_hq_thumbnail && support.is_none_or(|(_, hq_thumbnail)| hq_thumbnail);
        let key = LinkPreviewKey {
            url: url.to_string(),
            include_hq,
        };
        let scope = self.link_preview_scope();
        let captured_generation = scope.generation;
        let now = self.runtime.monotonic_time();
        let state = self.link_preview_state();
        if let Some(cached) = state.cache_get(&key, &scope.account, now) {
            return Ok((*cached).clone());
        }

        let timeout = self.resolve_link_preview_timeout(&options).await;
        // The await can suspend across an account identity change.
        // Recapture so the claim, cache lookups, and publication below
        // all use the identity current at send time, not the one from
        // before the wait.
        let scope = self.link_preview_scope();
        // A generation change during the wait means the connection, and
        // possibly the account, was replaced. This URL was asked about
        // under the old generation, so it must not be retargeted at the
        // new connection's primary. The authenticated pn-to-lid label
        // change keeps the generation and stays allowed.
        if scope.generation != captured_generation {
            return if self.link_previews_now_disabled() {
                Err(LinkPreviewError::Disabled)
            } else if options.minimal_fallback {
                Ok(minimal_link_preview(url))
            } else {
                Err(LinkPreviewError::Failed(
                    "connection changed while preparing the link preview ask".into(),
                ))
            };
        }
        // Preference and synced flags are re-read for the effective
        // account, so a toggle or flag list landing during the wait
        // still gates this ask before anything is claimed or sent.
        if self.link_previews_now_disabled() {
            return Err(LinkPreviewError::Disabled);
        }
        let support = self.primary_link_preview_support_snapshot();
        if !support.is_none_or(|(link_preview, _)| link_preview) {
            return if options.minimal_fallback {
                Ok(minimal_link_preview(url))
            } else {
                Err(LinkPreviewError::UnsupportedByPrimary)
            };
        }
        let include_hq =
            options.include_hq_thumbnail && support.is_none_or(|(_, hq_thumbnail)| hq_thumbnail);
        let key = LinkPreviewKey {
            url: url.to_string(),
            include_hq,
        };
        // The deadline starts before preflight and sending, so session
        // setup time counts against the same budget as the wait.
        let deadline = self.runtime.monotonic_time() + timeout;
        let stanza_id = self.generate_message_id().as_str().to_string();
        let claim = state.claim(key.clone(), stanza_id.clone(), &scope);
        if matches!(claim, LinkPreviewClaim::Rejected) {
            // Another waiter may have published this URL while this
            // caller was resolving its timeout, the same race the
            // owner path rechecks after claiming. The disabled check
            // runs after the lookup, as on the owner path, so a toggle
            // landing while the cache lock is waited on still wins.
            if let Some(cached) =
                state.cache_get(&key, &scope.account, self.runtime.monotonic_time())
            {
                return if self.link_previews_now_disabled() {
                    Err(LinkPreviewError::Disabled)
                } else {
                    Ok((*cached).clone())
                };
            }
            if self.link_previews_now_disabled() {
                return Err(LinkPreviewError::Disabled);
            }
            return if options.minimal_fallback {
                Ok(minimal_link_preview(url))
            } else {
                Err(LinkPreviewError::Failed(
                    "too many link preview requests are already pending".into(),
                ))
            };
        }
        let owner = matches!(claim, LinkPreviewClaim::Owner(_));
        let entry = claim.entry();
        let _guard = PendingGuard {
            state,
            entry: Arc::clone(&entry),
            owner,
        };
        if owner {
            // Another waiter may have published the cache while this
            // caller was resolving its timeout. Recheck after claiming so
            // the race cannot send a duplicate ask.
            if let Some(cached) =
                state.cache_get(&key, &scope.account, self.runtime.monotonic_time())
            {
                state.remove_pending(&entry);
                entry.settle_without_response();
                return if self.link_previews_now_disabled() {
                    Err(LinkPreviewError::Disabled)
                } else {
                    Ok((*cached).clone())
                };
            }
            if self.link_previews_now_disabled() {
                return Err(LinkPreviewError::Disabled);
            }
            if self.link_preview_scope().generation != scope.generation {
                return if options.minimal_fallback {
                    Ok(minimal_link_preview(url))
                } else {
                    Err(LinkPreviewError::Failed(
                        "connection changed while preparing the link preview ask".into(),
                    ))
                };
            }
            // The same deadline bounds the send itself. Session preflight
            // inside the send can otherwise wait on a separate long budget
            // while the preview caller's timeout has already expired.
            let remaining = deadline.saturating_duration_since(self.runtime.monotonic_time());
            let send = wacore::runtime::timeout(&*self.runtime, remaining, async {
                let peer_target =
                    crate::pdo::self_peer_target(&self.persistence_manager.get_device_snapshot())?;
                self.ensure_e2e_sessions(std::slice::from_ref(&peer_target))
                    .await?;
                let msg = link_preview_request_message(url, include_hq);
                self.send_message_impl(
                    peer_target,
                    &msg,
                    crate::send::SendPipelineOptions {
                        request_id: Some(&stanza_id),
                        peer: true,
                        send_observer: Some(Box::new(SentMarkingObserver {
                            entry: Arc::clone(&entry),
                            client: Arc::downgrade(self),
                        })),
                        ..Default::default()
                    },
                )
                .await
            })
            .await;
            match send {
                Err(_elapsed) => {
                    return if self.link_previews_now_disabled() {
                        Err(LinkPreviewError::Disabled)
                    } else if options.minimal_fallback {
                        Ok(minimal_link_preview(url))
                    } else {
                        Err(LinkPreviewError::Timeout)
                    };
                }
                Ok(Err(error)) => {
                    return if self.link_previews_now_disabled() {
                        Err(LinkPreviewError::Disabled)
                    } else if options.minimal_fallback {
                        Ok(minimal_link_preview(url))
                    } else {
                        Err(error.into())
                    };
                }
                Ok(Ok(_)) => {}
            }
            entry.mark_sent();
        }

        match self.wait_for_pending(&entry, deadline).await {
            LinkPreviewWait::Answered(response) => {
                // A disable applied while waiting governs this ask too.
                // The request already went out and cannot be recalled, but
                // nothing is cached or attached after it.
                if self.link_previews_now_disabled() {
                    return Err(LinkPreviewError::Disabled);
                }
                let preview = Arc::new(LinkPreview::from_pdo_response(&response, url));
                state.cache_put(
                    key,
                    scope.account.clone(),
                    Arc::clone(&preview),
                    self.runtime.monotonic_time(),
                );
                state.remove_pending(&entry);
                Ok((*preview).clone())
            }
            LinkPreviewWait::TimedOut => {
                if self.link_previews_now_disabled() {
                    Err(LinkPreviewError::Disabled)
                } else if let Some(cached) =
                    state.cache_get(&key, &scope.account, self.runtime.monotonic_time())
                {
                    Ok((*cached).clone())
                } else if options.minimal_fallback {
                    Ok(minimal_link_preview(url))
                } else {
                    Err(LinkPreviewError::Timeout)
                }
            }
            LinkPreviewWait::Failed | LinkPreviewWait::Shutdown => {
                if self.link_previews_now_disabled() {
                    Err(LinkPreviewError::Disabled)
                } else if let Some(cached) =
                    state.cache_get(&key, &scope.account, self.runtime.monotonic_time())
                {
                    Ok((*cached).clone())
                } else if options.minimal_fallback {
                    Ok(minimal_link_preview(url))
                } else {
                    Err(LinkPreviewError::Failed(
                        "the primary did not answer the link preview ask".into(),
                    ))
                }
            }
        }
    }

    /// Generate a preview with a caller-supplied fetcher instead of asking
    /// the primary. The fetcher decides how the URL is fetched, subject to
    /// its own SSRF policy.
    ///
    /// The turned-off account setting gates this path exactly like the
    /// primary path: it refuses before the fetcher runs, and a toggle that
    /// lands while the fetcher is answering stops the HQ upload and the
    /// return. Attaching a preview the caller already holds through
    /// `Message::text_with_link_preview` is separate and stays ungated.
    ///
    /// When the fetcher returns original image bytes for an HQ thumbnail,
    /// this uploads them and fills in the CDN metadata. An upload that
    /// fails only drops the HQ thumbnail; the rest of the preview stands.
    /// Bytes returned without this call in between stay unuploaded, and
    /// attaching such a preview to a message ignores them. The upload
    /// runs between the two preference checks above and below it. A
    /// toggle landing while the upload is preparing or transferring
    /// does not stop that transfer, but the finished preview is still
    /// withheld, and the uploaded bytes stay unreferenced.
    pub async fn generate_link_preview_with<G: LinkPreviewGenerator>(
        &self,
        generator: &G,
        url: &str,
        options: FetchOptions,
    ) -> Result<LinkPreview, LinkPreviewError> {
        let url = url.trim();
        if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(LinkPreviewError::InvalidUrl(url.to_string()));
        }
        self.ensure_link_preview_settings().await;
        if self.link_previews_now_disabled() {
            return Err(LinkPreviewError::Disabled);
        }
        let generated = generator.generate_link_preview(url, &options).await;
        // A disable applied while the fetcher ran governs this call too,
        // ahead of the fetcher's own outcome, as on the primary path.
        if self.link_previews_now_disabled() {
            return Err(LinkPreviewError::Disabled);
        }
        let mut preview = generated?;
        if options.include_hq_thumbnail
            && let Some(bytes) = preview.hq_thumbnail_bytes.take()
        {
            let skeleton = preview.hq_thumbnail.take();
            let uploaded = self
                .upload(
                    bytes,
                    wacore::download::MediaType::LinkThumbnail,
                    crate::UploadOptions::default(),
                )
                .await;
            if let Ok(upload) = uploaded {
                preview.hq_thumbnail = Some(
                    HqThumbnail::builder()
                        .direct_path(upload.direct_path)
                        .thumb_hash(upload.file_sha256.to_vec())
                        .enc_thumb_hash(upload.file_enc_sha256.to_vec())
                        .media_key(upload.media_key.to_vec())
                        .media_key_timestamp_ms(upload.media_key_timestamp.saturating_mul(1000))
                        .maybe_width(skeleton.as_ref().and_then(|s| s.width))
                        .maybe_height(skeleton.as_ref().and_then(|s| s.height))
                        .build(),
                );
            }
        } else {
            preview.hq_thumbnail_bytes = None;
        }
        // A toggle that landed during the upload likewise keeps the
        // finished preview from reaching the caller.
        if self.link_previews_now_disabled() {
            return Err(LinkPreviewError::Disabled);
        }
        Ok(preview)
    }

    /// Send a text message with a link preview for its first URL generated
    /// by the primary phone.
    ///
    /// This is the opt-in convenience over [`Self::generate_link_preview`]
    /// plus `Message::text_with_link_preview`. When the account has
    /// previews turned off, when the text carries no usable URL outside
    /// code and spoiler spans, or when generation fails, this sends plain
    /// text exactly like [`Self::send_text`] instead of failing the send.
    /// A failure with [`LinkPreviewOptions::minimal_fallback`] unset still
    /// degrades to the minimal domain preview here, because a send that
    /// loses its preview is better than a send that does not happen.
    ///
    /// The preference is rechecked at handoff to the send pipeline. Once
    /// the message enters that pipeline, preparation and encryption run
    /// without another preference check, so this helper does not strip a
    /// preview from a message already handed off. Attaching a preview
    /// explicitly through `Message::text_with_link_preview` is separate
    /// and is not gated by the account preference at all.
    pub async fn send_text_with_link_preview(
        self: &Arc<Self>,
        to: impl Into<wacore_binary::Jid>,
        text: impl Into<String>,
        options: LinkPreviewOptions,
    ) -> Result<crate::send::SendResult, crate::send::SendError> {
        let text = text.into();
        // Settle before the disabled check: a partial record can hold
        // a stale `Some(true)` the owed backfill would correct, and
        // skipping generation on it would never start that backfill.
        let url = first_link_url(&text);
        let captured_generation = self.link_preview_scope().generation;
        if url.is_some() {
            self.ensure_link_preview_settings().await;
        }
        // A replacement connection during the backfill must not
        // inherit this send's preview ask; plain text still sends.
        if self.link_preview_scope().generation == captured_generation
            && self.app_state_settings().link_previews_disabled_snapshot() != Some(true)
            && let Some(url) = url
        {
            let mut options = options;
            options.minimal_fallback = true;
            if let Ok(preview) = self.generate_link_preview(&url, options).await
                && !self.link_previews_now_disabled()
            {
                // The generate call checked the preference before it
                // returned. Check again at handoff, so a toggle that
                // landed during generation sends plain text instead of
                // the attached preview. Manual attach through
                // text_with_link_preview stays ungated by design.
                let message = <wa::Message as wacore::proto_helpers::MessageBuilderExt>::text_with_link_preview(
                    text,
                    Some(preview),
                );
                return self.send_message(to, message).await;
            }
        }
        self.send_text(to, text).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retained_bytes(state: &LinkPreviewState) -> usize {
        state.pending_count() + state.cache_stats().1
    }

    fn scope(generation: u64) -> LinkPreviewScope {
        LinkPreviewScope {
            account: "pn:15551234567".into(),
            generation,
            pn_user: Some("15551234567".to_string()),
        }
    }

    fn key(url: &str) -> LinkPreviewKey {
        LinkPreviewKey {
            url: url.into(),
            include_hq: true,
        }
    }

    fn test_preview(url: &str) -> Arc<LinkPreview> {
        Arc::new(
            LinkPreview::builder()
                .url(url.to_string())
                .title("T")
                .build(),
        )
    }

    #[test]
    fn claim_coalesces_identical_asks_and_retention_returns_to_zero() {
        let state = LinkPreviewState::default();
        let first = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let second = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));
        assert!(matches!(first, LinkPreviewClaim::Owner(_)));
        assert!(matches!(second, LinkPreviewClaim::Attached(_)));
        assert!(Arc::ptr_eq(&first.entry(), &second.entry()));
        assert_eq!(state.pending_count(), 1);
        assert!(retained_bytes(&state) > 0);

        state.abandon(&first.entry(), true);
        state.abandon(&second.entry(), false);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn a_later_generation_does_not_attach_to_a_stale_ask() {
        let state = LinkPreviewState::default();
        let first = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let second = state.claim(key("https://example.com/a"), "s2".into(), &scope(2));
        assert!(matches!(second, LinkPreviewClaim::Owner(_)));
        assert!(!Arc::ptr_eq(&first.entry(), &second.entry()));
        assert_eq!(state.pending_count(), 2);

        // The stale ask's answer settles it without a response, and the new
        // ask stays untouched.
        let mut response = PdoLinkPreviewResponse::default();
        response.url = Some("https://example.com/a".into());
        assert!(!state.complete("s1", &response, &scope(2)));
        assert_eq!(state.pending_count(), 1);
        assert!(state.complete("s2", &response, &scope(2)));
        // Answered but not yet published to the cache: the claim remains
        // until its owner removes it.
        assert_eq!(state.pending_count(), 1);
        state.abandon(&first.entry(), false);
        state.abandon(&second.entry(), true);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn answered_claim_stays_claimable_until_cache_publication() {
        let state = LinkPreviewState::default();
        let owner = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let mut response = PdoLinkPreviewResponse::default();
        response.title = Some("T".into());
        assert!(state.complete("s1", &response, &scope(1)));

        // A caller arriving between dispatch and cache publication
        // attaches to the answered ask instead of sending a second one.
        let late = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));
        assert!(matches!(late, LinkPreviewClaim::Attached(_)));
        let late_entry = late.entry();
        let inner = late_entry.inner.lock().unwrap();
        assert!(inner.settled);
        assert!(inner.response.is_some());
        drop(inner);

        state.remove_pending(&owner.entry());
        assert_eq!(state.pending_count(), 0);
        state.abandon(&owner.entry(), true);
        state.abandon(&late_entry, false);
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn repeated_round_trips_leave_no_pending_behind() {
        let state = LinkPreviewState::default();
        let response = PdoLinkPreviewResponse::default();
        for round in 0..3 {
            let stanza = format!("s{round}");
            let claim = state.claim(key("https://example.com/a"), stanza.clone(), &scope(1));
            assert!(matches!(claim, LinkPreviewClaim::Owner(_)));
            assert!(state.complete(&stanza, &response, &scope(1)));
            state.abandon(&claim.entry(), true);
            assert_eq!(state.pending_count(), 0);
        }
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn timeout_leave_keeps_the_ask_for_remaining_waiters() {
        let state = LinkPreviewState::default();
        let first = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let second = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));
        state.abandon(&first.entry(), false);
        assert_eq!(
            state.pending_count(),
            1,
            "one waiter left, so the ask stays claimable"
        );
        state.abandon(&second.entry(), false);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn abandoning_the_owner_settles_attached_waiters_and_frees_the_ask() {
        let state = LinkPreviewState::default();
        let owner = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let attached = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));
        assert!(matches!(attached, LinkPreviewClaim::Attached(_)));

        // The owner's future was dropped before any answer arrived.
        state.abandon(&owner.entry(), true);
        assert_eq!(state.pending_count(), 0);
        let attached_entry = attached.entry();
        let inner = attached_entry.inner.lock().unwrap();
        assert!(inner.settled);
        assert!(inner.response.is_none());
        drop(inner);

        // A fresh ask for the same URL sends anew instead of attaching to
        // the abandoned claim.
        let retry = state.claim(key("https://example.com/a"), "s3".into(), &scope(1));
        assert!(matches!(retry, LinkPreviewClaim::Owner(_)));
        state.abandon(&attached.entry(), false);
        state.abandon(&retry.entry(), true);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn owner_timeout_after_send_transfers_the_ask_to_remaining_waiters() {
        let state = LinkPreviewState::default();
        let owner = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let attached = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));

        // The owner sent, then its short timeout fired. The attached
        // caller with the longer wait must not be failed by that.
        owner.entry().mark_sent();
        state.abandon(&owner.entry(), true);
        assert_eq!(state.pending_count(), 1);
        let attached_entry = attached.entry();
        {
            let inner = attached_entry.inner.lock().unwrap();
            assert!(!inner.settled, "transfer keeps the ask open");
        }

        // The phone answers the original stanza inside the attached
        // waiter's window, and the ask completes for it.
        let mut response = PdoLinkPreviewResponse::default();
        response.title = Some("Late answer".into());
        assert!(state.complete("s1", &response, &scope(1)));
        state.abandon(&attached_entry, false);
        state.remove_pending(&attached_entry);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn last_waiter_leaving_retires_an_answered_ask() {
        let state = LinkPreviewState::default();
        let owner = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let attached = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));
        owner.entry().mark_sent();
        let mut response = PdoLinkPreviewResponse::default();
        response.title = Some("T".into());
        assert!(state.complete("s1", &response, &scope(1)));

        // Owner leaves after the answer (its caller returns through the
        // disabled recheck without publishing). The attached waiter is
        // still there, so the answered ask stays claimable for it.
        state.abandon(&owner.entry(), true);
        assert_eq!(state.pending_count(), 1);

        // The last waiter leaving retires it instead of stranding the
        // response in the pending map past the cache TTL.
        state.abandon(&attached.entry(), false);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(retained_bytes(&state), 0);

        // A later caller sends anew rather than reusing the old response.
        let retry = state.claim(key("https://example.com/a"), "s3".into(), &scope(1));
        assert!(matches!(retry, LinkPreviewClaim::Owner(_)));
        state.abandon(&retry.entry(), true);
    }

    #[test]
    fn a_second_answer_for_the_same_stanza_does_not_replace_the_first() {
        let state = LinkPreviewState::default();
        let owner = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let mut first = PdoLinkPreviewResponse::default();
        first.title = Some("First".into());
        let mut second = PdoLinkPreviewResponse::default();
        second.title = Some("Second".into());
        assert!(state.complete("s1", &first, &scope(1)));
        assert!(state.complete("s1", &second, &scope(1)));
        let entry = owner.entry();
        let inner = entry.inner.lock().unwrap();
        assert_eq!(
            inner.response.as_ref().and_then(|r| r.title.as_deref()),
            Some("First")
        );
        drop(inner);
        state.remove_pending(&entry);
        state.abandon(&entry, true);
        assert_eq!(state.pending_count(), 0);
    }

    #[test]
    fn socket_handoff_marks_the_ask_sent_for_transfer() {
        use wacore::socket::noise_socket::SendObserver as _;
        let state = LinkPreviewState::default();
        let owner = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let attached = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));
        let entry = owner.entry();
        // Before handoff, an owner leaving settles the ask empty.
        let early = state.claim(key("https://example.com/early"), "s3".into(), &scope(1));
        state.abandon(&early.entry(), true);
        assert_eq!(state.pending_count(), 1);

        // At handoff the socket worker owns the frame even if this caller
        // is cancelled next, so the ask transfers instead of settling.
        SentMarkingObserver {
            entry: Arc::clone(&entry),
            client: std::sync::Weak::new(),
        }
        .sending();
        state.abandon(&entry, true);
        assert_eq!(
            state.pending_count(),
            1,
            "handed-off ask survives its owner while a waiter remains"
        );
        state.abandon(&attached.entry(), false);
        assert_eq!(state.pending_count(), 0);
    }

    #[test]
    fn failed_write_after_handoff_settles_attached_waiters() {
        use wacore::socket::noise_socket::SendObserver as _;
        let state = LinkPreviewState::default();
        let owner = state.claim(key("https://example.com/a"), "s1".into(), &scope(1));
        let attached = state.claim(key("https://example.com/a"), "s2".into(), &scope(1));

        // Handoff happened, then the socket dropped the observer without
        // a successful write. Attached waiters settle empty at once.
        {
            let observer = SentMarkingObserver {
                entry: Arc::clone(&owner.entry()),
                client: std::sync::Weak::new(),
            };
            observer.sending();
        }
        let attached_entry = attached.entry();
        {
            let inner = attached_entry.inner.lock().unwrap();
            assert!(inner.settled);
            assert!(inner.response.is_none());
        }
        state.abandon(&owner.entry(), true);
        state.abandon(&attached_entry, false);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(retained_bytes(&state), 0);
    }

    #[test]
    fn cache_refreshes_do_not_grow_the_eviction_queue() {
        let state = LinkPreviewState::default();
        let now = wacore::time::Instant::now();
        let account = "pn:15551234567".to_string();
        state.cache_put(
            key("https://example.com/a"),
            account.clone(),
            test_preview("https://example.com/a"),
            now,
        );
        let (_, first_bytes) = state.cache_stats();
        let url = "https://example.com/a";
        assert_eq!(
            first_bytes,
            test_preview(url).heap_bytes()
                + size_of::<LinkPreview>()
                + 2 * (size_of::<LinkPreviewKey>() + url.len()),
            "both stored key copies count against the byte budget"
        );
        for _ in 0..200 {
            state.cache_put(
                key("https://example.com/a"),
                account.clone(),
                test_preview("https://example.com/a"),
                now,
            );
        }
        let cache = state.cache.lock().unwrap();
        assert_eq!(cache.order.len(), 1, "one queue slot per live key");
        assert_eq!(cache.entries.len(), 1);
        drop(cache);
        assert_eq!(state.cache_stats().1, first_bytes);
    }

    #[test]
    fn cache_serves_until_ttl_and_never_across_accounts() {
        let state = LinkPreviewState::default();
        let now = wacore::time::Instant::now();
        state.cache_put(
            key("https://example.com/a"),
            "pn:15551234567".into(),
            test_preview("https://example.com/a"),
            now,
        );
        assert!(
            state
                .cache_get(&key("https://example.com/a"), "pn:15551234567", now)
                .is_some()
        );
        assert!(
            state
                .cache_get(&key("https://example.com/a"), "pn:19998887777", now)
                .is_none(),
            "another account must not be served this entry"
        );
        let later = now + LINK_PREVIEW_CACHE_TTL + Duration::from_secs(1);
        assert!(
            state
                .cache_get(&key("https://example.com/a"), "pn:15551234567", later)
                .is_none(),
            "expired entries miss"
        );
        assert_eq!(state.cache_stats().0, 0);
    }

    #[test]
    fn minimal_preview_uses_domain_title_and_url_description() {
        let preview = minimal_link_preview("https://user:pw@www.example.com:8443/a?b=1");
        assert_eq!(preview.title.as_deref(), Some("www.example.com"));
        assert_eq!(
            preview.description.as_deref(),
            Some("https://user:pw@www.example.com:8443/a?b=1")
        );
        assert_eq!(
            minimal_link_preview("www.example.org/x").title.as_deref(),
            Some("www.example.org")
        );
        assert_eq!(
            minimal_link_preview("https://[2001:db8::1]/x")
                .title
                .as_deref(),
            Some("[2001:db8::1]")
        );
    }

    #[tokio::test]
    async fn disabled_account_refuses_without_building_state_or_falling_back() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .persist_link_previews_disabled(true, 120_000)
            .await
            .expect("persist disabled setting");
        let options = LinkPreviewOptions {
            minimal_fallback: true,
            ..Default::default()
        };
        let error = client
            .generate_link_preview("https://example.com/a", options)
            .await
            .expect_err("disabled previews refuse");
        assert!(matches!(error, LinkPreviewError::Disabled), "{error:?}");
        assert!(
            client.peek_link_preview_state().is_none(),
            "a refused ask builds no pending or cache state"
        );
    }

    #[tokio::test]
    async fn explicit_flag_list_without_support_refuses_or_degrades() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .persist_primary_link_preview_flags(false, false, 120_000)
            .await
            .expect("persist primary flags");
        let error = client
            .generate_link_preview("https://example.com/a", LinkPreviewOptions::default())
            .await
            .expect_err("no link_preview flag, no ask");
        assert!(
            matches!(error, LinkPreviewError::UnsupportedByPrimary),
            "{error:?}"
        );

        let preview = client
            .generate_link_preview(
                "https://example.com/a",
                LinkPreviewOptions {
                    minimal_fallback: true,
                    ..Default::default()
                },
            )
            .await
            .expect("minimal fallback degrades");
        assert_eq!(preview.title.as_deref(), Some("example.com"));
        assert!(
            client.peek_link_preview_state().is_none(),
            "degrading must not build pending state either"
        );
    }

    #[tokio::test]
    async fn tiny_deadline_bounds_the_send_preflight() {
        let client = crate::test_utils::create_test_client().await;
        let options = LinkPreviewOptions {
            timeout: Some(Duration::from_millis(1)),
            ..Default::default()
        };
        let started = client.runtime.monotonic_time();
        let result = client
            .generate_link_preview("https://example.com/a", options)
            .await;
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "send preflight must not outwait the deadline by much, took {elapsed:?}"
        );
        assert!(
            matches!(
                result,
                Err(LinkPreviewError::Timeout) | Err(LinkPreviewError::Failed(_))
            ),
            "expected a bounded failure, got {result:?}"
        );
    }

    #[tokio::test]
    async fn invalid_urls_are_refused_before_any_ask() {
        let client = crate::test_utils::create_test_client().await;
        for url in ["", "  ", "https://example.com/a b"] {
            let error = client
                .generate_link_preview(url, LinkPreviewOptions::default())
                .await
                .expect_err("invalid url");
            assert!(
                matches!(error, LinkPreviewError::InvalidUrl(_)),
                "{error:?}"
            );
        }
    }

    #[tokio::test]
    async fn cached_preview_answers_without_touching_the_primary() {
        let client = crate::test_utils::create_test_client().await;
        let key = LinkPreviewKey {
            url: "https://example.com/a".into(),
            include_hq: true,
        };
        client.link_preview_state().cache_put(
            key,
            client.link_preview_account(),
            test_preview("https://example.com/a"),
            client.runtime.monotonic_time(),
        );
        // This client has no connection, so reaching the primary would fail.
        // A cache hit returns before any of that.
        let preview = client
            .generate_link_preview("https://example.com/a", LinkPreviewOptions::default())
            .await
            .expect("cache hit");
        assert_eq!(preview.title.as_deref(), Some("T"));
    }

    #[tokio::test]
    async fn pdo_dispatch_completes_the_pending_ask_it_answers() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .process_command(wacore::store::DeviceCommand::SetId(Some(
                wacore_binary::Jid::pn("15551234567"),
            )))
            .await;
        let claim = client.link_preview_state().claim(
            key("https://example.com/a"),
            "s-dispatch".into(),
            &client.link_preview_scope(),
        );
        let mut result =
            wa::message::peer_data_operation_request_response_message::peer_data_operation_result::LinkPreviewResponse::default();
        result.url = Some("https://example.com/a".into());
        result.title = Some("From primary".into());
        let mut response = wa::message::PeerDataOperationRequestResponseMessage::default();
        response.peer_data_operation_request_type =
            Some(wa::message::PeerDataOperationRequestType::GENERATE_LINK_PREVIEW);
        response.stanza_id = Some("s-dispatch".into());
        response.peer_data_operation_result = vec![{
            let mut entry_result =
                wa::message::peer_data_operation_request_response_message::PeerDataOperationResult::default();
            entry_result.link_preview_response = waproto::protobuf::MessageField::some(result);
            entry_result
        }];

        client
            .handle_pdo_response(&response, &crate::types::message::MessageInfo::default())
            .await;

        let waited = client
            .wait_for_pending(
                &claim.entry(),
                client.runtime.monotonic_time() + Duration::from_secs(1),
            )
            .await;
        let LinkPreviewWait::Answered(answer) = waited else {
            panic!("the dispatch must answer the pending ask");
        };
        assert_eq!(answer.title.as_deref(), Some("From primary"));
        client.link_preview_state().abandon(&claim.entry(), true);
        assert_eq!(client.link_preview_state().pending_count(), 0);
    }

    #[tokio::test]
    async fn memory_report_counts_pending_and_cache_without_building_state() {
        let client = crate::test_utils::create_test_client().await;
        let report = client.memory_report().await;
        assert_eq!(report.link_preview_pending, 0);
        assert_eq!(report.link_preview_cache.entries, 0);

        let claim = client.link_preview_state().claim(
            key("https://example.com/a"),
            "s-report".into(),
            &client.link_preview_scope(),
        );
        client.link_preview_state().cache_put(
            key("https://example.com/a"),
            client.link_preview_account(),
            test_preview("https://example.com/a"),
            client.runtime.monotonic_time(),
        );
        let report = client.memory_report().await;
        assert_eq!(report.link_preview_pending, 1);
        assert_eq!(report.link_preview_cache.entries, 1);
        assert!(report.link_preview_cache.bytes > 0);

        client.link_preview_state().abandon(&claim.entry(), true);
        assert_eq!(client.memory_report().await.link_preview_pending, 0);
    }

    struct FakeGenerator {
        preview: LinkPreview,
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl LinkPreviewGenerator for FakeGenerator {
        async fn generate_link_preview(
            &self,
            _url: &str,
            _options: &FetchOptions,
        ) -> Result<LinkPreview, LinkPreviewError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.preview.clone())
        }
    }

    /// A fetcher that turns previews off mid-flight, the way a toggle
    /// synced from another device would land during generation.
    struct TogglingGenerator {
        client: Arc<Client>,
        preview: LinkPreview,
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl LinkPreviewGenerator for TogglingGenerator {
        async fn generate_link_preview(
            &self,
            _url: &str,
            _options: &FetchOptions,
        ) -> Result<LinkPreview, LinkPreviewError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.client
                .persistence_manager
                .persist_link_previews_disabled(true, 200_000)
                .await
                .expect("persist disabled setting");
            Ok(self.preview.clone())
        }
    }

    #[tokio::test]
    async fn generate_with_opt_out_during_generation_skips_the_upload() {
        let client = crate::test_utils::create_test_client().await;
        let generator = TogglingGenerator {
            client: Arc::clone(&client),
            preview: LinkPreview::builder()
                .url("https://example.com/a")
                .title("Fetched")
                .hq_thumbnail_bytes(vec![0xFF, 0xD8, 0xFF, 0xE0])
                .hq_thumbnail(HqThumbnail::builder().width(640u32).height(480u32).build())
                .build(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let error = client
            .generate_link_preview_with(
                &generator,
                "https://example.com/a",
                FetchOptions::default(),
            )
            .await
            .expect_err("opt-out during generation refuses");
        assert!(matches!(error, LinkPreviewError::Disabled), "{error:?}");
        assert_eq!(generator.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn manual_attach_ignores_the_account_preference() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .persist_link_previews_disabled(true, 200_000)
            .await
            .expect("persist disabled setting");
        assert!(client.link_previews_now_disabled());
        let preview = LinkPreview::builder()
            .url("https://example.com/a")
            .title("Manual")
            .build();
        let message =
            <wa::Message as wacore::proto_helpers::MessageBuilderExt>::text_with_link_preview(
                "see https://example.com/a",
                Some(preview),
            );
        let ext = message
            .extended_text_message
            .as_option()
            .expect("manual preview attaches");
        assert_eq!(ext.title.as_deref(), Some("Manual"));
        assert_eq!(ext.matched_text.as_deref(), Some("https://example.com/a"));
    }

    #[tokio::test]
    async fn generate_with_returns_the_fetcher_preview_untouched_without_bytes() {
        let client = crate::test_utils::create_test_client().await;
        let generator = FakeGenerator {
            preview: LinkPreview::builder()
                .url("https://example.com/a")
                .title("Fetched")
                .jpeg_thumbnail(vec![0xFF, 0xD8])
                .build(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let preview = client
            .generate_link_preview_with(
                &generator,
                "https://example.com/a",
                FetchOptions::default(),
            )
            .await
            .expect("fetcher preview");
        assert_eq!(preview.title.as_deref(), Some("Fetched"));
        assert_eq!(
            preview.jpeg_thumbnail.as_deref(),
            Some([0xFF, 0xD8].as_slice())
        );
        assert_eq!(generator.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn generate_with_drops_hq_bytes_when_upload_fails() {
        let client = crate::test_utils::create_test_client().await;
        let generator = FakeGenerator {
            preview: LinkPreview::builder()
                .url("https://example.com/a")
                .title("Fetched")
                .hq_thumbnail_bytes(vec![0xFF, 0xD8, 0xFF, 0xE0])
                .hq_thumbnail(HqThumbnail::builder().width(640u32).height(480u32).build())
                .build(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        // The test client has no media connection, so the HQ upload fails.
        // The preview must survive without HQ and without the raw bytes.
        let preview = client
            .generate_link_preview_with(
                &generator,
                "https://example.com/a",
                FetchOptions::default(),
            )
            .await
            .expect("preview survives a failed HQ upload");
        assert_eq!(preview.title.as_deref(), Some("Fetched"));
        assert!(preview.hq_thumbnail.is_none());
        assert!(preview.hq_thumbnail_bytes.is_none());
    }

    #[tokio::test]
    async fn generate_with_refuses_invalid_urls_without_calling_the_generator() {
        let client = crate::test_utils::create_test_client().await;
        let generator = FakeGenerator {
            preview: LinkPreview::builder().url("https://example.com/").build(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let error = client
            .generate_link_preview_with(&generator, "not a url", FetchOptions::default())
            .await
            .expect_err("invalid url");
        assert!(matches!(error, LinkPreviewError::InvalidUrl(_)));
        assert_eq!(generator.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn generate_with_refuses_disabled_account_without_calling_the_generator() {
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .persist_link_previews_disabled(true, 120_000)
            .await
            .expect("persist disabled setting");
        let generator = FakeGenerator {
            preview: LinkPreview::builder().url("https://example.com/").build(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let error = client
            .generate_link_preview_with(
                &generator,
                "https://example.com/a",
                FetchOptions::default(),
            )
            .await
            .expect_err("disabled previews refuse");
        assert!(matches!(error, LinkPreviewError::Disabled), "{error:?}");
        assert_eq!(
            generator.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the fetcher must not run for a turned-off account"
        );
    }

    #[test]
    fn first_link_url_picks_the_first_real_url() {
        assert_eq!(
            first_link_url("see https://example.com/a and https://example.com/b").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(first_link_url("no links here"), None);
        assert_eq!(first_link_url("http://"), None);
        assert_eq!(
            first_link_url("See HTTPS://example.com/A").as_deref(),
            Some("HTTPS://example.com/A")
        );
        assert_eq!(
            first_link_url("go to WWW.EXAMPLE.COM now"),
            None,
            "bare hosts get no preview from the convenience path"
        );
    }

    #[test]
    fn first_link_url_ignores_schemes_glued_to_a_preceding_token() {
        assert_eq!(first_link_url("use shttp://example.com/a"), None);
        assert_eq!(
            first_link_url("clone git+https://example.com/repo.git"),
            None
        );
        assert_eq!(first_link_url("see 1https://example.com/a"), None);
        assert_eq!(
            first_link_url("skip shttp://example.com/a and pick https://example.com/b").as_deref(),
            Some("https://example.com/b")
        );
        // A URL nested in the rejected token's query is part of that token,
        // not the next standalone link.
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        // Delimiters and formatting markers before the scheme still start a URL.
        assert_eq!(
            first_link_url("(https://example.com/a)").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url("_https://example.com/b_").as_deref(),
            Some("https://example.com/b")
        );
        assert_eq!(
            first_link_url("-https://example.com/c").as_deref(),
            Some("https://example.com/c")
        );
        assert_eq!(
            first_link_url("path/https://example.com/d").as_deref(),
            Some("https://example.com/d")
        );
        // A rejected scheme inside an excluded span, or right before one,
        // must not consume the visible link after the span.
        assert_eq!(
            first_link_url("||shttp://example.com/a||https://example.org/b").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("||git+https://example.com/repo||https://example.org/open").as_deref(),
            Some("https://example.org/open")
        );
        assert_eq!(
            first_link_url("`shttp://example.com/a`https://example.org/b").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("shttp://example.com/a||hidden||https://example.org/b").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("shttp://example.com/a`hidden`https://example.org/b").as_deref(),
            Some("https://example.org/b")
        );
        // Adjacent bracketed groups are separate tokens: the second group
        // is not part of the rejected token's query.
        assert_eq!(
            first_link_url("(shttp://example.com/a)(https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("[shttp://example.com/a][https://example.org/b]").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("{shttp://example.com/a}{https://example.org/b}").as_deref(),
            Some("https://example.org/b")
        );
        // Balanced brackets inside the rejected token do not end it, so a
        // URL nested after them is still part of that token.
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo_(v1)?docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        // A closing bracket with no enclosing group is literal query text,
        // even when an earlier group in the message is already closed or
        // the opener sits inside a code span.
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?q=:)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "(see docs) git+https://example.com/repo?q=:)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "`(` git+https://example.com/repo?q=:)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        // The enclosing group need not wrap only the token itself.
        assert_eq!(
            first_link_url("(see shttp://example.com/a)(https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        // A stray closing bracket right before a bracketed group still
        // separates that group from the rejected token.
        assert_eq!(
            first_link_url("shttp://example.com/a](https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("shttp://example.com/a](see https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        // Brackets that both belong to the rejected token's query do not
        // separate a link group from it.
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?q=:)(x)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        // A bracketed group holding a rejected address still separates
        // the group after it.
        assert_eq!(
            first_link_url("shttp://a](shttp://b)(https://example.org/c)").as_deref(),
            Some("https://example.org/c")
        );
        assert_eq!(
            first_link_url("shttp://a](path/https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        // A glued address group inside a query, followed by more query,
        // does not separate the nested link from the rejected token.
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?q=:)(shttp://b)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?q=:)(docs=https://example.org/guide) https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("shttp://a](shttp://b/release(v1))(https://example.org/c)").as_deref(),
            Some("https://example.org/c")
        );
        assert_eq!(
            first_link_url("shttp://a](shttp://b),https://example.org/c").as_deref(),
            Some("https://example.org/c")
        );
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?q=:)(x=shttp://b)(y=shttp://c)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("shttp://a](shttp://b?q=x|y)(https://example.org/c)").as_deref(),
            Some("https://example.org/c")
        );
        assert_eq!(
            first_link_url("shttp://a](see:https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?q=:)(docs=release(v1)/https://example.org/guide) https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo:)(shttp://b)?https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("shttp://a](shttp://b)(path/shttp://c)(https://example.org/d)")
                .as_deref(),
            Some("https://example.org/d")
        );
        assert_eq!(
            first_link_url("shttp://a](x=shttp://b)(https://z)").as_deref(),
            Some("https://z")
        );
        assert_eq!(
            first_link_url("git+https://example.com/repo?q=:)(x=shttp://b)(https://z)").as_deref(),
            Some("https://z")
        );
        assert_eq!(
            first_link_url("shttp://a](x\u{2003}https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(x)(shttp://b)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(ref:https://example.org/guide)&mode=raw https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("shttp://a]([#docs]/https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("shttp://a](docs=https://example.org/b),https://example.net/c")
                .as_deref(),
            Some("https://example.net/c")
        );
        assert_eq!(
            first_link_url("shttp://a](docs=https://example.org/b)(https://example.net/c)")
                .as_deref(),
            Some("https://example.net/c")
        );
        assert_eq!(
            first_link_url(
                "git+https://example.com/repo?q=:)(x),https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)([docs=/https://example.org/guide])&mode=raw https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("git+https://example.com/repo#readme](see:https://example.org/b)")
                .as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("shttp://a?mode=raw](shttp://b),https://example.org/c").as_deref(),
            Some("https://example.org/c")
        );
        assert_eq!(
            first_link_url("shttp://a?mode=raw](shttp://b)(shttp://c)(https://example.org/c)")
                .as_deref(),
            Some("https://example.org/c")
        );
        assert_eq!(
            first_link_url("shttp://a](\u{2192}https://example.org/b)(https://example.net/c)")
                .as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("(shttp://a](x)(shttp://c)shttp://d)https://e").as_deref(),
            Some("https://e")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)((ref?https://example.org/guide))&mode=raw https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("shttp://a]([id=42]/https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(shttp://b)(shttp://c)&docs=https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "git+https://a#ref:)(label:https://example.org/guide);mode=raw https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "[shttp://a)(x](shttp://b?q=]&docs=https://example.org/guide) https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        // Adjacent bracketed links are not concatenated into one preview.
        assert_eq!(
            first_link_url("(https://example.org/b)(https://example.net/c)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(docs=[id=42]/https://example.org/guide)&mode=raw https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("shttp://a](x)(see:https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "shttp://a](shttp://b)(docs=https://example.org/guide)(https://example.net/news)"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(shttp://b)(x),https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "git+https://a#readme](see:https://example.org/b); https://example.net/news"
            )
            .as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("https://example.org/a)(v1)/b").as_deref(),
            Some("https://example.org/a)(v1)/b")
        );
        assert_eq!(
            first_link_url("He typed \"(\" and sent https://example.org/a)b").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url("(shttp://a?q=x)(note)https://example.org/b https://example.net/news")
                .as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("(shttp://a)(note) https://example.org/a)b").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url("He typed '(' then https://example.org/search?q=:)&page=2").as_deref(),
            Some("https://example.org/search?q=:)&page=2")
        );
        assert_eq!(
            first_link_url("shttp://a#ref?x](see:https://example.org/b) https://example.net/news")
                .as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("https://example.org/search?q=:)(https://example.net/guide)&page=2")
                .as_deref(),
            Some("https://example.org/search?q=:)(https://example.net/guide)&page=2")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(note)(ref:https://example.org/guide)&mode=raw https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url("\"(shttp://a)https://example.org/b\"").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("He typed '(draft' then (shttp://a)https://example.org/b").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "git+https://a#ref?x=:)(note),https://example.org/guide https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "https://example.org/search?q=:)(note)(https://example.net/guide)&page=2"
            )
            .as_deref(),
            Some("https://example.org/search?q=:)(note)(https://example.net/guide)&page=2")
        );
        assert_eq!(
            first_link_url(
                "git+https://a#readme](see:https://example.org/b);\u{a0}https://example.net/news"
            )
            .as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("(He wrote \"draft)\" then shttp://a)https://example.org/b").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "https://example.org/a#section:)(label:https://example.net/guide)/details"
            )
            .as_deref(),
            Some("https://example.org/a#section:)(label:https://example.net/guide)/details")
        );
        assert_eq!(
            first_link_url("shttp://a?mode=raw](note)(see:https://example.org/b)").as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url(
                "https://example.org/search?q=:)(shttp://b),https://example.net/guide&page=2"
            )
            .as_deref(),
            Some("https://example.org/search?q=:)(shttp://b),https://example.net/guide&page=2")
        );
        assert_eq!(
            first_link_url("https://example.org/(draft?q=1))(https://example.net/guide)&page=2")
                .as_deref(),
            Some("https://example.org/(draft?q=1))(https://example.net/guide)&page=2")
        );
        assert_eq!(
            first_link_url(
                "git+https://a#readme](see:https://example.org/b & more) https://example.net/news"
            )
            .as_deref(),
            Some("https://example.org/b")
        );
        assert_eq!(
            first_link_url("(https://example.org/search?q=:)&page=2)").as_deref(),
            Some("https://example.org/search?q=:)&page=2")
        );
        assert_eq!(
            first_link_url("He typed:\u{a0}'(draft' then https://example.org/a)b").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url("(\"shttp://a\")\"https://example.org/a)b\"").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(label:https://example.org/guide)(note)&mode=raw https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "https://example.org/search?q=rust](shttp://b),https://example.net/guide"
            )
            .as_deref(),
            Some("https://example.org/search?q=rust")
        );
        assert_eq!(
            first_link_url("https://example.org/a#s](see:https://example.net/guide)").as_deref(),
            Some("https://example.org/a#s")
        );
        assert_eq!(
            first_link_url("(\"http://\")\"https://example.org/a)b\"").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url("https://a#x](see:https://b`(x)`").as_deref(),
            Some("https://a#x")
        );
        assert_eq!(
            first_link_url(
                "https://example.org/search?q=:)(label:https://example.net/guide)(shttp://b)&page=2"
            )
            .as_deref(),
            Some(
                "https://example.org/search?q=:)(label:https://example.net/guide)(shttp://b)&page=2"
            )
        );
        assert_eq!(
            first_link_url(
                "https://example.org/search?q=:)(shttp://b),https://[2001:db8::1]/guide&page=2"
            )
            .as_deref(),
            Some("https://example.org/search?q=:)(shttp://b),https://[2001:db8::1]/guide&page=2")
        );
        assert_eq!(
            first_link_url("He wrote \" (draft\" then https://example.org/a)b").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url("(https://example.org/a?x=1)&more").as_deref(),
            Some("https://example.org/a?x=1")
        );
        assert_eq!(
            first_link_url("He typed?'(' then https://example.org/a)b").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url(
                "git+https://a?q=:)(ref:https://example.org/guide]&mode=raw) https://example.net/news"
            )
            .as_deref(),
            Some("https://example.net/news")
        );
        assert_eq!(
            first_link_url(
                "https://example.org/search?q=rust](note),https://example.net/guide(v1)?lang=en&mode=raw"
            )
            .as_deref(),
            Some("https://example.org/search?q=rust")
        );
        assert_eq!(
            first_link_url("(\"shttp://a?\")\"https://example.org/a)b\"").as_deref(),
            Some("https://example.org/a)b")
        );
        assert_eq!(
            first_link_url("Results (use https://example.org/search?q=:)&page=2 to reproduce).")
                .as_deref(),
            Some("https://example.org/search?q=:)&page=2")
        );
        assert_eq!(
            first_link_url("https://example.org/a hello \u{1f44b}").as_deref(),
            Some("https://example.org/a")
        );
        assert_eq!(
            first_link_url("(https://example.org/a?x=1)&more later)").as_deref(),
            Some("https://example.org/a?x=1")
        );
        assert_eq!(
            first_link_url("(https://example.org/search?q=:)&docs=https://example.net/guide)")
                .as_deref(),
            Some("https://example.org/search?q=:)&docs=https://example.net/guide")
        );
        assert_eq!(
            first_link_url(
                "https://example.org/search?q=:)(https://example.net/guide?tag=[)&page=2"
            )
            .as_deref(),
            Some("https://example.org/search?q=:)(https://example.net/guide?tag=[)&page=2")
        );
        // A bracket inside an earlier rejected address does not enclose
        // the next rejected token.
        assert_eq!(
            first_link_url(
                "clone git+https://a?q=( then use shttp://b?q=:)&docs=https://c/guide and https://d/news"
            )
            .as_deref(),
            Some("https://d/news")
        );
    }

    #[test]
    fn first_link_url_skips_code_and_spoiler_spans() {
        assert_eq!(
            first_link_url("run `curl https://example.com/a` then https://example.com/b")
                .as_deref(),
            Some("https://example.com/b")
        );
        assert_eq!(
            first_link_url("||https://example.com/secret|| https://example.com/open").as_deref(),
            Some("https://example.com/open")
        );
        assert_eq!(
            first_link_url("```\nhttps://example.com/in-fence\n```\nhttps://example.com/after"),
            Some("https://example.com/after".to_string())
        );
        assert_eq!(first_link_url("only `https://example.com/code`"), None);
        assert_eq!(first_link_url("only ||https://example.com/hidden||"), None);
        // An unmatched backtick is literal text, so the spoiler after it
        // is still excluded and the open URL wins.
        assert_eq!(
            first_link_url("stray ` then ||https://example.com/hidden|| https://example.com/open")
                .as_deref(),
            Some("https://example.com/open")
        );
        // Many excluded spans in a row still leave the visible URL after
        // them as the pick.
        assert_eq!(
            first_link_url("run `http://x` then `http://y` then https://example.com/open")
                .as_deref(),
            Some("https://example.com/open")
        );
        // An excluded span attached to the URL with no delimiter between
        // them ends the candidate where the span begins.
        assert_eq!(
            first_link_url("https://example.com/a||secret||").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url("https://example.com/a`secret`").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url(&"http://`x`".repeat(4)),
            None,
            "repeated scheme-only candidates bounded by code spans find no URL"
        );
    }

    #[test]
    fn first_link_url_peels_matching_formatting_markers() {
        assert_eq!(
            first_link_url("*https://example.com/a*").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url("see _https://example.com/b_ now").as_deref(),
            Some("https://example.com/b")
        );
        assert_eq!(
            first_link_url("~https://example.com/c~").as_deref(),
            Some("https://example.com/c")
        );
        // Punctuation inside the closing marker is still sentence punctuation.
        assert_eq!(
            first_link_url("*https://example.com/a.*").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url("(*https://example.com/a*)").as_deref(),
            Some("https://example.com/a")
        );
        // A trailing marker that is part of the path stays when the URL is
        // not opened by the same marker.
        assert_eq!(
            first_link_url("https://example.com/a*").as_deref(),
            Some("https://example.com/a*")
        );
        // One closing marker is peeled; a path ending in the marker keeps it.
        assert_eq!(
            first_link_url("*https://example.com/*").as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(
            first_link_url("*https://example.com/**").as_deref(),
            Some("https://example.com/*")
        );
        // A different trailing marker is not the closer of this span.
        assert_eq!(
            first_link_url("*https://example.com/a_").as_deref(),
            Some("https://example.com/a_")
        );
    }

    #[test]
    fn first_link_url_formatting_marker_boundary_is_conservative() {
        // Only start, whitespace, and listed opening delimiters peel. A
        // marker after a letter, a combining mark, or a path/query sign
        // stays literal, as does a nested marker run.
        let cases = [
            ("*https://example.com/a*", Some("https://example.com/a")),
            ("see *https://example.com/a*", Some("https://example.com/a")),
            (
                "veja\u{00a0}*https://example.com/a*",
                Some("https://example.com/a"),
            ),
            ("(*https://example.com/a*)", Some("https://example.com/a")),
            (
                "prefix_https://example.com/file_",
                Some("https://example.com/file_"),
            ),
            (
                "ola\u{0301}*https://example.com/a*",
                Some("https://example.com/a*"),
            ),
            (
                "path/*https://example.com/a*",
                Some("https://example.com/a*"),
            ),
            (
                "path\\*https://example.com/a*",
                Some("https://example.com/a*"),
            ),
            (
                "100%*https://example.com/a*",
                Some("https://example.com/a*"),
            ),
            ("_*https://example.com/a*_", Some("https://example.com/a*_")),
        ];
        for (input, expected) in cases {
            assert_eq!(
                first_link_url(input).as_deref(),
                expected,
                "input={input:?}"
            );
        }
    }

    #[test]
    fn first_link_url_trims_trailing_punctuation() {
        assert_eq!(
            first_link_url("look at https://example.com/a.").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url("(see https://example.com/a)").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url("wiki https://example.com/a_(b) end").as_deref(),
            Some("https://example.com/a_(b)")
        );
        assert_eq!(
            first_link_url("wow https://example.com/a!").as_deref(),
            Some("https://example.com/a")
        );
        // A long run of unmatched closers trims to the bare URL, and a
        // balanced trailing pair stays.
        assert_eq!(
            first_link_url(&format!("https://example.com/a{} end", ")".repeat(64))).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            first_link_url("https://example.com/a[b] end").as_deref(),
            Some("https://example.com/a[b]")
        );
    }

    #[test]
    fn queued_observer_transfers_the_ask_and_drop_settles_it() {
        let state = LinkPreviewState::default();
        let queued_claim = state.claim(key("https://example.com/a"), "s-queued".into(), &scope(1));
        let queued_entry = queued_claim.entry();
        let observer = SentMarkingObserver {
            entry: Arc::clone(&queued_entry),
            client: std::sync::Weak::new(),
        };
        <SentMarkingObserver as wacore::socket::noise_socket::SendObserver>::queued(&observer);
        // An attached waiter keeps the transferred ask pending after
        // the owner leaves, with the original stanza still completing.
        let _attached = state.claim(key("https://example.com/a"), "s-waiter".into(), &scope(1));
        state.abandon(&queued_entry, true);
        assert_eq!(
            state.pending_count(),
            1,
            "the original entry stays pending for its waiter"
        );
        assert!(
            !queued_entry
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .settled,
            "a queued ask transfers to its waiters instead of retiring empty"
        );
        assert!(
            state.complete("s-queued", &PdoLinkPreviewResponse::default(), &scope(1)),
            "the phone answer still finds the transferred entry"
        );
        drop(observer);
        let inner = queued_entry
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(inner.settled, "the completed ask stays settled");
        assert!(
            inner.response.is_some(),
            "observer drop must not clear the completed answer"
        );
        drop(inner);

        // Isolated control state: the queued scenario above keeps its
        // completed entry in the first state's map through the attached
        // claim, and a claim here must not attach to it.
        let plain_state = LinkPreviewState::default();
        let plain_claim =
            plain_state.claim(key("https://example.com/a"), "s-plain".into(), &scope(1));
        assert!(
            matches!(plain_claim, LinkPreviewClaim::Owner(_)),
            "the control claim owns a fresh entry"
        );
        let plain_entry = plain_claim.entry();
        plain_state.abandon(&plain_entry, true);
        {
            let inner = plain_entry
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert!(
                inner.settled,
                "an ask that never reached the socket retires empty"
            );
            assert!(
                inner.response.is_none(),
                "the retired ask holds no response"
            );
        }
        assert_eq!(plain_state.pending_count(), 0);
    }

    #[test]
    fn observer_discards_the_frame_only_when_no_waiter_remains() {
        use wacore::socket::noise_socket::SendObserver as _;
        let state = LinkPreviewState::default();
        let claim = state.claim(key("https://example.com/a"), "s-discard".into(), &scope(1));
        let entry = claim.entry();
        let observer = SentMarkingObserver {
            entry: Arc::clone(&entry),
            client: std::sync::Weak::new(),
        };
        observer.queued();
        assert!(
            !observer.should_discard(),
            "the owner still waits, so the queued frame must send"
        );
        let _attached = state.claim(key("https://example.com/a"), "s-attached".into(), &scope(1));
        state.abandon(&entry, true);
        assert!(
            !observer.should_discard(),
            "an attached waiter keeps the queued frame useful after the owner leaves"
        );
        state.abandon(&entry, false);
        assert!(
            observer.should_discard(),
            "with no waiter left, the queued frame is discarded instead of sent"
        );
    }

    #[test]
    fn pn_to_lid_transition_preserves_the_in_flight_ask() {
        let state = LinkPreviewState::default();
        let claim = state.claim(key("https://example.com/a"), "s-lid".into(), &scope(1));
        assert!(matches!(claim, LinkPreviewClaim::Owner(_)));
        let lid_scope = LinkPreviewScope {
            account: "lid:999888777".into(),
            generation: 1,
            pn_user: Some("15551234567".to_string()),
        };
        assert!(
            state.complete("s-lid", &PdoLinkPreviewResponse::default(), &lid_scope),
            "the same phone identity in the same generation completes across the label change"
        );

        let other_claim = state.claim(key("https://example.com/b"), "s-other".into(), &scope(1));
        let other_entry = other_claim.entry();
        let wrong_pn_scope = LinkPreviewScope {
            account: "lid:999888777".into(),
            generation: 1,
            pn_user: Some("19998887777".to_string()),
        };
        assert!(
            !state.complete(
                "s-other",
                &PdoLinkPreviewResponse::default(),
                &wrong_pn_scope
            ),
            "a different phone identity never completes the ask"
        );
        assert!(
            other_entry
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .settled,
            "the mismatched answer retires the ask empty"
        );

        let same_label_claim = state.claim(
            key("https://example.com/c"),
            "s-same-label".into(),
            &scope(1),
        );
        assert!(matches!(same_label_claim, LinkPreviewClaim::Owner(_)));
        let same_label_wrong_pn = LinkPreviewScope {
            account: "pn:15551234567".into(),
            generation: 1,
            pn_user: Some("19998887777".to_string()),
        };
        assert!(
            !state.complete(
                "s-same-label",
                &PdoLinkPreviewResponse::default(),
                &same_label_wrong_pn
            ),
            "an equal label never overrides a different known phone identity"
        );

        let lid_claim_scope = LinkPreviewScope {
            account: "lid:111222333".into(),
            generation: 1,
            pn_user: Some("15551234567".to_string()),
        };
        let lid_claim = state.claim(
            key("https://example.com/d"),
            "s-lid-label".into(),
            &lid_claim_scope,
        );
        assert!(matches!(lid_claim, LinkPreviewClaim::Owner(_)));
        let other_lid_scope = LinkPreviewScope {
            account: "lid:999888777".into(),
            generation: 1,
            pn_user: Some("15551234567".to_string()),
        };
        assert!(
            !state.complete(
                "s-lid-label",
                &PdoLinkPreviewResponse::default(),
                &other_lid_scope
            ),
            "two distinct lid labels never match, even with the same phone identity"
        );

        let empty_scope = LinkPreviewScope {
            account: String::new(),
            generation: 1,
            pn_user: None,
        };
        let empty_claim = state.claim(key("https://example.com/e"), "s-empty".into(), &empty_scope);
        assert!(matches!(empty_claim, LinkPreviewClaim::Owner(_)));
        assert!(
            !state.complete("s-empty", &PdoLinkPreviewResponse::default(), &empty_scope),
            "empty labels never count as the same account"
        );
    }

    #[test]
    fn claim_at_capacity_rejects_without_evicting_admitted_work() {
        let state = LinkPreviewState::default();
        for index in 0..MAX_PENDING_LINK_PREVIEWS {
            let claim = state.claim(
                key(&format!("https://example.com/{index}")),
                format!("s-{index}"),
                &scope(1),
            );
            assert!(matches!(claim, LinkPreviewClaim::Owner(_)));
        }
        let rejected = state.claim(key("https://example.com/new"), "s-new".into(), &scope(1));
        assert!(matches!(rejected, LinkPreviewClaim::Rejected));
        assert_eq!(state.pending_count(), MAX_PENDING_LINK_PREVIEWS);
        let attached = state.claim(key("https://example.com/0"), "s-again".into(), &scope(1));
        assert!(
            matches!(attached, LinkPreviewClaim::Attached(_)),
            "coalescing onto an admitted ask still works at capacity"
        );
    }

    #[test]
    fn stale_generation_entries_do_not_block_new_claims() {
        let state = LinkPreviewState::default();
        let mut first_entry = None;
        for index in 0..MAX_PENDING_LINK_PREVIEWS {
            let claim = state.claim(
                key(&format!("https://example.com/{index}")),
                format!("s-{index}"),
                &scope(1),
            );
            assert!(matches!(claim, LinkPreviewClaim::Owner(_)));
            if index == 0 {
                first_entry = Some(claim.entry());
            }
        }
        let fresh = state.claim(key("https://example.com/new"), "s-gen2".into(), &scope(2));
        assert!(
            matches!(fresh, LinkPreviewClaim::Owner(_)),
            "a new generation is admitted once stale entries retire"
        );
        assert_eq!(state.pending_count(), 1);
        let first_entry = first_entry.expect("first entry captured");
        {
            let inner = first_entry
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert!(inner.settled, "stale entry settles empty");
            assert!(inner.response.is_none(), "stale entry holds no response");
        }

        // A claimant captured under the older generation must not retire
        // live newer-generation work to make room for itself.
        let newer_state = LinkPreviewState::default();
        let mut newer_first = None;
        for index in 0..MAX_PENDING_LINK_PREVIEWS {
            let claim = newer_state.claim(
                key(&format!("https://example.com/{index}")),
                format!("s-{index}"),
                &scope(2),
            );
            assert!(matches!(claim, LinkPreviewClaim::Owner(_)));
            if index == 0 {
                newer_first = Some(claim.entry());
            }
        }
        let stale_claim =
            newer_state.claim(key("https://example.com/new"), "s-stale".into(), &scope(1));
        assert!(
            matches!(stale_claim, LinkPreviewClaim::Rejected),
            "a stale claimant is rejected at capacity"
        );
        assert_eq!(newer_state.pending_count(), MAX_PENDING_LINK_PREVIEWS);
        let newer_first = newer_first.expect("newer entry captured");
        assert!(
            !newer_first
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .settled,
            "live newer-generation work stays pending"
        );
    }

    #[tokio::test]
    async fn waiting_times_out_and_leaves_no_pending_behind() {
        let client = crate::test_utils::create_test_client().await;
        let claim = client.link_preview_state().claim(
            key("https://example.com/a"),
            "s-timeout".into(),
            &client.link_preview_scope(),
        );
        let waited = client
            .wait_for_pending(
                &claim.entry(),
                client.runtime.monotonic_time() + Duration::from_millis(30),
            )
            .await;
        assert!(matches!(waited, LinkPreviewWait::TimedOut));
        client.link_preview_state().abandon(&claim.entry(), true);
        assert_eq!(client.link_preview_state().pending_count(), 0);
        assert_eq!(retained_bytes(client.link_preview_state()), 0);
    }

    async fn reachable_client_with_regular_version(
        version: Option<u64>,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client
            .persistence_manager
            .process_command(wacore::store::DeviceCommand::SetId(Some(
                wacore_binary::Jid::pn("15551234567"),
            )))
            .await;
        if let Some(version) = version {
            client
                .persistence_manager
                .backend()
                .set_version(
                    "regular",
                    wacore::appstate::hash::HashState {
                        version,
                        bootstrapped: true,
                        ..Default::default()
                    },
                )
                .await
                .expect("persist regular version");
        }
        (client, transport)
    }

    /// Answer the next IQ as an empty `regular` collection and return the
    /// collection node that was asked for.
    async fn answer_regular_sync(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        frame: usize,
    ) -> wacore_binary::node::Node {
        let sent = crate::test_utils::decode_sent_iq(transport, frame).await;
        let node = sent.get().to_owned();
        let collection = node
            .get_optional_child_by_tag(&["sync", "collection"])
            .expect("the request asks about a collection")
            .clone();
        let id = node
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            client,
            &id,
            &crate::client::batch_result(&id, &[("regular", None)]),
        )
        .await;
        collection
    }

    fn asked_for_snapshot(collection: &wacore_binary::node::Node) -> bool {
        collection
            .attrs()
            .optional_string("return_snapshot")
            .as_deref()
            == Some("true")
    }

    #[tokio::test]
    async fn first_async_use_replays_regular_once_and_marks_the_bootstrap() {
        let (client, transport) = reachable_client_with_regular_version(Some(42)).await;
        assert!(!client.link_preview_settings_bootstrapped());

        let ensure = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.ensure_link_preview_settings().await })
        };
        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(
            asked_for_snapshot(&collection),
            "the backfill replays the whole collection"
        );
        ensure.await.expect("ensure task");
        assert!(
            client.link_preview_settings_bootstrapped(),
            "the replay settles the bootstrap"
        );

        // Settled: a later use asks for nothing. The transport would
        // record a second frame if it did.
        client.ensure_link_preview_settings().await;
        assert_eq!(transport.sent().len(), 1);
    }

    #[tokio::test]
    async fn first_sync_read_starts_one_backfill_for_concurrent_readers() {
        let (client, transport) = reachable_client_with_regular_version(Some(42)).await;

        assert_eq!(client.app_state_settings().link_previews_disabled(), None);
        assert_eq!(client.primary_link_preview_support(), None);
        assert_eq!(client.app_state_settings().link_previews_disabled(), None);

        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(asked_for_snapshot(&collection));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !client.link_preview_settings_bootstrapped() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the background backfill settles the bootstrap");
        assert_eq!(
            transport.sent().len(),
            1,
            "concurrent first reads share one replay"
        );
    }

    #[tokio::test]
    async fn no_regular_version_still_settles_on_first_use() {
        // No version is also what a failed rebuild leaves behind after
        // standing the collection down, so first use drives the
        // snapshot either way instead of treating the account as
        // never synced and staying missing.
        let (client, transport) = reachable_client_with_regular_version(None).await;

        let ensure = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.ensure_link_preview_settings().await })
        };
        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(asked_for_snapshot(&collection));
        ensure.await.expect("ensure task");
        assert!(client.link_preview_settings_bootstrapped());
    }

    #[tokio::test]
    async fn a_pending_snapshot_settles_incrementally_without_replaying() {
        let (client, transport) = reachable_client_with_regular_version(Some(42)).await;
        client.note_regular_snapshot_page_applied().await;
        assert!(!client.link_preview_settings_bootstrapped());
        assert!(client.link_preview_snapshot_pending());

        let ensure = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.ensure_link_preview_settings().await })
        };
        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(
            !asked_for_snapshot(&collection),
            "the snapshot already applied; only the tail is owed"
        );
        ensure.await.expect("ensure task");
        assert!(client.link_preview_settings_bootstrapped());
        assert!(!client.link_preview_snapshot_pending());
    }

    #[tokio::test]
    async fn a_settings_read_outside_the_executor_does_not_panic() {
        let (client, transport) = reachable_client_with_regular_version(Some(42)).await;

        // A plain thread has no Tokio context: the getter must answer
        // from the snapshot and skip the trigger, not panic in spawn.
        let reader = {
            let client = Arc::clone(&client);
            std::thread::spawn(move || client.app_state_settings().link_previews_disabled())
        };
        assert_eq!(reader.join().expect("reader thread"), None);
        assert_eq!(
            transport.sent().len(),
            0,
            "no executor reachable, no replay started"
        );

        // The skipped trigger left no cooldown: a read inside the
        // executor starts the backfill at once.
        assert_eq!(client.app_state_settings().link_previews_disabled(), None);
        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(asked_for_snapshot(&collection));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !client.link_preview_settings_bootstrapped() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the backfill settles the bootstrap");
    }

    #[tokio::test]
    async fn a_regular_snapshot_marks_the_bootstrap_without_any_preview_use() {
        let (client, transport) = reachable_client_with_regular_version(None).await;

        // The initial sync of a newly paired account: no version stored,
        // so the batched sync asks for the snapshot itself.
        let sync = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .resync_app_state(
                        [wacore::appstate::patch_decode::WAPatchName::Regular],
                        crate::features::AppStateResyncMode::Incremental,
                    )
                    .await
            })
        };
        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(asked_for_snapshot(&collection));
        sync.await.expect("sync task").expect("the server answered");
        assert!(
            client.link_preview_settings_bootstrapped(),
            "applying the whole snapshot settles the settings, so the next              connection does not replay it"
        );
    }

    #[tokio::test]
    async fn an_incremental_regular_sync_does_not_mark_the_bootstrap() {
        let (client, transport) = reachable_client_with_regular_version(Some(42)).await;

        let sync = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .resync_app_state(
                        [wacore::appstate::patch_decode::WAPatchName::Regular],
                        crate::features::AppStateResyncMode::Incremental,
                    )
                    .await
            })
        };
        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(!asked_for_snapshot(&collection));
        sync.await.expect("sync task").expect("the server answered");
        assert!(
            !client.link_preview_settings_bootstrapped(),
            "patches after a saved cursor never redeliver the unchanged              setting, so the backfill is still owed at first use"
        );
    }

    #[tokio::test]
    async fn generate_settles_the_backfill_before_refusing_a_disabled_account() {
        let (client, transport) = reachable_client_with_regular_version(Some(42)).await;
        client
            .persistence_manager
            .persist_link_previews_disabled(true, 120_000)
            .await
            .expect("persist disabled setting");

        let generate = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .generate_link_preview("https://example.com/a", LinkPreviewOptions::default())
                    .await
            })
        };
        let collection = answer_regular_sync(&client, &transport, 0).await;
        assert!(asked_for_snapshot(&collection));
        let error = generate
            .await
            .expect("generate task")
            .expect_err("disabled previews refuse");
        assert!(matches!(error, LinkPreviewError::Disabled), "{error:?}");
        assert!(client.link_preview_settings_bootstrapped());
        assert_eq!(
            transport.sent().len(),
            1,
            "only the backfill reached the wire, never the primary ask"
        );
    }

    fn test_runtime() -> Arc<dyn wacore::runtime::Runtime> {
        Arc::new(crate::runtime_impl::TokioRuntime)
    }

    #[test]
    fn a_failed_backfill_cools_down_and_a_cancelled_one_releases_the_claim() {
        let state = LinkPreviewState::default();
        let now = wacore::time::Instant::now();

        let SettingsBackfillClaim::Run(guard) = state.claim_settings_backfill(now, &test_runtime())
        else {
            panic!("first claim runs");
        };
        assert!(
            matches!(
                state.claim_settings_backfill(now, &test_runtime()),
                SettingsBackfillClaim::Wait(_)
            ),
            "a concurrent claim waits instead of duplicating the replay"
        );
        // Dropped unsettled, as a cancelled owner leaves it.
        drop(guard);
        assert!(
            matches!(
                state.claim_settings_backfill(now, &test_runtime()),
                SettingsBackfillClaim::Skip
            ),
            "the claim is released but the failure cools down"
        );
        let later = now + SETTINGS_BACKFILL_RETRY_COOLDOWN + Duration::from_secs(1);
        let SettingsBackfillClaim::Run(guard) =
            state.claim_settings_backfill(later, &test_runtime())
        else {
            panic!("after the cooldown a later use retries");
        };
        guard.settle(true);
        assert!(
            matches!(
                state.claim_settings_backfill(later, &test_runtime()),
                SettingsBackfillClaim::Run(_)
            ),
            "a settled backfill leaves no cooldown behind"
        );
    }
}
