//! The statements the compiler writes for declared databases, as values
//! that say what a statement does and not how one database spells it: the
//! same [`Statement`] for every kind of database. A [`Backend`] turns one
//! into its database's text, so each kind of database can have its own
//! spelling, its own optimisations and its own particularities (`ILIKE` on
//! Postgres, which SQLite does not have; an `OFFSET` with no `LIMIT`), and a
//! database that is not SQL can be added as one more backend.
//!
//! Everything is rendered when the program is compiled: for each backend
//! the database may be (only SQLite for `sqlite(...)`, only Postgres for
//! `postgres(...)`, every backend for `connect(URL)`, which the program
//! picks from when it runs). What only the running program knows is put in
//! then: the values (always bound parameters), how many there are in a
//! list, and how the pieces of a query chained at run time
//! (`query.filter(...)` in an `if`) combine, by the backend's functions in
//! the `sql` library module (`select`, `limits`).

use super::schema::quote;
use std::fmt::Write;

/// A value in a statement.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// A column, of a table or an alias when one is given.
    Column { table: Option<String>, name: String },
    /// A bound value, numbered when the running program puts the
    /// statement together (`?` in a condition, which a query chains).
    Parameter,
    /// The bound value of this number (from 1).
    Numbered(usize),
    /// A text literal.
    Text(String),
    /// An Int literal.
    Integer(i64),
    /// `TRUE`.
    True,
    /// Arithmetic on two values.
    Operation {
        left: Box<Value>,
        operator: Arithmetic,
        right: Box<Value>,
    },
    /// The opposite of a number.
    Negate(Box<Value>),
    /// The first of the values that is not `NULL`.
    Coalesce(Vec<Value>),
    /// The smallest value of a column in the rows selected.
    Minimum(Box<Value>),
    /// The number of rows selected.
    CountAll,
    /// The single value a select gives.
    Select(Box<Select>),
    /// In an upsert's update, the value the insert would have written.
    Excluded(String),
    /// Text the running program puts here, given as Destrier where the
    /// statement is written (see `Generator::statement`).
    Splice(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    /// Joining two Strings.
    Concatenate,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

/// A condition on rows.
#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
    Not(Box<Condition>),
    Compare {
        left: Value,
        comparison: Comparison,
        right: Value,
    },
    /// The value is `NULL` (or is not, when `negated`).
    IsNull {
        value: Value,
        negated: bool,
    },
    /// The text matches a `LIKE` pattern, with `\` escaping; ignoring the
    /// case of letters when `ignore_case`.
    Like {
        value: Value,
        pattern: Value,
        ignore_case: bool,
    },
    /// The value is one of a list given as one parameter, which the
    /// running program gives one parameter per item; false for none.
    InList {
        value: Value,
        list: Value,
    },
    /// The value is one of these (or none of them, when `negated`).
    In {
        value: Value,
        values: Vec<Value>,
        negated: bool,
    },
    /// The value is one of those a select gives.
    InSelect {
        value: Value,
        select: Box<Select>,
    },
    /// The select gives rows (or none, when `negated`).
    Exists {
        select: Box<Select>,
        negated: bool,
    },
    /// A Bool column that is true.
    IsTrue(Value),
    /// A Bool value of the program.
    Holds(Value),
}

impl Condition {
    pub fn and(self, other: Condition) -> Condition {
        Condition::And(Box::new(self), Box::new(other))
    }

    pub fn compare(left: Value, comparison: Comparison, right: Value) -> Condition {
        Condition::Compare {
            left,
            comparison,
            right,
        }
    }
}

/// A table, or the rows of a select, that a statement reads.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Table { name: String, alias: Option<String> },
    Select { select: Value, alias: String },
}

impl Source {
    pub fn table(name: &str) -> Source {
        Source::Table {
            name: name.to_string(),
            alias: None,
        }
    }

