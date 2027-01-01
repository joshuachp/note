//! Renders markdown into styled lines for the terminal

use std::borrow::Cow;

use note::parser::Markdown;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const QUOTE: Style = Style::new().fg(Color::DarkGray);
const MARKER: Style = Style::new().fg(Color::Yellow);
const CODE: Style = Style::new().fg(Color::Green);
const DIM: Style = Style::new().fg(Color::DarkGray);
const LINK: Style = Style::new()
    .fg(Color::Blue)
    .add_modifier(Modifier::UNDERLINED);

/// Column separator and its display width
const COLUMN_SEP: &str = " │ ";
const COLUMN_SEP_WIDTH: usize = 3;
const MIN_COLUMN_WIDTH: usize = 3;

/// Text with a single style, a `\n` is a forced break.
type Piece = (String, Style);

/// Renders the events of a markdown document, wrapping the text to the width.
pub fn render(events: &[Event<'_>], width: usize) -> Vec<Line<'static>> {
    let mut renderer = Renderer::new(width);

    for event in events {
        renderer.event(event);
    }

    renderer.flush();
    renderer.lines
}

/// Renders the metadata and the content of a note.
pub fn render_note(note: &Markdown<'_>, width: usize) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);

    let mut dates = format!("created {}", note.created);
    for (name, date) in [("updated", note.updated), ("reviewed", note.reviewed)] {
        if let Some(date) = date {
            dates.push_str(&format!(" · {name} {date}"));
        }
    }

    let mut lines = Vec::new();

    if !starts_with_title(note) {
        lines.push(Line::from(Span::styled(
            clean(&note.title).into_owned(),
            Style::new().add_modifier(Modifier::BOLD),
        )));
    }

    if !note.tags.is_empty() {
        let mut tags: Vec<String> = note
            .tags
            .iter()
            .map(|tag| format!("#{}", clean(tag)))
            .collect();
        tags.sort();

        lines.push(Line::from(Span::styled(
            tags.join(" "),
            Style::new().fg(Color::Yellow),
        )));
    }

    lines.push(Line::from(Span::styled(dates, dim)));
    lines.push(Line::default());
    lines.extend(render(&note.content, width));

    lines
}

/// Checks if the first heading is the title, like in the template, to not show it twice.
fn starts_with_title(note: &Markdown<'_>) -> bool {
    let mut events = note.content.iter();

    if !matches!(events.next(), Some(Event::Start(Tag::Heading { .. }))) {
        return false;
    }

    let mut heading = String::new();
    for event in events {
        match event {
            Event::Text(text) | Event::Code(text) => heading.push_str(text),
            Event::End(TagEnd::Heading(_)) => break,
            _ => {}
        }
    }

    heading == note.title
}

/// Wraps unformatted text, without interpreting it.
pub fn wrap_plain(text: &str, width: usize) -> Vec<Line<'static>> {
    wrap(&[(clean(text).into_owned(), Style::new())], width)
        .into_iter()
        .map(into_line)
        .collect()
}

/// Removes the control characters, so a note cannot send escape sequences to the terminal.
pub fn clean(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c.is_control() && c != '\n') {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }

    Cow::Owned(out)
}

#[derive(Debug)]
enum Container {
    Quote,
    /// The marker is present until it gets printed in front of the first line
    Item {
        marker: Option<String>,
        width: usize,
    },
}

#[derive(Debug, Default)]
struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<Vec<Piece>>>,
}

#[derive(Debug)]
struct LinkStart {
    url: String,
    /// Index in the inline pieces where the text of the link starts
    start: usize,
}

#[derive(Debug)]
struct Renderer {
    width: usize,
    lines: Vec<Line<'static>>,
    inline: Vec<Piece>,
    styles: Vec<Style>,
    containers: Vec<Container>,
    /// Next number for the ordered lists
    lists: Vec<Option<u64>>,
    links: Vec<LinkStart>,
    code: Option<String>,
    table: Option<Table>,
    skip_metadata: bool,
}

