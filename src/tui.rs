//! Shared parts of the terminal interfaces

use std::{
    fs,
    path::{Path, PathBuf},
};

use note::parser::parse;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    config::Config,
    edit::open_editor,
    fuzzy::{self, Match},
    render::{clean, render_note, wrap_plain},
};

/// Under this width the preview is hidden
const MIN_PREVIEW_WIDTH: u16 = 80;

/// Runs the function with the terminal in full screen, restoring it at the end.
pub fn with_terminal<T>(
    f: impl FnOnce(&mut DefaultTerminal) -> eyre::Result<T>,
) -> eyre::Result<T> {
    let mut terminal = ratatui::try_init()?;
    let res = f(&mut terminal);
    ratatui::try_restore()?;

    res
}

/// Gives the terminal to the function, like an editor, and takes it back.
fn suspend<T>(terminal: &mut DefaultTerminal, f: impl FnOnce() -> T) -> eyre::Result<T> {
    ratatui::try_restore()?;
    let res = f();
    *terminal = ratatui::try_init()?;
    terminal.clear()?;

    Ok(res)
}

/// Waits for an event, returning it if it's for a key that was pressed.
pub fn read_key() -> eyre::Result<Option<KeyEvent>> {
    match event::read()? {
        Event::Key(key) if key.kind != KeyEventKind::Release => Ok(Some(key)),
        _ => Ok(None),
    }
}

/// Opens the file in the editor. An error of the editor is returned as a message, to not close the
/// interface.
pub fn edit(
    terminal: &mut DefaultTerminal,
    config: &Config,
    path: &Path,
) -> eyre::Result<Option<String>> {
    let res = suspend(terminal, || open_editor(config, path))?;

    Ok(res.err().map(|err| format!("{err:#}")))
}

/// Action for a key in normal mode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Move(Motion),
    /// Scroll the preview by the lines
    Scroll(isize),
    Filter,
    SwitchTab,
    Quit,
    /// Key without a shared meaning
    Other(KeyCode),
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Lines(isize),
    HalfPages(isize),
    First,
    Last,
    /// Goes to a line, starting from 1
    Line(usize),
}

/// Vim keys in normal mode, with the state for the counts and the `g` prefix.
#[derive(Debug, Default)]
pub struct NormalKeys {
    count: Option<usize>,
    g: bool,
}

impl NormalKeys {
    pub fn handle(&mut self, key: KeyEvent) -> Action {
        if is_ctrl(key, 'c') {
            return Action::Quit;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        if let KeyCode::Char(c) = key.code
            && let Some(digit) = c.to_digit(10)
            && !ctrl
            && (digit != 0 || self.count.is_some())
        {
            let count = self.count.unwrap_or(0);
            // Prevent overflows
            self.count = Some((count * 10 + digit as usize).min(99_999));

            return Action::None;
        }

        let g = std::mem::take(&mut self.g);

        if key.code == KeyCode::Char('g') && !ctrl && !g {
            self.g = true;

            return Action::None;
        }

        let count = self.count.take();
        let times = count.unwrap_or(1) as isize;

        if g {
            return match key.code {
                KeyCode::Char('g') => Action::Move(count.map_or(Motion::First, Motion::Line)),
                KeyCode::Char('t' | 'T') => Action::SwitchTab,
                _ => Action::None,
            };
        }

        match key.code {
            KeyCode::Char('d') if ctrl => Action::Move(Motion::HalfPages(times)),
            KeyCode::Char('u') if ctrl => Action::Move(Motion::HalfPages(-times)),
            KeyCode::Char('e') if ctrl => Action::Scroll(times),
            KeyCode::Char('y') if ctrl => Action::Scroll(-times),
            KeyCode::Char('n') if ctrl => Action::Move(Motion::Lines(times)),
            KeyCode::Char('p') if ctrl => Action::Move(Motion::Lines(-times)),
            _ if ctrl => Action::None,
            KeyCode::Char('j') | KeyCode::Down => Action::Move(Motion::Lines(times)),
            KeyCode::Char('k') | KeyCode::Up => Action::Move(Motion::Lines(-times)),
            KeyCode::Char('G') => Action::Move(count.map_or(Motion::Last, Motion::Line)),
            KeyCode::Char('/') => Action::Filter,
            KeyCode::Char('q') => Action::Quit,
            KeyCode::Tab | KeyCode::BackTab => Action::SwitchTab,
            code => Action::Other(code),
        }
    }
}

/// Result of a key in insert mode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    Changed,
    Move(Motion),
    /// Back to normal mode
    Normal,
    Submit,
    SwitchInput,
    Quit,
    None,
}

