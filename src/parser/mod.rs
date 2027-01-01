use std::{collections::HashSet, fmt::Write, ops::Range, str::FromStr};

use jiff::civil::Date;
use pulldown_cmark::{CodeBlockKind, Event, Options, Tag};
use winnow::{
    Parser,
    ascii::line_ending,
    combinator::{alt, eof, terminated},
    token::take_until,
};
use yaml_rust2::{Yaml, yaml::Hash};

use self::error::Error;

pub mod error;

/// Line before and after the front matter
const DELIMITER: &str = "---";

#[derive(thiserror::Error, Debug)]
pub enum FrontMatterError {
    // Without the position in the error, since it's not relative to the whole file
    #[error("failed to parse yaml: {}", .0.info())]
    Yaml(yaml_rust2::ScanError),
    #[error("yaml contains multiple documents")]
    MultipleDoc,
    #[error("empty front matter")]
    Empty,
    #[error("expected a map")]
    Map,
    #[error("missing {0}")]
    FieldMissing(&'static str),
    #[error("expected {name} to be a {expected}")]
    FieldType {
        name: &'static str,
        expected: &'static str,
    },
    #[error(transparent)]
    Language(#[from] LanguageError),
    #[error("invalid date for {name}")]
    Date {
        name: &'static str,
        #[source]
        backtrace: jiff::Error,
    },
}

impl FrontMatterError {
    const fn missing(missing: &'static str) -> Self {
        Self::FieldMissing(missing)
    }

    const fn field_type(name: &'static str, expected: &'static str) -> Self {
        Self::FieldType { name, expected }
    }

    /// Finds the part of the yaml with the error.
    fn locate(&self, yaml: &str) -> Range<usize> {
        match self {
            Self::Yaml(err) => {
                // The index is for the characters
                let start = yaml
                    .char_indices()
                    .nth(err.marker().index())
                    .map_or(yaml.len(), |(idx, _)| idx);

                start..start
            }
            // Where the field could be added
            Self::FieldMissing(_) => yaml.len()..yaml.len() + DELIMITER.len(),
            Self::FieldType { name, .. } | Self::Date { name, .. } => locate_field(yaml, name),
            Self::Language(_) => locate_field(yaml, "language"),
            Self::MultipleDoc | Self::Empty | Self::Map => 0..yaml.trim_end().len(),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Yaml(_) => "here".to_string(),
            Self::FieldMissing(name) => format!("`{name}` is missing before this"),
            Self::FieldType { expected, .. } => format!("not a valid {expected}"),
            Self::Date { .. } => "not a valid date".to_string(),
            Self::Language(_) => "unknown language".to_string(),
            Self::MultipleDoc | Self::Empty | Self::Map => "in this front matter".to_string(),
        }
    }

    fn help(&self) -> Option<String> {
        match self {
            Self::FieldMissing("created") | Self::Date { .. } => {
                Some("the dates are in the format `YYYY-MM-DD`, like `2024-01-31`".to_string())
            }
            Self::FieldMissing(name) => Some(format!("add `{name}: \"\"` to the front matter")),
            Self::FieldType {
                expected: "string", ..
            } => Some("put the value between quotes".to_string()),
            Self::Language(_) => Some("the supported languages are `en` and `it`".to_string()),
            _ => None,
        }
    }
}

/// Returns the text after the colon, if the line is for the field.
fn field_value<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.strip_prefix(name)?.trim_start().strip_prefix(':')
}

/// Finds the value of a field, or its name if the value is not on the same line.
fn locate_field(yaml: &str, name: &str) -> Range<usize> {
    let mut start = 0;

    for line in yaml.split_inclusive('\n') {
        if let Some(value) = field_value(line, name) {
            let value_start = start + line.len() - value.trim_start().len();
            let value = value.trim();

            return if value.is_empty() {
                start..start + name.len()
            } else {
                value_start..value_start + value.len()
            };
        }

        start += line.len();
    }

    0..yaml.trim_end().len()
}

#[derive(Debug)]
pub struct Markdown<'a> {
    pub title: String,
    pub description: String,
    pub tags: HashSet<String>,
    pub created: Date,
    pub updated: Option<Date>,
    pub reviewed: Option<Date>,
    pub released: bool,
    pub language: Option<Language>,
    /// Where the content starts in the source, after the front matter
    pub content_start: usize,
    pub content: Vec<Event<'a>>,
}

