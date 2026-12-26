//! The syntax tree produced by the parser.
//!
//! The tree records what was written, not what it means: names are not
//! resolved and nothing is type checked yet. Every node carries the span of
//! source text it came from so later phases can report errors precisely.

use crate::source::Span;
use std::sync::Arc;

/// A `Float` written in the source. Its bits are hashed, so that the tree can
/// be (the checker compares what it checked before by hash).
#[derive(Clone, Copy, PartialEq)]
pub struct Real(pub f64);

impl std::hash::Hash for Real {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl std::fmt::Debug for Real {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub items: Vec<Item>,
    /// The names declared `private`: other files cannot import them.
    pub private: Vec<Identifier>,
    /// The fields and methods declared `private`: only the file of their
    /// class can use them.
    pub private_members: Vec<PrivateMember>,
    /// The position just after the last source file: what comes after it was
    /// written by the compiler.
    pub sources_end: usize,
    /// The `for` loops that only add rows to a table, by their span: see
    /// `sql::bulk`.
    pub bulk_loops: Vec<Span>,
    /// The migrations of the declared databases, found and replayed by the
    /// module loader.
    pub migrations: Vec<crate::sql::migrate::DatabaseMigrations>,
    /// The OpenAPI document of each web server app (`app = Server(...)`),
    /// by the app's name, once the apps are expanded.
    pub openapi: Vec<(String, String)>,
    /// The paths of the routes of the page apps (`app = Page(...)` with
    /// `@app.route("/blog/{slug}")`), once the apps are expanded: a server
    /// that builds the page in serves it at these paths.
    pub page_paths: Vec<String>,
    /// The full names of the accounts tables (`AdminUser`) an admin added
    /// to its database, once the admin is expanded.
    pub admin_accounts: Vec<String>,
    /// The `table User` lines of databases, by the table's full name, once
    /// the loader has moved the tables they name into their databases.
    pub listed_tables: Vec<Identifier>,
    /// Each name written in an import (the imported name, and its `as`
    /// name), with the span of the declaration's name it stands for: what
    /// the language server finds, renames and completes. Set by the loader.
    pub imported_names: Vec<(Span, Span)>,
    /// The program's own statements when it only applies migrations (`dst
    /// migrate`): not run, but the indexes derived from its queries are
    /// read from them too (spec item 158).
    pub set_aside: Vec<Item>,
    /// The position just after the entry script: spans from there on are in
    /// imported files (the project's other files, library modules and the
    /// built-in declarations). Set by the loader; a program parsed alone is
    /// all entry script.
    pub entry_end: usize,
}

/// `private name: Type` or `private fun name()` in a class.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct PrivateMember {
    /// The member's name, where it is declared.
    pub name: Span,
    /// All of the file declaring it.
    pub file: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum Item {
    Function(Function),
    Class(Class),
    /// `enum Name { ... }`, followed by the items of its variants and
    /// methods (see [`Enum`]).
    Enum(Enum),
    TypeDeclaration(TypeDeclaration),
    /// A statement written outside any function. Allowed in the entry script,
    /// where top-level statements run as the program; files that are imported
    /// may only declare things.
    Statement(Statement),
    /// `from geometry.shapes import Circle, area`. The module loader
    /// resolves these and removes them before checking.
    Import(Import),
    /// `database Shop on sqlite("app.db") { table User { ... } ... }`. The
    /// `sql` pass turns it into classes and functions before checking.
    Database(Database),
    /// `table User { ... }` at the top level of a file: a table declared
    /// outside its database, which lists it as `table User`. The module
    /// loader moves it into that database.
    Table(Table),
    /// `migration Shop { steps }`: one step of a database's schema history,
    /// the only item of a file in `migrations/Shop/`. The module loader
    /// replays these and removes them before checking.
    Migration(Migration),
    /// `@logged @app.get("/users/{id}") fun show(id: Int) { ... }`: a
    /// function or class with annotations. The annotation pass turns them
    /// into plain functions before checking.
    Annotated(Annotated),
    /// `app = Server(title = "Shop")` or `users = Router(prefix = "/users")`
    /// at the top level of any file: a web application that annotations
    /// attach routes to. The loader makes these out of top-level bindings;
    /// the `web` pass turns them into functions before checking.
    App(App),
    /// `foreign "m" { fun cosine(x: Float) -> Float = "cos" }`: functions of
    /// a C library. The module loader turns each into a plain function whose
    /// body calls the C function ([`ExpressionKind::Foreign`]).
    Foreign(Foreign),
    /// `store Visits: Int (limit = 1000)`: values kept in the program's
    /// memory by text key, shared by everything that runs. The `stores`
    /// pass turns it into a class of functions before checking.
    Store(StoreDeclaration),
    /// `redis Cache on redis(url) { keys }`: declared keys of a Redis
    /// server. The `redis` pass turns them into classes before checking.
    Redis(RedisBlock),
}

/// `store Name: Type`, with settings in parentheses after the type.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct StoreDeclaration {
    pub name: Identifier,
    pub value_type: TypeExpression,
    /// `limit = 1000`: the most keys kept; the least recently used key is
    /// dropped to make room.
    pub limit: Option<Expression>,
    /// `on redis(url)`: the values live in Redis, shared by every instance
    /// of the program, in place of its memory.
    pub location: Option<Expression>,
    pub span: Span,
}

/// `redis Cache on redis(url) { list Inbox(user: Int): Message ... }`: keys
/// of a Redis server, each declared with its kind and its values' type. The
/// `redis` pass turns each key into a class before checking.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct RedisBlock {
    pub name: Identifier,
    pub location: Expression,
    pub keys: Vec<RedisKey>,
    pub span: Span,
}

