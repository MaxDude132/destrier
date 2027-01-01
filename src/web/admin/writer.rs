//! Writes the admin's API, from the templates `api.dst` (what every admin
//! has) and `table.dst` (what it has for each table).

use super::*;
use crate::gaps;
use crate::templates::{Gap, Template};

pub const API: Template = Template {
    name: "src/web/admin/api.dst",
    text: include_str!("api.dst"),
};

pub const TABLE: Template = Template {
    name: "src/web/admin/table.dst",
    text: include_str!("table.dst"),
};

/// Writes the admin's API.
pub struct Writer<'a> {
    spec: &'a AdminSpec,
    server: String,
    pub source: String,
    /// Placeholders (`Name3`) for full names.
    pub names: HashMap<String, String>,
    /// The functions giving the columns' default values, as syntax.
    pub defaults: Vec<Function>,
}

/// A table being written: what most of its sections name.
struct TableWriter<'a> {
    spec: &'a TableSpec,
    class: String,
    /// What its functions' names start with: `admin#posts`.
    prefix: String,
    common: Vec<Gap>,
    out: String,
}

impl TableWriter<'_> {
    fn fill(&self, section: &str, gaps: &[Gap]) -> String {
        TABLE.fill(section, &self.common, gaps)
    }

    /// Adds a section to what is written.
    fn add(&mut self, section: &str, gaps: &[Gap]) {
        let text = self.fill(section, gaps);
        self.out.push_str(&text);
        self.out.push('\n');
    }

    /// `can_view` runs on the rows, not in the database: a table with it is
    /// read whole, so that its pages are full and its totals true.
    fn narrowed(&self) -> bool {
        self.spec.methods.contains_key("can_view")
    }

    /// The function telling the rows the administrator may see, when some
    /// may be hidden.
    fn visible(&self) -> String {
        if self.narrowed() {
            self.fill("visible", &[])
        } else {
            String::new()
        }
    }

    /// The first rows of a query that the administrator may see.
    fn first(&self, count: usize) -> String {
        if self.narrowed() {
            format!(".all()!.filter(visible).take({count})")
        } else {
            format!(".limit({count}).all()!")
        }
    }

    /// An order of rows, as the sort of a list or the table's setting
    /// writes it: `-published`.
    fn order(&self, order: &str) -> String {
        let class = &self.class;
        match order.strip_prefix('-') {
            Some(field) => format!("{class}.{field}.descending()"),
            None => format!("{class}.{order}"),
        }
    }

    /// The condition of a search for what `text` names.
    fn search(&self, text: &str) -> String {
        let class = &self.class;
        joined(&self.spec.search, " || ", |field| {
            format!("{class}.{field}.icontains({text})")
        })
    }

    fn column(&self, field: &str) -> Option<&ColumnSpec> {
        let mut columns = self.spec.columns.iter();
        columns.find(|column| column.field == field)
    }

    /// The columns a form gives.
    fn editable(&self) -> impl Iterator<Item = &ColumnSpec> {
        self.spec.columns.iter().filter(|column| !column.is_key())
    }
}

/// What `write` gives for each of `items`, with `between` in between.
fn joined<T>(
    items: impl IntoIterator<Item = T>,
    between: &str,
    write: impl FnMut(T) -> String,
) -> String {
    items
        .into_iter()
        .map(write)
        .collect::<Vec<String>>()
        .join(between)
}

impl<'a> Writer<'a> {
    pub fn new(spec: &'a AdminSpec, server: String) -> Self {
        Writer {
            spec,
            server,
            source: String::new(),
            names: HashMap::default(),
            defaults: Vec::new(),
        }
    }

    /// A placeholder standing for a full name.
    fn n(&mut self, full: &str) -> String {
        if let Some((placeholder, _)) = self.names.iter().find(|(_, name)| *name == full) {
            return placeholder.clone();
        }
        let placeholder = format!("Name{}", self.names.len());
        self.names.insert(placeholder.clone(), full.to_string());
        placeholder
    }

