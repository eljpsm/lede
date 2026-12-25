//! The 50/72 rule, enforced on whatever the model returns. The system
//! prompt asks for a short subject, but asking is not enforcing: `app` runs
//! the reply through `sanitize`, `parse` and the subject check, so the
//! printed message obeys the rule even when the model does not.

pub(crate) const SUBJECT_LIMIT: usize = 50;
pub(crate) const BODY_WIDTH: usize = 72;

/// A commit message pulled apart for enforcement: the subject is checked
/// against `SUBJECT_LIMIT`, the body wrapped to `BODY_WIDTH`. An empty body
/// means a subject-only message, the common case.
pub(crate) struct Formatted {
    pub subject: String,
    pub body: String,
}

/// Strip the wrapping a model tends to add around a commit message: its
/// reasoning, code fences, a single pair of quotes, and CRLF line endings.
pub(crate) fn sanitize(raw: &str) -> String {
    // The added newlines let a tag on the first or last line match below.
    let normalized = format!("\n{}\n", raw.replace("\r\n", "\n"));
    let mut text = normalized.as_str();
    // Only the closing tag is there when the server's template opens the
    // block. Then it must have a line to itself: a message may mention it.
    if let Some((reasoning, answer)) = text.split_once("</think>\n")
        && (reasoning.ends_with('\n') || reasoning.trim_start().starts_with("<think>"))
    {
        text = answer;
    }
    text = text.trim();
    // The closing fence may be missing, or have a remark after it.
    if text.starts_with("```")
        && let Some((_fence_line, rest)) = text.split_once('\n')
    {
        text = rest.rsplit_once("```").map_or(rest, |(inner, _)| inner);
        text = text.trim();
    }
    for quote in ['"', '\''] {
        if text.len() >= 2 && text.starts_with(quote) && text.ends_with(quote) {
            text = text[1..text.len() - 1].trim();
        }
    }
    text.to_owned()
}

/// The first line becomes the subject (trailing periods stripped);
/// everything after it becomes the body.
pub(crate) fn parse(text: &str) -> Formatted {
    let (subject, body) = text.split_once('\n').unwrap_or((text, ""));
    Formatted {
        subject: subject.trim().trim_end_matches('.').trim_end().to_owned(),
        body: wrap_body(body),
    }
}

pub(crate) fn subject_fits(subject: &str) -> bool {
    width(subject) <= SUBJECT_LIMIT
}

/// Keep the words that fit; hard cut if the first is longer than the limit.
/// No ellipsis: git subjects conventionally just end.
pub(crate) fn truncate_subject(subject: &str) -> String {
    let lines = wrap_line(subject, SUBJECT_LIMIT);
    lines[0].chars().take(SUBJECT_LIMIT).collect()
}

/// Wrap body lines at 72 columns. Lines are never joined, so bullet lists
/// and intentional short lines survive; runs of blank lines collapse to one.
fn wrap_body(body: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in body.lines().map(str::trim_end) {
        if width(line) > BODY_WIDTH {
            out.extend(wrap_line(line, BODY_WIDTH));
        } else if !line.is_empty() || out.last().is_some_and(|last| !last.is_empty()) {
            out.push(line.to_owned());
        }
    }
    out.join("\n").trim_end().to_owned()
}

/// The final output shape: the subject, then one blank line and the body
/// when there is one. `app` prints this with a single trailing newline,
/// which `$(lede generate)` strips, so `git commit -m` receives exactly the message.
pub(crate) fn render(message: &Formatted) -> String {
    if message.body.is_empty() {
        message.subject.clone()
    } else {
        format!("{}\n\n{}", message.subject, message.body)
    }
}

/// Columns as chars. Wide glyphs count as one; unicode-width is not worth a
/// dependency for commit messages.
pub(crate) fn width(s: &str) -> usize {
    s.chars().count()
}

