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
note review verify                # find and fix the invalid notes
```

`note find` requires [`fd`](https://github.com/sharkdp/fd) and `note search` requires
[`rg`](https://github.com/BurntSushi/ripgrep).

### Search

`find`, `search` and `query` have two inputs: the query chooses the results, and the filter fuzzy
finds in them. In the filter every word must match; use `'word` for an exact match, `^word` and
`word$` for the start and the end, and `!word` to exclude.

### Output

`find`, `search`, `query`, `review start` and `review verify` print the results instead of opening
the interface when the output is not a terminal, or with `--output text`. Use `--output json` to get
an array to use in a script:

```sh
note search tokio --output json | jq -r '.[] | "\(.path):\(.line)"'
```

| Command                       | Fields, other than `path` and `absolute_path`         |
| ----------------------------- | ----------------------------------------------------- |
| `find`                        |                                                       |
| `search`                      | `line`, `text`                                        |
| `query`                       | `title`, `score`                                      |
| `review list`, `review start` | `title`, `created`, `reviewed`                        |
| `review verify`               | `line`, `column`, `code`, `message`, `help`           |

The fields without a value are `null`. The errors and the warnings are printed to stderr.

### Review

A note is due 30 days after its last review, or after its creation if it was never reviewed. Change
it with `--days`. The date is saved as `reviewed` in the front matter of the note, only when marking
it in `note review start`. Use `--journal` for the entries in `journal/` and `work/`.

`note review verify` lists the notes that can't be parsed or have an invalid front matter, with the
reason. `Enter` opens one in the editor, and checks it again after. When the output is not a
terminal, the list is printed instead, as `path:line:column: reason`. It exits with 1 if some notes are still not valid.
The `templates/` directory is skipped.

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
