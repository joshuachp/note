//! Sources of the results for the picker

use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use eyre::{Context, OptionExt, bail, eyre};
use serde::Serialize;
use tantivy::{
    Index, IndexWriter, Score, Searcher, TantivyDocument,
    collector::TopDocs,
    doc,
    query::{AllQuery, Query, QueryParser},
    schema::{Field, STORED, SchemaBuilder, TEXT, Value},
};
use tracing::debug;

use crate::{
    notes::NoteFile,
    output::{NotePath, title_line},
};

/// Result of a query
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Path relative to the directory of the notes
    pub path: PathBuf,
    /// Text to show and filter
    pub text: String,
    pub details: Details,
}

/// What is known about a result, other than the path.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Details {
    File {},
    /// Line in the content that matched
    Line {
        line: usize,
        text: String,
    },
    Note {
        title: String,
        score: Score,
    },
}

#[derive(Debug, Serialize)]
pub struct JsonItem<'a> {
    #[serde(flatten)]
    path: NotePath,
    #[serde(flatten)]
    details: &'a Details,
}

impl Item {
    pub fn line(&self) -> Option<usize> {
        match self.details {
            Details::Line { line, .. } => Some(line),
            Details::File {} | Details::Note { .. } => None,
        }
    }

    /// Line to print in the output
    pub fn output_line(&self) -> String {
        match &self.details {
            Details::File {} | Details::Line { .. } => self.text.clone(),
            Details::Note { title, .. } => {
                format!("{}\t{}", self.path.display(), title_line(title))
            }
        }
    }

    pub fn json(&self, root: &Path) -> JsonItem<'_> {
        JsonItem {
            path: NotePath::new(root, &self.path),
            details: &self.details,
        }
    }
}

impl AsRef<str> for Item {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

pub trait Backend: Send {
    fn run(&self, query: &str) -> eyre::Result<Vec<Item>>;

    /// Checks a complete query, since some errors are ignored while it's being written.
    fn check(&self, _query: &str) -> eyre::Result<()> {
        Ok(())
    }
}

/// Searches the name of the files with `fd`
#[derive(Debug)]
pub struct Find {
    pub root: PathBuf,
}

impl Backend for Find {
    fn run(&self, query: &str) -> eyre::Result<Vec<Item>> {
        let mut cmd = Command::new("fd");
        cmd.args(["--type=f", "--extension=md", "--color=never", "--print0"]);

        // By default fd only matches the name, and rejects a separator
        if query.contains('/') {
            cmd.arg("--full-path");
        }

        cmd.args(["--", query]);

        let out = run_command(cmd, &self.root, |code| code == 0)?;

        let mut paths: Vec<PathBuf> = out
            .split(|b| *b == 0)
            .filter(|path| !path.is_empty())
            .map(to_path)
            .collect();
        paths.sort();

        Ok(paths
            .into_iter()
            .map(|path| Item {
                text: path.display().to_string(),
                details: Details::File {},
                path,
            })
            .collect())
    }
}

/// Searches the content of the files with `rg`
#[derive(Debug)]
pub struct Search {
    pub root: PathBuf,
}

impl Backend for Search {
    fn run(&self, query: &str) -> eyre::Result<Vec<Item>> {
        let mut cmd = Command::new("rg");
        cmd.args([
            // The user configuration could change the format of the output
            "--no-config",
            "--null",
            "--line-number",
            "--with-filename",
            "--no-heading",
            "--color=never",
            "--smart-case",
            // Don't use a glob, since it would include the ignored files
            "--type-add=note:*.md",
            "--type=note",
        ]);
        // The path is required to not read from stdin
        cmd.args(["--", query, "./"]);

        // 1 is for no matches
        let out = run_command(cmd, &self.root, |code| code <= 1)?;

        let mut items = parse_rg(&out)?;
        items.sort_by(|a, b| a.path.cmp(&b.path).then(a.line().cmp(&b.line())));

        Ok(items)
    }
}

/// Parses the lines in the format `path\0line:text`
fn parse_rg(out: &[u8]) -> eyre::Result<Vec<Item>> {
    let mut items = Vec::new();

    for entry in out.split(|b| *b == b'\n').filter(|entry| !entry.is_empty()) {
        // Like the warning for a binary file
        let Some(idx) = entry.iter().position(|b| *b == 0) else {
            continue;
        };

        let path = to_path(&entry[..idx]);
        let rest = String::from_utf8_lossy(&entry[idx + 1..]);
        let (line, text) = rest
            .split_once(':')
            .ok_or_eyre("unexpected output from rg")?;
        let text = text.trim_end();

        if text.is_empty() {
            continue;
        }

        items.push(Item {
            text: format!("{}:{line}:{text}", path.display()),
            details: Details::Line {
                line: line.parse().wrap_err("unexpected line number from rg")?,
                text: text.to_string(),
            },
            path,
        });
    }

    Ok(items)
}

#[cfg(unix)]
fn to_path(bytes: &[u8]) -> PathBuf {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let path = Path::new(OsStr::from_bytes(bytes));

    path.strip_prefix("./").unwrap_or(path).to_path_buf()
}

#[cfg(not(unix))]
fn to_path(bytes: &[u8]) -> PathBuf {
    let path = PathBuf::from(String::from_utf8_lossy(bytes).into_owned());

    path.strip_prefix("./").unwrap_or(&path).to_path_buf()
}

fn run_command(
    mut cmd: Command,
    root: &Path,
    is_success: impl Fn(i32) -> bool,
) -> eyre::Result<Vec<u8>> {
    let name = cmd.get_program().to_string_lossy().into_owned();

    let output = cmd
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => eyre!("`{name}` is not installed, or not in the PATH"),
            _ => eyre::Report::new(err).wrap_err(format!("couldn't execute {name}")),
        })?;

    debug!(%name, status = %output.status, "command exited");

    // A single file that cannot be read shouldn't hide the other results
    if output.status.code().is_some_and(is_success) || !output.stdout.is_empty() {
        return Ok(output.stdout);
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    // Some commands already include their name
    bail!(
        "{name}: {}",
        stderr.strip_prefix(&format!("{name}: ")).unwrap_or(stderr)
    );
}

