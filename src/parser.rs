//! Turns tokens into a syntax tree.
//!
//! A hand-written recursive descent parser. Errors are collected rather than
//! returned at the first problem: when a statement fails to parse, the parser
//! records the error, skips to the end of that statement, and carries on.
//!
//! Operator precedence, from loosest to tightest:
//!
//! | Level          | Operators                          | Grouping        |
//! |----------------|------------------------------------|-----------------|
//! | choose         | `value ? a : b`                    | right           |
//! | or             | `||`                               | left            |
//! | and            | `&&`                               | left            |
//! | comparison     | `== != < <= > >=`, `is Pattern`    | not chainable   |
//! | default        | `??`                               | right           |
//! | range          | `..`, `..=`                        | not chainable   |
//! | bit or         | `\|`                               | left            |
//! | bit xor        | `^`                                | left            |
//! | bit and        | `&`                                | left            |
//! | shift          | `<< >>`                            | left            |
//! | additive       | `+ -`                              | left            |
//! | multiplicative | `* / %`                            | left            |
//! | unary          | `-x`, `!x`                         | prefix          |
//! | postfix        | calls, `.field`, `[index]`, `x?`   | left            |
//!
//! This is the familiar C order, with `??` placed just above the comparisons
//! (as in Swift and Kotlin) so that `age ?? 0 > 18` means `(age ?? 0) > 18`.

use crate::diagnostic::Diagnostic;
use crate::lexer::{self, StringPiece, Token, TokenKind};
use crate::source::Span;
use crate::stable::HashMap;
use crate::syntax::*;
use std::sync::Arc;

/// Stop after this many errors: past this point they are mostly noise.
const MAXIMUM_ERRORS: usize = 50;

/// Lexes and parses a whole program.
pub fn parse_program(text: &str) -> (Program, Vec<Diagnostic>) {
    parse_program_at(text, 0)
}

/// Like [`parse_program`], with every span moved `base` bytes forward: the
/// module loader gives each file its own range of positions.
pub fn parse_program_at(text: &str, base: usize) -> (Program, Vec<Diagnostic>) {
    parse_tokens_at(lexer::lex(text), base)
}

/// Like [`parse_program_at`], for code the compiler writes: names may hold
/// `#` (see [`lexer::lex_generated`]).
pub fn parse_generated_at(text: &str, base: usize) -> (Program, Vec<Diagnostic>) {
    parse_tokens_at(lexer::lex_generated(text), base)
}

fn parse_tokens_at(
    (mut tokens, mut diagnostics): (Vec<Token>, Vec<Diagnostic>),
    base: usize,
) -> (Program, Vec<Diagnostic>) {
    if base != 0 {
        for token in &mut tokens {
            token.span = Span::new(token.span.start + base, token.span.end + base);
            if let TokenKind::String(pieces) = &mut token.kind {
                shift_pieces(pieces, base);
            }
        }
        for diagnostic in &mut diagnostics {
            diagnostic.shift(base);
        }
    }
    let mut parser = Parser::new(tokens);
    let program = parser.program();
    diagnostics.append(&mut parser.diagnostics);
    diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
    diagnostics.truncate(MAXIMUM_ERRORS);
    (program, diagnostics)
}

/// Parses a program as written, for the formatter: `Shape.Circle` stays a
/// field of `Shape` instead of becoming the name `Shape.Circle`.
pub fn parse_as_written(text: &str) -> (Program, Vec<Diagnostic>) {
    let (tokens, mut diagnostics) = lexer::lex(text);
    let mut parser = Parser::new(tokens);
    parser.resolve_enums = false;
    parser.lower_items = false;
    let program = parser.program();
    diagnostics.append(&mut parser.diagnostics);
    diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
    diagnostics.truncate(MAXIMUM_ERRORS);
    (program, diagnostics)
}

/// Moves the spans inside string interpolations `base` bytes forward.
fn shift_pieces(pieces: &mut [StringPiece], base: usize) {
    for piece in pieces {
        if let StringPiece::Interpolation { tokens, span } = piece {
            *span = Span::new(span.start + base, span.end + base);
            for token in tokens {
                token.span = Span::new(token.span.start + base, token.span.end + base);
                if let TokenKind::String(inner) = &mut token.kind {
                    shift_pieces(inner, base);
                }
            }
        }
    }
}

