//! The indexes of a declared database, derived from the queries the program
//! makes (spec item 158). The compiler reads every `filter`, `exclude`,
//! `get` and `order_by` of the program, and every statement it writes
//! itself (relations, translations, deletes), as the database-neutral
//! values of [`super::query`]. Each gives a [`Use`] of a table: the columns
//! compared with `==` (or `in`, or `none`), then one column read in order
//! (the `order_by` columns, else one compared with `<`, `<=`, `>` or `>=`).
//! [`derive`] turns the uses of a table into as few [`Index`]es as serve
//! them all:
//!
//! - an index's columns are a use's equality columns, then its order or
//!   range column: `filter(team == t && status == s).order_by(created)`
//!   gives `(team, status, created)`;
//! - the order columns keep the directions of the `order_by`, the first
//!   one ascending (an index is read backwards as well as forwards):
//!   `order_by(position, created.descending())` gives
//!   `(position, created DESC)`, and `order_by(published.descending(),
//!   created.descending())` gives `(published, created)`;
//! - a use is served by an index that starts with its equality columns
//!   (in any order) followed by its order columns, all in the index's
//!   directions or all in the opposite ones, so `filter(team == t)` is
//!   served by `(team, status, created)` and makes no index of its own;
//! - a use comparing `id`, a unique column or the columns of a unique key
//!   with `==` needs none: the database has an index for those already;
//! - `||` gives a use for each side, as databases combine the indexes of
//!   the two; `contains` and the other text matches, `!=` and `!` give
//!   none, since an ordinary index would not help them;
//! - every reference column is indexed (deleting the row it refers to
//!   reads it, and so does reading through it), and so is every column
//!   marked `(index)`, for the raw SQL the compiler does not read.
//!
//! The list is the same for every kind of database: each backend writes
//! its own statement for an [`Index`] (see
//! [`super::backend::Backend::create_index`]), and a database that is not
//! SQL can keep the same list its own way.

use super::query::{Comparison, Condition, OrderKey, Rows, Select, Source, Statement, Value};
use super::schema::{Schema, Table};
use std::collections::{BTreeMap, BTreeSet};

/// The prefix of the name of every index the compiler derives: the
/// indexes of a database with this prefix and not in the program's list
/// are listed by `dst migrate` as unused.
pub const PREFIX: &str = "dst_";

/// The longest name an index is given (Postgres keeps 63 bytes).
const LONGEST_NAME: usize = 60;

/// More `||` than this in one condition gives no index for it.
const MOST_SIDES: usize = 16;

/// A column of an index or of an order, and its direction.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub name: String,
    pub descending: bool,
}

impl Key {
    /// The column read in ascending order.
    pub fn ascending(name: &str) -> Key {
        Key {
            name: name.to_string(),
            descending: false,
        }
    }
}

/// The keys of an order as an index keeps them: the first ascending, the
/// others flipped with it when it was not (an index read backwards gives
/// the opposite order of every column).
fn forwards(mut keys: Vec<Key>) -> Vec<Key> {
    if keys.first().is_some_and(|key| key.descending) {
        for key in &mut keys {
            key.descending = !key.descending;
        }
    }
    keys
}

/// One way the program reads a table.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Use {
    /// The table's index in the schema.
    pub table: usize,
    /// The columns compared with `==` (or `in`, `none`): their order does
    /// not matter.
    pub equal: BTreeSet<String>,
    /// Then the columns the rows are read in order of: those of the
    /// `order_by`, or one compared with `<`, `<=`, `>` or `>=`; the first
    /// ascending (see [`forwards`]).
    pub then: Vec<Key>,
}

/// An index to keep on a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
    /// The table's index in the schema.
    pub table: usize,
    /// Its columns, in order, with their directions.
    pub columns: Vec<Key>,
    /// Its name in the database: [`PREFIX`], the table's name, then the
    /// columns', each descending one followed by `desc`.
    pub name: String,
}

/// The uses of the tables of one database, as the compiler finds them.
#[derive(Clone, Debug, Default)]
pub struct Uses {
    pub uses: BTreeSet<Use>,
}

