//! CLI interface and completion

use std::path::PathBuf;

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum, ValueHint};
use clap_complete::generate;
use eyre::Result;
use regex::Regex;

use crate::output::OutputArgs;

/// Note taking utility
#[derive(Debug, Parser)]
#[clap(version, about)]
pub struct Cli {
    /// General sub commands
    #[clap(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Args)]
pub struct Edit {
    /// Title and name of the file
    #[clap(value_hint(ValueHint::FilePath))]
    pub path: String,
}

/// Possible sub commands
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Edits a note
    #[command(visible_alias("e"))]
    Edit(Edit),
    /// Opens the daily journal
    #[command(visible_alias("j"))]
    Journal {
        /// Journal entry to edit: a Y-m-d date or a relative date like `yesterday` or `2 days ago`
        date: Option<String>,
    },
    /// Opens the work journal
    #[command(visible_alias("w"))]
    Work {
        /// Work entry to edit: a Y-m-d date or a relative date like `yesterday` or `2 days ago`
        date: Option<String>,
    },
    /// Opens the todo file
    #[command(visible_alias("t"))]
    Todo,
    /// Search the lines of the notes, and fuzzy find the results
    #[command(visible_alias("s"))]
    Search {
        /// Regex for the content
        content: Option<String>,

        #[command(flatten)]
        output: OutputArgs,
    },
    /// Search the name of the files, and fuzzy find the results
    #[command(visible_alias("f"))]
    Find {
        /// Regex for the filename
        filename: Option<String>,

        #[command(flatten)]
        output: OutputArgs,
    },
    /// Full text search of all the notes
    ///
    /// Finds the notes with any of the words, also with typos or only a part of them. Use `title:word`
    /// or `tags:word` to search in a field, `+word` and `-word` to require or exclude, and quotes for
    /// an exact phrase.
    #[clap(visible_alias("q"))]
    Query {
        /// The search query, like `tags:rust async`
        search: Option<String>,

        #[command(flatten)]
        output: OutputArgs,
    },
    /// Pretty print a note
    Show {
        /// Title or path of the note
        #[clap(value_hint(ValueHint::FilePath))]
        path: String,

        /// Columns to wrap the text at, by default the ones of the terminal up to 100
        #[arg(short, long, value_parser = clap::value_parser!(u16).range(1..))]
        width: Option<u16>,
    },
    /// Add a bullet point to a note
    Log {
        #[command(subcommand)]
        target: LogTarget,
    },
    /// Review the notes that weren't read for some time
    Review {
        #[command(subcommand)]
        command: ReviewCommand,
    },
    /// List the notes in $NOTE_PATH or the current directory.
    #[command(visible_alias("ls"))]
    List {
        /// Path to list.
        #[arg(value_hint(ValueHint::DirPath))]
        path: Option<PathBuf>,

        #[arg(short = 'd', long, default_value = "1")]
        max_depth: usize,
    },
    /// Utility functions like shell completions
    Utils {
        #[command(subcommand)]
        command: Utils,
    },
}

/// Note to add the bullet point to
#[derive(Debug, Subcommand)]
pub enum LogTarget {
    /// Add to the daily journal
    #[command(visible_alias("j"))]
    Journal {
        /// Journal entry: a Y-m-d date or a relative date like `yesterday` or `2 days ago`
        date: Option<String>,

        /// Text to add
        #[arg(last = true, required = true)]
        text: Vec<String>,
    },
    /// Add to the work journal
    #[command(visible_alias("w"))]
    Work {
        /// Work entry: a Y-m-d date or a relative date like `yesterday` or `2 days ago`
        date: Option<String>,

        /// Text to add
        #[arg(last = true, required = true)]
        text: Vec<String>,
    },
    /// Add to the inbox
    #[command(visible_alias("i"))]
    Inbox {
        /// Text to add
        #[arg(last = true, required = true)]
        text: Vec<String>,
    },
    /// Add to a specific note
    #[command(visible_alias("n"))]
    Note {
        /// Title and name of the file
        #[clap(value_hint(ValueHint::FilePath))]
        path: String,

        /// Text to add
        #[arg(last = true, required = true)]
        text: Vec<String>,
    },
}

