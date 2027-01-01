//! Interface for the review

use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

use crate::{
    config::Config,
    fuzzy::{self, Match},
    notes::NoteFile,
    tui::{Action, FilterList, ListEvent, edit, read_key, with_terminal},
};

use super::{Review, is_due};

const HELP: &str =
    "space reviewed · u undo · enter edit · / filter · a due only · gt tab · ^e/^y scroll · q quit";

pub fn run(config: &Config, review: Review) -> eyre::Result<()> {
    let mut app = App::new(review);

    with_terminal(|terminal| app.run(config, terminal))
}

struct App {
    review: Review,
    /// List of the visible notes
    list: FilterList,
}

impl App {
    fn new(review: Review) -> Self {
        let mut app = Self {
            review,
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
                ListEvent::Edit(visible) => {
                    let note = &mut self.review.notes[self.review.visible[visible]];

                    self.list.message = edit(terminal, config, &self.review.root.join(&note.path))?;

                    note.reload(&self.review.root);
                    self.list.refresh_preview();
                }
                ListEvent::FilterChanged | ListEvent::Action(_) | ListEvent::None => {}
            }
        }
    }

    fn update_list(&mut self) {
        let texts: Vec<String> = self
            .review
            .visible
            .iter()
            .map(|idx| note_text(&self.review.notes[*idx]))
            .collect();

        self.list.update(&texts);
    }

    /// Index of the selected note
    fn selected(&self) -> Option<usize> {
        self.list.selected().map(|idx| self.review.visible[idx])
    }

    /// Returns the event for the keys that are not handled here.
    fn handle(&mut self, key: KeyEvent) -> ListEvent {
        match self.list.handle(key) {
            ListEvent::FilterChanged => self.update_list(),
            ListEvent::Action(Action::SwitchTab) => {
                self.review.switch_tab();
                self.update_list();
            }
            ListEvent::Action(Action::Other(KeyCode::Char('a'))) => {
                self.review.toggle_only_due();
                self.update_list();
            }
            ListEvent::Action(Action::Other(KeyCode::Char(' '))) => {
                if let Some(idx) = self.selected() {
                    let res = self.review.toggle(idx);
                    self.written(res);
                }
            }
            ListEvent::Action(Action::Other(KeyCode::Char('u'))) => {
                let res = self.review.undo();
                self.written(res);
            }
            event => return event,
        }

        ListEvent::None
    }

    fn written(&mut self, res: eyre::Result<()>) {
        if let Err(err) = res {
            self.list.message = Some(format!("{err:#}"));
        }

        self.list.refresh_preview();
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        let [tabs, filter, body, status] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        frame.render_widget(self.tabs(), tabs);
        self.list.draw_filter(frame, filter);

        let selected = self.selected();
        let review = &self.review;
        self.list.draw_body(
            frame,
            body,
            &review.root,
            selected.map(|idx| review.notes[idx].path.as_path()),
            |found| note_line(review, &review.notes[review.visible[found.index]], found),
        );

        self.list.draw_status(frame, status, HELP);
    }

    fn tabs(&self) -> Line<'static> {
        let tab = |name: &str, journal: bool| {
            let style = if self.review.journal == journal {
                Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            } else {
                Style::new().fg(Color::DarkGray)
            };

            Span::styled(
                format!(" {name} ({} due) ", self.review.count_due(journal)),
                style,
            )
        };

        let only_due = if self.review.only_due {
            "  due only"
        } else {
            ""
        };

        Line::from(vec![
            tab("Notes", false),
            Span::raw(" "),
            tab("Journal", true),
            Span::styled(only_due, Style::new().fg(Color::Yellow)),
        ])
    }
}

/// Text used for the filter
fn note_text(note: &NoteFile) -> String {
    let path = note.path.display();

    match &note.data {
        Ok(data) => format!("{}  {path}", data.title),
        Err(err) => format!("{path}  {err}"),
    }
}

fn note_line(review: &Review, note: &NoteFile, found: &Match) -> Line<'static> {
    let (mark, color, date) = match &note.data {
        Ok(data) => {
            let due = is_due(data, review.today, review.days);

            match data.reviewed {
                Some(date) if due => ("  ", Color::Yellow, date.to_string()),
                Some(date) => ("✓ ", Color::Green, date.to_string()),
                None if due => ("  ", Color::Yellow, "never".to_string()),
                // Too recent to need a review
                None => ("  ", Color::DarkGray, "new".to_string()),
            }
        }
        Err(_) => ("! ", Color::Red, "error".to_string()),
    };

    let mut line = vec![Span::styled(
        format!("{mark}{date:<10}  "),
        Style::new().fg(color),
    )];
    line.extend(fuzzy::highlight(&note_text(note), &found.chars));

    Line::from(line)
}

#[cfg(test)]
mod tests {
    use crate::tui::tests::{code, key, screen};

    use super::{
        super::tests::{notes, review},
        *,
    };

    fn press(app: &mut App, text: &str) {
        for c in text.chars() {
            assert_eq!(app.handle(key(c)), ListEvent::None);
        }
    }

    #[test]
    fn marks_in_the_interface() {
        let dir = notes(&[
            ("a.md", "2024-01-01", None),
            ("b.md", "2024-01-02", None),
            ("journal/c.md", "2024-01-03", None),
            ("d.md", "2024-03-30", None),
        ]);
        let mut app = App::new(review(&dir));

        press(&mut app, "j ");
        let out = screen(120, 8, |f| app.draw(f));
        assert!(out.contains("Notes (1 due)"), "{out}");
        assert!(out.contains("✓ 2024-03-31  T b  b.md"), "{out}");
        assert!(out.contains("  never       T a  a.md"), "{out}");
        assert!(out.contains("  new         T d  d.md"), "{out}");
        // Preview
        assert!(out.contains("reviewed 2024-03-31"), "{out}");

        press(&mut app, "u");
        let out = screen(120, 8, |f| app.draw(f));
        assert!(out.contains("Notes (2 due)") && !out.contains('✓'), "{out}");

        press(&mut app, "gt");
        let out = screen(60, 8, |f| app.draw(f));
        assert!(out.contains("c.md") && !out.contains("a.md"), "{out}");
    }

    #[test]
    fn filters_and_edits() {
        let dir = notes(&[
            ("one.md", "2024-01-01", None),
            ("two.md", "2024-01-02", None),
        ]);
        let mut app = App::new(review(&dir));

        press(&mut app, "/two");
        // Confirms the filter
        assert_eq!(app.handle(code(KeyCode::Enter)), ListEvent::None);

        assert_eq!(app.handle(key('e')), ListEvent::Edit(1));
        assert_eq!(app.handle(key('q')), ListEvent::Quit);
    }
}
