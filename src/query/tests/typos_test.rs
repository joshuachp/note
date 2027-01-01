//! Tests with words misspelled on purpose, this file is excluded in `typos.toml`

use super::*;

#[test]
fn kinds_are_in_order() {
    let (_dir, index) = index(&[
        (
            "full.md",
            "A",
            "",
            "some text with a container in the middle of it",
        ),
        ("inflection.md", "Containers", "", "text"),
        ("partial.md", "Containerd", "", "text"),
        ("typo.md", "Contaner", "", "text"),
        ("other.md", "Other", "", "text"),
    ]);

    assert_eq!(
        run(&index, "container"),
        ["full", "inflection", "partial", "typo"]
    );
    assert_eq!(run(&index, "contai").len(), 3);
    assert!(run(&index, "co").is_empty());
    // Short words don't have typos
    assert!(run(&index, "tezt").is_empty());
    // Without the similar words
    assert_eq!(sorted(&index, "-container"), ["other", "partial", "typo"]);
}

#[test]
fn typos_in_a_field() {
    let (_dir, index) = index(&[
        (
            "a.md",
            "Container Orchestration",
            "tags: [rust, embedded]",
            "async",
        ),
        ("b.md", "Git rebase", "tags: [nix]", "container rust"),
        (
            "c.md",
            "Rebase of a git branch",
            "tags: [journal, rust]",
            "text",
        ),
    ]);

    assert_eq!(run(&index, "title:contaner"), ["a"]);
    assert_eq!(run(&index, "tags:embeded"), ["a"]);
}

#[test]
fn line_of_a_typo() {
    let (_dir, index) = index(&[(
        "a.md",
        "Ferris",
        "tags: [crab]",
        "one\n\ncontainers\n\n  a container, and one\n\ncontainer",
    )]);

    // Both are typos, so it's the first
    assert_eq!(line(&index, "contaner"), Some(10));
}

#[test]
fn similar_words() {
    for (a, b, max, expected) in [
        ("kubernets", "kubernetes", 2, true),
        ("jornal", "journal", 1, true),
        ("jounral", "journal", 1, true),
        ("journal", "jornsl", 1, false),
        ("rust", "just", 0, false),
    ] {
        assert_eq!(has_typos(a, b, max), expected, "{a} {b}");
    }
}
