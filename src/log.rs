//! Adds a bullet point to a note, without opening the editor

use std::fs;

use eyre::{Context, ensure};
use note::parser::body;
use pulldown_cmark::{Event, Options, Parser, Tag};
use tracing::instrument;

use crate::{
    cli::LogTarget,
    config::Config,
    edit::{Note, existing_note, write_atomic},
};

/// Appends the text to the target note, creating it if it's missing.
#[instrument(skip(config))]
pub fn log(config: &Config, target: &LogTarget) -> eyre::Result<()> {
    let text = target.text().join(" ");
    let text = text.trim();
    // Before creating the note
    ensure!(!text.is_empty(), "the text to log cannot be empty");

    let (note, path) = match target {
        LogTarget::Journal { date, .. } => Note::journal(date.as_deref())?,
        LogTarget::Work { date, .. } => Note::work(date.as_deref())?,
        LogTarget::Inbox { .. } => Note::named(config, "inbox")?,
        LogTarget::Note { path, .. } => {
            let (note, default) = Note::named(config, path)?;
            let existing = existing_note(&config.note_path, path)?;

            (note, existing.unwrap_or(default))
        }
    };
    let path = config.note_path.join(path);

    note.ensure_exists(&path)?;

    let source =
        fs::read_to_string(&path).wrap_err_with(|| format!("couldn't read {}", path.display()))?;

    write_atomic(&path, &append_bullet(&source, text))?;

    println!("{}", path.display());

    Ok(())
}

/// Adds a bullet point at the end, continuing the last list if there is one.
fn append_bullet(source: &str, text: &str) -> String {
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let list = last_list(body(source));
    let prefix = list.as_deref().unwrap_or("- ");

    let mut out = source.trim_end().to_string();

    if !out.is_empty() {
        out.push_str(eol);

        if list.is_none() {
            out.push_str(eol);
        }
    }

    for (i, line) in text.lines().enumerate() {
        if i == 0 {
            out.push_str(prefix);
        } else if !line.trim().is_empty() {
            out.extend(std::iter::repeat_n(' ', prefix.len()));
        }

        out.push_str(line.trim_end());
        out.push_str(eol);
    }

    out
}

/// Indentation and marker of the bullet list that ends the content.
fn last_list(body: &str) -> Option<String> {
    let mut depth = 0usize;
    let mut last = None;

    for (event, range) in Parser::new_ext(body, Options::all()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    last = matches!(tag, Tag::List(None)).then_some(range.start);
                }

                depth += 1;
            }
            Event::End(_) => depth -= 1,
            _ if depth == 0 => last = None,
            _ => {}
        }
    }

    let start = last?;
    let line_start = body[..start].rfind('\n').map_or(0, |idx| idx + 1);
    let line = &body[line_start..];
    let marker_idx = line.find(['-', '*', '+'])?;

    Some(format!("{} ", &line[..=marker_idx]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRONT: &str = "---\ntitle: a\ndescription: b\ncreated: 2024-01-01\n---\n";

    #[test]
    fn append_to_empty_body() {
        assert_eq!(append_bullet("", "x"), "- x\n");
        assert_eq!(append_bullet(FRONT, "x"), format!("{FRONT}\n- x\n"));
    }

    #[test]
    fn append_after_paragraph() {
        assert_eq!(append_bullet("# A\n\ntext", "x"), "# A\n\ntext\n\n- x\n");
        assert_eq!(append_bullet("- a\n\ntext\n", "x"), "- a\n\ntext\n\n- x\n");
        assert_eq!(append_bullet("1. a\n", "x"), "1. a\n\n- x\n");
        assert_eq!(append_bullet("- a\n\n---\n", "x"), "- a\n\n---\n\n- x\n");
    }

    #[test]
    fn append_continues_list() {
        assert_eq!(append_bullet("- a\n", "x"), "- a\n- x\n");
        assert_eq!(append_bullet("- a", "x"), "- a\n- x\n");
        assert_eq!(append_bullet("* a\n\n", "x"), "* a\n* x\n");
        assert_eq!(append_bullet("t\n\n  + a\n", "x"), "t\n\n  + a\n  + x\n");
        assert_eq!(append_bullet("- a\n  - b\n", "x"), "- a\n  - b\n- x\n");
        assert_eq!(append_bullet("- [ ] a\n", "x"), "- [ ] a\n- x\n");
    }

    #[test]
    fn append_multi_line_and_crlf() {
        assert_eq!(append_bullet("- a\n", "x\n\ny"), "- a\n- x\n\n  y\n");
        assert_eq!(append_bullet("- a\r\n", "x"), "- a\r\n- x\r\n");
    }
}
