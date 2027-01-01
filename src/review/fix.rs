//! Adds the front matter to the notes without one

use std::{
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use eyre::{Context, OptionExt};
use jiff::{ZonedDateTime, civil::Date};
use note::parser::{is_front_matter_missing, parse};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::Serialize;
use tracing::{error, instrument};

use crate::{
    cli::FixArgs,
    config::Config,
    edit::{JOURNAL_DIR, Note, WORK_DIR, existing_note, write_atomic},
    notes::{NoteFile, read_without_templates},
    output::{NotePath, OutputFormat, print_json, print_lines, title_line},
};

/// Note with a new front matter, also the output in JSON
#[derive(Debug, Serialize)]
pub(super) struct Fixed {
    #[serde(flatten)]
    path: NotePath,
    title: String,
    pub(super) created: Date,
}

/// Adds the front matter to the notes without one, and prints them. Returns false if some couldn't
/// be read or written.
#[instrument(skip(config))]
pub fn fix(config: &Config, args: &FixArgs) -> eyre::Result<bool> {
    let root = &config.note_path;
    let notes = match &args.path {
        Some(path) => vec![read_note(root, path)?],
        None => read_without_templates(root)?,
    };

    let (fixed, failed) = fix_notes(root, &notes, args.dry_run);

    match args.output.format().unwrap_or(OutputFormat::Text) {
        OutputFormat::Text => print_lines(fixed.iter().map(|note| {
            format!(
                "{}\t{}\t{}",
                note.path.relative(),
                note.created,
                title_line(&note.title)
            )
        }))?,
        OutputFormat::Json => print_json(&fixed)?,
    }

    let count = fixed.len();
    if args.dry_run {
        eprintln!("{count} notes without a front matter, nothing was written");
    } else {
        eprintln!("added the front matter to {count} notes");
    }

    let invalid = notes.iter().filter(|note| is_invalid(note)).count();
    if invalid > 0 {
        eprintln!(
            "{invalid} notes have a front matter that is not valid, use `note review check` to fix them"
        );
    }

    Ok(failed == 0)
}

fn read_note(root: &Path, path: &str) -> eyre::Result<NoteFile> {
    let found = existing_note(root, path)?.ok_or_eyre(format!("note not found: {path}"))?;

    Ok(NoteFile::read(root, relative_path(root, found)))
}

/// The root is without symlinks, but not an absolute path from the user.
fn relative_path(root: &Path, path: PathBuf) -> PathBuf {
    if let Ok(relative) = path.strip_prefix(root) {
        return relative.to_path_buf();
    }

    path.canonicalize()
        .ok()
        .and_then(|path| Some(path.strip_prefix(root).ok()?.to_path_buf()))
        .unwrap_or(path)
}

/// Returns the notes that were fixed, and how many couldn't be.
fn fix_notes(root: &Path, notes: &[NoteFile], dry_run: bool) -> (Vec<Fixed>, usize) {
    let mut fixed = Vec::new();
    let mut failed = 0;

    for note in notes {
        match fix_note(root, note, dry_run) {
            Ok(Some(note)) => fixed.push(note),
            Ok(None) => {}
            // Continue with the others
            Err(err) => {
                error!("couldn't fix {}: {err:#}", note.path.display());
                failed += 1;
            }
        }
    }

    (fixed, failed)
}

/// It has a front matter, but with an error that can't be fixed here.
fn is_invalid(note: &NoteFile) -> bool {
    note.data.is_err()
        && note
            .source
            .as_ref()
            .is_some_and(|source| !is_front_matter_missing(source))
}

/// Adds the front matter to the note, returns none if it already has one.
pub(super) fn fix_note(root: &Path, note: &NoteFile, dry_run: bool) -> eyre::Result<Option<Fixed>> {
    let source = match (&note.source, &note.data) {
        (Some(source), _) => source,
        (None, Err(err)) => eyre::bail!("{err}"),
        (None, Ok(_)) => return Ok(None),
    };

    if !is_front_matter_missing(source) {
        return Ok(None);
    }

    let path = root.join(&note.path);
    // Before writing, since it creates the file again
    let date = file_date(&fs::metadata(&path)?)?;

    let content = add_front_matter(&new_note(&note.path, source, date)?, source)?;
    let markdown = parse(&content).wrap_err("the new front matter is not valid")?;

    if !dry_run {
        write_atomic(&path, &content)?;
    }

    Ok(Some(Fixed {
        path: NotePath::new(root, &note.path),
        title: markdown.title,
        created: markdown.created,
    }))
}

/// Metadata for the note, like when creating it with the same path.
fn new_note(path: &Path, source: &str, date: Date) -> eyre::Result<Note> {
    let name = path
        .file_stem()
        .ok_or_eyre("missing file name")?
        .to_string_lossy();

    if let Ok(day) = name.parse::<Date>()
        && day.to_string() == name
    {
        let parent = path.parent();

        if parent == Some(Path::new(JOURNAL_DIR)) {
            return Ok(Note::journal(Some(&name))?.0.created(day));
        }
        if parent == Some(Path::new(WORK_DIR)) {
            return Ok(Note::work(Some(&name))?.0.created(day));
        }
    }

    let note = match heading(source) {
        Some(title) => Note::titled(title),
        None => Note::from_name(&name),
    };

    Ok(note.created(date))
}

/// Text of the main heading, if the content starts with it.
fn heading(source: &str) -> Option<String> {
    // Keep the quotes and the dashes as they are written
    let options = Options::all() - Options::ENABLE_SMART_PUNCTUATION;
    let mut events = Parser::new_ext(without_bom(source), options);

    if !matches!(
        events.next(),
        Some(Event::Start(Tag::Heading {
            level: HeadingLevel::H1,
            ..
        }))
    ) {
        return None;
    }

    let mut title = String::new();
    for event in events {
        match event {
            Event::Text(text) | Event::Code(text) => title.push_str(&text),
            Event::SoftBreak | Event::HardBreak => title.push(' '),
            Event::End(TagEnd::Heading(_)) => break,
            _ => {}
        }
    }

    let title = title.trim();

    (!title.is_empty()).then(|| title.to_string())
}

/// Returns the source with the front matter at the start, without changing the content.
fn add_front_matter(note: &Note, source: &str) -> eyre::Result<String> {
    let source = without_bom(source);
    let mut out = note.front_matter()?;
    out.push('\n');
    if !source.is_empty() {
        out.push('\n');
    }

    if source.contains("\r\n") {
        out = out.replace('\n', "\r\n");
    }
    out.push_str(source);

    Ok(out)
}

/// The front matter must be at the start of the file, before the content.
fn without_bom(source: &str) -> &str {
    source.strip_prefix('\u{feff}').unwrap_or(source)
}

/// When the file was created, or modified if it's older.
///
/// The creation is not always the one of the note, since the file can be created again when it's
/// saved or synchronized.
fn file_date(metadata: &Metadata) -> eyre::Result<Date> {
    oldest(metadata.created(), metadata.modified())
}

/// Some file systems don't have the date of creation.
fn oldest(created: io::Result<SystemTime>, modified: io::Result<SystemTime>) -> eyre::Result<Date> {
    let time = match (created, modified) {
        (Ok(created), Ok(modified)) => created.min(modified),
        (Ok(time), Err(_)) | (Err(_), Ok(time)) => time,
        (Err(_), Err(err)) => return Err(err).wrap_err("couldn't read the date of the file"),
    };

    Ok(ZonedDateTime::try_from(time)?.date())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::civil::date;

    use super::*;

    const DATE: Date = date(2024, 1, 31);

    fn fixed(path: &str, source: &str) -> String {
        add_front_matter(&new_note(Path::new(path), source, DATE).unwrap(), source).unwrap()
    }

    fn title(path: &str, source: &str) -> String {
        let source = fixed(path, source);

        parse(&source).unwrap().title
    }

    #[test]
    fn adds_the_front_matter() {
        assert_eq!(
            fixed("recipes/my_note.md", "text\n\n- a\n"),
            "---\ntitle: \"My note\"\ndescription: \"\"\ntags: []\ncreated: \"2024-01-31\"\nlanguage: \"en\"\n---\n\ntext\n\n- a\n"
        );
    }

    #[test]
    fn keeps_the_content() {
        for source in ["a\r\n\r\nb\r\n", "\n\n  a", "a\n\n---\n\nb: c\n---\n", ""] {
            let out = fixed("a.md", source);

            assert!(out.ends_with(source), "{out:?}");
            parse(&out).unwrap();
        }

        let out = fixed("a.md", "a\r\nb\r\n");
        assert_eq!(out.matches('\n').count(), out.matches("\r\n").count());
        assert!(fixed("a.md", "\u{feff}# B").ends_with("---\n\n# B"));
    }

    #[test]
    fn title_from_the_heading_or_the_name() {
        for (path, source, expected) in [
            ("a.md", "# The `best` *note*\n\ntext", "The best note"),
            ("a.md", "\n# A \"b\" \\ c: d #e", "A \"b\" \\ c: d #e"),
            ("a.md", "text\n\n# Heading", "A"),
            ("a.md", "## Section", "A"),
            ("a.md", "#\n", "A"),
            ("dir/perché_no.md", "", "Perché no"),
            ("è.md", "", "È"),
            ("a\"b.md", "", "A\"b"),
        ] {
            assert_eq!(title(path, source), expected, "{path} {source:?}");
        }
    }

    #[test]
    fn journal_entries() {
        let source = fixed("journal/2022-05-16.md", "# Other\n");
        let note = parse(&source).unwrap();
        assert_eq!(note.title, "Journal 2022-05-16");
        assert_eq!(note.created, date(2022, 5, 16));
        assert!(note.tags.contains("journal"));

        let source = fixed("work/2022-05-16.md", "");
        let note = parse(&source).unwrap();
        assert_eq!(note.title, "Work 2022-05-16");
        assert_eq!(note.created, date(2022, 5, 16));
        assert!(note.tags.contains("work"));

        // Only the entries
        for path in ["journal/ideas.md", "posts/2022-05-16.md"] {
            let source = fixed(path, "");
            let note = parse(&source).unwrap();
            assert_eq!(note.created, DATE, "{path}");
            assert!(note.tags.is_empty(), "{path}");
        }
    }

    #[test]
    fn uses_the_oldest_date() {
        let day = |days: u64| SystemTime::UNIX_EPOCH + Duration::from_secs((days * 24 + 12) * 3600);
        let missing = || Err(io::ErrorKind::Unsupported.into());
        let first = oldest(Ok(day(1)), Ok(day(1))).unwrap();

        assert_eq!(oldest(Ok(day(1)), Ok(day(9))).unwrap(), first);
        assert_eq!(oldest(Ok(day(9)), Ok(day(1))).unwrap(), first);
        assert_eq!(oldest(missing(), Ok(day(1))).unwrap(), first);
        assert!(oldest(missing(), missing()).is_err());
    }

    #[test]
    fn fixes_only_the_missing_ones() {
        const MODIFIED: u64 = 1_000_000_000;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let untouched = [
            (
                "valid.md",
                "---\ntitle: a\ndescription: b\ncreated: 2024-01-01\n---\n",
            ),
            ("unclosed.md", "---\ntitle: a\n"),
            ("empty.md", "---\n---\n"),
            ("spaces.md", "\n---\ntitle: a\n---\n"),
            ("invalid.md", "---\ntitle: a\n---\ntext\n"),
        ];
        for (path, source) in untouched {
            fs::write(root.join(path), source).unwrap();
        }

        let path = root.join("missing.md");
        fs::write(&path, "text\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(MODIFIED))
            .unwrap();

        let run = |dry_run| {
            let notes = read_without_templates(&root).unwrap();
            let (fixed, failed) = fix_notes(&root, &notes, dry_run);
            assert_eq!(failed, 0);
            assert_eq!(notes.iter().filter(|note| is_invalid(note)).count(), 4);

            fixed
        };

        let fixed = run(true);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "text\n");

        let fixed = run(false);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].path.relative(), "missing.md");
        assert_eq!(fixed[0].created.year(), 2001);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .ends_with("---\n\ntext\n")
        );

        assert!(run(false).is_empty());
        for (path, source) in untouched {
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), source);
        }
    }

    #[test]
    fn continues_after_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.md"), b"\xff").unwrap();
        fs::write(dir.path().join("b.md"), "text").unwrap();

        let notes = read_without_templates(dir.path()).unwrap();
        let (fixed, failed) = fix_notes(dir.path(), &notes, false);

        assert_eq!((fixed.len(), failed), (1, 1));
    }

    #[cfg(unix)]
    #[test]
    fn path_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("notes");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.md"), "").unwrap();
        let link = root.with_file_name("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();

        for path in ["a.md", "A", link.join("a.md").to_str().unwrap()] {
            assert_eq!(read_note(&root, path).unwrap().path, Path::new("a.md"));
        }
        assert!(read_note(&root, "missing").is_err());
    }
}