type Result<T> = std::result::Result<T, Diagnostic>;

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    diagnostics: Vec<Diagnostic>,
    /// True while parsing the condition of `if`, the subject of `match`, or
    /// the iterable of `for`. There a `{` belongs to the construct, so
    /// `value? {` is read as `value?` followed by the body, and `Name {` is
    /// not read as a destructuring pattern.
    no_block: bool,
    /// Whether to resolve `Enum.Variant` names after parsing (see
    /// [`crate::enums`]). The formatter wants the program as written.
    resolve_enums: bool,
    /// Whether to lower list blocks and conditional list items to plain
    /// lists (see [`crate::items`]). The formatter wants them as written.
    lower_items: bool,
    /// The statements that go after the one just parsed: a value taken apart
    /// gives several.
    following: Vec<Statement>,
    /// How many values were taken apart so far: it names the next one.
    taken_apart: usize,
    /// The names of the fields and methods declared `private`.
    private_members: Vec<Span>,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Parser {
            tokens,
            position: 0,
            diagnostics: Vec::new(),
            no_block: false,
            resolve_enums: true,
            lower_items: true,
            following: Vec::new(),
            taken_apart: 0,
            private_members: Vec::new(),
        }
    }

    // ----- Token helpers -------------------------------------------------

    fn peek(&self) -> &Token {
        &self.tokens[self.position.min(self.tokens.len() - 1)]
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn nth(&self, offset: usize) -> &Token {
        &self.tokens[(self.position + offset).min(self.tokens.len() - 1)]
    }

    fn nth_kind(&self, offset: usize) -> &TokenKind {
        &self.tokens[(self.position + offset).min(self.tokens.len() - 1)].kind
    }

    fn at(&self, kind: &TokenKind) -> bool {
        self.peek_kind() == kind
    }

    fn at_end(&self) -> bool {
        self.at(&TokenKind::EndOfFile)
    }

    fn advance(&mut self) -> &Token {
        let position = self.position;
        if !self.at_end() {
            self.position += 1;
        }
        &self.tokens[position.min(self.tokens.len() - 1)]
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn previous_end(&self) -> usize {
        if self.position == 0 {
            0
        } else {
            self.tokens[self.position - 1].span.end
        }
    }

    fn span_from(&self, start: usize) -> Span {
        Span::new(start, self.previous_end().max(start))
    }

    fn skip_newlines(&mut self) {
        while self.at(&TokenKind::Newline) {
            self.advance();
        }
    }

    /// True if the next token after any newlines is `kind`.
    fn next_after_newlines_is(&self, kind: &TokenKind) -> bool {
        let mut index = self.position;
        while self.tokens[index].kind == TokenKind::Newline {
            index += 1;
        }
        &self.tokens[index].kind == kind
    }

    /// An error pointing at the current token: "expected X, found Y".
    fn expected(&self, what: &str) -> Diagnostic {
        let token = self.peek();
        let span = if token.kind == TokenKind::Newline {
            // Point at the end of the line rather than the start of the next.
            Span::at(token.span.start)
        } else {
            token.span
        };
        Diagnostic::error(
            format!("expected {what}, found {}", token.kind.describe()),
            span,
        )
        .with_label(format!("expected {what}"))
    }

    fn expect(&mut self, kind: &TokenKind, what: &str) -> Result<Token> {
        if self.at(kind) {
            Ok(self.advance().clone())
        } else {
            Err(self.expected(what))
        }
    }

    fn expect_closing(&mut self, kind: &TokenKind, opening: Span, what: &str) -> Result<Token> {
        if self.at(kind) {
            Ok(self.advance().clone())
        } else {
            Err(self.expected(what).with_related(opening, "opened here"))
        }
    }

    fn identifier(&mut self, what: &str) -> Result<Identifier> {
        match self.peek_kind().clone() {
            TokenKind::Identifier(name) => {
                let token = self.advance().clone();
                Ok(Identifier {
                    name,
                    span: token.span,
                })
            }
            kind if !kind.symbol().is_empty() && kind.symbol().chars().all(char::is_alphabetic) => {
                Err(self.expected(what).with_help(format!(
                    "`{}` is a keyword and can't be used as a name",
                    kind.symbol()
                )))
            }
            _ => Err(self.expected(what)),
        }
    }

    /// A method's or field's name, after `.` or `fun`: a name, or the
    /// keyword `in`, which a method may be called (`title.in(language)`).
    fn member_name(&mut self, what: &str) -> Result<Identifier> {
        if self.at(&TokenKind::In) {
            let token = self.advance().clone();
            return Ok(Identifier {
                name: "in".to_string(),
                span: token.span,
            });
        }
        self.identifier(what)
    }

    fn with_no_block<T>(&mut self, no_block: bool, parse: impl FnOnce(&mut Self) -> T) -> T {
        let saved = self.no_block;
        self.no_block = no_block;
        let result = parse(self);
        self.no_block = saved;
        result
    }

    /// Records an error and skips to the end of the current statement: the
    /// next new line or `}` that is not nested inside braces opened after the error.
    fn recover(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
        let mut depth = 0usize;
        loop {
            match self.peek_kind() {
                TokenKind::EndOfFile => return,
                TokenKind::LeftBrace => depth += 1,
                TokenKind::RightBrace => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                }
                TokenKind::Newline if depth == 0 => {
                    self.advance();
                    return;
                }
                _ => {}
            }
            self.advance();
        }
    }

    /// After a statement or declaration: requires a new line, or the `}` or
    /// end of file that closes the enclosing list.
    fn end_of_statement(&mut self, what: &str) -> Result<()> {
        match self.peek_kind() {
            TokenKind::Newline => {
                self.skip_newlines();
                Ok(())
            }
            TokenKind::RightBrace | TokenKind::EndOfFile => Ok(()),
            _ => Err(self
                .expected("a new line")
                .with_help(format!("put each {what} on its own line"))),
        }
    }

    // ----- Declarations --------------------------------------------------

    fn program(&mut self) -> Program {
        let mut items = Vec::new();
        let mut private = Vec::new();
        self.skip_newlines();
        while !self.at_end() && self.diagnostics.len() < MAXIMUM_ERRORS {
            // `private` before a declaration: other files cannot import it.
            // Not a reserved word.
            let is_private = matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "private")
                && (matches!(
                    self.nth_kind(1),
                    TokenKind::Fun | TokenKind::Class | TokenKind::Type
                ) || (matches!(self.nth_kind(1), TokenKind::Identifier(word) if word == "from")
                    && matches!(
                        self.nth_kind(2),
                        TokenKind::Identifier(_)
                            | TokenKind::Dot
                            | TokenKind::DotDot
                            | TokenKind::Ellipsis
                    ))
                    || (matches!(self.nth_kind(1), TokenKind::Identifier(word) if word == "enum")
                        && matches!(self.nth_kind(2), TokenKind::Identifier(_)))
                    || (matches!(self.nth_kind(1), TokenKind::Identifier(word) if word == "store")
                        && matches!(self.nth_kind(2), TokenKind::Identifier(_))
                        && matches!(self.nth_kind(3), TokenKind::Colon))
                    || (matches!(self.nth_kind(1), TokenKind::Identifier(word) if word == "redis")
                        && matches!(self.nth_kind(2), TokenKind::Identifier(_))
                        && matches!(self.nth_kind(3), TokenKind::Identifier(on) if on == "on")));
            if is_private {
                self.advance();
                let first = items.len();
                self.declaration_into(&mut items);
                // `private from a import b`: not passed on.
                if let Some(Item::Import(import)) = items.get_mut(first) {
                    import.private = true;
                }
                if let Some(item) = items.get(first) {
                    let name = match item {
                        Item::Function(function) => Some(&function.name),
                        Item::Class(class) => Some(&class.name),
                        Item::Enum(enumeration) => Some(&enumeration.name),
                        Item::TypeDeclaration(declaration) => Some(&declaration.name),
                        Item::Database(database) => Some(&database.name),
                        Item::Table(table) => Some(&table.name),
                        Item::Annotated(annotated) => match annotated.item.as_ref() {
                            Item::Function(function) => Some(&function.name),
                            Item::Class(class) => Some(&class.name),
                            _ => None,
                        },
                        Item::App(app) => Some(&app.name),
                        Item::Store(store) => Some(&store.name),
                        Item::Redis(block) => Some(&block.name),
                        Item::Statement(_)
                        | Item::Import(_)
                        | Item::Migration(_)
                        | Item::Foreign(_) => None,
                    };
                    private.extend(name.cloned());
                }
                continue;
            }
            if self.at(&TokenKind::RightBrace) {
                let token = self.advance().clone();
                self.diagnostics.push(
                    Diagnostic::error("unexpected `}`", token.span)
                        .with_label("there is no open `{` for this to close"),
                );
                continue;
            }
            self.declaration_into(&mut items);
        }
        let start = self.tokens.first().map_or(0, |token| token.span.start);
        let end = self.tokens.last().map_or(0, |token| token.span.end);
        let file = Span::new(start, end);
        let mut program = Program {
            items,
            private,
            private_members: std::mem::take(&mut self.private_members)
                .into_iter()
                .map(|name| PrivateMember { name, file })
                .collect(),
            sources_end: end,
            bulk_loops: Vec::new(),
            migrations: Vec::new(),
            openapi: Vec::new(),
            page_paths: Vec::new(),
            admin_accounts: Vec::new(),
            listed_tables: Vec::new(),
            imported_names: Vec::new(),
            set_aside: Vec::new(),
            entry_end: usize::MAX,
        };
        if self.resolve_enums {
            crate::enums::resolve(&mut program);
        }
        resolve_handles(&mut program, &mut self.diagnostics);
        program
    }

    /// Parses one top-level item (an enum gives several) into `items`.
    fn declaration_into(&mut self, items: &mut Vec<Item>) {
        if self.at_enum() {
            match self.enumeration() {
                Ok(declared) => {
                    items.extend(declared);
                    if let Err(diagnostic) = self.end_of_statement("declaration") {
                        self.recover(diagnostic);
                    }
                }
                Err(diagnostic) => self.recover(diagnostic),
            }
            return;
        }
        match self.item() {
            Ok(item) => {
                items.push(item);
                items.extend(self.following.drain(..).map(Item::Statement));
                if let Err(diagnostic) = self.end_of_statement("declaration") {
                    self.recover(diagnostic);
                }
            }
            Err(diagnostic) => self.recover(diagnostic),
        }
    }

    fn item(&mut self) -> Result<Item> {
        match self.peek_kind() {
            TokenKind::At => Ok(Item::Annotated(self.annotated()?)),
            TokenKind::Fun => Ok(Item::Function(self.function()?)),
            TokenKind::Class => Ok(Item::Class(self.class()?)),
            TokenKind::Type => Ok(Item::TypeDeclaration(self.type_declaration()?)),
            TokenKind::Identifier(word)
                if word == "database"
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                    && matches!(self.nth_kind(2), TokenKind::Identifier(on) if on == "on") =>
            {
                Ok(Item::Database(self.database()?))
            }
            TokenKind::Identifier(word)
                if word == "store"
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                    && matches!(self.nth_kind(2), TokenKind::Colon) =>
            {
                Ok(Item::Store(self.store()?))
            }
            TokenKind::Identifier(word)
                if word == "redis"
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                    && matches!(self.nth_kind(2), TokenKind::Identifier(on) if on == "on") =>
            {
                let span = self.peek().span;
                let block = self.redis()?;
                Err(Diagnostic::error("Redis keys are declared in a database", span)
                    .with_label("a `redis` block")
                    .with_help(format!(
                        "write `database {} on redis(url) {{ ... }}`: a database on Redis holds its keys and tables",
                        block.name.name
                    )))
            }
            TokenKind::Identifier(word)
                if word == "foreign" && matches!(self.nth_kind(1), TokenKind::String(_)) =>
            {
                Ok(Item::Foreign(self.foreign()?))
            }
            TokenKind::Identifier(word)
                if word == "migration"
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                    && matches!(self.nth_kind(2), TokenKind::LeftBrace) =>
            {
                Ok(Item::Migration(self.migration()?))
            }
            TokenKind::Identifier(word)
                if word == "table"
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                    && matches!(self.nth_kind(2), TokenKind::LeftBrace) =>
            {
                Ok(Item::Table(self.table()?))
            }
            TokenKind::Identifier(word)
                if word == "from"
                    && matches!(
                        self.nth_kind(1),
                        TokenKind::Identifier(_)
                            | TokenKind::Dot
                            | TokenKind::DotDot
                            | TokenKind::Ellipsis
                    ) =>
            {
                Ok(Item::Import(self.import()?))
            }
            _ => Ok(Item::Statement(self.statement()?)),
        }
    }

    /// `foreign "library" { fun name(parameter: CType) -> CType = "symbol" }`.
    /// `foreign` is not a reserved word: it starts a block only at the top
    /// level, followed by a string.
    fn foreign(&mut self) -> Result<Foreign> {
        let start = self.advance().span.start;
        let library = self.plain_string("the library's name")?;
        self.expect(&TokenKind::LeftBrace, "`{` to start the foreign block")?;
        self.skip_newlines();
        let mut functions = Vec::new();
        let mut handles = Vec::new();
        let mut structs = Vec::new();
        let mut callbacks = Vec::new();
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            let word = match self.peek_kind() {
                TokenKind::Identifier(word) if self.nth_kind(1) != &TokenKind::LeftParenthesis => {
                    Some(word.clone())
                }
                _ => None,
            };
            if word.as_deref() == Some("struct") || word.as_deref() == Some("callback") {
                let parsed = if word.as_deref() == Some("struct") {
                    self.foreign_struct()
                        .map(|declared| structs.push(Arc::new(declared)))
                } else {
                    self.foreign_callback()
                        .map(|declared| callbacks.push(Arc::new(declared)))
                };
                match parsed {
                    Ok(()) => {
                        if let Err(diagnostic) = self.end_of_statement("declaration") {
                            self.recover(diagnostic);
                        }
                    }
                    Err(diagnostic) => self.recover(diagnostic),
                }
                self.skip_newlines();
                continue;
            }
            if matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "handle") {
                match self.foreign_handle() {
                    Ok(handle) => {
                        handles.push(handle);
                        if let Err(diagnostic) = self.end_of_statement("handle") {
                            self.recover(diagnostic);
                        }
                    }
                    Err(diagnostic) => self.recover(diagnostic),
                }
                self.skip_newlines();
                continue;
            }
            match self.foreign_function() {
                Ok(function) => {
                    functions.push(function);
                    if let Err(diagnostic) = self.end_of_statement("foreign function") {
                        self.recover(diagnostic);
                    }
                }
                Err(diagnostic) => self.recover(diagnostic),
            }
            self.skip_newlines();
        }
        self.expect(&TokenKind::RightBrace, "`}` to end the foreign block")?;
        Ok(Foreign {
            library,
            handles,
            structs,
            callbacks,
            functions,
            span: self.span_from(start),
        })
    }

    /// `handle Name = "release"` in a foreign block.
    fn foreign_handle(&mut self) -> Result<ForeignHandle> {
        let start = self.advance().span.start;
        let name = self.identifier("the handle's name")?;
        if !self.eat(&TokenKind::Equal) {
            return Err(self
                .expected("`=` and the C function releasing it")
                .with_help(format!(
                    "name the function that frees a {0}: `handle {0} = \"{1}_free\"`",
                    name.name,
                    name.name.to_lowercase()
                )));
        }
        let span = self.peek().span;
        let release = self.plain_string("the release function's name")?;
        check_c_name(&release, span)?;
        Ok(ForeignHandle {
            name,
            release,
            span: self.span_from(start),
        })
    }

    /// `struct Name { field: CType, field: CType }` in a foreign block (the
    /// fields apart by commas or new lines).
    fn foreign_struct(&mut self) -> Result<ForeignStruct> {
        let start = self.advance().span.start;
        let name = self.identifier("the struct's name")?;
        let open = self.peek().span;
        self.expect(&TokenKind::LeftBrace, "`{` to start the struct's fields")?;
        self.skip_newlines();
        let mut fields = Vec::new();
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            let field = self.identifier("a field name")?;
            if !self.eat(&TokenKind::Colon) {
                return Err(Diagnostic::error(
                    format!("field `{}` needs a C type", field.name),
                    field.span,
                )
                .with_label("missing type")
                .with_help(format!("write `{}: Int32` or another C type", field.name)));
            }
            let ty = self.foreign_type()?;
            fields.push((field, ty));
            self.eat(&TokenKind::Comma);
            self.skip_newlines();
        }
        self.expect_closing(
            &TokenKind::RightBrace,
            open,
            "`}` to end the struct's fields",
        )?;
        if fields.is_empty() {
            return Err(Diagnostic::error(
                format!("struct `{}` has no fields", name.name),
                name.span,
            )
            .with_label("C has no empty structs")
            .with_help("list its fields: `struct Point { x: Float, y: Float }`"));
        }
        Ok(ForeignStruct {
            name,
            fields,
            span: self.span_from(start),
        })
    }

    /// `callback Name(parameter: CType, ...) -> CType` in a foreign block.
    fn foreign_callback(&mut self) -> Result<ForeignCallback> {
        let start = self.advance().span.start;
        let name = self.identifier("the callback's name")?;
        let parameters = self.foreign_parameters()?;
        let result = if self.eat(&TokenKind::Arrow) {
            Some(self.foreign_type()?)
        } else {
            None
        };
        Ok(ForeignCallback {
            name,
            parameters,
            result,
            span: self.span_from(start),
        })
    }

    /// `(name: CType, ...)` of a foreign function or callback.
    fn foreign_parameters(&mut self) -> Result<Vec<(Identifier, ForeignTypeExpression)>> {
        self.expect(
            &TokenKind::LeftParenthesis,
            "`(` to start the parameter list",
        )?;
        let mut parameters = Vec::new();
        while !self.at(&TokenKind::RightParenthesis) {
            // `out module: Pointer`, `out` being a word only there.
            let out = matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "out")
                && matches!(self.nth_kind(1), TokenKind::Identifier(_));
            if out {
                self.advance();
            }
            let parameter = self.identifier("a parameter name")?;
            if !self.eat(&TokenKind::Colon) {
                return Err(Diagnostic::error(
                    format!("parameter `{}` needs a C type", parameter.name),
                    parameter.span,
                )
                .with_label("missing type")
                .with_help(format!(
                    "write `{}: Int32` or another C type",
                    parameter.name
                )));
            }
            let mut ty = self.foreign_type()?;
            ty.out = out;
            parameters.push((parameter, ty));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            self.skip_newlines();
        }
        self.expect(
            &TokenKind::RightParenthesis,
            "`)` to end the parameter list",
        )?;
        Ok(parameters)
    }

    /// `fun name(parameter: CType, ...) -> CType = "symbol"` in a foreign block.
    fn foreign_function(&mut self) -> Result<ForeignFunction> {
        let start = self.peek().span.start;
        let pure = matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "pure")
            && self.nth_kind(1) == &TokenKind::Fun;
        if pure {
            self.advance();
        }
        if !self.at(&TokenKind::Fun) {
            return Err(self.expected("`fun` in the foreign block").with_help(
                "a foreign block declares C functions: `fun cosine(x: Float) -> Float = \"cos\"`",
            ));
        }
        self.advance();
        let name = self.identifier("a function name")?;
        let parameters = self.foreign_parameters()?;
        let result = if self.eat(&TokenKind::Arrow) {
            Some(self.foreign_type()?)
        } else {
            None
        };
        let symbol = if self.eat(&TokenKind::Equal) {
            let span = self.peek().span;
            let symbol = self.plain_string("the C function's name")?;
            check_c_name(&symbol, span)?;
            Some(symbol)
        } else {
            check_c_name(&name.name, name.span)?;
            None
        };
        if self.at(&TokenKind::LeftBrace) {
            return Err(self
                .expected("a new line")
                .with_help("a foreign function has no body: its code is the C function's"));
        }
        Ok(ForeignFunction {
            name,
            parameters,
            result,
            symbol,
            pure,
            span: self.span_from(start),
        })
    }

    /// One of the C type names of a foreign declaration (`Int32`, `String`,
    /// ...), or a handle's name, with `?` after it when null stands for none.
    /// Handles are looked up once the file is read ([`resolve_handles`]).
    fn foreign_type(&mut self) -> Result<ForeignTypeExpression> {
        let name = self.identifier("a C type")?;
        if name.name == "List" && self.at(&TokenKind::Less) {
            // `List<Int32>`: a C array.
            self.advance();
            let element = self.foreign_type()?;
            self.expect(&TokenKind::Greater, "`>` after the list's element type")?;
            let mut ty = ForeignTypeExpression::plain(ForeignType::List, name.span);
            ty.element = Some(Box::new(element));
            ty.span = self.span_from(name.span.start);
            return Ok(ty);
        }
        let (ty, handle) = match ForeignType::from_name(&name.name) {
            Some(ty) => (ty, None),
            None => (
                ForeignType::Handle,
                Some((name.name.clone(), String::new())),
            ),
        };
        let optional = self.eat(&TokenKind::Question);
        let mut written = ForeignTypeExpression::plain(ty, name.span);
        written.handle = handle;
        written.optional = optional;
        written.span = self.span_from(name.span.start);
        Ok(written)
    }

    /// A string without interpolation.
    fn plain_string(&mut self, what: &str) -> Result<String> {
        let token = self.peek().clone();
        if let TokenKind::String(pieces) = &token.kind {
            let text = match pieces.as_slice() {
                [] => String::new(),
                [StringPiece::Text(text)] => text.clone(),
                _ => {
                    return Err(Diagnostic::error(
                        format!("{what} can't contain interpolation"),
                        token.span,
                    )
                    .with_label("a plain string is needed here"));
                }
            };
            self.advance();
            return Ok(text);
        }
        Err(self.expected(what))
    }

    /// `@expression` lines before a function or a class.
    fn annotated(&mut self) -> Result<Annotated> {
        let start = self.peek().span.start;
        let mut annotations = Vec::new();
        while self.eat(&TokenKind::At) {
            annotations.push(self.postfix()?);
            if !self.at(&TokenKind::Newline)
                && !self.at(&TokenKind::At)
                && !self.at(&TokenKind::Fun)
                && !self.at(&TokenKind::Class)
            {
                return Err(self.expected("a new line after the annotation").with_help(
                    "an annotation is `@name` or `@name(arguments)`, before `fun` or `class`",
                ));
            }
            self.skip_newlines();
        }
        let item = match self.peek_kind() {
            TokenKind::Fun => Item::Function(self.function()?),
            TokenKind::Class => Item::Class(self.class()?),
            _ => {
                return Err(self
                    .expected("`fun` or `class` after the annotations")
                    .with_help("annotations go before a function or a class declaration"));
            }
        };
        Ok(Annotated {
            annotations,
            item: Box::new(item),
            span: self.span_from(start),
        })
    }

    /// `from a.b import x, y`, or `from .a import x` relative to this file.
    /// Neither `from` nor `import` is a reserved
    /// word: `from` starts an import only at the top level, followed by a
    /// name. A newline may follow each comma.
    fn import(&mut self) -> Result<Import> {
        let start = self.advance().span.start;
        let mut level = 0;
        loop {
            if self.eat(&TokenKind::Dot) {
                level += 1;
            } else if self.eat(&TokenKind::DotDot) {
                level += 2;
            } else if self.eat(&TokenKind::Ellipsis) {
                level += 3;
            } else {
                break;
            }
        }
        let mut path = vec![self.identifier("a module name")?];
        while self.eat(&TokenKind::Dot) {
            path.push(self.identifier("a module name")?);
        }
        if !matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "import") {
            return Err(self
                .expected("`import` after the module path")
                .with_help("name what to import: `from shapes import Circle, area`"));
        }
        self.advance();
        let mut names = vec![self.import_name()?];
        while self.eat(&TokenKind::Comma) {
            self.skip_newlines();
            names.push(self.import_name()?);
        }
        Ok(Import {
            level,
            path,
            names,
            private: false,
            span: self.span_from(start),
        })
    }

    /// `name`, or `name as other`.
    fn import_name(&mut self) -> Result<ImportName> {
        let name = self.identifier("a name to import")?;
        let alias = if matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "as") {
            self.advance();
            Some(self.identifier("the name to import it as")?)
        } else {
            None
        };
        Ok(ImportName {
            name: name.name,
            span: name.span,
            alias,
        })
    }

    fn function(&mut self) -> Result<Function> {
        self.function_or_signature(false)
    }

    /// A function; with `signature`, one named `equals` or `compare` may
    /// have no body (an empty span): the compiler writes it.
    fn function_or_signature(&mut self, signature: bool) -> Result<Function> {
        let start = self.expect(&TokenKind::Fun, "`fun`")?.span.start;
        let name = self.member_name("a function name")?;
        let type_parameters = self.type_parameters()?;
        let parameters = self.parameters()?;
        let return_type = self.return_type()?;
        if signature
            && crate::equality::is_written(&name.name)
            && matches!(
                self.peek_kind(),
                TokenKind::Newline | TokenKind::RightBrace | TokenKind::EndOfFile
            )
        {
            let span = self.span_from(start);
            return Ok(Function {
                name,
                type_parameters,
                parameters,
                return_type,
                body: Block {
                    statements: Vec::new(),
                    span: Span::new(span.end, span.end),
                },
                span,
            });
        }
        if !self.at(&TokenKind::LeftBrace) {
            return Err(self
                .expected("`{` to start the function body")
                .with_help("a function body is a block: `fun name() -> Type { ... }`"));
        }
        let body = self.block()?;
        Ok(Function {
            name,
            type_parameters,
            parameters,
            return_type,
            body,
            span: self.span_from(start),
        })
    }

    /// A `fun` in a class or an enum. `self` is never written as a
    /// parameter: a function whose body uses `self` is a method and gets it
    /// implicitly; one that does not is called on the class (`Counter.zero()`).
    /// In a class, `equals` and `compare` may have no body (`in_class`).
    fn method(&mut self, in_class: bool) -> Result<Function> {
        let mut function = self.function_or_signature(in_class)?;
        let default_mentions_self = function.parameters.iter().any(|parameter| {
            matches!(parameter, Parameter::Named { default: Some(default), .. } if default.mentions_self())
        });
        if function.body.mentions_self() || default_mentions_self {
            function
                .parameters
                .insert(0, Parameter::SelfParameter(function.name.span));
        }
        Ok(function)
    }

    fn parameters(&mut self) -> Result<Vec<Parameter>> {
        let open = self
            .expect(
                &TokenKind::LeftParenthesis,
                "`(` to start the parameter list",
            )?
            .span;
        let mut parameters = Vec::new();
        while !self.at(&TokenKind::RightParenthesis) {
            if self.at(&TokenKind::SelfValue) {
                let span = self.peek().span;
                return Err(Diagnostic::error("`self` is not written as a parameter", span)
                    .with_label("remove this")
                    .with_help(
                        "methods get `self` implicitly: write `fun name()` and use `self.field` in the body",
                    ));
            } else if self.at(&TokenKind::Ellipsis) {
                let start = self.advance().span.start;
                let name = self.identifier("a parameter name")?;
                self.expect(&TokenKind::Colon, "`:` and the argument pack's type")?;
                let pack = self.identifier("the name of an argument pack type")?;
                parameters.push(Parameter::Named {
                    name,
                    type_expression: TypeExpression {
                        kind: TypeKind::Pack(pack),
                        span: self.span_from(start),
                    },
                    default: None,
                });
            } else {
                let name = self.identifier("a parameter name")?;
                if !self.eat(&TokenKind::Colon) {
                    return Err(Diagnostic::error(
                        format!("parameter `{}` needs a type", name.name),
                        name.span,
                    )
                    .with_label("missing type")
                    .with_help(format!(
                        "parameter types are always required: write `{}: Type`",
                        name.name
                    )));
                }
                let type_expression = self.type_expression()?;
                let default = if self.eat(&TokenKind::Equal) {
                    self.skip_newlines();
                    Some(self.expression()?)
                } else {
                    None
                };
                if default.is_none()
                    && let Some(previous) =
                        parameters.iter().find_map(|parameter| match parameter {
                            Parameter::Named {
                                name,
                                default: Some(_),
                                ..
                            } => Some(name.span),
                            _ => None,
                        })
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            format!("parameter `{}` needs a default value", name.name),
                            name.span,
                        )
                        .with_label("no default")
                        .with_related(previous, "this parameter before it has one")
                        .with_help("parameters with default values come after all the others"),
                    );
                }
                parameters.push(Parameter::Named {
                    name,
                    type_expression,
                    default,
                });
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_closing(
            &TokenKind::RightParenthesis,
            open,
            "`,` or `)` in the parameter list",
        )?;
        Ok(parameters)
    }

    fn return_type(&mut self) -> Result<Option<TypeExpression>> {
        if self.eat(&TokenKind::Arrow) {
            self.skip_newlines();
            Ok(Some(self.type_expression()?))
        } else if self.at(&TokenKind::Colon) {
            Err(self
                .expected("`->` or `{`")
                .with_help("a return type is written with an arrow: `fun name() -> Int { ... }`"))
        } else {
            Ok(None)
        }
    }

    fn class(&mut self) -> Result<Class> {
        let start = self.expect(&TokenKind::Class, "`class`")?.span.start;
        let name = self.identifier("a class name")?;
        let type_parameters = self.type_parameters()?;
        if self.at(&TokenKind::LeftParenthesis) || self.at(&TokenKind::Colon) {
            return Err(self.expected("`{` to start the class body").with_help(
                "Destrier has no inheritance: reuse behavior by storing another object in a field",
            ));
        }
        let (fields, methods) = self.class_body("the class", false)?;
        Ok(Class {
            name,
            type_parameters,
            fields,
            methods,
            span: self.span_from(start),
        })
    }

    /// `{ fields and methods }` of a class or an enum variant. A variant's
    /// fields may also be separated by commas: `Save { path: String, text: String }`.
    fn class_body(&mut self, what: &str, commas: bool) -> Result<(Vec<Field>, Vec<Function>)> {
        let open = self
            .expect(&TokenKind::LeftBrace, &format!("`{{` to start {what} body"))?
            .span;
        self.skip_newlines();
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            // `private` before a field or a method: not a reserved word.
            let private = matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "private")
                && matches!(self.nth_kind(1), TokenKind::Fun | TokenKind::Identifier(_));
            if private {
                let span = self.advance().span;
                if commas {
                    self.diagnostics.push(
                        Diagnostic::error("a variant has no private members", span)
                            .with_label("remove this")
                            .with_help(
                                "matching on an enum shows what its variants hold: keep a class \
                                 with private fields in the variant instead",
                            ),
                    );
                }
            }
            let (fields_before, methods_before) = (fields.len(), methods.len());
            let member = match self.peek_kind() {
                TokenKind::Fun => self.method(!commas).map(|method| methods.push(method)),
                TokenKind::Identifier(word)
                    if word == "expose" && matches!(self.nth_kind(1), TokenKind::Identifier(_)) =>
                {
                    self.advance();
                    self.field().map(|mut field| {
                        field.exposed = true;
                        fields.push(field)
                    })
                }
                TokenKind::Identifier(_) => self.field().map(|field| fields.push(field)),
                _ => Err(self.expected("a field (`name: Type`) or a method (`fun`)")),
            };
            if private && !commas {
                let field = fields
                    .get(fields_before)
                    .map(|field: &Field| field.name.span);
                let method = methods
                    .get(methods_before)
                    .map(|method: &Function| method.name.span);
                self.private_members.extend(field.or(method));
            }
            let separated = member.and_then(|()| {
                if commas && self.eat(&TokenKind::Comma) {
                    self.skip_newlines();
                    Ok(())
                } else {
                    self.end_of_statement("field and method")
                }
            });
            match separated {
                Ok(()) => {}
                Err(diagnostic) => self.recover(diagnostic),
            }
        }
        self.expect_closing(&TokenKind::RightBrace, open, &format!("`}}` to end {what}"))?;
        if self.lower_items {
            for method in &mut methods {
                if method.body.is_absent()
                    && let Err(diagnostic) = crate::equality::write_body(method, &fields)
                {
                    self.diagnostics.push(diagnostic);
                }
            }
        }
        Ok((fields, methods))
    }

    /// `<T, U: Named>` after a function, class or enum name, if present.
    fn type_parameters(&mut self) -> Result<Vec<TypeParameterDeclaration>> {
        let mut parameters = Vec::new();
        if !self.at(&TokenKind::Less) {
            return Ok(parameters);
        }
        let open = self.advance().span;
        self.skip_newlines();
        loop {
            let name = self.identifier("a type parameter name")?;
            let bound = if self.eat(&TokenKind::Colon) {
                Some(self.type_expression()?)
            } else {
                None
            };
            parameters.push(TypeParameterDeclaration { name, bound });
            if !self.another_in_angles() {
                break;
            }
        }
        self.expect_closing(
            &TokenKind::Greater,
            open,
            "`>` to close the type parameters",
        )?;
        Ok(parameters)
    }

    /// After an item between `<` and `>`: whether another one follows. They
    /// may be written over several lines, with a comma after the last one.
    fn another_in_angles(&mut self) -> bool {
        self.skip_newlines();
        if !self.eat(&TokenKind::Comma) {
            return false;
        }
        self.skip_newlines();
        !self.at(&TokenKind::Greater)
    }

    /// `Name` or `Enum.Variant`, as one identifier.
    fn dotted_name(&mut self, what: &str) -> Result<Identifier> {
        let mut name = self.identifier(what)?;
        while self.at(&TokenKind::Dot) && matches!(self.nth_kind(1), TokenKind::Identifier(_)) {
            self.advance();
            let part = self.identifier(what)?;
            name.name = format!("{}.{}", name.name, part.name);
            name.span = Span::new(name.span.start, part.span.end);
        }
        Ok(name)
    }

    /// `enum` is not a reserved word: it starts a declaration only when a
    /// name follows it.
    fn at_enum(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "enum")
            && matches!(self.nth_kind(1), TokenKind::Identifier(_))
    }

    /// `enum Name { Variant { ... }, Other, fun method(self) { ... } }`: the
    /// enum item, followed by one class item per variant.
    fn enumeration(&mut self) -> Result<Vec<Item>> {
        let start = self.advance().span.start;
        let name = self.identifier("an enum name")?;
        let type_parameters = self.type_parameters()?;

        let open = self
            .expect(&TokenKind::LeftBrace, "`{` to start the enum body")?
            .span;
        self.skip_newlines();
        let mut variants = Vec::new();
        let mut classes = Vec::new();
        let mut methods = Vec::new();
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            let member =
                match self.peek_kind() {
                    TokenKind::Fun => self.method(false).map(|method| methods.push(method)),
                    TokenKind::Identifier(_) => {
                        self.variant(&name, &type_parameters)
                            .map(|(variant, class)| {
                                variants.push(variant);
                                classes.push(class);
                            })
                    }
                    _ => Err(self
                        .expected("a variant (`Name` or `Name { fields }`) or a method (`fun`)")),
                };
            let separated = member.and_then(|()| {
                if self.eat(&TokenKind::Comma) {
                    self.skip_newlines();
                    Ok(())
                } else {
                    self.end_of_statement("variant and method")
                }
            });
            if let Err(diagnostic) = separated {
                self.recover(diagnostic);
            }
        }
        self.expect_closing(&TokenKind::RightBrace, open, "`}` to end the enum")?;
        let mut items = vec![Item::Enum(Enum {
            name: name.clone(),
            type_parameters: type_parameters.clone(),
            variants,
            methods: methods.iter().map(|method| method.name.clone()).collect(),
            span: self.span_from(start),
        })];
        items.extend(classes.into_iter().map(Item::Class));
        // A method of the enum is a function of the enum's values: `self`
        // becomes a parameter typed by the enum.
        // The enum's type parameters come first, then the method's own.
        let enum_type = TypeExpression {
            kind: TypeKind::Named {
                name: name.clone(),
                arguments: type_parameters
                    .iter()
                    .map(|parameter| TypeExpression {
                        kind: TypeKind::Named {
                            name: parameter.name.clone(),
                            arguments: Vec::new(),
                        },
                        span: parameter.name.span,
                    })
                    .collect(),
            },
            span: name.span,
        };
        items.extend(methods.into_iter().map(|mut method| {
            method.name.name = format!("{}.{}", name.name, method.name.name);
            let mut all = type_parameters.clone();
            all.append(&mut method.type_parameters);
            method.type_parameters = all;
            for parameter in &mut method.parameters {
                if let Parameter::SelfParameter(span) = *parameter {
                    *parameter = Parameter::Named {
                        name: Identifier {
                            name: "self".to_string(),
                            span,
                        },
                        type_expression: TypeExpression {
                            span,
                            ..enum_type.clone()
                        },
                        default: None,
                    };
                }
            }
            Item::Function(method)
        }));
        Ok(items)
    }

    fn variant(
        &mut self,
        enumeration: &Identifier,
        type_parameters: &[TypeParameterDeclaration],
    ) -> Result<(Identifier, Class)> {
        let variant = self.identifier("a variant name")?;
        if self.at(&TokenKind::LeftParenthesis) {
            return Err(self.expected("`{` or the next variant").with_help(format!(
                "variants hold named fields, like classes: `{} {{ value: Int }}`",
                variant.name
            )));
        }
        let (fields, methods) = if self.at(&TokenKind::LeftBrace) {
            self.class_body("the variant", true)?
        } else {
            (Vec::new(), Vec::new())
        };
        let class = Class {
            name: Identifier {
                name: format!("{}.{}", enumeration.name, variant.name),
                span: variant.span,
            },
            type_parameters: type_parameters.to_vec(),
            fields,
            methods,
            span: self.span_from(variant.span.start),
        };
        Ok((variant, class))
    }

    fn field(&mut self) -> Result<Field> {
        let name = self.identifier("a field name")?;
        if self.at(&TokenKind::Equal) {
            return Err(self.expected("`:` and a type").with_help(format!(
                "a field with a default value still needs a type: `{}: Type = value`",
                name.name
            )));
        }
        if !self.eat(&TokenKind::Colon) {
            return Err(self
                .expected("`:` and a type")
                .with_help(format!("declare a field as `{}: Type`", name.name)));
        }
        let type_expression = self.type_expression()?;
        let default = if self.eat(&TokenKind::Equal) {
            self.skip_newlines();
            Some(self.expression()?)
        } else {
            None
        };
        Ok(Field {
            name,
            type_expression,
            exposed: false,
            default,
        })
    }

    /// `database Name on location { members }`. None of `database`, `on`,
    /// `table`, `view`, `trigger`, `unique` or `delete` is a reserved word.
    /// `store Visits: Int`, then settings in parentheses: `(limit = 1000)`.
    fn store(&mut self) -> Result<StoreDeclaration> {
        let start = self.advance().span.start;
        let name = self.identifier("a store name")?;
        self.expect(
            &TokenKind::Colon,
            "`:` before the type of the store's values",
        )?;
        let value_type = self.type_expression()?;
        let mut location = None;
        let mut limit = None;
        if matches!(self.peek_kind(), TokenKind::Identifier(on) if on == "on") {
            self.advance();
            let mut place = self.expression()?;
            // `on redis(url) (limit = 10)` reads as a call of the location:
            // its named arguments are the settings.
            if let ExpressionKind::Call { callee, arguments } = &place.kind
                && matches!(callee.kind, ExpressionKind::Call { .. })
                && !arguments.is_empty()
                && arguments.iter().all(|argument| argument.name.is_some())
            {
                for argument in arguments {
                    let setting = argument.name.clone().expect("named");
                    if setting.name != "limit" {
                        return Err(Diagnostic::error(
                            format!("a store has no setting `{}`", setting.name),
                            setting.span,
                        )
                        .with_label("unknown setting")
                        .with_help("the setting of a store is `limit`, the most keys it keeps"));
                    }
                    limit = Some(argument.value.clone());
                }
                place = callee.as_ref().clone();
            }
            location = Some(place);
        }
        if self.at(&TokenKind::LeftParenthesis) {
            self.advance();
            self.skip_newlines();
            while !self.at(&TokenKind::RightParenthesis) && !self.at_end() {
                let setting = self.identifier("a store setting")?;
                self.expect(&TokenKind::Equal, "`=` after the setting's name")?;
                let value = self.expression()?;
                if setting.name == "limit" {
                    if limit.is_some() {
                        return Err(Diagnostic::error("`limit` is given twice", setting.span)
                            .with_label("again here"));
                    }
                    limit = Some(value);
                } else {
                    return Err(Diagnostic::error(
                        format!("a store has no setting `{}`", setting.name),
                        setting.span,
                    )
                    .with_label("unknown setting")
                    .with_help("the setting of a store is `limit`, the most keys it keeps"));
                }
                self.skip_newlines();
                if self.at(&TokenKind::Comma) {
                    self.advance();
                    self.skip_newlines();
                } else {
                    break;
                }
            }
            self.expect(
                &TokenKind::RightParenthesis,
                "`)` to end the store's settings",
            )?;
        }
        Ok(StoreDeclaration {
            name,
            value_type,
            limit,
            location,
            span: self.span_from(start),
        })
    }

    /// `redis Cache on redis(url) { list Inbox(user: Int): Message ... }`,
    /// one key per line. None of the kind words is reserved.
    fn redis(&mut self) -> Result<RedisBlock> {
        let start = self.advance().span.start;
        let name = self.identifier("a name for the Redis keys")?;
        self.advance(); // `on`
        let location = self.with_no_block(true, |parser| parser.expression())?;
        let open = self
            .expect(&TokenKind::LeftBrace, "`{` to start the Redis keys")?
            .span;
        self.skip_newlines();
        let mut keys = Vec::new();
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            match self
                .redis_key()
                .and_then(|key| self.end_of_statement("Redis key").map(|()| key))
            {
                Ok(key) => keys.push(key),
                Err(diagnostic) => self.recover(diagnostic),
            }
        }
        self.expect_closing(&TokenKind::RightBrace, open, "`}` to end the Redis keys")?;
        Ok(RedisBlock {
            name,
            location,
            keys,
            span: self.span_from(start),
        })
    }

    /// `kind Name(parameters): Type`; a counter has no type.
    fn redis_key(&mut self) -> Result<RedisKey> {
        let kind = match self.peek_kind() {
            TokenKind::Identifier(word) => RedisKind::from_word(word),
            _ => None,
        };
        let Some(kind) = kind else {
            return Err(self.expected(
                "a Redis key: `value`, `counter`, `list`, `set`, `hash`, `sorted`, `stream` or `channel`, then its name",
            ));
        };
        let start = self.advance().span.start;
        let name = self.identifier("the key's name")?;
        let parameters = if self.at(&TokenKind::LeftParenthesis) {
            self.parameters()?
        } else {
            Vec::new()
        };
        let value_type = if kind == RedisKind::Counter {
            if self.at(&TokenKind::Colon) {
                return Err(Diagnostic::error(
                    "a counter holds an `Int`, so it has no type",
                    self.peek().span,
                )
                .with_label("remove the type"));
            }
            None
        } else {
            self.expect(&TokenKind::Colon, "`:` before the type of the key's values")?;
            Some(self.type_expression()?)
        };
        Ok(RedisKey {
            kind,
            name,
            parameters,
            value_type,
            span: self.span_from(start),
        })
    }

    fn database(&mut self) -> Result<Database> {
        let start = self.advance().span.start;
        let name = self.identifier("a database name")?;
        self.advance(); // `on`
        let location = self.with_no_block(true, |parser| parser.expression())?;
        let open = self
            .expect(&TokenKind::LeftBrace, "`{` to start the database body")?
            .span;
        self.skip_newlines();
        let mut members = Vec::new();
        let mut migrate_on_open = None;
        let mut languages = None;
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            let word = match self.peek_kind() {
                TokenKind::Identifier(word) => word.clone(),
                _ => String::new(),
            };
            if word == "migrate"
                && matches!(self.nth_kind(1), TokenKind::Identifier(on) if on == "on")
                && matches!(self.nth_kind(2), TokenKind::Identifier(open) if open == "open")
            {
                let start = self.advance().span.start;
                self.advance();
                self.advance();
                migrate_on_open = Some(self.span_from(start));
                if let Err(diagnostic) = self.end_of_statement("table, view and trigger") {
                    self.recover(diagnostic);
                }
                continue;
            }
            if word == "languages" && matches!(self.nth_kind(1), TokenKind::LeftBracket) {
                let start = self.advance().span.start;
                match self.expression() {
                    Ok(list) => {
                        let span = self.span_from(start);
                        if languages.is_some() {
                            self.diagnostics.push(
                                Diagnostic::error("a database lists its languages once", span)
                                    .with_label("a second list"),
                            );
                        } else {
                            languages = Some((list, span));
                        }
                    }
                    Err(diagnostic) => {
                        self.recover(diagnostic);
                        continue;
                    }
                }
                if let Err(diagnostic) = self.end_of_statement("table, view and trigger") {
                    self.recover(diagnostic);
                }
                continue;
            }
            let member =
                match word.as_str() {
                    "table"
                        if matches!(self.nth_kind(1), TokenKind::Identifier(_))
                            && !matches!(self.nth_kind(2), TokenKind::LeftBrace) =>
                    {
                        self.advance();
                        self.identifier("a table name").map(DatabaseMember::Listed)
                    }
                    "table" => self.table().map(DatabaseMember::Table),
                    "view" => self.view().map(DatabaseMember::View),
                    "trigger" => self.trigger().map(DatabaseMember::Trigger),
                    word if RedisKind::from_word(word).is_some()
                        && matches!(self.nth_kind(1), TokenKind::Identifier(_)) =>
                    {
                        self.redis_key().map(DatabaseMember::Key)
                    }
                    _ => Err(self.expected(
                        "`table`, `view`, `trigger`, a Redis key (`value`, `counter`, `list`, `set`, `hash`, `channel`), `languages` or `migrate on open`",
                    )),
                };
            match member.and_then(|member| {
                self.end_of_statement("table, view and trigger")
                    .map(|()| member)
            }) {
                Ok(member) => members.push(member),
                Err(diagnostic) => self.recover(diagnostic),
            }
        }
        self.expect_closing(&TokenKind::RightBrace, open, "`}` to end the database")?;
        Ok(Database {
            name,
            location,
            members,
            migrate_on_open,
            languages,
            span: self.span_from(start),
        })
    }

    /// `migration Database { steps, then data { ... } }`, one step per
    /// line. None of the step words is reserved.
    fn migration(&mut self) -> Result<Migration> {
        let start = self.advance().span.start;
        let database = self.identifier("a database name")?;
        let open = self
            .expect(&TokenKind::LeftBrace, "`{` to start the migration")?
            .span;
        self.skip_newlines();
        let mut steps = Vec::new();
        let mut data = None;
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            if matches!(self.peek_kind(), TokenKind::Identifier(word) if word == "data")
                && matches!(self.nth_kind(1), TokenKind::LeftBrace)
            {
                let word = self.advance().span;
                if data.is_some() {
                    self.recover(
                        Diagnostic::error("a migration has one `data` block", word)
                            .with_label("a second one"),
                    );
                    continue;
                }
                match self.block() {
                    Ok(block) => data = Some(block),
                    Err(diagnostic) => {
                        self.recover(diagnostic);
                        continue;
                    }
                }
                if let Err(diagnostic) = self.end_of_statement("step") {
                    self.recover(diagnostic);
                }
                continue;
            }
            let step = self.migration_step();
            match step.and_then(|step| self.end_of_statement("step").map(|()| step)) {
                Ok(step) => {
                    if let Some(block) = &data {
                        self.diagnostics.push(
                            Diagnostic::error(
                                "the `data` block comes after every other step",
                                step.span,
                            )
                            .with_label("a step after `data`")
                            .with_related(block.span, "the data block"),
                        );
                    }
                    steps.push(step)
                }
                Err(diagnostic) => self.recover(diagnostic),
            }
        }
        self.expect_closing(&TokenKind::RightBrace, open, "`}` to end the migration")?;
        Ok(Migration {
            database,
            steps,
            data,
            span: self.span_from(start),
        })
    }

    fn at_word(&self, wanted: &str) -> bool {
        matches!(self.peek_kind(), TokenKind::Identifier(word) if word == wanted)
    }

    fn expect_word(&mut self, wanted: &str) -> Result<()> {
        if self.at_word(wanted) {
            self.advance();
            Ok(())
        } else {
            Err(self.expected(&format!("`{wanted}`")))
        }
    }

    /// `Table.column`, before a column step.
    fn table_and_column(&mut self) -> Result<(Identifier, Identifier)> {
        let table = self.identifier("a table name")?;
        self.expect(&TokenKind::Dot, "`.` and a column name after the table")?;
        let column = self.identifier("a column name")?;
        Ok((table, column))
    }

    /// `Table.` before a column declaration.
    fn table_dot(&mut self) -> Result<Identifier> {
        let table = self.identifier("a table name")?;
        self.expect(&TokenKind::Dot, "`.` and a column after the table")?;
        Ok(table)
    }

    fn migration_step(&mut self) -> Result<MigrationStep> {
        let start = self.peek().span.start;
        let destructive = if self.at_word("destructive") {
            Some(self.advance().span)
        } else {
            None
        };
        let word = match self.peek_kind() {
            TokenKind::Identifier(word) => word.clone(),
            _ => String::new(),
        };
        let what = "`create`, `drop`, `rename`, `add`, `move`, `change` or `data`";
        let kind = match word.as_str() {
            "create" => {
                self.advance();
                if self.at_word("table") {
                    StepKind::CreateTable(self.table()?)
                } else if self.at_word("view") {
                    StepKind::CreateView(self.view()?)
                } else if self.at_word("trigger") {
                    StepKind::CreateTrigger(self.trigger()?)
                } else {
                    return Err(self.expected("`table`, `view` or `trigger`"));
                }
            }
            "drop" => {
                self.advance();
                if self.at_word("table") && matches!(self.nth_kind(1), TokenKind::Identifier(_)) {
                    self.advance();
                    StepKind::DropTable(self.identifier("a table name")?)
                } else if self.at_word("view")
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                {
                    self.advance();
                    StepKind::DropView(self.identifier("a view name")?)
                } else if self.at_word("trigger")
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                {
                    self.advance();
                    StepKind::DropTrigger(self.identifier("a trigger name")?)
                } else if self.at_word("unique")
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                {
                    let (table, key) = self.unique_of_table()?;
                    StepKind::DropUnique { table, key }
                } else {
                    let (table, column) = self.table_and_column()?;
                    StepKind::DropColumn { table, column }
                }
            }
            "rename" => {
                self.advance();
                if self.at_word("table")
                    && matches!(self.nth_kind(2), TokenKind::Identifier(to) if to == "to")
                {
                    self.advance();
                    let from = self.identifier("a table name")?;
                    self.expect_word("to")?;
                    let to = self.identifier("the table's new name")?;
                    StepKind::RenameTable { from, to }
                } else {
                    let (table, from) = self.table_and_column()?;
                    self.expect_word("to")?;
                    let to = self.identifier("the column's new name")?;
                    StepKind::RenameColumn { table, from, to }
                }
            }
            "add"
                if matches!(self.nth_kind(1), TokenKind::Identifier(word) if word == "unique")
                    && matches!(self.nth_kind(2), TokenKind::Identifier(_)) =>
            {
                self.advance();
                let (table, key) = self.unique_of_table()?;
                StepKind::AddUnique { table, key }
            }
            "add" => {
                self.advance();
                let table = self.table_dot()?;
                let column = self.column()?;
                let after = if self.at_word("after") {
                    self.advance();
                    Some(self.identifier("the column it goes after")?)
                } else {
                    None
                };
                StepKind::AddColumn {
                    table,
                    column,
                    after,
                }
            }
            "move" => {
                self.advance();
                let (table, column) = self.table_and_column()?;
                self.expect_word("after")?;
                let after = self.identifier("the column it goes after")?;
                StepKind::MoveColumn {
                    table,
                    column,
                    after,
                }
            }
            "change" => {
                self.advance();
                let table = self.table_dot()?;
                let column = self.column()?;
                StepKind::ChangeColumn { table, column }
            }
            _ => return Err(self.expected(what)),
        };
        Ok(MigrationStep {
            kind,
            destructive,
            span: self.span_from(start),
        })
    }

    /// `table Name { columns }`, one column per line, with
    /// `unique (a, b)` lines among them.
    fn table(&mut self) -> Result<Table> {
        let start = self.advance().span.start;
        let name = self.identifier("a table name")?;
        let open = self
            .expect(&TokenKind::LeftBrace, "`{` to start the table")?
            .span;
        self.skip_newlines();
        let mut columns = Vec::new();
        let mut unique = Vec::new();
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            if self.at_word("unique") && matches!(self.nth_kind(1), TokenKind::LeftParenthesis) {
                self.advance();
                match self.unique_key().and_then(|key| {
                    self.end_of_statement("columns unique together")
                        .map(|()| key)
                }) {
                    Ok(key) => unique.push(key),
                    Err(diagnostic) => self.recover(diagnostic),
                }
                continue;
            }
            let column = match self.peek_kind() {
                TokenKind::Fun => Err(self
                    .expected("a column (`name: Type`)")
                    .with_help("a table holds columns only; write functions outside the database")),
                _ => self.column(),
            };
            match column.and_then(|column| self.end_of_statement("column").map(|()| column)) {
                Ok(column) => columns.push(column),
                Err(diagnostic) => self.recover(diagnostic),
            }
        }
        self.expect_closing(&TokenKind::RightBrace, open, "`}` to end the table")?;
        Ok(Table {
            name,
            columns,
            unique,
            span: self.span_from(start),
        })
    }

    /// `(santa, person)`, after `unique`.
    fn unique_key(&mut self) -> Result<UniqueKey> {
        let open = self
            .expect(&TokenKind::LeftParenthesis, "`(` and the columns")?
            .span;
        let mut columns = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(&TokenKind::RightParenthesis) && !columns.is_empty() {
                break;
            }
            columns.push(self.identifier("a column name")?);
            self.skip_newlines();
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_closing(&TokenKind::RightParenthesis, open, "`)` after the columns")?;
        Ok(UniqueKey {
            columns,
            span: self.span_from(open.start),
        })
    }

    /// `unique Table (santa, person)`, in a step adding or dropping it.
    fn unique_of_table(&mut self) -> Result<(Identifier, UniqueKey)> {
        self.advance();
        let table = self.identifier("a table name")?;
        Ok((table, self.unique_key()?))
    }

    /// `name: Type [= default] [unique] [(index)] [on delete cascade|clear|restrict]`,
    /// or `name: List<Table> [through Table] [back name]`.
    fn column(&mut self) -> Result<Column> {
        let sized = matches!(self.nth_kind(2), TokenKind::Identifier(word) if word == "Vector" || word == "Decimal")
            && matches!(self.nth_kind(3), TokenKind::LeftParenthesis);
        let mut dimensions = None;
        let field = if sized {
            // `embedding: Vector(1536)`: a vector column with its size, or
            // `price: Decimal(2)` with its digits after the point.
            let name = self.identifier("a field name")?;
            self.expect(&TokenKind::Colon, "`:` and a type")?;
            let type_name = self.identifier("a type")?;
            let decimal = type_name.name == "Decimal";
            let mut type_expression = TypeExpression {
                span: type_name.span,
                kind: TypeKind::Named {
                    name: type_name,
                    arguments: Vec::new(),
                },
            };
            let start = self.advance().span.start;
            let size = match self.peek_kind() {
                TokenKind::Integer(size) => *size,
                _ if decimal => {
                    return Err(self
                        .expected("the number of digits after the point")
                        .with_help("like `Decimal(2)`"));
                }
                _ => {
                    return Err(self
                        .expected("the vector's number of dimensions")
                        .with_help("like `Vector(1536)`"));
                }
            };
            self.advance();
            self.expect(&TokenKind::RightParenthesis, "`)`")?;
            dimensions = Some((size, self.span_from(start)));
            // `Vector(3)?`: a vector a row may not have.
            if self.eat(&TokenKind::Question) {
                type_expression = TypeExpression {
                    span: self.span_from(type_expression.span.start),
                    kind: TypeKind::Optional(Box::new(type_expression)),
                };
            }
            let default = if self.eat(&TokenKind::Equal) {
                self.skip_newlines();
                Some(self.expression()?)
            } else {
                None
            };
            Field {
                name,
                type_expression,
                exposed: false,
                default,
            }
        } else {
            self.field()?
        };
        let mut index = None;
        let mut unique = false;
        let mut on_delete = None;
        let mut through = None;
        let mut back = None;
        loop {
            match self.peek_kind() {
                TokenKind::Identifier(word)
                    if word == "through"
                        && through.is_none()
                        && matches!(self.nth_kind(1), TokenKind::Identifier(_)) =>
                {
                    self.advance();
                    through = Some(self.identifier("the table linking the rows")?);
                }
                TokenKind::Identifier(word)
                    if word == "back"
                        && back.is_none()
                        && matches!(self.nth_kind(1), TokenKind::Identifier(_)) =>
                {
                    self.advance();
                    back = Some(self.identifier("the name the other table reads it by")?);
                }
                TokenKind::Identifier(word) if word == "unique" && !unique => {
                    self.advance();
                    unique = true;
                }
                TokenKind::LeftParenthesis
                    if index.is_none()
                        && matches!(self.nth_kind(1), TokenKind::Identifier(word) if word == "index") =>
                {
                    // `(index)` or `(index = l2)`.
                    let start = self.advance().span.start;
                    self.advance();
                    let distance = if self.eat(&TokenKind::Equal) {
                        Some(self.identifier("`cosine`, `l2` or `inner_product`")?)
                    } else {
                        None
                    };
                    self.expect(&TokenKind::RightParenthesis, "`)`")?;
                    index = Some((distance, self.span_from(start)));
                }
                TokenKind::Identifier(word)
                    if word == "on"
                        && on_delete.is_none()
                        && matches!(self.nth_kind(1), TokenKind::Identifier(delete) if delete == "delete") =>
                {
                    let start = self.advance().span.start;
                    self.advance();
                    let action = self.identifier("`cascade`, `clear` or `restrict`")?;
                    let action_kind = match action.name.as_str() {
                        "cascade" => OnDelete::Cascade,
                        "clear" => OnDelete::Clear,
                        "restrict" => OnDelete::Restrict,
                        _ => {
                            return Err(Diagnostic::error(
                                format!("unknown delete action `{}`", action.name),
                                action.span,
                            )
                            .with_label("expected `cascade`, `clear` or `restrict`"));
                        }
                    };
                    on_delete = Some((action_kind, self.span_from(start)));
                }
                _ => break,
            }
        }
        Ok(Column {
            field,
            unique,
            on_delete,
            through,
            back,
            dimensions,
            index,
        })
    }

    /// `view Name { "SELECT ..." }`.
    fn view(&mut self) -> Result<View> {
        let start = self.advance().span.start;
        let name = self.identifier("a view name")?;
        let query = self.sql_body("the view")?;
        Ok(View {
            name,
            query,
            span: self.span_from(start),
        })
    }

    /// `trigger name before|after insert|update|delete on Table { "SQL" }`.
    fn trigger(&mut self) -> Result<Trigger> {
        let start = self.advance().span.start;
        let name = self.identifier("a trigger name")?;
        let timing = self.identifier("`before` or `after`")?;
        if !matches!(timing.name.as_str(), "before" | "after") {
            return Err(Diagnostic::error(
                format!("expected `before` or `after`, found `{}`", timing.name),
                timing.span,
            )
            .with_label("when the trigger runs"));
        }
        let event = self.identifier("`insert`, `update` or `delete`")?;
        if !matches!(event.name.as_str(), "insert" | "update" | "delete") {
            return Err(Diagnostic::error(
                format!(
                    "expected `insert`, `update` or `delete`, found `{}`",
                    event.name
                ),
                event.span,
            )
            .with_label("the event that runs the trigger"));
        }
        match self.peek_kind() {
            TokenKind::Identifier(word) if word == "on" => {
                self.advance();
            }
            _ => return Err(self.expected("`on` and a table name")),
        }
        let table = self.identifier("a table name")?;
        let body = self.sql_body("the trigger")?;
        Ok(Trigger {
            name,
            timing,
            event,
            table,
            body,
            span: self.span_from(start),
        })
    }

    /// `{ "SQL" }`: one string literal between braces.
    fn sql_body(&mut self, what: &str) -> Result<Expression> {
        let open = self
            .expect(&TokenKind::LeftBrace, &format!("`{{` to start {what}"))?
            .span;
        self.skip_newlines();
        let body = self.with_no_block(false, |parser| parser.expression())?;
        if !matches!(body.kind, ExpressionKind::String(_)) {
            return Err(Diagnostic::error("expected the SQL as a string", body.span)
                .with_label("write the SQL text between quotes"));
        }
        self.skip_newlines();
        self.expect_closing(&TokenKind::RightBrace, open, &format!("`}}` to end {what}"))?;
        Ok(body)
    }

    fn type_declaration(&mut self) -> Result<TypeDeclaration> {
        let start = self.expect(&TokenKind::Type, "`type`")?.span.start;
        let name = self.identifier("a type name")?;
        let type_parameters = self.type_parameters()?;
        self.expect(&TokenKind::Equal, "`=`")?;
        self.skip_newlines();
        let value = self.type_expression()?;
        Ok(TypeDeclaration {
            name,
            type_parameters,
            value,
            span: self.span_from(start),
        })
    }

    // ----- Types ---------------------------------------------------------

    /// `T ! E` is the loosest type operator, then `A & B`, then `T?`.
    fn type_expression(&mut self) -> Result<TypeExpression> {
        let start = self.peek().span.start;
        let success = self.intersection_type()?;
        if self.eat(&TokenKind::Bang) {
            self.skip_newlines();
            let error = self.intersection_type()?;
            if self.at(&TokenKind::Bang) {
                return Err(self
                    .expected("the end of the type")
                    .with_help("a type can have only one error type: `T ! E`"));
            }
            return Ok(TypeExpression {
                kind: TypeKind::Fallible {
                    success: Box::new(success),
                    error: Box::new(error),
                },
                span: self.span_from(start),
            });
        }
        Ok(success)
    }

    fn intersection_type(&mut self) -> Result<TypeExpression> {
        let start = self.peek().span.start;
        let mut left = self.optional_type()?;
        while self.eat(&TokenKind::Ampersand) {
            self.skip_newlines();
            let right = self.optional_type()?;
            left = TypeExpression {
                kind: TypeKind::Intersection(Box::new(left), Box::new(right)),
                span: self.span_from(start),
            };
        }
        Ok(left)
    }

    fn optional_type(&mut self) -> Result<TypeExpression> {
        let start = self.peek().span.start;
        let mut inner = self.primary_type()?;
        loop {
            match self.peek_kind() {
                TokenKind::Question => {
                    let question = self.advance().span;
                    if matches!(inner.kind, TypeKind::Optional(_)) {
                        return Err(double_optional(question));
                    }
                    inner = TypeExpression {
                        kind: TypeKind::Optional(Box::new(inner)),
                        span: self.span_from(start),
                    };
                }
                TokenKind::QuestionQuestion => return Err(double_optional(self.peek().span)),
                _ => return Ok(inner),
            }
        }
    }

    fn primary_type(&mut self) -> Result<TypeExpression> {
        let start = self.peek().span.start;
        let kind = match self.peek_kind().clone() {
            TokenKind::Identifier(_) => {
                let name = self.dotted_name("a type")?;
                let mut arguments = Vec::new();
                if self.at(&TokenKind::Less) {
                    let open = self.advance().span;
                    self.skip_newlines();
                    loop {
                        arguments.push(self.type_expression()?);
                        if !self.another_in_angles() {
                            break;
                        }
                    }
                    self.expect_closing(
                        &TokenKind::Greater,
                        open,
                        "`>` to close the type arguments",
                    )?;
                }
                TypeKind::Named { name, arguments }
            }
            TokenKind::LeftParenthesis => return self.parenthesized_type(),
            TokenKind::LeftBrace => TypeKind::Shape(self.shape()?),
            TokenKind::Fun => {
                return Err(Diagnostic::error(
                    "function types are written without `fun`",
                    self.peek().span,
                )
                .with_label("remove `fun`")
                .with_help("write a function type without `fun`: `(Int) -> Int`"));
            }
            _ => return Err(self.expected("a type")),
        };
        Ok(TypeExpression {
            kind,
            span: self.span_from(start),
        })
    }

    /// `()`, `(T)` for grouping, or a function type `(A, name: B) -> R`.
    fn parenthesized_type(&mut self) -> Result<TypeExpression> {
        let start = self.peek().span.start;
        let open = self.expect(&TokenKind::LeftParenthesis, "`(`")?.span;
        let mut parameters = Vec::new();
        self.skip_newlines();
        while !self.at(&TokenKind::RightParenthesis) {
            if self.at(&TokenKind::Ellipsis) {
                let start = self.advance().span.start;
                let pack = self.identifier("the name of an argument pack type")?;
                parameters.push(FunctionTypeParameter {
                    name: None,
                    type_expression: TypeExpression {
                        kind: TypeKind::Pack(pack),
                        span: self.span_from(start),
                    },
                });
                self.skip_newlines();
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
                self.skip_newlines();
                continue;
            }
            let name = match (self.peek_kind(), self.nth_kind(1)) {
                (TokenKind::Identifier(_), TokenKind::Colon) => {
                    let name = self.identifier("a parameter name")?;
                    self.advance(); // `:`
                    Some(name)
                }
                _ => None,
            };
            let type_expression = self.type_expression()?;
            parameters.push(FunctionTypeParameter {
                name,
                type_expression,
            });
            self.skip_newlines();
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            self.skip_newlines();
        }
        self.expect_closing(&TokenKind::RightParenthesis, open, "`,` or `)`")?;
        if self.eat(&TokenKind::Arrow) {
            self.skip_newlines();
            let return_type = self.type_expression()?;
            return Ok(TypeExpression {
                kind: TypeKind::Function {
                    parameters,
                    return_type: Box::new(return_type),
                },
                span: self.span_from(start),
            });
        }
        let span = self.span_from(start);
        match parameters.len() {
            0 => Ok(TypeExpression {
                kind: TypeKind::Unit,
                span,
            }),
            1 if parameters[0].name.is_none() => {
                Ok(parameters.pop().expect("one parameter").type_expression)
            }
            _ => Err(self
                .expected("`->` and a return type")
                .with_help("a list of types in parentheses is a function type: `(Int, Int) -> Int`; tuples are not in V1")),
        }
    }

    /// `{ field: Type  fun method(self) -> Type }`, members separated by new lines or commas.
    fn shape(&mut self) -> Result<Vec<ShapeMember>> {
        let open = self.expect(&TokenKind::LeftBrace, "`{`")?.span;
        let mut members = Vec::new();
        self.skip_newlines();
        while !self.at(&TokenKind::RightBrace) && !self.at_end() {
            if self.at(&TokenKind::Fun) {
                members.push(ShapeMember::Method(self.method_signature()?));
            } else if let TokenKind::Identifier(_) = self.peek_kind() {
                let field = self.field()?;
                if let Some(default) = &field.default {
                    self.diagnostics.push(Diagnostic::error(
                        "a shape's fields have no default values",
                        default.span,
                    )
                    .with_label("remove this")
                    .with_help("a shape only says what a value must have: give defaults in a class"));
                }
                members.push(ShapeMember::Field(field));
            } else {
                return Err(self.expected("a field (`name: Type`) or a method signature (`fun`)"));
            }
            if !self.eat(&TokenKind::Comma)
                && !self.at(&TokenKind::Newline)
                && !self.at(&TokenKind::RightBrace)
            {
                return Err(self.expected("a new line, `,` or `}`"));
            }
            self.skip_newlines();
        }
        self.expect_closing(&TokenKind::RightBrace, open, "`}` to end the shape")?;
        Ok(members)
    }

    fn method_signature(&mut self) -> Result<MethodSignature> {
        let start = self.expect(&TokenKind::Fun, "`fun`")?.span.start;
        let name = self.identifier("a method name")?;
        // Every method of a shape is called on an object.
        let mut parameters = self.parameters()?;
        for parameter in &parameters {
            if let Parameter::Named {
                default: Some(default),
                ..
            } = parameter
            {
                self.diagnostics.push(
                    Diagnostic::error("a shape's methods have no default values", default.span)
                        .with_label("remove this")
                        .with_help(
                            "a shape only says what a value must have: give defaults in a class",
                        ),
                );
            }
        }
        parameters.insert(0, Parameter::SelfParameter(name.span));
        let return_type = self.return_type()?;
        if self.at(&TokenKind::LeftBrace) {
            return Err(self
                .expected("the end of the method signature")
                .with_help("a shape lists method signatures only; write the body in a class"));
        }
        Ok(MethodSignature {
            name,
            parameters,
            return_type,
            span: self.span_from(start),
        })
    }

    // ----- Blocks and statements -----------------------------------------

    fn block(&mut self) -> Result<Block> {
        let open = self.expect(&TokenKind::LeftBrace, "`{`")?.span;
        let mut statements = Vec::new();
        self.with_no_block(false, |parser| {
            parser.skip_newlines();
            while !parser.at(&TokenKind::RightBrace) && !parser.at_end() {
                if parser.diagnostics.len() >= MAXIMUM_ERRORS {
                    break;
                }
                match parser
                    .statement()
                    .and_then(|statement| parser.end_of_statement("statement").map(|()| statement))
                {
                    Ok(statement) => {
                        statements.push(statement);
                        statements.append(&mut parser.following);
                    }
                    Err(diagnostic) => {
                        parser.following.clear();
                        parser.recover(diagnostic)
                    }
                }
            }
        });
        if !self.at(&TokenKind::RightBrace) {
            return Err(Diagnostic::error("unclosed block", open)
                .with_label("this `{` is never closed")
                .with_help("add a `}` to close it"));
        }
        self.advance();
        Ok(Block {
            statements,
            span: self.span_from(open.start),
        })
    }

    fn statement(&mut self) -> Result<Statement> {
        if let TokenKind::Identifier(_) = self.peek_kind() {
            match self.nth_kind(1) {
                TokenKind::Equal => return self.binding(false),
                TokenKind::Colon => return self.binding(true),
                _ => {}
            }
        }
        if self.at_taking_apart() {
            return self.taking_apart();
        }
        if self.at(&TokenKind::Fun) && matches!(self.nth_kind(1), TokenKind::Identifier(_)) {
            return Ok(Statement::Function(Box::new(self.function()?)));
        }
        if matches!(
            self.peek_kind(),
            TokenKind::Fun | TokenKind::Class | TokenKind::Type
        ) {
            let keyword = self.peek_kind().symbol();
            return Err(Diagnostic::error(
                format!("`{keyword}` declarations must be at the top level"),
                self.peek().span,
            )
            .with_label("not allowed inside a block")
            .with_help("only functions can be declared inside a block; declare classes and types at the top level"));
        }
        let expression = self.expression()?;
        if self.at(&TokenKind::Equal) {
            return Err(Diagnostic::error("cannot assign to this", expression.span)
                .with_label("only a plain name can be bound with `=`")
                .with_help("values never change; to update an object, make a copy: `older = person.with(age = 31)`"));
        }
        Ok(Statement::Expression(expression))
    }

    fn binding(&mut self, has_type: bool) -> Result<Statement> {
        let name = self.identifier("a name")?;
        let type_expression = if has_type {
            self.advance(); // `:`
            Some(self.type_expression()?)
        } else {
            None
        };
        self.expect(&TokenKind::Equal, "`=`")?;
        self.skip_newlines();
        let value = self.expression()?;
        Ok(Statement::Binding {
            span: name.span.to(value.span),
            name,
            type_expression,
            value,
        })
    }

    // ----- Expressions ---------------------------------------------------

    fn expression(&mut self) -> Result<Expression> {
        self.choose()
    }

    /// `value ? a : b` (by presence), `value ! a : b` (by success) and
    /// `value !? a : b` (both). The operator must have a space before it;
    /// one touching the value is the postfix pass-up operator.
    fn choose(&mut self) -> Result<Expression> {
        let subject = self.or()?;
        let test = match self.peek_kind() {
            TokenKind::Question if self.peek().space_before => ValueTest::Absence,
            TokenKind::Bang
                if self.peek().space_before
                    && self.nth_kind(1) == &TokenKind::Question
                    && !self.nth(1).space_before =>
            {
                ValueTest::Both
            }
            TokenKind::Bang if self.peek().space_before => ValueTest::Failure,
            _ => return Ok(subject),
        };
        let mut test_span = self.advance().span;
        if test == ValueTest::Both {
            test_span = test_span.to(self.advance().span);
        }
        let symbol = test.symbol();
        self.skip_newlines();
        let when_present = self.with_no_block(false, |parser| parser.expression())?;
        if self.next_after_newlines_is(&TokenKind::Colon) {
            self.skip_newlines();
        }
        if !self.eat(&TokenKind::Colon) {
            let pass_up = match test {
                ValueTest::Absence => "to pass absence up, write `value?` with no space",
                ValueTest::Failure => "to pass a failure up, write `value!` with no space",
                ValueTest::Both => {
                    "to pass a failure and then absence up, write `value!?` with no space"
                }
            };
            return Err(self.expected("`:`").with_help(format!(
                "`value {symbol} a : b` needs both values; {pass_up}"
            )));
        }
        self.skip_newlines();
        let when_absent = self.expression()?;
        let span = subject.span.to(when_absent.span);
        Ok(Expression {
            kind: ExpressionKind::Choose {
                subject: Box::new(subject),
                test,
                test_span,
                when_present: Box::new(when_present),
                when_absent: Box::new(when_absent),
            },
            span,
        })
    }

    fn default(&mut self) -> Result<Expression> {
        let left = self.range()?;
        if self.eat(&TokenKind::QuestionQuestion) {
            self.skip_newlines();
            let right = self.default()?;
            return Ok(binary(BinaryOperator::Default, left, right));
        }
        Ok(left)
    }

    fn or(&mut self) -> Result<Expression> {
        let mut left = self.and()?;
        while self.eat(&TokenKind::OrOr) {
            self.skip_newlines();
            let right = self.and()?;
            left = binary(BinaryOperator::Or, left, right);
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expression> {
        let mut left = self.comparison()?;
        while self.eat(&TokenKind::AndAnd) {
            self.skip_newlines();
            let right = self.comparison()?;
            left = binary(BinaryOperator::And, left, right);
        }
        Ok(left)
    }

    /// `a -> b`, which builds a `Pair`. It does not chain.
    fn pair(&mut self) -> Result<Expression> {
        let left = self.default()?;
        if !self.eat(&TokenKind::Arrow) {
            return Ok(left);
        }
        self.skip_newlines();
        let right = self.default()?;
        if self.at(&TokenKind::Arrow) {
            return Err(
                Diagnostic::error("pairs cannot be chained", self.peek().span)
                    .with_label("second `->`")
                    .with_help("group them with parentheses, as in `(a -> b) -> c`"),
            );
        }
        Ok(binary(BinaryOperator::Pair, left, right))
    }

    fn comparison(&mut self) -> Result<Expression> {
        let left = self.pair()?;
        let result = if self.eat(&TokenKind::Is) {
            self.skip_newlines();
            let pattern = self.pattern()?;
            let span = left.span.to(pattern.span);
            Expression {
                kind: ExpressionKind::Is {
                    value: Box::new(left),
                    pattern,
                },
                span,
            }
        } else if let Some(operator) = comparison_operator(self.peek_kind()) {
            self.advance();
            self.skip_newlines();
            let right = self.pair()?;
            binary(operator, left, right)
        } else {
            return Ok(left);
        };
        if comparison_operator(self.peek_kind()).is_some() || self.at(&TokenKind::Is) {
            return Err(
                Diagnostic::error("comparisons cannot be chained", self.peek().span)
                    .with_label("second comparison")
                    .with_help("combine them with `&&`, for example `a < b && b < c`"),
            );
        }
        Ok(result)
    }

    fn range(&mut self) -> Result<Expression> {
        let left = self.bit_or()?;
        let operator = match self.peek_kind() {
            TokenKind::DotDot => BinaryOperator::RangeExclusive,
            TokenKind::DotDotEqual => BinaryOperator::RangeInclusive,
            _ => return Ok(left),
        };
        self.advance();
        let right = self.bit_or()?;
        Ok(binary(operator, left, right))
    }

    /// `left <operator> right` on bits: kept as written for the formatter,
    /// and otherwise the call of the operator's method on the left side,
    /// `left.bit_and(right)`, so that any class with the method takes the
    /// operator.
    fn bits(
        &mut self,
        operator: BinaryOperator,
        sign: Span,
        left: Expression,
        right: Expression,
    ) -> Expression {
        let Some(method) = operator.method().filter(|_| self.lower_items) else {
            return binary(operator, left, right);
        };
        let span = left.span.to(right.span);
        Expression {
            kind: ExpressionKind::Call {
                callee: Box::new(Expression {
                    span: left.span.to(sign),
                    kind: ExpressionKind::Field {
                        object: Box::new(left),
                        field: Identifier {
                            name: method.to_string(),
                            span: sign,
                        },
                    },
                }),
                arguments: vec![Argument {
                    name: None,
                    value: right,
                }],
            },
            span,
        }
    }

    fn bit_or(&mut self) -> Result<Expression> {
        let mut left = self.bit_xor()?;
        while self.at(&TokenKind::Pipe) {
            let sign = self.advance().span;
            self.skip_newlines();
            let right = self.bit_xor()?;
            left = self.bits(BinaryOperator::BitOr, sign, left, right);
        }
        Ok(left)
    }

    fn bit_xor(&mut self) -> Result<Expression> {
        let mut left = self.bit_and()?;
        while self.at(&TokenKind::Caret) {
            let sign = self.advance().span;
            self.skip_newlines();
            let right = self.bit_and()?;
            left = self.bits(BinaryOperator::BitXor, sign, left, right);
        }
        Ok(left)
    }

    fn bit_and(&mut self) -> Result<Expression> {
        let mut left = self.shift()?;
        while self.at(&TokenKind::Ampersand) {
            let sign = self.advance().span;
            self.skip_newlines();
            let right = self.shift()?;
            left = self.bits(BinaryOperator::BitAnd, sign, left, right);
        }
        Ok(left)
    }

    /// `<<` and `>>` are two `<` or two `>` with nothing between them, so
    /// that `List<List<Int>>` still closes two lists.
    fn shift(&mut self) -> Result<Expression> {
        let mut left = self.additive()?;
        loop {
            let first = self.peek().clone();
            let operator = match first.kind {
                TokenKind::Less => BinaryOperator::ShiftLeft,
                TokenKind::Greater => BinaryOperator::ShiftRight,
                _ => return Ok(left),
            };
            let Some(second) = self.tokens.get(self.position + 1) else {
                return Ok(left);
            };
            if second.kind != first.kind || second.span.start != first.span.end {
                return Ok(left);
            }
            let sign = first.span.to(second.span);
            self.advance();
            self.advance();
            self.skip_newlines();
            let right = self.additive()?;
            left = self.bits(operator, sign, left, right);
        }
    }

    fn additive(&mut self) -> Result<Expression> {
        let mut left = self.multiplicative()?;
        loop {
            let operator = match self.peek_kind() {
                TokenKind::Plus => BinaryOperator::Add,
                TokenKind::Minus => BinaryOperator::Subtract,
                _ => return Ok(left),
            };
            self.advance();
            self.skip_newlines();
            let right = self.multiplicative()?;
            left = binary(operator, left, right);
        }
    }

    fn multiplicative(&mut self) -> Result<Expression> {
        let mut left = self.unary()?;
        loop {
            let operator = match self.peek_kind() {
                TokenKind::Star => BinaryOperator::Multiply,
                TokenKind::Slash => BinaryOperator::Divide,
                TokenKind::Percent => BinaryOperator::Remainder,
                _ => return Ok(left),
            };
            self.advance();
            self.skip_newlines();
            let right = self.unary()?;
            left = binary(operator, left, right);
        }
    }

    fn unary(&mut self) -> Result<Expression> {
        let operator = match self.peek_kind() {
            TokenKind::Minus => UnaryOperator::Negate,
            TokenKind::Bang => UnaryOperator::Not,
            _ => return self.postfix(),
        };
        let start = self.advance().span;
        let operand = self.unary()?;
        let span = start.to(operand.span);
        Ok(Expression {
            kind: ExpressionKind::Unary {
                operator,
                operand: Box::new(operand),
            },
            span,
        })
    }

    fn postfix(&mut self) -> Result<Expression> {
        let mut expression = self.primary()?;
        loop {
            // A line starting with `.` continues the previous line: method chains.
            if self.at(&TokenKind::Newline) && self.nth_kind(1) == &TokenKind::Dot {
                self.skip_newlines();
            }
            if let ExpressionKind::Name(name) = &expression.kind
                && self.at(&TokenKind::Less)
                && !self.peek().space_before
                && let Some(types) = self.type_arguments_before_call()
            {
                let name = Identifier {
                    name: name.clone(),
                    span: expression.span,
                };
                let span = self.span_from(expression.span.start);
                expression = Expression {
                    kind: ExpressionKind::TypeApplied { name, types },
                    span,
                };
            }
            match self.peek_kind() {
                TokenKind::LeftParenthesis => {
                    let mut arguments = self.arguments()?;
                    if self.at(&TokenKind::LeftBrace) && !self.no_block {
                        arguments.push(self.block_argument()?);
                    }
                    let span = self.span_from(expression.span.start);
                    expression = Expression {
                        kind: ExpressionKind::Call {
                            callee: Box::new(expression),
                            arguments,
                        },
                        span,
                    };
                }
                TokenKind::Dot => {
                    self.advance();
                    let field = self.member_name("a field or method name after `.`")?;
                    let span = expression.span.to(field.span);
                    expression = Expression {
                        kind: ExpressionKind::Field {
                            object: Box::new(expression),
                            field,
                        },
                        span,
                    };
                }
                TokenKind::LeftBrace if !self.no_block && is_callable_name(&expression) => {
                    let arguments = vec![self.block_argument()?];
                    let span = self.span_from(expression.span.start);
                    expression = Expression {
                        kind: ExpressionKind::Call {
                            callee: Box::new(expression),
                            arguments,
                        },
                        span,
                    };
                }
                TokenKind::LeftBracket => {
                    let open = self.advance().span;
                    let index = self.with_no_block(false, |parser| parser.expression())?;
                    self.expect_closing(&TokenKind::RightBracket, open, "`]`")?;
                    let span = self.span_from(expression.span.start);
                    expression = Expression {
                        kind: ExpressionKind::Index {
                            object: Box::new(expression),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                TokenKind::Question if !self.peek().space_before => {
                    let question = self.advance().span;
                    if self.at_value_start() {
                        return Err(Diagnostic::error(
                            "unexpected value after `?`",
                            self.peek().span,
                        )
                        .with_label("expected a new line or an operator")
                        .with_related(
                            question,
                            "this `?` touches the value before it, so it passes absence up",
                        )
                        .with_help(
                            "to choose between two values, put spaces around `?`: `value ? a : b`",
                        ));
                    }
                    if self.at(&TokenKind::LeftBrace) && !self.no_block {
                        expression =
                            self.presence_block(expression, ValueTest::Absence, question)?;
                    } else {
                        let span = self.span_from(expression.span.start);
                        expression = Expression {
                            kind: ExpressionKind::PassUp(
                                Box::new(expression),
                                PassUpOperator::Absence,
                            ),
                            span,
                        };
                    }
                }
                TokenKind::Bang if !self.peek().space_before => {
                    let bang = self.advance().span;
                    // `value!? { }`: a block run on success with a value.
                    if self.at(&TokenKind::Question)
                        && !self.peek().space_before
                        && self.nth_kind(1) == &TokenKind::LeftBrace
                        && !self.no_block
                    {
                        let test_span = bang.to(self.advance().span);
                        expression = self.presence_block(expression, ValueTest::Both, test_span)?;
                        continue;
                    }
                    if self.at_value_start() {
                        return Err(Diagnostic::error("unexpected value after `!`", self.peek().span)
                            .with_label("expected a new line or an operator")
                            .with_related(bang, "this `!` touches the value before it, so it passes a failure up")
                            .with_help("to choose by success, put spaces around `!`: `value ! a : b`")
                            .with_help("for \"not\", put the `!` before a value: `!ready`; for \"not equal\", write `!=`"));
                    }
                    if self.at(&TokenKind::LeftBrace) && !self.no_block {
                        expression = self.presence_block(expression, ValueTest::Failure, bang)?;
                    } else {
                        let span = self.span_from(expression.span.start);
                        expression = Expression {
                            kind: ExpressionKind::PassUp(
                                Box::new(expression),
                                PassUpOperator::Failure,
                            ),
                            span,
                        };
                    }
                }
                _ => return Ok(expression),
            }
        }
    }

    /// Whether the next token starts a value, which cannot follow a postfix
    /// `?` or `!` directly.
    fn at_value_start(&self) -> bool {
        matches!(
            self.peek_kind(),
            TokenKind::Identifier(_)
                | TokenKind::Integer(_)
                | TokenKind::Float(_)
                | TokenKind::String(_)
                | TokenKind::True
                | TokenKind::False
                | TokenKind::None
                | TokenKind::SelfValue
        )
    }

    /// `<Type, ...>` right before `(`: the type arguments of a call such as
    /// `parse<User>(text)`. Anything else leaves the parser where it was, so
    /// that `a<b` stays a comparison.
    fn type_arguments_before_call(&mut self) -> Option<Vec<TypeExpression>> {
        let position = self.position;
        let diagnostics = self.diagnostics.len();
        let mut parse = || -> Option<Vec<TypeExpression>> {
            self.advance();
            self.skip_newlines();
            let mut types = vec![self.type_expression().ok()?];
            while self.another_in_angles() {
                types.push(self.type_expression().ok()?);
            }
            if !self.at(&TokenKind::Greater) {
                return None;
            }
            self.advance();
            (self.at(&TokenKind::LeftParenthesis) && !self.peek().space_before).then_some(types)
        };
        let found = parse();
        if found.is_none() {
            self.position = position;
            self.diagnostics.truncate(diagnostics);
        }
        found
    }

    fn presence_block(
        &mut self,
        subject: Expression,
        test: ValueTest,
        test_span: Span,
    ) -> Result<Expression> {
        let then_block = self.block()?;
        let else_block = if self.next_after_newlines_is(&TokenKind::Else) {
            self.skip_newlines();
            self.advance();
            if self.at(&TokenKind::If) {
                return Err(self
                    .expected("`{`")
                    .with_help("a presence block takes a plain `else { ... }`"));
            }
            Some(self.block()?)
        } else {
            None
        };
        let span = self.span_from(subject.span.start);
        Ok(Expression {
            kind: ExpressionKind::Presence {
                subject: Box::new(subject),
                test,
                test_span,
                then_block,
                else_block,
            },
            span,
        })
    }

    /// A block after a call: its lines are the items of the call's last
    /// list argument (see [`crate::items`]).
    fn block_argument(&mut self) -> Result<Argument> {
        let open = self.peek().span;
        let block = self.block()?;
        let span = block.span;
        let value = if self.lower_items {
            crate::items::lower(block.statements, span)
        } else {
            Expression {
                kind: ExpressionKind::Block(block),
                span,
            }
        };
        Ok(Argument {
            name: Some(Identifier {
                name: crate::items::BLOCK_ARGUMENT.to_string(),
                span: open,
            }),
            value,
        })
    }

    fn arguments(&mut self) -> Result<Vec<Argument>> {
        let open = self.expect(&TokenKind::LeftParenthesis, "`(`")?.span;
        let mut arguments = Vec::new();
        self.with_no_block(false, |parser| {
            while !parser.at(&TokenKind::RightParenthesis) {
                let name = match (parser.peek_kind(), parser.nth_kind(1)) {
                    (TokenKind::Identifier(_), TokenKind::Equal) => {
                        let name = parser.identifier("an argument name")?;
                        parser.advance(); // `=`
                        Some(name)
                    }
                    _ => None,
                };
                let value = if name.is_none() && parser.at(&TokenKind::Ellipsis) {
                    let start = parser.advance().span.start;
                    let inner = parser.expression()?;
                    Expression {
                        kind: ExpressionKind::Spread(Box::new(inner)),
                        span: parser.span_from(start),
                    }
                } else {
                    parser.expression()?
                };
                if name.is_none()
                    && let Some(named) = arguments
                        .iter()
                        .find_map(|argument: &Argument| argument.name.as_ref())
                {
                    return Err(Diagnostic::error(
                        "positional argument after a named argument",
                        value.span,
                    )
                    .with_label("positional argument")
                    .with_related(named.span, "named argument")
                    .with_help("put positional arguments first, or name this one too"));
                }
                arguments.push(Argument { name, value });
                if !parser.eat(&TokenKind::Comma) {
                    break;
                }
            }
            Ok(())
        })?;
        self.expect_closing(
            &TokenKind::RightParenthesis,
            open,
            "`,` or `)` in the argument list",
        )?;
        Ok(arguments)
    }

    fn primary(&mut self) -> Result<Expression> {
        let token = self.peek().clone();
        let start = token.span.start;
        let kind = match token.kind {
            TokenKind::Integer(value) => {
                self.advance();
                ExpressionKind::Integer(value)
            }
            TokenKind::BigInteger(digits) => {
                self.advance();
                ExpressionKind::BigInteger(digits)
            }
            TokenKind::Float(value) => {
                self.advance();
                ExpressionKind::Float(Real(value))
            }
            TokenKind::True => {
                self.advance();
                ExpressionKind::Bool(true)
            }
            TokenKind::False => {
                self.advance();
                ExpressionKind::Bool(false)
            }
            TokenKind::None => {
                self.advance();
                ExpressionKind::None
            }
            TokenKind::SelfValue => {
                self.advance();
                ExpressionKind::SelfValue
            }
            TokenKind::Identifier(name)
                if name == "atomic"
                    && *self.nth_kind(1) == TokenKind::LeftBrace
                    && !self.no_block =>
            {
                self.advance();
                ExpressionKind::Atomic(self.block()?)
            }
            TokenKind::Identifier(name)
                if name == "with"
                    && matches!(self.nth_kind(1), TokenKind::Identifier(_))
                    && *self.nth_kind(2) == TokenKind::Equal
                    && !self.no_block =>
            {
                return self.with_expression();
            }
            TokenKind::Identifier(name) => {
                self.advance();
                ExpressionKind::Name(name)
            }
            TokenKind::String(pieces) => {
                self.advance();
                ExpressionKind::String(self.string_parts(pieces)?)
            }
            TokenKind::LeftParenthesis => {
                let open = self.advance().span;
                if self.eat(&TokenKind::RightParenthesis) {
                    ExpressionKind::Unit
                } else {
                    let inner = self.with_no_block(false, |parser| parser.expression())?;
                    if self.at(&TokenKind::Comma) {
                        return Err(Diagnostic::error(
                            "tuples are not part of Destrier",
                            self.peek().span,
                        )
                        .with_label("unexpected `,`")
                        .with_related(open, "inside these parentheses")
                        .with_help("group related values in a class instead"));
                    }
                    self.expect_closing(&TokenKind::RightParenthesis, open, "`)`")?;
                    // Parentheses only group: keep the inner expression, widened to include them.
                    return Ok(Expression {
                        kind: inner.kind,
                        span: self.span_from(start),
                    });
                }
            }
            TokenKind::LeftBracket => {
                let open = self.advance().span;
                let mut elements = Vec::new();
                self.with_no_block(false, |parser| {
                    while !parser.at(&TokenKind::RightBracket) {
                        elements.push(parser.expression()?);
                        if !parser.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    Ok(())
                })?;
                self.expect_closing(&TokenKind::RightBracket, open, "`,` or `]` in the list")?;
                if self.lower_items {
                    for element in &elements {
                        crate::items::mark_item(element.span);
                    }
                }
                if self.lower_items && elements.iter().any(crate::items::is_conditional) {
                    let statements = elements.into_iter().map(Statement::Expression).collect();
                    return Ok(crate::items::lower(statements, self.span_from(start)));
                }
                ExpressionKind::List(elements)
            }
            TokenKind::LeftBrace => ExpressionKind::Block(self.block()?),
            TokenKind::If => return self.if_expression(),
            TokenKind::Match => return self.match_expression(),
            TokenKind::For => return self.for_expression(),
            TokenKind::Return => {
                self.advance();
                let value = if matches!(
                    self.peek_kind(),
                    TokenKind::Newline
                        | TokenKind::RightBrace
                        | TokenKind::RightParenthesis
                        | TokenKind::EndOfFile
                ) {
                    None
                } else {
                    Some(Box::new(self.expression()?))
                };
                ExpressionKind::Return(value)
            }
            TokenKind::Fail => {
                self.advance();
                if matches!(
                    self.peek_kind(),
                    TokenKind::Newline | TokenKind::RightBrace | TokenKind::EndOfFile
                ) {
                    return Err(self.expected("the error value after `fail`").with_help(
                        "`fail` needs a value describing the error, such as `fail \"not found\"`",
                    ));
                }
                ExpressionKind::Fail(Box::new(self.expression()?))
            }
            TokenKind::Fun => {
                return Err(Diagnostic::error("lambdas are not part of Destrier V1", token.span)
                    .with_label("`fun` can't be used inside an expression")
                    .with_help("declare a named function at the top level and pass it by name, as in `numbers.map(square)`"));
            }
            TokenKind::Else => {
                return Err(Diagnostic::error("`else` without `if`", token.span)
                    .with_label("there is no `if` or presence block before this"));
            }
            _ => return Err(self.expected("an expression")),
        };
        Ok(Expression {
            kind,
            span: self.span_from(start),
        })
    }

    fn string_parts(&mut self, pieces: Vec<StringPiece>) -> Result<Vec<StringPart>> {
        let mut parts = Vec::new();
        for piece in pieces {
            match piece {
                StringPiece::Text(text) => parts.push(StringPart::Text(text)),
                StringPiece::Interpolation { tokens, span } => {
                    if tokens.len() == 1 {
                        return Err(Diagnostic::error("empty interpolation", span)
                            .with_label("expected an expression between the braces")
                            .with_help("write `\\{` for a literal brace"));
                    }
                    let mut inner = Parser::new(tokens);
                    let result = inner.expression().and_then(|expression| {
                        if inner.at_end() {
                            Ok(expression)
                        } else {
                            Err(inner.expected("`}` to end the interpolation"))
                        }
                    });
                    self.diagnostics.append(&mut inner.diagnostics);
                    parts.push(StringPart::Interpolation(result?));
                }
            }
        }
        Ok(parts)
    }

    fn condition(&mut self) -> Result<Expression> {
        self.with_no_block(true, |parser| parser.expression())
    }

    fn if_expression(&mut self) -> Result<Expression> {
        let start = self.expect(&TokenKind::If, "`if`")?.span.start;
        let condition = self.condition()?;
        if !self.at(&TokenKind::LeftBrace) {
            return Err(self
                .expected("`{` after the condition")
                .with_help("the body of `if` is always a block: `if condition { ... }`"));
        }
        let then_block = self.block()?;
        let else_branch = if self.next_after_newlines_is(&TokenKind::Else) {
            self.skip_newlines();
            self.advance();
            if self.at(&TokenKind::If) {
                Some(Box::new(self.if_expression()?))
            } else if self.at(&TokenKind::LeftBrace) {
                let block = self.block()?;
                let span = block.span;
                Some(Box::new(Expression {
                    kind: ExpressionKind::Block(block),
                    span,
                }))
            } else {
                return Err(self.expected("`{` or `if` after `else`"));
            }
        } else {
            None
        };
        Ok(Expression {
            kind: ExpressionKind::If {
                condition: Box::new(condition),
                then_block,
                else_branch,
            },
            span: self.span_from(start),
        })
    }

    fn match_expression(&mut self) -> Result<Expression> {
        let start = self.expect(&TokenKind::Match, "`match`")?.span.start;
        let subject = self.condition()?;
        let open = self
            .expect(&TokenKind::LeftBrace, "`{` to start the match arms")?
            .span;
        self.skip_newlines();
        let mut arms = Vec::new();
        self.with_no_block(false, |parser| {
            while !parser.at(&TokenKind::RightBrace) && !parser.at_end() {
                match parser
                    .match_arm()
                    .and_then(|arm| parser.end_of_statement("match arm").map(|()| arm))
                {
                    Ok(arm) => arms.push(arm),
                    Err(diagnostic) => parser.recover(diagnostic),
                }
            }
        });
        self.expect_closing(&TokenKind::RightBrace, open, "`}` to end the match")?;
        if arms.is_empty() {
            return Err(
                Diagnostic::error("match has no arms", self.span_from(start))
                    .with_label("expected at least one `pattern => value` arm"),
            );
        }
        Ok(Expression {
            kind: ExpressionKind::Match {
                subject: Box::new(subject),
                arms,
            },
            span: self.span_from(start),
        })
    }

    fn match_arm(&mut self) -> Result<MatchArm> {
        let pattern = self.pattern()?;
        let guard = if self.eat(&TokenKind::If) {
            Some(self.expression()?)
        } else {
            None
        };
        if !self.eat(&TokenKind::FatArrow) {
            let mut diagnostic = self.expected("`=>` after the pattern");
            if self.at(&TokenKind::Colon) || self.at(&TokenKind::Arrow) {
                diagnostic = diagnostic.with_help("match arms are written `pattern => value`");
            }
            return Err(diagnostic);
        }
        self.skip_newlines();
        let body = self.expression()?;
        Ok(MatchArm {
            span: pattern.span.to(body.span),
            pattern,
            guard,
            body,
        })
    }

    /// `with name = value, other = value { body }`, `with` being a word
    /// only there (`value.with(...)` copies stay what they were).
    fn with_expression(&mut self) -> Result<Expression> {
        let start = self.advance().span.start;
        let mut bindings = Vec::new();
        loop {
            let name = self.identifier("a name for the resource")?;
            self.expect(&TokenKind::Equal, "`=`")?;
            let value = self.condition()?;
            let close = closing_call(&name);
            bindings.push(WithBinding { name, value, close });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            self.skip_newlines();
        }
        if !self.at(&TokenKind::LeftBrace) {
            return Err(self.expected("`{` to start the block").with_help(
                "the resources are used in a block: `with file = open(path)! { ... }`",
            ));
        }
        let body = self.block()?;
        Ok(Expression {
            kind: ExpressionKind::With { bindings, body },
            span: self.span_from(start),
        })
    }

    fn for_expression(&mut self) -> Result<Expression> {
        let start = self.expect(&TokenKind::For, "`for`")?.span.start;
        let variable = self.identifier("a name for each item")?;
        self.expect(&TokenKind::In, "`in`")?;
        let iterable = self.condition()?;
        if !self.at(&TokenKind::LeftBrace) {
            return Err(self.expected("`{` to start the loop body"));
        }
        let body = self.block()?;
        Ok(Expression {
            kind: ExpressionKind::For {
                variable,
                iterable: Box::new(iterable),
                body,
            },
            span: self.span_from(start),
        })
    }

    // ----- Patterns ------------------------------------------------------

    /// A pattern, or several with `|` between them.
    fn pattern(&mut self) -> Result<Pattern> {
        let first = self.one_pattern()?;
        if !self.at(&TokenKind::Pipe) {
            return Ok(first);
        }
        let start = first.span.start;
        let mut patterns = vec![first];
        while self.eat(&TokenKind::Pipe) {
            self.skip_newlines();
            patterns.push(self.one_pattern()?);
        }
        Ok(Pattern {
            kind: PatternKind::AnyOf(patterns),
            span: self.span_from(start),
        })
    }

    fn one_pattern(&mut self) -> Result<Pattern> {
        let token = self.peek().clone();
        let start = token.span.start;
        let kind = match token.kind {
            TokenKind::Identifier(name) if name == "_" => {
                self.advance();
                PatternKind::Wildcard
            }
            TokenKind::LeftBracket => self.with_no_block(false, |parser| parser.list_pattern())?,
            TokenKind::Identifier(_)
                if self.nth_kind(1) == &TokenKind::Dot
                    && matches!(self.nth_kind(2), TokenKind::Identifier(_)) =>
            {
                // `Shape.Circle { radius }`, or `Shape.Empty` for any value of
                // that variant.
                let identifier = self.dotted_name("a pattern")?;
                if self.at(&TokenKind::LeftBrace) && !self.no_block {
                    self.destructure(identifier)?
                } else {
                    PatternKind::Destructure {
                        class: identifier,
                        fields: Vec::new(),
                        has_rest: true,
                    }
                }
            }
            TokenKind::Identifier(name) => {
                let identifier = self.identifier("a pattern")?;
                if self.at(&TokenKind::LeftParenthesis) {
                    if name != "Failure" {
                        return Err(Diagnostic::error(
                            format!("`{name}(...)` is not a pattern"),
                            identifier.span,
                        )
                        .with_label("only `Failure(...)` can be matched this way")
                        .with_help(format!(
                            "to match a class by its fields, write `{name} {{ field, .. }}`"
                        )));
                    }
                    let open = self.advance().span;
                    let inner = self.pattern()?;
                    self.expect_closing(&TokenKind::RightParenthesis, open, "`)`")?;
                    PatternKind::Failure(Box::new(inner))
                } else if self.at(&TokenKind::LeftBrace) && !self.no_block {
                    self.destructure(identifier)?
                } else {
                    PatternKind::Binding(name)
                }
            }
            TokenKind::Integer(_) | TokenKind::Float(_) | TokenKind::Minus => {
                self.number_pattern()?
            }
            TokenKind::String(pieces) => {
                self.advance();
                match pieces.as_slice() {
                    [StringPiece::Text(text)] => PatternKind::String(text.clone()),
                    _ => {
                        return Err(Diagnostic::error("a string pattern can't contain interpolation", token.span)
                            .with_label("pattern must be a plain string")
                            .with_help("bind the value and compare it in a guard: `text if text == \"...\" => ...`"));
                    }
                }
            }
            TokenKind::True => {
                self.advance();
                PatternKind::Bool(true)
            }
            TokenKind::False => {
                self.advance();
                PatternKind::Bool(false)
            }
            TokenKind::None => {
                self.advance();
                PatternKind::None
            }
            _ => return Err(self.expected("a pattern")),
        };
        Ok(Pattern {
            kind,
            span: self.span_from(start),
        })
    }

    fn signed_number(&mut self) -> Result<(TokenKind, Span)> {
        let start = self.peek().span.start;
        let negative = self.eat(&TokenKind::Minus);
        let token = self.advance().clone();
        let kind = match token.kind {
            TokenKind::Integer(value) if negative => TokenKind::Integer(-value),
            TokenKind::Float(value) if negative => TokenKind::Float(-value),
            kind @ (TokenKind::Integer(_) | TokenKind::Float(_)) => kind,
            _ => {
                self.position -= 1;
                return Err(self.expected("a number"));
            }
        };
        Ok((kind, self.span_from(start)))
    }

    fn number_pattern(&mut self) -> Result<PatternKind> {
        let (first, first_span) = self.signed_number()?;
        let inclusive = match self.peek_kind() {
            TokenKind::DotDot => false,
            TokenKind::DotDotEqual => true,
            _ => {
                return Ok(match first {
                    TokenKind::Integer(value) => PatternKind::Integer(value),
                    TokenKind::Float(value) => PatternKind::Float(Real(value)),
                    _ => unreachable!(),
                });
            }
        };
        self.advance();
        let (last, last_span) = self.signed_number()?;
        match (first, last) {
            (TokenKind::Integer(start), TokenKind::Integer(end)) => Ok(PatternKind::Range {
                start,
                end,
                inclusive,
            }),
            _ => Err(Diagnostic::error(
                "range patterns need whole numbers",
                first_span.to(last_span),
            )
            .with_label("use Int bounds here")),
        }
    }

    /// `[]`, `[first, second]`, `[first, ..rest]`, `[first, .., last]`.
    fn list_pattern(&mut self) -> Result<PatternKind> {
        let open = self.expect(&TokenKind::LeftBracket, "`[`")?.span;
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut rest: Option<ListRest> = None;
        self.skip_newlines();
        while !self.at(&TokenKind::RightBracket) {
            if self.at(&TokenKind::DotDot) {
                let span = self.advance().span;
                let name = match self.peek_kind() {
                    TokenKind::Identifier(name) if name != "_" => {
                        Some(self.identifier("a name for the other items")?)
                    }
                    TokenKind::Identifier(_) => {
                        self.advance();
                        None
                    }
                    _ => None,
                };
                if rest.is_some() {
                    return Err(Diagnostic::error("a list pattern has one `..`", span)
                        .with_label("a second `..`")
                        .with_help("two of them would not say which items each one takes"));
                }
                rest = Some(ListRest {
                    name,
                    span: self.span_from(span.start),
                });
            } else if rest.is_some() {
                after.push(self.pattern()?);
            } else {
                before.push(self.pattern()?);
            }
            self.skip_newlines();
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            self.skip_newlines();
        }
        self.expect_closing(
            &TokenKind::RightBracket,
            open,
            "`,` or `]` in the list pattern",
        )?;
        Ok(PatternKind::List {
            before,
            rest,
            after,
        })
    }

    /// Whether the statement here takes a value apart: a list pattern or
    /// `Name { ... }`, closed, then `=`.
    fn at_taking_apart(&self) -> bool {
        let mut ahead = 0;
        if let TokenKind::Identifier(_) = self.peek_kind() {
            ahead = 1;
            while self.nth_kind(ahead) == &TokenKind::Dot
                && matches!(self.nth_kind(ahead + 1), TokenKind::Identifier(_))
            {
                ahead += 2;
            }
            if self.nth_kind(ahead) != &TokenKind::LeftBrace {
                return false;
            }
        } else if !self.at(&TokenKind::LeftBracket) {
            return false;
        }
        let mut depth = 0usize;
        loop {
            match self.nth_kind(ahead) {
                TokenKind::LeftBrace | TokenKind::LeftBracket | TokenKind::LeftParenthesis => {
                    depth += 1
                }
                TokenKind::RightBrace | TokenKind::RightBracket | TokenKind::RightParenthesis => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return self.nth_kind(ahead + 1) == &TokenKind::Equal;
                    }
                }
                // Nothing a pattern holds: found early, so that long blocks
                // are not read twice.
                TokenKind::EndOfFile | TokenKind::Equal | TokenKind::If | TokenKind::For => {
                    return false;
                }
                _ => {}
            }
            ahead += 1;
        }
    }

    /// `Point { x, y } = point`: the statements for it (see
    /// [`crate::apart`]), of which the first is given and the others wait in
    /// `following`.
    fn taking_apart(&mut self) -> Result<Statement> {
        let pattern = self.pattern()?;
        self.expect(&TokenKind::Equal, "`=`")?;
        self.skip_newlines();
        let value = self.expression()?;
        if !self.lower_items {
            return Ok(crate::apart::as_written(pattern, value));
        }
        self.taken_apart += 1;
        let mut statements = crate::apart::lower(pattern, value, self.taken_apart)?.into_iter();
        let first = statements.next().expect("the value's own binding");
        self.following.extend(statements);
        Ok(first)
    }

    fn destructure(&mut self, class: Identifier) -> Result<PatternKind> {
        let open = self.expect(&TokenKind::LeftBrace, "`{`")?.span;
        let mut fields = Vec::new();
        let mut has_rest = false;
        self.skip_newlines();
        while !self.at(&TokenKind::RightBrace) {
            if self.at(&TokenKind::DotDot) {
                self.advance();
                has_rest = true;
                self.skip_newlines();
                if !self.at(&TokenKind::RightBrace) {
                    return Err(self
                        .expected("`}`")
                        .with_help("`..` must come last in a field pattern"));
                }
                break;
            }
            let name = self.identifier("a field name or `..`")?;
            let pattern = if self.eat(&TokenKind::Colon) {
                self.skip_newlines();
                Some(self.pattern()?)
            } else {
                None
            };
            fields.push(FieldPattern { name, pattern });
            self.skip_newlines();
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            self.skip_newlines();
        }
        self.expect_closing(
            &TokenKind::RightBrace,
            open,
            "`,` or `}` in the field pattern",
        )?;
        Ok(PatternKind::Destructure {
            class,
            fields,
            has_rest,
        })
    }
}

fn binary(operator: BinaryOperator, left: Expression, right: Expression) -> Expression {
    let span = left.span.to(right.span);
    Expression {
        kind: ExpressionKind::Binary {
            operator,
            left: Box::new(left),
            right: Box::new(right),
        },
        span,
    }
}

fn comparison_operator(kind: &TokenKind) -> Option<BinaryOperator> {
    Some(match kind {
        TokenKind::EqualEqual => BinaryOperator::Equal,
        TokenKind::BangEqual => BinaryOperator::NotEqual,
        TokenKind::Less => BinaryOperator::Less,
        TokenKind::LessEqual => BinaryOperator::LessOrEqual,
        TokenKind::Greater => BinaryOperator::Greater,
        TokenKind::GreaterEqual => BinaryOperator::GreaterOrEqual,
        _ => return None,
    })
}

fn double_optional(span: Span) -> Diagnostic {
    Diagnostic::error("an optional type can't be optional again", span)
        .with_label("`T??` is not allowed")
        .with_help("when \"absent\" needs a reason, return a failure instead: `T ! E`")
}

/// Spans for the `close()` calls the parser writes, past every source file.
static NEXT_CLOSE_SPAN: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(1 << 42);

/// `name.close()` for a resource of `with`, with spans of its own.
/// Fails unless `name` can name a C function.
fn check_c_name(name: &str, span: Span) -> Result<()> {
    let valid = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if valid {
        Ok(())
    } else {
        Err(
            Diagnostic::error(format!("`{name}` is not a C function's name"), span)
                .with_label("C names are letters, digits and `_`")
                .with_help("give the C name after `=`: `fun name(...) -> Int32 = \"c_name\"`"),
        )
    }
}

/// Gives each handle, struct and callback named in the foreign blocks of a
/// file its declaration, and checks what a foreign function may take and
/// give.
fn resolve_handles(program: &mut Program, diagnostics: &mut Vec<Diagnostic>) {
    let mut handles: HashMap<String, String> = HashMap::default();
    let mut structs: HashMap<String, Arc<ForeignStruct>> = HashMap::default();
    let mut callbacks: HashMap<String, Arc<ForeignCallback>> = HashMap::default();
    for item in &program.items {
        if let Item::Foreign(foreign) = item {
            let names = foreign
                .handles
                .iter()
                .map(|handle| &handle.name)
                .chain(foreign.structs.iter().map(|declared| &declared.name))
                .chain(foreign.callbacks.iter().map(|declared| &declared.name));
            for name in names {
                if ForeignType::from_name(&name.name).is_some() || name.name == "List" {
                    diagnostics.push(
                        Diagnostic::error(
                            format!("`{}` is a C type already", name.name),
                            name.span,
                        )
                        .with_label("pick another name"),
                    );
                }
            }
            for handle in &foreign.handles {
                handles.insert(handle.name.name.clone(), handle.release.clone());
            }
            for declared in &foreign.structs {
                structs.insert(declared.name.name.clone(), declared.clone());
                for (_, ty) in &declared.fields {
                    if !(ty.ty.is_scalar() && ty.handle.is_none() && ty.element.is_none())
                        || ty.optional
                    {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("a struct's field can't be a `{}`", ty.written()),
                                ty.span,
                            )
                            .with_label("not a number, Bool or Pointer")
                            .with_help(
                                "a struct's fields are numbers (`Int32`, `Float`...), `Bool` or `Pointer`",
                            ),
                        );
                    }
                }
            }
            for declared in &foreign.callbacks {
                callbacks.insert(declared.name.name.clone(), declared.clone());
                for (_, ty) in &declared.parameters {
                    if ty.out {
                        diagnostics.push(
                            Diagnostic::error("a callback has no `out` parameters", ty.span)
                                .with_label("take a `Pointer`"),
                        );
                    }
                    if !((ty.ty.is_scalar() || ty.ty == ForeignType::String)
                        && ty.handle.is_none()
                        && ty.element.is_none())
                    {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("a callback can't take a `{}`", ty.written()),
                                ty.span,
                            )
                            .with_label("not a number, Bool, String or Pointer")
                            .with_help(
                                "a callback takes numbers (`Int32`, `Float`...), `Bool`, `String` or `Pointer`",
                            ),
                        );
                    }
                }
                if let Some(ty) = &declared.result
                    && (!ty.ty.is_scalar() || ty.handle.is_some() || ty.optional)
                {
                    diagnostics.push(
                        Diagnostic::error(
                            format!("a callback can't give a `{}`", ty.written()),
                            ty.span,
                        )
                        .with_label("not a number, Bool or Pointer")
                        .with_help("a callback gives a number (`Int32`, `Float`...), `Bool` or `Pointer`, or nothing"),
                    );
                }
            }
        }
    }
    for item in &mut program.items {
        let Item::Foreign(foreign) = item else {
            continue;
        };
        for function in &mut foreign.functions {
            let count = function.parameters.len();
            let types = function
                .parameters
                .iter_mut()
                .map(|(_, ty)| ty)
                .chain(function.result.iter_mut())
                .enumerate();
            for (index, ty) in types {
                let is_result = index >= count;
                if let Some(element) = &ty.element {
                    if is_result {
                        diagnostics.push(
                            Diagnostic::error("a C function can't give a list", ty.span)
                                .with_label("C gives no length with an array")
                                .with_help("give a `Pointer` and read it with other C functions"),
                        );
                    }
                    let fits = matches!(
                        element.ty,
                        ForeignType::Float32 | ForeignType::Float | ForeignType::Pointer
                    ) || (element.ty.is_integer()
                        && element.handle.is_none()
                        && element.element.is_none());
                    if !fits || element.optional {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("a list of `{}` can't go to C", element.written()),
                                element.span,
                            )
                            .with_label("not a number or a Pointer")
                            .with_help(
                                "a list's elements are numbers or pointers: `List<Int32>`, `List<Float>`, `List<Pointer>`...",
                            ),
                        );
                    }
                    continue;
                }
                if let Some((name, release)) = &mut ty.handle {
                    let name = name.clone();
                    if let Some(found) = handles.get(name.as_str()) {
                        *release = found.clone();
                    } else if let Some(found) = structs.get(name.as_str()) {
                        ty.structure = Some(found.clone());
                        ty.ty = ForeignType::Struct;
                        ty.handle = None;
                    } else if let Some(found) = callbacks.get(name.as_str()) {
                        if is_result {
                            diagnostics.push(
                                Diagnostic::error("a C function can't give a callback", ty.span)
                                    .with_label("only Destrier functions are callbacks")
                                    .with_help("give a `Pointer`"),
                            );
                        }
                        ty.callback = Some(found.clone());
                        ty.ty = ForeignType::Callback;
                        ty.handle = None;
                    } else {
                        let names: Vec<&str> =
                            ForeignType::ALL.iter().map(|(name, _)| *name).collect();
                        diagnostics.push(
                        Diagnostic::error(
                            format!("`{name}` is not a C type a foreign function can use"),
                            ty.span,
                        )
                        .with_label("unknown C type")
                        .with_help(format!(
                            "use one of {}, `List<...>`, or a handle, struct or callback declared in a foreign block of this file: `handle {name} = \"release_function\"`",
                            names.join(", ")
                        )),
                    );
                    }
                }
                if ty.optional
                    && !matches!(
                        ty.ty,
                        ForeignType::String | ForeignType::Pointer | ForeignType::Handle
                    )
                {
                    diagnostics.push(
                        Diagnostic::error(
                            format!(
                                "a C `{}` can't be absent",
                                ty.written().trim_end_matches('?')
                            ),
                            ty.span,
                        )
                        .with_label("only pointers can be null")
                        .with_help("`?` goes after String, Pointer or a handle"),
                    );
                }
            }
            check_outs(function, diagnostics);
        }
    }
}