    /// A type written with full names, as placeholders: `time.Date?`.
    fn type_of(&mut self, text: &str) -> String {
        let (base, optional) = match text.strip_suffix('?') {
            Some(base) => (base, "?"),
            None => (text, ""),
        };
        let base = if base.contains('.') {
            self.n(base)
        } else {
            base.to_string()
        };
        format!("{base}{optional}")
    }

    /// A table the admin adds to the database: its accounts, its changes.
    fn own_table(&mut self, name: &str) -> String {
        let full = match self.spec.database.rsplit_once('.') {
            Some((module, _)) => format!("{module}.{name}"),
            None => name.to_string(),
        };
        self.n(&full)
    }

    /// Calls a method of a table's admin class.
    fn hook(&mut self, table: &TableSpec, method: &str, arguments: &str) -> Option<String> {
        let found = table.methods.get(method)?.clone();
        let class = self.n(table.admin_class.as_ref()?);
        Some(if found.instance {
            format!("{class}().{method}({arguments})")
        } else {
            format!("{class}.{method}({arguments})")
        })
    }

    /// The names every section may use.
    fn common(&mut self) -> Vec<Gap> {
        let server = self.server.clone();
        gaps![
            server = self.n(&server),
            signed_in = self.n("server.SignedIn"),
            sql_error = self.n("sql.SqlError"),
            administrator = self.n("admin.Administrator"),
            accounts = self.own_table(ACCOUNTS),
            instant = self.n("time.Instant"),
            duration = self.n("time.Duration"),
            date = self.n("time.Date"),
            now = self.n("time.now"),
        ]
        .into()
    }

    pub fn write(&mut self) {
        let common = self.common();
        let mut out = String::new();
        let mut add = |section: &str, gaps: &[Gap]| {
            out.push_str(&API.fill(section, &common, gaps));
            out.push('\n');
        };
        // `./app admin user add <name>`: the built program's runtime calls
        // this instead of the script, with the name and password in its
        // environment.
        add(
            "add_account",
            &gaps![
                environment = self.n("system.environment"),
                hash = self.n("security.hash_password"),
                panic = self.n("panic"),
            ],
        );
        add("values", &[]);
        add("accounts", &[]);
        add(
            "sign_in",
            &gaps![
                request = self.n("http.Request"),
                sign_in = self.n("server.SignIn"),
                sign_out = self.n("server.SignOut"),
                limit = self.n("server.Limit"),
                network = self.n("server.client_network"),
                verify = self.n("security.verify_password"),
            ],
        );
        // Search over every table, for the page's jump box.
        let mut hits = String::new();
        let mut joined_hits = "none#".to_string();
        for (index, table) in self.spec.tables.iter().enumerate() {
            if table.search.is_empty() {
                continue;
            }
            let _ = writeln!(hits, "hits#{index} = admin#{}#hits(who, q)!", table.slug);
            let _ = write!(joined_hits, ".append_all(hits#{index})");
        }
        add("search", &gaps![hits, joined = joined_hits]);
        let changes = self.own_table(CHANGES);
        if self.spec.history {
            add("changes", &gaps![changes]);
        }
        // The home page: how many rows each table has, and what changed.
        let recent = if self.spec.history {
            // Tables showing only some rows keep their changes to
            // themselves: each row's panel shows its own.
            let hidden = self.spec.tables.iter();
            let hidden = hidden.filter(|table| table.methods.contains_key("can_view"));
            let kept = joined(hidden, "", |table| {
                format!(".filter({changes}.table_name != \"{}\")", table.slug)
            });
            format!(
                "{changes}.query#(){kept}.order_by({changes}.id.descending()).limit(20).all()!.map(admin#change)"
            )
        } else {
            "[]".to_string()
        };
        let counts = joined(&self.spec.tables, ", ", |table| {
            format!("admin#{}#counted(who)!", table.slug)
        });
        add("home", &gaps![counts, recent]);
        self.source = out;
        let spec = self.spec;
        for table in &spec.tables {
            self.table(table, &common);
        }
    }