/// Single line text input
#[derive(Debug, Default)]
pub struct Input {
    text: String,
    /// Index of the byte
    cursor: usize,
}

impl Input {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();

        Self {
            cursor: text.len(),
            text,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn handle(&mut self, key: KeyEvent) -> InputEvent {
        if is_ctrl(key, 'c') {
            return InputEvent::Quit;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let before = &self.text[..self.cursor];
        let prev = before.char_indices().next_back().map_or(0, |(idx, _)| idx);

        match key.code {
            KeyCode::Esc => InputEvent::Normal,
            KeyCode::Enter => InputEvent::Submit,
            KeyCode::Tab | KeyCode::BackTab => InputEvent::SwitchInput,
            KeyCode::Down => InputEvent::Move(Motion::Lines(1)),
            KeyCode::Up => InputEvent::Move(Motion::Lines(-1)),
            KeyCode::Char('n') if ctrl => InputEvent::Move(Motion::Lines(1)),
            KeyCode::Char('p') if ctrl => InputEvent::Move(Motion::Lines(-1)),
            KeyCode::Char('u') if ctrl => self.delete_from(0),
            KeyCode::Char('w') if ctrl => {
                let word = before.trim_end();
                let start = word
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(0, |(idx, c)| idx + c.len_utf8());

                self.delete_from(start)
            }
            KeyCode::Backspace => self.delete_from(prev),
            KeyCode::Delete => match self.text[self.cursor..].chars().next() {
                Some(_) => {
                    self.text.remove(self.cursor);

                    InputEvent::Changed
                }
                None => InputEvent::None,
            },
            KeyCode::Left => {
                self.cursor = prev;

                InputEvent::None
            }
            KeyCode::Right => {
                let next = self.text[self.cursor..].chars().next();
                self.cursor += next.map_or(0, char::len_utf8);

                InputEvent::None
            }
            KeyCode::Home => {
                self.cursor = 0;

                InputEvent::None
            }
            KeyCode::End => {
                self.cursor = self.text.len();

                InputEvent::None
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.text.insert(self.cursor, c);
                self.cursor += c.len_utf8();

                InputEvent::Changed
            }
            _ => InputEvent::None,
        }
    }

    fn delete_from(&mut self, start: usize) -> InputEvent {
        if start == self.cursor {
            return InputEvent::None;
        }

        self.text.drain(start..self.cursor);
        self.cursor = start;

        InputEvent::Changed
    }

    pub fn draw(&self, frame: &mut Frame<'_>, area: Rect, label: &str, focused: bool) {
        let style = if focused {
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::DarkGray)
        };

        let [label_area, text_area] =
            Layout::horizontal([Constraint::Length(label.width() as u16), Constraint::Min(1)])
                .areas(area);

        // Keep the cursor visible
        let column = self.text[..self.cursor].width() as u16;
        let scroll = (column + 1).saturating_sub(text_area.width);

        frame.render_widget(Span::styled(label.to_string(), style), label_area);
        frame.render_widget(
            Paragraph::new(self.text.as_str()).scroll((0, scroll)),
            text_area,
        );

        if focused {
            frame.set_cursor_position(Position::new(text_area.x + column - scroll, text_area.y));
        }
    }
}

fn is_ctrl(key: KeyEvent, c: char) -> bool {
    key.code == KeyCode::Char(c) && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// Selected line in a list
#[derive(Debug, Default)]
pub struct Selection {
    pub index: usize,
    /// First visible line
    pub offset: usize,
    height: usize,
}

impl Selection {
    pub fn apply(&mut self, motion: Motion, len: usize) {
        let last = len.saturating_sub(1);

        self.index = match motion {
            Motion::Lines(lines) => self.index.saturating_add_signed(lines),
            Motion::HalfPages(pages) => {
                let half = (self.height / 2).max(1) as isize;

                self.index.saturating_add_signed(half * pages)
            }
            Motion::First => 0,
            Motion::Last => last,
            Motion::Line(line) => line.saturating_sub(1),
        }
        .min(last);
    }

    pub fn reset(&mut self) {
        self.index = 0;
        self.offset = 0;
    }

    /// Draws the visible lines
    pub fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        len: usize,
        line: impl Fn(usize) -> Line<'static>,
    ) {
        self.height = usize::from(area.height);
        self.index = self.index.min(len.saturating_sub(1));
        self.offset = self
            .offset
            .max((self.index + 1).saturating_sub(self.height))
            .min(self.index);

        let end = len.min(self.offset + self.height);

        let lines: Vec<Line<'static>> = (self.offset..end)
            .map(|idx| {
                let line = line(idx);

                if idx == self.index {
                    line.style(Style::new().add_modifier(Modifier::REVERSED))
                } else {
                    line
                }
            })
            .collect();

        frame.render_widget(Paragraph::new(lines), area);
    }
}

/// What to show in the preview
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewTarget {
    pub path: PathBuf,
    /// Shows the source at this line, instead of the rendered note.
    pub line: Option<usize>,
}

/// Preview of a note, it's only read again when the target or the width change.
#[derive(Debug, Default)]
pub struct Preview {
    loaded: Option<(PreviewTarget, usize)>,
    lines: Vec<Line<'static>>,
    scroll: usize,
}

impl Preview {
    /// Reads the file again on the next draw
    pub fn invalidate(&mut self) {
        self.loaded = None;
    }