/// Greedy word wrap of one over-long line, preserving its indentation.
fn wrap_line(line: &str, limit: usize) -> Vec<String> {
    let content = line.trim_start();
    let indent = &line[..line.len() - content.len()];
    // A wrapped bullet keeps its text aligned under itself, not under the
    // marker.
    let bullet = content.starts_with("- ") || content.starts_with("* ");
    let cont_indent = if bullet {
        format!("{indent}  ")
    } else {
        indent.to_owned()
    };

    let mut lines = Vec::new();
    let mut current = String::new();
    for word in content.split_whitespace() {
        // A single word over the limit (a URL, a hash) gets its own line and
        // stays unbroken; a broken URL is worse than a long line.
        if current.is_empty() {
            current = format!("{indent}{word}");
        } else if width(&current) + 1 + width(word) > limit {
            lines.push(current);
            current = format!("{cont_indent}{word}");
        } else {
            current.push(' ');
            current.push_str(word);
        }
    }
    lines.push(current);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_a_code_fence() {
        let raw = "```\nAdd feature\n\nBody text.\n```";
        assert_eq!(sanitize(raw), "Add feature\n\nBody text.");
    }

    #[test]
    fn sanitize_strips_a_fence_with_a_language_tag() {
        assert_eq!(sanitize("```text\nAdd feature\n```"), "Add feature");
    }

    #[test]
    fn sanitize_strips_a_remark_after_the_fence() {
        assert_eq!(sanitize("```\nAdd feature\n```\nDone."), "Add feature");
    }

    #[test]
    fn sanitize_strips_a_fence_that_is_not_closed() {
        assert_eq!(
            sanitize("```\nAdd feature\n\nBody."),
            "Add feature\n\nBody."
        );
    }

    #[test]
    fn sanitize_strips_reasoning() {
        assert_eq!(sanitize("<think>\nHm.\n</think>\n\nAdd it"), "Add it");
        assert_eq!(sanitize("Hm.\n</think>\n\nAdd it"), "Add it");
        assert_eq!(sanitize("<think>\nHm.\n</think>\n"), "");
        assert_eq!(sanitize("</think>\n\nAdd it"), "Add it");
        assert_eq!(sanitize("<think>Hm.</think>\nAdd it"), "Add it");
        assert_eq!(sanitize("<think>\nHm.\n</think>"), "");
        assert_eq!(sanitize("Strip </think>\n\nWhy."), "Strip </think>\n\nWhy.");
    }

    #[test]
    fn sanitize_strips_wrapping_quotes() {
        assert_eq!(sanitize("\"Add feature\""), "Add feature");
        assert_eq!(sanitize("'Add feature'"), "Add feature");
    }

    #[test]
    fn sanitize_normalizes_crlf() {
        assert_eq!(sanitize("Add feature\r\n\r\nBody."), "Add feature\n\nBody.");
    }

    #[test]
    fn sanitize_keeps_interior_quotes() {
        assert_eq!(sanitize("Rename foo to \"bar\""), "Rename foo to \"bar\"");
    }

    #[test]
    fn parse_splits_subject_and_body() {
        let message = parse("Add feature\n\nSome body.\nMore body.");
        assert_eq!(message.subject, "Add feature");
        assert_eq!(message.body, "Some body.\nMore body.");
    }

    #[test]
    fn parse_strips_a_trailing_period_from_the_subject() {
        assert_eq!(parse("Add feature.").subject, "Add feature");
    }

    #[test]
    fn a_subject_alone_has_an_empty_body() {
        let message = parse("Add feature");
        assert_eq!(message.subject, "Add feature");
        assert_eq!(message.body, "");
    }

    #[test]
    fn truncation_cuts_at_a_word_boundary() {
        let long = "Add a very long subject line that keeps going well past fifty";
        let cut = truncate_subject(long);
        assert!(subject_fits(&cut));
        assert!(!cut.ends_with(' '));
        assert!(long.starts_with(&cut));
        // Exactly 50 characters.
        assert_eq!(cut, "Add a very long subject line that keeps going well");
    }

    #[test]
    fn truncation_hard_cuts_a_single_long_word() {
        let long = "a".repeat(80);
        assert_eq!(truncate_subject(&long).chars().count(), SUBJECT_LIMIT);
    }

    #[test]
    fn truncation_counts_chars_not_bytes() {
        let long = "é".repeat(60);
        assert_eq!(truncate_subject(&long).chars().count(), SUBJECT_LIMIT);
    }

    #[test]
    fn truncation_leaves_a_short_subject_alone() {
        assert_eq!(truncate_subject("Add feature"), "Add feature");
    }

    #[test]
    fn wrapping_leaves_short_lines_alone() {
        let body = "Short line.\n\nAnother short line.";
        assert_eq!(wrap_body(body), body);
    }

    #[test]
    fn wrapping_fills_a_line_to_72_and_no_further() {
        let (a, b) = ("a".repeat(35), "b".repeat(36));
        assert_eq!(wrap_body(&format!("{a} {b} c")), format!("{a} {b}\nc"));
        assert_eq!(wrap_body(&format!("{a} {b}b")), format!("{a}\n{b}b"));
    }

    #[test]
    fn a_wrapped_bullet_gets_a_hanging_indent() {
        let body = format!("- {}", "word ".repeat(30).trim_end());
        let wrapped = wrap_body(&body);
        let mut lines = wrapped.lines();
        assert!(lines.next().unwrap().starts_with("- "));
        for continuation in lines {
            assert!(
                continuation.starts_with("  word"),
                "bad continuation: {continuation:?}"
            );
        }
    }

    #[test]
    fn a_long_token_stays_unbroken() {
        let url = format!("https://example.com/{}", "x".repeat(80));
        let body = format!("See {url} for details");
        assert!(wrap_body(&body).lines().any(|line| line == url));
    }

    #[test]
    fn blank_runs_collapse_to_one() {
        assert_eq!(wrap_body("a\n\n\n\nb"), "a\n\nb");
    }

    #[test]
    fn leading_and_trailing_blanks_drop() {
        assert_eq!(wrap_body("\n\na\n\n"), "a");
    }

    #[test]
    fn a_subject_renders_alone() {
        let message = Formatted {
            subject: "Add feature".into(),
            body: String::new(),
        };
        assert_eq!(render(&message), "Add feature");
    }

    #[test]
    fn a_body_renders_after_one_blank_line() {
        let message = Formatted {
            subject: "Add feature".into(),
            body: "Body.".into(),
        };
        assert_eq!(render(&message), "Add feature\n\nBody.");
    }
}