impl LogTarget {
    pub fn text(&self) -> &[String] {
        match self {
            LogTarget::Journal { text, .. }
            | LogTarget::Work { text, .. }
            | LogTarget::Inbox { text }
            | LogTarget::Note { text, .. } => text,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ReviewCommand {
    /// Print the notes to review, from the oldest
    #[command(visible_alias("ls"))]
    List(ReviewArgs),
    /// Review the notes, saving the date in them
    Start(ReviewArgs),
    /// Check that all the notes have a valid front matter, and open the other ones to fix them
    ///
    /// Exits with 1 if some are still not valid.
    Check(OutputArgs),
    /// Add the front matter to the notes without one
    ///
    /// The date is the oldest between the creation and the last change of the file. The notes with a
    /// front matter that is not valid are not changed, use `check` for them.
    Fix(FixArgs),
}

#[derive(Debug, Args)]
pub struct FixArgs {
    /// Title or path of the note, by default all of them
    #[arg(value_hint(ValueHint::FilePath))]
    pub path: Option<String>,

    /// Print the notes without changing them
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct ReviewArgs {
    /// Days after which a note should be reviewed again
    #[arg(short, long, default_value_t = 30)]
    pub days: u32,

    /// Use the journal and work entries instead of the other notes
    #[arg(short, long)]
    pub journal: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Subcommand)]
pub enum Utils {
    /// Generates shell completions for the given shell
    Completion {
        /// Shell to generate the completion for
        shell: Shell,
    },
    /// Generates the Man pages for the program
    Manpages {
        /// Directory to generate the Man pages to.
        out_dir: PathBuf,
    },
}

impl Utils {
    pub(crate) fn run(&self) -> eyre::Result<()> {
        match self {
            Utils::Completion { shell } => shell.generate(),
            Utils::Manpages { out_dir } => {
                clap_mangen::generate_to(Cli::command(), out_dir)?;

                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    fn generate(&self) -> Result<()> {
        let completion_shell = match self {
            Shell::Bash => clap_complete::Shell::Bash,
            Shell::Zsh => clap_complete::Shell::Zsh,
            Shell::Fish => clap_complete::Shell::Fish,
        };

        let mut buff: Vec<u8> = Vec::new();

        generate(completion_shell, &mut Cli::command(), "note", &mut buff);

        let mut completion = String::from_utf8(buff)?;

        if *self == Shell::Zsh {
            let pattern = Regex::new(r#"(?m)^'(.*:_files)'"#)?;
            completion = pattern
                .replace_all(&completion, r#""$1 -W $$NOTE_PATH -g '*.md'""#)
                .to_string();
        }

        println!("{completion}");

        if *self == Shell::Fish {
            println!(include_str!("../shell/__note_list_completion.fish"));
            println!(
                r#"complete -c note -n "__fish_seen_subcommand_from e edit show" -k -f -a '(__note_list_completion)'"#
            );
            println!(
                r#"complete -c note -n "__fish_seen_subcommand_from log; and __fish_seen_subcommand_from n note" -k -f -a '(__note_list_completion)'"#
            );
            println!(
                r#"complete -c note -n "__fish_seen_subcommand_from review; and __fish_seen_subcommand_from fix" -k -f -a '(__note_list_completion)'"#
            )
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use crate::output::OutputFormat;

    use super::*;

    fn parse(args: &[&str]) -> Result<Option<Command>, ErrorKind> {
        Cli::try_parse_from([&["note"], args].concat())
            .map(|cli| cli.command)
            .map_err(|err| err.kind())
    }

    fn log(args: &[&str]) -> LogTarget {
        match parse(&[&["log"], args].concat()) {
            Ok(Some(Command::Log { target })) => target,
            res => panic!("unexpected {res:?}"),
        }
    }

    #[test]
    fn cli_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn edit_must_be_explicit() {
        assert!(matches!(parse(&[]), Ok(None)));

        for edit in ["edit", "e"] {
            assert!(matches!(
                parse(&[edit, "foo"]),
                Ok(Some(Command::Edit(Edit { path }))) if path == "foo"
            ));
        }

        assert_eq!(parse(&["foo"]).unwrap_err(), ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn log_targets() {
        assert!(matches!(
            log(&["journal", "--", "a", "-b"]),
            LogTarget::Journal { date: None, text } if text == ["a", "-b"]
        ));
        assert!(matches!(
            log(&["work", "yesterday", "--", "a"]),
            LogTarget::Work { date: Some(date), .. } if date == "yesterday"
        ));
        assert!(matches!(
            log(&["inbox", "--", "a"]),
            LogTarget::Inbox { .. }
        ));
        assert!(matches!(
            log(&["note", "foo", "--", "a"]),
            LogTarget::Note { path, .. } if path == "foo"
        ));
    }

    #[test]
    fn log_requires_the_separator() {
        for args in [
            &["log", "journal", "a"][..],
            &["log", "journal", "a", "b"],
            &["log", "inbox", "a"],
            &["log", "inbox", "--"],
            &["log", "note", "foo", "a"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn output_format() {
        for args in [
            &["find", "-o", "json"][..],
            &["search", "a", "--output", "json"],
            &["query", "--output=json", "a"],
            &["review", "list", "-o", "json"],
            &["review", "start", "-o", "json"],
            &["review", "check", "-o", "json"],
            &["review", "fix", "-o", "json"],
        ] {
            let output = match parse(args).unwrap().unwrap() {
                Command::Find { output, .. }
                | Command::Search { output, .. }
                | Command::Query { output, .. } => output,
                Command::Review { command } => match command {
                    ReviewCommand::List(args) | ReviewCommand::Start(args) => args.output,
                    ReviewCommand::Check(output) => output,
                    ReviewCommand::Fix(args) => args.output,
                },
                command => panic!("unexpected {command:?}"),
            };

            assert_eq!(output.output, Some(OutputFormat::Json), "{args:?}");
        }

        assert_eq!(
            parse(&["find", "-o", "xml"]).unwrap_err(),
            ErrorKind::InvalidValue
        );
    }

    #[test]
    fn review_commands() {
        for list in ["list", "ls"] {
            assert!(matches!(
                parse(&["review", list]),
                Ok(Some(Command::Review {
                    command: ReviewCommand::List(ReviewArgs {
                        days: 30,
                        journal: false,
                        output: OutputArgs { output: None }
                    })
                }))
            ));
        }
        assert!(matches!(
            parse(&["review", "start", "--days", "7", "--journal"]),
            Ok(Some(Command::Review {
                command: ReviewCommand::Start(ReviewArgs {
                    days: 7,
                    journal: true,
                    ..
                })
            }))
        ));
        assert!(matches!(
            parse(&["review", "check"]),
            Ok(Some(Command::Review {
                command: ReviewCommand::Check(OutputArgs { output: None })
            }))
        ));
        assert!(matches!(
            parse(&["review", "fix", "foo", "--dry-run"]),
            Ok(Some(Command::Review {
                command: ReviewCommand::Fix(FixArgs { path: Some(path), dry_run: true, .. })
            })) if path == "foo"
        ));
        assert_eq!(
            parse(&["review"]).unwrap_err(),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }
}