impl Renderer {
    fn new(width: usize) -> Self {
        Self {
            width: width.max(1),
            lines: Vec::new(),
            inline: Vec::new(),
            styles: Vec::new(),
            containers: Vec::new(),
            lists: Vec::new(),
            links: Vec::new(),
            code: None,
            table: None,
            skip_metadata: false,
        }
    }

    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if self.skip_metadata {
                    return;
                }

                match &mut self.code {
                    Some(code) => code.push_str(text),
                    None => self.push(text, Style::new()),
                }
            }
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.push(text, CODE)
            }
            Event::Html(text) | Event::InlineHtml(text) => self.push(text, DIM),
            Event::FootnoteReference(name) => self.push(&format!("[^{name}]"), LINK),
            Event::SoftBreak => self.push(" ", Style::new()),
            Event::HardBreak => self.push("\n", Style::new()),
            Event::Rule => {
                self.start_block();
                let width = self.available();
                self.emit(vec![("─".repeat(width), DIM)]);
            }
            Event::TaskListMarker(done) => {
                let checkbox = if *done { "☑ " } else { "☐ " };

                if let Some(Container::Item { marker, width }) = self.containers.last_mut()
                    && marker.is_some()
                {
                    *width = checkbox.width();
                    *marker = Some(checkbox.to_string());
                }
            }
        }
    }

    fn start(&mut self, tag: &Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock | Tag::DefinitionList => self.start_block(),
            Tag::Heading { level, .. } => {
                self.start_block();

                let style = Style::new().add_modifier(Modifier::BOLD);
                let style = match level {
                    HeadingLevel::H1 => style.fg(Color::Magenta).add_modifier(Modifier::UNDERLINED),
                    _ => style.fg(Color::Cyan),
                };

                self.styles.push(style);

                if *level != HeadingLevel::H1 {
                    let marker = format!("{} ", "#".repeat(*level as usize));
                    self.push(&marker, Style::new());
                }
            }
            Tag::BlockQuote(kind) => {
                self.start_block();
                self.containers.push(Container::Quote);

                if let Some(kind) = kind {
                    self.emit(vec![(
                        format!("{kind:?}"),
                        MARKER.add_modifier(Modifier::BOLD),
                    )]);
                }
            }
            Tag::CodeBlock(kind) => {
                self.start_block();
                self.code = Some(String::new());

                if let CodeBlockKind::Fenced(language) = kind
                    && !language.is_empty()
                {
                    self.emit(vec![(clean(language).into_owned(), DIM)]);
                }
            }
            Tag::List(first) => {
                // A nested list stays attached to its item
                if self.lists.is_empty() {
                    self.start_block();
                } else {
                    self.flush();
                }

                self.lists.push(*first);
            }
            Tag::Item => {
                self.flush();

                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}. ");
                        *number += 1;
                        marker
                    }
                    _ => "• ".to_string(),
                };

                self.push_item(marker);
            }
            Tag::FootnoteDefinition(name) => {
                self.start_block();
                self.push_item(format!("[^{}] ", clean(name)));
            }
            Tag::DefinitionListTitle => {
                self.flush();
                self.styles.push(Style::new().add_modifier(Modifier::BOLD));
            }
            Tag::DefinitionListDefinition => {
                self.flush();
                self.push_item(": ".to_string());
            }
            Tag::Table(alignments) => {
                self.start_block();
                self.table = Some(Table {
                    alignments: alignments.clone(),
                    rows: Vec::new(),
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(Vec::new());
                }
            }
            Tag::TableCell => {}
            Tag::Emphasis => self
                .styles
                .push(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.styles.push(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self
                .styles
                .push(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Superscript | Tag::Subscript => {}
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                if matches!(tag, Tag::Image { .. }) {
                    self.push("Image: ", DIM);
                }

                self.links.push(LinkStart {
                    url: clean(dest_url).into_owned(),
                    start: self.inline.len(),
                });
                self.styles.push(LINK);
            }
            Tag::MetadataBlock(_) => self.skip_metadata = true,
        }
    }

    fn end(&mut self, tag: &TagEnd) {
        match tag {
            TagEnd::Heading(_) | TagEnd::DefinitionListTitle => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::CodeBlock => {
                let code = self.code.take().unwrap_or_default();

                for line in code.lines() {
                    self.emit(vec![(format!("  {}", clean(line)), CODE)]);
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::Item | TagEnd::FootnoteDefinition | TagEnd::DefinitionListDefinition => {
                self.flush();

                // Empty item
                if self.has_marker() {
                    self.emit(Vec::new());
                }

                self.containers.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);

                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.emit_table(table);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();

                if let Some(link) = self.links.pop() {
                    let text: String = self.inline[link.start..]
                        .iter()
                        .map(|(text, _)| text.as_str())
                        .collect();

                    if text.is_empty() {
                        self.push(&link.url, LINK);
                    } else if text != link.url && !link.url.is_empty() {
                        self.push(&format!(" ({})", link.url), DIM);
                    }
                }
            }
            TagEnd::MetadataBlock(_) => self.skip_metadata = false,
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.flush(),
            TagEnd::DefinitionList
            | TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::Superscript
            | TagEnd::Subscript => {}
        }
    }

    fn push(&mut self, text: &str, style: Style) {
        let style = self
            .styles
            .iter()
            .fold(Style::new(), |acc, s| acc.patch(*s))
            .patch(style);

        self.inline.push((clean(text).into_owned(), style));
    }

    fn push_item(&mut self, marker: String) {
        self.containers.push(Container::Item {
            width: marker.width(),
            marker: Some(marker),
        });
    }

    fn has_marker(&self) -> bool {
        matches!(
            self.containers.last(),
            Some(Container::Item {
                marker: Some(_),
                ..
            })
        )
    }

    /// Ends the previous block and leaves an empty line after it.
    fn start_block(&mut self) {
        self.flush();

        // The first block of an item is on the same line of the marker
        if self.lines.is_empty() || self.has_marker() {
            return;
        }

        let is_blank = self.lines.last().is_some_and(|line| {
            line.spans
                .iter()
                .all(|s| s.content.trim_matches([' ', '│']).is_empty())
        });

        if !is_blank {
            self.emit(Vec::new());
        }
    }

    /// Width left for the text inside of the containers.
    fn available(&self) -> usize {
        let used: usize = self
            .containers
            .iter()
            .map(|container| match container {
                Container::Quote => 2,
                Container::Item { width, .. } => *width,
            })
            .sum();

        self.width.saturating_sub(used).max(1)
    }

    fn flush(&mut self) {
        if self.inline.is_empty() {
            return;
        }

        let mut inline = std::mem::take(&mut self.inline);

        // Html blocks include the final new line
        if let Some((text, _)) = inline.last_mut()
            && text.ends_with('\n')
        {
            text.pop();
        }

        for line in wrap(&inline, self.available()) {
            self.emit(line);
        }
    }

    /// Adds a line with the prefix of all the containers.
    fn emit(&mut self, pieces: Vec<Piece>) {
        let mut line = Vec::with_capacity(self.containers.len() + pieces.len());

        for container in &mut self.containers {
            match container {
                Container::Quote => line.push(("│ ".to_string(), QUOTE)),
                Container::Item { marker, width } => match marker.take() {
                    Some(marker) => line.push((marker, MARKER)),
                    None => line.push((" ".repeat(*width), Style::new())),
                },
            }
        }

        line.extend(pieces);

        self.lines.push(into_line(line));
    }

    fn emit_table(&mut self, table: Table) {
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or_default();
        if columns == 0 {
            return;
        }

        let mut widths = vec![MIN_COLUMN_WIDTH; columns];
        for row in &table.rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(pieces_width(cell));
            }
        }

        // Shrink the widest column until it fits
        let available = self
            .available()
            .saturating_sub(COLUMN_SEP_WIDTH * (columns - 1));
        while widths.iter().sum::<usize>() > available {
            match widths.iter_mut().max() {
                Some(widest) if *widest > MIN_COLUMN_WIDTH => *widest -= 1,
                _ => break,
            }
        }

        for (i, row) in table.rows.iter().enumerate() {
            let cells: Vec<Vec<Vec<Piece>>> = widths
                .iter()
                .enumerate()
                .map(|(col, width)| {
                    row.get(col)
                        .map_or_else(Vec::new, |cell| wrap(cell, *width))
                })
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or_default().max(1);

            for line_idx in 0..height {
                let mut line = Vec::new();

                for (col, width) in widths.iter().enumerate() {
                    if col > 0 {
                        line.push((COLUMN_SEP.to_string(), DIM));
                    }

                    let cell = cells[col].get(line_idx).cloned().unwrap_or_default();
                    let padding = width.saturating_sub(pieces_width(&cell));
                    let left = match table.alignments.get(col) {
                        Some(Alignment::Right) => padding,
                        Some(Alignment::Center) => padding / 2,
                        _ => 0,
                    };

                    line.push((" ".repeat(left), Style::new()));
                    line.extend(cell.into_iter().map(|(text, style)| {
                        if i == 0 {
                            (text, style.add_modifier(Modifier::BOLD))
                        } else {
                            (text, style)
                        }
                    }));
                    line.push((" ".repeat(padding - left), Style::new()));
                }

                self.emit(line);
            }

            if i == 0 {
                let rule = widths
                    .iter()
                    .map(|width| "─".repeat(*width))
                    .collect::<Vec<_>>()
                    .join("─┼─");

                self.emit(vec![(rule, DIM)]);
            }
        }
    }
}