/// One key of a [`RedisBlock`]: `list Inbox(user: Int): Message`. With
/// parameters it stands for a family of keys, one per argument
/// (`Inbox:5`).
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct RedisKey {
    pub kind: RedisKind,
    pub name: Identifier,
    pub parameters: Vec<Parameter>,
    /// The values' type; none for a counter.
    pub value_type: Option<TypeExpression>,
    pub span: Span,
}

/// What a [`RedisKey`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RedisKind {
    /// One value.
    Value,
    /// A whole number, changed in place.
    Counter,
    List,
    Set,
    /// Values by text field.
    Hash,
    /// Items without repeats, each with a score, kept in score order.
    Sorted,
    /// Entries appended with an id, read back from any point.
    Stream,
    /// Messages published to whoever listens; nothing is kept.
    Channel,
}

impl RedisKind {
    /// The word declaring a key of this kind.
    pub fn word(self) -> &'static str {
        match self {
            RedisKind::Value => "value",
            RedisKind::Counter => "counter",
            RedisKind::List => "list",
            RedisKind::Set => "set",
            RedisKind::Hash => "hash",
            RedisKind::Sorted => "sorted",
            RedisKind::Stream => "stream",
            RedisKind::Channel => "channel",
        }
    }

    pub fn from_word(word: &str) -> Option<RedisKind> {
        [
            RedisKind::Value,
            RedisKind::Counter,
            RedisKind::List,
            RedisKind::Set,
            RedisKind::Hash,
            RedisKind::Sorted,
            RedisKind::Stream,
            RedisKind::Channel,
        ]
        .into_iter()
        .find(|kind| kind.word() == word)
    }
}

/// `foreign "library" { declarations }`.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Foreign {
    /// What to link, as written: `"m"` links `-lm`.
    pub library: String,
    /// `handle Database = "sqlite3_close"` lines.
    pub handles: Vec<ForeignHandle>,
    /// `struct Point { x: Float, y: Float }` lines.
    pub structs: Vec<Arc<ForeignStruct>>,
    /// `callback Compare(a: Pointer, b: Pointer) -> Int32` lines.
    pub callbacks: Vec<Arc<ForeignCallback>>,
    pub functions: Vec<ForeignFunction>,
    pub span: Span,
}

/// `struct Name { field: CType, ... }` in a foreign block: a C struct passed
/// and given by value, seen as a class of its own with these fields.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ForeignStruct {
    pub name: Identifier,
    pub fields: Vec<(Identifier, ForeignTypeExpression)>,
    pub span: Span,
}

/// `callback Name(parameter: CType, ...) -> CType` in a foreign block: the
/// type of a C function pointer, which takes a Destrier function of the
/// matching types.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ForeignCallback {
    pub name: Identifier,
    pub parameters: Vec<(Identifier, ForeignTypeExpression)>,
    pub result: Option<ForeignTypeExpression>,
    pub span: Span,
}

/// `handle Name = "release"` in a foreign block: a pointer the program
/// owns, seen as a class of its own, given to the C function `release`
/// after its last use (or when a `with` block closes it).
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ForeignHandle {
    pub name: Identifier,
    pub release: String,
    pub span: Span,
}

/// `fun name(parameter: CType, ...) -> CType = "c_name"` in a `foreign`
/// block.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ForeignFunction {
    pub name: Identifier,
    pub parameters: Vec<(Identifier, ForeignTypeExpression)>,
    /// `None` when the C function returns nothing (`void`).
    pub result: Option<ForeignTypeExpression>,
    /// The C function's name, when it differs from `name`.
    pub symbol: Option<String>,
    /// `pure fun`: the C function has no effects, so its calls are ordered
    /// with nothing.
    pub pure: bool,
    pub span: Span,
}

/// A C type in a foreign declaration, as written.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ForeignTypeExpression {
    pub ty: ForeignType,
    /// For [`ForeignType::Handle`]: the handle's name, then its release
    /// function, once the parser has found its declaration.
    pub handle: Option<(String, String)>,
    /// `String?`, `Pointer?` or `Database?`: a null pointer stands for none.
    pub optional: bool,
    /// For [`ForeignType::List`]: the element's C type.
    pub element: Option<Box<ForeignTypeExpression>>,
    /// For [`ForeignType::Struct`] and [`ForeignType::Callback`]: the
    /// declaration, once the parser has found it.
    pub structure: Option<Arc<ForeignStruct>>,
    pub callback: Option<Arc<ForeignCallback>>,
    /// `out module: Pointer`: the C function takes a pointer to a value of
    /// this type and writes it; the call gives it in a field of its result.
    pub out: bool,
    pub span: Span,
}

/// The parameters `(name: CType, out other: CType)`, as written.
pub fn foreign_parameters_text(parameters: &[(Identifier, ForeignTypeExpression)]) -> String {
    let parameters: Vec<String> = parameters
        .iter()
        .map(|(name, ty)| {
            let out = if ty.out { "out " } else { "" };
            format!("{out}{}: {}", name.name, ty.written())
        })
        .collect();
    parameters.join(", ")
}

impl ForeignTypeExpression {
    /// As written: `Int32`, `Database?`.
    pub fn written(&self) -> String {
        if let Some(element) = &self.element {
            return format!("List<{}>", element.written());
        }
        let name = match (&self.handle, &self.structure, &self.callback) {
            (Some((name, _)), _, _) => name.as_str(),
            (_, Some(structure), _) => structure.name.name.as_str(),
            (_, _, Some(callback)) => callback.name.name.as_str(),
            _ => self.ty.name(),
        };
        format!("{name}{}", if self.optional { "?" } else { "" })
    }

