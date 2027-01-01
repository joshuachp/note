//! Fuzzy matching of a list

use frizbee::{Config, Matcher, Pattern};
use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Position in the list
    pub index: usize,
    /// Sorted positions of the characters that matched
    pub chars: Vec<usize>,
}

/// Filters and sorts the texts by how well they match. An empty filter keeps everything in order.
///
/// A filter without accents will also match the accented characters, by using the folded texts.
pub fn filter<S: AsRef<str>>(filter: &str, texts: &[S], folded: &[String]) -> Vec<Match> {
    let patterns: Vec<Pattern> = Pattern::parse_query(filter)
        .into_iter()
        .map(|pattern| {
            let typos = u16::try_from(pattern.needle.chars().count() / 4).unwrap_or(u16::MAX);

            pattern.max_typos(Some(typos))
        })
        .collect();

    if patterns.is_empty() {
        return (0..texts.len())
            .map(|index| Match {
                index,
                chars: Vec::new(),
            })
            .collect();
    }

    let mut matcher = Matcher::from_patterns(&patterns, &Config::default());

    if filter.is_ascii() {
        sorted_matches(&mut matcher, folded)
    } else {
        sorted_matches(&mut matcher, texts)
    }
}

fn sorted_matches<S: AsRef<str>>(matcher: &mut Matcher, texts: &[S]) -> Vec<Match> {
    let mut matches = matcher.match_list_indices(texts);
    // Keep the original order for the same score
    matches.sort_by(|a, b| b.score.cmp(&a.score).then(a.index.cmp(&b.index)));

    matches
        .into_iter()
        .map(|m| {
            let index = m.index as usize;

            Match {
                index,
                chars: char_positions(texts[index].as_ref(), &m.indices),
            }
        })
        .collect()
}

/// Removes the accents, this can be kept to filter the same text more than once.
pub fn fold(text: &str) -> String {
    text.chars().map(fold_accent).collect()
}

/// Removes the accent from a character, always returning a single one to keep the positions.
fn fold_accent(c: char) -> char {
    if c.is_ascii() {
        return c;
    }

    std::iter::once(c)
        .nfd()
        .next()
        .filter(char::is_ascii)
        .unwrap_or(c)
}

/// The matcher returns the indices of the bytes, in any order.
fn char_positions(item: &str, bytes: &[u32]) -> Vec<usize> {
    let mut bytes: Vec<usize> = bytes.iter().map(|b| *b as usize).collect();
    bytes.sort_unstable();

    item.char_indices()
        .enumerate()
        .filter(|(_, (start, c))| {
            let next = bytes.partition_point(|b| b < start);

            bytes.get(next).is_some_and(|b| *b < start + c.len_utf8())
        })
        .map(|(position, _)| position)
        .collect()
}

/// Splits the text to highlight the characters in the given positions.
pub fn highlight(text: &str, chars: &[usize]) -> Vec<Span<'static>> {
    let style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut last = None;

    for (position, c) in text.chars().enumerate() {
        let matched = chars.binary_search(&position).is_ok();
        // One character for one, to not move the positions
        let c = if c.is_control() { ' ' } else { c };

        match spans.last_mut() {
            Some(span) if last == Some(matched) => span.content.to_mut().push(c),
            _ => spans.push(Span::styled(
                c.to_string(),
                if matched { style } else { Style::new() },
            )),
        }

        last = Some(matched);
    }

    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(query: &str, items: &[&str]) -> Vec<Match> {
        let folded: Vec<String> = items.iter().map(|item| fold(item)).collect();

        filter(query, items, &folded)
    }

    fn indexes(query: &str, items: &[&str]) -> Vec<usize> {
        run(query, items).into_iter().map(|m| m.index).collect()
    }

    #[test]
    fn empty_filter_keeps_order() {
        assert_eq!(indexes(" ", &["b", "a"]), [0, 1]);
    }

    #[test]
    fn ignores_accents_and_highlights_the_right_characters() {
        let found = run("perche", &["è così perché", "altro"]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].chars, [7, 8, 9, 10, 11, 12]);

        // With an accent it must be there
        let found = run("perché", &["è così perché"]);
        assert_eq!(found[0].chars, [7, 8, 9, 10, 11, 12]);

        // Multi byte characters that cannot be folded
        assert_eq!(run("'note", &["日本 note"])[0].chars, [3, 4, 5, 6]);
    }

    #[test]
    fn allows_typos_only_in_long_words() {
        assert_eq!(indexes("jornsl", &["journal"]), [0]);
        assert!(indexes("xyz", &["xy"]).is_empty());
    }

    #[test]
    fn multiple_words_and_exact() {
        let items = ["foo bar", "foo", "f-o-o bar"];

        assert_eq!(indexes("bar 'foo", &items), [0]);
        assert_eq!(indexes("foo !bar", &items), [1]);
    }

    #[test]
    fn best_match_is_first() {
        assert_eq!(indexes("rust", &["r-u-s-t", "rust"]), [1, 0]);
    }

    #[test]
    fn highlight_keeps_text() {
        let spans = highlight("aèb\tc", &[1, 2]);
        let text: Vec<_> = spans.iter().map(|s| s.content.as_ref()).collect();

        assert_eq!(text, ["a", "èb", " c"]);
    }
}