fn pieces_width(pieces: &[Piece]) -> usize {
    pieces.iter().map(|(text, _)| text.width()).sum()
}

fn into_line(pieces: Vec<Piece>) -> Line<'static> {
    pieces
        .into_iter()
        .filter(|(text, _)| !text.is_empty())
        .map(|(text, style)| Span::styled(text, style))
        .collect::<Vec<_>>()
        .into()
}

/// Wraps at the spaces, words longer than the width are split.
fn wrap(pieces: &[Piece], width: usize) -> Vec<Vec<Piece>> {
    let mut wrapper = Wrapper {
        width: width.max(1),
        ..Default::default()
    };

    for (text, style) in pieces {
        let mut rest = text.as_str();

        while let Some(first) = rest.chars().next() {
            if first == '\n' {
                wrapper.end_word();
                wrapper.end_line();
                rest = &rest[1..];
                continue;
            }

            let is_space = first == ' ';
            let end = rest
                .find(|c: char| c == '\n' || (c == ' ') != is_space)
                .unwrap_or(rest.len());
            let (token, tail) = rest.split_at(end);
            rest = tail;

            if is_space {
                wrapper.end_word();
                wrapper.space.push((token.to_string(), *style));
            } else {
                // A word can have more than one style
                wrapper.word.push((token.to_string(), *style));
            }
        }
    }

    wrapper.end_word();
    wrapper.end_line();
    wrapper.lines
}

