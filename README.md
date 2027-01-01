# note

[![codecov](https://codecov.io/gh/joshuachp/note/branch/main/graph/badge.svg?token=0LYOR53024)](https://codecov.io/gh/joshuachp/note)

Note taking utility

## Usage

```sh
note                              # open the inbox
note edit <path>                  # edit a note, or `note e`
note show <path>                  # pretty print a note

note log journal [date] -- <text> # add a bullet point to a journal entry
note log work [date] -- <text>
note log inbox -- <text>
note log note <path> -- <text>

note find [regex]                 # search the names of the files
note search [regex]               # search the lines of the notes
note query [query]                # full text search

note review list                  # print the notes to review
note review start                 # review them
note review check                 # find the invalid notes, and edit them
note review fix [path]            # add the missing front matter
```

`note find` requires [`fd`](https://github.com/sharkdp/fd) and `note search` requires
[`rg`](https://github.com/BurntSushi/ripgrep).

### Search

`find`, `search` and `query` have two inputs: the query chooses the results, and the filter fuzzy
finds in them. In the filter every word must match; use `'word` for an exact match, `^word` and
`word$` for the start and the end, and `!word` to exclude.

### Query

`note query` finds the notes with any of the words, and the ones with more words are first. The words
are searched in the title, tags, description, path and content, ignoring the accents. The
inflections (`container` and `containers`, in the `language` of the note), the partial words and the
typos also match, but after the full words.

| Query                     | Finds                                                      |
| ------------------------- | ---------------------------------------------------------- |
| `git rebase`              | any of the words                                           |
| `+git rebase`, `a AND b`  | `git` is required, both are required                       |
| `git -rebase`             | without `rebase`                                           |
| `"git rebase"`            | the exact phrase                                           |
| `title:git`               | only in the title                                          |
| `tags:rust async`         | only the notes with the tag, the ones with `async` first   |
| `tags:rust OR tags:nix`   | one of the tags                                            |
| `-tags:journal docker`    | without the tag                                            |

The other fields are `description`, `path` and `content`. The inflections match in all of them except `path`. The notes that can't be parsed are searched
as plain text, and the `templates/` directory is skipped.

### Output

`find`, `search`, `query`, `review start` and `review check` print the results instead of opening
the interface when the output is not a terminal, or with `--output text`. Use `--output json` to get
an array to use in a script:

```sh
note search tokio --output json | jq -r '.[] | "\(.path):\(.line)"'
```

| Command                       | Fields, other than `path` and `absolute_path`         |
| ----------------------------- | ----------------------------------------------------- |
| `find`                        |                                                       |
| `search`                      | `line`, `text`                                        |
| `query`                       | `title`, `score`, `line`, `text`                      |
| `review list`, `review start` | `title`, `created`, `reviewed`                        |
| `review check`                | `line`, `column`, `code`, `message`, `help`           |
| `review fix`                  | `title`, `created`                                    |

The `score` is only useful to compare the results of the same query. The fields without a value are
`null`, like the `line` of a note that only matched in the title. The errors and the warnings are printed to stderr.

### Review

A note is due 30 days after its last review, or after its creation if it was never reviewed. Change
it with `--days`. The date is saved as `reviewed` in the front matter of the note, only when marking
it in `note review start`. Use `--journal` for the entries in `journal/` and `work/`.

`note review check` lists the notes that can't be parsed or have an invalid front matter, with the
reason. `Enter` opens one in the editor, and checks it again after. `f` adds the front matter if it's
missing, like `note review fix`. When the output is not a
terminal, the list is printed instead, as `path:line:column: reason`. It exits with 1 if some notes are still not valid.
The `templates/` directory is skipped.

`note review fix` adds the front matter to the notes without one, or only to the one in the path. Use
`--dry-run` to see them first. The title is the first heading, or the name of the file. The date is
the oldest between the creation and the last change of the file, since syncing or saving a file can
create it again. For the entries in `journal/` and `work/` both are from the name. A front matter that
is there but not valid is never changed.

### Keys

| Mode   | Key                | Action                                         |
| ------ | ------------------ | ---------------------------------------------- |
| Normal | `j` / `k`          | move, also with a count like `5j`              |
| Normal | `gg` / `G`         | first / last                                   |
| Normal | `Ctrl-d` / `Ctrl-u` | half page down / up                           |
| Normal | `Ctrl-e` / `Ctrl-y` | scroll the preview                            |
| Normal | `/`                | edit the filter                                |
| Normal | `i`                | edit the query (search)                        |
| Normal | `Enter`            | open the note                                  |
| Normal | `Space` / `u`      | toggle reviewed / undo (review)                |
| Normal | `f`                | add the missing front matter (check)           |
| Normal | `a`                | show only the due notes (review)               |
| Normal | `gt` / `Tab`       | switch between notes and journal (review)      |
| Normal | `q`                | quit                                           |
| Insert | `Esc`              | normal mode                                    |
| Insert | `Tab`              | switch between the query and the filter (search) |
| Insert | `Ctrl-n` / `Ctrl-p` | move                                          |

## Configuration

In `~/.config/note/config.toml`:

```toml
note_path = "/home/user/notes" # default: $NOTE_PATH
editor = "nvim"                # default: $EDITOR
```

The colors are disabled when the output is not a terminal, or `NO_COLOR` is set.

The `shell`, `find_command` and `search_command` options are no longer used.
