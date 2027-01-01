//! Checks that the notes are valid, and opens the other ones to fix them

use std::path::{Path, PathBuf};

use ansi_to_tui::IntoText;
use miette::{Diagnostic, GraphicalReportHandler, GraphicalTheme};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Layout},
    style::{Color, Style},
    text::{Line, Span, Text},
    widgets::Paragraph,
};
use serde::Serialize;
use tracing::instrument;

use super::fix::fix_note;
use crate::{
    config::Config,
    fuzzy::{self, Match},
    notes::{InvalidNote, NoteFile, read_without_templates},
    output::{NotePath, OutputArgs, OutputFormat, print_json, print_lines},
    render::{clean, wrap_plain},
    tui::{Action, FilterList, ListEvent, edit, read_key, with_terminal},
};

const HELP: &str = "enter edit · f add front matter · / filter · j/k move · ^e/^y scroll · q quit";

/// Lines to keep for the list and the other elements when the report is long
const MIN_LIST_HEIGHT: u16 = 8;

/// Opens the interface to fix the notes that are not valid, or prints them. Returns true if all the notes are valid at the end.
#[instrument(skip_all)]
pub fn check(config: &Config, output: OutputArgs) -> eyre::Result<bool> {
    let notes = read_without_templates(&config.note_path)?;

    let total = notes.len();
    let invalid: Vec<NoteFile> = notes
        .into_iter()
        .filter(|note| note.data.is_err())
        .collect();

    let left = match output.format() {
        Some(OutputFormat::Text) => {
            print_lines(invalid.iter().map(output_line))?;

            invalid.len()
        }
        Some(OutputFormat::Json) => {
            let results: Vec<_> = invalid
                .iter()
                .map(|note| JsonNote::new(&config.note_path, note))
                .collect();
            print_json(&results)?;

            invalid.len()
        }
        None if invalid.is_empty() => 0,
        None => {
            let mut app = App::new(&config.note_path, invalid);
            with_terminal(|terminal| app.run(config, terminal))?;

            app.count_invalid()
        }
    };

    if left == 0 {
        eprintln!("all {total} notes are valid");
    } else {
        eprintln!("{left} of {total} notes are not valid");
    }

    Ok(left == 0)
}

/// Line for the output, with the position that most editors understand.
fn output_line(note: &NoteFile) -> String {
    let position = position(note)
        .map(|(line, column)| format!(":{line}:{column}"))
        .unwrap_or_default();

    format!("{}{position}: {}", note.path.display(), reason(note))
}

/// Invalid note in the JSON output
#[derive(Debug, Serialize)]
struct JsonNote {
    #[serde(flatten)]
    path: NotePath,
    line: Option<usize>,
    column: Option<usize>,
    code: Option<String>,
    message: String,
    help: Option<String>,
}

impl JsonNote {
    fn new(root: &Path, note: &NoteFile) -> Self {
        let (line, column) = position(note).unzip();
        let error = note.data.as_ref().err().and_then(InvalidNote::diagnostic);

        Self {
            path: NotePath::new(root, &note.path),
            line,
            column,
            code: error
                .and_then(Diagnostic::code)
                .map(|code| code.to_string()),
            message: reason(note),
            help: error
                .and_then(Diagnostic::help)
                .map(|help| help.to_string()),
        }
    }
}

/// Line and column of the error, starting from 1.
fn position(note: &NoteFile) -> Option<(usize, usize)> {
    let error = note.data.as_ref().err()?.diagnostic()?;
    let label = error.labels()?.next()?;
    let content = error.source_code()?.read_span(label.inner(), 0, 0).ok()?;

    Some((content.line() + 1, content.column() + 1))
}

/// Why the note is not valid, in a single line.
fn reason(note: &NoteFile) -> String {
    match &note.data {
        Ok(_) => "fixed".to_string(),
        Err(err) => clean(&err.to_string()).into_owned(),
    }
}

/// Report with the source and the position of the error.
fn report(note: &NoteFile, width: u16) -> Text<'static> {
    let plain = || Text::from(wrap_plain(&reason(note), usize::from(width)));

    let Err(err) = &note.data else {
        return Text::styled("fixed", Style::new().fg(Color::Green));
    };
    let Some(diagnostic) = err.diagnostic() else {
        return plain();
    };

    let mut out = String::new();
    let rendered = GraphicalReportHandler::new_themed(GraphicalTheme::unicode())
        .with_links(false)
        .with_context_lines(1)
        .with_width(usize::from(width))
        .render_report(&mut out, diagnostic);

    match (rendered, out.trim_matches('\n').into_text()) {
        (Ok(()), Ok(text)) => text,
        _ => plain(),
    }
}