    /// The label of a row of `table` (`row` names it).
    fn label(&mut self, table: &TableSpec) -> String {
        if let Some(call) = self.hook(table, "label", "row") {
            return call;
        }
        // A row left without a name still has one to be picked by.
        let mut label = format!("\"{} {{row.id}}\"", table.short);
        for column in label_columns(table).into_iter().rev() {
            let text = if column.kind == "translated" {
                format!("row.{}.in(\"{}\")", column.field, self.default_language())
            } else {
                format!("row.{}", column.field)
            };
            label = format!("if !{text}.trim().is_empty() {{ {text} }} else {{ {label} }}");
        }
        label
    }

    /// The database's first language: translated columns are searched,
    /// sorted and named in it.
    fn default_language(&self) -> String {
        self.spec.languages.first().cloned().unwrap_or_default()
    }

    fn table(&mut self, spec: &TableSpec, common: &[Gap]) {
        let class = self.n(&spec.class);
        let prefix = format!("admin#{}", spec.slug);
        let mut common = common.to_vec();
        common.extend(gaps![
            class,
            table = prefix,
            slug = spec.slug,
            short = spec.short
        ]);
        let mut table = TableWriter {
            spec,
            class,
            prefix,
            common,
            out: String::new(),
        };
        self.values(&mut table);
        self.permissions(&mut table);
        self.shown(&mut table);
        self.detailed(&mut table);
        self.lists(&mut table);
        self.export(&mut table);
        self.searches(&mut table);
        self.checks(&mut table);
        self.changing(&mut table);
        self.files(&mut table);
        self.actions(&mut table);
        let text = self.in_default_language(&table);
        self.source.push_str(&text);
    }

    /// What the API gives and takes.
    fn values(&mut self, table: &mut TableWriter) {
        let mut inputs = String::new();
        // Fields without defaults first, as a class needs. A translated
        // column is given as an object of languages, maybe empty:
        // `{"en": "Hello"}`.
        let mut columns: Vec<&ColumnSpec> = table.editable().collect();
        columns.sort_by_key(|column| {
            column.kind != "translated" && (column.default.is_some() || column.optional)
        });
        for column in columns {
            let translated = column.kind == "translated";
            let type_text = if translated {
                format!("{}<{}>", self.n("sql.Translated"), column.type_text)
            } else {
                self.type_of(&column.type_text)
            };
            let default = match &column.default {
                Some(default) => {
                    let function = format!("{}#default#{}", table.prefix, column.field);
                    self.defaults
                        .push(default_function(&function, &column.type_text, default));
                    format!(" = {function}()")
                }
                None if column.optional && !translated => " = none".to_string(),
                None => String::new(),
            };
            let _ = writeln!(inputs, "{}: {type_text}{default}", column.field);
        }
        for many in &table.spec.many {
            let _ = writeln!(inputs, "{}: List<Int>? = none", many.field);
        }
        table.add("values", &gaps![inputs]);
    }

    /// A row's label, and what an administrator may do.
    fn permissions(&mut self, table: &mut TableWriter) {
        table.add("label", &gaps![label = self.label(table.spec)]);
        let allowed = || "true".to_string();
        for permission in ["can_view", "can_edit", "can_delete"] {
            let call = self.hook(table.spec, permission, "who, row");
            table.add(
                "permission",
                &gaps![permission, call = call.unwrap_or_else(allowed)],
            );
        }
        // New rows: `can_add(by)`, for the table rather than a row.
        let call = self.hook(table.spec, "can_add", "who");
        table.add("can_add", &gaps![call = call.unwrap_or_else(allowed)]);
    }

