//! `dst format`: prints a program in the one Destrier style.
//!
//! There are no options. The style:
//!
//! - Four spaces of indentation, lines up to 100 columns.
//! - Argument, parameter and list brackets that do not fit on one line put
//!   one item per line, with a trailing comma. A long binary expression
//!   breaks after an operator, and a long method chain puts each `.call()`
//!   on its own line.
//! - A block, class or enum body that is written on one line stays on one
//!   line if it fits and holds a single statement or member; otherwise each
//!   statement or member goes on its own line. `match` arms always do.
//! - Blank lines between statements and declarations are kept, at most one
//!   in a row. Comments are kept: a comment on a line of its own stays on its
//!   own line, a comment after code stays after that code. A comment in the
//!   middle of an expression moves to its own line before the statement,
//!   except between the items of a list or the arguments of a call: those
//!   stay above their item, one item per line.
//! - Parentheses are only written where the meaning needs them.
//!
//! The formatter works on the syntax tree, so it only formats programs that
//! parse. It never changes what a program means: the tree of the output is
//! the tree of the input (tests check this for every case file).

use crate::diagnostic::Diagnostic;
use crate::lexer;
use crate::parser;
use crate::source::Span;
use crate::stable::HashSet;
use crate::syntax::*;
use std::cell::Cell;

/// Marks where a comment after code starts, until `align_comments`.
const COMMENT_MARKER: char = '\u{1}';

/// Comments after code on neighbouring lines start in the same column, one
/// space after the longest code; a line without such a comment ends the run.
fn align_comments(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = Vec::with_capacity(lines.len());
    let mut index = 0;
    while index < lines.len() {
        if !lines[index].contains(COMMENT_MARKER) {
            out.push(lines[index].to_string());
            index += 1;
            continue;
        }
        let mut end = index;
        while end < lines.len() && lines[end].contains(COMMENT_MARKER) {
            end += 1;
        }
        let column = lines[index..end]
            .iter()
            .map(|line| {
                line.split(COMMENT_MARKER)
                    .next()
                    .unwrap_or("")
                    .chars()
                    .count()
            })
            .max()
            .unwrap_or(0);
        for line in &lines[index..end] {
            let (code, comment) = line.split_once(COMMENT_MARKER).unwrap_or((line, ""));
            let padding = column - code.chars().count() + 1;
            out.push(format!("{code}{}{comment}", " ".repeat(padding)));
        }
        index = end;
    }
    out.join("\n")
}

/// The longest line the formatter aims for.
pub const WIDTH: usize = 100;
const INDENT: usize = 4;

/// Formats `text`, a whole `.dst` file. Fails with the parser's errors when
/// the file does not parse.
pub fn format(text: &str) -> Result<String, Vec<Diagnostic>> {
    let (program, diagnostics) = parser::parse_as_written(text);
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    Ok(format_program(&program, text))
}

/// Prints `program`, read as written from `text` and possibly changed since,
/// keeping the comments of `text`.
pub fn format_program(program: &Program, text: &str) -> String {
    let formatter = Formatter {
        text,
        comments: lexer::comments(text)
            .into_iter()
            .map(|span| Comment {
                span,
                used: Cell::new(false),
            })
            .collect(),
        types_on_one_line: Cell::new(false),
        private: program
            .private
            .iter()
            .map(|name| name.span)
            .chain(program.private_members.iter().map(|member| member.name))
            .collect(),
    };
    let doc = formatter.program(program);
    let mut out = align_comments(&render(&doc));
    // One newline at the end, none for an empty file.
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

// ----- Documents -----------------------------------------------------------
//
// The printer builds a document, which the renderer lays out in the given
// width: Wadler's "prettier printer", as Prettier does it.

#[derive(Clone, Debug)]
enum Doc {
    Text(String),
    /// A space, or a new line when its group is broken.
    Line,
    /// Nothing, or a new line when its group is broken.
    SoftLine,
    /// Always a new line; breaks every group around it.
    HardLine,
    /// Nothing; breaks every group around it.
    BreakParent,
    Concat(Vec<Doc>),
    /// Its new lines are indented one more step.
    Nest(Box<Doc>),
    /// Laid out flat if it fits, broken otherwise. The flag says it must
    /// break (it holds a hard line).
    Group(Box<Doc>, bool),
    /// The first text when the group is broken, the second when flat.
    IfBreak(&'static str, &'static str),
    /// The first document laid out flat if it fits, otherwise the second,
    /// broken.
    Choice(Box<Doc>, Box<Doc>),
}

fn text(value: impl Into<String>) -> Doc {
    Doc::Text(value.into())
}

fn concat(parts: Vec<Doc>) -> Doc {
    Doc::Concat(parts)
}

fn nest(doc: Doc) -> Doc {
    Doc::Nest(Box::new(doc))
}

fn group(doc: Doc) -> Doc {
    let broken = must_break(&doc);
    Doc::Group(Box::new(doc), broken)
}

fn must_break(doc: &Doc) -> bool {
    match doc {
        Doc::HardLine | Doc::BreakParent => true,
        Doc::Concat(parts) => parts.iter().any(must_break),
        Doc::Nest(inner) => must_break(inner),
        Doc::Group(_, broken) => *broken,
        Doc::Text(_) | Doc::Line | Doc::SoftLine | Doc::IfBreak(..) | Doc::Choice(..) => false,
    }
}

/// `items` separated by `separator`.
fn join(items: Vec<Doc>, separator: Vec<Doc>) -> Doc {
    let mut parts = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
        if index > 0 {
            parts.extend(separator.iter().cloned());
        }
        parts.push(item);
    }
    concat(parts)
}

/// `(a, b)`, or one item per line with a trailing comma.
fn bracketed(open: &str, items: Vec<Doc>, close: &str) -> Doc {
    if items.is_empty() {
        return text(format!("{open}{close}"));
    }
    group(concat(vec![
        text(open),
        nest(concat(vec![
            Doc::SoftLine,
            join(items, vec![text(","), Doc::Line]),
            Doc::IfBreak(",", ""),
        ])),
        Doc::SoftLine,
        text(close),
    ]))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Flat,
    Break,
}

fn render(doc: &Doc) -> String {
    let mut out = String::new();
    let mut column = 0usize;
    let mut stack: Vec<(usize, Mode, &Doc)> = vec![(0, Mode::Break, doc)];
    let newline = |out: &mut String, column: &mut usize, indent: usize| {
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('\n');
        out.push_str(&" ".repeat(indent));
        *column = indent;
    };
    while let Some((indent, mode, doc)) = stack.pop() {
        match doc {
            Doc::Text(value) => {
                out.push_str(value);
                // A string written over several lines ends a line inside.
                match value.rsplit_once('\n') {
                    Some((_, last)) => column = last.chars().count(),
                    None => column += value.chars().count(),
                }
            }
            Doc::Line => match mode {
                Mode::Flat => {
                    out.push(' ');
                    column += 1;
                }
                Mode::Break => newline(&mut out, &mut column, indent),
            },
            Doc::SoftLine => {
                if mode == Mode::Break {
                    newline(&mut out, &mut column, indent);
                }
            }
            Doc::HardLine => newline(&mut out, &mut column, indent),
            Doc::BreakParent => {}
            Doc::Concat(parts) => {
                for part in parts.iter().rev() {
                    stack.push((indent, mode, part));
                }
            }
            Doc::Nest(inner) => stack.push((indent + INDENT, mode, inner)),
            Doc::Group(inner, broken) => {
                let flat = mode == Mode::Flat
                    || (!broken
                        && fits(
                            WIDTH as isize - column as isize,
                            (indent, Mode::Flat, inner),
                            &stack,
                        ));
                let chosen = if flat { Mode::Flat } else { Mode::Break };
                stack.push((indent, chosen, inner));
            }
            Doc::IfBreak(broken, flat) => {
                let value = if mode == Mode::Break { broken } else { flat };
                out.push_str(value);
                column += value.len();
            }
            Doc::Choice(first, second) => {
                if mode == Mode::Flat
                    || fits(
                        WIDTH as isize - column as isize,
                        (indent, Mode::Flat, first),
                        &stack,
                    )
                {
                    stack.push((indent, Mode::Flat, first));
                } else {
                    stack.push((indent, Mode::Break, second));
                }
            }
        }
    }
    out
}