    /// A plain C type (no handle, struct, list or callback).
    pub fn plain(ty: ForeignType, span: Span) -> ForeignTypeExpression {
        ForeignTypeExpression {
            ty,
            handle: None,
            optional: false,
            element: None,
            structure: None,
            callback: None,
            out: false,
            span,
        }
    }
}

/// The C types a foreign function may take and give.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ForeignType {
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    /// `size_t`.
    Size,
    /// `float`.
    Float32,
    /// `double`.
    Float,
    /// `bool` (C99 `_Bool`).
    Bool,
    /// `const char *`, text in UTF-8 ending with a NUL.
    String,
    /// `void *`.
    Pointer,
    /// A `handle` of a foreign block: a `void *` the program owns.
    Handle,
    /// A `struct` of a foreign block, by value.
    Struct,
    /// `List<Int32>`: a C array of the element type, copied from a list.
    List,
    /// A `callback` of a foreign block: a C function pointer.
    Callback,
}

impl ForeignType {
    /// Every type, with the name it is written by.
    pub const ALL: [(&'static str, ForeignType); 14] = [
        ("Int8", ForeignType::Int8),
        ("Int16", ForeignType::Int16),
        ("Int32", ForeignType::Int32),
        ("Int64", ForeignType::Int64),
        ("UInt8", ForeignType::UInt8),
        ("UInt16", ForeignType::UInt16),
        ("UInt32", ForeignType::UInt32),
        ("UInt64", ForeignType::UInt64),
        ("Size", ForeignType::Size),
        ("Float32", ForeignType::Float32),
        ("Float", ForeignType::Float),
        ("Bool", ForeignType::Bool),
        ("String", ForeignType::String),
        ("Pointer", ForeignType::Pointer),
    ];

    pub fn from_name(name: &str) -> Option<ForeignType> {
        Self::ALL
            .iter()
            .find(|(written, _)| *written == name)
            .map(|(_, ty)| *ty)
    }

    pub fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, ty)| *ty == self)
            .map(|(name, _)| *name)
            .unwrap_or("?")
    }

    /// The C spelling, for the generated C code.
    pub fn c_name(self) -> &'static str {
        match self {
            ForeignType::Int8 => "int8_t",
            ForeignType::Int16 => "int16_t",
            ForeignType::Int32 => "int32_t",
            ForeignType::Int64 => "int64_t",
            ForeignType::UInt8 => "uint8_t",
            ForeignType::UInt16 => "uint16_t",
            ForeignType::UInt32 => "uint32_t",
            ForeignType::UInt64 => "uint64_t",
            ForeignType::Size => "size_t",
            ForeignType::Float32 => "float",
            ForeignType::Float => "double",
            ForeignType::Bool => "bool",
            ForeignType::String => "const char *",
            ForeignType::Pointer
            | ForeignType::Handle
            | ForeignType::List
            | ForeignType::Callback => "void *",
            // Written per struct (src/foreign.rs).
            ForeignType::Struct => "struct",
        }
    }

    /// Whether this is one of the integer types, seen as `Int` in Destrier.
    pub fn is_integer(self) -> bool {
        !matches!(
            self,
            ForeignType::Float32
                | ForeignType::Float
                | ForeignType::Bool
                | ForeignType::String
                | ForeignType::Pointer
                | ForeignType::Handle
                | ForeignType::Struct
                | ForeignType::List
                | ForeignType::Callback
        )
    }

    /// A number or `Bool` or `Pointer`: what a struct's field, a list's
    /// element or a callback's parameter may be.
    pub fn is_scalar(self) -> bool {
        self.is_integer()
            || matches!(
                self,
                ForeignType::Float32
                    | ForeignType::Float
                    | ForeignType::Bool
                    | ForeignType::Pointer
            )
    }
}

/// The call of a C function that a foreign function's body is.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ForeignCall {
    /// The library, as written after `foreign`.
    pub library: String,
    /// The C function's name.
    pub symbol: String,
    /// The C types of the parameters, in order; the arguments are the
    /// function's parameters, of the matching Destrier types.
    pub parameters: Vec<ForeignTypeExpression>,
    /// The `out` parameters, which take no argument: where each comes among
    /// all of C's parameters, in order, and the field of the result struct
    /// it is given in. With them, what C returns is the field `result`.
    pub outs: Vec<(usize, usize)>,
    pub result: Option<ForeignTypeExpression>,
    pub arguments: Vec<Expression>,
    /// The `close()` method of a handle: gives the pointer to its release
    /// function now (`symbol`), and leaves the handle closed.
    pub closes: bool,
    /// Declared `pure fun`: no effects.
    pub pure: bool,
}

/// Annotations before a declaration, outermost first.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Annotated {
    /// Each `@expression`, in the order written: the first is applied last.
    pub annotations: Vec<Expression>,
    /// A function or a class.
    pub item: Box<Item>,
    pub span: Span,
}

/// Whether an [`App`] is a whole server or a router.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppKind {
    Server,
    Router,
    /// `app = Page(...)` of the `browser` module: a page whose routes are
    /// functions annotated `@app.route(path)`.
    Page,
    /// `admin = Admin(Shop, ...)` of the `admin` module: the admin pages of
    /// a database, served by the server whose `admin` setting names it.
    Admin,
}