/// Full text search, the index is kept in memory
pub struct FullText {
    root: PathBuf,
    searcher: Searcher,
    parser: QueryParser,
    path: Field,
    title: Field,
}

impl FullText {
    /// Max number of results
    const LIMIT: usize = 1000;

    pub fn new(root: &Path, notes: Vec<NoteFile>) -> eyre::Result<Self> {
        let mut builder = SchemaBuilder::new();

        let title = builder.add_text_field("title", TEXT | STORED);
        let path = builder.add_text_field("path", TEXT | STORED);
        let description = builder.add_text_field("description", TEXT);
        let content = builder.add_text_field("content", TEXT);

        let index = Index::create_in_ram(builder.build());
        // With a single thread the documents are kept in order
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 50_000_000)?;

        for note in notes {
            let Ok(data) = note.data else {
                continue;
            };

            let abs_path = root.join(&note.path);
            let abs_path = abs_path.to_str().ok_or_eyre("invalid non utf-8 path")?;

            writer.add_document(doc! {
                path => abs_path,
                title => data.title,
                description => data.description,
                content => data.content,
            })?;
        }

        writer.commit()?;

        Ok(Self {
            root: root.to_path_buf(),
            searcher: index.reader()?.searcher(),
            parser: QueryParser::for_index(&index, vec![title, description, content]),
            path,
            title,
        })
    }

    fn search(&self, query: &str) -> eyre::Result<Vec<(Score, TantivyDocument)>> {
        let query: Box<dyn Query> = if query.trim().is_empty() {
            Box::new(AllQuery)
        } else {
            // Ignore the errors since the query can be incomplete
            self.parser.parse_query_lenient(query).0
        };

        self.searcher
            .search(&query, &TopDocs::with_limit(Self::LIMIT).order_by_score())?
            .into_iter()
            .map(|(score, address)| Ok((score, self.searcher.doc(address)?)))
            .collect()
    }
}

impl Backend for FullText {
    fn check(&self, query: &str) -> eyre::Result<()> {
        self.parser.parse_query(query)?;

        Ok(())
    }

