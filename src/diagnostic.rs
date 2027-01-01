//! Errors in the content of a file, shown with a snippet of the source

use std::{
    error::Error,
    fmt::{self, Display},
    path::Path,
};

use color_eyre::Section;
use miette::{Diagnostic, LabeledSpan, MietteHandlerOpts, NamedSource, ReportHandler, SourceCode};

/// Adds the source to an error that only has the positions.
#[derive(Debug)]
pub struct SourceError {
    error: Box<dyn Diagnostic + Send + Sync>,
    source_code: NamedSource<String>,
}

impl SourceError {
    pub fn new(
        error: impl Diagnostic + Send + Sync + 'static,
        path: &Path,
        source: String,
    ) -> Self {
        Self {
            error: Box::new(error),
            source_code: NamedSource::new(path.display().to_string(), source),
        }
    }
}

// Transparent, to not repeat the message of the error
impl Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl Error for SourceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.error.source()
    }
}

// The derive cannot add the source to a transparent diagnostic
impl Diagnostic for SourceError {
    fn code<'a>(&'a self) -> Option<Box<dyn Display + 'a>> {
        self.error.code()
    }

    fn help<'a>(&'a self) -> Option<Box<dyn Display + 'a>> {
        self.error.help()
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        self.error.labels()
    }

    fn source_code(&self) -> Option<&dyn SourceCode> {
        Some(&self.source_code)
    }
}

/// Adds the snippet with the position to the errors in a file.
pub fn add_snippet(report: eyre::Report, color: bool) -> eyre::Report {
    let snippet = report
        .downcast_ref::<SourceError>()
        .map(|error| Snippet { error, color }.to_string());

    match snippet {
        Some(snippet) => report.section(snippet),
        None => report,
    }
}

struct Snippet<'a> {
    error: &'a SourceError,
    color: bool,
}

impl Display for Snippet<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        MietteHandlerOpts::new()
            // Already in the report
            .without_cause_chain()
            .color(self.color)
            .build()
            .debug(self.error, f)
    }
}

#[cfg(test)]
mod tests {
    use crate::notes::parse_note;

    use super::*;

    #[test]
    fn finds_the_snippet_of_wrapped_errors() {
        let err = parse_note(Path::new("a.md"), "# A\n").unwrap_err();
        let report = eyre::Report::new(err).wrap_err("outer");

        let snippet = Snippet {
            error: report.downcast_ref().unwrap(),
            color: false,
        }
        .to_string();

        assert!(snippet.contains("a.md:1:1"), "{snippet}");
        assert!(!snippet.contains('\u{1b}'), "{snippet}");
    }
}
