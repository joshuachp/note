//! Full text search of the notes, the index is kept in memory

use std::{cell::OnceCell, path::PathBuf};

use eyre::{OptionExt, Report, eyre};
use note::parser::Language as NoteLanguage;
use tantivy::{
    Index, IndexWriter, Score, Searcher, TantivyDocument, Term,
    collector::TopDocs,
    query::{
        AllQuery, BooleanQuery, BoostQuery, ConstScoreQuery, DisjunctionMaxQuery, FuzzyTermQuery,
        Occur, PhraseQuery, Query, QueryParser, TermQuery,
    },
    query_grammar::{self, Delimiter, UserInputAst, UserInputLeaf, UserInputLiteral},
    schema::{
        Field, IndexRecordOption, STORED, Schema, SchemaBuilder, TextFieldIndexing, TextOptions,
        Value,
    },
    tokenizer::{
        AsciiFoldingFilter, Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer,
        StopWordFilter, TextAnalyzer,
    },
};

use crate::{
    backend::{Backend, Details, Item},
    notes::NoteFile,
};

/// Max number of results
const LIMIT: usize = 1000;
/// Same limit of the default tokenizer
const MAX_TOKEN_LEN: usize = 40;
const MIN_PARTIAL_LEN: usize = 3;
/// How much the other fields count, after the best one
const TIE_BREAKER: Score = 0.1;
const STEM_BOOST: Score = 0.8;
/// Text score of the partial matches and of the typos, which are not scored by the index
const PARTIAL_SCORE: Score = 0.5;
const TYPO_SCORE: Score = 0.2;
/// The common words only decide between notes that are otherwise similar
const COMMON_BOOST: Score = 0.1;
const CLOSE_BOOST: Score = 0.5;
const CLOSE_SLOP: u32 = 3;

const FOLDED: &str = "folded";
/// Languages of the stemmed fields, with the name of the tokenizer. The first is the default.
const LANGUAGES: [(NoteLanguage, Language, &str); 2] = [
    (NoteLanguage::Eng, Language::English, "stem_en"),
    (NoteLanguage::It, Language::Italian, "stem_it"),
];

/// Position in [`LANGUAGES`] of the language of a note.
fn language_position(language: Option<NoteLanguage>) -> usize {
    LANGUAGES
        .iter()
        .position(|(other, ..)| Some(*other) == language)
        .unwrap_or_default()
}

/// How a word matched, from the worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Typo,
    Partial,
    Inflection,
    Full,
}

impl Kind {
    /// Added to the score for each word. It's larger than the difference in the text score, to have
    /// first the notes with more words and with the best kind of match.
    fn bonus(self) -> Score {
        match self {
            Kind::Full => 100.,
            Kind::Inflection => 30.,
            Kind::Partial => 20.,
            Kind::Typo => 5.,
        }
    }
}

/// Field that can be used in a query, like `title:word`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Name {
    Title,
    Tags,
    Description,
    Path,
    Content,
}

impl Name {
    const ALL: [Self; 5] = [
        Self::Title,
        Self::Tags,
        Self::Description,
        Self::Path,
        Self::Content,
    ];
    /// Fields that also have the inflections
    const STEMMED: [Self; 4] = [Self::Title, Self::Tags, Self::Description, Self::Content];

    fn as_str(self) -> &'static str {
        match self {
            Name::Title => "title",
            Name::Tags => "tags",
            Name::Description => "description",
            Name::Path => "path",
            Name::Content => "content",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.as_str() == name)
    }

    fn boost(self) -> Score {
        match self {
            Name::Title => 3.,
            Name::Tags => 2.,
            Name::Description | Name::Path => 1.5,
            Name::Content => 1.,
        }
    }
}

struct Fields {
    /// Position in the list of the notes
    id: Field,
    /// In the order of [`Name::ALL`]
    folded: [Field; 5],
    /// In the order of [`LANGUAGES`], then of [`Name::STEMMED`]
    stemmed: [[Field; 4]; 2],
}

impl Fields {
    fn create() -> (Self, Schema) {
        let mut builder = SchemaBuilder::new();
        let options = |tokenizer| {
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(tokenizer)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
        };

        let fields = Self {
            id: builder.add_u64_field("id", STORED),
            folded: Name::ALL.map(|name| builder.add_text_field(name.as_str(), options(FOLDED))),
            stemmed: LANGUAGES.map(|(_, _, tokenizer)| {
                Name::STEMMED.map(|name| {
                    let name = format!("{}_{tokenizer}", name.as_str());

                    builder.add_text_field(&name, options(tokenizer))
                })
            }),
        };

        (fields, builder.build())
    }