    pub fn scroll(&mut self, lines: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(lines)
            .min(self.lines.len().saturating_sub(1));
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        root: &Path,
        target: Option<PreviewTarget>,
    ) {
        let block = Block::new()
            .borders(Borders::LEFT)
            .border_style(Style::new().fg(Color::DarkGray));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let Some(target) = target else {
            self.loaded = None;
            self.lines.clear();

            return;
        };

        let width = usize::from(inner.width);
        let wanted = (target, width);

        if self.loaded.as_ref() != Some(&wanted) {
            self.load(root, &wanted.0, width, usize::from(inner.height));
            self.loaded = Some(wanted);
        }

        let end = self
            .lines
            .len()
            .min(self.scroll + usize::from(inner.height));

        frame.render_widget(Paragraph::new(self.lines[self.scroll..end].to_vec()), inner);
    }

    fn load(&mut self, root: &Path, target: &PreviewTarget, width: usize, height: usize) {
        self.scroll = 0;

        let source = match fs::read_to_string(root.join(&target.path)) {
            Ok(source) => source,
            Err(err) => {
                self.lines = wrap_plain(&format!("couldn't read the file: {err}"), width);

                return;
            }
        };

        let Some(selected) = target.line else {
            self.lines = match parse(&source) {
                Ok(note) => render_note(&note, width),
                // Still readable, and the error can be found
                Err(_) => wrap_plain(&source, width),
            };

            return;
        };

        self.lines.clear();
        for (idx, line) in source.lines().enumerate() {
            let is_selected = idx + 1 == selected;

            if is_selected {
                self.scroll = self.lines.len().saturating_sub(height / 2);
            }

            self.lines
                .extend(wrap_plain(line, width).into_iter().map(|line| {
                    if is_selected {
                        line.style(
                            Style::new()
                                .fg(Color::Black)
                                .bg(Color::Yellow)
                                // Visible also without the colors
                                .add_modifier(Modifier::BOLD),
                        )
                    } else {
                        line
                    }
                }));
        }
    }
}

/// What the interface has to do after a key
#[derive(Debug, PartialEq, Eq)]
pub enum ListEvent {
    /// The list needs to be updated
    FilterChanged,
    /// Open the item in the editor
    Edit(usize),
    Quit,
    /// Key that is not shared
    Action(Action),
    None,
}

/// List with a filter and a preview
#[derive(Debug, Default)]
pub struct FilterList {
    filter: Input,
    insert: bool,
    keys: NormalKeys,
    matches: Vec<Match>,
    selection: Selection,
    preview: Preview,
    /// Error to show until the next key
    pub message: Option<String>,
}

impl FilterList {
    /// Filters the items, the indexes in the matches and events are for these.
    pub fn update(&mut self, texts: &[String]) {
        let folded: Vec<String> = texts.iter().map(|text| fuzzy::fold(text)).collect();

        self.matches = fuzzy::filter(self.filter.text(), texts, &folded);
        self.selection.reset();
    }

