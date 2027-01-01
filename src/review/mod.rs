//! Review the notes that weren't read for some time

use std::{
    cmp::Reverse,
    fs,
    path::{Path, PathBuf},
};

use eyre::Context;
use jiff::{ZonedDateTime, civil::Date};
use note::parser::set_reviewed;
use serde::Serialize;
use tracing::instrument;

use crate::{
    cli::ReviewArgs,
    config::Config,
    edit::{JOURNAL_DIR, WORK_DIR, write_atomic},
    notes::{NoteData, NoteFile, log_invalid, parse_note, read_notes},
    output::{NotePath, OutputFormat, print_json, print_lines, title_line},
};

mod ui;
mod verify;

pub use self::verify::verify;

/// Directories with an entry for each day
const JOURNALS: [&str; 2] = [JOURNAL_DIR, WORK_DIR];

fn today() -> Date {
    ZonedDateTime::now().date()
}

fn is_journal(path: &Path) -> bool {
    path.components()
        .next()
        .is_some_and(|first| JOURNALS.iter().any(|name| first.as_os_str() == *name))
}

/// Date from which the time to the next review is counted.
fn last_seen(note: &NoteData) -> Date {
    note.reviewed.unwrap_or(note.created)
}

fn is_due(note: &NoteData, today: Date, days: u32) -> bool {
    let elapsed = today.duration_since(last_seen(note)).as_hours() / 24;

    elapsed >= i64::from(days)
}

/// Key to sort with the due notes first, then the oldest. The broken ones are last.
fn sort_key(note: &NoteFile, today: Date, days: u32) -> impl Ord + use<> {
    let key = note
        .data
        .as_ref()
        .ok()
        .map(|data| (Reverse(is_due(data, today, days)), last_seen(data)));

    (key.is_none(), key, note.path.clone())
}

/// Prints the notes to review
#[instrument(skip(config))]
pub fn list(config: &Config, args: &ReviewArgs) -> eyre::Result<()> {
    print_due(
        config,
        args,
        args.output.format().unwrap_or(OutputFormat::Text),
    )
}

/// Opens the interface to review the notes, or prints them.
#[instrument(skip(config))]
pub fn start(config: &Config, args: &ReviewArgs) -> eyre::Result<()> {
    if let Some(format) = args.output.format() {
        return print_due(config, args, format);
    }

    let review = Review::new(&config.note_path, today(), args.days, args.journal)?;

    ui::run(config, review)
}

fn print_due(config: &Config, args: &ReviewArgs, format: OutputFormat) -> eyre::Result<()> {
    let notes = read_notes(&config.note_path)?;

    log_invalid(&notes);

    let due = due_notes(&notes, today(), args.days, args.journal);

    match format {
        OutputFormat::Text => print_lines(due.into_iter().map(|(path, data)| due_line(path, data))),
        OutputFormat::Json => {
            let results: Vec<_> = due
                .into_iter()
                .map(|(path, data)| DueNote::new(&config.note_path, path, data))
                .collect();

            print_json(&results)
        }
    }
}

/// Notes to review, from the oldest
fn due_notes(notes: &[NoteFile], today: Date, days: u32, journal: bool) -> Vec<(&Path, &NoteData)> {
    let mut notes: Vec<&NoteFile> = notes
        .iter()
        .filter(|note| is_journal(&note.path) == journal)
        .collect();

    notes.sort_by_cached_key(|note| sort_key(note, today, days));

    notes
        .into_iter()
        .filter_map(|note| Some((note.path.as_path(), note.data.as_ref().ok()?)))
        .filter(|(_, data)| is_due(data, today, days))
        .collect()
}

fn due_line(path: &Path, data: &NoteData) -> String {
    let reviewed = data
        .reviewed
        .map_or_else(|| "never".to_string(), |date| date.to_string());

    format!(
        "{}\t{reviewed}\t{}",
        path.display(),
        title_line(&data.title)
    )
}

/// Note to review in the JSON output
#[derive(Debug, Serialize)]
struct DueNote<'a> {
    #[serde(flatten)]
    path: NotePath,
    title: &'a str,
    created: Date,
    reviewed: Option<Date>,
}

impl<'a> DueNote<'a> {
    fn new(root: &Path, path: &Path, data: &'a NoteData) -> Self {
        Self {
            path: NotePath::new(root, path),
            title: &data.title,
            created: data.created,
            reviewed: data.reviewed,
        }
    }
}

