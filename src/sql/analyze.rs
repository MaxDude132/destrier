//! Reads a SQL statement against a database's declared schema.
//!
//! The compiler needs three things from each statement a program runs: the
//! tables it reads and how it changes them (for effect targets and the
//! run-time check), the columns of its result with their types (to build
//! row classes), and the type of each value interpolated into it (to encode
//! the value). This module parses the common part of SQL that SQLite and
//! Postgres share: `SELECT` (joins, subqueries, `WITH`, `UNION`,
//! aggregates), `INSERT`, `UPDATE` and `DELETE` with `RETURNING`. A
//! statement outside that part is reported as one the compiler cannot read.

use crate::stable::HashMap;

/// The type of a column or a value, as far as Destrier sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Int,
    Float,
    String,
    Bool,
    /// A `time.Date`: `DATE` in Postgres, `YYYY-MM-DD` text in SQLite.
    Date,
    /// A `time.Instant`: `TIMESTAMPTZ` in Postgres, UTC text
    /// `YYYY-MM-DD HH:MM:SS.ffffff` in SQLite.
    Instant,
    /// A `uuid.Uuid`: `UUID` in Postgres, lowercase text in SQLite (spec
    /// item 147).
    Uuid,
    /// A `Vector(n)` of `n` Floats: pgvector's `vector(n)` in Postgres,
    /// `VECTOR(n)` in MySQL and MariaDB, `[1,2.5,3]` text in SQLite.
    Vector(u32),
}

impl Kind {
    pub fn destrier(self) -> &'static str {
        match self {
            Kind::Int => "Int",
            Kind::Float => "Float",
            Kind::String => "String",
            Kind::Bool => "Bool",
            Kind::Date => "Date",
            Kind::Instant => "Instant",
            Kind::Uuid => "Uuid",
            Kind::Vector(_) => "List<Float>",
        }
    }
}

/// A column of a table, a view or a result.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    pub kind: Kind,
    pub optional: bool,
}

/// A table or a view the statement can name.
#[derive(Clone, Debug)]
pub struct Relation {
    /// Its SQL name, lowercase.
    pub name: String,
    pub columns: Vec<Column>,
}

/// What the schema offers a statement.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub relations: Vec<Relation>,
}

impl Catalog {
    fn find(&self, name: &str) -> Option<&Relation> {
        self.relations.iter().find(|relation| relation.name == name)
    }
}

/// How a statement acts on a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Operation {
    Read,
    Insert,
    Update,
    Delete,
}

/// What the compiler learns from a statement.
#[derive(Clone, Debug, Default)]
pub struct Analysis {
    /// Each table or view named, with what the statement does to it.
    pub touches: Vec<(String, Operation)>,
    /// The result's columns, for a statement that gives rows.
    pub columns: Option<Vec<Column>>,
    /// The type of each parameter (`$1` is 1), and whether it may be none.
    pub parameters: HashMap<usize, (Kind, bool)>,
    /// Text to put in place of bytes `start..end` of the statement: `*`
    /// spelled out as the columns it stands for, and the columns of an
    /// `INSERT` that names none. A table's columns may lie in another order
    /// in the database than in the schema (a migration adds a column at the
    /// end on Postgres), so nothing may depend on that order.
    pub rewrites: Vec<(usize, usize, String)>,
}

impl Analysis {
    /// The statement with its rewrites made.
    pub fn rewritten(&self, text: &str) -> String {
        let mut rewrites = self.rewrites.clone();
        rewrites.sort_by_key(|(start, _, _)| *start);
        let mut out = String::new();
        let mut at = 0;
        for (start, end, replacement) in rewrites {
            if start < at || end > text.len() {
                continue;
            }
            out.push_str(&text[at..start]);
            out.push_str(&replacement);
            at = end;
        }
        out.push_str(&text[at..]);
        out
    }
}

