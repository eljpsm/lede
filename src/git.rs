//! Every invocation of the installed git. lede reads the staged state and
//! nothing else: what the user staged is the contract for what the message
//! describes, so an unstaged or untracked change never reaches the model.

use std::process::Command;

use anyhow::Context;

/// Diffs beyond this are cut before the API call. About 16k tokens: enough
/// context for any commit worth one message, cheap enough to send blindly.
/// No token counting; bytes are a good enough proxy at this margin.
pub(crate) const MAX_DIFF_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) struct StagedChange {
    /// Name-status lines, e.g. "M\tsrc/main.rs". Never truncated, so the
    /// model sees the full scope of the commit even when the diff is cut.
    pub summary: String,
    /// The staged patch, truncated to `MAX_DIFF_BYTES`.
    pub diff: String,
}

fn run(args: &[&str]) -> anyhow::Result<String> {
    // The defaults escape non-ASCII paths, and `diff.relative` hides staged
    // files outside the current directory.
    let output = Command::new("git")
        .args(["-c", "core.quotePath=false", "-c", "diff.relative=false"])
        .args(args)
        .output()
        .context("failed to run git; is it installed?")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// One view of the staged change. `--raw --patch` emits the complete file
/// metadata and patch from one index read, so the two cannot describe
/// different staged states. `--no-ext-diff` guards against user diff tools
/// and `--no-textconv` against filters that decrypt a staged file for
/// display. `--submodule=short` keeps git from starting a second diff inside
/// a submodule, which would run them there. `-M` collapses renames, so a moved
/// file does not bloat the diff with its whole contents.
///
/// The `split_once` leans on git's fixed output shape for this flag pair:
/// the raw entries, one blank line, then the patch.
pub(crate) fn staged_change() -> anyhow::Result<StagedChange> {
    // Outside a repository `git diff` prints its usage instead of the reason.
    run(&["rev-parse"])?;
    let out = run(&[
        "diff",
        "--cached",
        "--raw",
        "--patch",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--submodule=short",
        "-M",
    ])?;
    if out.is_empty() {
        anyhow::bail!("nothing staged (use git add)");
    }
    let (raw, diff) = out
        .split_once("\n\n")
        .context("failed to parse staged diff")?;
    Ok(StagedChange {
        summary: raw_summary(raw)?,
        diff: truncate_diff(diff.to_owned(), MAX_DIFF_BYTES),
    })
}

/// Convert raw diff entries to the name-status lines sent to the model.
/// One entry looks like ":100644 100644 abc1234 def5678 M\tsrc/main.rs";
/// the status is the last metadata field and the paths keep their tabs, so
/// a rename ("R100\told\tnew") carries both of its paths through.
fn raw_summary(raw: &str) -> anyhow::Result<String> {
    raw.lines()
        .map(|line| {
            let (metadata, paths) = line
                .split_once('\t')
                .context("raw diff entry has no path")?;
            let status = metadata
                .split_whitespace()
                .next_back()
                .context("raw diff entry has no status")?;
            Ok(format!("{status}\t{paths}"))
        })
        .collect::<anyhow::Result<Vec<_>>>()
        .map(|lines| lines.join("\n"))
}

/// Cut at the last line boundary under `max`, never mid-codepoint, and say
/// so, so the model knows it is reading a prefix.
fn truncate_diff(diff: String, max: usize) -> String {
    if diff.len() <= max {
        return diff;
    }
    // Files up to an eighth of `max` in git's order, then the larger ones by
    // size, so neither a lock file nor many small files push out the code.
    // Only a file header can start with "diff --git": content is prefixed.
    let mut files = Vec::new();
    let mut rest = diff.as_str();
    while let Some(newline) = rest.find("\ndiff --git ") {
        let (file, tail) = rest.split_at(newline + 1);
        files.push(file);
        rest = tail;
    }
    files.push(rest);
    files.sort_by_key(|file| file.len().max(max / 8));
    let diff = files.concat();

    let mut end = max;
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    let cut = diff[..end].rfind('\n').unwrap_or(end);
    format!(
        "{}\n\n[diff truncated: showing first {} KiB of {} KiB]",
        &diff[..cut],
        cut.div_ceil(1024),
        diff.len().div_ceil(1024),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_diff_is_left_alone() {
        assert_eq!(truncate_diff("small".into(), 100), "small");
        let exact = "x".repeat(100);
        assert_eq!(truncate_diff(exact.clone(), 100), exact);
    }

    #[test]
    fn truncation_cuts_at_a_line_boundary() {
        let diff = format!("{}\nline two is cut off here", "a".repeat(50));
        let out = truncate_diff(diff, 60);
        assert!(out.starts_with(&"a".repeat(50)));
        assert!(!out.contains("line two"));
        assert!(out.contains("[diff truncated"));
    }

    #[test]
    fn truncation_cuts_the_largest_file() {
        let large = format!("diff --git large\n{}", "+line\n".repeat(20));
        let small = "diff --git small\n+diff --git text\n";
        let out = truncate_diff(format!("{large}{small}"), 80);
        assert!(out.starts_with(&format!("{small}diff --git large\n+line\n")));
    }

    #[test]
    fn truncation_keeps_small_files_in_order() {
        let code = "diff --git code\n+fn\n";
        let diff = format!("{code}{}", "diff --git snap\n".repeat(20));
        assert!(truncate_diff(diff, 160).starts_with(code));
    }

    #[test]
    fn truncation_never_splits_a_codepoint() {
        let diff = "é".repeat(100); // 2 bytes each
        let out = truncate_diff(diff, 99);
        assert!(out.contains("[diff truncated"));
        assert!(out.starts_with(&"é".repeat(49)));
    }
}
