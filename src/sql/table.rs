//! The classes of a table: its rows (`create`, `save`, its references and
//! relations) and its queries, from the templates of `table.dst`.

use super::*;
use crate::gaps;
use crate::templates::{Gap, Template};

const TEMPLATE: Template = Template {
    name: "src/sql/table.dst",
    text: include_str!("table.dst"),
};

/// What the parameters of a query are: its condition's, then those of its
/// order (a vector searched with), as their texts are.
const PARAMETERS: &str = "self.parameters.append_all(self.order_values#)";

/// The same, after the values the statement starts with.
const VALUES_FIRST: &str = "values.append_all(self.parameters).append_all(self.order_values#)";

/// A table whose classes are written.
struct TableCode<'a> {
    /// Its database, and its place in it.
    schema_index: usize,
    index: usize,
    schema: &'a Schema,
    table: schema::Table,
    class: String,
    columns: Vec<Value>,
    /// What several templates name.
    common: Vec<Gap>,
}

impl TableCode<'_> {
    /// A template's text, and the blank line after what it declares.
    fn fill(&self, section: &str, gaps: &[Gap]) -> String {
        let mut text = self.part(section, gaps);
        text.push('\n');
        text
    }

    /// A template's text, to put inside another.
    fn part(&self, section: &str, gaps: &[Gap]) -> String {
        TEMPLATE.fill(section, &self.common, gaps)
    }

    fn is_translated(&self) -> bool {
        !self.table.translated.is_empty()
    }

    /// The tables a statement doing `operations` on this one reaches.
    fn touching(&self, operations: &[Operation]) -> String {
        let mut touches = self.schema.referenced_from(self.index);
        for operation in operations {
            touches.push((self.table.sql.clone(), *operation));
        }
        self.schema.reach(&touches)
    }

    /// What a reading of this table alone reaches.
    fn reading_itself(&self) -> String {
        self.schema
            .reach(&[(self.table.sql.clone(), Operation::Read)])
    }

    /// The rows of `list`, with their translated columns read.
    fn translated(&self, list: &str, language: &str) -> String {
        if self.is_translated() {
            format!("{}.translate_all#({list}, {language})!", self.class)
        } else {
            list.to_string()
        }
    }

    /// The columns a row is written with: all but its id.
    fn written(&self) -> &[schema::TableColumn] {
        &self.table.columns[1..]
    }

    /// The values of those columns as texts, each read from what `value`
    /// names.
    fn encoded(&self, value: impl Fn(&str) -> String) -> Vec<String> {
        self.written()
            .iter()
            .map(|column| {
                let text = column_text(&self.class, column, &value(&column.name));
                encode_text(MODULE, column.kind, column.optional, &text)
            })
            .collect()
    }

    /// Adds a row, or several.
    fn insert(
        &self,
        rows: Rows,
        conflict: Option<Conflict>,
        returning: &[Value],
    ) -> query::Statement {
        query::Statement::Insert {
            table: self.table.sql.clone(),
            columns: self
                .written()
                .iter()
                .map(|column| column.name.clone())
                .collect(),
            rows,
            conflict,
            returning: returning.to_vec(),
        }
    }

    /// The values of one row added, in the order of its columns.
    fn one_row(&self) -> Rows {
        Rows::Values((1..=self.written().len()).map(Value::Numbered).collect())
    }

    fn names_of_translated(&self, prefix: &str) -> String {
        let names = self.table.translated.iter();
        names
            .map(|column| format!("{prefix}{}", column.name))
            .collect::<Vec<String>>()
            .join(", ")
    }

    /// The row whose id is the statement's parameter `number`.
    fn by_id(number: usize) -> Condition {
        Condition::compare(
            query::column(None, "id"),
            Comparison::Equal,
            Value::Numbered(number),
        )
    }
}