/// Whether `next`, then what follows it up to the next possible line break,
/// fits in `width` columns.
fn fits(mut width: isize, next: (usize, Mode, &Doc), rest: &[(usize, Mode, &Doc)]) -> bool {
    let mut local = vec![next];
    let mut rest_index = rest.len();
    loop {
        if width < 0 {
            return false;
        }
        let (indent, mode, doc) = match local.pop() {
            Some(item) => item,
            None => {
                if rest_index == 0 {
                    return true;
                }
                rest_index -= 1;
                rest[rest_index]
            }
        };
        match doc {
            Doc::Text(value) => match value.split_once('\n') {
                // Only its first line counts; the line ends inside it.
                Some((first, _)) => return width - first.chars().count() as isize >= 0,
                None => width -= value.chars().count() as isize,
            },
            Doc::Line => match mode {
                Mode::Flat => width -= 1,
                Mode::Break => return true,
            },
            Doc::SoftLine => {
                if mode == Mode::Break {
                    return true;
                }
            }
            Doc::HardLine => return true,
            Doc::BreakParent => {}
            Doc::Concat(parts) => {
                for part in parts.iter().rev() {
                    local.push((indent, mode, part));
                }
            }
            Doc::Nest(inner) => local.push((indent + INDENT, mode, inner)),
            Doc::Group(inner, broken) => {
                let mode = if *broken { Mode::Break } else { mode };
                local.push((indent, mode, inner));
            }
            Doc::IfBreak(broken, flat) => {
                let value = if mode == Mode::Break { broken } else { flat };
                width -= value.len() as isize;
            }
            Doc::Choice(first, second) => match mode {
                Mode::Flat => local.push((indent, mode, first)),
                Mode::Break => local.push((indent, mode, second)),
            },
        }
    }
}

// ----- The printer ---------------------------------------------------------

struct Comment {
    span: Span,
    used: Cell<bool>,
}

struct Formatter<'a> {
    text: &'a str,
    comments: Vec<Comment>,
    /// The name spans of declarations and members written `private`.
    private: HashSet<Span>,
    /// Set in a type that stays on one line: what a function returns (its
    /// parameters are laid over several lines instead) and the type
    /// arguments of a call.
    types_on_one_line: Cell<bool>,
}

/// How tightly an expression binds, loosest first (see the table at the top
/// of the parser).
mod level {
    /// `return`, `fail`, `if`, `match` and other expressions that are
    /// statements first: always in parentheses as an operand.
    pub const STATEMENT: u8 = 0;
    pub const CHOOSE: u8 = 1;
    pub const OR: u8 = 2;
    pub const AND: u8 = 3;
    pub const COMPARISON: u8 = 4;
    pub const PAIR: u8 = 5;
    pub const DEFAULT: u8 = 6;
    pub const RANGE: u8 = 7;
    pub const BIT_OR: u8 = 8;
    pub const BIT_XOR: u8 = 9;
    pub const BIT_AND: u8 = 10;
    pub const SHIFT: u8 = 11;
    pub const ADDITIVE: u8 = 12;
    pub const MULTIPLICATIVE: u8 = 13;
    pub const UNARY: u8 = 14;
    pub const POSTFIX: u8 = 15;
}

fn binary_level(operator: BinaryOperator) -> u8 {
    use BinaryOperator::*;
    match operator {
        Or => level::OR,
        And => level::AND,
        Equal | NotEqual | Less | LessOrEqual | Greater | GreaterOrEqual => level::COMPARISON,
        Pair => level::PAIR,
        Default => level::DEFAULT,
        RangeExclusive | RangeInclusive => level::RANGE,
        BitOr => level::BIT_OR,
        BitXor => level::BIT_XOR,
        BitAnd => level::BIT_AND,
        ShiftLeft | ShiftRight => level::SHIFT,
        Add | Subtract => level::ADDITIVE,
        Multiply | Divide | Remainder => level::MULTIPLICATIVE,
    }
}