    /// A row as the page gets it: with the labels of what it refers to, and
    /// what its `column_...` methods compute.
    fn shown(&mut self, table: &mut TableWriter) {
        let mut labels = String::new();
        let mut references = 0;
        for column in &table.spec.columns {
            let Some(target) = column.reference else {
                continue;
            };
            let field = &column.field;
            labels.push_str(&table.fill(
                if column.optional {
                    "optional_reference_label"
                } else {
                    "reference_label"
                },
                &gaps![
                    field,
                    reference = field.strip_suffix("_id").unwrap_or(field),
                    target = format!("admin#{}", self.spec.tables[target].slug),
                    count = references,
                    next = references + 1,
                ],
            ));
            references += 1;
        }
        let mut computed = String::new();
        for (index, name) in table.spec.computed.iter().enumerate() {
            let method = format!("column_{name}");
            let bang = if table.spec.fails(&method) { "!" } else { "" };
            let call = self.hook(table.spec, &method, "row").unwrap_or_default();
            let _ = writeln!(
                computed,
                "computed#{} = computed#{index}.with(\"{name}\", {call}{bang})",
                index + 1
            );
        }
        table.add(
            "shown",
            &gaps![
                labels,
                computed,
                references,
                columns = table.spec.computed.len()
            ],
        );
    }

    /// One row, for its panel: with its many-to-many relations' rows; and
    /// the links an edit gives.
    fn detailed(&mut self, table: &mut TableWriter) {
        let mut choices = String::new();
        let mut links = String::new();
        for (index, many) in table.spec.many.iter().enumerate() {
            let target = &self.spec.tables[many.target];
            let gaps = gaps![
                index,
                next = index + 1,
                field = many.field,
                target = format!("admin#{}", target.slug),
                target_class = self.n(&target.class),
            ];
            choices.push_str(&table.fill("choice", &gaps));
            links.push_str(&table.fill("link_one", &gaps));
        }
        table.add("detailed", &gaps![choices, count = table.spec.many.len()]);
        table.add("link", &gaps![links]);
    }

    /// The columns a list may be filtered by. A table shown in the panels
    /// of another is also filtered by its reference to it.
    fn filters(&self, table: &TableWriter) -> Vec<String> {
        let mut filters = table.spec.filters.clone();
        for other in &self.spec.tables {
            for related in &other.related {
                if self.spec.tables[related.table].class == table.spec.class
                    && !filters.contains(&related.field)
                {
                    filters.push(related.field.clone());
                }
            }
        }
        filters
    }

    /// The names of the filters in a list's address: `where_author_id`.
    fn filter_names(&self, table: &TableWriter) -> Vec<String> {
        let mut names = Vec::new();
        for field in self.filters(table) {
            if table
                .column(&field)
                .is_some_and(|column| column.kind == "date")
            {
                names.push(format!("where_{field}_from"));
                names.push(format!("where_{field}_to"));
            } else {
                names.push(format!("where_{field}"));
            }
        }
        names
    }

    /// The query of a list: search, filters, order. Each step starts from
    /// the one before, `q#0`, `q#1`...
    fn query(&mut self, table: &TableWriter) -> String {
        let class = &table.class;
        let mut query = format!("q#0 = {class}.query#()\n");
        let mut step = 0;
        if !table.spec.search.is_empty() {
            let _ = writeln!(
                query,
                "q#1 = if search.is_empty() {{ q#0 }} else {{ q#0.filter({}) }}",
                table.search("search"),
            );
            step += 1;
        }
        for field in &self.filters(table) {
            let Some(column) = table.column(field) else {
                continue;
            };
            let none = if column.optional {
                format!("\"none\" => q#{step}.filter({class}.{field} == none)\n")
            } else {
                String::new()
            };
            let (section, gaps) = match column.kind {
                "bool" => ("filter_bool", gaps![none].to_vec()),
                "enum" => {
                    let (enumeration, variants) = column.enumeration.clone().unwrap_or_default();
                    let enumeration = self.n(&enumeration);
                    let mut variants = joined(&variants, "", |variant| {
                        format!(
                            "\"{variant}\" => q#{step}.filter({class}.{field} == {enumeration}.{variant})\n"
                        )
                    });
                    variants.push_str(&none);
                    ("filter_enum", gaps![variants].to_vec())
                }
                "reference" if column.optional => {
                    let none = format!(
                        "if where_{field} == \"none\" {{ q#{step}.filter({class}.{field} == none) }} else {{ "
                    );
                    ("filter_reference", gaps![none, close = " }"].to_vec())
                }
                "reference" => ("filter_reference", gaps![none = "", close = ""].to_vec()),
                "date" => ("filter_date", Vec::new()),
                "instant" => ("filter_instant", Vec::new()),
                _ => continue,
            };
            let steps = gaps![field, step, next = step + 1];
            query.push_str(&table.fill(section, &[&gaps[..], &steps].concat()));
            step += 1;
        }
        let mut sortable: Vec<&str> = vec!["id"];
        for field in &table.spec.list {
            if !sortable.contains(&field.as_str()) && !table.spec.computed.contains(field) {
                sortable.push(field);
            }
        }
        let orders = joined(sortable, "", |field| {
            format!(
                "\"{field}\" => q#{step}.order_by({})\n\"-{field}\" => q#{step}.order_by({})\n",
                table.order(field),
                table.order(&format!("-{field}"))
            )
        });
        let order = table.order(&table.spec.order);
        query.push_str(&table.fill("sorted", &gaps![orders, step, order]));
        query
    }