/// The tables a part of a statement may name: its sources, by alias (or
/// name), and the table its columns with no table are of.
#[derive(Clone, Default)]
struct Scope {
    names: Vec<(String, usize)>,
    plain: Option<usize>,
}

impl Scope {
    fn table_of(&self, table: &Option<String>) -> Option<usize> {
        match table {
            None => self.plain,
            Some(name) => self
                .names
                .iter()
                .rev()
                .find(|(alias, _)| alias == name)
                .map(|(_, table)| *table),
        }
    }
}

/// A column compared in one condition: its table, its name, and whether it
/// was compared with `==` (or a range, when not).
type Atom = (usize, String, bool);

impl Uses {
    /// The uses of a statement the compiler writes.
    pub fn statement(&mut self, schema: &Schema, statement: &Statement) {
        match statement {
            Statement::Select(select) => self.select(schema, select, &Scope::default()),
            Statement::Insert { rows, .. } => {
                if let Rows::Select(select) = rows {
                    self.select(schema, select, &Scope::default());
                }
            }
            Statement::Update {
                table, condition, ..
            }
            | Statement::Delete { table, condition } => {
                let Some(table) = table_named(schema, table) else {
                    return;
                };
                let scope = Scope {
                    names: vec![(schema.tables[table].sql.clone(), table)],
                    plain: Some(table),
                };
                if let Some(condition) = condition {
                    self.condition(schema, condition, &scope, &[]);
                }
            }
        }
    }

    /// The uses of a condition written on its own, for a statement the
    /// running program puts together: of `table` when it is known.
    pub fn condition_alone(
        &mut self,
        schema: &Schema,
        table: Option<usize>,
        condition: &Condition,
    ) {
        let mut scope = Scope {
            names: Vec::new(),
            plain: table,
        };
        if let Some(table) = table {
            scope.names.push((schema.tables[table].sql.clone(), table));
        }
        self.condition(schema, condition, &scope, &[]);
    }

    /// The uses of a query of the program: `Table.filter(condition)`
    /// narrowed by more filters and sorted by `order` in one chain.
    pub fn query(
        &mut self,
        schema: &Schema,
        table: usize,
        condition: Option<&Condition>,
        order: &[OrderKey],
    ) {
        let scope = Scope {
            names: vec![(schema.tables[table].sql.clone(), table)],
            plain: Some(table),
        };
        let then = order_columns(order, &scope, table);
        match condition {
            Some(condition) => self.condition(schema, condition, &scope, &then),
            None => {
                if !then.is_empty() {
                    self.uses.insert(Use {
                        table,
                        equal: BTreeSet::new(),
                        then,
                    });
                }
            }
        }
    }

    fn select(&mut self, schema: &Schema, select: &Select, outer: &Scope) {
        let mut scope = outer.clone();
        let mut main = None;
        if let Some(from) = &select.from {
            main = self.source(schema, from, &mut scope);
            scope.plain = main;
        }
        for join in &select.joins {
            self.source(schema, &join.source, &mut scope);
        }
        let then = main.map_or_else(Vec::new, |main| order_columns(&select.order, &scope, main));
        // The joins' conditions hold with the select's own.
        let mut condition = select.condition.clone();
        for join in &select.joins {
            condition = Some(match condition {
                None => join.on.clone(),
                Some(found) => found.and(join.on.clone()),
            });
        }
        for value in &select.columns {
            self.value(schema, value, &scope);
        }
        for key in &select.order {
            self.value(schema, &key.value, &scope);
        }
        match condition {
            Some(condition) => self.condition(schema, &condition, &scope, &then),
            None => {
                if let Some(table) = main
                    && !then.is_empty()
                {
                    self.uses.insert(Use {
                        table,
                        equal: BTreeSet::new(),
                        then,
                    });
                }
            }
        }
    }

