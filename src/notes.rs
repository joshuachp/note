//! Reads all the notes in a directory

use std::{
    fmt::{self, Display},
    fs,
    path::{Path, PathBuf},
};

use eyre::{Context, Report, ensure};
use jiff::civil::Date;
use note::parser::{Markdown, parse};
use tracing::{debug, error, instrument, trace};
use walkdir::WalkDir;

use crate::{diagnostic::SourceError, list::is_hidden};

/// Content of a note, without borrowing from the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteData {
    pub title: String,
    pub description: String,
    pub created: Date,
    pub reviewed: Option<Date>,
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
}

impl NoteFile {
    pub fn read(root: &Path, path: PathBuf) -> Self {
        let data = read_data(root, &path).map_err(InvalidNote);

        Self { path, data }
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

fn read_data(root: &Path, path: &Path) -> eyre::Result<NoteData> {
    let source = fs::read_to_string(root.join(path)).wrap_err("couldn't read the file")?;
    let markdown = parse_note(path, &source)?;
    let content = markdown.content_into_string();

    Ok(NoteData {
        title: markdown.title,
        description: markdown.description,
        created: markdown.created,
        reviewed: markdown.reviewed,
        content,
    })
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