fn expression_level(expression: &Expression) -> u8 {
    match &expression.kind {
        ExpressionKind::Choose { .. } => level::CHOOSE,
        ExpressionKind::Binary { operator, .. } => binary_level(*operator),
        ExpressionKind::Is { .. } => level::COMPARISON,
        ExpressionKind::Unary { .. } => level::UNARY,
        ExpressionKind::Integer(_)
        | ExpressionKind::BigInteger(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit
        | ExpressionKind::String(_)
        | ExpressionKind::Name(_)
        | ExpressionKind::TypeApplied { .. }
        | ExpressionKind::SelfValue
        | ExpressionKind::List(_)
        | ExpressionKind::Call { .. }
        | ExpressionKind::Field { .. }
        | ExpressionKind::Index { .. }
        | ExpressionKind::PassUp(_, _)
        | ExpressionKind::Partial { .. }
        | ExpressionKind::Foreign(_) => level::POSTFIX,
        ExpressionKind::Presence { .. }
        | ExpressionKind::If { .. }
        | ExpressionKind::Match { .. }
        | ExpressionKind::For { .. }
        | ExpressionKind::Block(_)
        | ExpressionKind::Atomic(_)
        | ExpressionKind::With { .. }
        | ExpressionKind::Return(_)
        | ExpressionKind::Fail(_) => level::STATEMENT,
        ExpressionKind::Spread(_) => level::UNARY,
    }
}

impl Formatter<'_> {
    fn slice(&self, span: Span) -> &str {
        &self.text[span.start..span.end]
    }

    fn is_multiline(&self, span: Span) -> bool {
        self.slice(span).contains('\n')
    }

    /// Whether there is an empty line between two positions.
    fn blank_between(&self, start: usize, end: usize) -> bool {
        start < end && self.text[start..end].matches('\n').count() >= 2
    }

    fn comment_doc(&self, comment: &Comment) -> Doc {
        comment.used.set(true);
        let body = self.slice(comment.span);
        if body.starts_with("//") {
            concat(vec![text(body), Doc::BreakParent])
        } else {
            text(body)
        }
    }

    /// Unused comments that start before `position`.
    fn comments_before(&self, position: usize) -> Vec<&Comment> {
        self.comments
            .iter()
            .filter(|comment| !comment.used.get() && comment.span.start < position)
            .collect()
    }

    /// The unused comment right after `position` on the same line, if any.
    fn trailing_comment(&self, position: usize) -> Option<&Comment> {
        self.comments.iter().find(|comment| {
            !comment.used.get()
                && comment.span.start >= position
                && !self.text[position..comment.span.start].contains('\n')
        })
    }

    /// Statements, members or arms, one per line, with their comments and
    /// the blank lines between them. `end` is where the enclosing body
    /// ends: comments before it that are left over go last.
    fn lines<T>(
        &self,
        items: &[T],
        span: impl Fn(&T) -> Span,
        print: impl Fn(&T) -> Doc,
        end: usize,
    ) -> Doc {
        let mut parts: Vec<Doc> = Vec::new();
        let mut previous_end: Option<usize> = None;
        let push = |parts: &mut Vec<Doc>, previous_end: Option<usize>, start: usize, doc: Doc| {
            if !parts.is_empty() {
                parts.push(Doc::HardLine);
                if let Some(previous) = previous_end
                    && self.blank_between(previous, start)
                {
                    parts.push(Doc::HardLine);
                }
            }
            parts.push(doc);
        };
        for item in items {
            let item_span = span(item);
            for comment in self.comments_before(item_span.start) {
                let doc = self.comment_doc(comment);
                push(&mut parts, previous_end, comment.span.start, doc);
                previous_end = Some(comment.span.end);
            }
            let doc = print(item);
            // Comments inside the item that no nested body took: before it.
            for comment in self.comments_before(item_span.end) {
                let doc = self.comment_doc(comment);
                push(&mut parts, previous_end, comment.span.start, doc);
                previous_end = Some(item_span.start);
            }
            push(&mut parts, previous_end, item_span.start, doc);
            previous_end = Some(item_span.end);
            if let Some(comment) = self.trailing_comment(item_span.end)
                && comment.span.start < end
            {
                let doc = self.comment_doc(comment);
                if let Some(last) = parts.last_mut() {
                    // The marker lets `align_comments` line up the comments
                    // of neighbouring lines.
                    *last = concat(vec![
                        std::mem::replace(last, Doc::BreakParent),
                        text(COMMENT_MARKER.to_string()),
                        doc,
                    ]);
                }
                previous_end = Some(comment.span.end);
            }
        }
        for comment in self.comments_before(end) {
            let doc = self.comment_doc(comment);
            push(&mut parts, previous_end, comment.span.start, doc);
            previous_end = Some(comment.span.end);
        }
        concat(parts)
    }

    /// A comment right after the `{` at or after `position`, on its line:
    /// it stays there.
    fn opening_comment(&self, position: usize) -> Option<Doc> {
        let open = position + self.text[position..].find('{')? + 1;
        let comment = self.trailing_comment(open)?;
        if !self.text[open..comment.span.start].trim().is_empty() {
            return None;
        }
        Some(self.comment_doc(comment))
    }

    /// Whether a comment starts between the items of a bracket that goes from
    /// `start` to `end`: neither inside one of them nor outside the bracket.
    fn comments_between(&self, start: usize, items: &[Span], end: usize) -> bool {
        self.comments.iter().any(|comment| {
            let at = comment.span.start;
            !comment.used.get()
                && start < at
                && at < end
                && !items.iter().any(|item| item.start <= at && at < item.end)
        })
    }

    /// Whether a comment starts inside `span`.
    fn has_comments(&self, span: Span) -> bool {
        self.comments.iter().any(|comment| {
            !comment.used.get() && span.start < comment.span.start && comment.span.start < span.end
        })
    }

    /// `{ ... }` around lines. It stays on one line when the source has it
    /// on one line, it has a single line, and it fits.
    fn body(&self, span: Span, count: usize, opening: Option<Doc>, lines: Doc) -> Doc {
        if count == 0
            && opening.is_none()
            && matches!(&lines, Doc::Concat(parts) if parts.is_empty())
        {
            return text("{}");
        }
        let keep_flat = count <= 1 && !self.is_multiline(span);
        let open = match opening {
            Some(comment) => concat(vec![text("{ "), comment]),
            None => text("{"),
        };
        group(concat(vec![
            open,
            nest(concat(vec![Doc::Line, lines])),
            Doc::Line,
            text("}"),
            if keep_flat {
                concat(Vec::new())
            } else {
                Doc::BreakParent
            },
        ]))
    }

    // ----- Declarations ----------------------------------------------------

    fn program(&self, program: &Program) -> Doc {
        // An enum is followed by the classes of its variants and the
        // functions of its methods: print them inside it.
        let mut entries: Vec<Entry> = Vec::new();
        let mut index = 0;
        while index < program.items.len() {
            let item = &program.items[index];
            index += 1;
            if let Item::Enum(enumeration) = item {
                let prefix = format!("{}.", enumeration.name.name);
                let mut members = Vec::new();
                while let Some(next) = program.items.get(index) {
                    let name = match next {
                        Item::Class(class) => &class.name.name,
                        Item::Function(function) => &function.name.name,
                        _ => break,
                    };
                    if !name.starts_with(&prefix) {
                        break;
                    }
                    members.push(next);
                    index += 1;
                }
                entries.push(Entry::Enum(enumeration, members));
            } else {
                entries.push(Entry::Item(item));
            }
        }
        self.lines(
            &entries,
            |entry| match entry {
                Entry::Enum(enumeration, _) => enumeration.span,
                Entry::Item(item) => item_span(item),
            },
            |entry| match entry {
                Entry::Enum(enumeration, members) => self.enumeration(enumeration, members),
                Entry::Item(item) => self.item(item),
            },
            self.text.len(),
        )
    }

    fn private(&self, name: &Identifier) -> Doc {
        if self.private.contains(&name.span) {
            text("private ")
        } else {
            concat(Vec::new())
        }
    }

    fn item(&self, item: &Item) -> Doc {
        match item {
            Item::Function(function) => concat(vec![
                self.private(&function.name),
                self.function(function, 0),
            ]),
            Item::Class(class) => concat(vec![self.private(&class.name), self.class(class)]),
            Item::TypeDeclaration(declaration) => concat(vec![
                self.private(&declaration.name),
                text(format!("type {}", declaration.name.name)),
                self.type_parameters(&declaration.type_parameters),
                text(" = "),
                self.type_expression(&declaration.value),
            ]),
            Item::Statement(statement) => self.statement(statement),
            Item::Import(import) => {
                let path: Vec<&str> = import.path.iter().map(|part| part.name.as_str()).collect();
                group(concat(vec![
                    text(format!(
                        "{}from {}{} import ",
                        if import.private { "private " } else { "" },
                        ".".repeat(import.level),
                        path.join(".")
                    )),
                    nest(join(
                        import
                            .names
                            .iter()
                            .map(|name| match &name.alias {
                                Some(alias) => text(format!("{} as {}", name.name, alias.name)),
                                None => text(&name.name),
                            })
                            .collect(),
                        vec![text(","), Doc::Line],
                    )),
                ]))
            }
            Item::Enum(enumeration) => self.enumeration(enumeration, &[]),
            Item::Database(database) => self.database(database),
            Item::Store(store) => {
                let mut parts = vec![
                    self.private(&store.name),
                    text(format!("store {}: ", store.name.name)),
                    self.type_expression(&store.value_type),
                ];
                if let Some(location) = &store.location {
                    parts.push(text(" on "));
                    parts.push(self.expression(location));
                }
                if let Some(limit) = &store.limit {
                    parts.push(text(" (limit = "));
                    parts.push(self.expression(limit));
                    parts.push(text(")"));
                }
                concat(parts)
            }
            Item::Redis(block) => self.redis(block),
            Item::Table(table) => self.table(table),
            Item::Migration(migration) => self.migration(migration),
            Item::Foreign(foreign) => self.foreign(foreign),
            Item::Annotated(annotated) => {
                let mut parts = Vec::new();
                for annotation in &annotated.annotations {
                    parts.push(text("@"));
                    parts.push(self.expression(annotation));
                    parts.push(Doc::HardLine);
                }
                parts.push(self.item(&annotated.item));
                concat(parts)
            }
            Item::App(app) => concat(vec![
                text(format!("{} = ", app.name.name)),
                self.expression(&Expression {
                    kind: ExpressionKind::Call {
                        callee: Box::new(app.callee.clone()),
                        arguments: app.arguments.clone(),
                    },
                    span: app.span,
                }),
            ]),
        }
    }

    /// `database Name on location { tables, views and triggers }`.
    fn database(&self, database: &Database) -> Doc {
        // `migrate on open` and `languages [...]` keep their place among
        // the members.
        enum Entry<'a> {
            Member(&'a DatabaseMember),
            MigrateOnOpen(Span),
            Languages(&'a Expression, Span),
        }
        let mut entries: Vec<Entry> = database.members.iter().map(Entry::Member).collect();
        let place = |entries: &Vec<Entry<'_>>, span: Span| {
            entries
                .iter()
                .position(|entry| {
                    let start = match entry {
                        Entry::Member(member) => member_span(member).start,
                        Entry::MigrateOnOpen(span) | Entry::Languages(_, span) => span.start,
                    };
                    start > span.start
                })
                .unwrap_or(entries.len())
        };
        if let Some(span) = database.migrate_on_open {
            let at = place(&entries, span);
            entries.insert(at, Entry::MigrateOnOpen(span));
        }
        if let Some((list, span)) = &database.languages {
            let at = place(&entries, *span);
            entries.insert(at, Entry::Languages(list, *span));
        }
        let span_of = |entry: &Entry| match entry {
            Entry::Member(member) => member_span(member),
            Entry::MigrateOnOpen(span) | Entry::Languages(_, span) => *span,
        };
        let opening = self.opening_comment(database.location.span.end);
        let lines = self.lines(
            &entries,
            span_of,
            |entry| match entry {
                Entry::Member(member) => self.database_member(member),
                Entry::MigrateOnOpen(_) => text("migrate on open"),
                Entry::Languages(list, _) => {
                    concat(vec![text("languages "), self.expression(list)])
                }
            },
            database.span.end,
        );
        concat(vec![
            self.private(&database.name),
            text(format!("database {} on ", database.name.name)),
            self.expression(&database.location),
            text(" "),
            self.body(database.span, 2, opening, lines),
        ])
    }

    /// `redis Name on location { keys }`, one key per line.
    fn redis(&self, block: &RedisBlock) -> Doc {
        let opening = self.opening_comment(block.location.span.end);
        let lines = self.lines(
            &block.keys,
            |key| key.span,
            |key| self.redis_key(key),
            block.span.end,
        );
        concat(vec![
            self.private(&block.name),
            text(format!("redis {} on ", block.name.name)),
            self.expression(&block.location),
            text(" "),
            self.body(block.span, 2, opening, lines),
        ])
    }

    /// `list Inbox(user: Int): Message`.
    fn redis_key(&self, key: &RedisKey) -> Doc {
        let mut parts = vec![text(format!("{} {}", key.kind.word(), key.name.name))];
        if !key.parameters.is_empty() {
            parts.push(self.parameters(&key.parameters));
        }
        if let Some(value_type) = &key.value_type {
            parts.push(text(": "));
            parts.push(self.type_expression(value_type));
        }
        concat(parts)
    }

    fn database_member(&self, member: &DatabaseMember) -> Doc {
        match member {
            DatabaseMember::Key(key) => self.redis_key(key),
            DatabaseMember::Table(table) => self.table(table),
            DatabaseMember::Listed(name) => text(format!("table {}", name.name)),
            DatabaseMember::View(view) => self.view(view),
            DatabaseMember::Trigger(trigger) => self.trigger(trigger),
        }
    }

    /// `view Name { "SQL" }`, on one line when it fits.
    fn view(&self, view: &View) -> Doc {
        let opening = self.opening_comment(view.name.span.end);
        concat(vec![
            text(format!("view {} ", view.name.name)),
            self.body(view.span, 1, opening, self.expression(&view.query)),
        ])
    }

    /// `trigger name after insert on Table { "SQL" }`, on one line when it
    /// fits.
    fn trigger(&self, trigger: &Trigger) -> Doc {
        let opening = self.opening_comment(trigger.table.span.end);
        concat(vec![
            text(format!(
                "trigger {} {} {} on {} ",
                trigger.name.name, trigger.timing.name, trigger.event.name, trigger.table.name
            )),
            self.body(trigger.span, 1, opening, self.expression(&trigger.body)),
        ])
    }

    /// `name: Type unique on delete cascade`.
    fn column(&self, column: &Column) -> Doc {
        let mut parts = match column.dimensions {
            // `embedding: Vector(1536)?`: the size inside the type.
            Some((size, _)) => {
                let field = &column.field;
                let optional = matches!(field.type_expression.kind, TypeKind::Optional(_));
                let base = match &field.type_expression.kind {
                    TypeKind::Optional(inner) => &inner.kind,
                    kind => kind,
                };
                let name = match base {
                    TypeKind::Named { name, .. } => name.name.as_str(),
                    _ => "Vector",
                };
                vec![
                    text(format!(
                        "{}: {name}({size}){}",
                        field.name.name,
                        if optional { "?" } else { "" }
                    )),
                    self.default_value(&field.default),
                ]
            }
            None => vec![self.field(&column.field)],
        };
        if let Some((distance, _)) = &column.index {
            parts.push(text(match distance {
                Some(distance) => format!(" (index = {})", distance.name),
                None => " (index)".to_string(),
            }));
        }
        if column.unique {
            parts.push(text(" unique"));
        }
        if let Some((action, _)) = column.on_delete {
            parts.push(text(format!(" on delete {}", action.word())));
        }
        if let Some(through) = &column.through {
            parts.push(text(format!(" through {}", through.name)));
        }
        if let Some(back) = &column.back {
            parts.push(text(format!(" back {}", back.name)));
        }
        concat(parts)
    }

    /// `migration Name { steps, data { ... } }`, one step per line.
    fn migration(&self, migration: &Migration) -> Doc {
        let mut entries: Vec<Option<&MigrationStep>> = migration.steps.iter().map(Some).collect();
        if migration.data.is_some() {
            entries.push(None);
        }
        let opening = self.opening_comment(migration.database.span.end);
        let lines = self.lines(
            &entries,
            |entry| match entry {
                Some(step) => step.span,
                None => migration.data.as_ref().expect("present").span,
            },
            |entry| match entry {
                Some(step) => self.migration_step(step),
                None => concat(vec![
                    text("data "),
                    self.block(migration.data.as_ref().expect("present")),
                ]),
            },
            migration.span.end,
        );
        concat(vec![
            text(format!("migration {} ", migration.database.name)),
            self.body(migration.span, 2, opening, lines),
        ])
    }

    fn foreign(&self, foreign: &Foreign) -> Doc {
        // Handles and functions, in the order written.
        let mut entries: Vec<(Span, String)> = foreign
            .handles
            .iter()
            .map(|handle| {
                (
                    handle.span,
                    format!("handle {} = {}", handle.name.name, quoted(&handle.release)),
                )
            })
            .collect();
        for declared in &foreign.structs {
            let fields: Vec<String> = declared
                .fields
                .iter()
                .map(|(name, ty)| format!("{}: {}", name.name, ty.written()))
                .collect();
            entries.push((
                declared.span,
                format!("struct {} {{ {} }}", declared.name.name, fields.join(", ")),
            ));
        }
        for declared in &foreign.callbacks {
            let parameters: Vec<String> = declared
                .parameters
                .iter()
                .map(|(name, ty)| format!("{}: {}", name.name, ty.written()))
                .collect();
            let mut line = format!("callback {}({})", declared.name.name, parameters.join(", "));
            if let Some(result) = &declared.result {
                line.push_str(&format!(" -> {}", result.written()));
            }
            entries.push((declared.span, line));
        }
        for function in &foreign.functions {
            let parameters: Vec<String> = function
                .parameters
                .iter()
                .map(|(name, ty)| format!("{}: {}", name.name, ty.written()))
                .collect();
            let mut line = format!(
                "{}fun {}({})",
                if function.pure { "pure " } else { "" },
                function.name.name,
                parameters.join(", ")
            );
            if let Some(result) = &function.result {
                line.push_str(&format!(" -> {}", result.written()));
            }
            if let Some(symbol) = &function.symbol {
                line.push_str(&format!(" = {}", quoted(symbol)));
            }
            entries.push((function.span, line));
        }
        entries.sort_by_key(|(span, _)| span.start);
        let opening = self.opening_comment(foreign.span.start);
        let lines = self.lines(
            &entries,
            |(span, _)| *span,
            |(_, line)| text(line.clone()),
            foreign.span.end,
        );
        concat(vec![
            text(format!("foreign {} ", quoted(&foreign.library))),
            self.body(foreign.span, entries.len(), opening, lines),
        ])
    }

    fn migration_step(&self, step: &MigrationStep) -> Doc {
        let mut parts = Vec::new();
        if step.destructive.is_some() {
            parts.push(text("destructive "));
        }
        parts.push(match &step.kind {
            StepKind::CreateTable(table) => concat(vec![text("create "), self.table(table)]),
            StepKind::DropTable(name) => text(format!("drop table {}", name.name)),
            StepKind::RenameTable { from, to } => {
                text(format!("rename table {} to {}", from.name, to.name))
            }
            StepKind::AddColumn {
                table,
                column,
                after,
            } => concat(vec![
                text(format!("add {}.", table.name)),
                self.column(column),
                match after {
                    Some(after) => text(format!(" after {}", after.name)),
                    None => concat(Vec::new()),
                },
            ]),
            StepKind::DropColumn { table, column } => {
                text(format!("drop {}.{}", table.name, column.name))
            }
            StepKind::RenameColumn { table, from, to } => text(format!(
                "rename {}.{} to {}",
                table.name, from.name, to.name
            )),
            StepKind::MoveColumn {
                table,
                column,
                after,
            } => text(format!(
                "move {}.{} after {}",
                table.name, column.name, after.name
            )),
            StepKind::ChangeColumn { table, column } => concat(vec![
                text(format!("change {}.", table.name)),
                self.column(column),
            ]),
            StepKind::AddUnique { table, key } => {
                text(format!("add unique {} {}", table.name, key.text()))
            }
            StepKind::DropUnique { table, key } => {
                text(format!("drop unique {} {}", table.name, key.text()))
            }
            StepKind::CreateView(view) => concat(vec![text("create "), self.view(view)]),
            StepKind::DropView(name) => text(format!("drop view {}", name.name)),
            StepKind::CreateTrigger(trigger) => {
                concat(vec![text("create "), self.trigger(trigger)])
            }
            StepKind::DropTrigger(name) => text(format!("drop trigger {}", name.name)),
        });
        concat(parts)
    }

    /// `table Name { columns }`, one column per line.
    fn table(&self, table: &Table) -> Doc {
        let opening = self.opening_comment(table.name.span.end);
        let mut entries: Vec<(Span, Doc)> = table
            .columns
            .iter()
            .map(|column| {
                (
                    column.field.name.span.to(column.field.type_expression.span),
                    self.column(column),
                )
            })
            .chain(
                table
                    .unique
                    .iter()
                    .map(|key| (key.span, text(format!("unique {}", key.text())))),
            )
            .collect();
        entries.sort_by_key(|(span, _)| span.start);
        let lines = self.lines(
            &entries,
            |(span, _)| *span,
            |(_, line)| line.clone(),
            table.span.end,
        );
        let count = entries.len().min(2);
        concat(vec![
            text(format!("table {} ", table.name.name)),
            self.body(table.span, count, opening, lines),
        ])
    }

    /// `fun name<T>(parameters) -> Type { body }`. `skip_type_parameters`
    /// leaves out an enum's own type parameters, which the parser copies
    /// onto its methods.
    fn function(&self, function: &Function, skip_type_parameters: usize) -> Doc {
        let name = function
            .name
            .name
            .rsplit('.')
            .next()
            .unwrap_or(&function.name.name);
        concat(vec![
            text(format!("fun {name}")),
            self.type_parameters(
                &function.type_parameters
                    [skip_type_parameters.min(function.type_parameters.len())..],
            ),
            self.parameters(&function.parameters),
            self.return_type(&function.return_type),
            if function.body.is_absent() {
                text("")
            } else {
                concat(vec![text(" "), self.block(&function.body)])
            },
        ])
    }

    fn type_parameters(&self, parameters: &[TypeParameterDeclaration]) -> Doc {
        if parameters.is_empty() {
            return concat(Vec::new());
        }
        let mut parts = vec![text("<")];
        for (index, parameter) in parameters.iter().enumerate() {
            if index > 0 {
                parts.push(text(", "));
            }
            parts.push(text(&parameter.name.name));
            if let Some(bound) = &parameter.bound {
                parts.push(text(": "));
                parts.push(self.type_expression(bound));
            }
        }
        parts.push(text(">"));
        concat(parts)
    }

    fn parameters(&self, parameters: &[Parameter]) -> Doc {
        let items = parameters
            .iter()
            .filter_map(|parameter| match parameter {
                Parameter::SelfParameter(_) => None,
                // An enum method's `self: Shape`, added by the parser.
                Parameter::Named { name, .. } if name.name == "self" => None,
                // A rest parameter: `...arguments: Arguments`.
                Parameter::Named {
                    name,
                    type_expression:
                        TypeExpression {
                            kind: TypeKind::Pack(pack),
                            ..
                        },
                    ..
                } => Some(text(format!("...{}: {}", name.name, pack.name))),
                Parameter::Named {
                    name,
                    type_expression,
                    default,
                } => Some(concat(vec![
                    text(format!("{}: ", name.name)),
                    self.type_expression(type_expression),
                    self.default_value(default),
                ])),
            })
            .collect();
        bracketed("(", items, ")")
    }

    fn return_type(&self, return_type: &Option<TypeExpression>) -> Doc {
        match return_type {
            Some(return_type) => concat(vec![
                text(" -> "),
                self.on_one_line(|| self.type_expression(return_type)),
            ]),
            None => concat(Vec::new()),
        }
    }

    fn class(&self, class: &Class) -> Doc {
        concat(vec![
            text(format!("class {}", class.name.name)),
            self.type_parameters(&class.type_parameters),
            text(" "),
            self.class_body(class, class.span, 0),
        ])
    }

    /// The fields and methods of a class or a variant, one per line, in
    /// source order.
    fn class_body(&self, class: &Class, span: Span, skip_type_parameters: usize) -> Doc {
        let mut members: Vec<Member> = class
            .fields
            .iter()
            .map(Member::Field)
            .chain(class.methods.iter().map(Member::Method))
            .collect();
        members.sort_by_key(|member| member.span().start);
        let count = members.len();
        let only_fields = class.methods.is_empty();
        let opening = self.opening_comment(class.name.span.end);
        let lines = self.lines(
            &members,
            Member::span,
            |member| match member {
                Member::Field(field) => self.field(field),
                Member::Method(method) => concat(vec![
                    self.private(&method.name),
                    self.function(method, skip_type_parameters),
                ]),
            },
            span.end,
        );
        // Several fields fit on one line only in a variant, where commas
        // may separate them.
        if only_fields && count <= 1 {
            self.body(span, count, opening, lines)
        } else {
            self.body(span, 2, opening, lines)
        }
    }

    fn field(&self, field: &Field) -> Doc {
        concat(vec![
            self.private(&field.name),
            text(if field.exposed { "expose " } else { "" }),
            text(format!("{}: ", field.name.name)),
            self.type_expression(&field.type_expression),
            self.default_value(&field.default),
        ])
    }

    /// ` = value` after a parameter or a field, or nothing.
    fn default_value(&self, default: &Option<Expression>) -> Doc {
        match default {
            Some(default) => concat(vec![text(" = "), self.expression(default)]),
            None => concat(Vec::new()),
        }
    }

    fn enumeration(&self, enumeration: &Enum, members: &[&Item]) -> Doc {
        let mut members: Vec<&Item> = members.to_vec();
        members.sort_by_key(|item| item_span(item).start);
        let skip = enumeration.type_parameters.len();
        let header = concat(vec![
            self.private(&enumeration.name),
            text(format!("enum {}", enumeration.name.name)),
            self.type_parameters(&enumeration.type_parameters),
            text(" "),
        ]);
        let simple = members.iter().all(|item| {
            matches!(item, Item::Class(class) if class.fields.is_empty() && class.methods.is_empty())
        });
        if simple
            && !members.is_empty()
            && !self.is_multiline(enumeration.span)
            && !self.has_comments(enumeration.span)
        {
            let names = members
                .iter()
                .map(|item| match item {
                    Item::Class(class) => text(variant_name(&class.name.name)),
                    _ => unreachable!("checked above"),
                })
                .collect();
            return concat(vec![
                header,
                group(concat(vec![
                    text("{"),
                    nest(concat(vec![
                        Doc::Line,
                        join(names, vec![Doc::IfBreak("", ","), Doc::Line]),
                    ])),
                    Doc::Line,
                    text("}"),
                ])),
            ]);
        }
        let opening = self.opening_comment(enumeration.name.span.end);
        let lines = self.lines(
            &members,
            |item| item_span(item),
            |item| match item {
                Item::Class(class) => self.variant(class, skip),
                Item::Function(function) => self.function(function, skip),
                _ => unreachable!("an enum holds classes and functions"),
            },
            enumeration.span.end,
        );
        concat(vec![header, self.body(enumeration.span, 2, opening, lines)])
    }

    fn variant(&self, class: &Class, skip: usize) -> Doc {
        let name = text(variant_name(&class.name.name));
        if class.fields.is_empty() && class.methods.is_empty() {
            return name;
        }
        if class.methods.is_empty()
            && !self.is_multiline(class.span)
            && !self.has_comments(class.span)
        {
            // `Rectangle { width: Float, height: Float }`
            let fields = class.fields.iter().map(|field| self.field(field)).collect();
            return concat(vec![
                name,
                text(" "),
                group(concat(vec![
                    text("{"),
                    nest(concat(vec![
                        Doc::Line,
                        join(fields, vec![Doc::IfBreak("", ","), Doc::Line]),
                    ])),
                    Doc::Line,
                    text("}"),
                ])),
            ]);
        }
        concat(vec![
            name,
            text(" "),
            self.class_body(class, class.span, skip),
        ])
    }

    // ----- Types -----------------------------------------------------------

    /// `<String, List<Int>>`, or one type per line when it doesn't fit.
    fn type_arguments(&self, arguments: &[TypeExpression]) -> Doc {
        let types = arguments
            .iter()
            .map(|argument| self.type_at(argument, 0))
            .collect();
        if self.types_on_one_line.get() {
            concat(vec![text("<"), join(types, vec![text(", ")]), text(">")])
        } else {
            bracketed("<", types, ">")
        }
    }

    fn on_one_line(&self, write: impl FnOnce() -> Doc) -> Doc {
        let before = self.types_on_one_line.replace(true);
        let doc = write();
        self.types_on_one_line.set(before);
        doc
    }

    fn type_expression(&self, type_expression: &TypeExpression) -> Doc {
        self.type_at(type_expression, 0)
    }

    /// A type where at least `minimum` binds: 0 any type, 1 no `!`, 2 no
    /// `&`, 3 a single type (`T?` included). A function type, whose return
    /// type runs to the right, is in parentheses anywhere but at 0.
    fn type_at(&self, type_expression: &TypeExpression, minimum: u8) -> Doc {
        let own = match &type_expression.kind {
            TypeKind::Fallible { .. } => 0,
            TypeKind::Intersection(..) => 1,
            TypeKind::Optional(_) => 2,
            TypeKind::Function { .. } => 0,
            TypeKind::Named { .. } | TypeKind::Unit | TypeKind::Shape(_) | TypeKind::Pack(_) => 3,
        };
        let doc = match &type_expression.kind {
            TypeKind::Named { name, arguments } => {
                if arguments.is_empty() {
                    text(&name.name)
                } else {
                    concat(vec![text(&name.name), self.type_arguments(arguments)])
                }
            }
            TypeKind::Unit => text("()"),
            TypeKind::Pack(name) => text(format!("...{}", name.name)),
            TypeKind::Shape(members) => self.shape(type_expression.span, members),
            TypeKind::Intersection(left, right) => concat(vec![
                self.type_at(left, 1),
                text(" & "),
                self.type_at(right, 2),
            ]),
            TypeKind::Optional(inner) => concat(vec![self.type_at(inner, 2), text("?")]),
            TypeKind::Fallible { success, error } => concat(vec![
                self.type_at(success, 1),
                text(" ! "),
                self.type_at(error, 1),
            ]),
            TypeKind::Function {
                parameters,
                return_type,
            } => {
                let parameters = parameters
                    .iter()
                    .map(|parameter| match &parameter.name {
                        Some(name) => concat(vec![
                            text(format!("{}: ", name.name)),
                            self.type_at(&parameter.type_expression, 0),
                        ]),
                        None => self.type_at(&parameter.type_expression, 0),
                    })
                    .collect();
                concat(vec![
                    bracketed("(", parameters, ")"),
                    text(" -> "),
                    self.on_one_line(|| self.type_at(return_type, 0)),
                ])
            }
        };
        let needs_parentheses = own < minimum
            || (minimum > 0 && matches!(type_expression.kind, TypeKind::Function { .. }));
        if needs_parentheses {
            concat(vec![text("("), doc, text(")")])
        } else {
            doc
        }
    }

    /// `{ name: String, fun greeting() -> String }`
    fn shape(&self, span: Span, members: &[ShapeMember]) -> Doc {
        if members.is_empty() {
            return text("{}");
        }
        let docs: Vec<Doc> = members
            .iter()
            .map(|member| match member {
                ShapeMember::Field(field) => self.field(field),
                ShapeMember::Method(method) => concat(vec![
                    text(format!("fun {}", method.name.name)),
                    self.parameters(&method.parameters),
                    self.return_type(&method.return_type),
                ]),
            })
            .collect();
        let keep_flat = !self.is_multiline(span);
        group(concat(vec![
            text("{"),
            nest(concat(vec![
                Doc::Line,
                join(docs, vec![Doc::IfBreak("", ","), Doc::Line]),
            ])),
            Doc::Line,
            text("}"),
            if keep_flat {
                concat(Vec::new())
            } else {
                Doc::BreakParent
            },
        ]))
    }

    // ----- Statements ------------------------------------------------------

    fn block(&self, block: &Block) -> Doc {
        self.block_in(block, false)
    }

    /// A block; `broken` puts its statements on their own lines even when
    /// it could stay on one line.
    fn block_in(&self, block: &Block, broken: bool) -> Doc {
        let opening = self.opening_comment(block.span.start);
        let lines = self.lines(
            &block.statements,
            statement_span,
            |statement| self.statement(statement),
            block.span.end,
        );
        let count = if broken { 2 } else { block.statements.len() };
        self.body(block.span, count, opening, lines)
    }

    fn statement(&self, statement: &Statement) -> Doc {
        if let Some((pattern, value)) = crate::apart::written(statement) {
            return concat(vec![
                self.pattern(pattern),
                text(" = "),
                self.expression(value),
            ]);
        }
        match statement {
            Statement::Binding {
                name,
                type_expression,
                value,
                ..
            } => {
                let mut parts = vec![text(&name.name)];
                if let Some(type_expression) = type_expression {
                    parts.push(text(": "));
                    parts.push(self.type_expression(type_expression));
                }
                parts.push(text(" = "));
                parts.push(self.expression(value));
                concat(parts)
            }
            Statement::Expression(expression) => self.expression(expression),
            Statement::Function(function) => self.function(function, 0),
        }
    }

    // ----- Expressions -----------------------------------------------------

    fn expression(&self, expression: &Expression) -> Doc {
        self.expression_at(expression, level::STATEMENT)
    }

    /// The expression, in parentheses when it binds looser than `minimum`.
    fn expression_at(&self, expression: &Expression, minimum: u8) -> Doc {
        let doc = self.expression_doc(expression);
        if expression_level(expression) < minimum {
            concat(vec![text("("), doc, text(")")])
        } else {
            doc
        }
    }

    fn expression_doc(&self, expression: &Expression) -> Doc {
        match &expression.kind {
            // A literal a fix wrote has no text of its own (an empty span).
            ExpressionKind::Integer(value) if expression.span.start == expression.span.end => {
                text(value.to_string())
            }
            ExpressionKind::Float(value) if expression.span.start == expression.span.end => {
                let written = value.0.to_string();
                text(if written.contains(['.', 'e', 'i', 'N']) {
                    written
                } else {
                    format!("{written}.0")
                })
            }
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_) => text(self.slice(expression.span)),
            ExpressionKind::Bool(value) => text(value.to_string()),
            ExpressionKind::None => text("none"),
            ExpressionKind::Unit => text("()"),
            ExpressionKind::String(parts) => self.string(expression.span, parts),
            ExpressionKind::Name(name) => text(name),
            ExpressionKind::TypeApplied { name, types } => concat(vec![
                text(&name.name),
                self.on_one_line(|| self.type_arguments(types)),
            ]),
            ExpressionKind::SelfValue => text("self"),
            ExpressionKind::List(items) => {
                let docs = |formatter: &Self| {
                    items
                        .iter()
                        .map(|item| formatter.expression(item))
                        .collect::<Vec<_>>()
                };
                let spans: Vec<Span> = items.iter().map(|item| item.span).collect();
                if self.comments_between(expression.span.start, &spans, expression.span.end) {
                    let inside = self.lines(
                        items,
                        |item| item.span,
                        |item| concat(vec![self.expression(item), text(",")]),
                        expression.span.end,
                    );
                    return concat(vec![
                        text("["),
                        nest(concat(vec![Doc::HardLine, inside])),
                        Doc::HardLine,
                        text("]"),
                    ]);
                }
                bracketed("[", docs(self), "]")
            }
            ExpressionKind::Unary { operator, operand } => concat(vec![
                text(operator.symbol()),
                // `-(-x)`, not `--x`.
                self.expression_at(
                    operand,
                    if matches!(operand.kind, ExpressionKind::Unary { .. }) {
                        level::POSTFIX
                    } else {
                        level::UNARY
                    },
                ),
            ]),
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => self.binary(*operator, left, right),
            ExpressionKind::Call { .. } | ExpressionKind::Field { .. } => self.chain(expression),
            ExpressionKind::Index { object, index } => concat(vec![
                self.expression_at(object, level::POSTFIX),
                text("["),
                self.expression(index),
                text("]"),
            ]),
            ExpressionKind::PassUp(inner, operator) => concat(vec![
                self.expression_at(inner, level::POSTFIX),
                text(operator.symbol()),
            ]),
            ExpressionKind::Presence {
                subject,
                test,
                then_block,
                else_block,
                ..
            } => {
                // As with `if`: when the whole of it spans several lines,
                // so does each block, and one written on one line stays
                // there only if all of it fits (else the first block could
                // stay flat and the second break, and the next run break
                // both).
                let laid = |broken: bool| {
                    let mut parts = vec![
                        self.expression_at(subject, level::POSTFIX),
                        text(format!("{} ", test.symbol())),
                        self.block_in(then_block, broken),
                    ];
                    if let Some(block) = else_block {
                        parts.push(text(" else "));
                        parts.push(self.block_in(block, broken));
                    }
                    concat(parts)
                };
                if else_block.is_none() {
                    laid(false)
                } else if self.is_multiline(expression.span) || self.has_comments(expression.span) {
                    laid(true)
                } else {
                    Doc::Choice(Box::new(laid(false)), Box::new(laid(true)))
                }
            }
            ExpressionKind::Choose {
                subject,
                test,
                when_present,
                when_absent,
                ..
            } => group(concat(vec![
                // The test stays on the subject's line: a line may start with
                // `:` but not with `?` or `!`, which would end the statement.
                self.expression_at(subject, level::OR),
                text(format!(" {}", test.symbol())),
                nest(concat(vec![
                    Doc::Line,
                    self.expression_at(when_present, level::OR),
                    Doc::Line,
                    text(": "),
                    self.right_operand(when_absent, level::CHOOSE),
                ])),
            ])),
            ExpressionKind::Is { value, pattern } => concat(vec![
                self.expression_at(value, level::COMPARISON + 1),
                text(" is "),
                self.pattern(pattern),
            ]),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                // When the whole `if ... else ...` spans several lines, so
                // does each of its blocks; one written on one line stays
                // there only if all of it fits.
                let else_branch = else_branch.as_deref();
                if else_branch.is_none() {
                    self.if_chain(condition, then_block, None, false)
                } else if self.is_multiline(expression.span) || self.has_comments(expression.span) {
                    self.if_chain(condition, then_block, else_branch, true)
                } else {
                    Doc::Choice(
                        Box::new(self.if_chain(condition, then_block, else_branch, false)),
                        Box::new(self.if_chain(condition, then_block, else_branch, true)),
                    )
                }
            }
            ExpressionKind::Match { subject, arms } => {
                let opening = self.opening_comment(subject.span.end);
                let lines = self.lines(
                    arms,
                    |arm| arm.span,
                    |arm| self.arm(arm),
                    expression.span.end,
                );
                concat(vec![
                    text("match "),
                    self.head(subject),
                    text(" "),
                    if arms.is_empty() {
                        text("{}")
                    } else {
                        self.body(expression.span, 2, opening, lines)
                    },
                ])
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => concat(vec![
                text(format!("for {} in ", variable.name)),
                self.head(iterable),
                text(" "),
                self.block(body),
            ]),
            ExpressionKind::Block(block) => self.block(block),
            ExpressionKind::Atomic(block) => concat(vec![text("atomic "), self.block(block)]),
            ExpressionKind::With { bindings, body } => {
                let mut parts = vec![text("with ")];
                for (index, binding) in bindings.iter().enumerate() {
                    if index > 0 {
                        parts.push(text(", "));
                    }
                    parts.push(text(format!("{} = ", binding.name.name)));
                    parts.push(self.head(&binding.value));
                }
                parts.push(text(" "));
                parts.push(self.block(body));
                concat(parts)
            }
            ExpressionKind::Return(value) => match value {
                Some(value) => concat(vec![text("return "), self.expression(value)]),
                None => text("return"),
            },
            ExpressionKind::Fail(value) => concat(vec![text("fail "), self.expression(value)]),
            ExpressionKind::Spread(value) => concat(vec![text("..."), self.expression(value)]),
            ExpressionKind::Partial { function, .. } => text(function),
            ExpressionKind::Foreign(call) => text(&call.symbol),
        }
    }

    /// `if condition { ... } else if ... { ... } else { ... }`
    fn if_chain(
        &self,
        condition: &Expression,
        then_block: &Block,
        else_branch: Option<&Expression>,
        broken: bool,
    ) -> Doc {
        let mut parts = vec![
            text("if "),
            self.head(condition),
            text(" "),
            self.block_in(then_block, broken),
        ];
        if let Some(branch) = else_branch {
            parts.push(text(" else "));
            parts.push(match &branch.kind {
                ExpressionKind::Block(block) => self.block_in(block, broken),
                ExpressionKind::If {
                    condition,
                    then_block,
                    else_branch,
                } => self.if_chain(condition, then_block, else_branch.as_deref(), broken),
                _ => self.expression(branch),
            });
        }
        concat(parts)
    }

    /// The last operand: `fail` and `return` reach to the end of the
    /// expression, so they need no parentheses there (`x ?? fail "no"`).
    fn right_operand(&self, expression: &Expression, minimum: u8) -> Doc {
        if matches!(
            expression.kind,
            ExpressionKind::Fail(_) | ExpressionKind::Return(_)
        ) {
            self.expression(expression)
        } else {
            self.expression_at(expression, minimum)
        }
    }

    /// The condition of `if`, the subject of `match` or the iterable of
    /// `for`: an `if`, `match` or `for` there keeps its parentheses.
    fn head(&self, expression: &Expression) -> Doc {
        self.expression_at(expression, level::CHOOSE)
    }

    fn arm(&self, arm: &MatchArm) -> Doc {
        let mut parts = vec![self.pattern(&arm.pattern)];
        if let Some(guard) = &arm.guard {
            parts.push(text(" if "));
            parts.push(self.expression(guard));
        }
        parts.push(text(" => "));
        parts.push(self.expression(&arm.body));
        concat(parts)
    }

    /// `left op right`, breaking after the operator when too long.
    fn binary(&self, operator: BinaryOperator, left: &Expression, right: &Expression) -> Doc {
        let own = binary_level(operator);
        let (left_minimum, right_minimum) = match operator {
            // Right-grouping.
            BinaryOperator::Default => (own + 1, own),
            // Not chainable.
            BinaryOperator::Equal
            | BinaryOperator::NotEqual
            | BinaryOperator::Less
            | BinaryOperator::LessOrEqual
            | BinaryOperator::Greater
            | BinaryOperator::GreaterOrEqual
            | BinaryOperator::RangeExclusive
            | BinaryOperator::RangeInclusive
            | BinaryOperator::Pair => (own + 1, own + 1),
            _ => (own, own + 1),
        };
        // `(n - 1)..n`: arithmetic inside a range keeps parentheses, for
        // the reader.
        let (left_minimum, right_minimum) = match operator {
            BinaryOperator::RangeExclusive | BinaryOperator::RangeInclusive => {
                (level::UNARY, level::UNARY)
            }
            _ => (left_minimum, right_minimum),
        };
        if matches!(
            operator,
            BinaryOperator::RangeExclusive | BinaryOperator::RangeInclusive
        ) {
            return concat(vec![
                self.expression_at(left, left_minimum),
                text(operator.symbol()),
                self.expression_at(right, right_minimum),
            ]);
        }
        // `a + b - c`: one group, so that a long chain breaks after every
        // operator.
        let mut operands = vec![(operator, right)];
        let mut first = left;
        if left_minimum == own {
            while let ExpressionKind::Binary {
                operator: inner,
                left: inner_left,
                right: inner_right,
            } = &first.kind
            {
                if binary_level(*inner) != own {
                    break;
                }
                operands.push((*inner, inner_right));
                first = inner_left;
            }
        }
        operands.reverse();
        let mut rest = Vec::new();
        let count = operands.len();
        for (index, (operator, operand)) in operands.into_iter().enumerate() {
            rest.push(text(format!(" {}", operator.symbol())));
            rest.push(Doc::Line);
            rest.push(if index + 1 == count {
                self.right_operand(operand, right_minimum)
            } else {
                self.expression_at(operand, right_minimum)
            });
        }
        group(concat(vec![
            self.expression_at(first, left_minimum),
            nest(concat(rest)),
        ]))
    }

    /// Calls and fields. A chain of two or more method calls puts each
    /// `.method(...)` on its own line when it does not fit.
    fn chain(&self, expression: &Expression) -> Doc {
        // Unwind `a.b(x).c(y)` into the base `a` and its links.
        let mut links: Vec<&Expression> = Vec::new();
        let mut current = expression;
        loop {
            match &current.kind {
                ExpressionKind::Call { callee, .. } => {
                    links.push(current);
                    current = callee;
                }
                ExpressionKind::Field { object, .. } => {
                    links.push(current);
                    current = object;
                }
                _ => break,
            }
        }
        links.reverse();
        let base = self.expression_at(current, level::POSTFIX);
        let calls = links
            .windows(2)
            .filter(|pair| {
                matches!(pair[0].kind, ExpressionKind::Field { .. })
                    && matches!(pair[1].kind, ExpressionKind::Call { .. })
            })
            .count();
        let breakable = calls >= 2;
        let mut parts = vec![base];
        let mut rest = Vec::new();
        for link in links {
            match &link.kind {
                ExpressionKind::Call { arguments, .. } => {
                    let doc = self.arguments(arguments, link.span.end);
                    if breakable && !rest.is_empty() {
                        rest.push(doc);
                    } else {
                        parts.push(doc);
                    }
                }
                ExpressionKind::Field { field, .. } => {
                    let doc = text(format!(".{}", field.name));
                    if breakable {
                        rest.push(Doc::SoftLine);
                        rest.push(doc);
                    } else {
                        parts.push(doc);
                    }
                }
                _ => unreachable!("links are calls and fields"),
            }
        }
        if rest.is_empty() {
            return concat(parts);
        }
        group(concat(vec![concat(parts), nest(concat(rest))]))
    }

    /// `(a, b)`, and the block after it, of a call that ends at `end`.
    fn arguments(&self, arguments: &[Argument], end: usize) -> Doc {
        // A block after the call: `div(classes = "page") { ... }`, and
        // `header { ... }` with no other argument.
        if let [rest @ .., last] = arguments
            && last
                .name
                .as_ref()
                .is_some_and(|name| name.name == crate::items::BLOCK_ARGUMENT)
            && let ExpressionKind::Block(block) = &last.value.kind
        {
            let block_start = block.span.start;
            let block = self.block(block);
            if rest.is_empty() {
                return concat(vec![text(" "), block]);
            }
            return concat(vec![self.arguments(rest, block_start), text(" "), block]);
        }
        // A lone `match`, `if` or `for` argument hugs the parentheses:
        // `print(match x {` ... `})`.
        if let [argument] = arguments
            && argument.name.is_none()
            && matches!(
                argument.value.kind,
                ExpressionKind::Match { .. }
                    | ExpressionKind::If { .. }
                    | ExpressionKind::For { .. }
            )
        {
            return concat(vec![text("("), self.expression(&argument.value), text(")")]);
        }
        let span = |argument: &Argument| Span {
            start: argument
                .name
                .as_ref()
                .map_or(argument.value.span.start, |name| name.span.start),
            end: argument.value.span.end,
        };
        let print = |argument: &Argument| match &argument.name {
            Some(name) => concat(vec![
                text(format!("{} = ", name.name)),
                self.expression(&argument.value),
            ]),
            None => self.expression(&argument.value),
        };
        let spans: Vec<Span> = arguments.iter().map(span).collect();
        if let Some(first) = spans.first()
            && let Some(open) = self.text[..first.start].rfind('(')
            && self.comments_between(open, &spans, end)
        {
            let inside = self.lines(
                arguments,
                span,
                |argument| concat(vec![print(argument), text(",")]),
                end,
            );
            return concat(vec![
                text("("),
                nest(concat(vec![Doc::HardLine, inside])),
                Doc::HardLine,
                text(")"),
            ]);
        }
        bracketed("(", arguments.iter().map(print).collect(), ")")
    }

    /// A string literal: as written when it has no interpolation, else its
    /// text re-escaped around the formatted expressions.
    fn string(&self, span: Span, parts: &[StringPart]) -> Doc {
        if parts.iter().all(|part| matches!(part, StringPart::Text(_))) && span.start != span.end {
            return text(self.slice(span));
        }
        // A string written over several lines keeps its line breaks.
        let spans_lines = self.slice(span).contains('\n');
        let mut out = vec![text("\"")];
        for part in parts {
            match part {
                StringPart::Text(value) => {
                    let mut escaped = String::new();
                    for character in value.chars() {
                        match character {
                            '\n' if spans_lines => escaped.push('\n'),
                            '\n' => escaped.push_str("\\n"),
                            '\t' => escaped.push_str("\\t"),
                            '\r' => escaped.push_str("\\r"),
                            '"' => escaped.push_str("\\\""),
                            '\\' => escaped.push_str("\\\\"),
                            '{' => escaped.push_str("\\{"),
                            other => escaped.push(other),
                        }
                    }
                    out.push(text(escaped));
                }
                StringPart::Interpolation(inner) => {
                    // Never broken across lines.
                    let inner = render_flat(&self.expression(inner));
                    out.push(text(format!("{{{inner}}}")));
                }
            }
        }
        out.push(text("\""));
        concat(out)
    }

    fn pattern(&self, pattern: &Pattern) -> Doc {
        match &pattern.kind {
            PatternKind::Wildcard => text("_"),
            PatternKind::Binding(name) => text(name),
            PatternKind::Integer(_)
            | PatternKind::Float(_)
            | PatternKind::String(_)
            | PatternKind::Range { .. } => text(self.slice(pattern.span)),
            PatternKind::Bool(value) => text(value.to_string()),
            PatternKind::None => text("none"),
            PatternKind::Failure(inner) => {
                concat(vec![text("Failure("), self.pattern(inner), text(")")])
            }
            PatternKind::AnyOf(patterns) => {
                let items = patterns.iter().map(|item| self.pattern(item)).collect();
                group(nest(join(items, vec![text(" |"), Doc::Line])))
            }
            PatternKind::List {
                before,
                rest,
                after,
            } => {
                let mut items: Vec<Doc> = before.iter().map(|item| self.pattern(item)).collect();
                if let Some(rest) = rest {
                    items.push(match &rest.name {
                        Some(name) => text(format!("..{}", name.name)),
                        None => text(".."),
                    });
                }
                items.extend(after.iter().map(|item| self.pattern(item)));
                if items.is_empty() {
                    return text("[]");
                }
                group(concat(vec![
                    text("["),
                    nest(concat(vec![
                        Doc::SoftLine,
                        join(items, vec![text(","), Doc::Line]),
                        Doc::IfBreak(",", ""),
                    ])),
                    Doc::SoftLine,
                    text("]"),
                ]))
            }
            PatternKind::Destructure {
                class,
                fields,
                has_rest,
            } => {
                let mut items: Vec<Doc> = fields
                    .iter()
                    .map(|field| match &field.pattern {
                        Some(inner) => concat(vec![
                            text(format!("{}: ", field.name.name)),
                            self.pattern(inner),
                        ]),
                        None => text(&field.name.name),
                    })
                    .collect();
                if *has_rest {
                    items.push(text(".."));
                }
                if fields.is_empty() && *has_rest {
                    // `Shape.Empty` is `Shape.Empty { .. }`.
                    return text(&class.name);
                }
                if items.is_empty() {
                    return text(format!("{} {{}}", class.name));
                }
                // One field per line when the pattern does not fit; `..`
                // takes no trailing comma.
                let trailing = if *has_rest { "" } else { "," };
                group(concat(vec![
                    text(format!("{} {{", class.name)),
                    nest(concat(vec![
                        Doc::Line,
                        join(items, vec![text(","), Doc::Line]),
                        Doc::IfBreak(trailing, ""),
                    ])),
                    Doc::Line,
                    text("}"),
                ]))
            }
        }
    }
}

