//! Reads all the notes in a directory

use std::{
    fmt::{self, Display},
    fs,
    path::{Path, PathBuf},
};

use eyre::{Context, Report, ensure};
use jiff::civil::Date;
use note::parser::{Language, Markdown, parse};
use tracing::{debug, error, instrument, trace};
use walkdir::WalkDir;

use crate::{diagnostic::SourceError, list::is_hidden};

/// Directory with the templates, which have placeholders instead of valid values
const TEMPLATES: &str = "templates";

/// Only the directory at the top level is for the templates.
fn is_template(path: &Path) -> bool {
    path.starts_with(TEMPLATES)
}

/// Content of a note, without borrowing from the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteData {
    pub title: String,
    pub description: String,
    pub created: Date,
    pub reviewed: Option<Date>,
    pub tags: Vec<String>,
    pub language: Option<Language>,
    /// Number of lines before the content
    pub content_line: usize,
    /// Text without the markdown formatting
    pub content: String,
}

/// Why a note couldn't be read, displayed in a single line.
#[derive(Debug)]
pub struct InvalidNote(pub Report);

impl Display for InvalidNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = format!("{:#}", self.0);
        let words: Vec<&str> = message.split_whitespace().collect();

        f.write_str(&words.join(" "))
    }
}

impl InvalidNote {
    /// Error with the position, if the file could be read.
    pub fn diagnostic(&self) -> Option<&SourceError> {
        self.0.downcast_ref()
    }
}

/// Parses a note, adding the source to the error.
pub fn parse_note<'a>(path: &Path, source: &'a str) -> Result<Markdown<'a>, SourceError> {
    parse(source).map_err(|error| {
        // Remove the escape sequences, without moving the positions
        let mut clean = String::with_capacity(source.len());
        for c in source.chars() {
            if c.is_control() && !matches!(c, '\n' | '\r' | '\t') {
                clean.extend(std::iter::repeat_n(' ', c.len_utf8()));
            } else {
                clean.push(c);
            }
        }

        SourceError::new(error, path, clean)
    })
}

#[derive(Debug)]
pub struct NoteFile {
    /// Path relative to the directory of the notes
    pub path: PathBuf,
    /// The note, or why it couldn't be read.
    pub data: Result<NoteData, InvalidNote>,
    /// Content of the file, also for an invalid note. None if it couldn't be read.
    pub source: Option<String>,
}

impl NoteFile {
    pub fn read(root: &Path, path: PathBuf) -> Self {
        let (data, source) =
            match fs::read_to_string(root.join(&path)).wrap_err("couldn't read the file") {
                Ok(source) => (parse_data(&path, &source), Some(source)),
                Err(err) => (Err(err), None),
            };

        Self {
            path,
            data: data.map_err(InvalidNote),
            source,
        }
    }

    /// Reads the file again, after it was changed.
    pub fn reload(&mut self, root: &Path) {
        *self = Self::read(root, std::mem::take(&mut self.path));
    }
}

/// Logs the notes that couldn't be read
pub fn log_invalid(notes: &[NoteFile]) {
    for note in notes {
        if let Err(err) = &note.data {
            error!("couldn't parse the file {}: {err}", note.path.display());
        }
    }
}

fn parse_data(path: &Path, source: &str) -> eyre::Result<NoteData> {
    let markdown = parse_note(path, source)?;
    let content = markdown.content_into_string();

    Ok(NoteData {
        title: markdown.title,
        description: markdown.description,
        created: markdown.created,
        reviewed: markdown.reviewed,
        tags: markdown.tags.into_iter().collect(),
        language: markdown.language,
        content_line: source[..markdown.content_start].lines().count(),
        content,
    })
}

/// Reads the notes like [`read_notes`], without the templates.
pub fn read_without_templates(root: &Path) -> eyre::Result<Vec<NoteFile>> {
    let mut notes = read_notes(root)?;
    notes.retain(|note| !is_template(&note.path));

    Ok(notes)
}

/// Reads all the markdown files, sorted by path.
#[instrument]
pub fn read_notes(root: &Path) -> eyre::Result<Vec<NoteFile>> {
    debug!("reading {}", root.display());

    ensure!(root.exists(), "path doesn't exits");

    let iter = WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        // The notes can be in an hidden directory
        .filter_entry(|e| e.depth() == 0 || !is_hidden(e));

    let mut notes = Vec::new();
    for entry in iter {
        let entry = entry?;
        let path = entry.path();

        // Filter for markdown files
        if !(path.extension().is_some_and(|ext| ext == "md") && path.is_file()) {
            debug!("skipping {}", path.display());

            continue;
        }

        trace!("{}", path.display());

        let relative = path.strip_prefix(root)?.to_path_buf();

        notes.push(NoteFile::read(root, relative));
    }

    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_only_the_templates_directory() {
        assert!(is_template(Path::new("templates/note.md")));
        assert!(is_template(Path::new("templates/work/note.md")));
        assert!(!is_template(Path::new("templates.md")));
        assert!(!is_template(Path::new("topic/templates/note.md")));
    }

    #[test]
    fn reads_without_templates() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("templates")).unwrap();
        for path in ["a.md", "templates/b.md"] {
            fs::write(dir.path().join(path), "text").unwrap();
        }

        let notes = read_without_templates(dir.path()).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].path, Path::new("a.md"));
    }
}
