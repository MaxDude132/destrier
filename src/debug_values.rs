//! What the debugger (`crate::debug`) knows of a stopped program's values:
//! the tree the program sends (see Probes in `runtime/runtime.c`), how it is
//! shown, and the small expressions over it that conditional breakpoints,
//! log messages, watches and hovers use.
//!
//! An expression is read as Destrier writes it: the bindings' names, their
//! fields (`order.total`), items (`names[0]`, `prices["tea"]`), `length()`
//! and `is_empty()`, numbers, texts, `true`, `false`, `none`, `is none`, and
//! the operators `|| && == != < <= > >= + - * / % !`. It is worked out here,
//! from the values sent: it calls none of the program's code.

/// What a value is, as the letter the program sends for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Float,
    Bool,
    Text,
    /// `none`, or `()`.
    None,
    /// An object, with its fields, and its text if it has a `to_string`.
    Object,
    Pair,
    /// A list, a set or a map: its text is its length.
    List,
    Set,
    Map,
    /// A `Failure`, holding the failure.
    Failure,
    /// Anything else: `Bytes`, a function, a generator.
    Other,
}

/// A value the program sent.
#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    pub name: String,
    pub ty: String,
    pub text: String,
    /// The places in the tree of what is in it.
    pub inside: Vec<usize>,
    /// Whether it holds more than was sent.
    pub cut: bool,
}

/// The bindings of a frame and what is in them.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    /// The bindings themselves.
    pub roots: Vec<usize>,
    /// The values the next one can be in, the outermost first.
    open: Vec<usize>,
}

/// How long the text of a value shown on one line gets.
const LINE: usize = 200;

impl Tree {
    /// Adds a value from what follows `var ` on its line:
    /// `<depth>\t<kind>\t<name>\t<type>\t<text>`.
    pub fn add(&mut self, line: &str) {
        let mut parts = line.splitn(5, '\t');
        let depth: usize = parts.next().and_then(|text| text.parse().ok()).unwrap_or(0);
        self.open.truncate(depth);
        let kind = match parts.next().unwrap_or("") {
            "i" => Kind::Int,
            "f" => Kind::Float,
            "b" => Kind::Bool,
            "t" => Kind::Text,
            "n" => Kind::None,
            "o" => Kind::Object,
            "p" => Kind::Pair,
            "l" => Kind::List,
            "s" => Kind::Set,
            "m" => Kind::Map,
            "x" => Kind::Failure,
            "." => {
                if let Some(holder) = self.open.last() {
                    self.nodes[*holder].cut = true;
                }
                return;
            }
            _ => Kind::Other,
        };
        let mut text = || unescape(parts.next().unwrap_or(""));
        let node = Node {
            kind,
            name: text(),
            ty: text(),
            text: text(),
            inside: Vec::new(),
            cut: false,
        };
        let place = self.nodes.len();
        self.nodes.push(node);
        match self.open.last() {
            Some(holder) => self.nodes[*holder].inside.push(place),
            None => self.roots.push(place),
        }
        self.open.push(place);
    }

    /// A value on one line, as the editor shows it: `Point(x = 1, y = 2)`,
    /// `["a", "b"]`.
    pub fn shown(&self, place: usize) -> String {
        let mut text = String::new();
        self.show(place, &mut text);
        text
    }