/// `name = Server(arguments)` or `name = Router(arguments)` at the top
/// level.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct App {
    pub name: Identifier,
    pub kind: AppKind,
    /// The callee as written, `Server` or `Router` (renamed like any name).
    pub callee: Expression,
    pub arguments: Vec<Argument>,
    pub span: Span,
}

/// `database Name on location { tables, views and triggers }`: a database's
/// schema and where it lives. Each table is also a top-level class of rows,
/// named by the table's own name.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Database {
    pub name: Identifier,
    /// The expression after `on`: a `sql.Location` (`sqlite(path)` or
    /// `postgres(url)`), evaluated when the database is first used.
    pub location: Expression,
    /// In the order written.
    pub members: Vec<DatabaseMember>,
    /// `migrate on open` among the members: the program applies the
    /// database's pending migrations before it first uses it.
    pub migrate_on_open: Option<Span>,
    /// `languages ["en", "fr"]` among the members: the languages of its
    /// `Translated<T>` columns, the first being the default. The list
    /// literal, and the span of the whole line.
    pub languages: Option<(Expression, Span)>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum DatabaseMember {
    Table(Table),
    /// `table User`, with no body: a table declared at the top level of a
    /// file (this one or an imported one). The module loader replaces it
    /// with that table.
    Listed(Identifier),
    View(View),
    Trigger(Trigger),
    /// `list Inbox(user: Int): Message`: a key of a database on Redis
    /// (`redis(url)`), which only Redis has.
    Key(RedisKey),
}

/// `table User { name: String unique  team: Team on delete cascade }`. Every
/// table also has an `id: Int` key, assigned by the database.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Table {
    pub name: Identifier,
    pub columns: Vec<Column>,
    /// `unique (santa, person)` lines.
    pub unique: Vec<UniqueKey>,
    pub span: Span,
}

/// `unique (santa, person)` in a table: no two rows may hold the same
/// values in all of these columns.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct UniqueKey {
    /// As declared: `santa`, for a reference held in `santa_id`.
    pub columns: Vec<Identifier>,
    pub span: Span,
}

impl UniqueKey {
    /// `(santa, person)`.
    pub fn text(&self) -> String {
        let names: Vec<&str> = self
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        format!("({})", names.join(", "))
    }

    /// Whether both are of the same columns, in whatever order.
    pub fn same(&self, other: &UniqueKey) -> bool {
        let has = |key: &UniqueKey, name: &str| key.columns.iter().any(|found| found.name == name);
        self.columns.len() == other.columns.len()
            && self.columns.iter().all(|column| has(other, &column.name))
            && other.columns.iter().all(|column| has(self, &column.name))
    }
}

/// A table's column: a field, with what follows its type.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Column {
    pub field: Field,
    /// `unique`: no two rows may hold the same value.
    pub unique: bool,
    /// `on delete cascade`, for a column referring to another table.
    pub on_delete: Option<(OnDelete, Span)>,
    /// `through ProjectTechnology`, for a many-to-many relation
    /// (`technologies: List<Technology>`): the declared table linking the
    /// rows, instead of one made for the relation.
    pub through: Option<Identifier>,
    /// `back projects`, for a many-to-many relation: the name the other
    /// table reads the relation by (`technology.projects`).
    pub back: Option<Identifier>,
    /// `Vector(1536)`: a vector column's number of dimensions. `Decimal(2)`:
    /// a decimal column's digits after the point.
    pub dimensions: Option<(i64, Span)>,
    /// `(index)`: the database keeps an index on the column, for raw SQL
    /// the compiler cannot read (it derives the indexes of the queries it
    /// does read, spec item 158). After a vector column, `(index)` or
    /// `(index = l2)` is an approximate search index, by the distance given
    /// (cosine when none is).
    pub index: Option<(Option<Identifier>, Span)>,
}

/// What deleting a referenced row does to the rows referring to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OnDelete {
    /// `cascade`: they are deleted too.
    Cascade,
    /// `clear`: their reference becomes none (the column must be optional).
    Clear,
    /// `restrict`: the delete fails while they exist (the default).
    Restrict,
}

impl OnDelete {
    pub fn word(self) -> &'static str {
        match self {
            OnDelete::Cascade => "cascade",
            OnDelete::Clear => "clear",
            OnDelete::Restrict => "restrict",
        }
    }
}

/// `view Name { "SELECT ..." }`: a stored query, read through raw SQL.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct View {
    pub name: Identifier,
    pub query: Expression,
    pub span: Span,
}

/// `trigger name after insert on Table { "SQL" }`: SQL the database runs
/// for each row the event touches; `new` and `old` name that row.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Trigger {
    pub name: Identifier,
    /// `before` or `after`.
    pub timing: Identifier,
    /// `insert`, `update` or `delete`.
    pub event: Identifier,
    pub table: Identifier,
    pub body: Expression,
    pub span: Span,
}