#[derive(Debug, Default)]
struct Wrapper {
    width: usize,
    lines: Vec<Vec<Piece>>,
    line: Vec<Piece>,
    line_width: usize,
    space: Vec<Piece>,
    word: Vec<Piece>,
}

impl Wrapper {
    fn end_line(&mut self) {
        self.lines.push(std::mem::take(&mut self.line));
        self.line_width = 0;
        self.space.clear();
    }

    fn end_word(&mut self) {
        if self.word.is_empty() {
            return;
        }

        let word = std::mem::take(&mut self.word);
        let word_width = pieces_width(&word);
        let space_width = pieces_width(&self.space);

        if self.line_width + space_width + word_width <= self.width {
            self.line.append(&mut self.space);
            self.line.extend(word);
            self.line_width += space_width + word_width;

            return;
        }

        if self.line_width > 0 {
            self.end_line();
        }
        self.space.clear();

        if word_width <= self.width {
            self.line = word;
            self.line_width = word_width;

            return;
        }

        for (text, style) in word {
            let mut current = String::new();

            for c in text.chars() {
                let char_width = c.width().unwrap_or(0);

                if self.line_width > 0 && self.line_width + char_width > self.width {
                    self.line.push((std::mem::take(&mut current), style));
                    self.end_line();
                }

                current.push(c);
                self.line_width += char_width;
            }

            self.line.push((current, style));
        }
    }
}