    fn show(&self, place: usize, out: &mut String) {
        let node = &self.nodes[place];
        match node.kind {
            Kind::Text => out.push_str(&format!("{:?}", node.text)),
            Kind::None => out.push_str(if node.ty == "()" { "()" } else { "none" }),
            Kind::Int | Kind::Float | Kind::Bool => out.push_str(&node.text),
            Kind::Object if node.inside.is_empty() && !node.cut && node.text.is_empty() => {
                out.push_str(class_of(&node.ty))
            }
            Kind::Object | Kind::Other if !node.text.is_empty() => out.push_str(&node.text),
            Kind::Other => out.push_str(&format!("<{}>", node.ty)),
            Kind::Object => {
                let name = class_of(&node.ty);
                self.show_inside(node, &format!("{name}("), ")", true, out)
            }
            Kind::Failure => self.show_inside(node, "Failure(", ")", false, out),
            Kind::List => self.show_inside(node, "[", "]", false, out),
            Kind::Set => self.show_inside(node, "Set(", ")", false, out),
            Kind::Pair => match node.inside.as_slice() {
                [first, second] => {
                    self.show(*first, out);
                    out.push_str(" -> ");
                    self.show(*second, out);
                }
                _ => out.push('…'),
            },
            Kind::Map => {
                out.push_str("Map(");
                for (index, held) in node.inside.iter().enumerate() {
                    if out.len() > LINE {
                        out.push_str(", …)");
                        return;
                    }
                    if index > 0 {
                        out.push_str(", ");
                    }
                    let name = &self.nodes[*held].name;
                    let key = name
                        .strip_prefix('[')
                        .and_then(|name| name.strip_suffix(']'))
                        .unwrap_or(name);
                    out.push_str(&format!("{key} -> "));
                    self.show(*held, out);
                }
                out.push_str(if node.cut { ", …)" } else { ")" });
            }
        }
    }