/// `"source"."a", "source"."b"`: the columns of a source, spelled out.
fn spelled_out(source: &Source) -> String {
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    source
        .columns
        .iter()
        .map(|column| {
            if source.name.is_empty() {
                quote(&column.name)
            } else {
                format!("{}.{}", quote(&source.name), quote(&column.name))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why a statement could not be read, with the byte where the problem is.
#[derive(Clone, Debug)]
pub struct Problem {
    pub message: String,
    pub offset: usize,
    /// True when the statement is valid SQL that the compiler does not
    /// understand, rather than a mistake in it.
    pub unsupported: bool,
}

pub fn analyze(text: &str, catalog: &Catalog) -> Result<Analysis> {
    run(text, catalog, Vec::new())
}

/// Like [`analyze`], for a statement of a trigger: the catalog's relations
/// `new` and `old` are the row the trigger runs for, named without `FROM`.
pub fn analyze_in_trigger(text: &str, catalog: &Catalog) -> Result<Analysis> {
    let rows = catalog
        .relations
        .iter()
        .filter(|relation| relation.name == "new" || relation.name == "old")
        .map(|relation| Source {
            name: relation.name.clone(),
            columns: relation.columns.clone(),
        })
        .collect();
    run(text, catalog, vec![rows])
}

fn run(text: &str, catalog: &Catalog, scopes: Vec<Vec<Source>>) -> Result<Analysis> {
    let tokens = tokenize(text)?;
    let mut parser = Parser {
        tokens,
        position: 0,
        catalog,
        analysis: Analysis::default(),
        scopes,
        ctes: Vec::new(),
        unknown: HashMap::default(),
        last_sources: Vec::new(),
    };
    let columns = parser.statement()?;
    parser.eat_symbol(";");
    if !parser.at_end() {
        return Err(parser.problem("expected the end of the statement (one statement at a time)"));
    }
    if let Some((number, offset)) = parser
        .unknown
        .iter()
        .filter(|(number, _)| !parser.analysis.parameters.contains_key(number))
        .map(|(number, offset)| (*number, *offset))
        .min()
    {
        let _ = number;
        return Err(Problem {
            message: "the compiler cannot tell the type of this value: compare it with a \
                      column, or give its type with CAST(... AS INTEGER)"
                .to_string(),
            offset,
            unsupported: false,
        });
    }
    parser.analysis.columns = columns;
    Ok(parser.analysis)
}

// ----- Tokens -----------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    /// A name or keyword, lowercase; `quoted` when written in double quotes.
    Word {
        text: String,
        quoted: bool,
    },
    String,
    Integer,
    Float,
    /// `$3`
    Parameter(usize),
    Symbol(&'static str),
    End,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    offset: usize,
}

const SYMBOLS: [&str; 22] = [
    "||", "<=", ">=", "<>", "!=", "==", "::", "(", ")", ",", ".", ";", "*", "+", "-", "/", "%",
    "=", "<", ">", "~", "&",
];

fn tokenize(text: &str) -> Result<Vec<Token>> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut position = 0;
    let problem = |message: &str, offset: usize| Problem {
        message: message.to_string(),
        offset,
        unsupported: false,
    };
    while position < bytes.len() {
        let character = bytes[position];
        let start = position;
        if character.is_ascii_whitespace() {
            position += 1;
        } else if text[position..].starts_with("--") {
            while position < bytes.len() && bytes[position] != b'\n' {
                position += 1;
            }
        } else if text[position..].starts_with("/*") {
            match text[position + 2..].find("*/") {
                Some(end) => position += end + 4,
                None => return Err(problem("this comment is never closed", start)),
            }
        } else if character.is_ascii_alphabetic() || character == b'_' {
            while position < bytes.len()
                && (bytes[position].is_ascii_alphanumeric() || bytes[position] == b'_')
            {
                position += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Word {
                    text: text[start..position].to_ascii_lowercase(),
                    quoted: false,
                },
                offset: start,
            });
        } else if character == b'"' || character == b'\'' {
            let quote = character;
            position += 1;
            let mut value = String::new();
            loop {
                match bytes.get(position) {
                    None => return Err(problem("this quote is never closed", start)),
                    Some(&byte) if byte == quote => {
                        if bytes.get(position + 1) == Some(&quote) {
                            value.push(quote as char);
                            position += 2;
                        } else {
                            position += 1;
                            break;
                        }
                    }
                    Some(_) => {
                        let next = text[position..].chars().next().expect("a character");
                        value.push(next);
                        position += next.len_utf8();
                    }
                }
            }
            tokens.push(Token {
                kind: if quote == b'"' {
                    TokenKind::Word {
                        text: value,
                        quoted: true,
                    }
                } else {
                    TokenKind::String
                },
                offset: start,
            });
        } else if character.is_ascii_digit()
            || (character == b'.' && bytes.get(position + 1).is_some_and(u8::is_ascii_digit))
        {
            let mut float = false;
            while position < bytes.len() && bytes[position].is_ascii_digit() {
                position += 1;
            }
            if bytes.get(position) == Some(&b'.') {
                float = true;
                position += 1;
                while position < bytes.len() && bytes[position].is_ascii_digit() {
                    position += 1;
                }
            }
            if matches!(bytes.get(position), Some(b'e' | b'E')) {
                float = true;
                position += 1;
                if matches!(bytes.get(position), Some(b'+' | b'-')) {
                    position += 1;
                }
                while position < bytes.len() && bytes[position].is_ascii_digit() {
                    position += 1;
                }
            }
            tokens.push(Token {
                kind: if float {
                    TokenKind::Float
                } else {
                    TokenKind::Integer
                },
                offset: start,
            });
        } else if character == b'$' && bytes.get(position + 1).is_some_and(u8::is_ascii_digit) {
            position += 1;
            while position < bytes.len() && bytes[position].is_ascii_digit() {
                position += 1;
            }
            let number = text[start + 1..position].parse().unwrap_or(0);
            tokens.push(Token {
                kind: TokenKind::Parameter(number),
                offset: start,
            });
        } else if character == b'?' {
            return Err(problem(
                "put values into SQL with `{value}` interpolation, which the compiler binds \
                 as a parameter",
                start,
            ));
        } else if let Some(symbol) = SYMBOLS
            .iter()
            .find(|symbol| text[position..].starts_with(**symbol))
        {
            position += symbol.len();
            tokens.push(Token {
                kind: TokenKind::Symbol(symbol),
                offset: start,
            });
        } else {
            return Err(Problem {
                message: format!("unexpected `{}` in SQL", &text[start..start + 1]),
                offset: start,
                unsupported: true,
            });
        }
    }
    tokens.push(Token {
        kind: TokenKind::End,
        offset: text.len(),
    });
    Ok(tokens)
}

// ----- Types of expressions -------------------------------------------------------

/// What an expression gives.
#[derive(Clone, Debug, Default)]
struct Typed {
    /// None when unknown, or for the literal NULL.
    kind: Option<Kind>,
    optional: bool,
    /// The parameter it is, when it is one alone.
    parameter: Option<usize>,
    /// When it is a plain column, its name (for result columns).
    name: Option<String>,
    null: bool,
}

impl Typed {
    fn of(kind: Kind) -> Typed {
        Typed {
            kind: Some(kind),
            ..Typed::default()
        }
    }

    fn nullable(kind: Kind) -> Typed {
        Typed {
            kind: Some(kind),
            optional: true,
            ..Typed::default()
        }
    }
}

/// A source of columns in a `FROM` clause.
#[derive(Clone, Debug)]
struct Source {
    /// The alias, or the table's name, lowercase.
    name: String,
    columns: Vec<Column>,
}

struct Parser<'a> {
    tokens: Vec<Token>,
    position: usize,
    catalog: &'a Catalog,
    analysis: Analysis,
    /// The sources of each `SELECT` being read, innermost last.
    scopes: Vec<Vec<Source>>,
    /// The `WITH` queries in effect.
    ctes: Vec<Relation>,
    /// Parameters seen whose type is not known yet, with where.
    unknown: HashMap<usize, usize>,
    /// The sources of the `SELECT` just read, for its `ORDER BY`.
    last_sources: Vec<Source>,
}

type Result<T> = std::result::Result<T, Problem>;

const RESERVED: [&str; 34] = [
    "select",
    "from",
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "union",
    "intersect",
    "except",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "on",
    "using",
    "and",
    "or",
    "not",
    "as",
    "returning",
    "values",
    "set",
    "into",
    "when",
    "then",
    "else",
    "end",
    "outer",
    "window",
];

impl Parser<'_> {
    // ----- Token helpers -------------------------------------------------

    fn peek(&self) -> &Token {
        &self.tokens[self.position.min(self.tokens.len() - 1)]
    }

    fn peek_at(&self, offset: usize) -> &Token {
        &self.tokens[(self.position + offset).min(self.tokens.len() - 1)]
    }

    fn at_end(&self) -> bool {
        self.peek().kind == TokenKind::End
    }

    fn advance(&mut self) -> Token {
        let token = self.peek().clone();
        if !self.at_end() {
            self.position += 1;
        }
        token
    }

    fn problem(&self, message: &str) -> Problem {
        Problem {
            message: message.to_string(),
            offset: self.peek().offset,
            unsupported: false,
        }
    }

    fn unsupported(&self, message: &str) -> Problem {
        Problem {
            message: message.to_string(),
            offset: self.peek().offset,
            unsupported: true,
        }
    }

    /// Whether the next token is the keyword `word` (not in quotes).
    fn at_keyword(&self, word: &str) -> bool {
        self.keyword_at(0, word)
    }

    fn keyword_at(&self, offset: usize, word: &str) -> bool {
        matches!(&self.peek_at(offset).kind, TokenKind::Word { text, quoted: false } if text == word)
    }

    fn eat_keyword(&mut self, word: &str) -> bool {
        if self.at_keyword(word) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_keyword(&mut self, word: &str) -> Result<()> {
        if self.eat_keyword(word) {
            Ok(())
        } else {
            Err(self.problem(&format!("expected `{}`", word.to_uppercase())))
        }
    }

    fn at_symbol(&self, symbol: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Symbol(found) if *found == symbol)
    }

    fn eat_symbol(&mut self, symbol: &str) -> bool {
        if self.at_symbol(symbol) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_symbol(&mut self, symbol: &str) -> Result<()> {
        if self.eat_symbol(symbol) {
            Ok(())
        } else {
            Err(self.problem(&format!("expected `{symbol}`")))
        }
    }

    /// A name: a word that is not a reserved keyword, or any quoted word.
    fn name(&mut self, what: &str) -> Result<String> {
        match &self.peek().kind {
            TokenKind::Word { text, quoted } if *quoted || !RESERVED.contains(&text.as_str()) => {
                let text = text.clone();
                self.advance();
                Ok(text)
            }
            _ => Err(self.problem(&format!("expected {what}"))),
        }
    }

    fn at_name(&self) -> bool {
        matches!(&self.peek().kind, TokenKind::Word { text, quoted } if *quoted || !RESERVED.contains(&text.as_str()))
    }

    // ----- Statements ----------------------------------------------------

    /// A whole statement; its result's columns, if it gives rows.
    fn statement(&mut self) -> Result<Option<Vec<Column>>> {
        let saved = self.ctes.len();
        if self.eat_keyword("with") {
            if self.at_keyword("recursive") {
                return Err(self.unsupported("the compiler cannot read `WITH RECURSIVE` yet"));
            }
            loop {
                let name = self.name("a name for the `WITH` query")?;
                if self.at_symbol("(") {
                    return Err(
                        self.unsupported("name the columns of a `WITH` query inside it, with AS")
                    );
                }
                self.expect_keyword("as")?;
                self.expect_symbol("(")?;
                let columns = self.select()?;
                self.expect_symbol(")")?;
                self.ctes.push(Relation { name, columns });
                if !self.eat_symbol(",") {
                    break;
                }
            }
        }
        let result = if self.at_keyword("select") || self.at_symbol("(") {
            Some(self.select()?)
        } else if self.at_keyword("insert") {
            self.insert()?
        } else if self.at_keyword("update") {
            self.update()?
        } else if self.at_keyword("delete") {
            self.delete()?
        } else {
            let word = match &self.peek().kind {
                TokenKind::Word { text, .. } => text.to_uppercase(),
                _ => "this".to_string(),
            };
            return Err(self.unsupported(&format!(
                "the compiler can read SELECT, INSERT, UPDATE and DELETE statements, not {word}"
            )));
        };
        self.ctes.truncate(saved);
        Ok(result)
    }

    /// Records that the statement acts on `name`, a table, view or `WITH`
    /// query; returns its columns.
    fn relation(&mut self, name: &str, operation: Operation) -> Result<Vec<Column>> {
        if let Some(cte) = self.ctes.iter().rev().find(|cte| cte.name == name) {
            if operation != Operation::Read {
                return Err(self.problem("a `WITH` query cannot be changed"));
            }
            return Ok(cte.columns.clone());
        }
        match self.catalog.find(name) {
            Some(relation) => {
                let columns = relation.columns.clone();
                if !self
                    .analysis
                    .touches
                    .contains(&(name.to_string(), operation))
                {
                    self.analysis.touches.push((name.to_string(), operation));
                }
                Ok(columns)
            }
            None => Err(Problem {
                message: format!("the database has no table or view `{name}`"),
                offset: self.tokens[self.position.saturating_sub(1)].offset,
                unsupported: false,
            }),
        }
    }

    /// `SELECT ...`, with `UNION` and the like, `ORDER BY` and `LIMIT`.
    fn select(&mut self) -> Result<Vec<Column>> {
        let mut columns = self.select_core()?;
        while self.at_keyword("union") || self.at_keyword("intersect") || self.at_keyword("except")
        {
            let start = self.peek().offset;
            self.advance();
            self.eat_keyword("all");
            let other = self.select_core()?;
            if other.len() != columns.len() {
                return Err(Problem {
                    message: format!(
                        "the two sides give {} and {} columns",
                        columns.len(),
                        other.len()
                    ),
                    offset: start,
                    unsupported: false,
                });
            }
            for (column, other) in columns.iter_mut().zip(other) {
                column.optional |= other.optional;
                if column.kind != other.kind {
                    if matches!(
                        (column.kind, other.kind),
                        (Kind::Int, Kind::Float) | (Kind::Float, Kind::Int)
                    ) {
                        column.kind = Kind::Float;
                    } else {
                        return Err(Problem {
                            message: format!(
                                "column `{}` is {} on one side and {} on the other",
                                column.name,
                                column.kind.destrier(),
                                other.kind.destrier()
                            ),
                            offset: start,
                            unsupported: false,
                        });
                    }
                }
            }
        }
        // ORDER BY may name the result's columns.
        if self.at_keyword("order") {
            let sources = std::mem::take(&mut self.last_sources);
            self.scopes.push(sources);
            self.scopes.push(vec![Source {
                name: String::new(),
                columns: columns.clone(),
            }]);
            let result = self.order_by();
            self.scopes.pop();
            self.scopes.pop();
            result?;
        }
        self.limit()?;
        Ok(columns)
    }

    fn order_by(&mut self) -> Result<()> {
        self.expect_keyword("order")?;
        self.expect_keyword("by")?;
        loop {
            self.expression()?;
            if !self.eat_keyword("asc") {
                self.eat_keyword("desc");
            }
            if self.eat_keyword("nulls") && !self.eat_keyword("first") {
                self.expect_keyword("last")?;
            }
            if !self.eat_symbol(",") {
                return Ok(());
            }
        }
    }

    fn limit(&mut self) -> Result<()> {
        if self.eat_keyword("limit") {
            let count = self.expression()?;
            self.expect(&count, Kind::Int, false)?;
        }
        if self.eat_keyword("offset") {
            let skip = self.expression()?;
            self.expect(&skip, Kind::Int, false)?;
        }
        Ok(())
    }

    /// One `SELECT ... FROM ... WHERE ... GROUP BY ... HAVING ...`, or a
    /// parenthesized select.
    fn select_core(&mut self) -> Result<Vec<Column>> {
        if self.eat_symbol("(") {
            let columns = self.select()?;
            self.expect_symbol(")")?;
            return Ok(columns);
        }
        self.expect_keyword("select")?;
        if !self.eat_keyword("all") {
            self.eat_keyword("distinct");
        }
        // The result list comes before FROM but needs its sources: skip it,
        // read FROM, then come back.
        let list_start = self.position;
        self.skip_result_list()?;
        self.scopes.push(Vec::new());
        let result = self.select_rest(list_start);
        // ORDER BY may also name the columns of the tables read.
        self.last_sources = self.scopes.pop().unwrap_or_default();
        result
    }

    fn select_rest(&mut self, list_start: usize) -> Result<Vec<Column>> {
        if self.eat_keyword("from") {
            self.source_list()?;
        }
        let after_from = self.position;
        self.position = list_start;
        let columns = self.result_list()?;
        self.position = after_from;
        if self.eat_keyword("where") {
            let condition = self.expression()?;
            self.expect(&condition, Kind::Bool, true)?;
        }
        if self.eat_keyword("group") {
            self.expect_keyword("by")?;
            loop {
                self.expression()?;
                if !self.eat_symbol(",") {
                    break;
                }
            }
        }
        if self.eat_keyword("having") {
            let condition = self.expression()?;
            self.expect(&condition, Kind::Bool, true)?;
        }
        if self.at_keyword("window") {
            return Err(self.unsupported("the compiler cannot read WINDOW clauses yet"));
        }
        Ok(columns)
    }

    /// Moves past a result list, to `FROM` or what ends the select.
    fn skip_result_list(&mut self) -> Result<()> {
        let mut depth = 0usize;
        loop {
            let token = self.peek();
            match &token.kind {
                TokenKind::End => return Ok(()),
                TokenKind::Symbol("(") => depth += 1,
                TokenKind::Symbol(")") => {
                    if depth == 0 {
                        return Ok(());
                    }
                    depth -= 1;
                }
                TokenKind::Symbol(";") if depth == 0 => return Ok(()),
                TokenKind::Word {
                    text,
                    quoted: false,
                } if depth == 0
                    && matches!(
                        text.as_str(),
                        "from"
                            | "where"
                            | "group"
                            | "having"
                            | "order"
                            | "limit"
                            | "offset"
                            | "union"
                            | "intersect"
                            | "except"
                            | "window"
                    ) =>
                {
                    return Ok(());
                }
                _ => {}
            }
            self.advance();
        }
    }

    /// The columns of a result list (`*`, `t.*`, `expression AS name`).
    fn result_list(&mut self) -> Result<Vec<Column>> {
        let mut columns: Vec<Column> = Vec::new();
        loop {
            let start = self.peek().offset;
            if self.eat_symbol("*") {
                let sources: Vec<Source> = self.scopes.last().cloned().unwrap_or_default();
                if sources.is_empty() {
                    return Err(self.problem("`*` needs a FROM clause"));
                }
                let spelled: Vec<String> = sources.iter().map(spelled_out).collect();
                self.analysis
                    .rewrites
                    .push((start, start + 1, spelled.join(", ")));
                for source in sources {
                    columns.extend(source.columns);
                }
            } else if self.at_name()
                && matches!(self.peek_at(1).kind, TokenKind::Symbol("."))
                && matches!(self.peek_at(2).kind, TokenKind::Symbol("*"))
            {
                let name = self.name("a table")?;
                self.advance();
                self.advance();
                let source = self
                    .scopes
                    .last()
                    .and_then(|sources| sources.iter().find(|source| source.name == name))
                    .cloned()
                    .ok_or_else(|| Problem {
                        message: format!("no table `{name}` in the FROM clause"),
                        offset: start,
                        unsupported: false,
                    })?;
                let end = self.tokens[self.position - 1].offset + 1;
                self.analysis
                    .rewrites
                    .push((start, end, spelled_out(&source)));
                columns.extend(source.columns);
            } else {
                let typed = self.expression()?;
                let alias = if self.eat_keyword("as") || self.at_name() {
                    Some(self.name("a column name")?)
                } else {
                    None
                };
                let name = alias.or(typed.name.clone()).ok_or_else(|| Problem {
                    message: "name this column with AS, so that it can be a field: `... AS total`"
                        .to_string(),
                    offset: start,
                    unsupported: false,
                })?;
                let kind = match typed.kind {
                    Some(kind) => kind,
                    None if typed.parameter.is_some() => {
                        return Err(Problem {
                            message: "give this value's type with CAST(... AS INTEGER)".to_string(),
                            offset: start,
                            unsupported: false,
                        });
                    }
                    None => {
                        return Err(Problem {
                            message: format!(
                                "the compiler cannot tell the type of column `{name}`: give it \
                                 with CAST(... AS INTEGER), REAL, TEXT or BOOLEAN"
                            ),
                            offset: start,
                            unsupported: false,
                        });
                    }
                };
                columns.push(Column {
                    name,
                    kind,
                    optional: typed.optional || typed.null,
                });
            }
            if !self.eat_symbol(",") {
                break;
            }
        }
        Ok(columns)
    }

    /// `FROM a [AS x] JOIN b ON ...`, adding each source to the innermost
    /// scope.
    fn source_list(&mut self) -> Result<()> {
        self.source_item(false)?;
        loop {
            if self.eat_symbol(",") {
                self.source_item(false)?;
                continue;
            }
            let natural = self.eat_keyword("natural");
            let mut outer = false;
            if self.eat_keyword("left") || self.eat_keyword("full") {
                outer = true;
                self.eat_keyword("outer");
            } else if self.eat_keyword("right") {
                // The earlier sources may be missing.
                self.eat_keyword("outer");
                if let Some(sources) = self.scopes.last_mut() {
                    for source in sources.iter_mut() {
                        for column in &mut source.columns {
                            column.optional = true;
                        }
                    }
                }
            } else if !self.eat_keyword("inner") {
                self.eat_keyword("cross");
            }
            if !self.eat_keyword("join") {
                if natural {
                    return Err(self.problem("expected `JOIN`"));
                }
                return Ok(());
            }
            self.source_item(outer)?;
            if self.eat_keyword("on") {
                let condition = self.expression()?;
                self.expect(&condition, Kind::Bool, true)?;
            } else if self.eat_keyword("using") {
                self.expect_symbol("(")?;
                loop {
                    self.name("a column name")?;
                    if !self.eat_symbol(",") {
                        break;
                    }
                }
                self.expect_symbol(")")?;
            }
        }
    }

    fn source_item(&mut self, optional: bool) -> Result<()> {
        let (default_name, mut columns) = if self.eat_symbol("(") {
            let columns = if self.at_keyword("select") || self.at_symbol("(") {
                // A subquery sees the enclosing scopes, not this one.
                let saved = self.scopes.pop().unwrap_or_default();
                let columns = self.select();
                self.scopes.push(saved);
                columns?
            } else {
                return Err(self.unsupported("the compiler cannot read this FROM item"));
            };
            self.expect_symbol(")")?;
            (None, columns)
        } else {
            let name = self.name("a table name")?;
            if self.at_symbol("(") {
                return Err(self.unsupported("the compiler cannot read table functions yet"));
            }
            let columns = self.relation(&name, Operation::Read)?;
            (Some(name), columns)
        };
        self.eat_keyword("as");
        let alias = if self.at_name() {
            Some(self.name("an alias")?)
        } else {
            None
        };
        let name = alias
            .or(default_name)
            .ok_or_else(|| self.problem("name this subquery: `(...) AS x`"))?;
        if optional {
            for column in &mut columns {
                column.optional = true;
            }
        }
        if let Some(sources) = self.scopes.last_mut() {
            sources.push(Source { name, columns });
        }
        Ok(())
    }

    /// `INSERT INTO table (columns) VALUES (...), (...)` or `... SELECT`.
    fn insert(&mut self) -> Result<Option<Vec<Column>>> {
        self.expect_keyword("insert")?;
        if self.eat_keyword("or") {
            self.name("a conflict action")?;
        }
        self.expect_keyword("into")?;
        let table = self.name("a table name")?;
        let all = self.relation(&table, Operation::Insert)?;
        let mut targets: Vec<Column> = Vec::new();
        if self.eat_symbol("(") {
            loop {
                let name = self.name("a column name")?;
                let column = all
                    .iter()
                    .find(|column| column.name == name)
                    .cloned()
                    .ok_or_else(|| Problem {
                        message: format!("table `{table}` has no column `{name}`"),
                        offset: self.tokens[self.position - 1].offset,
                        unsupported: false,
                    })?;
                targets.push(column);
                if !self.eat_symbol(",") {
                    break;
                }
            }
            self.expect_symbol(")")?;
        } else {
            targets = all.clone();
            if !self.at_keyword("default") {
                // The columns named, in the schema's order.
                let at = self.peek().offset;
                let names: Vec<String> = all
                    .iter()
                    .map(|column| format!("\"{}\"", column.name.replace('"', "\"\"")))
                    .collect();
                self.analysis
                    .rewrites
                    .push((at, at, format!("({}) ", names.join(", "))));
            }
        }
        if self.eat_keyword("default") {
            self.expect_keyword("values")?;
        } else if self.eat_keyword("values") {
            self.scopes.push(Vec::new());
            loop {
                self.expect_symbol("(")?;
                let mut index = 0;
                loop {
                    let start = self.peek().offset;
                    let value = self.expression()?;
                    let Some(column) = targets.get(index) else {
                        return Err(Problem {
                            message: format!("more values than the {} columns", targets.len()),
                            offset: start,
                            unsupported: false,
                        });
                    };
                    let column = column.clone();
                    self.expect(&value, column.kind, column.optional)?;
                    index += 1;
                    if !self.eat_symbol(",") {
                        break;
                    }
                }
                self.expect_symbol(")")?;
                if !self.eat_symbol(",") {
                    break;
                }
            }
            self.scopes.pop();
        } else {
            let columns = self.select()?;
            if columns.len() != targets.len() {
                return Err(self.problem("the select gives a different number of columns"));
            }
        }
        if self.eat_keyword("on") {
            self.expect_keyword("conflict")?;
            if self.eat_symbol("(") {
                loop {
                    self.name("a column name")?;
                    if !self.eat_symbol(",") {
                        break;
                    }
                }
                self.expect_symbol(")")?;
            }
            self.expect_keyword("do")?;
            if !self.eat_keyword("nothing") {
                self.expect_keyword("update")?;
                self.relation(&table, Operation::Update)?;
                let mut excluded = all.clone();
                for column in &mut excluded {
                    column.optional = column.optional && true;
                }
                self.scopes.push(vec![
                    Source {
                        name: table.clone(),
                        columns: all.clone(),
                    },
                    Source {
                        name: "excluded".to_string(),
                        columns: excluded,
                    },
                ]);
                let result = self.assignments(&table, &all);
                self.scopes.pop();
                result?;
            }
        }
        self.returning(&table, all)
    }

    /// `SET column = value, ...` then an optional `WHERE`.
    fn assignments(&mut self, table: &str, all: &[Column]) -> Result<()> {
        self.expect_keyword("set")?;
        loop {
            let start = self.peek().offset;
            let name = self.name("a column name")?;
            let column = all
                .iter()
                .find(|column| column.name == name)
                .cloned()
                .ok_or_else(|| Problem {
                    message: format!("table `{table}` has no column `{name}`"),
                    offset: start,
                    unsupported: false,
                })?;
            self.expect_symbol("=")?;
            let value = self.expression()?;
            self.expect(&value, column.kind, column.optional)?;
            if !self.eat_symbol(",") {
                break;
            }
        }
        if self.eat_keyword("where") {
            let condition = self.expression()?;
            self.expect(&condition, Kind::Bool, true)?;
        }
        Ok(())
    }

    fn update(&mut self) -> Result<Option<Vec<Column>>> {
        self.expect_keyword("update")?;
        let table = self.name("a table name")?;
        let all = self.relation(&table, Operation::Update)?;
        self.eat_keyword("as");
        let alias = if self.at_name() && !self.at_keyword("set") {
            self.name("an alias")?
        } else {
            table.clone()
        };
        self.scopes.push(vec![Source {
            name: alias,
            columns: all.clone(),
        }]);
        // `UPDATE ... SET ... FROM other WHERE ...`: read FROM first.
        let set_start = self.position;
        let mut depth = 0usize;
        while !self.at_end() {
            match &self.peek().kind {
                TokenKind::Symbol("(") => depth += 1,
                TokenKind::Symbol(")") => depth = depth.saturating_sub(1),
                TokenKind::Word {
                    text,
                    quoted: false,
                } if depth == 0 && matches!(text.as_str(), "from" | "where" | "returning") => {
                    break;
                }
                _ => {}
            }
            self.advance();
        }
        let result = (|| {
            if self.eat_keyword("from") {
                self.source_list()?;
            }
            let after = self.position;
            self.position = set_start;
            self.assignments_until_from(&table, &all)?;
            self.position = after;
            if self.eat_keyword("where") {
                let condition = self.expression()?;
                self.expect(&condition, Kind::Bool, true)?;
            }
            Ok(())
        })();
        self.scopes.pop();
        result?;
        self.returning(&table, all)
    }

    fn assignments_until_from(&mut self, table: &str, all: &[Column]) -> Result<()> {
        self.expect_keyword("set")?;
        loop {
            let start = self.peek().offset;
            let name = self.name("a column name")?;
            let column = all
                .iter()
                .find(|column| column.name == name)
                .cloned()
                .ok_or_else(|| Problem {
                    message: format!("table `{table}` has no column `{name}`"),
                    offset: start,
                    unsupported: false,
                })?;
            self.expect_symbol("=")?;
            let value = self.expression()?;
            self.expect(&value, column.kind, column.optional)?;
            if !self.eat_symbol(",") {
                return Ok(());
            }
        }
    }

    fn delete(&mut self) -> Result<Option<Vec<Column>>> {
        self.expect_keyword("delete")?;
        self.expect_keyword("from")?;
        let table = self.name("a table name")?;
        let all = self.relation(&table, Operation::Delete)?;
        self.eat_keyword("as");
        let alias = if self.at_name() {
            self.name("an alias")?
        } else {
            table.clone()
        };
        self.scopes.push(vec![Source {
            name: alias,
            columns: all.clone(),
        }]);
        let result = (|| {
            if self.eat_keyword("where") {
                let condition = self.expression()?;
                self.expect(&condition, Kind::Bool, true)?;
            }
            Ok(())
        })();
        self.scopes.pop();
        result?;
        self.returning(&table, all)
    }

    fn returning(&mut self, table: &str, all: Vec<Column>) -> Result<Option<Vec<Column>>> {
        if !self.eat_keyword("returning") {
            return Ok(None);
        }
        self.scopes.push(vec![Source {
            name: table.to_string(),
            columns: all,
        }]);
        let columns = self.result_list();
        self.scopes.pop();
        Ok(Some(columns?))
    }

    // ----- Expressions ---------------------------------------------------

    /// Requires `typed` to be of `kind`; a parameter becomes that kind.
    fn expect(&mut self, typed: &Typed, kind: Kind, optional: bool) -> Result<()> {
        if let Some(number) = typed.parameter {
            self.parameter_kind(number, kind, optional);
        }
        Ok(())
    }

    fn parameter_kind(&mut self, number: usize, kind: Kind, optional: bool) {
        let entry = self
            .analysis
            .parameters
            .entry(number)
            .or_insert((kind, optional));
        // Used in several places: it may be none only if all allow it.
        entry.1 &= optional;
    }

    /// Two sides of a comparison or an operator: a parameter takes the
    /// other side's type.
    fn unify(&mut self, left: &Typed, right: &Typed) {
        match (left.parameter, right.parameter) {
            (Some(number), _) if right.kind.is_some() => {
                self.parameter_kind(number, right.kind.expect("known"), false)
            }
            (_, Some(number)) if left.kind.is_some() => {
                self.parameter_kind(number, left.kind.expect("known"), false)
            }
            _ => {}
        }
    }

    fn expression(&mut self) -> Result<Typed> {
        self.or()
    }

    fn or(&mut self) -> Result<Typed> {
        let mut left = self.and()?;
        while self.eat_keyword("or") {
            let right = self.and()?;
            self.expect(&left, Kind::Bool, true)?;
            self.expect(&right, Kind::Bool, true)?;
            left = Typed {
                optional: left.optional || right.optional,
                ..Typed::of(Kind::Bool)
            };
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Typed> {
        let mut left = self.not()?;
        while self.eat_keyword("and") {
            let right = self.not()?;
            self.expect(&left, Kind::Bool, true)?;
            self.expect(&right, Kind::Bool, true)?;
            left = Typed {
                optional: left.optional || right.optional,
                ..Typed::of(Kind::Bool)
            };
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<Typed> {
        if self.eat_keyword("not") {
            let operand = self.not()?;
            self.expect(&operand, Kind::Bool, true)?;
            return Ok(Typed {
                optional: operand.optional,
                ..Typed::of(Kind::Bool)
            });
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Result<Typed> {
        let left = self.concatenation()?;
        let bool_result = |optional: bool| Typed {
            optional,
            ..Typed::of(Kind::Bool)
        };
        if self.eat_keyword("is") {
            let negated = self.eat_keyword("not");
            let _ = negated;
            if self.eat_keyword("null") || self.eat_keyword("true") || self.eat_keyword("false") {
                return Ok(Typed::of(Kind::Bool));
            }
            if self.eat_keyword("distinct") {
                self.expect_keyword("from")?;
            }
            let right = self.concatenation()?;
            self.unify(&left, &right);
            return Ok(Typed::of(Kind::Bool));
        }
        if self.eat_keyword("isnull") || self.eat_keyword("notnull") {
            return Ok(Typed::of(Kind::Bool));
        }
        let negated = self.at_keyword("not")
            && (self.keyword_at(1, "in")
                || self.keyword_at(1, "between")
                || self.keyword_at(1, "like")
                || self.keyword_at(1, "ilike")
                || self.keyword_at(1, "glob"));
        if negated {
            self.advance();
        }
        if self.eat_keyword("in") {
            self.expect_symbol("(")?;
            if self.at_keyword("select") || self.at_keyword("with") {
                let saved = self.ctes.len();
                let columns = self.subquery_select()?;
                self.ctes.truncate(saved);
                if columns.len() != 1 {
                    return Err(self.problem("the subquery must give one column"));
                }
                if let Some(number) = left.parameter {
                    self.parameter_kind(number, columns[0].kind, false);
                }
            } else {
                loop {
                    let item = self.expression()?;
                    self.unify(&left, &item);
                    if !self.eat_symbol(",") {
                        break;
                    }
                }
            }
            self.expect_symbol(")")?;
            return Ok(bool_result(left.optional));
        }
        if self.eat_keyword("between") {
            let low = self.concatenation()?;
            self.expect_keyword("and")?;
            let high = self.concatenation()?;
            self.unify(&left, &low);
            self.unify(&left, &high);
            return Ok(bool_result(left.optional));
        }
        if self.eat_keyword("like") || self.eat_keyword("ilike") || self.eat_keyword("glob") {
            let pattern = self.concatenation()?;
            self.expect(&left, Kind::String, false)?;
            self.expect(&pattern, Kind::String, false)?;
            if self.eat_keyword("escape") {
                let escape = self.concatenation()?;
                self.expect(&escape, Kind::String, false)?;
            }
            return Ok(bool_result(left.optional || pattern.optional));
        }
        let operator = match &self.peek().kind {
            TokenKind::Symbol(symbol @ ("=" | "==" | "!=" | "<>" | "<" | "<=" | ">" | ">=")) => {
                Some(*symbol)
            }
            _ => None,
        };
        if operator.is_some() {
            self.advance();
            let right = self.concatenation()?;
            self.unify(&left, &right);
            return Ok(bool_result(left.optional || right.optional));
        }
        Ok(left)
    }

    /// A select inside an expression, which sees the enclosing scopes.
    fn subquery_select(&mut self) -> Result<Vec<Column>> {
        if self.at_keyword("with") {
            self.advance();
            loop {
                let name = self.name("a name for the `WITH` query")?;
                self.expect_keyword("as")?;
                self.expect_symbol("(")?;
                let columns = self.select()?;
                self.expect_symbol(")")?;
                self.ctes.push(Relation { name, columns });
                if !self.eat_symbol(",") {
                    break;
                }
            }
        }
        self.select()
    }

    fn concatenation(&mut self) -> Result<Typed> {
        let mut left = self.additive()?;
        while self.eat_symbol("||") {
            let right = self.additive()?;
            self.expect(&left, Kind::String, false)?;
            self.expect(&right, Kind::String, false)?;
            left = Typed {
                optional: left.optional || right.optional,
                ..Typed::of(Kind::String)
            };
        }
        Ok(left)
    }

    fn arithmetic(&mut self, left: Typed, right: Typed) -> Typed {
        self.unify(&left, &right);
        let kind = match (left.kind, right.kind) {
            (Some(Kind::Float), _) | (_, Some(Kind::Float)) => Some(Kind::Float),
            (Some(Kind::Int), Some(Kind::Int)) => Some(Kind::Int),
            (Some(kind), None) | (None, Some(kind)) => Some(kind),
            _ => None,
        };
        Typed {
            kind,
            optional: left.optional || right.optional || left.null || right.null,
            ..Typed::default()
        }
    }

    fn additive(&mut self) -> Result<Typed> {
        let mut left = self.multiplicative()?;
        while self.at_symbol("+") || self.at_symbol("-") {
            self.advance();
            let right = self.multiplicative()?;
            left = self.arithmetic(left, right);
        }
        Ok(left)
    }

    fn multiplicative(&mut self) -> Result<Typed> {
        let mut left = self.unary()?;
        while self.at_symbol("*") || self.at_symbol("/") || self.at_symbol("%") {
            self.advance();
            let right = self.unary()?;
            left = self.arithmetic(left, right);
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Typed> {
        if self.eat_symbol("-") || self.eat_symbol("+") {
            let operand = self.unary()?;
            return Ok(Typed {
                parameter: None,
                name: None,
                ..operand
            });
        }
        let mut value = self.primary()?;
        while self.eat_symbol("::") {
            let kind = self.type_name()?;
            if let Some(number) = value.parameter {
                self.parameter_kind(number, kind, true);
            }
            value = Typed {
                kind: Some(kind),
                optional: value.optional || value.null,
                name: value.name,
                ..Typed::default()
            };
        }
        Ok(value)
    }

    /// A type in `CAST(x AS type)` or `x::type`.
    fn type_name(&mut self) -> Result<Kind> {
        let start = self.peek().offset;
        let word = match &self.peek().kind {
            TokenKind::Word { text, .. } => text.clone(),
            _ => return Err(self.problem("expected a type")),
        };
        self.advance();
        let kind = match word.as_str() {
            "integer" | "int" | "bigint" | "smallint" | "int2" | "int4" | "int8" => Kind::Int,
            "real" | "float" | "float4" | "float8" | "numeric" | "decimal" => Kind::Float,
            "double" => {
                self.eat_keyword("precision");
                Kind::Float
            }
            "text" | "varchar" | "char" | "character" | "string" => Kind::String,
            "boolean" | "bool" => Kind::Bool,
            "date" => Kind::Date,
            "uuid" => Kind::Uuid,
            "timestamptz" | "datetime" => Kind::Instant,
            "timestamp" => {
                // `TIMESTAMP WITH TIME ZONE`, `TIMESTAMP WITHOUT TIME ZONE`
                if self.eat_keyword("with") || self.eat_keyword("without") {
                    self.expect_keyword("time")?;
                    self.expect_keyword("zone")?;
                }
                Kind::Instant
            }
            _ => {
                return Err(Problem {
                    message: format!(
                        "the compiler knows the types INTEGER, REAL, TEXT, BOOLEAN, DATE and TIMESTAMP, not `{}`",
                        word.to_uppercase()
                    ),
                    offset: start,
                    unsupported: false,
                });
            }
        };
        // `VARCHAR(20)`, `NUMERIC(10, 2)`
        if self.eat_symbol("(") {
            while !self.at_symbol(")") && !self.at_end() {
                self.advance();
            }
            self.expect_symbol(")")?;
        }
        Ok(kind)
    }

    fn primary(&mut self) -> Result<Typed> {
        let token = self.peek().clone();
        match &token.kind {
            TokenKind::Integer => {
                self.advance();
                Ok(Typed::of(Kind::Int))
            }
            TokenKind::Float => {
                self.advance();
                Ok(Typed::of(Kind::Float))
            }
            TokenKind::String => {
                self.advance();
                Ok(Typed::of(Kind::String))
            }
            TokenKind::Parameter(number) => {
                self.advance();
                self.unknown.entry(*number).or_insert(token.offset);
                Ok(Typed {
                    parameter: Some(*number),
                    ..Typed::default()
                })
            }
            TokenKind::Symbol("(") => {
                self.advance();
                if self.at_keyword("select") || self.at_keyword("with") {
                    let saved = self.ctes.len();
                    let columns = self.subquery_select()?;
                    self.ctes.truncate(saved);
                    self.expect_symbol(")")?;
                    let [column] = columns.as_slice() else {
                        return Err(Problem {
                            message: "a subquery used as a value must give one column".to_string(),
                            offset: token.offset,
                            unsupported: false,
                        });
                    };
                    // No row gives none.
                    return Ok(Typed {
                        kind: Some(column.kind),
                        optional: true,
                        name: Some(column.name.clone()),
                        ..Typed::default()
                    });
                }
                let inner = self.expression()?;
                if self.at_symbol(",") {
                    return Err(self.unsupported("the compiler cannot read row values yet"));
                }
                self.expect_symbol(")")?;
                Ok(inner)
            }
            TokenKind::Word {
                text,
                quoted: false,
            } => {
                let text = text.clone();
                match text.as_str() {
                    "null" => {
                        self.advance();
                        Ok(Typed {
                            null: true,
                            optional: true,
                            ..Typed::default()
                        })
                    }
                    "true" | "false" => {
                        self.advance();
                        Ok(Typed::of(Kind::Bool))
                    }
                    "exists" => {
                        self.advance();
                        self.expect_symbol("(")?;
                        let saved = self.ctes.len();
                        self.subquery_select()?;
                        self.ctes.truncate(saved);
                        self.expect_symbol(")")?;
                        Ok(Typed::of(Kind::Bool))
                    }
                    "cast" => {
                        self.advance();
                        self.expect_symbol("(")?;
                        let value = self.expression()?;
                        self.expect_keyword("as")?;
                        let kind = self.type_name()?;
                        self.expect_symbol(")")?;
                        if let Some(number) = value.parameter {
                            self.parameter_kind(number, kind, true);
                        }
                        Ok(Typed {
                            kind: Some(kind),
                            optional: value.optional || value.null,
                            name: value.name,
                            ..Typed::default()
                        })
                    }
                    "case" => self.case(),
                    "current_date" => {
                        self.advance();
                        Ok(Typed::of(Kind::Date))
                    }
                    "current_timestamp" => {
                        self.advance();
                        Ok(Typed::of(Kind::Instant))
                    }
                    "current_time" => {
                        self.advance();
                        Ok(Typed::of(Kind::String))
                    }
                    _ => self.name_or_call(),
                }
            }
            TokenKind::Word { quoted: true, .. } => self.name_or_call(),
            _ => Err(self.problem("expected a value")),
        }
    }

    fn case(&mut self) -> Result<Typed> {
        self.advance();
        let subject = if self.at_keyword("when") {
            None
        } else {
            Some(self.expression()?)
        };
        let mut result: Option<Typed> = None;
        let mut optional = false;
        while self.eat_keyword("when") {
            let condition = self.expression()?;
            match &subject {
                Some(subject) => self.unify(subject, &condition),
                None => self.expect(&condition, Kind::Bool, true)?,
            }
            self.expect_keyword("then")?;
            let value = self.expression()?;
            optional |= value.optional || value.null;
            result = Some(self.merge(result, value));
        }
        if self.eat_keyword("else") {
            let value = self.expression()?;
            optional |= value.optional || value.null;
            result = Some(self.merge(result, value));
        } else {
            optional = true;
        }
        self.expect_keyword("end")?;
        let result = result.ok_or_else(|| self.problem("expected `WHEN`"))?;
        Ok(Typed {
            kind: result.kind,
            optional,
            ..Typed::default()
        })
    }

    /// The type of two values that may be either one.
    fn merge(&mut self, earlier: Option<Typed>, value: Typed) -> Typed {
        match earlier {
            None => value,
            Some(earlier) => {
                self.unify(&earlier, &value);
                let kind = match (earlier.kind, value.kind) {
                    (Some(Kind::Int), Some(Kind::Float)) | (Some(Kind::Float), Some(Kind::Int)) => {
                        Some(Kind::Float)
                    }
                    (Some(kind), _) | (None, Some(kind)) => Some(kind),
                    _ => None,
                };
                Typed {
                    kind,
                    optional: earlier.optional || value.optional,
                    ..Typed::default()
                }
            }
        }
    }

    /// A column (`name`, `table.name`) or a function call.
    fn name_or_call(&mut self) -> Result<Typed> {
        let start = self.peek().offset;
        let first = match &self.advance().kind {
            TokenKind::Word { text, .. } => text.clone(),
            _ => unreachable!("called on a word"),
        };
        if self.at_symbol("(") {
            return self.call(&first, start);
        }
        if self.eat_symbol(".") {
            let column = self.name("a column name")?;
            return self.column(Some(&first), &column, start);
        }
        self.column(None, &first, start)
    }

    fn column(&mut self, table: Option<&str>, name: &str, start: usize) -> Result<Typed> {
        for scope in self.scopes.iter().rev() {
            let mut found: Option<&Column> = None;
            for source in scope {
                if table.is_some_and(|table| table != source.name) {
                    continue;
                }
                if let Some(column) = source.columns.iter().find(|column| column.name == name) {
                    if found.is_some() && table.is_none() {
                        return Err(Problem {
                            message: format!(
                                "more than one table has a column `{name}`: write which, as \
                                 `table.{name}`"
                            ),
                            offset: start,
                            unsupported: false,
                        });
                    }
                    found = Some(column);
                }
            }
            if let Some(column) = found {
                return Ok(Typed {
                    kind: Some(column.kind),
                    optional: column.optional,
                    name: Some(name.to_string()),
                    ..Typed::default()
                });
            }
        }
        Err(Problem {
            message: match table {
                Some(table) => format!("no column `{table}.{name}` here"),
                None => format!("no column `{name}` here"),
            },
            offset: start,
            unsupported: false,
        })
    }

    fn call(&mut self, function: &str, start: usize) -> Result<Typed> {
        self.expect_symbol("(")?;
        let mut arguments = Vec::new();
        let mut star = false;
        if self.eat_symbol("*") {
            star = true;
        } else if !self.at_symbol(")") {
            self.eat_keyword("distinct");
            loop {
                arguments.push(self.expression()?);
                if !self.eat_symbol(",") {
                    break;
                }
            }
        }
        self.expect_symbol(")")?;
        if self.at_keyword("over") || self.at_keyword("filter") {
            return Err(self.unsupported("the compiler cannot read window functions yet"));
        }
        let first = arguments.first().cloned().unwrap_or_default();
        let any_optional = arguments
            .iter()
            .any(|argument| argument.optional || argument.null);
        let typed = match function {
            "count" => Typed::of(Kind::Int),
            "now" => Typed::of(Kind::Instant),
            // SQLite's: `date('now')`, `datetime(created, '+1 day')`.
            "date" => Typed {
                optional: true,
                ..Typed::of(Kind::Date)
            },
            "datetime" => Typed {
                optional: true,
                ..Typed::of(Kind::Instant)
            },
            "sum" | "total" => Typed {
                kind: first.kind.or(Some(Kind::Float)),
                optional: function == "sum",
                ..Typed::default()
            },
            "avg" => Typed::nullable(Kind::Float),
            "min" | "max" if arguments.len() == 1 => Typed {
                kind: first.kind,
                optional: true,
                ..Typed::default()
            },
            "min" | "max" | "greatest" | "least" => {
                let mut result: Option<Typed> = None;
                for argument in arguments.clone() {
                    result = Some(self.merge(result, argument));
                }
                Typed {
                    optional: any_optional,
                    ..result.unwrap_or_default()
                }
            }
            "coalesce" | "ifnull" => {
                let mut result: Option<Typed> = None;
                for argument in arguments.clone() {
                    result = Some(self.merge(result, argument));
                }
                Typed {
                    optional: arguments
                        .iter()
                        .all(|argument| argument.optional || argument.null),
                    ..result.unwrap_or_default()
                }
            }
            "nullif" => Typed {
                optional: true,
                ..first.clone()
            },
            "lower" | "upper" | "trim" | "ltrim" | "rtrim" | "substr" | "substring" | "replace"
            | "concat" | "printf" | "format" | "quote" | "hex" | "lpad" | "rpad" | "left"
            | "right" | "reverse" | "repeat" | "initcap" | "string_agg" | "group_concat" => Typed {
                optional: any_optional,
                ..Typed::of(Kind::String)
            },
            "length" | "char_length" | "octet_length" | "instr" | "strpos" | "unicode"
            | "random" | "sign" | "position" => Typed {
                optional: any_optional,
                ..Typed::of(Kind::Int)
            },
            "abs" => Typed {
                kind: first.kind,
                optional: first.optional,
                ..Typed::default()
            },
            "round" | "ceil" | "ceiling" | "floor" | "sqrt" | "power" | "pow" | "exp" | "ln"
            | "log" => Typed {
                optional: any_optional,
                ..Typed::of(Kind::Float)
            },
            _ => {
                return Err(Problem {
                    message: format!(
                        "the compiler does not know the function `{function}`: give its result's \
                         type with CAST({function}(...) AS INTEGER), REAL, TEXT or BOOLEAN"
                    ),
                    offset: start,
                    unsupported: false,
                })
                .or_else(|problem: Problem| {
                    // Inside CAST the type is given: let it through.
                    if self.at_keyword("as") {
                        Ok(Typed::default())
                    } else {
                        Err(problem)
                    }
                });
            }
        };
        let _ = star;
        Ok(typed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        let column = |name: &str, kind: Kind, optional: bool| Column {
            name: name.to_string(),
            kind,
            optional,
        };
        Catalog {
            relations: vec![
                Relation {
                    name: "user".to_string(),
                    columns: vec![
                        column("id", Kind::Int, false),
                        column("name", Kind::String, false),
                        column("age", Kind::Int, true),
                    ],
                },
                Relation {
                    name: "order".to_string(),
                    columns: vec![
                        column("id", Kind::Int, false),
                        column("user_id", Kind::Int, false),
                        column("total", Kind::Float, false),
                    ],
                },
            ],
        }
    }

    #[test]
    fn select_columns_and_parameters() {
        let analysis = analyze(
            "SELECT u.name, count(*) AS orders FROM \"user\" u JOIN \"order\" o ON o.user_id = u.id WHERE u.age > $1 GROUP BY u.name",
            &catalog(),
        )
        .unwrap();
        let columns = analysis.columns.unwrap();
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].name, "name");
        assert_eq!(columns[1].kind, Kind::Int);
        assert_eq!(analysis.parameters[&1], (Kind::Int, false));
        assert!(
            analysis
                .touches
                .contains(&("order".to_string(), Operation::Read))
        );
    }

    #[test]
    fn insert_returning() {
        let analysis = analyze(
            "INSERT INTO \"user\" (name, age) VALUES ($1, $2) RETURNING id",
            &catalog(),
        )
        .unwrap();
        assert_eq!(analysis.parameters[&2], (Kind::Int, true));
        assert_eq!(analysis.columns.unwrap()[0].name, "id");
        assert_eq!(
            analysis.touches,
            vec![("user".to_string(), Operation::Insert)]
        );
    }

    #[test]
    fn unknown_things_are_reported() {
        assert!(analyze("SELECT nope FROM \"user\"", &catalog()).is_err());
        assert!(analyze("SELECT * FROM missing", &catalog()).is_err());
        assert!(analyze("SELECT $1 AS x", &catalog()).is_err());
        assert!(analyze("VACUUM", &catalog()).unwrap_err().unsupported);
    }

    #[test]
    fn left_join_makes_columns_optional() {
        let analysis = analyze(
            "SELECT u.name, o.total FROM \"user\" u LEFT JOIN \"order\" o ON o.user_id = u.id",
            &catalog(),
        )
        .unwrap();
        let columns = analysis.columns.unwrap();
        assert!(!columns[0].optional);
        assert!(columns[1].optional);
    }
}
