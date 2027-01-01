//! Prints the output of the commands

use std::{
    io::{self, BufWriter, IsTerminal, Write},
    path::Path,
};

use clap::{Args, ValueEnum};
use eyre::WrapErr;
use serde::Serialize;

use crate::render::clean;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// A line for each result
    Text,
    /// An array with all the results
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Args)]
pub struct OutputArgs {
    /// Print the results without opening the interface, by default only if the output is not a
    /// terminal
    #[arg(short, long, value_name = "FORMAT")]
    pub output: Option<OutputFormat>,
}

impl OutputArgs {
    /// Format to print the results with, or none to open the interface.
    pub fn format(self) -> Option<OutputFormat> {
        self.format_for(io::stdout().is_terminal())
    }

    fn format_for(self, is_terminal: bool) -> Option<OutputFormat> {
        self.output
            .or_else(|| (!is_terminal).then_some(OutputFormat::Text))
    }
}

/// Path of a note, to flatten in the JSON of a result.
#[derive(Debug, Serialize)]
pub struct NotePath {
    /// Relative to the directory of the notes
    path: String,
    absolute_path: String,
}

impl NotePath {
    /// Path relative to the directory of the notes
    pub fn relative(&self) -> &str {
        &self.path
    }

    pub fn new(root: &Path, path: &Path) -> Self {
        // JSON cannot have invalid UTF-8, don't fail for a single path
        Self {
            path: path.to_string_lossy().into_owned(),
            absolute_path: root.join(path).to_string_lossy().into_owned(),
        }
    }
}

/// Title to print in the line of a result, since it can have line breaks.
pub fn title_line(title: &str) -> String {
    clean(title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Prints the lines to stdout.
pub fn print_lines(lines: impl IntoIterator<Item = String>) -> eyre::Result<()> {
    print(|out| {
        lines
            .into_iter()
            .try_for_each(|line| writeln!(out, "{line}"))
    })
}

/// Prints the results to stdout as an array.
pub fn print_json(results: &[impl Serialize]) -> eyre::Result<()> {
    print(|out| {
        serde_json::to_writer_pretty(&mut *out, results)?;

        writeln!(out)
    })
}

fn print(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> eyre::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());

    let res = write(&mut out).and_then(|()| out.flush());

    ignore_broken_pipe(res).wrap_err("couldn't print the output")
}

/// The reader, like a pager, can exit early without it being an error.
pub fn ignore_broken_pipe(res: io::Result<()>) -> io::Result<()> {
    match res {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        res => res,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_the_interface_only_in_a_terminal() {
        let format = |output, is_terminal| OutputArgs { output }.format_for(is_terminal);

        assert_eq!(format(None, true), None);
        assert_eq!(format(None, false), Some(OutputFormat::Text));

        for output in [OutputFormat::Text, OutputFormat::Json] {
            assert_eq!(format(Some(output), true), Some(output));
            assert_eq!(format(Some(output), false), Some(output));
        }
    }

    #[test]
    fn title_is_a_single_line() {
        assert_eq!(title_line("Perché\n\"x\"\ty"), "Perché \"x\" y");
    }

    #[cfg(unix)]
    #[test]
    fn invalid_paths_do_not_fail() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let path = NotePath::new(
            Path::new("/notes"),
            Path::new(OsStr::from_bytes(b"a\xff.md")),
        );

        assert_eq!(
            serde_json::to_value(path).unwrap(),
            serde_json::json!({ "path": "a\u{fffd}.md", "absolute_path": "/notes/a\u{fffd}.md" })
        );
    }
}