    /// Fields to search in, all of them without a name.
    fn folded(&self, name: Option<Name>) -> Vec<(Field, Score)> {
        boosted(Name::ALL, self.folded, name)
    }

    /// Same as [`Self::folded`], for the inflections. It's empty for the path.
    fn stemmed(&self, language: usize, name: Option<Name>) -> Vec<(Field, Score)> {
        boosted(Name::STEMMED, self.stemmed[language], name)
    }
}

/// Chooses the fields with the name, or all of them, with their boost.
fn boosted<const N: usize>(
    names: [Name; N],
    fields: [Field; N],
    name: Option<Name>,
) -> Vec<(Field, Score)> {
    names
        .into_iter()
        .zip(fields)
        .filter(|(field, _)| name.is_none_or(|name| name == *field))
        .map(|(name, field)| (field, name.boost()))
        .collect()
}

/// Splits the text into words, in the same way for the notes and for the queries.
#[derive(Clone)]
struct Analyzers {
    folded: TextAnalyzer,
    stems: [TextAnalyzer; 2],
    /// Without the words that are too common
    not_common: TextAnalyzer,
}

impl Analyzers {
    fn new() -> Self {
        let base = || {
            TextAnalyzer::builder(SimpleTokenizer::default())
                .filter(RemoveLongFilter::limit(MAX_TOKEN_LEN))
                .filter(LowerCaser)
        };

        let mut not_common = base().dynamic();
        for filter in LANGUAGES
            .into_iter()
            .filter_map(|(_, language, _)| StopWordFilter::new(language))
        {
            not_common = not_common.filter_dynamic(filter);
        }

        Self {
            folded: base().filter(AsciiFoldingFilter).build(),
            stems: LANGUAGES.map(|(_, language, _)| {
                base()
                    .filter(Stemmer::new(language))
                    .filter(AsciiFoldingFilter)
                    .build()
            }),
            not_common: not_common.build(),
        }
    }

    fn register(&self, index: &Index) {
        let manager = index.tokenizers();

        manager.register(FOLDED, self.folded.clone());
        for ((_, _, name), analyzer) in LANGUAGES.iter().zip(&self.stems) {
            manager.register(name, analyzer.clone());
        }
    }

    fn words(&mut self, text: &str) -> Vec<Word> {
        let stems = self.stems.each_mut().map(|stem| tokens(stem, text));
        let not_common = tokens(&mut self.not_common, text);

        tokens(&mut self.folded, text)
            .into_iter()
            .enumerate()
            .map(|(idx, (position, text))| Word {
                text,
                stems: stems.each_ref().map(|stems| stems[idx].1.clone()),
                common: !not_common.iter().any(|(other, _)| *other == position),
            })
            .collect()
    }
}

/// Returns the words with their position.
fn tokens(analyzer: &mut TextAnalyzer, text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    analyzer
        .token_stream(text)
        .process(&mut |token| out.push((token.position, token.text.clone())));

    out
}

/// Word in the query
#[derive(Debug, Clone, PartialEq, Eq)]
struct Word {
    text: String,
    /// In the order of [`LANGUAGES`]
    stems: [String; 2],
    /// Like an article, it doesn't say much about the note
    common: bool,
}

impl Word {
    fn allows_partial(&self) -> bool {
        self.text.chars().count() >= MIN_PARTIAL_LEN
    }

    /// Short words have no typos, since too many other words are similar.
    fn max_typos(&self) -> u8 {
        match self.text.chars().count() {
            0..=4 => 0,
            5..=7 => 1,
            _ => 2,
        }
    }

    /// Compares with a word of a note, in the same way of the index.
    fn matches(&self, token: &Token, language: usize) -> Option<Kind> {
        if token.text == self.text {
            Some(Kind::Full)
        } else if token.stem == self.stems[language] {
            Some(Kind::Inflection)
        } else if self.allows_partial() && token.text.starts_with(&self.text) {
            Some(Kind::Partial)
        } else if has_typos(&self.text, &token.text, self.max_typos().into()) {
            Some(Kind::Typo)
        } else {
            None
        }
    }
}