    fn show_inside(&self, node: &Node, start: &str, end: &str, named: bool, out: &mut String) {
        out.push_str(start);
        for (index, held) in node.inside.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            if out.len() > LINE {
                out.push('…');
                out.push_str(end);
                return;
            }
            if named {
                out.push_str(&format!("{} = ", self.nodes[*held].name));
            }
            self.show(*held, out);
        }
        if node.cut {
            out.push_str(if node.inside.is_empty() {
                "…"
            } else {
                ", …"
            });
        }
        out.push_str(end);
    }

    /// The value of an expression: a value of the tree, or one worked out.
    pub fn value(&self, expression: &Expression) -> Result<Value, String> {
        let value = match expression {
            Expression::Value(value) => value.clone(),
            Expression::Name(name) => {
                let found = self
                    .roots
                    .iter()
                    .find(|place| self.nodes[**place].name == *name)
                    .ok_or_else(|| format!("there is no binding `{name}` here"))?;
                self.plain(*found)
            }
            Expression::Field(of, name) => {
                let place = self.place(of, "a field")?;
                self.held(place, name)?
            }
            Expression::Item(of, key) => {
                let place = self.place(of, "items")?;
                let node = &self.nodes[place];
                let name = match self.value(key)? {
                    Value::Text(text) => format!("[{text:?}]"),
                    Value::Int(number) if number < 0 && node.kind == Kind::List => {
                        return Err("an index counts from 0".to_string());
                    }
                    other => format!("[{}]", self.told(&other)),
                };
                self.held(place, &name)?
            }
            Expression::Length(of) => match self.value(of)? {
                Value::Text(text) => Value::Int(text.chars().count() as i64),
                Value::Held(place)
                    if matches!(self.nodes[place].kind, Kind::List | Kind::Set | Kind::Map) =>
                {
                    Value::Int(self.nodes[place].text.parse().unwrap_or(0))
                }
                other => return Err(format!("{} has no length", self.told(&other))),
            },
            Expression::Not(of) => Value::Bool(!self.truth(of)?),
            Expression::Minus(of) => match self.value(of)? {
                Value::Int(number) => Value::Int(number.wrapping_neg()),
                Value::Float(number) => Value::Float(-number),
                other => return Err(format!("{} is not a number", self.told(&other))),
            },
            Expression::Both(first, second) => {
                Value::Bool(self.truth(first)? && self.truth(second)?)
            }
            Expression::Either(first, second) => {
                Value::Bool(self.truth(first)? || self.truth(second)?)
            }
            Expression::Operation(first, operator, second) => {
                self.operation(self.value(first)?, operator, self.value(second)?)?
            }
        };
        Ok(value)
    }

    /// Whether a condition holds.
    pub fn truth(&self, expression: &Expression) -> Result<bool, String> {
        match self.value(expression)? {
            Value::Bool(value) => Ok(value),
            other => Err(format!("{} is not true or false", self.told(&other))),
        }
    }

    /// A value as the editor shows it.
    pub fn told(&self, value: &Value) -> String {
        match value {
            Value::Int(number) => number.to_string(),
            Value::Float(number) if number.fract() == 0.0 && number.abs() < 1e15 => {
                format!("{number:.1}")
            }
            Value::Float(number) => number.to_string(),
            Value::Bool(value) => value.to_string(),
            Value::Text(text) => format!("{text:?}"),
            Value::None => "none".to_string(),
            Value::Held(place) => self.shown(*place),
        }
    }

    /// A log message, each `{expression}` in it replaced by its value.
    pub fn message(&self, parts: &[Part]) -> String {
        let mut text = String::new();
        for part in parts {
            match part {
                Part::Text(plain) => text.push_str(plain),
                Part::Value(expression) => match self.value(expression) {
                    Ok(Value::Text(value)) => text.push_str(&value),
                    Ok(value) => text.push_str(&self.told(&value)),
                    Err(problem) => text.push_str(&format!("<{problem}>")),
                },
            }
        }
        text
    }

    /// The value at `place`, by itself when it is a number, a text...
    fn plain(&self, place: usize) -> Value {
        let node = &self.nodes[place];
        let read = match node.kind {
            Kind::Int => node.text.parse().ok().map(Value::Int),
            Kind::Float => node.text.parse().ok().map(Value::Float),
            Kind::Bool => Some(Value::Bool(node.text == "true")),
            Kind::Text => Some(Value::Text(node.text.clone())),
            Kind::None => Some(Value::None),
            _ => None,
        };
        read.unwrap_or(Value::Held(place))
    }

    fn place(&self, expression: &Expression, wanted: &str) -> Result<usize, String> {
        match self.value(expression)? {
            Value::Held(place) => Ok(place),
            other => Err(format!("{} has no {wanted}", self.told(&other))),
        }
    }

    fn held(&self, place: usize, name: &str) -> Result<Value, String> {
        let node = &self.nodes[place];
        match node
            .inside
            .iter()
            .find(|held| self.nodes[**held].name == name)
        {
            Some(held) => Ok(self.plain(*held)),
            None if node.cut => Err(format!(
                "{} holds more than the debugger was sent",
                self.shown(place)
            )),
            None => Err(format!("{} has no {name}", self.shown(place))),
        }
    }

    fn operation(&self, first: Value, operator: &str, second: Value) -> Result<Value, String> {
        use std::cmp::Ordering;
        let order = match (&first, &second) {
            (Value::Int(a), Value::Int(b)) => a.partial_cmp(b),
            (Value::Int(a), Value::Float(b)) => (*a as f64).partial_cmp(b),
            (Value::Float(a), Value::Int(b)) => a.partial_cmp(&(*b as f64)),
            (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
            (Value::Text(a), Value::Text(b)) => Some(a.cmp(b)),
            (Value::Bool(a), Value::Bool(b)) if a == b => Some(Ordering::Equal),
            (Value::None, Value::None) => Some(Ordering::Equal),
            _ => None,
        };
        match operator {
            // An object equals another when they are written the same: its
            // own `equals` is the program's code, which does not run here.
            "==" | "!=" => {
                let same = order == Some(Ordering::Equal)
                    || order.is_none()
                        && matches!((&first, &second), (Value::Held(_), Value::Held(_)))
                        && self.told(&first) == self.told(&second);
                return Ok(Value::Bool(same == (operator == "==")));
            }
            "<" | "<=" | ">" | ">=" => {
                let ordered = !matches!(first, Value::Bool(_) | Value::None);
                if let (Some(order), true) = (order, ordered) {
                    return Ok(Value::Bool(match operator {
                        "<" => order.is_lt(),
                        "<=" => order.is_le(),
                        ">" => order.is_gt(),
                        _ => order.is_ge(),
                    }));
                }
            }
            _ => {
                if let (Value::Text(a), "+", Value::Text(b)) = (&first, operator, &second) {
                    return Ok(Value::Text(format!("{a}{b}")));
                }
                if let (Value::Int(a), Value::Int(b)) = (&first, &second) {
                    let number = match operator {
                        "+" => a.checked_add(*b),
                        "-" => a.checked_sub(*b),
                        "*" => a.checked_mul(*b),
                        "/" => a.checked_div(*b),
                        _ => a.checked_rem(*b),
                    };
                    return number
                        .map(Value::Int)
                        .ok_or_else(|| format!("{a} {operator} {b} has no answer"));
                }
                let number = |value: &Value| match value {
                    Value::Int(number) => Some(*number as f64),
                    Value::Float(number) => Some(*number),
                    _ => None,
                };
                if let (Some(a), Some(b)) = (number(&first), number(&second)) {
                    return Ok(Value::Float(match operator {
                        "+" => a + b,
                        "-" => a - b,
                        "*" => a * b,
                        "/" => a / b,
                        _ => a % b,
                    }));
                }
            }
        }
        Err(format!(
            "`{operator}` does not go with {} and {}",
            self.told(&first),
            self.told(&second)
        ))
    }
}