/// `migration Shop { ... }`: what one migration file does to the schema of
/// the database `Shop`, in order, then an optional `data { ... }` block of
/// Destrier run with the tables as they are after those steps.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Migration {
    pub database: Identifier,
    pub steps: Vec<MigrationStep>,
    pub data: Option<Block>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct MigrationStep {
    pub kind: StepKind,
    /// `destructive` before the step: required on the steps that drop data.
    pub destructive: Option<Span>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum StepKind {
    /// `create table Name { columns }`
    CreateTable(Table),
    /// `drop table Name`
    DropTable(Identifier),
    /// `rename table Old to New`
    RenameTable { from: Identifier, to: Identifier },
    /// `add Table.name: Type ... [after column]`; without `after`, the
    /// column goes last.
    AddColumn {
        table: Identifier,
        column: Column,
        after: Option<Identifier>,
    },
    /// `drop Table.name`
    DropColumn {
        table: Identifier,
        column: Identifier,
    },
    /// `rename Table.old to new`
    RenameColumn {
        table: Identifier,
        from: Identifier,
        to: Identifier,
    },
    /// `move Table.name after other`: puts the column after another one
    /// (SQLite keeps columns in order; Postgres needs nothing done).
    MoveColumn {
        table: Identifier,
        column: Identifier,
        after: Identifier,
    },
    /// `change Table.name: Type ...`: the column's new declaration, of the
    /// same kind of value.
    ChangeColumn { table: Identifier, column: Column },
    /// `add unique Table (a, b)`
    AddUnique { table: Identifier, key: UniqueKey },
    /// `drop unique Table (a, b)`
    DropUnique { table: Identifier, key: UniqueKey },
    /// `create view Name { "SELECT ..." }`
    CreateView(View),
    /// `drop view Name`
    DropView(Identifier),
    /// `create trigger name after insert on Table { "SQL" }`
    CreateTrigger(Trigger),
    /// `drop trigger name`
    DropTrigger(Identifier),
}

impl StepKind {
    /// Whether the step throws data away, and so must be marked
    /// `destructive`.
    pub fn is_destructive(&self) -> bool {
        matches!(self, StepKind::DropTable(_) | StepKind::DropColumn { .. })
    }
}

/// `from path.to.module import a, b`: brings the declarations `a` and `b`
/// of the file `path/to/module.dst` in as plain names. `from .module` is
/// relative to the importing file. `import a as c` binds `a` under the
/// name `c`.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Import {
    /// The dots before the path: 0 looks from the entry script's folder, 1
    /// (`from .shapes`) from the importing file's folder, and each further
    /// dot one folder up.
    pub level: usize,
    /// The parts of the module path: `geometry`, `shapes`.
    pub path: Vec<Identifier>,
    /// The imported names, in order.
    pub names: Vec<ImportName>,
    /// Written `private from ...`: the file uses the names but does not pass
    /// them on to the files importing it.
    pub private: bool,
    pub span: Span,
}

/// One name of an [`Import`]: `fill`, or `fill as fill_text`.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ImportName {
    /// The name the module declares.
    pub name: String,
    pub span: Span,
    /// The name it is bound to in the importing file, when written with `as`.
    pub alias: Option<Identifier>,
}