impl Markdown<'_> {
    pub fn content_into_string(&self) -> String {
        let mut out = String::new();

        for e in &self.content {
            match e {
                Event::Start(tag) => write_tag(&mut out, tag),
                Event::End(_) => {}
                Event::Text(text)
                | Event::Code(text)
                | Event::InlineMath(text)
                | Event::DisplayMath(text)
                | Event::Html(text)
                | Event::InlineHtml(text)
                | Event::FootnoteReference(text) => {
                    out.push('\n');
                    out.push_str(text);
                }
                Event::SoftBreak | Event::HardBreak | Event::Rule | Event::TaskListMarker(_) => {}
            }
        }

        out
    }
}

fn write_tag(out: &mut String, tag: &Tag<'_>) {
    match tag {
        Tag::Paragraph => {}
        Tag::Heading {
            level: _,
            id,
            classes,
            attrs,
        } => {
            out.push('\n');
            out.push_str(id.as_deref().unwrap_or_default());
            for class in classes {
                out.push(' ');
                out.push_str(class);
            }
            for (k, v) in attrs {
                out.push(' ');
                out.push_str(k);

                if let Some(v) = v {
                    out.push(' ');
                    out.push_str(v);
                }
            }
        }
        Tag::CodeBlock(CodeBlockKind::Fenced(language)) => {
            out.push('\n');
            out.push_str(language);
        }
        Tag::FootnoteDefinition(text) => {
            out.push('\n');
            out.push_str(text);
        }
        Tag::Link {
            link_type: _,
            dest_url,
            title,
            id,
        } => {
            write!(out, "\n{dest_url} {title} {id}").expect("write of a string shouldn't fail");
        }
        Tag::Image {
            link_type: _,
            dest_url,
            title,
            id,
        } => {
            write!(out, "\n{dest_url} {title} {id}").expect("write of a string shouldn't fail");
        }
        Tag::BlockQuote(_)
        | Tag::CodeBlock(CodeBlockKind::Indented)
        | Tag::HtmlBlock
        | Tag::List(_)
        | Tag::Item
        | Tag::Table(_)
        | Tag::TableHead
        | Tag::TableRow
        | Tag::TableCell
        | Tag::Emphasis
        | Tag::Strong
        | Tag::Strikethrough
        | Tag::MetadataBlock(_)
        | Tag::DefinitionList
        | Tag::DefinitionListTitle
        | Tag::DefinitionListDefinition
        | Tag::Superscript
        | Tag::Subscript => {}
    }
}

#[derive(Debug, Clone)]
pub struct FrontMatter {
    title: String,
    description: String,
    tags: HashSet<String>,
    created: Date,
    updated: Option<Date>,
    reviewed: Option<Date>,
    released: bool,
    language: Option<Language>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Language {
    Eng,
    It,
}

impl FromStr for Language {
    type Err = LanguageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lang = match s {
            "en" => Language::Eng,
            "it" => Language::It,
            invalid => return Err(LanguageError(invalid.to_string())),
        };