    /// Shows the changes in the file of the preview
    pub fn refresh_preview(&mut self) {
        self.preview.invalidate();
    }

    pub fn selected(&self) -> Option<usize> {
        self.matches.get(self.selection.index).map(|m| m.index)
    }

    pub fn handle(&mut self, key: KeyEvent) -> ListEvent {
        self.message = None;

        if self.insert {
            match self.filter.handle(key) {
                InputEvent::Changed => return ListEvent::FilterChanged,
                InputEvent::Move(motion) => self.selection.apply(motion, self.matches.len()),
                InputEvent::Normal | InputEvent::Submit => self.insert = false,
                InputEvent::Quit => return ListEvent::Quit,
                InputEvent::SwitchInput | InputEvent::None => {}
            }

            return ListEvent::None;
        }

        match self.keys.handle(key) {
            Action::Move(motion) => self.selection.apply(motion, self.matches.len()),
            Action::Scroll(lines) => self.preview.scroll(lines),
            Action::Filter => self.insert = true,
            Action::Quit => return ListEvent::Quit,
            Action::Other(KeyCode::Char('e') | KeyCode::Enter) => {
                return self.selected().map_or(ListEvent::None, ListEvent::Edit);
            }
            Action::None => {}
            action @ (Action::SwitchTab | Action::Other(_)) => return ListEvent::Action(action),
        }

        ListEvent::None
    }

    pub fn draw_filter(&self, frame: &mut Frame<'_>, area: Rect) {
        self.filter.draw(frame, area, "Filter > ", self.insert);
    }

    /// Draws the list, and the preview of the note at the path.
    pub fn draw_body(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        root: &Path,
        path: Option<&Path>,
        line: impl Fn(&Match) -> Line<'static>,
    ) {
        let (list, preview) = split_preview(area);

        self.selection.draw(frame, list, self.matches.len(), |idx| {
            line(&self.matches[idx])
        });

        if let Some(area) = preview {
            let target = path.map(|path| PreviewTarget {
                path: path.to_path_buf(),
                line: None,
            });

            self.preview.draw(frame, area, root, target);
        }
    }