/// Text used for the filter
fn note_text(note: &NoteFile) -> String {
    format!("{}  {}", note.path.display(), reason(note))
}

struct App {
    root: PathBuf,
    /// Notes that were invalid at the start, the fixed ones are kept to not move the others.
    notes: Vec<NoteFile>,
    list: FilterList,
}

impl App {
    fn new(root: &Path, notes: Vec<NoteFile>) -> Self {
        let mut app = Self {
            root: root.to_path_buf(),
            notes,
            list: FilterList::default(),
        };
        app.update_list();

        app
    }

    fn run(&mut self, config: &Config, terminal: &mut DefaultTerminal) -> eyre::Result<()> {
        loop {
            terminal.draw(|frame| self.draw(frame))?;

            let Some(key) = read_key()? else {
                continue;
            };

            match self.handle(key) {
                ListEvent::Quit => return Ok(()),
                ListEvent::Edit(idx) => {
                    let path = self.root.join(&self.notes[idx].path);

                    self.list.message = edit(terminal, config, &path)?;
                    self.reload(idx);
                }
                ListEvent::FilterChanged | ListEvent::Action(_) | ListEvent::None => {}
            }
        }
    }

    /// Reads the note again, after it was edited.
    fn reload(&mut self, idx: usize) {
        self.notes[idx].reload(&self.root);
        self.list.refresh_preview();
    }

    /// Adds the front matter if it's missing, the other errors must be fixed in the editor.
    fn fix(&mut self, idx: usize) {
        // It could have been changed
        self.reload(idx);

        let message = match fix_note(&self.root, &self.notes[idx], false) {
            Ok(Some(fixed)) => {
                self.reload(idx);

                format!("added the front matter, created {}", fixed.created)
            }
            Ok(None) if self.notes[idx].data.is_ok() => "the note is already valid".to_string(),
            Ok(None) => "the front matter is not missing, press enter to edit it".to_string(),
            Err(err) => format!("{err:#}"),
        };

        self.list.message = Some(message);
    }

    fn count_invalid(&self) -> usize {
        self.notes.iter().filter(|note| note.data.is_err()).count()
    }

    fn update_list(&mut self) {
        let texts: Vec<String> = self.notes.iter().map(note_text).collect();

        self.list.update(&texts);
    }

    fn handle(&mut self, key: KeyEvent) -> ListEvent {
        match self.list.handle(key) {
            ListEvent::FilterChanged => {
                self.update_list();

                ListEvent::None
            }
            ListEvent::Action(Action::Other(KeyCode::Char('f'))) => {
                if let Some(idx) = self.list.selected() {
                    self.fix(idx);
                }

                ListEvent::None
            }
            event => event,
        }
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let selected = self.list.selected().map(|idx| &self.notes[idx]);
        let report = selected
            .map(|note| report(note, area.width))
            .unwrap_or_default();
        // Leave space for the list
        let height = u16::try_from(report.height())
            .unwrap_or(u16::MAX)
            .min(area.height.saturating_sub(MIN_LIST_HEIGHT));

        let [title, filter, body, report_area, status] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(height),
            Constraint::Length(1),
        ])
        .areas(area);

        frame.render_widget(Paragraph::new(report), report_area);

        let invalid = self.count_invalid();
        frame.render_widget(
            Line::from(format!(
                "{invalid} notes to fix, {} fixed",
                self.notes.len() - invalid
            )),
            title,
        );
        self.list.draw_filter(frame, filter);

        self.list.draw_body(
            frame,
            body,
            &self.root,
            selected.map(|note| note.path.as_path()),
            |found| note_line(&self.notes[found.index], found),
        );

        self.list.draw_status(frame, status, HELP);
    }
}