/// Checks if the words are different by at most the number of typos, or swapped characters.
fn has_typos(a: &str, b: &str, max: usize) -> bool {
    // Most of the words are skipped by only comparing the length
    max > 0
        && a.chars().count().abs_diff(b.chars().count()) <= max
        && strsim::osa_distance(a, b) <= max
}

/// Word in the line of a note
struct Token {
    text: String,
    stem: String,
}

struct Note {
    path: PathBuf,
    title: String,
    source: String,
    /// Index of the first line to show
    start: usize,
    /// Position in [`LANGUAGES`]
    language: usize,
    /// Words of each line, only for the notes that were found
    lines: OnceCell<Vec<Vec<Token>>>,
}

impl Note {
    /// Finds the line with more words, and its number.
    fn best_line(&self, analyzers: &Analyzers, words: &[Word]) -> Option<(usize, String)> {
        if words.is_empty() {
            return None;
        }

        let lines = self.lines.get_or_init(|| {
            let mut analyzers = analyzers.clone();

            self.source
                .lines()
                .skip(self.start)
                .map(|line| {
                    tokens(&mut analyzers.folded, line)
                        .into_iter()
                        .zip(tokens(&mut analyzers.stems[self.language], line))
                        .map(|((_, text), (_, stem))| Token { text, stem })
                        .collect()
                })
                .collect()
        });

        let mut best = (0., None);
        for (idx, line) in lines.iter().enumerate() {
            let score: Score = words
                .iter()
                .filter_map(|word| {
                    let kind = line
                        .iter()
                        .filter_map(|token| word.matches(token, self.language))
                        .max()?;

                    Some(if word.common { 1. } else { kind.bonus() })
                })
                .sum();

            // The first one for the same score
            if score > best.0 {
                best = (score, Some(idx));
            }
        }

        let idx = self.start + best.1?;
        let text = self.source.lines().nth(idx)?.trim().to_string();

        Some((idx + 1, text))
    }
}

/// Full text search
pub struct FullText {
    notes: Vec<Note>,
    searcher: Searcher,
    parser: QueryParser,
    fields: Fields,
    analyzers: Analyzers,
}

impl FullText {
    pub fn new(files: Vec<NoteFile>) -> eyre::Result<Self> {
        let (fields, schema) = Fields::create();
        let index = Index::create_in_ram(schema);
        let analyzers = Analyzers::new();
        analyzers.register(&index);

        // With a single thread the documents are kept in order
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 50_000_000)?;
        let mut notes = Vec::new();

        for mut file in files {
            // The reason is already in the error of the note
            let Some(source) = file.source.take() else {
                continue;
            };

            let (note, doc) = index_note(&fields, notes.len(), file, source)?;
            writer.add_document(doc)?;
            notes.push(note);
        }

        writer.commit()?;

        let mut parser = QueryParser::for_index(&index, fields.folded.to_vec());
        for (field, boost) in fields.folded(None) {
            parser.set_field_boost(field, boost);
        }

        Ok(Self {
            notes,
            searcher: index.reader()?.searcher(),
            parser,
            fields,
            analyzers,
        })
    }

    fn build(&self, ast: UserInputAst) -> Built {
        let mut builder = Builder {
            fields: &self.fields,
            parser: &self.parser,
            analyzers: self.analyzers.clone(),
            only_common: false,
            words: Vec::new(),
            errors: Vec::new(),
        };

        let mut query = builder.query(ast.clone(), Mode::Any);

        // Without other words, the common ones are what to search
        if !builder.words.is_empty() && builder.words.iter().all(|word| word.common) {
            builder.only_common = true;
            builder.words.clear();
            builder.errors.clear();
            query = builder.query(ast, Mode::Any);
        }

        Built {
            query: query.unwrap_or_else(|| Box::new(AllQuery)),
            words: builder.words,
            errors: builder.errors,
        }
    }
}