/// The name of the class of a value of the type written `ty`: `Order` for
/// `Order?`, `Box` for `Box<Int>`.
fn class_of(ty: &str) -> &str {
    ty.split(['<', '?', ' ']).next().unwrap_or(ty)
}

/// The value of an expression.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    None,
    /// A value of the tree with others in it, by its place.
    Held(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expression {
    Value(Value),
    Name(String),
    Field(Box<Expression>, String),
    Item(Box<Expression>, Box<Expression>),
    Length(Box<Expression>),
    Not(Box<Expression>),
    Minus(Box<Expression>),
    Both(Box<Expression>, Box<Expression>),
    Either(Box<Expression>, Box<Expression>),
    Operation(Box<Expression>, &'static str, Box<Expression>),
}

/// A part of a log message.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    Value(Expression),
}

impl Expression {
    pub fn read(text: &str) -> Result<Expression, String> {
        let mut reader = Reader {
            words: words(text)?,
            at: 0,
        };
        let expression = reader.binary(0)?;
        match reader.words.get(reader.at) {
            None => Ok(expression),
            Some(word) => Err(format!("`{}` is not expected here", word.shown())),
        }
    }
}

/// Reads a log message: text with `{expression}`s.
pub fn message(text: &str) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let end = rest[start..]
            .find('}')
            .ok_or("a `{` of the message is not closed")?;
        parts.push(Part::Text(rest[..start].to_string()));
        parts.push(Part::Value(Expression::read(
            &rest[start + 1..start + end],
        )?));
        rest = &rest[start + end + 1..];
    }
    parts.push(Part::Text(rest.to_string()));
    Ok(parts)
}

