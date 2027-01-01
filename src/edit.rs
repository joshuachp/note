use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

use askama::Template;
use eyre::{Context, ensure, eyre};
use jiff::{ZonedDateTime, civil::Date};

use sha2::Digest;
use tracing::{debug, error, info, instrument, trace, warn};

use crate::config::Config;

/// Directory of the daily journal
pub(crate) const JOURNAL_DIR: &str = "journal";
/// Directory of the work journal
pub(crate) const WORK_DIR: &str = "work";

/// Edit a note
#[instrument(skip(config))]
pub fn note(config: &Config, path: &str) -> eyre::Result<()> {
    let (note, path) = Note::named(config, path)?;

    note.edit(config, &path)
}

/// Edit a journal entry
#[instrument(skip(config))]
pub fn journal(config: &Config, date: Option<&str>) -> eyre::Result<()> {
    let (note, path) = Note::journal(date)?;

    note.edit(config, &path)
}

/// Edit a work journal entry
#[instrument(skip(config))]
pub fn work(config: &Config, date: Option<&str>) -> eyre::Result<()> {
    let (note, path) = Note::work(date)?;

    note.edit(config, &path)
}

/// Opens the path in the editor and waits for it to exit.
pub(crate) fn open_editor(config: &Config, path: &Path) -> eyre::Result<()> {
    let status = Command::new(&config.editor)
        .arg(path)
        .current_dir(&config.note_path)
        .spawn()
        .context("failed to spawn editor")?
        .wait()
        .context("failed to wait to editor")?;

    trace!(%status, "editor exited");

    ensure!(
        status.success(),
        "editor returned with status code {status}"
    );

    Ok(())
}

/// Replaces the content of an existing file, without ever exposing a partial write.
pub(crate) fn write_atomic(path: &Path, content: &str) -> eyre::Result<()> {
    // Write to the target of a symlink, instead of replacing the link
    let path = path
        .canonicalize()
        .wrap_err_with(|| format!("couldn't resolve {}", path.display()))?;
    let parent = path
        .parent()
        .ok_or_else(|| eyre!("path without a parent: {}", path.display()))?;
    let permissions = fs::metadata(&path)?.permissions();

    let mut file = tempfile::NamedTempFile::new_in(parent)
        .wrap_err_with(|| format!("couldn't create a file in {}", parent.display()))?;
    file.write_all(content.as_bytes())?;
    file.as_file().set_permissions(permissions)?;
    file.as_file().sync_all()?;
    file.persist(&path)
        .wrap_err_with(|| format!("couldn't write {}", path.display()))?;

    Ok(())
}

/// Finds an existing note, by its exact path or by the name used to create it.
pub(crate) fn existing_note(base_path: &Path, path: &str) -> eyre::Result<Option<PathBuf>> {
    let exact = base_path.join(path.trim());
    if exact.is_file() {
        return Ok(Some(exact));
    }

    let args = NoteArgs::parse(base_path, path)?;

    Ok(args.path.is_file().then_some(args.path))
}

#[derive(Debug)]
struct State {
    bytes: u64,
    hash: sha2::Sha256,
}

impl State {
    fn new() -> Self {
        Self {
            bytes: 0,
            hash: sha2::Sha256::new(),
        }
    }

    fn update(&mut self, buf: &[u8]) -> io::Result<()> {
        self.hash.update(buf);
        self.bytes += u64::try_from(buf.len()).map_err(|error| {
            error!(%error,"couldn't convert written bytes");

            io::Error::from(io::ErrorKind::FileTooLarge)
        })?;
        Ok(())
    }
}

#[derive(Debug)]
struct FileHash<F> {
    state: State,
    inner: F,
}

impl<F> FileHash<F> {
    fn new(inner: F) -> Self {
        Self {
            state: State::new(),
            inner,
        }
    }
}

impl FileHash<io::Sink> {
    fn with_sink() -> Self {
        Self::new(io::sink())
    }
}

impl<R> Read for FileHash<R>
where
    R: Read,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;

        self.state.update(&buf[..read])?;

        Ok(read)
    }
}

impl<R> io::BufRead for FileHash<R>
where
    R: io::BufRead,
{
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let buf = self.inner.fill_buf()?;

        self.state.update(buf)?;

        Ok(buf)
    }

    fn consume(&mut self, amount: usize) {
        self.inner.consume(amount);
    }
}

