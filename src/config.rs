use std::{
    env, fs,
    path::{Path, PathBuf},
};

use eyre::{Context, OptionExt};
use miette::{Diagnostic, SourceSpan};
use serde::Deserialize;
use tracing::instrument;

use crate::diagnostic::SourceError;

#[derive(Debug, Default, Deserialize)]
struct ConfigFile {
    editor: Option<String>,
    note_path: Option<String>,
}

#[derive(Debug, Default)]
pub struct Config {
    pub editor: String,
    pub note_path: PathBuf,
}

impl Config {
    #[instrument]
    pub fn read() -> eyre::Result<Self> {
        let mut config_path =
            dirs::config_dir().ok_or_eyre("could not find configuration directory")?;

        config_path.push("note");
        config_path.push("config.toml");

        let file = fs::read_to_string(&config_path).wrap_err("reading configuration file")?;

        let config = parse(&config_path, &file)?;

        let editor = match config.editor {
            Some(editor) => editor,
            None => env::var("EDITOR").wrap_err("failed to read EDITOR environment variable")?,
        };

        let note_path = match config.note_path {
            Some(note_path) => note_path,
            None => {
                env::var("NOTE_PATH").wrap_err("failed to read NOTE_PATH environment variable")?
            }
        };
        let note_path = PathBuf::from(note_path);
        let note_path = note_path
            .canonicalize()
            .wrap_err_with(|| format!("couldnt canonicalize path {}", note_path.display()))?;

        Ok(Self { editor, note_path })
    }
}

/// Error in the content of the file, with its position.
#[derive(Debug, thiserror::Error, Diagnostic)]
#[error("invalid configuration file")]
#[diagnostic(code(note::config))]
struct ConfigError {
    message: String,
    #[label("{message}")]
    span: SourceSpan,
}

fn parse(path: &Path, source: &str) -> Result<ConfigFile, SourceError> {
    toml::from_str(source).map_err(|err| {
        let error = ConfigError {
            message: err.message().to_string(),
            span: err.span().unwrap_or(0..0).into(),
        };

        SourceError::new(error, path, source.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_old_and_new_files() {
        let old = "shell = 'bash'\neditor = 'vi'\nfind_command = 'fd'\nsearch_command = 'rg'\n";
        let config: ConfigFile = toml::from_str(old).unwrap();
        assert_eq!(config.editor.as_deref(), Some("vi"));

        let config: ConfigFile = toml::from_str("note_path = '/notes'").unwrap();
        assert_eq!(config.note_path.as_deref(), Some("/notes"));
    }
}