impl ImportName {
    /// The name the importing file uses, and where it is written.
    pub fn bound(&self) -> (&str, Span) {
        match &self.alias {
            Some(alias) => (&alias.name, alias.span),
            None => (&self.name, self.span),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Identifier {
    pub name: String,
    pub span: Span,
}

/// `fun name<T>(parameters) -> ReturnType { body }`
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Function {
    pub name: Identifier,
    /// `<T, U: Named>`; empty when the function is not generic.
    pub type_parameters: Vec<TypeParameterDeclaration>,
    pub parameters: Vec<Parameter>,
    /// `None` means the function returns Unit.
    pub return_type: Option<TypeExpression>,
    pub body: Block,
    pub span: Span,
}

/// `T` or `T: Named` in `<...>` after a function, class or enum name.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct TypeParameterDeclaration {
    pub name: Identifier,
    pub bound: Option<TypeExpression>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
// Parameters are few and short-lived: boxing the default buys nothing.
#[allow(clippy::large_enum_variant)]
pub enum Parameter {
    /// `self`, the receiver of a method.
    SelfParameter(Span),
    /// `name: Type`, or `name: Type = default`.
    Named {
        name: Identifier,
        type_expression: TypeExpression,
        /// The value used when a call leaves the parameter out. It may use
        /// the parameters before it.
        default: Option<Expression>,
    },
}

/// `class Name { fields and methods }`
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Class {
    pub name: Identifier,
    /// `<T>`; empty when the class is not generic.
    pub type_parameters: Vec<TypeParameterDeclaration>,
    pub fields: Vec<Field>,
    pub methods: Vec<Function>,
    pub span: Span,
}

/// `enum Name { Variant { fields and methods }, Other, fun method(self) }`.
///
/// The parser follows the enum item with one [`Item::Class`] per variant,
/// named `Name.Variant`, and one [`Item::Function`] per method, named
/// `Name.method`, whose `self` parameter is written out as `self: Name`.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Enum {
    pub name: Identifier,
    /// `<T>`, shared by every variant and method.
    pub type_parameters: Vec<TypeParameterDeclaration>,
    /// The variants' own names (`Circle`), in order. Their classes are the
    /// items right after this one, named `Name.Circle`.
    pub variants: Vec<Identifier>,
    /// The names of the methods written in the enum body (`area`).
    pub methods: Vec<Identifier>,
    pub span: Span,
}

/// `name: Type`, in a class or a shape.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Field {
    pub name: Identifier,
    pub type_expression: TypeExpression,
    /// `expose name: Type` in a class: the field's members become members
    /// of the class. Always false in shapes.
    pub exposed: bool,
    /// `name: Type = default` in a class: the value used when a
    /// constructor leaves the field out. It may use the fields before it.
    /// Always none in shapes.
    pub default: Option<Expression>,
}

/// `type Name = TypeExpression`
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct TypeDeclaration {
    pub name: Identifier,
    /// `type Source<T> = ...`: substituted where the type is used.
    pub type_parameters: Vec<TypeParameterDeclaration>,
    pub value: TypeExpression,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct TypeExpression {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum TypeKind {
    /// `Int`, `User`, `List<Int>`
    Named {
        name: Identifier,
        arguments: Vec<TypeExpression>,
    },
    /// `()`, the Unit value's type written as a literal.
    Unit,
    /// `{ name: String  fun speak(self) -> String }`
    Shape(Vec<ShapeMember>),
    /// `A & B`
    Intersection(Box<TypeExpression>, Box<TypeExpression>),
    /// `T?`
    Optional(Box<TypeExpression>),
    /// `T ! E`
    Fallible {
        success: Box<TypeExpression>,
        error: Box<TypeExpression>,
    },
    /// `(Int, String) -> Bool`: shorthand for a shape whose only member is
    /// `fun call(self, ...)`. Parameters may be named: `(number: Int) -> Int`.
    Function {
        parameters: Vec<FunctionTypeParameter>,
        return_type: Box<TypeExpression>,
    },
    /// `...Arguments`: an argument pack, in a function type's parameters or
    /// as the type of a rest parameter (`...arguments: Arguments`). The
    /// annotation pass replaces it with the parameter types it stands for.
    Pack(Identifier),
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct FunctionTypeParameter {
    pub name: Option<Identifier>,
    pub type_expression: TypeExpression,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum ShapeMember {
    Field(Field),
    Method(MethodSignature),
}

/// `fun name(self, other: Type) -> ReturnType`, without a body.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct MethodSignature {
    pub name: Identifier,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeExpression>,
    pub span: Span,
}

/// `{ statements }`. The value of a block is its last statement, when that
/// statement is an expression.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Block {
    pub statements: Vec<Statement>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum Statement {
    /// `name = value` or `name: Type = value`
    Binding {
        name: Identifier,
        type_expression: Option<TypeExpression>,
        value: Expression,
        span: Span,
    },
    Expression(Expression),
    /// `fun name(...) { ... }` inside a function body: a local function.
    /// It can read the bindings in scope where it is declared (a closure).
    Function(Box<Function>),
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Expression {
    pub kind: ExpressionKind,
    pub span: Span,
}

/// Which postfix operator passes a value up: `?` for absence, `!` for
/// failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PassUpOperator {
    /// `value?`: a `T?` gives `T`, `none` leaves the function.
    Absence,
    /// `value!`: a `T ! E` gives `T`, a failure leaves the function.
    Failure,
}

/// What a presence block or a choice tests: `?` presence, `!` success,
/// `!?` both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueTest {
    /// `value? { }`, `value ? a : b`: a `T?` that is not `none`.
    Absence,
    /// `value! { }`, `value ! a : b`: a `T ! E` that did not fail.
    Failure,
    /// `value!? { }`, `value !? a : b`: a `T? ! E` that did not fail and
    /// is not `none`.
    Both,
}

impl ValueTest {
    pub fn symbol(self) -> &'static str {
        match self {
            ValueTest::Absence => "?",
            ValueTest::Failure => "!",
            ValueTest::Both => "!?",
        }
    }
}

impl PassUpOperator {
    pub fn symbol(self) -> &'static str {
        match self {
            PassUpOperator::Absence => "?",
            PassUpOperator::Failure => "!",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum ExpressionKind {
    Integer(i64),
    /// An integer literal too big for 64 bits, as its decimal digits.
    BigInteger(String),
    Float(Real),
    Bool(bool),
    None,
    /// `()`
    Unit,
    String(Vec<StringPart>),
    Name(String),
    SelfValue,
    /// `[a, b, c]`
    List(Vec<Expression>),
    Unary {
        operator: UnaryOperator,
        operand: Box<Expression>,
    },
    Binary {
        operator: BinaryOperator,
        left: Box<Expression>,
        right: Box<Expression>,
    },
    /// `callee(arguments)`
    Call {
        callee: Box<Expression>,
        arguments: Vec<Argument>,
    },
    /// `name<Type, ...>`, only as the callee of a call: `parse<User>(text)`.
    /// Type checking replaces the call before the later phases run.
    TypeApplied {
        name: Identifier,
        types: Vec<TypeExpression>,
    },
    /// `object.field`
    Field {
        object: Box<Expression>,
        field: Identifier,
    },
    /// `list[index]`
    Index {
        object: Box<Expression>,
        index: Box<Expression>,
    },
    /// `value?` passes absence up to the caller, `value!` a failure.
    /// `value!?` is `!` then `?`.
    PassUp(Box<Expression>, PassUpOperator),
    /// `value? { ... } else { ... }`: runs the block when the value is present.
    /// `value! { }` runs it on success, `value!? { }` on success with a
    /// value.
    Presence {
        subject: Box<Expression>,
        test: ValueTest,
        /// The `?`, `!` or `!?`.
        test_span: Span,
        then_block: Block,
        else_block: Option<Block>,
    },
    /// `value ? a : b`: picks a value by presence; `value ! a : b` by
    /// success, `value !? a : b` by both.
    Choose {
        subject: Box<Expression>,
        test: ValueTest,
        /// The `?`, `!` or `!?`.
        test_span: Span,
        when_present: Box<Expression>,
        when_absent: Box<Expression>,
    },
    /// `value is Pattern`
    Is {
        value: Box<Expression>,
        pattern: Pattern,
    },
    If {
        condition: Box<Expression>,
        then_block: Block,
        /// Either a block or another `if` (for `else if`).
        else_branch: Option<Box<Expression>>,
    },
    Match {
        subject: Box<Expression>,
        arms: Vec<MatchArm>,
    },
    /// `for name in iterable { body }`
    For {
        variable: Identifier,
        iterable: Box<Expression>,
        body: Block,
    },
    Block(Block),
    /// `atomic { ... }`: the effects inside happen all together or not at
    /// all.
    Atomic(Block),
    /// `with name = value, other = value { ... }`: the values are bound for
    /// the block and closed (their `close()` called) once it is done, in the
    /// reverse order, also when the block leaves early.
    With {
        bindings: Vec<WithBinding>,
        body: Block,
    },
    /// A local function used as a value, after it was lifted to the top
    /// level: the lifted function with the values it captured filled in
    /// first. Never written by hand; made by the lifting pass.
    Partial {
        function: String,
        captured: Vec<Expression>,
    },
    /// A call of a C function: the whole body of a function declared in a
    /// `foreign` block. Never written by hand; made by the module loader.
    Foreign(Box<ForeignCall>),
    Return(Option<Box<Expression>>),
    Fail(Box<Expression>),
    /// `...arguments` as a call argument: passes every value of an argument
    /// pack. The annotation pass replaces it with the values.
    Spread(Box<Expression>),
}

/// One resource of a `with`: `name = value`.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct WithBinding {
    pub name: Identifier,
    pub value: Expression,
    /// `name.close()`, made by the parser (its spans are not in the source)
    /// so that every phase checks, orders and runs it as an ordinary call.
    pub close: Expression,
}

impl Block {
    /// Whether a method was declared without a body, for the compiler to
    /// write it (see [`crate::equality`]).
    pub fn is_absent(&self) -> bool {
        self.statements.is_empty() && self.span.start == self.span.end
    }

    /// Whether `self` appears anywhere inside, local functions included: a
    /// class function whose body uses `self` is a method.
    pub fn mentions_self(&self) -> bool {
        self.statements.iter().any(|statement| match statement {
            Statement::Binding { value, .. } => value.mentions_self(),
            Statement::Expression(expression) => expression.mentions_self(),
            Statement::Function(function) => function.body.mentions_self(),
        })
    }
}

impl Expression {
    /// Whether `self` appears anywhere inside.
    pub fn mentions_self(&self) -> bool {
        let any = |expressions: &[Expression]| expressions.iter().any(Expression::mentions_self);
        match &self.kind {
            ExpressionKind::SelfValue => true,
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::Name(_)
            | ExpressionKind::TypeApplied { .. } => false,
            ExpressionKind::String(parts) => parts.iter().any(|part| match part {
                StringPart::Text(_) => false,
                StringPart::Interpolation(expression) => expression.mentions_self(),
            }),
            ExpressionKind::List(items) => any(items),
            ExpressionKind::Unary { operand, .. } => operand.mentions_self(),
            ExpressionKind::Binary { left, right, .. } => {
                left.mentions_self() || right.mentions_self()
            }
            ExpressionKind::Call { callee, arguments } => {
                callee.mentions_self()
                    || arguments
                        .iter()
                        .any(|argument| argument.value.mentions_self())
            }
            ExpressionKind::Field { object, .. } => object.mentions_self(),
            ExpressionKind::Index { object, index } => {
                object.mentions_self() || index.mentions_self()
            }
            ExpressionKind::PassUp(inner, _) => inner.mentions_self(),
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                subject.mentions_self()
                    || then_block.mentions_self()
                    || else_block.as_ref().is_some_and(Block::mentions_self)
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                subject.mentions_self()
                    || when_present.mentions_self()
                    || when_absent.mentions_self()
            }
            ExpressionKind::Is { value, .. } => value.mentions_self(),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                condition.mentions_self()
                    || then_block.mentions_self()
                    || else_branch
                        .as_ref()
                        .is_some_and(|branch| branch.mentions_self())
            }
            ExpressionKind::Match { subject, arms } => {
                subject.mentions_self()
                    || arms.iter().any(|arm| {
                        arm.guard.as_ref().is_some_and(Expression::mentions_self)
                            || arm.body.mentions_self()
                    })
            }
            ExpressionKind::For { iterable, body, .. } => {
                iterable.mentions_self() || body.mentions_self()
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => block.mentions_self(),
            ExpressionKind::With { bindings, body } => {
                bindings.iter().any(|binding| binding.value.mentions_self()) || body.mentions_self()
            }
            ExpressionKind::Partial { captured, .. } => any(captured),
            ExpressionKind::Foreign(call) => any(&call.arguments),
            ExpressionKind::Return(value) => {
                value.as_ref().is_some_and(|value| value.mentions_self())
            }
            ExpressionKind::Fail(value) | ExpressionKind::Spread(value) => value.mentions_self(),
        }
    }

    /// Whether this is an integer literal other than zero (`2`, `-3`): a
    /// division by it can never fail.
    /// `0`, `2`, `10`: an exponent `Int.power` cannot fail with.
    pub fn is_nonnegative_integer_literal(&self) -> bool {
        matches!(
            self.kind,
            ExpressionKind::Integer(_) | ExpressionKind::BigInteger(_)
        )
    }

    /// `0` to `255`: a byte `Bytes.of` takes without a check.
    pub fn is_byte_literal(&self) -> bool {
        matches!(self.kind, ExpressionKind::Integer(value) if (0..=255).contains(&value))
    }

    pub fn is_nonzero_integer_literal(&self) -> bool {
        match &self.kind {
            ExpressionKind::Integer(value) => *value != 0,
            ExpressionKind::Unary {
                operator: UnaryOperator::Negate,
                operand,
            } => operand.is_nonzero_integer_literal(),
            _ => false,
        }
    }

    /// `x.maximum(n)` and `x.minimum(n)`: the name of the method, and `n`.
    fn bounded(&self) -> Option<(&str, &Expression)> {
        let ExpressionKind::Call { callee, arguments } = &self.kind else {
            return None;
        };
        let (ExpressionKind::Field { field, .. }, [argument]) =
            (&callee.kind, arguments.as_slice())
        else {
            return None;
        };
        matches!(field.name.as_str(), "maximum" | "minimum")
            .then_some((field.name.as_str(), &argument.value))
    }

    /// [`Self::bounded`], to change `n`.
    pub fn bounded_mut(&mut self) -> Option<(&str, &mut Expression)> {
        self.bounded()?;
        let ExpressionKind::Call { callee, arguments } = &mut self.kind else {
            return None;
        };
        let ExpressionKind::Field { field, .. } = &callee.kind else {
            return None;
        };
        Some((field.name.as_str(), &mut arguments[0].value))
    }

    /// The `x` of `x.maximum(1)` or `x.minimum(-1)`, which gives an `Int`
    /// other than zero when `x` is an `Int`.
    pub fn kept_off_zero(&self) -> Option<&Expression> {
        let (method, bound) = self.bounded()?;
        let off = match (method, &bound.kind) {
            ("maximum", ExpressionKind::Integer(value)) => *value > 0,
            (
                "minimum",
                ExpressionKind::Unary {
                    operator: UnaryOperator::Negate,
                    operand,
                },
            ) => matches!(operand.kind, ExpressionKind::Integer(value) if value > 0),
            _ => false,
        };
        let ExpressionKind::Call { callee, .. } = &self.kind else {
            return None;
        };
        match &callee.kind {
            ExpressionKind::Field { object, .. } if off => Some(object),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum StringPart {
    Text(String),
    Interpolation(Expression),
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Argument {
    /// Set for named arguments: `add(a = 1)`.
    pub name: Option<Identifier>,
    pub value: Expression,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOperator {
    Negate,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    And,
    Or,
    /// `a ?? b`
    Default,
    /// `a..b`
    RangeExclusive,
    /// `a..=b`
    RangeInclusive,
    /// `a -> b`: a `Pair`.
    Pair,
    /// `a & b`, `a | b`, `a ^ b`, `a << b`, `a >> b`: the methods `bit_and`,
    /// `bit_or`, `bit_xor`, `shift_left` and `shift_right` of the left
    /// side. Only a program parsed as written keeps them: the parser
    /// writes the call for every other.
    BitAnd,
    BitOr,
    BitXor,
    ShiftLeft,
    ShiftRight,
}

impl BinaryOperator {
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOperator::Add => "+",
            BinaryOperator::Subtract => "-",
            BinaryOperator::Multiply => "*",
            BinaryOperator::Divide => "/",
            BinaryOperator::Remainder => "%",
            BinaryOperator::Equal => "==",
            BinaryOperator::NotEqual => "!=",
            BinaryOperator::Less => "<",
            BinaryOperator::LessOrEqual => "<=",
            BinaryOperator::Greater => ">",
            BinaryOperator::GreaterOrEqual => ">=",
            BinaryOperator::And => "&&",
            BinaryOperator::Or => "||",
            BinaryOperator::Default => "??",
            BinaryOperator::RangeExclusive => "..",
            BinaryOperator::RangeInclusive => "..=",
            BinaryOperator::Pair => "->",
            BinaryOperator::BitAnd => "&",
            BinaryOperator::BitOr => "|",
            BinaryOperator::BitXor => "^",
            BinaryOperator::ShiftLeft => "<<",
            BinaryOperator::ShiftRight => ">>",
        }
    }

    /// The method an operator on bits calls on its left side.
    pub fn method(self) -> Option<&'static str> {
        Some(match self {
            BinaryOperator::BitAnd => "bit_and",
            BinaryOperator::BitOr => "bit_or",
            BinaryOperator::BitXor => "bit_xor",
            BinaryOperator::ShiftLeft => "shift_left",
            BinaryOperator::ShiftRight => "shift_right",
            _ => return None,
        })
    }
}

impl UnaryOperator {
    pub fn symbol(self) -> &'static str {
        match self {
            UnaryOperator::Negate => "-",
            UnaryOperator::Not => "!",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expression>,
    pub body: Expression,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum PatternKind {
    /// `_`
    Wildcard,
    /// `name`: matches anything and binds it.
    Binding(String),
    Integer(i64),
    Float(Real),
    String(String),
    Bool(bool),
    None,
    /// `1..9` or `1..=9`
    Range {
        start: i64,
        end: i64,
        inclusive: bool,
    },
    /// `Failure(pattern)`
    Failure(Box<Pattern>),
    /// `User { name, age: pattern, .. }`
    Destructure {
        class: Identifier,
        fields: Vec<FieldPattern>,
        has_rest: bool,
    },
    /// `[first, second]`, `[first, ..rest]`, `[first, .., last]`: a list, by
    /// its items.
    List {
        before: Vec<Pattern>,
        /// `..` or `..rest`: any number of items, bound to a list by a name.
        rest: Option<ListRest>,
        /// The items after `..`, the last ones of the list.
        after: Vec<Pattern>,
    },
    /// `"a" | "b"`: any of several patterns, which bind no names.
    AnyOf(Vec<Pattern>),
}

/// `..` or `..name` in a list pattern.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct ListRest {
    pub name: Option<Identifier>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct FieldPattern {
    pub name: Identifier,
    /// `None` for the shorthand `{ name }`, which binds the field to `name`.
    pub pattern: Option<Pattern>,
}