    /// Adds a source's name to `scope`; gives its table.
    fn source(&mut self, schema: &Schema, source: &Source, scope: &mut Scope) -> Option<usize> {
        match source {
            Source::Table { name, alias } => {
                let table = table_named(schema, name)?;
                scope
                    .names
                    .push((alias.clone().unwrap_or_else(|| name.clone()), table));
                Some(table)
            }
            Source::Select { select, .. } => {
                self.value(schema, select, scope);
                None
            }
        }
    }

    /// The uses of the selects inside a value.
    fn value(&mut self, schema: &Schema, value: &Value, scope: &Scope) {
        match value {
            Value::Select(select) => self.select(schema, select, scope),
            Value::Operation { left, right, .. } => {
                self.value(schema, left, scope);
                self.value(schema, right, scope);
            }
            Value::Negate(inner) | Value::Minimum(inner) => self.value(schema, inner, scope),
            Value::Coalesce(values) => {
                for value in values {
                    self.value(schema, value, scope);
                }
            }
            _ => {}
        }
    }

    /// The uses of a condition: one per side of its `||`s, with `then`
    /// for the table the columns with no table are of.
    fn condition(&mut self, schema: &Schema, condition: &Condition, scope: &Scope, then: &[Key]) {
        let mut sides = self.sides(schema, condition, scope);
        // When a side of an `||` says nothing about the table's own
        // columns, every row is read anyway: indexes would not help the
        // other sides (only the order may still come from one).
        if let Some(main) = scope.plain
            && sides.len() > 1
            && sides
                .iter()
                .any(|side| !side.iter().any(|(table, _, _)| *table == main))
        {
            for side in &mut sides {
                side.retain(|(table, _, _)| *table != main);
            }
            sides.dedup();
        }
        for side in sides {
            let mut by_table: BTreeMap<usize, (BTreeSet<String>, Option<String>)> = BTreeMap::new();
            for (table, column, equal) in side {
                let entry = by_table.entry(table).or_default();
                if equal {
                    entry.0.insert(column);
                } else if entry.1.is_none() {
                    entry.1 = Some(column);
                }
            }
            if let Some(main) = scope.plain {
                by_table.entry(main).or_default();
            }
            for (table, (equal, range)) in by_table {
                let mut order: Vec<Key> = Vec::new();
                if Some(table) == scope.plain && !then.is_empty() {
                    order = then.to_vec();
                } else if let Some(range) = range {
                    order.push(Key::ascending(&range));
                }
                order.retain(|key| !equal.contains(&key.name));
                let order = forwards(order);
                if equal.is_empty() && order.is_empty() {
                    continue;
                }
                self.uses.insert(Use {
                    table,
                    equal,
                    then: order,
                });
            }
        }
    }