/// Checks that a function with `out` parameters gives a struct with a field
/// for each, of its name and type, and one named `result` for what C returns.
fn check_outs(function: &ForeignFunction, diagnostics: &mut Vec<Diagnostic>) {
    let outs: Vec<&(Identifier, ForeignTypeExpression)> = function
        .parameters
        .iter()
        .filter(|(_, ty)| ty.out)
        .collect();
    let Some((first, first_type)) = outs.first() else {
        return;
    };
    let help = "declare what the call gives: `struct Opened { result: Int32, database: Pointer }`, \
                `result` being what the C function returns, if anything, and the other fields \
                its `out` parameters";
    let Some(structure) = function
        .result
        .as_ref()
        .and_then(|result| result.structure.as_ref())
    else {
        let span = function
            .result
            .as_ref()
            .map_or(first.span, |result| result.span);
        diagnostics.push(
            Diagnostic::error(
                format!(
                    "`{}` has `out` parameters, so it gives a struct",
                    function.name.name
                ),
                span,
            )
            .with_label(format!("a struct with a field `{}` goes here", first.name))
            .with_help(help),
        );
        return;
    };
    for (name, ty) in &outs {
        let field = structure
            .fields
            .iter()
            .find(|(field, _)| field.name == name.name);
        if field.is_none_or(|(_, field)| field.written() != ty.written()) {
            diagnostics.push(
                Diagnostic::error(
                    format!(
                        "`{}` has no field `{}: {}`",
                        structure.name.name,
                        name.name,
                        ty.written()
                    ),
                    name.span,
                )
                .with_label("given nowhere")
                .with_help(help),
            );
        }
    }
    for (field, _) in &structure.fields {
        if field.name != "result" && !outs.iter().any(|(name, _)| name.name == field.name) {
            diagnostics.push(
                Diagnostic::error(
                    format!(
                        "nothing gives the field `{}` of `{}`",
                        field.name, structure.name.name
                    ),
                    first_type.span,
                )
                .with_label(format!("no `out {}` here", field.name))
                .with_help(help),
            );
        }
    }
}

/// Whether a block after `expression` makes it a call: a name, or names
/// joined by dots (`browser.div { ... }`).
fn is_callable_name(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Name(_) => true,
        ExpressionKind::Field { object, .. } => is_callable_name(object),
        _ => false,
    }
}

pub fn closing_call(name: &Identifier) -> Expression {
    let span = || {
        let start = NEXT_CLOSE_SPAN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Span::new(start, start)
    };
    let object = Expression {
        kind: ExpressionKind::Name(name.name.clone()),
        span: span(),
    };
    let callee = Expression {
        kind: ExpressionKind::Field {
            object: Box::new(object),
            field: Identifier {
                name: "close".to_string(),
                span: span(),
            },
        },
        span: span(),
    };
    Expression {
        kind: ExpressionKind::Call {
            callee: Box::new(callee),
            arguments: Vec::new(),
        },
        span: span(),
    }
}