impl<W> Write for FileHash<W>
where
    W: Write,
{
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;

        self.state.update(&buf[..written])?;

        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[derive(Debug, Template)]
#[template(path = "note.md", blocks = ["front_matter"])]
pub(crate) struct Note {
    title: String,
    description: Option<String>,
    created_at: String,
    updated_at: Option<String>,
    lang: Option<String>,
    tags: Vec<String>,
}

impl Note {
    fn now(title: String) -> Self {
        Self {
            title,
            description: None,
            created_at: ZonedDateTime::now().date().to_string(),
            updated_at: None,
            lang: None,
            tags: Vec::new(),
        }
    }

    pub(crate) fn titled(title: String) -> Self {
        Self::now(title)
    }

    /// Note with the title for the name of a file, without the extension
    pub(crate) fn from_name(name: &str) -> Self {
        Self::now(NoteArgs::note_title(name))
    }

    pub(crate) fn created(mut self, date: Date) -> Self {
        self.created_at = date.to_string();

        self
    }

    /// Only the front matter, without a line break at the end
    pub(crate) fn front_matter(&self) -> eyre::Result<String> {
        Ok(self.as_front_matter().render()?)
    }

    /// Title to put between double quotes
    fn yaml_title(&self) -> String {
        let mut out = String::with_capacity(self.title.len());

        for c in self.title.chars() {
            match c {
                '"' | '\\' => out.extend(['\\', c]),
                // All of them are less than 0xff
                c if c.is_control() => out.push_str(&format!("\\x{:02x}", u32::from(c))),
                c => out.push(c),
            }
        }

        out
    }

    /// Note with the given name, and its path
    pub(crate) fn named(config: &Config, path: &str) -> eyre::Result<(Self, PathBuf)> {
        let args = NoteArgs::parse(&config.note_path, path)?;

        Ok((Self::now(args.title), args.path))
    }

    /// Journal entry for the date, and its path relative to the notes
    pub(crate) fn journal(date: Option<&str>) -> eyre::Result<(Self, PathBuf)> {
        let entry = JournalArgs::entry(JOURNAL_DIR, date)?;

        let mut note = Self::now(format!("Journal {}", entry.date));
        note.description = Some(format!("Daily notes for the {}", entry.date));
        note.tags.push("journal".to_string());
        note.lang = Some("en".to_string());

        Ok((note, entry.path))
    }

    /// Work journal entry for the date, and its path relative to the notes
    pub(crate) fn work(date: Option<&str>) -> eyre::Result<(Self, PathBuf)> {
        let entry = JournalArgs::entry(WORK_DIR, date)?;

        let mut note = Self::now(format!("Work {}", entry.date));
        note.description = Some(format!("Work daily notes for the {}", entry.date));
        note.tags.extend(["journal", "work"].map(str::to_string));
        note.lang = Some("en".to_string());

        Ok((note, entry.path))
    }

    #[instrument(skip(self))]
    fn create_note(&self, file: &Path) -> eyre::Result<()> {
        let file = fs::File::options()
            .write(true)
            .create_new(true)
            .open(file)?;

        let mut file = BufWriter::new(file);

        self.write_into(&mut file)?;

        file.flush()?;

        info!("note created");

        Ok(())
    }

    // TODO: modification time
    #[instrument(skip(self))]
    fn is_template(&self, file: &Path) -> eyre::Result<bool> {
        let mut sink = FileHash::with_sink();

        self.write_into(&mut sink)?;

        let file = fs::File::open(file)?;

        let meta = file.metadata()?;

        if meta.len() != sink.state.bytes {
            return Ok(false);
        }

        let mut file = FileHash::new(BufReader::new(file));

        while let buf = file.fill_buf()?
            && !buf.is_empty()
        {
            let len = buf.len();
            file.consume(len);
        }

        Ok(file.state.hash.finalize() == sink.state.hash.finalize())
    }

    /// Creates the note from the template if it doesn't exist, returns true if it was created.
    #[instrument(skip(self))]
    pub(crate) fn ensure_exists(&self, abs_path: &Path) -> eyre::Result<bool> {
        // TODO: if parent doesn't exist create a temp file and then move it if file exists after edit
        if let Some(parent) = abs_path.parent() {
            trace!("Parent {:?}", parent);

            if !parent.is_dir() {
                warn!("Creating parent directory: {parent:?}");

                fs::create_dir_all(parent).context("failed to create parent directories")?;
            }
        }

        // Ensure path, if it exists, it has to be a file.
        match fs::metadata(abs_path) {
            Ok(metadata) => {
                ensure!(metadata.is_file(), "not a file");

                Ok(false)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                debug!(file = %abs_path.display(), "file does not exists");

                self.create_note(abs_path)?;

                Ok(true)
            }
            Err(err) => {
                Err(err).wrap_err_with(|| format!("reading file metadata: {}", abs_path.display()))
            }
        }
    }

    #[instrument(skip(self, config))]
    fn edit(&self, config: &Config, note_path: &Path) -> eyre::Result<()> {
        let abs_path = config.note_path.join(note_path);

        let is_new = self.ensure_exists(&abs_path)?;

        open_editor(config, note_path)?;

        if is_new && self.is_template(&abs_path)? {
            debug!("file was not edited, removing");

            fs::remove_file(&abs_path)?;
        }

        Ok(())
    }
}

#[derive(Debug)]
struct NoteArgs {
    title: String,
    path: PathBuf,
}

impl NoteArgs {
    #[instrument(ret)]
    fn parse(base_path: &Path, path: &str) -> eyre::Result<Self> {
        let path = path.trim();

        // No need to check whitespace since we trimmed
        if path.is_empty() {
            return Err(eyre!("note name cannot be empty"));
        }

        let title = Self::note_title(path);
        let path = Self::file_path(base_path, path);

        Ok(Self { title, path })
    }

    fn note_title(path: &str) -> String {
        let title = path.replace('_', " ");

        let mut chars = title.chars();

        chars
            .next()
            .into_iter()
            .flat_map(char::to_uppercase)
            .chain(chars)
            .collect()
    }

    fn file_path(base_path: &Path, path: &str) -> PathBuf {
        let path_str: String = path
            .chars()
            .map(|chr| {
                if chr.is_whitespace() {
                    '_'
                } else {
                    chr.to_ascii_lowercase()
                }
            })
            .collect();

        let mut file_path = PathBuf::from(base_path);
        file_path.push(&path_str);
        file_path.set_extension("md");

        file_path
    }
}

#[derive(Debug)]
struct JournalArgs {
    date: Date,
    path: PathBuf,
}

impl JournalArgs {
    fn entry(base: impl AsRef<Path>, date: Option<&str>) -> eyre::Result<Self> {
        let date = match date {
            Some(date) => parse_date(date)?,
            None => ZonedDateTime::now().date(),
        };

        let mut path = PathBuf::from(base.as_ref());
        path.push(date.to_string());
        path.set_extension("md");

        Ok(Self { date, path })
    }
}

/// Parses a date (e.g. `2024-01-31`) or a relative expression (e.g. `yesterday`, `2 days ago`)
/// relative to the current local time.
fn parse_date(input: &str) -> eyre::Result<Date> {
    let parsed = parse_datetime::parse_datetime(input)
        .wrap_err_with(|| format!("failed to parse date {input}"))?;

    into_date(parsed, input)
}

/// Parses a date or relative expression relative to the given date.
#[cfg(test)]
fn parse_date_at(now: ZonedDateTime, input: &str) -> eyre::Result<Date> {
    let parsed = parse_datetime::parse_datetime_at_date(now, input)
        .wrap_err_with(|| format!("failed to parse date {input}"))?;

    into_date(parsed, input)
}

fn into_date(parsed: parse_datetime::ParsedDateTime, input: &str) -> eyre::Result<Date> {
    parsed
        .into_zoned()
        .map(|zoned| zoned.date())
        .ok_or_else(|| eyre!("date out of range: {input}"))
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    fn base() -> ZonedDateTime {
        "2024-03-01 12:00:00[UTC]".parse().unwrap()
    }

    #[test]
    fn parse_absolute_date() {
        assert_eq!(
            parse_date_at(base(), "2024-01-31").unwrap(),
            date(2024, 1, 31)
        );
    }

    #[test]
    fn parse_relative_dates() {
        assert_eq!(
            parse_date_at(base(), "yesterday").unwrap(),
            date(2024, 2, 29)
        );
        assert_eq!(parse_date_at(base(), "tomorrow").unwrap(), date(2024, 3, 2));
        assert_eq!(
            parse_date_at(base(), "3 days ago").unwrap(),
            date(2024, 2, 27)
        );
    }

    #[test]
    fn parse_invalid_date() {
        assert!(parse_date_at(base(), "not a date").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_keeps_permissions_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.md");
        let link = dir.path().join("link.md");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&file, &link).unwrap();

        write_atomic(&link, "new").unwrap();

        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn finds_existing_note() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("my_note.md"), "").unwrap();
        fs::write(dir.path().join("Upper.md"), "").unwrap();

        let find = |name| existing_note(dir.path(), name).unwrap();

        assert_eq!(find("My note"), Some(dir.path().join("my_note.md")));
        assert_eq!(find("Upper.md"), Some(dir.path().join("Upper.md")));
        assert_eq!(find("missing"), None);
    }

    #[test]
    fn new_note_content() {
        let note = |title: &str| Note::titled(title.to_string()).created(date(2024, 1, 31));

        assert_eq!(
            note("My note").render().unwrap(),
            "---\ntitle: \"My note\"\ndescription: \"\"\ntags: []\ncreated: \"2024-01-31\"\nlanguage: \"en\"\n---\n\n# My note\n\n"
        );

        for title in ["a \"b\"", "a \\ b", "a\tb\u{85}", "è: 'x' #y"] {
            let source = note(title).render().unwrap();
            assert_eq!(note::parser::parse(&source).unwrap().title, title);
        }
    }

    #[test]
    fn title_from_the_name() {
        assert_eq!(NoteArgs::note_title("my_note"), "My note");
        assert_eq!(NoteArgs::note_title("è_così"), "È così");
    }

    #[test]
    fn journal_entry_path() {
        let entry = JournalArgs::entry("journal", Some("2024-01-31")).unwrap();

        assert_eq!(entry.date, date(2024, 1, 31));
        assert_eq!(entry.path, PathBuf::from("journal/2024-01-31.md"));
    }
}