    /// The columns compared in each side of the condition's `||`s (its
    /// disjunctive form); the selects inside it give uses of their own.
    fn sides(&mut self, schema: &Schema, condition: &Condition, scope: &Scope) -> Vec<Vec<Atom>> {
        match condition {
            Condition::And(left, right) => {
                let left = self.sides(schema, left, scope);
                let right = self.sides(schema, right, scope);
                let mut out = Vec::new();
                for one in &left {
                    for other in &right {
                        if out.len() == MOST_SIDES {
                            break;
                        }
                        let mut both = one.clone();
                        both.extend(other.iter().cloned());
                        out.push(both);
                    }
                }
                out
            }
            Condition::Or(left, right) => {
                let mut out = self.sides(schema, left, scope);
                out.extend(self.sides(schema, right, scope));
                if out.len() > MOST_SIDES {
                    // Too many to index each: none for this condition.
                    return vec![Vec::new()];
                }
                out
            }
            Condition::Not(inner) => {
                self.sides(schema, inner, scope);
                vec![Vec::new()]
            }
            Condition::Compare {
                left,
                comparison,
                right,
            } => {
                self.value(schema, left, scope);
                self.value(schema, right, scope);
                if *comparison == Comparison::NotEqual {
                    return vec![Vec::new()];
                }
                let equal = *comparison == Comparison::Equal;
                match (column_of(left, scope), column_of(right, scope)) {
                    // Two columns of the same rows say nothing an index
                    // finds.
                    (Some(_), Some(_))
                        if matches!((left, right), (
                            Value::Column { table: one, .. },
                            Value::Column { table: other, .. },
                        ) if one == other) =>
                    {
                        vec![Vec::new()]
                    }
                    // A join: the rows of each side are found from the
                    // other's, one column at a time.
                    (Some(one), Some(other)) => {
                        if equal {
                            for (table, name) in [one, other] {
                                self.uses.insert(Use {
                                    table,
                                    equal: BTreeSet::from([name]),
                                    then: Vec::new(),
                                });
                            }
                        }
                        vec![Vec::new()]
                    }
                    (Some((table, name)), None) | (None, Some((table, name))) => {
                        vec![vec![(table, name, equal)]]
                    }
                    (None, None) => vec![Vec::new()],
                }
            }
            Condition::IsNull { value, negated } => {
                let atoms = match column_of(value, scope) {
                    Some((table, name)) if !negated => vec![(table, name, true)],
                    _ => Vec::new(),
                };
                vec![atoms]
            }
            Condition::IsTrue(value) => {
                vec![
                    column_of(value, scope)
                        .map_or_else(Vec::new, |(table, name)| vec![(table, name, true)]),
                ]
            }
            Condition::InList { value, .. }
            | Condition::In {
                value,
                negated: false,
                ..
            }
            | Condition::InRows { value, .. } => {
                vec![
                    column_of(value, scope)
                        .map_or_else(Vec::new, |(table, name)| vec![(table, name, true)]),
                ]
            }
            Condition::InSelect { value, select } => {
                self.select(schema, select, scope);
                // `id IN (SELECT ...)`, which conditions through references
                // and relations are, may give many rows: the select's own
                // uses find them, and the rest of the condition still
                // narrows the table.
                vec![match column_of(value, scope) {
                    Some((table, name)) if name != "id" => vec![(table, name, true)],
                    _ => Vec::new(),
                }]
            }
            Condition::Exists { select, .. } => {
                self.select(schema, select, scope);
                vec![Vec::new()]
            }
            Condition::In { .. } | Condition::Like { .. } | Condition::Holds(_) => {
                vec![Vec::new()]
            }
        }
    }
}

/// The table and name of a value that is a column of a table in `scope`.
fn column_of(value: &Value, scope: &Scope) -> Option<(usize, String)> {
    match value {
        Value::Column { table, name } => Some((scope.table_of(table)?, name.clone())),
        _ => None,
    }
}

/// The columns of `table` an order reads, with their directions, up to
/// the first key that is not one of them.
fn order_columns(order: &[OrderKey], scope: &Scope, table: usize) -> Vec<Key> {
    let mut columns: Vec<Key> = Vec::new();
    for key in order {
        match column_of(&key.value, scope) {
            Some((found, name)) if found == table => {
                if !columns.iter().any(|column| column.name == name) {
                    columns.push(Key {
                        name,
                        descending: key.descending,
                    });
                }
            }
            _ => break,
        }
    }
    forwards(columns)
}

fn table_named(schema: &Schema, sql: &str) -> Option<usize> {
    schema.tables.iter().position(|table| table.sql == sql)
}