        Ok(lang)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid language {0}")]
pub struct LanguageError(String);

/// Parses the front matter, leaving only the content in the input.
fn front_matter(markdown: &mut &str) -> Result<FrontMatter, Error> {
    let source = *markdown;
    let (yaml, rest) = split_front_matter(source)?;
    *markdown = rest;

    parse_front_matter(&source[yaml.clone()]).map_err(|error| {
        let span = error.locate(&source[yaml.clone()]);

        Error::FrontMatter {
            label: error.label(),
            span: (yaml.start + span.start, span.len()).into(),
            help: error.help(),
            error,
        }
    })
}

/// Returns the position of the yaml between the delimiters, and the content after them.
fn split_front_matter(source: &str) -> Result<(Range<usize>, &str), Error> {
    let mut rest = source;
    let (open, yaml) = front_matter_block
        .parse_next(&mut rest)
        .map_err(|_| missing_front_matter(source))?;

    Ok((open.len()..open.len() + yaml.len(), rest))
}

/// Checks if there is nothing that looks like a front matter, not even one with an error.
pub fn is_front_matter_missing(source: &str) -> bool {
    !source
        .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .starts_with(DELIMITER)
}

/// Finds which part of the delimiters is wrong.
fn missing_front_matter(source: &str) -> Error {
    let first_line = source.lines().next().unwrap_or_default();

    let (label, span) = if first_line != DELIMITER {
        ("expected `---` here", 0..first_line.len())
    } else {
        let start = source.find('\n').map_or(source.len(), |idx| idx + 1);

        match source[start..].find(DELIMITER) {
            None => ("this is never closed", 0..DELIMITER.len()),
            Some(0) => ("closed without any field", start..start + DELIMITER.len()),
            Some(idx) => (
                "the closing `---` must be alone on its line",
                start + idx..start + idx + DELIMITER.len(),
            ),
        }
    };

    Error::MissingFrontmatter {
        label,
        span: span.into(),
        help: if is_front_matter_missing(source) {
            "use `note review fix` to add the `title`, `description` and `created` fields, between two lines with only `---`"
        } else {
            "a note starts with the `title`, `description` and `created` fields, between two lines with only `---`"
        },
    }
}

/// Returns the line with the first delimiter, and the yaml.
fn front_matter_block<'a>(markdown: &mut &'a str) -> winnow::Result<(&'a str, &'a str)> {
    (
        (DELIMITER, line_ending).take(),
        terminated(
            take_until(1.., DELIMITER),
            (DELIMITER, alt((line_ending, eof))),
        ),
    )
        .parse_next(markdown)
}

fn optional_date(map: &Hash, name: &'static str) -> Result<Option<Date>, FrontMatterError> {
    map.get(&Yaml::from_str(name))
        .map(|value| {
            value
                .as_str()
                .ok_or(FrontMatterError::field_type(name, "string"))
                .and_then(|date| {
                    Date::strptime("%Y-%m-%d", date).map_err(|err| FrontMatterError::Date {
                        name,
                        backtrace: err,
                    })
                })
        })
        .transpose()
}

fn parse_front_matter(source: &str) -> Result<FrontMatter, FrontMatterError> {
    let mut scan = yaml_rust2::YamlLoader::load_from_str(source).map_err(FrontMatterError::Yaml)?;

    if scan.is_empty() {
        return Err(FrontMatterError::Empty);
    }

    if scan.len() > 1 && scan[1] != Yaml::Null {
        return Err(FrontMatterError::MultipleDoc);
    }

    let doc = scan.swap_remove(0);

    let mut map = doc.into_hash().ok_or(FrontMatterError::Map)?;

    let title = map
        .remove(&Yaml::from_str("title"))
        .ok_or(FrontMatterError::missing("title"))?
        .into_string()
        .ok_or(FrontMatterError::field_type("title", "string"))?;

    let description = map
        .remove(&Yaml::from_str("description"))
        .ok_or(FrontMatterError::missing("description"))?
        .into_string()
        .ok_or(FrontMatterError::field_type("description", "string"))?;

    let tags = match map.remove(&Yaml::from_str("tags")) {
        Some(tags) => {
            let tags_array = tags
                .into_vec()
                .ok_or(FrontMatterError::field_type("tags", "array"))?;

            tags_array
                .into_iter()
                .map(|v| {
                    v.into_string()
                        .ok_or(FrontMatterError::field_type("tags", "string"))
                })
                .collect::<Result<_, _>>()?
        }
        None => HashSet::new(),
    };

    let created = optional_date(&map, "created")?.ok_or(FrontMatterError::missing("created"))?;
    let updated = optional_date(&map, "updated")?;
    let reviewed = optional_date(&map, "reviewed")?;

    let released = map
        .get(&Yaml::from_str("released"))
        .map(|released| {
            released
                .as_bool()
                .ok_or(FrontMatterError::field_type("released", "bool"))
        })
        .transpose()?
        .unwrap_or_default();

    let language = map
        .get(&Yaml::from_str("language"))
        .map(|language| {
            language
                .as_str()
                .ok_or(FrontMatterError::field_type("language", "string"))
                .and_then(|lang| Language::from_str(lang).map_err(FrontMatterError::Language))
        })
        .transpose()?;

    Ok(FrontMatter {
        title,
        description,
        tags,
        created,
        updated,
        reviewed,
        released,
        language,
    })
}

pub fn parse(source: &str) -> Result<Markdown<'_>, Error> {
    let mut markdown = source;
    let metadata = front_matter(&mut markdown)?;
    let content_start = source.len() - markdown.len();

