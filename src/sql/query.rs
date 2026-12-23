//! The statements the compiler writes for declared databases, as values
//! that say what a statement does and not how one database spells it: the
//! same [`Statement`] for every kind of database. A backend
//! ([`super::backend::Backend`]) turns one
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
    /// A vector column read as text, `[1,2.5,3]`, whatever the database
    /// keeps it as.
    VectorText(Box<Value>),
    /// A number rounded to that many digits after the point.
    Round(Box<Value>, u32),
    /// The distance between a vector column and a bound vector.
    Distance {
        column: Box<Value>,
        distance: Distance,
        vector: Box<Value>,
    },
}

/// How far apart two vectors are: what `distance`, `l2_distance` and
/// `inner_product` give, and what a vector index is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Distance {
    /// One minus the cosine of the angle between them.
    Cosine,
    /// The straight-line (Euclidean) distance.
    L2,
    /// The inner product, negated, so that a smaller value is closer.
    InnerProduct,
}

impl Distance {
    /// The word an index names it by: `(index = l2)`.
    pub fn from_word(word: &str) -> Option<Distance> {
        match word {
            "cosine" => Some(Distance::Cosine),
            "l2" => Some(Distance::L2),
            "inner_product" => Some(Distance::InnerProduct),
            _ => None,
        }
    }

    /// The method of a vector column that gives it: `Doc.embedding.distance(v)`.
    pub fn from_method(method: &str) -> Option<Distance> {
        match method {
            "distance" => Some(Distance::Cosine),
            "l2_distance" => Some(Distance::L2),
            "inner_product" => Some(Distance::InnerProduct),
            _ => None,
        }
    }
}

/// What a query's `sum`, `average`, `minimum` and `maximum` give of a value
/// of its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Total {
    Sum,
    Average,
    Minimum,
    Maximum,
}

impl Total {
    /// The method of a query that gives it: `Sale.sum(Sale.amount)`.
    pub fn from_method(method: &str) -> Option<Total> {
        match method {
            "sum" => Some(Total::Sum),
            "average" => Some(Total::Average),
            "minimum" => Some(Total::Minimum),
            "maximum" => Some(Total::Maximum),
            _ => None,
        }
    }

    /// The SQL function every database has for it.
    pub fn function(self) -> &'static str {
        match self {
            Total::Sum => "SUM",
            Total::Average => "AVG",
            Total::Minimum => "MIN",
            Total::Maximum => "MAX",
        }
    }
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
        /// The list is never empty and the condition never negated (the
        /// rows' values of a query read for every row at once): written
        /// as a plain `IN`, which an index serves.
        plain: bool,
    },
    /// The value is one of these (or none of them, when `negated`).
    In {
        value: Value,
        values: Vec<Value>,
        negated: bool,
    },
    /// The value is one of the rows of a select given as text (a splice),
    /// in the statement that changes the table it reads (MySQL reads it
    /// into a table of its own first).
    InRows {
        value: Value,
        rows: Value,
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
    /// Rows the running program puts here: `($1, $2), ($3, $4)`.
    Splice(usize),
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
    use crate::sql::backend::{Backend, Postgres, Sqlite};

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