fn note_line(note: &NoteFile, found: &Match) -> Line<'static> {
    let (mark, color, chars) = match &note.data {
        // The reason changed after the filter
        Ok(_) => ("✓ ", Color::Green, [].as_slice()),
        Err(_) => ("! ", Color::Red, found.chars.as_slice()),
    };

    let mut line = vec![Span::styled(mark, Style::new().fg(color))];
    line.extend(fuzzy::highlight(&note_text(note), chars));

    Line::from(line)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::tui::tests::{code, key, screen};

    use crate::notes::read_notes;

    use super::*;

    const VALID: &str = "---\ntitle: Good\ndescription: d\ncreated: 2024-01-01\n---\n";

    fn example() -> (tempfile::TempDir, Vec<NoteFile>) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("journal")).unwrap();

        for (path, content) in [
            ("bytes.md", b"---\n\xff\n---\n".as_slice()),
            ("journal/yaml.md", b"---\ntitle: [a\ndescription: b\n---\n"),
            ("none.md", b"# No front matter\n"),
            ("valid.md", VALID.as_bytes()),
        ] {
            fs::write(dir.path().join(path), content).unwrap();
        }

        let notes = read_notes(dir.path())
            .unwrap()
            .into_iter()
            .filter(|note| note.data.is_err())
            .collect();

        (dir, notes)
    }

    #[test]
    fn finds_invalid_notes() {
        let (_dir, notes) = example();
        let texts: Vec<String> = notes.iter().map(note_text).collect();

        assert_eq!(texts.len(), 3);
        assert!(texts[0].starts_with("bytes.md  couldn't read the file: "));
        assert!(texts[1].starts_with("journal/yaml.md  couldn't parse the front matter: "));
        assert_eq!(texts[2], "none.md  missing or incomplete front matter");
        assert!(texts.iter().all(|text| !text.contains('\n')));
    }

    #[test]
    fn json_fields() {
        let (dir, notes) = example();
        let json: Vec<_> = notes
            .iter()
            .map(|note| serde_json::to_value(JsonNote::new(dir.path(), note)).unwrap())
            .collect();

        // Without a position
        assert_eq!(json[0]["path"], "bytes.md");
        for field in ["line", "column", "code", "help"] {
            assert!(json[0][field].is_null(), "{field}");
        }

        assert_eq!(json[2]["line"], 1);
        assert_eq!(json[2]["column"], 1);
        assert_eq!(json[2]["code"], "note::front_matter::missing");
        assert_eq!(json[2]["message"], "missing or incomplete front matter");
        assert!(json[2]["help"].is_string());
    }

    #[test]
    fn fixes_a_note() {
        let (dir, notes) = example();
        let mut app = App::new(dir.path(), notes);

        app.handle(key('G'));
        let out = screen(120, 30, |f| app.draw(f));
        assert!(out.contains("3 notes to fix, 0 fixed"), "{out}");
        assert!(out.contains("! none.md"), "{out}");
        assert!(out.contains("note::front_matter::missing"), "{out}");
        // The source is in the preview
        assert!(out.contains("# No front matter"), "{out}");

        assert_eq!(app.handle(code(KeyCode::Enter)), ListEvent::Edit(2));
        // Still wrong
        app.reload(2);
        assert_eq!(app.count_invalid(), 3);

        fs::write(dir.path().join("none.md"), VALID).unwrap();
        app.reload(2);
        let out = screen(120, 30, |f| app.draw(f));
        assert!(out.contains("2 notes to fix, 1 fixed"), "{out}");
        assert!(out.contains("✓ none.md  fixed"), "{out}");

        assert_eq!(app.handle(key('q')), ListEvent::Quit);
    }

    #[test]
    fn adds_the_missing_front_matter() {
        let (dir, notes) = example();
        let mut app = App::new(dir.path(), notes);
        let read = |path| fs::read(dir.path().join(path)).unwrap();

        // The other ones are not changed
        for path in ["bytes.md", "journal/yaml.md"] {
            let before = read(path);
            assert_eq!(app.handle(key('f')), ListEvent::None);
            assert!(app.list.message.is_some());
            assert_eq!(read(path), before);
            app.handle(key('j'));
        }
        assert_eq!(app.count_invalid(), 3);

        app.handle(key('f'));
        assert_eq!(app.count_invalid(), 2);
        let source = String::from_utf8(read("none.md")).unwrap();
        assert!(source.contains("title: \"No front matter\""), "{source}");
        let out = screen(120, 30, |f| app.draw(f));
        assert!(out.contains("2 notes to fix, 1 fixed"), "{out}");
        assert!(out.contains("added the front matter, created "), "{out}");

        // Only once
        app.handle(key('f'));
        assert_eq!(read("none.md"), source.as_bytes());
    }

    #[test]
    fn report_shows_the_position() {
        let dir = tempfile::tempdir().unwrap();
        let source = VALID.replace("2024-01-01", "2024-01-01\nlanguage: eng");
        fs::write(dir.path().join("a.md"), source).unwrap();

        let note = NoteFile::read(dir.path(), "a.md".into());
        assert_eq!(position(&note), Some((5, 11)));

        let text = report(&note, 80).to_string();

        for expected in [
            "a.md:5:11",
            "language: eng",
            "unknown language",
            "`en` and `it`",
        ] {
            assert!(text.contains(expected), "missing {expected} in {text}");
        }
    }

    #[test]
    fn filters_by_reason() {
        let (dir, notes) = example();
        let mut app = App::new(dir.path(), notes);

        for c in "/'missing".chars() {
            app.handle(key(c));
        }
        app.handle(code(KeyCode::Enter));

        assert_eq!(app.handle(key('e')), ListEvent::Edit(2));
    }
}
