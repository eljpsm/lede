//! The argument surface. Doc comments here are user-facing: clap prints
//! them as help text.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Generate a git commit message from the staged diff.
#[derive(Debug, Parser)]
#[command(name = "lede", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Write the default configuration and system prompt, keeping any
    /// existing files, and check whether authentication resolves.
    Init,
    /// Generate a commit message and print it to stdout. Commit with
    /// `git commit -m "$(lede generate)"`.
    Generate {
        /// Extra context for the model, e.g. "refactor only".
        hint: Option<String>,

        /// Model to request, overriding the configuration.
        #[arg(short, long)]
        model: Option<String>,

        /// Read the system prompt from this file instead of prompt.txt.
        #[arg(long, value_name = "FILE")]
        system_prompt: Option<PathBuf>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    // An unquoted hint (`lede generate fix the tests`) must fail loudly
    // rather than silently dropping every word after the first.
    #[test]
    fn a_second_positional_is_rejected() {
        assert!(Cli::try_parse_from(["lede", "generate", "one", "two"]).is_err());
    }
}
