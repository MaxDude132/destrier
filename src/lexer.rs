//! Turns source text into tokens.
//!
//! Newlines matter in Destrier because they end statements, so the lexer emits
//! [`TokenKind::Newline`] tokens. Runs of blank lines and comments collapse into
//! one newline, and newlines inside `(...)` and `[...]` are dropped because a
//! statement clearly continues while a bracket is open. Continuation after a
//! trailing binary operator is handled by the parser, which knows whether `<`
//! or `>` is an operator or a type bracket.
//!
//! String literals are lexed into pieces: plain text and interpolations. Each
//! interpolation `{expression}` is lexed recursively into its own token list,
//! which the parser turns into an expression.

use crate::diagnostic::Diagnostic;
use crate::source::Span;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Identifier(String),
    Integer(i64),
    /// An integer literal too big for 64 bits, as its decimal digits.
    BigInteger(String),
    Float(f64),
    String(Vec<StringPiece>),

    // Keywords
    Fun,
    Class,
    Type,
    If,
    Else,
    Match,
    For,
    In,
    Return,
    Fail,
    True,
    False,
    None,
    Is,
    SelfValue,

    // Brackets
    LeftParenthesis,
    RightParenthesis,
    LeftBrace,
    RightBrace,
    LeftBracket,
    RightBracket,

    // Punctuation and operators
    Comma,
    Dot,
    DotDot,
    DotDotEqual,
    /// `...`, before an argument pack.
    Ellipsis,
    /// `@`, before an annotation.
    At,
    Colon,
    Arrow,
    FatArrow,
    Equal,
    EqualEqual,
    BangEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    AndAnd,
    OrOr,
    Bang,
    Question,
    QuestionQuestion,
    Ampersand,
    Pipe,
    Caret,

    Newline,
    EndOfFile,
}

/// A piece of a string literal.
#[derive(Clone, Debug, PartialEq)]
pub enum StringPiece {
    Text(String),
    /// The tokens between `{` and `}`, ending with an `EndOfFile` token.
    Interpolation {
        tokens: Vec<Token>,
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    /// True when whitespace, a comment, or the start of the input comes
    /// directly before this token. Used to tell `value?` (touching) from
    /// `value ? a : b` (spaced).
    pub space_before: bool,
}

impl TokenKind {
    /// How the token is written in error messages, for example "`)`" or "a new line".
    pub fn describe(&self) -> String {
        match self {
            TokenKind::Identifier(name) => format!("name `{name}`"),
            TokenKind::Integer(value) => format!("number `{value}`"),
            TokenKind::BigInteger(digits) => format!("number `{digits}`"),
            TokenKind::Float(value) => format!("number `{value}`"),
            TokenKind::String(_) => "a string".to_string(),
            TokenKind::Newline => "a new line".to_string(),
            TokenKind::EndOfFile => "the end of the file".to_string(),
            other => format!("`{}`", other.symbol()),
        }
    }