/// A document laid out on one line.
fn render_flat(doc: &Doc) -> String {
    let mut out = String::new();
    let mut stack = vec![doc];
    while let Some(doc) = stack.pop() {
        match doc {
            Doc::Text(value) => out.push_str(value),
            Doc::Line => out.push(' '),
            Doc::SoftLine | Doc::BreakParent => {}
            Doc::HardLine => out.push(' '),
            Doc::Concat(parts) => stack.extend(parts.iter().rev()),
            Doc::Nest(inner) | Doc::Group(inner, _) => stack.push(inner),
            Doc::IfBreak(_, flat) => out.push_str(flat),
            Doc::Choice(first, _) => stack.push(first),
        }
    }
    out
}

enum Entry<'a> {
    Item(&'a Item),
    /// An enum with the classes of its variants and the functions of its
    /// methods.
    Enum(&'a Enum, Vec<&'a Item>),
}

enum Member<'a> {
    Field(&'a Field),
    Method(&'a Function),
}

impl Member<'_> {
    fn span(&self) -> Span {
        match self {
            Member::Field(field) => field.name.span.to(field.type_expression.span),
            Member::Method(method) => method.span,
        }
    }
}

fn variant_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// A plain string literal holding `value`.
fn quoted(value: &str) -> String {
    let mut out = String::from("\"");
    for character in value.chars() {
        match character {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn item_span(item: &Item) -> Span {
    match item {
        Item::Function(function) => function.span,
        Item::Class(class) => class.span,
        Item::Enum(enumeration) => enumeration.span,
        Item::TypeDeclaration(declaration) => declaration.span,
        Item::Statement(statement) => statement_span(statement),
        Item::Import(import) => import.span,
        Item::Database(database) => database.span,
        Item::Table(table) => table.span,
        Item::Migration(migration) => migration.span,
        Item::Foreign(foreign) => foreign.span,
        Item::Annotated(annotated) => annotated.span,
        Item::App(app) => app.span,
        Item::Store(store) => store.span,
        Item::Redis(block) => block.span,
    }
}

fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::Binding { span, .. } => *span,
        Statement::Expression(expression) => expression.span,
        Statement::Function(function) => function.span,
    }
}

fn member_span(member: &DatabaseMember) -> Span {
    match member {
        DatabaseMember::Table(table) => table.span,
        DatabaseMember::Listed(name) => name.span,
        DatabaseMember::View(view) => view.span,
        DatabaseMember::Trigger(trigger) => trigger.span,
        DatabaseMember::Key(key) => key.span,
    }
}