    /// The list of rows, their ids, and how many there are for the home
    /// page.
    fn lists(&mut self, table: &mut TableWriter) {
        let names = self.filter_names(table);
        let parameters = joined(&names, "", |name| format!(", {name}: String = \"\""));
        let given = joined(&names, "", |name| format!(", {name} = {name}"));
        table.common.extend(gaps![parameters, given]);
        let query = self.query(table);
        let visible = table.visible();
        let read = if table.narrowed() {
            table.fill("found_visible", &gaps![visible])
        } else {
            table.fill("found_all", &[])
        };
        table.add("found", &gaps![query, read]);
        table.add("list", &gaps![per_page = self.spec.per_page]);
        let class = &table.class;
        let total = if table.narrowed() {
            format!("{visible}total = {class}.all()!.filter(visible).length()\n")
        } else {
            format!("total = {class}.count()!\n")
        };
        table.add("counted", &gaps![total]);
    }

    /// A spreadsheet of the rows found, or picked.
    fn export(&mut self, table: &mut TableWriter) {
        let cell = self.n("admin.spreadsheet_cell");
        let spec = table.spec;
        // Each column's title, and what gives its text.
        let mut columns: Vec<(String, String)> = Vec::new();
        for field in &spec.order_of_fields() {
            if let Some(many) = spec.many.iter().find(|many| many.field == *field) {
                columns.push((
                    many.label.clone(),
                    format!("{cell}((shown.many.get(\"{field}\") ?? []).map(named).join(\", \"))"),
                ));
                continue;
            }
            let named = spec.columns.iter().find(|column| column.field == *field);
            let Some(column) = named.filter(|column| column.widget != "password") else {
                continue;
            };
            let value = format!("row.{field}");
            if let Some((enumeration, variants)) = &column.enumeration {
                let enumeration = self.n(enumeration);
                let variants = joined(variants, "", |variant| {
                    format!("{enumeration}.{variant} => \"{variant}\"\n")
                });
                table.add("variant_names", &gaps![field, enumeration, variants]);
            }
            if column.kind == "translated" {
                for language in &self.spec.languages {
                    columns.push((
                        format!("{} ({language})", column.label),
                        format!("{cell}({value}.exactly(\"{language}\") ?? \"\")"),
                    ));
                }
                continue;
            }
            let title = if column.is_key() {
                "id".to_string()
            } else if column.kind == "reference" {
                format!("{} id", column.label)
            } else {
                column.label.clone()
            };
            let text = match column.kind {
                "string" => format!("{cell}({value})"),
                "date" | "instant" => format!("{value}.to_string()"),
                "enum" => format!("{}#name#{field}({value})", table.prefix),
                _ => format!("\"{{{value}}}\""),
            };
            columns.push((
                title,
                if column.optional {
                    format!("{value} ? {text} : \"\"")
                } else {
                    text
                },
            ));
            if column.kind == "reference" {
                columns.push((
                    column.label.clone(),
                    format!("{cell}(shown.labels.get(\"{field}\") ?? \"\")"),
                ));
            }
        }
        for name in &spec.computed {
            columns.push((
                words(name),
                format!("{cell}(shown.computed.get(\"{name}\") ?? \"\")"),
            ));
        }
        table.add(
            "export",
            &gaps![
                titles = joined(&columns, ", ", |(title, _)| format!(
                    "\"{}\"",
                    escaped(title)
                )),
                cells = joined(&columns, ", ", |(_, cell)| cell.clone()),
                all = "1000000000",
                response = self.n("http.Response"),
                spreadsheet = self.n("admin.spreadsheet"),
            ],
        );
    }