    /// The source spelling of fixed tokens (keywords and punctuation).
    pub fn symbol(&self) -> &'static str {
        match self {
            TokenKind::Fun => "fun",
            TokenKind::Class => "class",
            TokenKind::Type => "type",
            TokenKind::If => "if",
            TokenKind::Else => "else",
            TokenKind::Match => "match",
            TokenKind::For => "for",
            TokenKind::In => "in",
            TokenKind::Return => "return",
            TokenKind::Fail => "fail",
            TokenKind::True => "true",
            TokenKind::False => "false",
            TokenKind::None => "none",
            TokenKind::Is => "is",
            TokenKind::SelfValue => "self",
            TokenKind::LeftParenthesis => "(",
            TokenKind::RightParenthesis => ")",
            TokenKind::LeftBrace => "{",
            TokenKind::RightBrace => "}",
            TokenKind::LeftBracket => "[",
            TokenKind::RightBracket => "]",
            TokenKind::Comma => ",",
            TokenKind::Dot => ".",
            TokenKind::DotDot => "..",
            TokenKind::DotDotEqual => "..=",
            TokenKind::Ellipsis => "...",
            TokenKind::At => "@",
            TokenKind::Colon => ":",
            TokenKind::Arrow => "->",
            TokenKind::FatArrow => "=>",
            TokenKind::Equal => "=",
            TokenKind::EqualEqual => "==",
            TokenKind::BangEqual => "!=",
            TokenKind::Less => "<",
            TokenKind::LessEqual => "<=",
            TokenKind::Greater => ">",
            TokenKind::GreaterEqual => ">=",
            TokenKind::Plus => "+",
            TokenKind::Minus => "-",
            TokenKind::Star => "*",
            TokenKind::Slash => "/",
            TokenKind::Percent => "%",
            TokenKind::AndAnd => "&&",
            TokenKind::OrOr => "||",
            TokenKind::Bang => "!",
            TokenKind::Question => "?",
            TokenKind::QuestionQuestion => "??",
            TokenKind::Ampersand => "&",
            TokenKind::Pipe => "|",
            TokenKind::Caret => "^",
            TokenKind::Newline => "new line",
            TokenKind::EndOfFile => "end of file",
            TokenKind::Identifier(_)
            | TokenKind::Integer(_)
            | TokenKind::BigInteger(_)
            | TokenKind::Float(_)
            | TokenKind::String(_) => "",
        }
    }
}

/// Whether a word is reserved, so that it cannot be a name.
pub fn is_keyword(word: &str) -> bool {
    keyword(word).is_some()
}

fn keyword(word: &str) -> Option<TokenKind> {
    Some(match word {
        "fun" => TokenKind::Fun,
        "class" => TokenKind::Class,
        "type" => TokenKind::Type,
        "if" => TokenKind::If,
        "else" => TokenKind::Else,
        "match" => TokenKind::Match,
        "for" => TokenKind::For,
        "in" => TokenKind::In,
        "return" => TokenKind::Return,
        "fail" => TokenKind::Fail,
        "true" => TokenKind::True,
        "false" => TokenKind::False,
        "none" => TokenKind::None,
        "is" => TokenKind::Is,
        "self" => TokenKind::SelfValue,
        _ => return None,
    })
}

impl fmt::Display for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            TokenKind::Identifier(name) => write!(formatter, "Identifier {name}"),
            TokenKind::Integer(value) => write!(formatter, "Integer {value}"),
            TokenKind::BigInteger(digits) => write!(formatter, "Integer {digits}"),
            TokenKind::Float(value) => write!(formatter, "Float {value:?}"),
            TokenKind::String(pieces) => {
                write!(formatter, "String")?;
                for piece in pieces {
                    match piece {
                        StringPiece::Text(text) => write!(formatter, " {text:?}")?,
                        StringPiece::Interpolation { tokens, .. } => {
                            write!(formatter, " {{")?;
                            for token in tokens {
                                if token.kind != TokenKind::EndOfFile {
                                    write!(formatter, " [{token}]")?;
                                }
                            }
                            write!(formatter, " }}")?;
                        }
                    }
                }
                Ok(())
            }
            TokenKind::Newline => write!(formatter, "Newline"),
            TokenKind::EndOfFile => write!(formatter, "EndOfFile"),
            other => write!(formatter, "{}", other.symbol()),
        }
    }
}

/// Lexes a whole source file. Always returns a token list ending with
/// `EndOfFile`, plus any errors found along the way.
pub fn lex(text: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    let mut lexer = Lexer::new(text, 0, false);
    lexer.run();
    (lexer.tokens, lexer.diagnostics)
}

/// Like [`lex`], for code the compiler writes itself: a name may contain
/// `#` after its first character, so that it can never be one written in
/// a source file (`filter#`).
pub fn lex_generated(text: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    let mut lexer = Lexer::new(text, 0, false);
    lexer.generated = true;
    lexer.run();
    (lexer.tokens, lexer.diagnostics)
}