/// The indexes that serve every use of `uses`, with those every reference
/// column and every column marked `(index)` get; in the order of the
/// tables, then of their columns.
pub fn derive(schema: &Schema, uses: &Uses) -> Vec<Index> {
    let mut all: Vec<Use> = uses
        .uses
        .iter()
        .filter(|found| found.table < schema.tables.len())
        .cloned()
        .collect();
    for (index, table) in schema.tables.iter().enumerate() {
        for column in &table.columns {
            if column.reference.is_some() || column.index {
                all.push(Use {
                    table: index,
                    equal: BTreeSet::from([column.name.clone()]),
                    then: Vec::new(),
                });
            }
        }
    }
    let mut out = Vec::new();
    for (index, table) in schema.tables.iter().enumerate() {
        let mut found: Vec<Use> = all
            .iter()
            .filter(|found| found.table == index && known(table, found))
            .filter(|found| !finds_one_row(table, found))
            .cloned()
            .collect();
        found.sort();
        found.dedup();
        // The more uses compare a column with `==`, the earlier it comes,
        // so that the shorter uses are served by the longer ones' indexes.
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for found in &found {
            for column in &found.equal {
                *counts.entry(column.clone()).or_default() += 1;
            }
        }
        let position = |name: &str| table.columns.iter().position(|column| column.name == name);
        let columns_of = |found: &Use| {
            let mut equal: Vec<&String> = found.equal.iter().collect();
            equal.sort_by_key(|name| {
                (
                    std::cmp::Reverse(counts.get(*name).copied().unwrap_or(0)),
                    position(name),
                )
            });
            let mut columns: Vec<Key> =
                equal.into_iter().map(|name| Key::ascending(name)).collect();
            columns.extend(found.then.iter().cloned());
            columns
        };
        found.sort_by_key(|found| {
            (
                std::cmp::Reverse(found.equal.len() + found.then.len()),
                columns_of(found),
            )
        });
        // The key and the unique columns and keys of the table serve uses
        // as indexes do (`id > 0` reads the key in order).
        let mut kept: Vec<Vec<Key>> = table
            .unique_together
            .iter()
            .map(|columns| columns.iter().map(|name| Key::ascending(name)).collect())
            .collect();
        kept.extend(
            table
                .columns
                .iter()
                .filter(|column| column.name == "id" || column.unique)
                .map(|column| vec![Key::ascending(&column.name)]),
        );
        let made = kept.len();
        for (place, use_) in found.iter().enumerate() {
            if kept.iter().any(|columns| serves(columns, use_)) {
                continue;
            }
            kept.push(best_order(columns_of(use_), use_, &found[place + 1..]));
        }
        for columns in kept.into_iter().skip(made) {
            out.push(Index {
                table: index,
                name: index_name(&table.sql, &columns),
                columns,
            });
        }
    }
    out
}

/// The order of an index's equality columns (`columns`, those of `found`
/// first, in the order to keep when it makes no difference) that serves
/// the most of the uses still to serve.
fn best_order(columns: Vec<Key>, found: &Use, rest: &[Use]) -> Vec<Key> {
    let count = found.equal.len();
    if !(2..=5).contains(&count) {
        return columns;
    }
    let score = |columns: &[Key]| rest.iter().filter(|other| serves(columns, other)).count();
    let mut best = columns.clone();
    let mut best_score = score(&best);
    let mut order: Vec<usize> = (0..count).collect();
    // Every order of the equality columns (at most 120), by Heap's
    // algorithm.
    let mut counters = vec![0; count];
    let mut at = 1;
    while at < count {
        if counters[at] < at {
            let other = if at % 2 == 0 { 0 } else { counters[at] };
            order.swap(other, at);
            let mut candidate: Vec<Key> =
                order.iter().map(|index| columns[*index].clone()).collect();
            candidate.extend(columns[count..].iter().cloned());
            let found_score = score(&candidate);
            if found_score > best_score {
                best_score = found_score;
                best = candidate;
            }
            counters[at] += 1;
            at = 1;
        } else {
            counters[at] = 0;
            at += 1;
        }
    }
    best
}

/// Whether every column of a use is one of the table's.
fn known(table: &Table, found: &Use) -> bool {
    found
        .equal
        .iter()
        .chain(found.then.iter().map(|key| &key.name))
        .all(|name| table.columns.iter().any(|column| column.name == *name))
}

/// Whether the use compares the table's key, a unique column or a unique
/// key's columns with `==`: the database finds the row by their index.
fn finds_one_row(table: &Table, found: &Use) -> bool {
    found.equal.iter().any(|name| {
        name == "id"
            || table
                .columns
                .iter()
                .any(|column| column.name == *name && column.unique)
    }) || table
        .unique_together
        .iter()
        .any(|columns| columns.iter().all(|name| found.equal.contains(name)))
}