/// State of the review
#[derive(Debug)]
struct Review {
    root: PathBuf,
    today: Date,
    days: u32,
    journal: bool,
    only_due: bool,
    notes: Vec<NoteFile>,
    /// Notes in the current tab, this is only updated on reload to not move the marked ones.
    visible: Vec<usize>,
    /// Notes marked here, from the oldest, with the date they had before.
    history: Vec<(usize, Option<Date>)>,
}

impl Review {
    fn new(root: &Path, today: Date, days: u32, journal: bool) -> eyre::Result<Self> {
        let mut review = Self {
            root: root.to_path_buf(),
            today,
            days,
            journal,
            only_due: false,
            notes: read_notes(root)?,
            visible: Vec::new(),
            history: Vec::new(),
        };
        review.reload();

        Ok(review)
    }

    /// Filters and sorts the notes for the current tab.
    fn reload(&mut self) {
        let is_visible = |note: &NoteFile| {
            is_journal(&note.path) == self.journal
                && (!self.only_due
                    || note
                        .data
                        .as_ref()
                        .is_ok_and(|data| is_due(data, self.today, self.days)))
        };

        let mut visible: Vec<usize> = (0..self.notes.len())
            .filter(|idx| is_visible(&self.notes[*idx]))
            .collect();
        visible.sort_by_cached_key(|idx| sort_key(&self.notes[*idx], self.today, self.days));

        self.visible = visible;
    }

    fn switch_tab(&mut self) {
        self.journal = !self.journal;
        self.reload();
    }

    fn toggle_only_due(&mut self) {
        self.only_due = !self.only_due;
        self.reload();
    }

    /// Number of notes to review in a tab
    fn count_due(&self, journal: bool) -> usize {
        self.notes
            .iter()
            .filter(|note| is_journal(&note.path) == journal)
            .filter_map(|note| note.data.as_ref().ok())
            .filter(|data| is_due(data, self.today, self.days))
            .count()
    }

    /// Marks the note as reviewed today, or restores the previous date if it was marked here.
    fn toggle(&mut self, idx: usize) -> eyre::Result<()> {
        if let Some(position) = self.history.iter().position(|(marked, _)| *marked == idx) {
            return self.restore(position);
        }

        let previous = self.write(idx, Some(self.today))?;
        self.history.push((idx, previous));

        Ok(())
    }

    /// Restores the last note that was marked.
    fn undo(&mut self) -> eyre::Result<()> {
        match self.history.len().checked_sub(1) {
            Some(last) => self.restore(last),
            None => Ok(()),
        }
    }

    /// Restores the date of a note in the history.
    fn restore(&mut self, position: usize) -> eyre::Result<()> {
        let (idx, previous) = self.history[position];

        self.write(idx, previous)?;
        self.history.remove(position);

        Ok(())
    }