fn index_note(
    fields: &Fields,
    id: usize,
    file: NoteFile,
    source: String,
) -> eyre::Result<(Note, TantivyDocument)> {
    let mut doc = TantivyDocument::new();
    doc.add_u64(fields.id, u64::try_from(id)?);

    let [title, tags, description, path, content] = fields.folded;
    doc.add_text(path, file.path.to_string_lossy());

    let (note_title, language, start, text) = match file.data {
        Ok(data) => {
            let language = language_position(data.language);
            let [_, stemmed_tags, stemmed_description, _] = fields.stemmed[language];

            for tag in &data.tags {
                doc.add_text(tags, tag);
                doc.add_text(stemmed_tags, tag);
            }
            doc.add_text(description, &data.description);
            doc.add_text(stemmed_description, &data.description);

            (data.title, language, data.content_line, Some(data.content))
        }
        // It can still be found, with all the text since the front matter couldn't be read
        Err(_) => {
            let name = file.path.file_stem().unwrap_or_default();

            (
                name.to_string_lossy().into_owned(),
                language_position(None),
                0,
                None,
            )
        }
    };

    let [stemmed_title, _, _, stemmed_content] = fields.stemmed[language];
    let text = text.as_deref().unwrap_or(&source);
    doc.add_text(title, &note_title);
    doc.add_text(stemmed_title, &note_title);
    doc.add_text(content, text);
    doc.add_text(stemmed_content, text);

    let note = Note {
        path: file.path,
        title: note_title,
        source,
        start,
        language,
        lines: OnceCell::new(),
    };

    Ok((note, doc))
}

impl Backend for FullText {
    fn check(&self, query: &str) -> eyre::Result<()> {
        let ast = query_grammar::parse_query(&normalize(query))
            .map_err(|_| eyre!("invalid syntax in the query: {query}"))?;

        match self.build(ast).errors.into_iter().next() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn run(&self, query: &str) -> eyre::Result<Vec<Item>> {
        // Ignore the errors since the query can be incomplete
        let (ast, _) = query_grammar::parse_query_lenient(&normalize(query));
        let Built { query, words, .. } = self.build(ast);

        self.searcher
            .search(&query, &TopDocs::with_limit(LIMIT).order_by_score())?
            .into_iter()
            .map(|(score, address)| {
                let doc: TantivyDocument = self.searcher.doc(address)?;
                let note = doc
                    .get_first(self.fields.id)
                    .and_then(|id| id.as_u64())
                    .and_then(|id| self.notes.get(usize::try_from(id).ok()?))
                    .ok_or_eyre("missing note in the index")?;

                let (line, text) = note.best_line(&self.analyzers, &words).unzip();

                let mut shown = format!("{}  {}", note.path.display(), note.title);
                if let Some(text) = &text {
                    shown.push_str("  ");
                    shown.push_str(text);
                }

                Ok(Item {
                    path: note.path.clone(),
                    text: shown,
                    details: Details::Note {
                        title: note.title.clone(),
                        score,
                        line,
                        text,
                    },
                })
            })
            .collect()
    }
}

/// Escapes the characters that would be a syntax error, or another syntax, but are only part of a
/// word. Like in `std::fs`, `don't`, `/etc/fstab` or `word*`.
fn normalize(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut quote = None;
    // Where the current word starts in the output
    let mut start = 0;
    let mut chars = query.chars();

    while let Some(c) = chars.next() {
        let in_word = out.ends_with(char::is_alphanumeric);

        if c == '\\' {
            out.push(c);
            out.extend(chars.next());
        } else if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            }
            out.push(c);
        } else {
            match c {
                '\'' | '*' if in_word => out.extend(['\\', c]),
                '"' | '\'' => {
                    quote = Some(c);
                    out.push(c);
                }
                ':' if Name::parse(&out[start..]).is_none() => out.extend(['\\', c]),
                '/' => out.extend(['\\', c]),
                _ => {
                    out.push(c);
                    if c.is_whitespace() || matches!(c, '(' | '+' | '-') {
                        start = out.len();
                    }
                }
            }
        }
    }

    out
}

struct Built {
    query: Box<dyn Query>,
    /// Words to find in the lines
    words: Vec<Word>,
    errors: Vec<Report>,
}

/// How to match the words in a part of the query
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Any of the words
    Any,
    /// All the words
    All,
    /// All the words, without the partial matches and the typos since it's for excluding
    Exclude,
}

/// Creates the query for the index from what the user wrote
struct Builder<'a> {
    fields: &'a Fields,
    parser: &'a QueryParser,
    analyzers: Analyzers,
    only_common: bool,
    words: Vec<Word>,
    errors: Vec<Report>,
}

