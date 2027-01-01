//! Decides when to use colors in the output

use std::{env, ffi::OsStr, io::IsTerminal};

/// Checks if the output is a terminal, and the colors are not disabled with `NO_COLOR`.
pub fn use_color(output: &impl IsTerminal) -> bool {
    is_enabled(output.is_terminal(), env::var_os("NO_COLOR").as_deref())
}

/// An empty variable is the same as a missing one, see <https://no-color.org>
fn is_enabled(is_terminal: bool, no_color: Option<&OsStr>) -> bool {
    is_terminal && no_color.is_none_or(OsStr::is_empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_a_terminal_without_no_color() {
        assert!(is_enabled(true, None));
        assert!(is_enabled(true, Some(OsStr::new(""))));
        assert!(!is_enabled(true, Some(OsStr::new("1"))));
        assert!(!is_enabled(true, Some(OsStr::new("0"))));
        assert!(!is_enabled(false, None));
    }
}