    /// Writes the date in the note, returning the one it replaced.
    fn write(&mut self, idx: usize, date: Option<Date>) -> eyre::Result<Option<Date>> {
        let note = &mut self.notes[idx];
        let path = self.root.join(&note.path);

        // Read it again since it could have been changed
        let source = fs::read_to_string(&path)
            .wrap_err_with(|| format!("couldn't read {}", note.path.display()))?;
        let previous = parse_note(&note.path, &source)
            .wrap_err_with(|| format!("couldn't mark {}", note.path.display()))?
            .reviewed;

        write_atomic(&path, &set_reviewed(&source, date)?)?;

        note.reload(&self.root);

        Ok(previous)
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    const TODAY: Date = date(2024, 3, 31);

    pub fn notes(files: &[(&str, &str, Option<&str>)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();

        for (path, created, reviewed) in files {
            let path = dir.path().join(path);
            let reviewed = reviewed.map_or_else(String::new, |r| format!("reviewed: {r}\n"));

            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                &path,
                format!(
                    "---\ntitle: T {}\ndescription: d\ncreated: {created}\n{reviewed}---\n\nbody\n",
                    path.file_stem().unwrap().display()
                ),
            )
            .unwrap();
        }

        dir
    }

    fn example() -> tempfile::TempDir {
        let dir = notes(&[
            ("new.md", "2024-03-30", None),
            ("old.md", "2024-01-02", None),
            ("seen.md", "2020-01-01", Some("2024-03-20")),
            ("oldest.md", "2020-01-01", Some("2024-01-01")),
            ("limit.md", "2024-03-01", None),
            ("journal/2024-01-01.md", "2024-01-01", None),
            ("work/2024-01-02.md", "2024-01-02", None),
            ("topic/work/a.md", "2024-01-03", None),
        ]);
        fs::write(dir.path().join("broken.md"), "no front matter").unwrap();

        dir
    }

    pub fn review(dir: &tempfile::TempDir) -> Review {
        Review::new(dir.path(), TODAY, 30, false).unwrap()
    }

    fn paths(review: &Review) -> Vec<String> {
        review
            .visible
            .iter()
            .map(|idx| review.notes[*idx].path.display().to_string())
            .collect()
    }

    fn due_lines(notes: &[NoteFile], today: Date, days: u32, journal: bool) -> Vec<String> {
        due_notes(notes, today, days, journal)
            .into_iter()
            .map(|(path, data)| due_line(path, data))
            .collect()
    }

    #[test]
    fn json_fields() {
        let dir = notes(&[
            ("a.md", "2024-01-02", None),
            ("b.md", "2024-01-03", Some("2024-01-04")),
        ]);
        let notes = read_notes(dir.path()).unwrap();

        let json: Vec<_> = due_notes(&notes, TODAY, 30, false)
            .into_iter()
            .map(|(path, data)| DueNote::new(Path::new("/notes"), path, data))
            .collect();

        assert_eq!(
            serde_json::to_value(json).unwrap(),
            serde_json::json!([
                {
                    "path": "a.md",
                    "absolute_path": "/notes/a.md",
                    "title": "T a",
                    "created": "2024-01-02",
                    "reviewed": null
                },
                {
                    "path": "b.md",
                    "absolute_path": "/notes/b.md",
                    "title": "T b",
                    "created": "2024-01-03",
                    "reviewed": "2024-01-04"
                }
            ])
        );
    }

    #[test]
    fn lists_due_notes() {
        let dir = example();
        let notes = read_notes(dir.path()).unwrap();

        assert_eq!(
            due_lines(&notes, TODAY, 30, false),
            [
                "oldest.md\t2024-01-01\tT oldest",
                "old.md\tnever\tT old",
                "topic/work/a.md\tnever\tT a",
                "limit.md\tnever\tT limit",
            ]
        );
        assert_eq!(due_lines(&notes, TODAY, 31, false).len(), 3);
        assert_eq!(due_lines(&notes, TODAY, 0, false).len(), 6);
        assert_eq!(
            due_lines(&notes, TODAY, 30, true),
            [
                "journal/2024-01-01.md\tnever\tT 2024-01-01",
                "work/2024-01-02.md\tnever\tT 2024-01-02",
            ]
        );
    }

    #[test]
    fn tabs_and_order() {
        let dir = example();
        let mut review = review(&dir);

        assert_eq!(
            paths(&review),
            [
                "oldest.md",
                "old.md",
                "topic/work/a.md",
                "limit.md",
                "seen.md",
                "new.md",
                "broken.md"
            ]
        );

        review.toggle_only_due();
        assert_eq!(review.visible.len(), 4);
        review.switch_tab();
        assert_eq!(
            paths(&review),
            ["journal/2024-01-01.md", "work/2024-01-02.md"]
        );
    }

    #[test]
    fn mark_and_undo() {
        let dir = example();
        let mut review = review(&dir);
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();

        let (first, second) = (review.visible[0], review.visible[1]);
        let (oldest, old) = (read("oldest.md"), read("old.md"));
        let order = paths(&review);

        review.toggle(first).unwrap();
        review.toggle(second).unwrap();
        assert!(read("oldest.md").contains("reviewed: \"2024-03-31\""));
        assert!(read("old.md").contains("reviewed: \"2024-03-31\""));
        assert_eq!(paths(&review), order);
        assert_eq!(review.count_due(false), 2);

        review.undo().unwrap();
        assert_eq!(read("old.md"), old);
        review.toggle(first).unwrap();
        assert_eq!(
            read("oldest.md"),
            oldest.replace("2024-01-01\n---", "\"2024-01-01\"\n---")
        );
        assert_eq!(review.count_due(false), 4);

        // Nothing left
        review.undo().unwrap();
    }

    #[test]
    fn mark_keeps_outside_changes() {
        let dir = example();
        let mut review = review(&dir);
        let path = dir.path().join("oldest.md");

        let changed = fs::read_to_string(&path).unwrap() + "changed\n";
        fs::write(&path, changed).unwrap();
        review.toggle(review.visible[0]).unwrap();

        let content = fs::read_to_string(&path).unwrap();
        assert!(content.ends_with("body\nchanged\n") && content.contains("2024-03-31"));
    }

    #[test]
    fn broken_notes_are_not_written() {
        let dir = example();
        let mut review = review(&dir);
        let broken = *review.visible.last().unwrap();

        assert!(review.toggle(broken).is_err());
        assert_eq!(
            fs::read_to_string(dir.path().join("broken.md")).unwrap(),
            "no front matter"
        );
        assert!(review.history.is_empty());
    }
}