impl Builder<'_> {
    /// Returns none when there is nothing to search, like for an incomplete query.
    fn query(&mut self, ast: UserInputAst, mode: Mode) -> Option<Box<dyn Query>> {
        match ast {
            UserInputAst::Clause(clauses) => self.clause(clauses, mode),
            UserInputAst::Boost(ast, boost) => {
                #[expect(clippy::cast_possible_truncation)]
                let boost = boost.into_inner() as Score;

                Some(Box::new(BoostQuery::new(self.query(*ast, mode)?, boost)))
            }
            UserInputAst::Leaf(leaf) => match *leaf {
                UserInputLeaf::Literal(literal) => self.literal(literal, mode),
                // The index can't search for it
                UserInputLeaf::Exists { field } => {
                    self.errors.push(eyre!(
                        "`{field}:*` is not supported, add a word to search in the field, like `{field}:word`"
                    ));

                    None
                }
                leaf => self.parse(leaf),
            },
        }
    }

    fn clause(
        &mut self,
        clauses: Vec<(Option<Occur>, UserInputAst)>,
        mode: Mode,
    ) -> Option<Box<dyn Query>> {
        let mut queries = Vec::new();
        let mut plain = Vec::new();

        for (occur, ast) in clauses {
            if occur != Some(Occur::MustNot)
                && mode != Mode::Exclude
                && let Some(text) = plain_text(&ast)
            {
                plain.extend(self.analyzers.words(text));
            }

            // A field chooses which notes to show
            let occur = occur.unwrap_or(if is_field(&ast) {
                Occur::Must
            } else {
                Occur::Should
            });
            let mode = match (mode, occur) {
                (Mode::Exclude, _) | (_, Occur::MustNot) => Mode::Exclude,
                (_, Occur::Must) => Mode::All,
                (_, Occur::Should) => Mode::Any,
            };

            if let Some(query) = self.query(ast, mode) {
                queries.push((occur, query));
            }
        }

        if queries.is_empty() {
            return None;
        }

        if queries.iter().all(|(occur, _)| *occur == Occur::MustNot) {
            queries.push((Occur::Must, Box::new(AllQuery)));
        }

        // These notes are already in the results, if the words are searched
        plain.retain(|word| !word.common);
        let close: Vec<_> = plain
            .windows(2)
            .filter(|pair| pair[0].text != pair[1].text)
            .map(|pair| (Occur::Should, self.close(&pair[0], &pair[1])))
            .collect();

        if !close.is_empty() {
            queries = vec![(Occur::Must, Box::new(BooleanQuery::new(queries)) as _)];
            queries.extend(close);
        }

        Some(Box::new(BooleanQuery::new(queries)))
    }

    fn literal(&mut self, literal: UserInputLiteral, mode: Mode) -> Option<Box<dyn Query>> {
        // The unknown fields are reported by the parser
        let name = match &literal.field_name {
            Some(name) => match Name::parse(name) {
                Some(name) => Some(name),
                None => return self.parse(UserInputLeaf::Literal(literal)),
            },
            None => None,
        };

        let words = self.analyzers.words(&literal.phrase);
        if words.is_empty() {
            return None;
        }

        // The other fields are not in the lines
        if mode != Mode::Exclude && matches!(name, None | Some(Name::Content)) {
            for word in &words {
                if !self.words.contains(word) {
                    self.words.push(word.clone());
                }
            }
        }

        if literal.delimiter != Delimiter::None {
            let phrase = self.parse(UserInputLeaf::Literal(literal))?;

            return Some(Box::new(BooleanQuery::union(vec![
                bonus(phrase.box_clone(), Kind::Full),
                phrase,
            ])));
        }

        // The field was already chosen, so it must have all of them
        let occur = if mode == Mode::Any && name.is_none() {
            Occur::Should
        } else {
            Occur::Must
        };
        let queries = words
            .iter()
            .map(|word| (occur, self.word(word, name, mode == Mode::Exclude)))
            .collect();

        Some(Box::new(BooleanQuery::new(queries)))
    }

    /// Passes to the original parser what is not a simple word.
    fn parse(&mut self, leaf: UserInputLeaf) -> Option<Box<dyn Query>> {
        self.parser
            .build_query_from_user_input_ast(UserInputAst::Leaf(Box::new(leaf)))
            .map_err(|err| self.errors.push(err.into()))
            .ok()
    }

    /// Searches for all the kinds of match, or only the full ones and the inflections.
    fn word(&self, word: &Word, name: Option<Name>, exact: bool) -> Box<dyn Query> {
        let folded = self.fields.folded(name);
        let common = word.common && !self.only_common;
        let mut kinds = Vec::new();

        let full = folded
            .iter()
            .map(|(field, boost)| term(*field, &word.text, *boost))
            .collect();
        kinds.push((Kind::Full, full));

        let stems: Vec<_> = (0..LANGUAGES.len())
            .flat_map(|language| {
                self.fields
                    .stemmed(language, name)
                    .into_iter()
                    .map(move |(field, boost)| {
                        term(field, &word.stems[language], boost * STEM_BOOST)
                    })
            })
            .collect();
        if !stems.is_empty() {
            kinds.push((Kind::Inflection, stems));
        }

        // Too many words are similar to the common ones
        if !exact && !common {
            let similar = |typos, prefix, score| {
                folded
                    .iter()
                    .map(|(field, boost)| {
                        let term = Term::from_field_text(*field, &word.text);
                        let query = if prefix {
                            FuzzyTermQuery::new_prefix(term, typos, true)
                        } else {
                            FuzzyTermQuery::new(term, typos, true)
                        };

                        Box::new(ConstScoreQuery::new(Box::new(query), boost * score)) as _
                    })
                    .collect()
            };

            if word.allows_partial() {
                kinds.push((Kind::Partial, similar(0, true, PARTIAL_SCORE)));
            }
            if word.max_typos() > 0 {
                kinds.push((Kind::Typo, similar(word.max_typos(), false, TYPO_SCORE)));
            }
        }

        let mut bonuses = Vec::new();
        let mut scores = Vec::new();
        for (kind, queries) in kinds {
            let query: Box<dyn Query> =
                Box::new(DisjunctionMaxQuery::with_tie_breaker(queries, TIE_BREAKER));

            bonuses.push(bonus(query.box_clone(), kind));
            scores.push(query);
        }

        let score = Box::new(DisjunctionMaxQuery::new(scores));
        if common {
            return Box::new(BoostQuery::new(score, COMMON_BOOST));
        }

        Box::new(BooleanQuery::union(vec![
            Box::new(DisjunctionMaxQuery::new(bonuses)),
            score,
        ]))
    }

    /// Boosts the notes with the two words close together.
    fn close(&self, first: &Word, second: &Word) -> Box<dyn Query> {
        let queries = [Name::Title, Name::Content]
            .into_iter()
            .flat_map(|name| self.fields.folded(Some(name)))
            .map(|(field, boost)| {
                let terms = [first, second]
                    .map(|word| Term::from_field_text(field, &word.text))
                    .to_vec();
                let mut phrase = PhraseQuery::new(terms);
                phrase.set_slop(CLOSE_SLOP);

                Box::new(BoostQuery::new(Box::new(phrase), boost * CLOSE_BOOST)) as _
            })
            .collect();

        Box::new(DisjunctionMaxQuery::new(queries))
    }
}