    fn run(&self, query: &str) -> eyre::Result<Vec<Item>> {
        self.search(query)?
            .into_iter()
            .map(|(score, doc)| {
                let get = |field| {
                    doc.get_first(field)
                        .and_then(|value| value.as_str())
                        .ok_or_eyre("missing field in the index")
                };

                let path = Path::new(get(self.path)?);
                let path = path.strip_prefix(&self.root).unwrap_or(path);

                Ok(Item {
                    path: path.to_path_buf(),
                    text: format!("{}  {}", path.display(), get(self.title)?),
                    details: Details::Note {
                        title: get(self.title)?.to_string(),
                        score,
                    },
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use crate::notes::read_notes;

    use super::*;

    const FRONT: &str = "---\ntitle: Ferris\ndescription: d\ncreated: 2024-01-01\n---\n";

    fn notes() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();

        for (path, content) in [
            ("a b.md", "hello: world\n\n-flag\n"),
            ("sub/c:1:d.md", "Hello\n"),
            ("other.txt", "hello\n"),
        ] {
            fs::write(dir.path().join(path), format!("{FRONT}{content}")).unwrap();
        }

        dir
    }

    fn texts(backend: &impl Backend, query: &str) -> Vec<String> {
        backend
            .run(query)
            .unwrap()
            .into_iter()
            .map(|item| item.text)
            .collect()
    }

    fn installed(name: &str) -> bool {
        let found = Command::new(name).arg("--version").output().is_ok();
        if !found {
            eprintln!("skipped, {name} is not installed");
        }

        found
    }

    #[test]
    fn find_files() {
        if !installed("fd") {
            return;
        }

        let dir = notes();
        let find = Find {
            root: dir.path().to_path_buf(),
        };

        assert_eq!(texts(&find, ""), ["a b.md", "sub/c:1:d.md"]);
        assert_eq!(texts(&find, "^a"), ["a b.md"]);
        assert_eq!(texts(&find, "sub/c"), ["sub/c:1:d.md"]);
        assert!(texts(&find, "--help").is_empty());
        assert!(find.run("(").is_err());
    }

    #[test]
    fn search_content() {
        if !installed("rg") {
            return;
        }

        let dir = notes();
        let search = Search {
            root: dir.path().to_path_buf(),
        };

        assert_eq!(
            texts(&search, "hello"),
            ["a b.md:6:hello: world", "sub/c:1:d.md:6:Hello"]
        );
        assert_eq!(search.run("Hello").unwrap()[0].line(), Some(6));
        assert_eq!(texts(&search, "Hello").len(), 1);
        assert_eq!(texts(&search, "-flag"), ["a b.md:8:-flag"]);
        assert!(texts(&search, "nothing").is_empty());
        assert!(search.run("(").is_err());
        // The empty lines are skipped
        assert!(!texts(&search, "").contains(&"a b.md:7:".to_string()));
    }

    #[test]
    fn missing_command_is_named() {
        let err = run_command(Command::new("note-missing"), Path::new("."), |_| true).unwrap_err();

        assert!(err.to_string().contains("`note-missing`"));
    }

    #[test]
    fn full_text() {
        let dir = notes();
        let index = FullText::new(dir.path(), read_notes(dir.path()).unwrap()).unwrap();

        assert_eq!(texts(&index, "world"), ["a b.md  Ferris"]);
        assert_eq!(texts(&index, "").len(), 2);
        // Incomplete queries
        for query in ["\"world", "title:", "world AND", "("] {
            index.run(query).unwrap();
        }
        index.check("world").unwrap();
        index.check("").unwrap();
        assert!(index.check("world AND").is_err());
        assert_eq!(
            index.run("world").unwrap()[0].output_line(),
            "a b.md\tFerris"
        );
    }

    #[test]
    fn json_fields() {
        let json = |details| {
            let item = Item {
                path: "sub/a.md".into(),
                text: "only shown".to_string(),
                details,
            };

            serde_json::to_value(item.json(Path::new("/notes"))).unwrap()
        };

        assert_eq!(
            json(Details::File {}),
            json!({ "path": "sub/a.md", "absolute_path": "/notes/sub/a.md" })
        );
        assert_eq!(
            json(Details::Line {
                line: 3,
                text: "a: \"b\"".to_string()
            }),
            json!({
                "path": "sub/a.md",
                "absolute_path": "/notes/sub/a.md",
                "line": 3,
                "text": "a: \"b\""
            })
        );
        assert_eq!(
            json(Details::Note {
                title: "Perché\n\"x\"".to_string(),
                score: 1.5
            }),
            json!({
                "path": "sub/a.md",
                "absolute_path": "/notes/sub/a.md",
                "title": "Perché\n\"x\"",
                "score": 1.5
            })
        );
    }
}