    /// The jump box's hits, the choices for the forms of tables referring to
    /// this one, and one row.
    fn searches(&mut self, table: &mut TableWriter) {
        let order = table.order(&table.spec.order);
        let visible = table.visible();
        let class = &table.class;
        let mut search_choice = format!("{class}.query#()");
        if !table.spec.search.is_empty() {
            search_choice = format!(
                "if search.is_empty() {{ {search_choice} }} else {{ {class}.filter({}) }}",
                table.search("search")
            );
            let (conditions, first) = (table.search("q"), table.first(5));
            table.add("hits", &gaps![visible, conditions, order, first]);
        }
        let first = table.first(20);
        table.add("choices", &gaps![visible, search_choice, order, first]);
        table.add("find", &[]);
    }

    /// Checking a row before it is saved.
    fn checks(&mut self, table: &mut TableWriter) {
        let validate = match self.hook(table.spec, "validate", "row") {
            Some(call) if table.spec.fails("validate") => table.fill("validate", &gaps![call]),
            Some(call) => call,
            None => "row".to_string(),
        };
        table.add("checked", &gaps![validate]);
        // Text the form marks as required is not blank. A row already saved
        // without it can still be changed.
        let (mut required, mut still_required) = (String::new(), String::new());
        for column in table.spec.columns.iter().filter(|column| {
            column.is_text()
                && !column.optional
                && !column.has_default
                && !column.read_only
                && !column.hidden
        }) {
            let field = &column.field;
            let value = if column.kind == "translated" {
                format!("{field}.in(\"{}\")", self.default_language())
            } else {
                field.clone()
            };
            let gaps = gaps![field, value, label = escaped(&column.label), new = ""];
            required.push_str(&table.fill("required", &gaps));
            let new = gaps![new = format!(" && !before.{value}.trim().is_empty()")];
            still_required.push_str(&table.fill("required", &[&new[..], &gaps].concat()));
        }
        table.add("complete", &gaps![required, still_required]);
    }

    /// What the history keeps (`history = true`) of a change made to `row`.
    fn note(&self, table: &TableWriter, row: &str, done: &str, fields: &str) -> String {
        if self.spec.history {
            table.fill("note", &gaps![row, done, fields])
        } else {
            String::new()
        }
    }

    /// The names of the fields an edit changed, for the history.
    fn compared(&self, table: &TableWriter) -> String {
        let mut fields = String::new();
        let mut index = 0;
        let mut compare = |same: String, label: &str| {
            let label = escaped(label);
            fields.push_str(&table.fill("compare", &gaps![index, next = index + 1, same, label]));
            index += 1;
        };
        for column in table.editable().filter(|column| !column.read_only) {
            let field = &column.field;
            let same = if column.kind == "translated" {
                joined(&self.spec.languages, " && ", |language| {
                    format!(
                        "found.{field}.exactly(\"{language}\") == saved.{field}.exactly(\"{language}\")"
                    )
                })
            } else {
                format!("found.{field} == saved.{field}")
            };
            compare(same, &column.label);
        }
        for (at, many) in table.spec.many.iter().enumerate() {
            let same = format!("linked#{at} == {}#linked#{at}(saved)!", table.prefix);
            compare(same, &many.label);
        }
        let note = self.note(table, "saved", "changed", "changed#");
        table.fill("compared", &gaps![fields, count = index, note])
    }