    let FrontMatter {
        title,
        description,
        tags,
        created,
        updated,
        reviewed,
        released,
        language,
    } = metadata;

    let options = Options::all();
    let parser = pulldown_cmark::Parser::new_ext(markdown, options);

    Ok(Markdown {
        title,
        description,
        tags,
        created,
        updated,
        reviewed,
        released,
        language,
        content_start,
        content: parser.collect(),
    })
}

/// Returns the content after the front matter, or the whole source if there is no valid one.
pub fn body(source: &str) -> &str {
    let mut rest = source;

    match front_matter(&mut rest) {
        Ok(_) => rest,
        Err(_) => source,
    }
}

/// Sets, or removes, the `reviewed` date in the front matter.
///
/// Only the `reviewed` line is changed, everything else is left as is.
pub fn set_reviewed(source: &str, date: Option<Date>) -> Result<String, Error> {
    // Check that it's valid before changing it
    front_matter(&mut &*source)?;

    let (yaml, _) = split_front_matter(source)?;
    let eol = if source[..yaml.start].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let new_line = date
        .map(|date| format!("reviewed: \"{date}\"{eol}"))
        .unwrap_or_default();

    let mut out = String::with_capacity(source.len() + new_line.len());
    out.push_str(&source[..yaml.start]);

    let mut replaced = false;
    for line in source[yaml.clone()].split_inclusive('\n') {
        if field_value(line, "reviewed").is_some() {
            out.push_str(&new_line);
            replaced = true;
        } else {
            out.push_str(line);
        }
    }

    if !replaced {
        out.push_str(&new_line);
    }

    out.push_str(&source[yaml.end..]);

    // Never return something we cannot read back
    let written = front_matter(&mut out.as_str())?;
    if written.reviewed != date {
        return Err(Error::Reviewed);
    }

    Ok(out)
}

#[cfg(test)]
mod test {
    use jiff::civil::date;

    use super::*;

    const NOTE: &str = "---\ntitle: a # keep\ndescription: ''\ncreated: 2024-01-01\n---\n\n# A\n\n---\nreviewed: body\n";

    #[test]
    fn reviewed_insert_replace_and_remove() {
        let first = set_reviewed(NOTE, Some(date(2024, 2, 3))).unwrap();
        assert_eq!(
            first,
            NOTE.replacen("2024-01-01\n", "2024-01-01\nreviewed: \"2024-02-03\"\n", 1)
        );
        assert_eq!(parse(&first).unwrap().reviewed, Some(date(2024, 2, 3)));

        let second = set_reviewed(&first, Some(date(2025, 1, 1))).unwrap();
        assert_eq!(second, first.replace("2024-02-03", "2025-01-01"));

        assert_eq!(set_reviewed(&second, None).unwrap(), NOTE);
    }

    #[test]
    fn reviewed_keeps_line_endings() {
        let crlf = NOTE.replace('\n', "\r\n");
        let out = set_reviewed(&crlf, Some(date(2024, 2, 3))).unwrap();

        assert!(out.contains("reviewed: \"2024-02-03\"\r\n---\r\n"));
        assert_eq!(set_reviewed(&out, None).unwrap(), crlf);
    }

