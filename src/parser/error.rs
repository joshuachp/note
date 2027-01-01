use miette::{Diagnostic, SourceSpan};

use super::FrontMatterError;

/// Error for a note.
///
/// The positions are relative to the source passed to the parser, which needs to be added to the
/// report to show them.
#[derive(Debug, thiserror::Error, Diagnostic)]
pub enum Error {
    #[error("missing or incomplete front matter")]
    #[diagnostic(
        code(note::front_matter::missing),
        help(
            "a note starts with the `title`, `description` and `created` fields, between two lines with only `---`"
        )
    )]
    MissingFrontmatter {
        label: &'static str,
        #[label("{label}")]
        span: SourceSpan,
    },
    #[error("couldn't parse the front matter")]
    #[diagnostic(code(note::front_matter::invalid))]
    FrontMatter {
        #[source]
        error: FrontMatterError,
        label: String,
        #[label("{label}")]
        span: SourceSpan,
        #[help]
        help: Option<String>,
    },
    #[error("couldn't update the reviewed date in the front matter")]
    Reviewed,
}
