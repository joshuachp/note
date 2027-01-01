//! Interface to query the notes, and to fuzzy find the results

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread,
    time::Duration,
};

use eyre::Context;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, KeyCode, KeyEvent},
    layout::{Constraint, Layout},
    style::{Color, Style},
    text::{Line, Span},
};
use tracing::instrument;

use crate::{
    backend::{Backend, Find, Item, Search},
    config::Config,
    edit::open_editor,
    fuzzy::{self, Match},
    notes::{log_invalid, read_without_templates},
    output::{OutputArgs, OutputFormat, print_json, print_lines},
    query::FullText,
    tui::{
        Action, Input, InputEvent, NormalKeys, Preview, PreviewTarget, Selection, draw_status,
        read_key, split_preview, with_terminal,
    },
};

/// Time without changes before running the query
const DEBOUNCE: Duration = Duration::from_millis(80);
const TICK: Duration = Duration::from_millis(30);

const HELP: &str =
    "enter open · i query · / filter · tab switch · j/k move · ^e/^y scroll · q quit";

/// Finds a note by the name of the file.
#[instrument(skip(config))]
pub fn find(config: &Config, query: Option<&str>, output: OutputArgs) -> eyre::Result<()> {
    let root = config.note_path.clone();

    print_or_pick(config, query, output, Find { root }, None)
}

/// Finds a note by a line in its content.
#[instrument(skip(config))]
pub fn search(config: &Config, query: Option<&str>, output: OutputArgs) -> eyre::Result<()> {
    let root = config.note_path.clone();

    print_or_pick(config, query, output, Search { root }, None)
}

/// Full text search of the notes.
#[instrument(skip(config))]
pub fn query(config: &Config, query: Option<&str>, output: OutputArgs) -> eyre::Result<()> {
    let notes = read_without_templates(&config.note_path)?;

    // In the interface only the number is shown
    if output.format().is_some() {
        log_invalid(&notes);
    }

    let broken = notes.iter().filter(|note| note.data.is_err()).count();
    let message = (broken > 0).then(|| format!("{broken} notes couldn't be parsed"));
    let index = FullText::new(notes)?;

    print_or_pick(config, query, output, index, message)
}

/// Prints the results, or opens the interface with an optional message.
fn print_or_pick(
    config: &Config,
    query: Option<&str>,
    output: OutputArgs,
    backend: impl Backend + 'static,
    message: Option<String>,
) -> eyre::Result<()> {
    let Some(format) = output.format() else {
        return pick(config, query, backend, message);
    };

    let query = query.unwrap_or_default();
    backend.check(query)?;
    let items = backend.run(query)?;

    match format {
        OutputFormat::Text => print_lines(items.iter().map(Item::output_line)),
        OutputFormat::Json => {
            let results: Vec<_> = items
                .iter()
                .map(|item| item.json(&config.note_path))
                .collect();

            print_json(&results)
        }
    }
}

fn pick(
    config: &Config,
    query: Option<&str>,
    backend: impl Backend + 'static,
    message: Option<String>,
) -> eyre::Result<()> {
    let mut picker = Picker::new(&config.note_path, query, message);

    let worker = Worker::spawn(backend);
    let selected = with_terminal(|terminal| picker.run(terminal, &worker))?;

    match selected {
        Some(path) => open_editor(config, &config.note_path.join(path)),
        None => Ok(()),
    }
}

/// Query results, with the id of the request
type Response = (u64, eyre::Result<Vec<Item>>);

/// Runs the queries in another thread, to not block the interface.
struct Worker {
    requests: Sender<(u64, String)>,
    responses: Receiver<Response>,
}