    /// Creating, changing and deleting rows, and what the history has of
    /// one.
    fn changing(&mut self, table: &mut TableWriter) {
        let history = self.spec.history;
        let mut linked = String::new();
        let mut compared = String::new();
        if history {
            compared = self.compared(table);
            for (at, many) in table.spec.many.iter().enumerate() {
                let target = self.n(&self.spec.tables[many.target].class);
                table.add("linked", &gaps![at, target, field = many.field]);
                let _ = writeln!(linked, "linked#{at} = {}#linked#{at}(found)!", table.prefix);
            }
        }
        let from = |source: &str, columns: &mut dyn Iterator<Item = &ColumnSpec>| {
            joined(columns, ", ", |column| {
                format!("{field} = {source}.{field}", field = column.field)
            })
        };
        let all = from("input", &mut table.editable());
        let created = from("checked", &mut table.editable());
        let added = self.note(table, "made", "added", "\"\"");
        table.add("create", &gaps![all, created, added]);
        let changed = from(
            "input",
            &mut table.editable().filter(|column| !column.read_only),
        );
        let changed = if changed.is_empty() {
            "found".to_string()
        } else {
            format!("found.with({changed})")
        };
        table.add("update", &gaps![changed, linked, compared]);
        let deleted = self.note(table, "found", "deleted", "\"\"");
        table.add("delete", &gaps![deleted]);
        let gone = self.note(table, "row", "deleted", "\"\"");
        table.add("delete_picked", &gaps![gone]);
        if history {
            table.add("changes", &gaps![changes = self.own_table(CHANGES)]);
        }
    }

    /// Files and pictures, stored in the server's media folder under the
    /// table's name; the form then saves the path.
    fn files(&mut self, table: &mut TableWriter) {
        for column in &table.spec.columns {
            let kind = match column.widget.as_str() {
                "file" => self.n("server.Upload"),
                "image" => self.n("server.Image"),
                _ => continue,
            };
            let form = self.n("server.Form");
            table.add("file", &gaps![field = column.field, kind, form]);
        }
    }

    /// Actions on the rows picked in the list.
    fn actions(&mut self, table: &mut TableWriter) {
        for action in &table.spec.actions {
            let method = format!("action_{action}");
            let call = self.hook(table.spec, &method, "rows").unwrap_or_default();
            let run = if table.spec.fails(&method) {
                table.fill("fallible_action", &gaps![call])
            } else {
                format!("message = {call}")
            };
            let note = self.note(table, "row", &words(action), "\"\"");
            let noted = if note.is_empty() {
                note
            } else {
                table.fill("action_notes", &gaps![note])
            };
            table.add("action", &gaps![action, run, noted]);
        }
    }

    /// What was written for a table, its conditions and orders naming a
    /// translated column's language.
    fn in_default_language(&self, table: &TableWriter) -> String {
        let mut out = table.out.clone();
        let class = &table.class;
        let language = self.default_language();
        for column in &table.spec.columns {
            if column.kind != "translated" {
                continue;
            }
            let plain = format!("{class}.{}", column.field);
            let named = format!("{plain}.in(\"{language}\")");
            for (before, after) in [
                ("", ".icontains("),
                ("", ".descending()"),
                ("order_by(", ")"),
            ] {
                out = out.replace(
                    &format!("{before}{plain}{after}"),
                    &format!("{before}{named}{after}"),
                );
            }
        }
        out
    }
}

/// `text` inside a generated string literal.
fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('{', "\\{")
        .replace('}', "\\}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_is_used() {
        let source = include_str!("writer.rs");
        for template in [API, TABLE] {
            for section in template.sections() {
                assert!(
                    source.contains(&format!("\"{section}\"")),
                    "{}: `{section}` is used by nothing",
                    template.name
                );
            }
        }
    }
}
