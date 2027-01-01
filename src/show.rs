//! Pretty prints a note in the terminal

use std::{
    fs,
    io::{self, BufWriter, IsTerminal, Write},
    path::{Path, PathBuf},
};

use eyre::{Context, eyre};
use ratatui::{
    crossterm::{self, style::ContentStyle},
    prelude::IntoCrossterm,
    text::Line,
};
use tracing::instrument;

use crate::{
    color::use_color, config::Config, edit::existing_note, notes::parse_note,
    output::ignore_broken_pipe, render::render_note,
};

const MAX_WIDTH: usize = 100;
const DEFAULT_WIDTH: usize = 80;

#[instrument(skip(config))]
pub fn show(config: &Config, path: &str, width: Option<u16>) -> eyre::Result<()> {
    let path = find(config, path)?.ok_or_else(|| eyre!("note not found: {path}"))?;

    let source =
        fs::read_to_string(&path).wrap_err_with(|| format!("couldn't read {}", path.display()))?;
    let note = parse_note(&path, &source)?;

    let stdout = io::stdout();
    let is_terminal = stdout.is_terminal();
    let color = use_color(&stdout);

    let width = width.map_or_else(|| default_width(is_terminal), usize::from);
    let lines = render_note(&note, width);

    let res = print(&mut BufWriter::new(stdout.lock()), &lines, color);

    ignore_broken_pipe(res).wrap_err("couldn't print the note")
}

/// Searches in the notes first, then in the current directory.
fn find(config: &Config, path: &str) -> eyre::Result<Option<PathBuf>> {
    if let Some(note) = existing_note(&config.note_path, path)? {
        return Ok(Some(note));
    }

    let local = Path::new(path);

    Ok(local.is_file().then(|| local.to_path_buf()))
}

fn default_width(is_terminal: bool) -> usize {
    if !is_terminal {
        return DEFAULT_WIDTH;
    }

    match crossterm::terminal::size() {
        Ok((columns, _)) if columns > 0 => usize::from(columns).min(MAX_WIDTH),
        _ => DEFAULT_WIDTH,
    }
}

fn print(out: &mut impl Write, lines: &[Line<'_>], styled: bool) -> io::Result<()> {
    for line in lines {
        for span in &line.spans {
            if styled {
                let style: ContentStyle = span.style.into_crossterm();
                write!(out, "{}", style.apply(&span.content))?;
            } else {
                write!(out, "{}", span.content)?;
            }
        }

        writeln!(out)?;
    }

    out.flush()
}

#[cfg(test)]
mod tests {
    use note::parser::parse;

    use super::*;

    #[test]
    fn prints_example() {
        let note = parse(include_str!("../assets/example.md")).unwrap();
        let lines = render_note(&note, 80);

        let mut out = Vec::new();
        print(&mut out, &lines, false).unwrap();

        assert_eq!(
            String::from_utf8(out).unwrap(),
            "#example #test\ncreated 1970-01-01\n\nTest\n"
        );

        let mut out = Vec::new();
        print(&mut out, &lines, true).unwrap();
        assert!(out.contains(&0x1b));
    }
}