    pub fn draw_status(&self, frame: &mut Frame<'_>, area: Rect, help: &str) {
        draw_status(frame, area, self.insert, self.message.as_deref(), help);
    }
}

/// Splits the area for the list and the preview, if there is enough space.
pub fn split_preview(area: Rect) -> (Rect, Option<Rect>) {
    if area.width < MIN_PREVIEW_WIDTH {
        return (area, None);
    }

    let [list, preview] =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(area);

    (list, Some(preview))
}

/// Draws the mode, followed by an error or the help for the keys.
pub fn draw_status(
    frame: &mut Frame<'_>,
    area: Rect,
    insert: bool,
    message: Option<&str>,
    help: &str,
) {
    let (mode, color) = if insert {
        (" INSERT ", Color::Green)
    } else {
        (" NORMAL ", Color::Blue)
    };

    let text = match message {
        Some(message) => Span::styled(
            clean(message).replace('\n', " "),
            Style::new().fg(Color::Red),
        ),
        None => Span::styled(help.to_string(), Style::new().fg(Color::DarkGray)),
    };

    frame.render_widget(
        Line::from(vec![
            Span::styled(mode, Style::new().fg(Color::Black).bg(color)),
            Span::raw(" "),
            text,
        ]),
        area,
    );
}

#[cfg(test)]
pub mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    pub fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    pub fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    pub fn code(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Text on the screen
    pub fn screen(width: u16, height: u16, draw: impl FnOnce(&mut Frame<'_>)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(draw).unwrap();

        terminal.backend().to_string()
    }

    fn actions(keys: &[KeyEvent]) -> Vec<Action> {
        let mut normal = NormalKeys::default();

        keys.iter()
            .map(|key| normal.handle(*key))
            .filter(|action| *action != Action::None)
            .collect()
    }

    #[test]
    fn normal_mode_motions() {
        assert_eq!(
            actions(&[key('5'), key('j'), key('k')]),
            [
                Action::Move(Motion::Lines(5)),
                Action::Move(Motion::Lines(-1))
            ]
        );
        assert_eq!(
            actions(&[key('1'), key('0'), key('G'), key('G')]),
            [Action::Move(Motion::Line(10)), Action::Move(Motion::Last)]
        );
        assert_eq!(
            actions(&[key('g'), key('g'), key('g'), key('t'), key('g'), key('T')]),
            [
                Action::Move(Motion::First),
                Action::SwitchTab,
                Action::SwitchTab
            ]
        );
        assert_eq!(
            actions(&[ctrl('d'), ctrl('u'), ctrl('e'), ctrl('y')]),
            [
                Action::Move(Motion::HalfPages(1)),
                Action::Move(Motion::HalfPages(-1)),
                Action::Scroll(1),
                Action::Scroll(-1)
            ]
        );
        // An unknown sequence is cancelled
        assert_eq!(
            actions(&[key('g'), key('x'), key('j')]),
            [Action::Move(Motion::Lines(1))]
        );
        assert_eq!(
            actions(&[key('/'), key('q')]),
            [Action::Filter, Action::Quit]
        );
    }

    #[test]
    fn input_editing() {
        let mut input = Input::new("one due");

        assert_eq!(input.handle(key('è')), InputEvent::Changed);
        assert_eq!(input.text(), "one dueè");
        input.handle(code(KeyCode::Left));
        input.handle(code(KeyCode::Backspace));
        assert_eq!(input.text(), "one duè");
        input.handle(code(KeyCode::Delete));
        assert_eq!(input.text(), "one du");
        input.handle(ctrl('w'));
        assert_eq!(input.text(), "one ");
        input.handle(ctrl('u'));
        assert_eq!(input.text(), "");
        assert_eq!(input.handle(ctrl('u')), InputEvent::None);
        assert_eq!(input.handle(code(KeyCode::Esc)), InputEvent::Normal);
    }

    #[test]
    fn selection_stays_in_the_list() {
        let mut selection = Selection::default();

        selection.apply(Motion::Lines(-1), 3);
        assert_eq!(selection.index, 0);
        selection.apply(Motion::Lines(10), 3);
        assert_eq!(selection.index, 2);
        selection.apply(Motion::Line(2), 3);
        assert_eq!(selection.index, 1);
        selection.apply(Motion::Last, 0);
        assert_eq!(selection.index, 0);
    }

    #[test]
    fn selection_scrolls() {
        let mut selection = Selection::default();
        selection.apply(Motion::Line(5), 9);

        let out = screen(3, 2, |f| {
            selection.draw(f, f.area(), 9, |i| Line::from(i.to_string()));
        });

        assert!(out.contains('3') && out.contains('4') && !out.contains('5'));
    }
}