    pub fn aliased(name: &str, alias: &str) -> Source {
        Source::Table {
            name: name.to_string(),
            alias: Some(alias.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    /// Keeping the rows that have no match (`LEFT JOIN`).
    pub keep: bool,
    pub source: Source,
    pub on: Condition,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderKey {
    pub value: Value,
    pub descending: bool,
    /// Where rows with `NULL` go: first ascending and last descending, as
    /// SQLite puts them, when the value may be `NULL`.
    pub nullable: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Select {
    pub columns: Vec<Value>,
    pub from: Option<Source>,
    pub joins: Vec<Join>,
    pub condition: Option<Condition>,
    pub order: Vec<OrderKey>,
}

impl Select {
    pub fn new(columns: Vec<Value>, from: Source) -> Select {
        Select {
            columns,
            from: Some(from),
            ..Select::default()
        }
    }

    pub fn filter(mut self, condition: Condition) -> Select {
        self.condition = Some(condition);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rows {
    Values(Vec<Value>),
    Defaults,
    Select(Box<Select>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Conflict {
    /// The rows that would break a unique key are left out.
    Ignore,
    /// The row with the same `key` gets these values instead.
    Update {
        key: Vec<String>,
        set: Vec<(String, Value)>,
    },
}

/// What an update sets.
#[derive(Clone, Debug, PartialEq)]
pub enum Assignments {
    Columns(Vec<(String, Value)>),
    /// Assignments the running program puts here.
    Splice(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    Select(Select),
    Insert {
        table: String,
        columns: Vec<String>,
        rows: Rows,
        conflict: Option<Conflict>,
        returning: Vec<Value>,
    },
    Update {
        table: String,
        set: Assignments,
        condition: Option<Condition>,
        returning: Vec<Value>,
    },
    Delete {
        table: String,
        condition: Option<Condition>,
    },
}

/// A column of a table, or of an alias.
pub fn column(table: Option<&str>, name: &str) -> Value {
    Value::Column {
        table: table.map(str::to_string),
        name: name.to_string(),
    }
}

/// Where a splice is in rendered text: `\u{2}`, its number, `\u{3}`.
pub const SPLICE_START: char = '\u{2}';
pub const SPLICE_END: char = '\u{3}';

/// A kind of database: how it spells statements. Every function has the
/// spelling SQLite and Postgres share; a backend changes those where its
/// database differs.
pub trait Backend: Sync {
    /// The driver of a `sql.Location` this backend serves.
    fn driver(&self) -> &'static str;

    fn statement(&self, statement: &Statement) -> String {
        let mut out = String::new();
        match statement {
            Statement::Select(select) => out.push_str(&self.select(select)),
            Statement::Insert {
                table,
                columns,
                rows,
                conflict,
                returning,
            } => {
                let _ = write!(out, "INSERT INTO {}", quote(table));
                if !columns.is_empty() {
                    let names: Vec<String> = columns.iter().map(|name| quote(name)).collect();
                    let _ = write!(out, " ({})", names.join(", "));
                }
                match rows {
                    Rows::Values(values) => {
                        let _ = write!(out, " VALUES ({})", self.values(values));
                    }
                    Rows::Defaults => out.push_str(" DEFAULT VALUES"),
                    Rows::Select(select) => {
                        let _ = write!(out, " {}", self.select(select));
                    }
                }
                match conflict {
                    None => {}
                    Some(Conflict::Ignore) => out.push_str(" ON CONFLICT DO NOTHING"),
                    Some(Conflict::Update { key, set }) => {
                        let key: Vec<String> = key.iter().map(|name| quote(name)).collect();
                        let _ = write!(
                            out,
                            " ON CONFLICT ({}) DO UPDATE SET {}",
                            key.join(", "),
                            self.assignments(set)
                        );
                    }
                }
                self.returning(&mut out, returning);
            }
            Statement::Update {
                table,
                set,
                condition,
                returning,
            } => {
                let set = match set {
                    Assignments::Columns(set) => self.assignments(set),
                    Assignments::Splice(index) => self.value(&Value::Splice(*index)),
                };
                let _ = write!(out, "UPDATE {} SET {set}", quote(table));
                if let Some(condition) = condition {
                    let _ = write!(out, " WHERE {}", self.condition(condition));
                }
                self.returning(&mut out, returning);
            }
            Statement::Delete { table, condition } => {
                let _ = write!(out, "DELETE FROM {}", quote(table));
                if let Some(condition) = condition {
                    let _ = write!(out, " WHERE {}", self.condition(condition));
                }
            }
        }
        out
    }

    fn returning(&self, out: &mut String, returning: &[Value]) {
        if !returning.is_empty() {
            let _ = write!(out, " RETURNING {}", self.values(returning));
        }
    }

    /// `"name" = value, ...`.
    fn assignments(&self, set: &[(String, Value)]) -> String {
        set.iter()
            .map(|(name, value)| format!("{} = {}", quote(name), self.value(value)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn values(&self, values: &[Value]) -> String {
        values
            .iter()
            .map(|value| self.value(value))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn select(&self, select: &Select) -> String {
        let mut out = format!("SELECT {}", self.values(&select.columns));
        if let Some(from) = &select.from {
            let _ = write!(out, " FROM {}", self.source(from));
        }
        for join in &select.joins {
            let _ = write!(
                out,
                " {}JOIN {} ON {}",
                if join.keep { "LEFT " } else { "" },
                self.source(&join.source),
                self.condition(&join.on)
            );
        }
        if let Some(condition) = &select.condition {
            let _ = write!(out, " WHERE {}", self.condition(condition));
        }
        if !select.order.is_empty() {
            let _ = write!(out, " ORDER BY {}", self.order(&select.order));
        }
        out
    }

    fn source(&self, source: &Source) -> String {
        match source {
            Source::Table { name, alias: None } => quote(name),
            Source::Table {
                name,
                alias: Some(alias),
            } => format!("{} AS {}", quote(name), quote(alias)),
            Source::Select { select, alias } => {
                format!("({}) AS {}", self.value(select), quote(alias))
            }
        }
    }

    /// The keys of an `ORDER BY`.
    fn order(&self, keys: &[OrderKey]) -> String {
        keys.iter()
            .map(|key| {
                let direction = match (key.descending, key.nullable) {
                    (false, false) => "",
                    (true, false) => " DESC",
                    (false, true) => " NULLS FIRST",
                    (true, true) => " DESC NULLS LAST",
                };
                format!("{}{direction}", self.value(&key.value))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn value(&self, value: &Value) -> String {
        match value {
            Value::Column { table: None, name } => quote(name),
            Value::Column {
                table: Some(table),
                name,
            } => format!("{}.{}", quote(table), quote(name)),
            Value::Parameter => "?".to_string(),
            Value::Numbered(number) => format!("${number}"),
            Value::Text(text) => format!("'{}'", text.replace('\'', "''")),
            Value::Integer(number) => number.to_string(),
            Value::True => "TRUE".to_string(),
            Value::Operation {
                left,
                operator,
                right,
            } => {
                let symbol = match operator {
                    Arithmetic::Add => "+",
                    Arithmetic::Subtract => "-",
                    Arithmetic::Multiply => "*",
                    Arithmetic::Divide => "/",
                    Arithmetic::Concatenate => "||",
                };
                format!("({} {symbol} {})", self.value(left), self.value(right))
            }
            Value::Negate(value) => format!("(-{})", self.value(value)),
            Value::Coalesce(values) => format!("COALESCE({})", self.values(values)),
            Value::Minimum(value) => format!("MIN({})", self.value(value)),
            Value::CountAll => "COUNT(*)".to_string(),
            Value::Select(select) => format!("({})", self.select(select)),
            Value::Excluded(name) => format!("excluded.{}", quote(name)),
            Value::Splice(index) => format!("{SPLICE_START}{index}{SPLICE_END}"),
        }
    }

    fn condition(&self, condition: &Condition) -> String {
        match condition {
            Condition::And(left, right) => {
                format!("({} AND {})", self.condition(left), self.condition(right))
            }
            Condition::Or(left, right) => {
                format!("({} OR {})", self.condition(left), self.condition(right))
            }
            Condition::Not(inner) => format!("NOT ({})", self.condition(inner)),
            Condition::Compare {
                left,
                comparison,
                right,
            } => {
                let symbol = match comparison {
                    Comparison::Equal => "=",
                    Comparison::NotEqual => "<>",
                    Comparison::Less => "<",
                    Comparison::LessOrEqual => "<=",
                    Comparison::Greater => ">",
                    Comparison::GreaterOrEqual => ">=",
                };
                format!("{} {symbol} {}", self.value(left), self.value(right))
            }
            Condition::IsNull { value, negated } => format!(
                "{} IS {}NULL",
                self.value(value),
                if *negated { "NOT " } else { "" }
            ),
            Condition::Like {
                value,
                pattern,
                ignore_case,
            } => self.like(value, pattern, *ignore_case),
            Condition::InList { value, list } => {
                format!(
                    "COALESCE({} IN ({}), FALSE)",
                    self.value(value),
                    self.value(list)
                )
            }
            Condition::In {
                value,
                values,
                negated,
            } => format!(
                "{} {}IN ({})",
                self.value(value),
                if *negated { "NOT " } else { "" },
                self.values(values)
            ),
            Condition::InSelect { value, select } => {
                format!("{} IN ({})", self.value(value), self.select(select))
            }
            Condition::Exists { select, negated } => format!(
                "{}EXISTS ({})",
                if *negated { "NOT " } else { "" },
                self.select(select)
            ),
            Condition::IsTrue(value) => format!("{} = TRUE", self.value(value)),
            Condition::Holds(value) => self.value(value),
        }
    }

    /// A `LIKE` pattern match. Ignoring case, both sides are put in
    /// lowercase by the database.
    fn like(&self, value: &Value, pattern: &Value, ignore_case: bool) -> String {
        if ignore_case {
            format!(
                "lower({}) LIKE lower({}) ESCAPE '\\'",
                self.value(value),
                self.value(pattern)
            )
        } else {
            format!(
                "{} LIKE {} ESCAPE '\\'",
                self.value(value),
                self.value(pattern)
            )
        }
    }
}

/// SQLite, bundled in the runtime. Its connections make `LIKE` care about
/// case, as on Postgres, and give `lower` the runtime's Unicode lowercase,
/// so the shared spelling holds.
pub struct Sqlite;

impl Backend for Sqlite {
    fn driver(&self) -> &'static str {
        "sqlite"
    }
}

/// Postgres, spoken to over its wire protocol.
pub struct Postgres;

impl Backend for Postgres {
    fn driver(&self) -> &'static str {
        "postgres"
    }

    /// `ILIKE`, which ignores case by itself (and can use a trigram index,
    /// where `lower(column)` needs an index on that expression).
    fn like(&self, value: &Value, pattern: &Value, ignore_case: bool) -> String {
        format!(
            "{} {} {} ESCAPE '\\'",
            self.value(value),
            if ignore_case { "ILIKE" } else { "LIKE" },
            self.value(pattern)
        )
    }
}

/// Every backend, in the order the generated code tries them.
pub static BACKENDS: [&dyn Backend; 2] = [&Sqlite, &Postgres];

/// The backend of a driver.
pub fn backend(driver: &str) -> Option<&'static dyn Backend> {
    BACKENDS
        .iter()
        .copied()
        .find(|backend| backend.driver() == driver)
}

/// Rendered text split at its splices: text, splice number, text, ...
/// (always one more text than splices).
pub fn split_splices(text: &str) -> (Vec<String>, Vec<usize>) {
    let mut texts = Vec::new();
    let mut splices = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(SPLICE_START) {
        texts.push(rest[..start].to_string());
        let after = &rest[start + SPLICE_START.len_utf8()..];
        let end = after.find(SPLICE_END).expect("a splice is closed");
        splices.push(after[..end].parse().expect("a splice number"));
        rest = &after[end + SPLICE_END.len_utf8()..];
    }
    texts.push(rest.to_string());
    (texts, splices)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name_like(ignore_case: bool) -> Condition {
        Condition::Like {
            value: column(None, "name"),
            pattern: Value::Parameter,
            ignore_case,
        }
    }

    #[test]
    fn ignoring_case_differs() {
        assert_eq!(
            Sqlite.condition(&name_like(true)),
            "lower(\"name\") LIKE lower(?) ESCAPE '\\'"
        );
        assert_eq!(
            Postgres.condition(&name_like(true)),
            "\"name\" ILIKE ? ESCAPE '\\'"
        );
        assert_eq!(
            Sqlite.condition(&name_like(false)),
            Postgres.condition(&name_like(false))
        );
    }

    #[test]
    fn statements() {
        let insert = Statement::Insert {
            table: "user".into(),
            columns: vec!["name".into()],
            rows: Rows::Values(vec![Value::Numbered(1)]),
            conflict: Some(Conflict::Ignore),
            returning: vec![column(None, "id")],
        };
        assert_eq!(
            Sqlite.statement(&insert),
            "INSERT INTO \"user\" (\"name\") VALUES ($1) ON CONFLICT DO NOTHING RETURNING \"id\""
        );
        let select = Select::new(
            vec![column(Some("j0"), "id")],
            Source::aliased("user", "j0"),
        )
        .filter(Condition::In {
            value: column(None, "id"),
            values: vec![Value::Splice(0)],
            negated: true,
        });
        let text = Postgres.select(&select);
        assert_eq!(
            split_splices(&text),
            (
                vec![
                    "SELECT \"j0\".\"id\" FROM \"user\" AS \"j0\" WHERE \"id\" NOT IN ("
                        .to_string(),
                    ")".to_string()
                ],
                vec![0]
            )
        );
    }
}