fn bonus(query: Box<dyn Query>, kind: Kind) -> Box<dyn Query> {
    Box::new(ConstScoreQuery::new(query, kind.bonus()))
}

fn term(field: Field, text: &str, boost: Score) -> Box<dyn Query> {
    let term = Term::from_field_text(field, text);
    let query = TermQuery::new(term, IndexRecordOption::WithFreqs);

    Box::new(BoostQuery::new(Box::new(query), boost))
}

/// Text of a word without a field or quotes.
fn plain_text(ast: &UserInputAst) -> Option<&str> {
    let UserInputAst::Leaf(leaf) = ast else {
        return None;
    };

    match &**leaf {
        UserInputLeaf::Literal(literal)
            if literal.field_name.is_none() && literal.delimiter == Delimiter::None =>
        {
            Some(&literal.phrase)
        }
        _ => None,
    }
}

/// Checks if everything is for a field, like `title:word` or `title:(some words)`.
fn is_field(ast: &UserInputAst) -> bool {
    match ast {
        UserInputAst::Clause(clauses) => {
            !clauses.is_empty() && clauses.iter().all(|(_, ast)| is_field(ast))
        }
        UserInputAst::Boost(ast, _) => is_field(ast),
        UserInputAst::Leaf(leaf) => match &**leaf {
            UserInputLeaf::Literal(literal) => literal.field_name.is_some(),
            UserInputLeaf::All => false,
            UserInputLeaf::Range { field, .. }
            | UserInputLeaf::Set { field, .. }
            | UserInputLeaf::Regex { field, .. } => field.is_some(),
            UserInputLeaf::Exists { .. } => true,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::notes::read_notes;

    use super::*;

    /// Creates notes from the path, the title, the other fields and the content.
    fn index(notes: &[(&str, &str, &str, &str)]) -> (tempfile::TempDir, FullText) {
        let dir = tempfile::tempdir().unwrap();

        for (path, title, fields, content) in notes {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();

            let source = format!(
                "---\ntitle: {title}\ndescription: d\ncreated: \"2024-01-01\"\n{fields}\n---\n\n{content}\n"
            );
            fs::write(path, source).unwrap();
        }

        let index = FullText::new(read_notes(dir.path()).unwrap()).unwrap();

        (dir, index)
    }

    /// Names of the notes that were found, without the extension
    fn run(index: &FullText, query: &str) -> Vec<String> {
        index.check(query).unwrap();

        names(index, query)
    }

    fn names(index: &FullText, query: &str) -> Vec<String> {
        index
            .run(query)
            .unwrap()
            .iter()
            .map(|item| item.path.with_extension("").display().to_string())
            .collect()
    }

    fn sorted(index: &FullText, query: &str) -> Vec<String> {
        let mut names = run(index, query);
        names.sort();

        names
    }

    fn line(index: &FullText, query: &str) -> Option<usize> {
        index.run(query).unwrap()[0].line()
    }

    #[test]
    fn more_words_are_first() {
        let (_dir, index) = index(&[
            ("a.md", "A", "", "git git git git"),
            ("b.md", "Git", "", "something"),
            (
                "c.md",
                "C",
                "",
                "a long text about git, and how to do a rebase with it",
            ),
            ("d.md", "D", "", "other"),
        ]);

        let found = run(&index, "git rebase");
        assert_eq!(found[0], "c");
        assert_eq!(found.len(), 3);
        // The title is more important than the content
        assert_eq!(run(&index, "git")[0], "b");
        // The common words don't count
        assert_eq!(run(&index, "a the of git")[0], "b");
        // Unless there is nothing else
        assert!(!run(&index, "about a").is_empty());
        assert_eq!(run(&index, "a and with")[0], "c");
    }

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
    fn languages_and_accents() {
        let (_dir, index) = index(&[
            ("it.md", "Cucina", "language: it", "Perché le ricette"),
            ("en.md", "Kitchen", "language: en", "The flakes"),
        ]);

        for query in ["ricetta", "perche", "perché", "PERCHE"] {
            assert_eq!(run(&index, query), ["it"], "{query}");
        }
        assert_eq!(run(&index, "flake"), ["en"]);
    }

    #[test]
    fn inflections_in_a_field() {
        let dir = tempfile::tempdir().unwrap();
        for (path, description, content) in [
            ("a.md", "the containers", "other"),
            ("b.md", "other", "the containers"),
            ("containers.md", "other", "other"),
        ] {
            let source = format!(
                "---\ntitle: T\ndescription: {description}\ncreated: \"2024-01-01\"\n---\n{content}\n"
            );
            fs::write(dir.path().join(path), source).unwrap();
        }
        let index = FullText::new(read_notes(dir.path()).unwrap()).unwrap();

        // Not a part of the word, and with too many differences for a typo
        assert_eq!(run(&index, "description:containing"), ["a"]);
        assert_eq!(run(&index, "content:containing"), ["b"]);
        assert!(run(&index, "path:containing").is_empty());
        // Also when excluding
        assert_eq!(sorted(&index, "-content:container"), ["a", "containers"]);
    }

    #[test]
    fn title_and_tags() {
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

        // Also without the name of the field
        assert_eq!(run(&index, "orchestration"), ["a"]);
        assert_eq!(run(&index, "embedded"), ["a"]);

        for query in [
            "title:container",
            "title:containers",
            "title:contain",
            "title:contaner",
        ] {
            assert_eq!(run(&index, query), ["a"], "{query}");
        }
        for query in [
            "tags:embedded",
            "tags:embed",
            "tags:embeded",
            "+tags:embedded",
        ] {
            assert_eq!(run(&index, query), ["a"], "{query}");
        }

        // Filters, with the best one first
        assert_eq!(run(&index, "tags:rust text"), ["c", "a"]);
        assert_eq!(run(&index, "async tags:rust"), ["a", "c"]);
        assert_eq!(run(&index, "tags:rust tags:journal"), ["c"]);
        assert_eq!(run(&index, "tags:(rust journal)"), ["c"]);
        assert_eq!(sorted(&index, "tags:nix OR tags:embedded"), ["a", "b"]);
        assert_eq!(sorted(&index, "-tags:journal rust"), ["a", "b"]);
        assert_eq!(sorted(&index, "-tags:rust"), ["b"]);

        assert_eq!(run(&index, "title:\"git rebase\""), ["b"]);
        assert_eq!(names(&index, "title:").len(), 3);
        assert_eq!(names(&index, "async title:"), ["a"]);
    }

    #[test]
    fn syntax() {
        let (_dir, index) = index(&[
            ("dev/a.md", "A", "", "use std::fs; and don't stop"),
            ("dev/b.md", "B", "", "the fs of the std"),
            ("home/c.md", "C", "", "in /etc/fstab"),
        ]);

        // Only the relative path
        assert_eq!(sorted(&index, "path:dev"), ["dev/a", "dev/b"]);
        assert_eq!(run(&index, "path:dev/a"), ["dev/a"]);
        let root = _dir.path().file_name().unwrap().to_str().unwrap();
        assert!(run(&index, &format!("path:\"{root}\"")).is_empty());

        assert_eq!(sorted(&index, "std::fs"), ["dev/a", "dev/b"]);
        assert_eq!(run(&index, "\"std::fs\""), ["dev/a"]);
        assert_eq!(run(&index, "don't"), ["dev/a"]);
        assert_eq!(run(&index, "/etc/fstab")[0], "home/c");
        assert_eq!(run(&index, "fst*"), ["home/c"]);
        assert_eq!(run(&index, "+std +stop"), ["dev/a"]);
        assert_eq!(run(&index, "std AND stop"), ["dev/a"]);
        assert_eq!(run(&index, "std -stop"), ["dev/b"]);
        assert_eq!(sorted(&index, "-std"), ["home/c"]);
        assert_eq!(run(&index, "").len(), 3);
    }

    #[test]
    fn incomplete_queries() {
        let (_dir, index) = index(&[("a.md", "Ferris", "", "world")]);

        for query in [
            "\"world",
            "title:",
            "world AND",
            "(",
            "-",
            "+",
            "world -",
            "tags:\"",
            "'",
        ] {
            index.run(query).unwrap();
        }
        assert_eq!(names(&index, "world AND"), ["a"]);
        assert!(index.check("world AND").is_err());
        assert!(index.check("(").is_err());

        // It could be followed by a word
        assert_eq!(names(&index, "tags:*"), ["a"]);
        let err = index.check("world tags:*").unwrap_err().to_string();
        assert!(err.contains("`tags:*` is not supported"), "{err}");
    }

    #[test]
    fn normalizes_only_the_words() {
        for (query, expected) in [
            ("title:a tags:b", "title:a tags:b"),
            ("-tags:a +(title:b)", "-tags:a +(title:b)"),
            ("std::fs", r"std\:\:fs"),
            ("title:std::fs", r"title:std\:\:fs"),
            ("\"std::fs\" 'a/b'", "\"std::fs\" 'a/b'"),
            ("l'acqua", r"l\'acqua"),
            ("https://a.b", r"https\:\/\/a.b"),
            ("a\\:b *", "a\\:b *"),
        ] {
            assert_eq!(normalize(query), expected);
        }
    }

    #[test]
    fn invalid_notes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("broken.md"), "only\ntext\n").unwrap();
        let index = FullText::new(read_notes(dir.path()).unwrap()).unwrap();

        assert_eq!(run(&index, "text"), ["broken"]);
        assert_eq!(line(&index, "text"), Some(2));
        assert_eq!(run(&index, "title:broken"), ["broken"]);
    }

    #[test]
    fn finds_the_best_line() {
        let (_dir, index) = index(&[(
            "a.md",
            "Ferris",
            "tags: [crab]",
            "one\n\ncontainers\n\n  a container, and one\n\ncontainer",
        )]);

        // The content starts after 7 lines
        assert_eq!(line(&index, "one"), Some(8));
        assert_eq!(line(&index, "container"), Some(12));
        assert_eq!(line(&index, "containers"), Some(10));
        assert_eq!(line(&index, "one container"), Some(12));
        // Both are typos, so it's the first
        assert_eq!(line(&index, "contaner"), Some(10));
        for query in ["ferris", "crab", "tags:crab", "title:ferris", "", "-other"] {
            assert_eq!(line(&index, query), None, "{query}");
        }

        let item = &index.run("one container").unwrap()[0];
        assert_eq!(item.text, "a.md  Ferris  a container, and one");
        assert_eq!(item.output_line(), "a.md\tFerris");
    }

    #[test]
    fn typos() {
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
}