#[cfg(test)]
mod tests {
    use pulldown_cmark::{Options, Parser};

    use super::*;

    fn text(markdown: &str, width: usize) -> Vec<String> {
        let events: Vec<_> = Parser::new_ext(markdown, Options::all()).collect();

        render(&events, width)
            .iter()
            .map(|line| line.to_string().trim_end().to_string())
            .collect()
    }

    #[test]
    fn wraps_paragraphs() {
        assert_eq!(
            text("one two three\n\nfour", 8),
            ["one two", "three", "", "four"]
        );
        assert_eq!(text("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(text("a  \nb", 10), ["a", "b"]);
    }

    #[test]
    fn wraps_wide_characters() {
        assert_eq!(text("日本語", 4), ["日本", "語"]);
    }

    #[test]
    fn nested_lists_keep_indentation() {
        assert_eq!(
            text("- one two\n  - three four\n- [x] done\n\ntext", 9),
            ["• one two", "  • three", "    four", "☑ done", "", "text"]
        );
        assert_eq!(text("9. a\n10. b\n", 9), ["9. a", "10. b"]);
        assert_eq!(text("-\n- a", 9), ["•", "• a"]);
    }

    #[test]
    fn quotes_and_code() {
        assert_eq!(text("> a b\n> c", 5), ["│ a b", "│ c"]);
        assert_eq!(
            text("a\n\n```rs\nlong line here\n\nx\n```", 5),
            ["a", "", "rs", "  long line here", "", "  x"]
        );
    }

    #[test]
    fn tables_are_aligned_and_wrapped() {
        assert_eq!(
            text("|a|long|\n|-|--:|\n|one two|x|", 40),
            ["a       │ long", "────────┼─────", "one two │    x"]
        );

        for line in text("|a|b|\n|-|-|\n|one two three|four five six|", 15) {
            assert!(line.width() <= 15, "{line}");
        }
    }

    #[test]
    fn links_show_the_url() {
        assert_eq!(text("[a](http://b)", 40), ["a (http://b)"]);
        assert_eq!(text("<http://b>", 40), ["http://b"]);
        assert_eq!(text("![alt](i.png)", 40), ["Image: alt (i.png)"]);
    }

    #[test]
    fn inline_styles() {
        let events: Vec<_> = Parser::new("**a *b***").collect();
        let lines = render(&events, 10);
        let bold = Style::new().add_modifier(Modifier::BOLD);

        assert_eq!(
            lines[0].spans,
            [
                Span::styled("a", bold),
                Span::styled(" ", bold),
                Span::styled("b", bold.add_modifier(Modifier::ITALIC))
            ]
        );
    }

    #[test]
    fn removes_escape_sequences() {
        assert_eq!(text("a\u{1b}[31mb", 40), ["a[31mb"]);
        assert_eq!(wrap_plain("a\tb", 40)[0].to_string(), "a    b");
    }

    #[test]
    fn everything_else_does_not_panic() {
        let source = "a ^2^ b ~3~ $x$ $$y$$ [^1]\n\n[^1]: note\n\nterm\n: def\n\n<div>\nhi\n</div>\n\n***\n\n> [!NOTE]\n> x\n\n[[wiki]] ~~s~~ <b>x</b>\n";

        for width in 0..30 {
            assert!(!text(source, width).is_empty());
        }

        let all = text(source, 60).join("\n");
        for expected in ["a 2 b 3", "[^1] note", ": def", "<div>", "Note", "wiki"] {
            assert!(all.contains(expected), "missing {expected} in {all}");
        }
    }
}