/// Where every comment of `text` is (`// ...` up to the end of its line, or
/// `/* ... */`), in order. Comments are not tokens; the formatter needs them.
pub fn comments(text: &str) -> Vec<Span> {
    let mut lexer = Lexer::new(text, 0, false);
    lexer.run();
    lexer.comments
}

struct Lexer<'a> {
    text: &'a str,
    position: usize,
    tokens: Vec<Token>,
    diagnostics: Vec<Diagnostic>,
    /// Open brackets, with where they were opened.
    open_brackets: Vec<(char, Span)>,
    /// When true, the lexer is inside `{...}` in a string and stops at the
    /// unmatched closing brace.
    interpolation: bool,
    space_before: bool,
    /// Where each comment is, for the formatter.
    comments: Vec<Span>,
    /// Whether names may contain `#` (see [`lex_generated`]).
    generated: bool,
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str, position: usize, interpolation: bool) -> Self {
        Lexer {
            text,
            position,
            tokens: Vec::new(),
            diagnostics: Vec::new(),
            open_brackets: Vec::new(),
            interpolation,
            space_before: true,
            comments: Vec::new(),
            generated: false,
        }
    }

    fn peek(&self) -> Option<char> {
        self.text[self.position..].chars().next()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.text[self.position..].chars().nth(offset)
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.position += character.len_utf8();
        Some(character)
    }

    fn push(&mut self, kind: TokenKind, start: usize) {
        self.tokens.push(Token {
            kind,
            span: Span::new(start, self.position),
            space_before: self.space_before,
        });
        self.space_before = false;
    }

    fn error(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    fn inside_parenthesis_or_bracket(&self) -> bool {
        matches!(self.open_brackets.last(), Some(('(', _)) | Some(('[', _)))
    }

    fn run(&mut self) {
        while let Some(character) = self.peek() {
            let start = self.position;
            match character {
                ' ' | '\t' | '\r' => {
                    self.bump();
                    self.space_before = true;
                }
                '\n' => {
                    if self.interpolation {
                        // The string was never closed; the string lexer reports it.
                        return;
                    }
                    self.bump();
                    self.space_before = true;
                    let after_newline = matches!(
                        self.tokens.last().map(|token| &token.kind),
                        None | Some(TokenKind::Newline)
                    );
                    if !self.inside_parenthesis_or_bracket() && !after_newline {
                        self.push(TokenKind::Newline, start);
                        self.space_before = true;
                    }
                }
                '/' if self.peek_at(1) == Some('/') => {
                    while let Some(next) = self.peek() {
                        if next == '\n' {
                            break;
                        }
                        self.bump();
                    }
                    let end = self.text[start..self.position].trim_end().len() + start;
                    self.comments.push(Span::new(start, end));
                    self.space_before = true;
                }
                '/' if self.peek_at(1) == Some('*') => {
                    self.block_comment();
                    self.comments.push(Span::new(start, self.position));
                }
                '"' => self.string(),
                'r' if self.raw_string_hashes().is_some() => self.raw_string(),
                '0'..='9' => self.number(),
                'a'..='z' | 'A'..='Z' | '_' => self.identifier(),
                '}' if self.interpolation && self.open_brackets.is_empty() => {
                    // End of `{...}` inside a string.
                    self.push(TokenKind::EndOfFile, start);
                    return;
                }
                _ => self.punctuation(character),
            }
        }
        if !self.interpolation {
            if !matches!(
                self.tokens.last().map(|token| &token.kind),
                None | Some(TokenKind::Newline)
            ) {
                let end = self.position;
                self.tokens.push(Token {
                    kind: TokenKind::Newline,
                    span: Span::at(end),
                    space_before: true,
                });
            }
            self.push(TokenKind::EndOfFile, self.position);
        }
    }

    fn block_comment(&mut self) {
        let start = self.position;
        self.position += 2;
        let mut depth = 1;
        while depth > 0 {
            match self.peek() {
                None => {
                    self.error(
                        Diagnostic::error(
                            "unterminated block comment",
                            Span::new(start, start + 2),
                        )
                        .with_label("this comment is never closed")
                        .with_help("close it with `*/`"),
                    );
                    return;
                }
                Some('*') if self.peek_at(1) == Some('/') => {
                    self.position += 2;
                    depth -= 1;
                }
                Some('/') if self.peek_at(1) == Some('*') => {
                    self.position += 2;
                    depth += 1;
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
        self.space_before = true;
    }

    fn identifier(&mut self) {
        let start = self.position;
        while let Some(character) = self.peek() {
            if character.is_ascii_alphanumeric()
                || character == '_'
                || (character == '#' && self.generated)
            {
                self.bump();
            } else {
                break;
            }
        }
        let word = &self.text[start..self.position];
        let kind = keyword(word).unwrap_or_else(|| TokenKind::Identifier(word.to_string()));
        self.push(kind, start);
    }

    /// `0xff`, `0b1010`, `0o17`: an `Int` written in base 16, 2 or 8.
    fn number_in_base(&mut self, base: u32) {
        let start = self.position;
        self.bump();
        self.bump();
        let digits_at = self.position;
        while matches!(self.peek(), Some(digit) if digit.is_ascii_alphanumeric() || digit == '_') {
            self.bump();
        }
        let digits = &self.text[digits_at..self.position];
        if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(base)) {
            let name = match base {
                16 => "hexadecimal digits (0 to 9, a to f)",
                8 => "octal digits (0 to 7)",
                _ => "binary digits (0 and 1)",
            };
            self.error(
                Diagnostic::error("invalid number", Span::new(start, self.position)).with_label(
                    format!("`{}` is followed by {name}", &self.text[start..digits_at]),
                ),
            );
            self.push(TokenKind::Integer(0), start);
            return;
        }
        let kind = match i64::from_str_radix(digits, base) {
            Ok(value) => TokenKind::Integer(value),
            // Too big for 64 bits: its decimal digits, least significant
            // first while they are worked out.
            Err(_) => {
                let mut decimal: Vec<u32> = vec![0];
                for digit in digits.chars() {
                    let mut carry = digit.to_digit(base).unwrap_or(0);
                    for place in &mut decimal {
                        let value = *place * base + carry;
                        *place = value % 10;
                        carry = value / 10;
                    }
                    while carry > 0 {
                        decimal.push(carry % 10);
                        carry /= 10;
                    }
                }
                TokenKind::BigInteger(
                    decimal
                        .iter()
                        .rev()
                        .filter_map(|digit| char::from_digit(*digit, 10))
                        .collect(),
                )
            }
        };
        self.push(kind, start);
    }

    fn number(&mut self) {
        let start = self.position;
        if self.peek() == Some('0') {
            match self.peek_at(1) {
                Some('x') => return self.number_in_base(16),
                Some('b') => return self.number_in_base(2),
                Some('o') => return self.number_in_base(8),
                _ => {}
            }
        }
        while matches!(self.peek(), Some('0'..='9')) {
            self.bump();
        }
        // `1.5` is a float, but `1..5` is a range and `1.to_string()` a method call.
        let mut is_float = self.peek() == Some('.') && matches!(self.peek_at(1), Some('0'..='9'));
        if is_float {
            self.bump();
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        // An exponent: `1.5e3`, `2e-8`, `6.02E+23`. The number is a `Float`.
        if matches!(self.peek(), Some('e' | 'E')) {
            let digits_at = match self.peek_at(1) {
                Some('+' | '-') => 2,
                _ => 1,
            };
            if matches!(self.peek_at(digits_at), Some('0'..='9')) {
                is_float = true;
                for _ in 0..digits_at {
                    self.bump();
                }
                while matches!(self.peek(), Some('0'..='9')) {
                    self.bump();
                }
            }
        }
        let digits = &self.text[start..self.position];
        if let Some(next) = self.peek()
            && (next.is_ascii_alphabetic() || next == '_')
        {
            let mut end = self.position;
            for character in self.text[self.position..].chars() {
                if character.is_ascii_alphanumeric() || character == '_' {
                    end += character.len_utf8();
                } else {
                    break;
                }
            }
            self.error(
                Diagnostic::error("invalid number", Span::new(start, end))
                    .with_label("a number can't be followed directly by letters")
                    .with_help("names can't start with a digit"),
            );
            self.position = end;
            self.push(TokenKind::Integer(0), start);
            return;
        }
        let kind = if is_float {
            let value: f64 = digits.parse().expect("digits form a valid float");
            if value.is_infinite() {
                self.error(
                    Diagnostic::error("number too large", Span::new(start, self.position))
                        .with_label("this is larger than the largest `Float`"),
                );
            }
            TokenKind::Float(value)
        } else {
            // An `Int` has no largest value.
            match digits.parse::<i64>() {
                Ok(value) => TokenKind::Integer(value),
                Err(_) => TokenKind::BigInteger(digits.trim_start_matches('0').to_string()),
            }
        };
        self.push(kind, start);
    }

    fn string(&mut self) {
        let start = self.position;
        let space_before = self.space_before;
        self.bump(); // opening quote
        let mut pieces = Vec::new();
        let mut text = String::new();
        loop {
            let Some(character) = self.peek() else {
                self.unterminated_string(start);
                break;
            };
            match character {
                '"' => {
                    self.bump();
                    break;
                }
                // A string may span lines; it holds its line breaks and
                // indentation as written.
                '\\' => {
                    let escape_start = self.position;
                    self.bump();
                    match self.bump() {
                        Some('n') => text.push('\n'),
                        Some('t') => text.push('\t'),
                        Some('r') => text.push('\r'),
                        Some('"') => text.push('"'),
                        Some('\\') => text.push('\\'),
                        Some('{') => text.push('{'),
                        None => {
                            self.unterminated_string(start);
                            break;
                        }
                        Some(other) => {
                            self.error(
                                Diagnostic::error(
                                    format!("unknown escape sequence `\\{other}`"),
                                    Span::new(escape_start, self.position),
                                )
                                .with_label("not a valid escape")
                                .with_help(
                                    "the escapes are \\n, \\r, \\t, \\\", \\\\ and \\{ (a literal brace)",
                                ),
                            );
                        }
                    }
                }
                '{' => {
                    if !text.is_empty() {
                        pieces.push(StringPiece::Text(std::mem::take(&mut text)));
                    }
                    let open = self.position;
                    self.bump();
                    let mut inner = Lexer::new(self.text, self.position, true);
                    inner.generated = self.generated;
                    inner.run();
                    self.diagnostics.append(&mut inner.diagnostics);
                    self.position = inner.position;
                    if self.peek() == Some('}') {
                        self.bump();
                    } else {
                        // Hit a new line or the end of the file inside the braces.
                        self.error(
                            Diagnostic::error("unterminated interpolation", Span::new(open, open + 1))
                                .with_label("this `{` is never closed")
                                .with_help("close the interpolation with `}`, or write `\\{` for a literal brace"),
                        );
                        self.position = self.text[self.position..]
                            .find('\n')
                            .map_or(self.text.len(), |offset| self.position + offset);
                        let mut tokens = inner.tokens;
                        tokens.push(Token {
                            kind: TokenKind::EndOfFile,
                            span: Span::at(self.position),
                            space_before: true,
                        });
                        pieces.push(StringPiece::Interpolation {
                            tokens,
                            span: Span::new(open, self.position),
                        });
                        break;
                    }
                    pieces.push(StringPiece::Interpolation {
                        tokens: inner.tokens,
                        span: Span::new(open, self.position),
                    });
                }
                _ => {
                    self.bump();
                    text.push(character);
                }
            }
        }
        if !text.is_empty() || pieces.is_empty() {
            pieces.push(StringPiece::Text(text));
        }
        self.space_before = space_before;
        self.push(TokenKind::String(pieces), start);
    }

    /// At `r"` or `r#"` (any number of `#`): the number of `#`.
    fn raw_string_hashes(&self) -> Option<usize> {
        let mut hashes = 0;
        loop {
            match self.peek_at(1 + hashes) {
                Some('#') => hashes += 1,
                Some('"') => return Some(hashes),
                _ => return None,
            }
        }
    }

    /// A raw string, `r"..."` (spec item 147): its text as written, without
    /// escapes or interpolation. `r#"..."#` may hold `"`; it ends at `"`
    /// followed by as many `#` as it starts with.
    fn raw_string(&mut self) {
        let start = self.position;
        let space_before = self.space_before;
        let hashes = self.raw_string_hashes().unwrap_or(0);
        self.position += 2 + hashes; // `r`, the `#`s and the quote
        let closing = format!("\"{}", "#".repeat(hashes));
        let text = match self.text[self.position..].find(&closing) {
            Some(offset) => {
                let text = self.text[self.position..self.position + offset].to_string();
                self.position += offset + closing.len();
                text
            }
            None => {
                self.error(
                    Diagnostic::error(
                        "unterminated raw string",
                        Span::new(start, start + 2 + hashes),
                    )
                    .with_label("this raw string is never closed")
                    .with_help(format!("close it with `{closing}`")),
                );
                let text = self.text[self.position..].to_string();
                self.position = self.text.len();
                text
            }
        };
        self.space_before = space_before;
        self.push(TokenKind::String(vec![StringPiece::Text(text)]), start);
    }

    fn unterminated_string(&mut self, start: usize) {
        self.error(
            Diagnostic::error("unterminated string", Span::new(start, start + 1))
                .with_label("this string is never closed")
                .with_help("close it with `\"`: a string may span lines, so this one runs to the end of the file"),
        );
    }

    fn punctuation(&mut self, character: char) {
        let start = self.position;
        let next = self.peek_at(1);
        let next_next = self.peek_at(2);
        use TokenKind as K;
        let (kind, length) = match (character, next) {
            ('(', _) => (K::LeftParenthesis, 1),
            (')', _) => (K::RightParenthesis, 1),
            ('{', _) => (K::LeftBrace, 1),
            ('}', _) => (K::RightBrace, 1),
            ('[', _) => (K::LeftBracket, 1),
            (']', _) => (K::RightBracket, 1),
            (',', _) => (K::Comma, 1),
            ('.', Some('.')) if next_next == Some('=') => (K::DotDotEqual, 3),
            ('.', Some('.')) if next_next == Some('.') => (K::Ellipsis, 3),
            ('@', _) => (K::At, 1),
            ('.', Some('.')) => (K::DotDot, 2),
            ('.', _) => (K::Dot, 1),
            (':', _) => (K::Colon, 1),
            ('-', Some('>')) => (K::Arrow, 2),
            ('=', Some('>')) => (K::FatArrow, 2),
            ('=', Some('=')) => (K::EqualEqual, 2),
            ('=', _) => (K::Equal, 1),
            ('!', Some('=')) => (K::BangEqual, 2),
            ('!', _) => (K::Bang, 1),
            ('<', Some('=')) => (K::LessEqual, 2),
            ('<', _) => (K::Less, 1),
            ('>', Some('=')) => (K::GreaterEqual, 2),
            ('>', _) => (K::Greater, 1),
            ('+', _) => (K::Plus, 1),
            ('-', _) => (K::Minus, 1),
            ('*', _) => (K::Star, 1),
            ('/', _) => (K::Slash, 1),
            ('%', _) => (K::Percent, 1),
            ('&', Some('&')) => (K::AndAnd, 2),
            ('&', _) => (K::Ampersand, 1),
            ('|', Some('|')) => (K::OrOr, 2),
            ('|', _) => (K::Pipe, 1),
            ('^', _) => (K::Caret, 1),
            ('?', Some('?')) => (K::QuestionQuestion, 2),
            ('?', _) => (K::Question, 1),
            _ => {
                self.bump();
                let span = Span::new(start, self.position);
                let mut diagnostic =
                    Diagnostic::error(format!("unexpected character `{character}`"), span)
                        .with_label("not valid here");
                diagnostic = match character {
                    ';' => diagnostic
                        .with_help("Destrier has no semicolons: end a statement with a new line"),
                    '\'' => diagnostic.with_help("strings use double quotes: \"text\""),
                    _ => diagnostic,
                };
                self.error(diagnostic);
                self.space_before = true;
                return;
            }
        };
        self.position += length;
        match character {
            '(' | '[' | '{' => self
                .open_brackets
                .push((character, Span::new(start, self.position))),
            ')' | ']' | '}' => {
                let opener = match character {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if self.open_brackets.last().map(|(open, _)| *open) == Some(opener) {
                    self.open_brackets.pop();
                } else if opener == '{' && self.open_brackets.iter().any(|(open, _)| *open == '{') {
                    // A `}` closes its block even if a `(` or `[` inside it was
                    // left open, so that one missing `)` doesn't swallow the
                    // new lines of the rest of the file. The parser reports
                    // the unclosed bracket.
                    while let Some((open, _)) = self.open_brackets.pop() {
                        if open == '{' {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
        self.push(kind, start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<TokenKind> {
        let (tokens, diagnostics) = lex(text);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        tokens.into_iter().map(|token| token.kind).collect()
    }

    #[test]
    fn ranges_floats_and_method_calls_on_numbers() {
        use TokenKind as K;
        assert_eq!(
            kinds("1..=9 2.5 42.to_string"),
            vec![
                K::Integer(1),
                K::DotDotEqual,
                K::Integer(9),
                K::Float(2.5),
                K::Integer(42),
                K::Dot,
                K::Identifier("to_string".into()),
                K::Newline,
                K::EndOfFile
            ]
        );
    }

    #[test]
    fn floats_with_exponents() {
        use TokenKind as K;
        assert_eq!(
            kinds("1.5e3 2e-8 6.02E+23 3.e"),
            vec![
                K::Float(1500.0),
                K::Float(2e-8),
                K::Float(6.02e23),
                K::Integer(3),
                K::Dot,
                K::Identifier("e".into()),
                K::Newline,
                K::EndOfFile
            ]
        );
    }

    #[test]
    fn newlines_collapse_and_vanish_inside_parentheses() {
        use TokenKind as K;
        assert_eq!(
            kinds("a\n\n// comment\nf(\n1,\n2\n)"),
            vec![
                K::Identifier("a".into()),
                K::Newline,
                K::Identifier("f".into()),
                K::LeftParenthesis,
                K::Integer(1),
                K::Comma,
                K::Integer(2),
                K::RightParenthesis,
                K::Newline,
                K::EndOfFile
            ]
        );
    }

    #[test]
    fn question_mark_spacing_is_recorded() {
        let (tokens, _) = lex("a? b ? c");
        assert!(!tokens[1].space_before);
        assert!(tokens[3].space_before);
    }

    #[test]
    fn nested_interpolation() {
        let (tokens, diagnostics) = lex(r#""a {f("b {c}")} d""#);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            tokens[0].to_string(),
            r#"String "a " { [Identifier f] [(] [String "b " { [Identifier c] }] [)] } " d""#
        );
    }
}