impl Generator<'_> {
    pub(super) fn table(&mut self, schema_index: usize, index: usize) {
        let schema = &self.schemas[schema_index];
        let table = schema.tables[index].clone();
        // A translation table's rows are read and written by its table's
        // class.
        if table.translation_of.is_some() {
            return;
        }
        let class = self.name(&table.class);
        let sql = self.sql();
        let common = gaps![
            class,
            query = self.name(&format!("{}.Query", table.class)),
            fetched = self.name(&format!("{}.Fetched", table.class)),
            database = self.name(&schema.name.clone()),
            error = format!("{sql}.SqlError"),
            short = literal(&schema.short),
            what = snake_case_words(&table.short),
            sql,
        ];
        let columns = table.columns.iter();
        let at = TableCode {
            schema_index,
            index,
            schema,
            columns: columns
                .map(|column| query::column(None, &column.name))
                .collect(),
            table,
            class,
            common: common.into(),
        };
        // In this order: the indexes the statements need are derived from
        // them as they are written.
        let mut methods = self.reading_rows(&at);
        methods += &starting_queries(&at);
        methods += &self.creating(&at);
        methods += &self.reading_by_id(&at);
        methods += &self.changing(&at);
        methods += &self.references(&at);
        let (relations, classes) = self.relations(&at);
        methods += &relations;
        let columns = self.declared_columns(&at);
        let mut out = at.fill("row", &gaps![columns, methods]);
        out += &classes;
        // The rows of several ids, fetched at once: used while the table
        // is not written, else each row is fetched again.
        out += &at.fill("fetched", &[]);
        out += &self.query_class(&at);
        self.source.push_str(&out);
    }

    /// The fields of a row.
    fn declared_columns(&mut self, at: &TableCode) -> String {
        let mut out = String::new();
        for column in &at.table.columns {
            let ty = self.column_type(column);
            let _ = writeln!(out, "{}: {ty}", column.name);
        }
        for column in &at.table.translated {
            let ty = self.type_text(column.kind, column.optional);
            let _ = writeln!(out, "{}: {MODULE}.Translated<{ty}>", column.name);
        }
        out
    }

    /// Making rows of what a query gives.
    fn reading_rows(&mut self, at: &TableCode) -> String {
        let class = &at.class;
        let mut out = String::new();
        // An enum column is stored as text: the variant's name, or the JSON
        // object of a variant with fields.
        for column in &at.table.columns {
            if let Some(enumeration) = &column.enumeration {
                let gaps = gaps![
                    name = column.name,
                    ty = self.name(enumeration),
                    to_json = self.name("json.to_json"),
                    parse = self.name("json.parse"),
                ];
                out += &at.fill("variant_as_text", &gaps);
            }
        }
        let mut read: Vec<String> = Vec::new();
        for (index, column) in at.table.columns.iter().enumerate() {
            let cell = format!(
                "rows.{}!",
                reading(column.kind, column.optional, "row", index)
            );
            read.push(match (&column.enumeration, column.optional) {
                (Some(_), false) => format!("{class}.{}_value#({cell})", column.name),
                (Some(_), true) => format!("{class}.{}_optional_value#({cell})", column.name),
                (None, _) => cell,
            });
        }
        // Translated columns are read empty, then filled from the
        // translation table.
        for column in &at.table.translated {
            read.push(format!("{class}.empty#{}()", column.name));
        }
        // The rows of a query share a batch, whose slot 0 holds the
        // query's cells, then one slot per reference and per relation.
        let references = at.table.columns.iter();
        let references = references.filter(|column| column.reference.is_some());
        let slots = 1 + references.count() + at.schema.sides(at.index).len();
        out += &at.fill("read", &gaps![reads_of = read.join(", "), slots]);
        if at.is_translated() {
            out += &self.translations(at.schema_index, at.index);
        }
        out
    }

    /// The parameters of `create`: required columns first, then those with
    /// defaults.
    fn created(&mut self, at: &TableCode) -> String {
        let mut required = Vec::new();
        let mut defaulted = Vec::new();
        for column in at.written() {
            let ty = self.column_type(column);
            match &column.default {
                Some(default) => {
                    let marker = self.patch(default);
                    defaulted.push(format!("{}: {ty} = {marker}", column.name));
                }
                None if column.optional => defaulted.push(format!("{}: {ty} = none", column.name)),
                None => required.push(format!("{}: {ty}", column.name)),
            }
        }
        // Translated columns after the others: a plain value is the
        // default language's.
        for column in &at.table.translated {
            let name = &column.name;
            let ty = self.type_text(column.kind, column.optional);
            let declared = format!("{name}: {MODULE}.Translated<{ty}>");
            if column.optional {
                defaulted.push(format!("{declared} = {}.empty#{name}()", at.class));
            } else {
                required.push(declared);
            }
        }
        required.append(&mut defaulted);
        required.join(", ")
    }

    /// `create`, `create_or_update`, and adding many rows at once.
    fn creating(&mut self, at: &TableCode) -> String {
        let parameters = self.created(at);
        let values = at.encoded(str::to_string).join(", ");
        let inserts = at.touching(&[Operation::Insert]);
        let rows = if at.written().is_empty() {
            Rows::Defaults
        } else {
            at.one_row()
        };
        let statement = at.insert(rows, None, &at.columns);
        let statement = self.statement(at.schema_index, &statement, &[]);
        let call = self.run(
            at.schema_index,
            &inserts,
            &statement,
            &format!("[{values}]"),
        );
        let mut out = if at.is_translated() {
            let names = at.names_of_translated("");
            at.fill("create_translated", &gaps![parameters, call, names])
        } else {
            at.fill("create", &gaps![parameters, call])
        };

        if self.bulk.contains(&(at.schema_index, at.index)) {
            let width = at.written().len();
            let several = at.insert(Rows::Splice(0), None, &[]);
            let places = format!("{MODULE}.row_places(part.length(), {width})");
            let several = self.statement(at.schema_index, &several, &[&places]);
            let cells = format!("part.fold([], {MODULE}.with_cells)");
            let several = self.run(at.schema_index, &inserts, &several, &cells);
            let one = at.insert(at.one_row(), None, &[]);
            let one = self.statement(at.schema_index, &one, &[]);
            let one = self.run(at.schema_index, &inserts, &one, "row");
            // What the databases take in one statement: 32766 values for
            // SQLite, 65535 for Postgres. Redis adds rows one at a time.
            let size = (30_000 / width).clamp(1, 1000);
            let gaps = gaps![parameters, values, size, several, one];
            out += &at.fill("create_all", &gaps);
        }
        // create_or_update: the row with the same unique value gets the
        // others.
        if let Some(key) = at.table.only_key()
            && !at.is_translated()
        {
            let set = at.written().iter();
            let conflict = Conflict::Update {
                key,
                set: set
                    .map(|column| (column.name.clone(), Value::Excluded(column.name.clone())))
                    .collect(),
            };
            let statement = at.insert(at.one_row(), Some(conflict), &at.columns);
            let statement = self.statement(at.schema_index, &statement, &[]);
            let both = at.touching(&[Operation::Insert, Operation::Update]);
            let call = self.run(at.schema_index, &both, &statement, &format!("[{values}]"));
            out += &at.fill("create_or_update", &gaps![parameters, call]);
        }
        out
    }

    /// A row by its id, and the rows of several ids.
    fn reading_by_id(&mut self, at: &TableCode) -> String {
        // How often the table was written, for rows fetched ahead.
        let reads = at.reading_itself();
        let version = format!(
            "{MODULE}.sql_version({}, {})",
            literal(&self.keys[at.schema_index]),
            literal(&reads)
        );
        let mut out = at.fill("version", &gaps![version]);
        let rows = Select::new(at.columns.clone(), Source::table(&at.table.sql));
        let one = query::Statement::Select(rows.clone().filter(TableCode::by_id(1)));
        let one = self.statement(at.schema_index, &one, &[]);
        let id = format!("[{MODULE}.encode_int(id)]");
        let call = self.run(at.schema_index, &reads, &one, &id);
        let translated = at.translated("[found]", "none");
        out += &at.fill("by_id", &gaps![call, translated]);
        // In parts of at most 10,000 ids, so that the statement stays
        // within what every database takes.
        let several = query::Statement::Select(rows.filter(Condition::In {
            value: query::column(None, "id"),
            values: vec![Value::Splice(0)],
            negated: false,
        }));
        let places = format!("{MODULE}.parameter_list(ids.length())");
        let several = self.statement(at.schema_index, &several, &[&places]);
        let ids = format!("ids.map({MODULE}.encode_int)");
        let call = self.run(at.schema_index, &reads, &several, &ids);
        let translated = at.translated("list", "none");
        out += &at.fill("fetch_many", &gaps![call, translated]);
        out
    }

    /// `save`, `delete` and `translate`, on a row.
    fn changing(&mut self, at: &TableCode) -> String {
        let changed = at.written();
        let mut out = String::new();
        if !changed.is_empty() || at.is_translated() {
            let mut values = at.encoded(|name| format!("self.{name}"));
            values.push(format!("{MODULE}.encode_int(self.id)"));
            let assigned = changed.iter().zip(1..);
            let statement = query::Statement::Update {
                table: at.table.sql.clone(),
                set: Assignments::Columns(
                    assigned
                        .map(|(column, number)| (column.name.clone(), Value::Numbered(number)))
                        .collect(),
                ),
                condition: Some(TableCode::by_id(changed.len() + 1)),
                returning: at.columns.clone(),
            };
            let statement = self.statement(at.schema_index, &statement, &[]);
            let values = format!("[{}]", values.join(", "));
            let updates = at.touching(&[Operation::Update]);
            let call = self.run(at.schema_index, &updates, &statement, &values);
            out += &if at.is_translated() {
                // Without other columns, the row's existence is checked by
                // reading it.
                let update = if changed.is_empty() {
                    format!("{}.by_id#(self.id)!", at.class)
                } else {
                    at.part("update_row", &gaps![call])
                };
                let names = at.names_of_translated("self.");
                at.fill("save_translated", &gaps![names, update])
            } else {
                at.fill("save", &gaps![call])
            };
        }
        let statement = query::Statement::Delete {
            table: at.table.sql.clone(),
            condition: Some(TableCode::by_id(1)),
        };
        let statement = self.statement(at.schema_index, &statement, &[]);
        let deletes = at.touching(&[Operation::Delete]);
        let id = format!("[{MODULE}.encode_int(self.id)]");
        let call = self.run(at.schema_index, &deletes, &statement, &id);
        out += &at.fill("delete", &gaps![call]);

        // One language of the row's translated columns.
        if at.is_translated() {
            let mut parameters = vec!["language: String".to_string()];
            let mut values = vec![
                format!("{MODULE}.encode_int(self.id)"),
                format!("{MODULE}.encode_string(language)"),
            ];
            for column in &at.table.translated {
                let ty = self.type_text(column.kind, true);
                parameters.push(format!("{}: {ty} = none", column.name));
                values.push(encode_text(MODULE, column.kind, true, &column.name));
            }
            let upsert = self.upsert(at.schema_index, at.index);
            let writes = self.translation_writes(at.schema_index, at.index);
            let values = format!("[{}]", values.join(", "));
            let call = self.run(at.schema_index, &writes, &upsert, &values);
            let parameters = parameters.join(", ");
            out += &at.fill("translate", &gaps![parameters, call]);
        }
        out
    }

    /// Fetching what a reference refers to: for every row of the row's
    /// batch at once, kept in the batch's slot for the reference.
    fn references(&mut self, at: &TableCode) -> String {
        let mut out = at.fill("ids", &[]);
        let mut slot = 0;
        for (column_index, column) in at.table.columns.iter().enumerate() {
            let Some(reference) = &column.reference else {
                continue;
            };
            slot += 1;
            let target = &at.schema.tables[reference.table].class;
            let fetched_full = format!("{target}.Fetched");
            let (add, section) = if column.optional {
                ("found ? done.append(found) : done", "optional_reference")
            } else {
                ("done.append(found)", "required_reference")
            };
            let gaps = gaps![
                name = reference.name,
                column = column.name,
                column_index,
                slot,
                add,
                target = self.name(target),
                target_fetched = self.name(&fetched_full),
                fetched_full,
                cell = reader(column.kind, column.optional),
            ];
            for section in ["reference", section, "prefetch"] {
                out += &at.fill(section, &gaps);
            }
        }
        out
    }

    /// Reading many-to-many relations, from either side: the methods of a
    /// row, and the classes they give.
    fn relations(&mut self, at: &TableCode) -> (String, String) {
        let mut methods = String::new();
        let mut classes = String::new();
        let references = at.table.columns.iter();
        let mut slot = references
            .filter(|column| column.reference.is_some())
            .count();
        for (name, side) in at.schema.sides(at.index) {
            slot += 1;
            let (method, class) = self.relation(at.schema_index, &name, &side, slot);
            methods += &method;
            classes += &class;
        }
        (methods, classes)
    }

    /// The text of a query giving `columns`, as Destrier: its condition,
    /// order, limit and offset are put together when it runs, by the
    /// backend's `select`.
    fn selecting(&mut self, at: &TableCode, columns: Vec<Value>, splices: &[&str]) -> String {
        let base = query::Statement::Select(Select::new(columns, Source::table(&at.table.sql)));
        let base = self.statement(at.schema_index, &base, splices);
        let database = self.name(&at.schema.name.clone());
        format!(
            "{MODULE}.select({database}.driver#(), {base}, self.where_sql, self.order, self.limit#, self.skip#)"
        )
    }

    /// The class of the table's queries.
    fn query_class(&mut self, at: &TableCode) -> String {
        let schema = at.schema_index;
        let numbered =
            |text: &str, first: &str| format!("{MODULE}.number_parameters({text}, {first})");
        let reads = at.touching(&[]);
        let rows = self.selecting(at, at.columns.clone(), &[]);
        let all_call = self.run(schema, &reads, &numbered(&rows, "1"), PARAMETERS);
        let ones = self.selecting(at, vec![Value::Integer(1)], &[]);
        let count = query::Statement::Select(Select {
            columns: vec![Value::CountAll],
            from: Some(Source::Select {
                select: Value::Splice(0),
                alias: "counted".to_string(),
            }),
            ..Select::default()
        });
        let count = self.statement(schema, &count, &[&numbered(&ones, "1")]);
        let count_call = self.run(schema, &reads, &count, PARAMETERS);
        let ids = self.selecting(at, vec![query::column(None, "id")], &[]);
        let of_ids = |splice: usize| Condition::InRows {
            value: query::column(None, "id"),
            rows: Value::Splice(splice),
        };
        let delete = query::Statement::Delete {
            table: at.table.sql.clone(),
            condition: Some(of_ids(0)),
        };
        let delete = self.statement(schema, &delete, &[&numbered(&ids, "1")]);
        let deletes = at.touching(&[Operation::Delete]);
        let delete_call = self.run(schema, &deletes, &delete, PARAMETERS);
        let update = query::Statement::Update {
            table: at.table.sql.clone(),
            set: Assignments::Splice(0),
            condition: Some(of_ids(1)),
            returning: Vec::new(),
        };
        let update = self.statement(
            schema,
            &update,
            &[
                &numbered("assignments", "1"),
                &numbered(&ids, "values.length() + 1"),
            ],
        );
        let updates = at.touching(&[Operation::Update]);
        let update_call = self.run(schema, &updates, &update, VALUES_FIRST);
        let excluded = Condition::Not(Box::new(Condition::Holds(Value::Splice(0))));
        let excluded = self.statement_condition(schema, &excluded, &["condition"]);
        let language = if at.is_translated() {
            at.fill("query_language", &[])
        } else {
            String::new()
        };
        let totals = self.totals(at, &reads);
        // A query comparing a column with a value of a row read with others
        // (`Order.filter(Order.user_id == user.id)`): read for all of them
        // at once, grouped by the column, and kept in their batch's slot for
        // the place in the program (`runtime/sql.c`, "Rows read together").
        // Only a table some query reads that way gets the methods for it:
        // the others' `all` and `count` read their rows directly, which
        // keeps the code compiled for each table small.
        let mut out = String::new();
        let (mut batched, mut batched_totals) = (String::new(), String::new());
        let (mut all_body, mut count_body) = (
            "self.all_plain#()".to_string(),
            "self.count_plain#()".to_string(),
        );
        if self.batched.contains(&(schema, at.index)) {
            let grouped = format!("{}#Grouped", at.class);
            let names = at.table.columns.iter();
            let gaps = gaps![
                grouped_name = self.name(&grouped),
                grouped,
                group_translated = at.translated("list", "self.language#"),
                names = names
                    .map(|column| literal(&schema::quote(&column.name)))
                    .collect::<Vec<String>>()
                    .join(", "),
            ];
            out = at.fill("grouped", &gaps);
            batched = at.fill("batched", &gaps);
            batched_totals = at.fill("batched_totals", &gaps);
            all_body = at.part("all_batched", &[]);
            count_body = at.part("count_batched", &[]);
        }
        let all_translated = at.translated("found", "self.language#");
        out += &at.fill(
            "query_class",
            &gaps![
                language,
                totals,
                batched,
                batched_totals,
                excluded,
                all_body,
                all_call,
                all_translated,
                count_body,
                count_call,
                delete_call,
                update_call,
            ],
        );
        out
    }

    /// The totals of a query and the values of a column: over the query
    /// itself, so that its limit and skip hold. The order only matters with
    /// those.
    fn totals(&mut self, at: &TableCode, reads: &str) -> String {
        let is_batched = self.batched.contains(&(at.schema_index, at.index));
        let is_totalled = self.totalled.contains(&(at.schema_index, at.index));
        if !is_totalled && !is_batched {
            return String::new();
        }
        let inner = self.selecting(at, vec![Value::Splice(0)], &["columns"]);
        let total =
            format!("{MODULE}.number_parameters({MODULE}.total_text(function, {inner}, keyed), 1)");
        let total_call = self.run(at.schema_index, reads, &total, VALUES_FIRST);
        let mut out = at.fill("totals", &gaps![total_call]);
        let grouped = if is_batched {
            at.part("total_batched", &[])
        } else {
            String::new()
        };
        out += &at.fill("total", &gaps![grouped]);
        if is_totalled {
            let values = format!("{MODULE}.number_parameters({MODULE}.values_text({inner}), 1)");
            let values_call = self.run(at.schema_index, reads, &values, VALUES_FIRST);
            out += &at.fill("values", &gaps![values_call]);
        }
        out
    }
}