#[derive(Clone, Debug, PartialEq)]
enum Word {
    Name(String),
    Value(Value),
    Mark(&'static str),
}

impl Word {
    fn shown(&self) -> String {
        match self {
            Word::Name(name) => name.clone(),
            Word::Mark(mark) => mark.to_string(),
            Word::Value(value) => Tree::default().told(value),
        }
    }
}

const MARKS: [&str; 20] = [
    "||", "&&", "==", "!=", "<=", ">=", "<", ">", "+", "-", "*", "/", "%", "!", "(", ")", "[", "]",
    ".", "?",
];

fn words(text: &str) -> Result<Vec<Word>, String> {
    let mut found = Vec::new();
    let mut rest = text.trim_start();
    while let Some(first) = rest.chars().next() {
        let length;
        if first.is_alphabetic() || first == '_' {
            length = rest
                .find(|next: char| !next.is_alphanumeric() && next != '_')
                .unwrap_or(rest.len());
            found.push(match &rest[..length] {
                "true" => Word::Value(Value::Bool(true)),
                "false" => Word::Value(Value::Bool(false)),
                "none" => Word::Value(Value::None),
                name => Word::Name(name.to_string()),
            });
        } else if first.is_ascii_digit() {
            let digits = |text: &str| {
                text.find(|next: char| !next.is_ascii_digit() && next != '_')
                    .unwrap_or(text.len())
            };
            let whole = digits(rest);
            let decimals = rest[whole..].strip_prefix('.').map_or(0, digits);
            length = if decimals > 0 {
                whole + 1 + decimals
            } else {
                whole
            };
            let number = rest[..length].replace('_', "");
            let value = if decimals > 0 {
                number.parse().ok().map(Value::Float)
            } else {
                number.parse().ok().map(Value::Int)
            };
            found.push(Word::Value(
                value.ok_or_else(|| format!("{number} is too large"))?,
            ));
        } else if first == '"' {
            let mut end = 1;
            let bytes = rest.as_bytes();
            while bytes.get(end).is_some_and(|byte| *byte != b'"') {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            if end >= bytes.len() {
                return Err("a text is not closed".to_string());
            }
            found.push(Word::Value(Value::Text(unescape(&rest[1..end]))));
            length = end + 1;
        } else {
            let mark = MARKS
                .iter()
                .find(|mark| rest.starts_with(**mark))
                .ok_or_else(|| format!("`{first}` is not expected here"))?;
            found.push(Word::Mark(mark));
            length = mark.len();
        }
        rest = rest[length..].trim_start();
    }
    Ok(found)
}

struct Reader {
    words: Vec<Word>,
    at: usize,
}

/// The operators, those done last first.
const LEVELS: [&[&str]; 6] = [
    &["||"],
    &["&&"],
    &["==", "!="],
    &["<", "<=", ">", ">="],
    &["+", "-"],
    &["*", "/", "%"],
];

impl Reader {
    fn takes(&mut self, mark: &str) -> bool {
        let found = matches!(self.words.get(self.at), Some(Word::Mark(found)) if *found == mark);
        self.at += usize::from(found);
        found
    }

    fn expects(&mut self, mark: &str) -> Result<(), String> {
        if self.takes(mark) {
            return Ok(());
        }
        Err(match self.words.get(self.at) {
            Some(word) => format!("expected `{mark}`, found `{}`", word.shown()),
            None => format!("expected `{mark}` at the end"),
        })
    }

    fn binary(&mut self, level: usize) -> Result<Expression, String> {
        let Some(operators) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut first = self.binary(level + 1)?;
        loop {
            // `x is none`
            if level == 3 && self.words.get(self.at) == Some(&Word::Name("is".to_string())) {
                self.at += 1;
                if self.words.get(self.at) != Some(&Word::Value(Value::None)) {
                    return Err("only `is none` can be asked here".to_string());
                }
                self.at += 1;
                let none = Box::new(Expression::Value(Value::None));
                first = Expression::Operation(Box::new(first), "==", none);
                continue;
            }
            let Some(operator) = operators.iter().find(|operator| self.takes(operator)) else {
                return Ok(first);
            };
            let (left, right) = (Box::new(first), Box::new(self.binary(level + 1)?));
            first = match *operator {
                "||" => Expression::Either(left, right),
                "&&" => Expression::Both(left, right),
                operator => Expression::Operation(left, operator, right),
            };
        }
    }

    fn unary(&mut self) -> Result<Expression, String> {
        if self.takes("!") {
            return Ok(Expression::Not(Box::new(self.unary()?)));
        }
        if self.takes("-") {
            return Ok(Expression::Minus(Box::new(self.unary()?)));
        }
        let word = self.words.get(self.at).cloned();
        self.at += 1;
        let mut value = match word {
            Some(Word::Name(name)) => Expression::Name(name),
            Some(Word::Value(value)) => Expression::Value(value),
            Some(Word::Mark("(")) => {
                let inner = self.binary(0)?;
                self.expects(")")?;
                inner
            }
            Some(word) => return Err(format!("`{}` is not expected here", word.shown())),
            None => return Err("a value is missing at the end".to_string()),
        };
        loop {
            if self.takes("[") {
                let key = self.binary(0)?;
                self.expects("]")?;
                value = Expression::Item(Box::new(value), Box::new(key));
            } else if self.takes(".") {
                let Some(Word::Name(name)) = self.words.get(self.at).cloned() else {
                    return Err("a field's name is missing after `.`".to_string());
                };
                self.at += 1;
                if !self.takes("(") {
                    value = Expression::Field(Box::new(value), name);
                    continue;
                }
                self.expects(")")?;
                let length = Expression::Length(Box::new(value));
                value = match name.as_str() {
                    "length" => length,
                    "is_empty" => {
                        let nothing = Box::new(Expression::Value(Value::Int(0)));
                        Expression::Operation(Box::new(length), "==", nothing)
                    }
                    _ => {
                        return Err(format!(
                            "`{name}()` cannot be called here: only `length()` and `is_empty()`"
                        ));
                    }
                };
            } else {
                return Ok(value);
            }
        }
    }
}

fn unescape(text: &str) -> String {
    let mut result = String::new();
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some('r') => result.push('\r'),
            Some(other) => result.push(other),
            None => result.push('\\'),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Tree {
        let mut tree = Tree::default();
        for line in [
            "0\ti\tn\tInt\t7",
            "0\to\tpoint\tPoint\t",
            "1\ti\tx\tInt\t1",
            "1\tn\tlabel\tString?\t",
            "0\tl\tnames\tList<String>\t3",
            "1\tt\t[0]\tString\ta\\tb",
            "1\tt\t[1]\tString\tc",
            "1\t.\t\t\t",
            "0\tm\tprices\tMap<String, Float>\t1",
            "1\tf\t[\"tea\"]\tFloat\t2.5",
        ] {
            tree.add(line);
        }
        tree
    }

    #[test]
    fn values_are_shown_with_what_is_in_them() {
        let tree = tree();
        let shown: Vec<String> = tree.roots.iter().map(|place| tree.shown(*place)).collect();
        assert_eq!(
            shown,
            [
                "7",
                "Point(x = 1, label = none)",
                "[\"a\\tb\", \"c\", …]",
                "Map(\"tea\" -> 2.5)"
            ]
        );
    }

    #[test]
    fn expressions_read_the_values_sent() {
        let tree = tree();
        for (text, value) in [
            ("n", "7"),
            ("n + 1 == 8 && !(n < 3)", "true"),
            ("n % 2 * 3 - 1", "2"),
            ("point.x == 1", "true"),
            ("point.label is none || nowhere", "true"),
            ("names[1]", "\"c\""),
            ("names.length() + \"abc\".length()", "6"),
            ("prices[\"tea\"] * 2", "5.0"),
            ("point", "Point(x = 1, label = none)"),
            ("names.is_empty()", "false"),
        ] {
            let expression = Expression::read(text).unwrap();
            assert_eq!(
                tree.told(&tree.value(&expression).unwrap()),
                value,
                "{text}"
            );
        }
        for (text, problem) in [
            ("nowhere", "there is no binding `nowhere` here"),
            ("point.y", "Point(x = 1, label = none) has no y"),
            (
                "names[2]",
                "[\"a\\tb\", \"c\", …] holds more than the debugger was sent",
            ),
            ("n < \"a\"", "`<` does not go with 7 and \"a\""),
            ("n / 0", "7 / 0 has no answer"),
        ] {
            let expression = Expression::read(text).unwrap();
            assert_eq!(tree.value(&expression).unwrap_err(), problem, "{text}");
        }
        for (text, problem) in [
            ("n ==", "a value is missing at the end"),
            ("(n", "expected `)` at the end"),
            (
                "names.sorted()",
                "`sorted()` cannot be called here: only `length()` and `is_empty()`",
            ),
            ("n = 2", "`=` is not expected here"),
        ] {
            assert_eq!(Expression::read(text).unwrap_err(), problem, "{text}");
        }
        let parts = message("n is {n}, {names[1]}.").unwrap();
        assert_eq!(tree.message(&parts), "n is 7, c.");
    }
}