/// Whether an index on `columns` serves the use: it starts with the use's
/// equality columns, in any order, then its order columns, every one in
/// the index's direction (read forwards) or every one in the opposite
/// direction (read backwards).
pub fn serves(columns: &[Key], found: &Use) -> bool {
    let count = found.equal.len();
    if columns.len() < count + found.then.len() {
        return false;
    }
    let order = &columns[count..count + found.then.len()];
    let same_names = order
        .iter()
        .zip(&found.then)
        .all(|(column, key)| column.name == key.name);
    let forwards = order
        .iter()
        .zip(&found.then)
        .all(|(column, key)| column.descending == key.descending);
    let backwards = order
        .iter()
        .zip(&found.then)
        .all(|(column, key)| column.descending != key.descending);
    columns[..count]
        .iter()
        .all(|column| found.equal.contains(&column.name))
        && same_names
        && (forwards || backwards)
}

/// [`PREFIX`], the table's name and the columns' (each descending one
/// followed by `desc`), joined by `_`; cut and ended by a hash of the
/// whole when too long.
pub fn index_name(table: &str, columns: &[Key]) -> String {
    let parts: Vec<String> = columns
        .iter()
        .map(|key| {
            if key.descending {
                format!("{}_desc", key.name)
            } else {
                key.name.clone()
            }
        })
        .collect();
    let name = format!("{PREFIX}{table}_{}", parts.join("_"));
    if name.len() <= LONGEST_NAME {
        return name;
    }
    // FNV-1a: the same name on every machine and every version.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let mut cut = LONGEST_NAME - 9;
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}_{hash:08x}", &name[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(equal: &[&str], then: &[&str]) -> Use {
        Use {
            table: 0,
            equal: equal.iter().map(|name| name.to_string()).collect(),
            then: columns(then),
        }
    }

    /// Keys by name, `-name` descending.
    fn columns(names: &[&str]) -> Vec<Key> {
        names
            .iter()
            .map(|name| match name.strip_prefix('-') {
                Some(name) => Key {
                    name: name.to_string(),
                    descending: true,
                },
                None => Key::ascending(name),
            })
            .collect()
    }

    #[test]
    fn an_index_serves_the_uses_it_starts_with() {
        let index = columns(&["team", "status", "created"]);
        assert!(serves(&index, &found(&["team"], &[])));
        assert!(serves(&index, &found(&["status", "team"], &[])));
        assert!(serves(&index, &found(&["status", "team"], &["created"])));
        assert!(!serves(&index, &found(&["team"], &["created"])));
        assert!(!serves(&index, &found(&["status"], &[])));
    }

    #[test]
    fn an_index_serves_its_order_forwards_or_backwards() {
        let index = columns(&["featured", "position", "-created"]);
        assert!(serves(
            &index,
            &found(&["featured"], &["position", "-created"])
        ));
        // Read backwards: `position DESC, created`.
        assert!(serves(
            &index,
            &found(&["featured"], &["-position", "created"])
        ));
        assert!(!serves(
            &index,
            &found(&["featured"], &["position", "created"])
        ));
        assert!(!serves(
            &index,
            &found(&["featured"], &["-position", "-created"])
        ));
        // One column is read either way.
        assert!(serves(
            &index,
            &found(&["featured", "position"], &["created"])
        ));
    }

    #[test]
    fn orders_are_kept_starting_ascending() {
        assert_eq!(
            forwards(columns(&["-published", "-created"])),
            columns(&["published", "created"])
        );
        assert_eq!(
            forwards(columns(&["-position", "created"])),
            columns(&["position", "-created"])
        );
        assert_eq!(
            forwards(columns(&["position", "-created"])),
            columns(&["position", "-created"])
        );
    }

    #[test]
    fn long_names_are_cut_and_hashed() {
        let name = index_name(
            "a_rather_long_table_name",
            &columns(&["first_long_column", "second_long_column"]),
        );
        assert!(name.len() <= LONGEST_NAME);
        assert!(name.starts_with("dst_a_rather_long_table_name_first"));
        assert_eq!(index_name("user", &columns(&["team"])), "dst_user_team");
        assert_eq!(
            index_name("user", &columns(&["team", "-joined"])),
            "dst_user_team_joined_desc"
        );
    }
}