/// Queries start from the table: `User.filter(...)` is its first step.
fn starting_queries(at: &TableCode) -> String {
    let class = &at.class;
    let mut out = at.fill("query", &[]);
    for (signature, call) in [
        (
            "filter#(condition: String, values: List<String>)",
            "filter#(condition, values)",
        ),
        (
            "exclude#(condition: String, values: List<String>)",
            "exclude#(condition, values)",
        ),
        (
            "order_by#(order: String, values: List<String>)",
            "order_by#(order, values)",
        ),
        ("limit(count: Int)", "limit(count)"),
        ("skip(count: Int)", "skip(count)"),
    ] {
        out += &at.fill("on_query", &gaps![signature, call]);
    }
    for (name, result) in [
        ("all", format!("List<{class}>")),
        ("first", format!("{class}?")),
        ("count", "Int".to_string()),
        ("exists", "Bool".to_string()),
    ] {
        out += &at.fill("read_query", &gaps![name, result]);
    }
    out += &at.fill("get", &[]);
    if at.is_translated() {
        out += &at.fill("language", &[]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_is_used() {
        let source = include_str!("table.rs");
        for section in TEMPLATE.sections() {
            assert!(
                source.contains(&format!("\"{section}\"")),
                "`{section}` is used by nothing"
            );
        }
    }
}