    #[test]
    fn reviewed_rejects_bad_front_matter() {
        assert!(set_reviewed("# no front matter\n", None).is_err());
        assert!(set_reviewed("---\ntitle: a\n---\n", None).is_err());
    }

    #[test]
    fn errors_have_the_cause() {
        let message = |source: &str| {
            let err = parse(source).unwrap_err();
            let mut out = err.to_string();
            let mut source = std::error::Error::source(&err);
            while let Some(err) = source {
                out.push_str(&format!(": {err}"));
                source = err.source();
            }

            out
        };

        for source in ["", "# A\n", "---\ntitle: a\n", "---\n---\n"] {
            assert_eq!(message(source), "missing or incomplete front matter");
        }

        for (from, to, expected) in [
            ("description: ''\n", "", "missing description"),
            ("2024-01-01", "01/01/2024", "invalid date for created: "),
            (
                "2024-01-01",
                "2024-01-01\nlanguage: eng",
                "invalid language eng",
            ),
            ("title: a", "title: [a", "failed to parse yaml: "),
            ("title: a", "title: 1", "expected title to be a string"),
        ] {
            let found = message(&NOTE.replacen(from, to, 1));

            assert!(found.contains(expected), "missing {expected} in {found}");
        }
    }

    #[test]
    fn errors_have_the_position() {
        let label = |source: &str| {
            let err = parse(source).unwrap_err();
            let span = match err {
                Error::MissingFrontmatter { span, .. } | Error::FrontMatter { span, .. } => span,
                err => panic!("unexpected {err:?}"),
            };

            source[span.offset()..span.offset() + span.len()].to_string()
        };

        assert_eq!(label("# A\n\ntext"), "# A");
        assert_eq!(label(""), "");
        assert_eq!(label("---\ntitle: a\n"), "---");
        assert_eq!(label("---\ntitle: a --- b\n"), "---");

        for (from, to, expected) in [
            ("description: ''\n", "", "---"),
            ("2024-01-01", "01/01/2024", "01/01/2024"),
            ("2024-01-01", "2024-01-01\nlanguage:  eng", "eng"),
            ("title: a # keep", "title: 1", "1"),
            ("title: a", "tags:\n- 1\ntitle: a", "tags"),
        ] {
            let source = NOTE.replacen(from, to, 1);

            assert_eq!(label(&source), expected, "{source}");
            assert_eq!(label(&source.replace('\n', "\r\n")), expected);
        }

        // The position after the multi byte characters is right
        let source = NOTE.replacen("title: a", "title: èèèè\ntags: @x", 1);
        let Error::FrontMatter { span, .. } = parse(&source).unwrap_err() else {
            panic!("expected an invalid yaml");
        };
        assert_eq!(span.offset(), source.find('@').unwrap());
    }

    #[test]
    fn super_and_subscript_do_not_panic() {
        let source = format!("{NOTE}\na ^2^ b ~3~\n");

        let note = parse(&source).unwrap();

        for tag in [Tag::Superscript, Tag::Subscript] {
            assert!(note.content.contains(&Event::Start(tag)));
        }
        assert!(note.content_into_string().contains('2'));
    }

    #[test]
    fn body_skips_front_matter() {
        assert!(body(NOTE).starts_with("\n# A"));
        assert_eq!(body("# A"), "# A");
    }

    #[test]
    fn should_parse_front_matter() {
        let markdown = r#"---
title: "foo"
# comment
description: "bar"
tags: ["tag1", "tag1", "tag2"]
created: "1970-01-01"
updated: "1970-01-01"
released: false
language: en
---

# Hello world"#;

        let result = parse_front_matter(markdown).unwrap();

        assert_eq!(result.title, "foo");
        assert_eq!(result.description, "bar");
        assert_eq!(
            result.tags,
            HashSet::from_iter(["tag1".to_string(), "tag2".to_string()])
        );
        assert_eq!(result.created, jiff::civil::date(1970, 1, 1));
        assert_eq!(result.updated, Some(jiff::civil::date(1970, 1, 1)));
        assert!(!result.released);
        assert_eq!(result.language, Some(Language::Eng));
    }
}