impl Worker {
    fn spawn(backend: impl Backend + 'static) -> Self {
        let (requests, requests_rx) = channel::<(u64, String)>();
        let (responses_tx, responses) = channel();

        // Exits when the interface drops the channels
        thread::spawn(move || {
            // The first query is already complete
            let mut debounce = false;

            while let Ok(mut request) = requests_rx.recv() {
                if debounce {
                    loop {
                        match requests_rx.recv_timeout(DEBOUNCE) {
                            Ok(newer) => request = newer,
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
                debounce = true;

                let (id, query) = request;
                if responses_tx.send((id, backend.run(&query))).is_err() {
                    return;
                }
            }
        });

        Self {
            requests,
            responses,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Query,
    Filter,
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Continue,
    Quit,
    Open(PathBuf),
}

struct Picker {
    root: PathBuf,
    mode: Mode,
    query: Input,
    filter: Input,
    keys: NormalKeys,
    items: Vec<Item>,
    /// Text of the items without accents, to not do it for every change of the filter.
    folded: Vec<String>,
    matches: Vec<Match>,
    selection: Selection,
    preview: Preview,
    message: Option<String>,
    /// Id of the last query
    last_id: u64,
    /// The query changed and must be sent
    changed: bool,
    loading: bool,
}

impl Picker {
    fn new(root: &Path, query: Option<&str>, message: Option<String>) -> Self {
        let query = query.unwrap_or_default();

        Self {
            root: root.to_path_buf(),
            mode: if query.is_empty() {
                Mode::Query
            } else {
                Mode::Filter
            },
            query: Input::new(query),
            filter: Input::default(),
            keys: NormalKeys::default(),
            items: Vec::new(),
            folded: Vec::new(),
            matches: Vec::new(),
            selection: Selection::default(),
            preview: Preview::default(),
            message,
            last_id: 0,
            changed: true,
            loading: true,
        }
    }

    fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        worker: &Worker,
    ) -> eyre::Result<Option<PathBuf>> {
        let mut redraw = true;

        loop {
            if std::mem::take(&mut self.changed) {
                self.last_id += 1;
                self.loading = true;
                worker
                    .requests
                    .send((self.last_id, self.query.text().to_string()))
                    .wrap_err("the search stopped")?;
            }

            while let Ok((id, result)) = worker.responses.try_recv() {
                self.receive(id, result);
                redraw = true;
            }

            if std::mem::take(&mut redraw) {
                terminal.draw(|frame| self.draw(frame))?;
            }

            // Only wake up for the results
            if self.loading && !event::poll(TICK)? {
                continue;
            }

            redraw = true;

            if let Some(key) = read_key()? {
                match self.handle(key) {
                    Outcome::Continue => {}
                    Outcome::Quit => return Ok(None),
                    Outcome::Open(path) => return Ok(Some(path)),
                }
            }
        }
    }

    fn receive(&mut self, id: u64, result: eyre::Result<Vec<Item>>) {
        // There is a newer query
        if id != self.last_id {
            return;
        }

        self.loading = false;

        match result {
            Ok(items) => {
                self.folded = items.iter().map(|item| fuzzy::fold(&item.text)).collect();
                self.items = items;
                // Keep the message from the start, like the broken notes
                if id > 1 {
                    self.message = None;
                }
                self.update_matches();
            }
            // Keep the previous results while the query is incomplete
            Err(err) => self.message = Some(format!("{err:#}")),
        }
    }

    fn update_matches(&mut self) {
        self.matches = fuzzy::filter(self.filter.text(), &self.items, &self.folded);
        self.selection.reset();
    }

    fn selected(&self) -> Option<&Item> {
        self.matches
            .get(self.selection.index)
            .map(|m| &self.items[m.index])
    }

    fn open(&self) -> Outcome {
        match self.selected() {
            Some(item) => Outcome::Open(item.path.clone()),
            None => Outcome::Continue,
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Outcome {
        let input = match self.mode {
            Mode::Normal => return self.handle_normal(key),
            Mode::Query => &mut self.query,
            Mode::Filter => &mut self.filter,
        };

        match (input.handle(key), self.mode) {
            (InputEvent::Changed, Mode::Query) => self.changed = true,
            (InputEvent::Changed, _) => self.update_matches(),
            (InputEvent::Move(motion), _) => self.selection.apply(motion, self.matches.len()),
            (InputEvent::Normal, _) => self.mode = Mode::Normal,
            (InputEvent::SwitchInput, Mode::Query) => self.mode = Mode::Filter,
            (InputEvent::SwitchInput, _) => self.mode = Mode::Query,
            (InputEvent::Submit, _) => return self.open(),
            (InputEvent::Quit, _) => return Outcome::Quit,
            (InputEvent::None, _) => {}
        }

        Outcome::Continue
    }

    fn handle_normal(&mut self, key: KeyEvent) -> Outcome {
        match self.keys.handle(key) {
            Action::Move(motion) => self.selection.apply(motion, self.matches.len()),
            Action::Scroll(lines) => self.preview.scroll(lines),
            Action::Filter => self.mode = Mode::Filter,
            Action::Other(KeyCode::Char('i')) => self.mode = Mode::Query,
            Action::Other(KeyCode::Enter) => return self.open(),
            Action::Quit => return Outcome::Quit,
            Action::SwitchTab | Action::Other(_) | Action::None => {}
        }

        Outcome::Continue
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        let [query, filter, count, body, status] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        self.query
            .draw(frame, query, "Query  > ", self.mode == Mode::Query);
        self.filter
            .draw(frame, filter, "Filter > ", self.mode == Mode::Filter);

        let loading = if self.loading { " …" } else { "" };
        frame.render_widget(
            Span::styled(
                format!("{}/{}{loading}", self.matches.len(), self.items.len()),
                Style::new().fg(Color::DarkGray),
            ),
            count,
        );

        let (list, preview) = split_preview(body);

        let Self {
            selection,
            matches,
            items,
            ..
        } = self;
        selection.draw(frame, list, matches.len(), |idx| {
            let found = &matches[idx];

            Line::from(fuzzy::highlight(&items[found.index].text, &found.chars))
        });

        if let Some(area) = preview {
            let target = self.selected().map(|item| PreviewTarget {
                path: item.path.clone(),
                line: item.line(),
            });

            self.preview.draw(frame, area, &self.root, target);
        }

        draw_status(
            frame,
            status,
            self.mode != Mode::Normal,
            self.message.as_deref(),
            HELP,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crate::backend::Details;
    use crate::tui::tests::{code, ctrl, key, screen};

    use super::*;

    fn items(texts: &[&str]) -> Vec<Item> {
        texts
            .iter()
            .map(|text| Item {
                path: PathBuf::from(text),
                text: text.to_string(),
                details: Details::File {},
            })
            .collect()
    }

    fn picker(query: Option<&str>, texts: &[&str]) -> Picker {
        let mut picker = Picker::new(Path::new("/nonexistent"), query, None);
        picker.last_id = 1;
        picker.changed = false;
        picker.receive(1, Ok(items(texts)));

        picker
    }

    fn press(picker: &mut Picker, text: &str) {
        for c in text.chars() {
            assert_eq!(picker.handle(key(c)), Outcome::Continue);
        }
    }

    #[test]
    fn starts_on_the_right_input() {
        assert_eq!(picker(None, &[]).mode, Mode::Query);
        assert_eq!(picker(Some(""), &[]).mode, Mode::Query);
        assert_eq!(picker(Some("a"), &[]).mode, Mode::Filter);
    }

    #[test]
    fn filter_does_not_run_the_query() {
        let mut picker = picker(Some("x"), &["foo.md", "bar.md"]);

        press(&mut picker, "bar");

        assert!(!picker.changed);
        assert_eq!(
            picker.handle(code(KeyCode::Enter)),
            Outcome::Open("bar.md".into())
        );
    }

    #[test]
    fn changing_the_query_keeps_the_filter() {
        let mut picker = picker(Some("x"), &["foo.md", "bar.md"]);

        press(&mut picker, "bar");
        picker.handle(code(KeyCode::Tab));
        assert_eq!(picker.mode, Mode::Query);
        press(&mut picker, "y");
        assert!(picker.changed);
        assert_eq!(picker.query.text(), "xy");

        picker.last_id = 2;
        // Outdated
        picker.receive(1, Ok(items(&["bar-old.md"])));
        assert_eq!(picker.selected().unwrap().text, "bar.md");

        picker.receive(2, Ok(items(&["foo.md", "bar2.md"])));
        assert_eq!(picker.matches.len(), 1);
        assert_eq!(picker.selected().unwrap().text, "bar2.md");
    }

    #[test]
    fn error_keeps_the_results() {
        let mut picker = picker(None, &["foo.md"]);

        picker.last_id = 2;
        picker.receive(2, Err(eyre::eyre!("bad regex")));
        assert_eq!(picker.matches.len(), 1);

        let out = screen(60, 6, |f| picker.draw(f));
        assert!(out.contains("bad regex") && out.contains("foo.md"), "{out}");

        picker.last_id = 3;
        picker.receive(3, Ok(Vec::new()));
        assert_eq!(picker.message, None);
        assert_eq!(picker.handle(code(KeyCode::Enter)), Outcome::Continue);
    }

    #[test]
    fn normal_mode() {
        let mut picker = picker(Some("x"), &["a.md", "b.md", "c.md"]);

        picker.handle(ctrl('n'));
        picker.handle(code(KeyCode::Esc));
        assert_eq!(picker.mode, Mode::Normal);
        press(&mut picker, "j");
        assert_eq!(picker.selected().unwrap().text, "c.md");
        press(&mut picker, "gg");
        assert_eq!(picker.selected().unwrap().text, "a.md");
        press(&mut picker, "i");
        assert_eq!(picker.mode, Mode::Query);
        picker.handle(code(KeyCode::Esc));
        press(&mut picker, "/");
        assert_eq!(picker.mode, Mode::Filter);
        picker.handle(code(KeyCode::Esc));
        assert_eq!(picker.handle(key('q')), Outcome::Quit);
    }

    #[test]
    fn previews_the_line_of_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let content: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        std::fs::write(dir.path().join("a.md"), content).unwrap();

        let mut picker = Picker::new(dir.path(), Some("x"), None);
        picker.last_id = 1;
        picker.receive(
            1,
            Ok(vec![Item {
                path: "a.md".into(),
                text: "a.md  A".to_string(),
                details: Details::Note {
                    title: "A".to_string(),
                    score: 1.,
                    line: Some(40),
                    text: Some("line 40".to_string()),
                },
            }]),
        );

        let out = screen(120, 12, |f| picker.draw(f));
        assert!(out.contains("line 40") && !out.contains("line 1 "), "{out}");
    }

    #[test]
    fn worker_only_runs_the_last_query() {
        struct Echo;

        impl Backend for Echo {
            fn run(&self, query: &str) -> eyre::Result<Vec<Item>> {
                Ok(items(&[query]))
            }
        }

        let worker = Worker::spawn(Echo);
        let receive = || {
            worker
                .responses
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
        };

        worker.requests.send((0, String::new())).unwrap();
        assert_eq!(receive().0, 0);

        let start = Instant::now();
        for (id, query) in [(1, "a"), (2, "ab"), (3, "abc")] {
            worker.requests.send((id, query.to_string())).unwrap();
        }
        let (id, result) = receive();

        assert!(start.elapsed() >= DEBOUNCE);
        assert_eq!(id, 3);
        assert_eq!(result.unwrap()[0].text, "abc");
    }
}
