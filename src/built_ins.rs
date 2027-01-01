//! The functions the compiler provides itself: one row each, which every
//! part of the compiler reads.
//!
//! A row says who can call the function, the parameters and result the
//! checker checks, what it acts on, which orders it with the rest of the
//! program ([`graph`](crate::graph)), and what a package must be allowed to
//! call it ([`packages`](crate::packages)). Only what it does is elsewhere:
//! its code in [`codegen`](crate::codegen), which stops the compiler when a
//! row has none, and for the few whose types or effects depend on what they
//! are given ([`Order::Worked`], the types `any` and `as ...`), a case in the
//! checker or the graph.

use std::sync::{Arc, LazyLock};

use crate::graph::FileUse;
use crate::packages::Effect;
use crate::stable::HashMap;
use crate::types::{Signature, Type};

/// Who can call a built-in function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Any file, without an import.
    Everywhere,
    /// Who imports it from its module.
    Imported,
    /// The library module's own code only.
    Private,
    /// Code the compiler writes.
    Generated,
}

/// What a call acts on: calls acting on the same thing keep the order they
/// are written in, unless both only read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// Nothing: the result depends on the arguments alone, or on what never
    /// changes while the program runs.
    Nothing,
    /// The terminal, like `print`.
    Console,
    Clock,
    /// Everything: what is written before it ends first, and what is written
    /// after it waits.
    Barrier,
    /// The system's source of randomness, whose reads may overlap.
    Random,
    /// The file named here.
    File(&'static str, FileUse),
    /// A state of the program's, named here, in the order written.
    State(&'static str),
    /// The file whose path the parameter named here gives.
    Path(&'static str, FileUse),
    /// The web address the parameter named here gives.
    Address(&'static str, FileUse),
    /// Worked out from the arguments, in `graph.rs`.
    Worked,
}

/// A function the compiler provides.
#[derive(Debug)]
pub struct BuiltIn {
    pub name: &'static str,
    /// The library modules it belongs to; the first also says where its code
    /// is in `codegen/built_ins.rs`. None for those seen everywhere.
    pub modules: &'static [&'static str],
    pub seen: Seen,
    /// `(path: String) -> String ! FileError`, read by [`signature`].
    pub signature: &'static str,
    pub order: Order,
    /// What a package must be allowed to use it. The library's own functions
    /// that call it need the same: see `packages::library_effects`, and the
    /// test `every_library_name_has_its_effects`.
    pub needs: &'static [Effect],
}

use Effect::{Console, Database, Device, Environment, Files, Mail, Network, Programs};
use FileUse::{Read, Write};
use Order::{Address, Barrier, Nothing, Path, Random, State, Worked};
use Seen::{Everywhere, Generated, Imported, Private};

const fn row(
    name: &'static str,
    modules: &'static [&'static str],
    seen: Seen,
    signature: &'static str,
    order: Order,
    needs: &'static [Effect],
) -> BuiltIn {
    BuiltIn {
        name,
        modules,
        seen,
        signature,
        order,
        needs,
    }
}

/// The body of a request and what comes with it.
const REQUEST: &str = "(method: String, url: String, headers: String, body: Bytes, milliseconds: Int) -> Bytes ! FileError";
const CLIENT_REQUEST: &str = "(client: Int, method: String, url: String, headers: String, body: Bytes, milliseconds: Int) -> Bytes ! FileError";
/// The modules that give an operation of the runtime several texts at once.
const FIELDS: &[&str] = &[
    "security", "server", "oauth", "mail", "push", "storage", "log", "system", "updates", "sql",
];
/// An operation of a part of the runtime with several, and its fields.
const OPERATION: &str = "(operation: String, arguments: String) -> String";
/// One of the program's own libraries of code, applied to bytes.
const ON_BYTES: &str = "(request: String, data: Bytes) -> Bytes";

#[rustfmt::skip]
pub const BUILT_INS: &[BuiltIn] = &[
    // The language's own.
    row("print", &[], Everywhere, "(value: Printable) -> ()", Worked, &[Console]),
    row("eprint", &[], Everywhere, "(value: Printable) -> ()", Worked, &[Console]),
    row("read_line", &[], Everywhere, "() -> String?", Order::Console, &[Console]),
    row("panic", &[], Everywhere, "(message: String) -> Never", Worked, &[]),
    row("expect", &[], Everywhere, "(condition: Bool) -> ()", Order::Console, &[]),
    row(crate::expect::COMPARED, &[], Generated, "(condition: Bool, left: any, right: any) -> ()", Worked, &[]),
    row(crate::equality::ORDER, &[], Generated, "(left: any, right: any) -> Int", Worked, &[]),

    row("read_file", &["files"], Imported, "(path: String) -> String ! FileError", Path("path", Read), &[Files]),
    row("read_bytes", &["files"], Imported, "(path: String) -> Bytes ! FileError", Path("path", Read), &[Files]),
    row("write_file", &["files"], Imported, "(path: String, contents: Body) -> () ! FileError", Path("path", Write), &[Files]),
    row("append_file", &["files"], Imported, "(path: String, contents: Body) -> () ! FileError", Path("path", Write), &[Files]),
    row("delete_file", &["files"], Imported, "(path: String) -> () ! FileError", Path("path", Write), &[Files]),
    row("file_exists", &["files"], Imported, "(path: String) -> Bool", Path("path", Read), &[Files]),
    row("list_folder", &["files"], Imported, "(path: String) -> List<String> ! FileError", Path("path", Read), &[Files]),
    row("create_folder", &["files"], Imported, "(path: String) -> () ! FileError", Path("path", Write), &[Files]),
    row("delete_folder", &["files"], Imported, "(path: String) -> () ! FileError", Path("path", Write), &[Files]),
    row("copy_file", &["files"], Imported, "(path: String, to: String) -> () ! FileError", Worked, &[Files]),
    row("move_file", &["files"], Imported, "(path: String, to: String) -> () ! FileError", Worked, &[Files]),
    // Makes a folder of a new name: ordered only with the others it makes.
    row("temporary_folder_path", &["files"], Private, "() -> String ! FileError", Order::File("<temporary folders>", Write), &[Files]),
    row("file_facts", &["files"], Private, "(path: String) -> String ! FileError", Path("path", Read), &[Files]),
    row("file_mode", &["files"], Private, "(path: String, mode: Int) -> () ! FileError", Path("path", Write), &[Files]),
    row("file_part", &["files"], Private, "(path: String, start: Int, count: Int) -> Bytes ! FileError", Path("path", Read), &[Files]),
    // (What its source reads was allowed where the source was made.)
    row("piece_lines", &["files", "http"], Private, "(source: Generator<Bytes>) -> Generator<Bytes>", Worked, &[]),

    row("arguments", &["system"], Imported, "() -> List<String>", Nothing, &[Environment]),
    row("environment", &["system"], Imported, "(name: String) -> String?", Nothing, &[Environment]),
    // A barrier, unlike `panic`: nothing written after it starts early.
    row("exit", &["system"], Imported, "(code: Int) -> Never", Worked, &[Environment]),
    // Another program may act on any file, address or table.
    row("process_run", &["system"], Private, "(request: String) -> String", Barrier, &[Programs]),
    row("process_start", &["system"], Private, "(request: String) -> String", Barrier, &[Programs]),
    row("process_control", &["system"], Private, "(number: Int, operation: String, text: String) -> String", Barrier, &[Programs]),
    row("process_lines", &["system"], Private, "(number: Int, which: Int) -> Generator<String>", Barrier, &[Programs]),
    row("measured", &["system"], Private, "(works: any) -> ()", Worked, &[]),
    row("input_bytes", &["system"], Private, "(count: Int) -> Bytes", Order::Console, &[Console]),
    row("output_bytes", &["system"], Private, "(contents: Bytes) -> ()", Order::Console, &[Console]),
    row("system_fact", &["system"], Private, "(number: Int) -> String", Nothing, &[Environment]),
    row("update_run", &["updates"], Private, "(operation: String, path: String) -> String", Barrier, &[Files, Programs]),

    row("now", &["time"], Imported, "() -> time.Instant", Order::Clock, &[]),
    // Reads the environment and where /etc/localtime points.
    row("local_zone", &["time"], Private, "() -> String", Order::File("/etc/localtime", Read), &[]),
    row("zone_data", &["time"], Private, "(path: String) -> List<Int> ! FileError", Path("path", Read), &[]),
    row("pause", &["time"], Private, "(nanoseconds: Int) -> ()", Barrier, &[]),
    // A list of the result of the first of `works` to finish, or an empty
    // one past the limit.
    row("first_finished", &["time"], Private, "(works: any, limit: Int) -> as the results of works", Worked, &[]),
    row("system_seed", &["random"], Private, "() -> Int", Random, &[]),

    row("to_json", &["json"], Imported, "(value: any) -> String", Nothing, &[]),
    row("code_of", &["json"], Private, "(character: String) -> Int", Nothing, &[]),
    row("character_of", &["json"], Private, "(code: Int) -> String", Nothing, &[]),
    row("json_quoted", &["json"], Private, "(text: String) -> String", Nothing, &[]),
    row("json_quoted_onto", &["json"], Private, "(out: String, text: String) -> String", Nothing, &[]),
    row("json_tokens", &["json"], Private, "(text: String) -> List<String>", Nothing, &[]),
    row("json_build", &["json"], Private, "(text: String, \
        make: fun(kind: Int, number: Float, text: String, items: List<json.Json>, fields: List<Pair<String, json.Json>>) -> json.Json, \
        field: fun(key: String, value: json.Json) -> Pair<String, json.Json>) -> List<json.Json>", Nothing, &[]),
    // `like` is a list of the type read: the result is one too, holding the
    // text's value when the runtime reads it directly.
    row("json_decode", &["json"], Private, "(text: String, like: any) -> as like", Nothing, &[]),
    row("json_token_position", &["json"], Private, "(text: String, index: Int) -> Int", Nothing, &[]),

    // Texts as one, for an operation of the runtime (`runtime/fields.c`).
    row("pack_fields", FIELDS, Private, "(fields: List<String>) -> String", Nothing, &[]),
    row("unpack_fields", FIELDS, Private, "(text: String) -> List<String>", Nothing, &[]),

    row("regex_run", &["regex"], Private, "(pattern: String, text: String, start: Int, mode: Int) -> List<Int>", Nothing, &[]),
    row("regex_error", &["regex"], Private, "(pattern: String) -> String", Nothing, &[]),
    row("regex_names", &["regex"], Private, "(pattern: String) -> List<String>", Nothing, &[]),
    row("url_escape", &["http", "browser", "authentication"], Private, "(text: String) -> String", Nothing, &[]),
    row("url_unescape", &["server", "browser"], Private, "(text: String) -> String", Nothing, &[]),
    row("hash_run", &["hashing"], Private, "(algorithm: String, secret: Bytes, data: Bytes) -> String", Nothing, &[]),
    row("image_run", &["images"], Private, "(request: String, image: Bytes) -> Bytes", Nothing, &[]),
    row("zip_run", &["zip"], Private, ON_BYTES, Nothing, &[]),
    row("html_run", &["html"], Private, ON_BYTES, Nothing, &[]),
    // Salts, nonces and tokens.
    row("security_run", &["security", "updates", "storage", "oauth", "push", "uuid"], Private, OPERATION, Random, &[]),

    row("http_read", &["http"], Private, REQUEST, Address("url", Read), &[Network]),
    row("http_write", &["http"], Private, REQUEST, Address("url", Write), &[Network]),
    // Ordered only with the other clients opened and closed.
    row("http_open", &["http"], Private, "() -> Int", Order::File("<http clients>", Write), &[Network]),
    row("http_close", &["http"], Private, "(client: Int) -> ()", Order::File("<http clients>", Write), &[Network]),
    row("client_read", &["http"], Private, CLIENT_REQUEST, Address("url", Read), &[Network]),
    row("client_write", &["http"], Private, CLIENT_REQUEST, Address("url", Write), &[Network]),
    // The request starts at once; its body is read where the program loops
    // over it.
    row("http_stream", &["http"], Private, "(method: String, url: String, headers: String, body: Bytes, milliseconds: Int) -> Generator<Bytes>", Address("url", Read), &[Network]),
    row("http_head", &["http"], Private, "(url: String, stream: Generator<Bytes>) -> Bytes ! FileError", Worked, &[Network]),
    row("http_download", &["http"], Private, "(method: String, url: String, headers: String, body: Bytes, milliseconds: Int, path: String) -> Bytes ! FileError", Worked, &[Files, Network]),
    row("socket_run", &["http"], Private, OPERATION, Worked, &[Network]),
    row("socket_messages", &["http"], Private, "(arguments: String) -> Generator<String>", Worked, &[Network]),
    row("network_run", &["network"], Private, "(operation: String, arguments: String, bytes: Bytes) -> Bytes", State("#network"), &[Network]),
    row("network_coming", &["network"], Private, "(kind: String, number: String) -> Generator<Bytes>", State("#network"), &[Network]),
    row("network_serve", &["network"], Private, "(works: any, listener: String) -> ()", Worked, &[Network]),
    row("mail_run", &["mail"], Private, OPERATION, State("#mail"), &[Mail]),

    // Serving runs until the program is stopped.
    row("server_run", &["server"], Private, "(host: String, port: Int, certificate: String, key: String, files: String, caches: String, \
        sockets: String, body_limit: Int, answer: fun(request: String) -> String, request: fun(request: Int) -> String) -> String", Barrier, &[Network]),
    row("server_publish", &["server"], Private, "(topic: String, text: String) -> ()", State("#topics"), &[]),
    row("server_stream", &["server"], Private, "(connection: Int, text: String) -> Bool", State("#stream"), &[]),
    // The request being answered: never changed while its handler runs. Its
    // reply is kept apart for the runtime.
    row("server_request_text", &["server"], Private, "(request: Int, part: Int) -> String", Nothing, &[]),
    row("server_request_connection", &["server"], Private, "(request: Int) -> Int", Nothing, &[]),
    row("server_request_body", &["server"], Private, "(request: Int) -> Bytes", Nothing, &[]),
    row("server_request_headers", &["server"], Private, "(request: Int) -> Map<String, String>", Nothing, &[]),
    row("server_request_query", &["server"], Private, "(request: Int) -> Map<String, List<String>>", Nothing, &[]),
    row("server_request_attributes", &["server"], Private, "(request: Int, languages: String) -> Map<String, String>", Nothing, &[]),
    row("server_reply", &["server"], Private, "(request: Int, status: Int, reason: String, headers: Map<String, String>, body: Bytes) -> String", Nothing, &[]),
    row("server_route", &["server"], Private, "(path: String) -> ()", Nothing, &[]),
    // Rate limits and stored sessions.
    row("server_state", &["server"], Private, OPERATION, State("#state"), &[]),
    // The server's own fields hold any bytes (a request's body).
    row("bytes_text", &["server", "storage"], Private, "(bytes: Bytes) -> String", Nothing, &[]),
    row("metrics_run", &["metrics"], Private, OPERATION, Worked, &[]),
    // Log lines keep their order with each other and with what `print`
    // writes, wherever they go.
    row("log_run", &["log"], Private, OPERATION, Order::Console, &[Console]),
    // A list of the result of the one function of `works`.
    row("trace_span", &["trace"], Private, "(works: any, name: String, attributes: String) -> as the results of works", Worked, &[]),
    row("trace_id", &["trace"], Private, "() -> String", Nothing, &[]),

    row("store_get", &[crate::stores::MODULE], Private, "(store: any, limit: any, key: any) -> any", Worked, &[]),
    row("store_put", &[crate::stores::MODULE], Private, "(store: any, limit: any, key: any, value: any, nanoseconds: any) -> any", Worked, &[]),
    row("store_swap", &[crate::stores::MODULE], Private, "(store: any, limit: any, key: any, expected: any, value: any, nanoseconds: any) -> any", Worked, &[]),
    row("store_forget", &[crate::stores::MODULE], Private, "(store: any, limit: any, key: any) -> any", Worked, &[]),

    row("redis_run", &[crate::redis::MODULE], Private, "(target: String, operation: String, url: String, words: List<String>) -> List<String>", Worked, &[Database]),
    row("redis_listen", &[crate::redis::MODULE], Private, "(target: String, url: String, key: String) -> Generator<String>", Worked, &[Database]),
    row("redis_follow", &[crate::redis::MODULE], Private, "(target: String, url: String, key: String, after: String) -> Generator<String>", Worked, &[Database]),
    row("redis_subscribe", &[crate::redis::MODULE], Private, "(target: String, url: String, key: String, handler: fun(message: String) -> String) -> ()", Worked, &[Database]),

    row("sql_run", &["sql"], Private, "(name: String, driver: String, address: String, schema: String, tables: String, statement: String, \
        parameters: List<String>) -> List<String> ! FileError", Worked, &[Database]),
    row("sql_version", &["sql"], Private, "(name: String, tables: String) -> Int", Worked, &[Database]),
    // The text with each `?` numbered from `start` on.
    row("sql_numbered", &["sql"], Private, "(text: String, start: Int) -> String", Nothing, &[]),
    // `$first, $first + 1, ...`.
    row("sql_places", &["sql"], Private, "(first: Int, count: Int) -> String", Nothing, &[]),
    // A cell of a statement's result (`sql.Rows`).
    row("sql_int", &["sql"], Private, "(cells: List<String>, index: Int) -> Int?", Nothing, &[]),
    row("sql_float", &["sql"], Private, "(cells: List<String>, index: Int) -> Float?", Nothing, &[]),
    row("sql_text", &["sql"], Private, "(cells: List<String>, index: Int) -> String?", Nothing, &[]),
    // The rows read together: a cache of what the program reads, whose reads
    // count as the table reads that fill it. (The first two are replaced
    // before the code is generated.)
    row("sql_batch_of", &["sql"], Private, "(value: any) -> any", Nothing, &[]),
    row("sql_column_of", &["sql"], Private, "(value: any, field: any) -> any", Nothing, &[]),
    row("sql_batch_new", &["sql"], Private, "(class: any, rows: any, count: any) -> any", Nothing, &[]),
    row("sql_batch_get", &["sql"], Private, "(class: any, batch: any, slot: any) -> any", Nothing, &[]),
    row("sql_batch_claim", &["sql"], Private, "(batch: any, slot: any) -> any", Nothing, &[]),
    row("sql_batch_put", &["sql"], Private, "(class: any, batch: any, slot: any, value: any) -> any", Nothing, &[]),
    row("sql_batch_drop", &["sql"], Private, "(batch: any, slot: any) -> any", Nothing, &[]),

    // The page's next handler: set in order.
    row("browser_next", &["browser"], Private, "(handler: fun(event: String) -> String) -> ()", State("#page"), &[]),
    // (Text, where the server's requests are bytes.)
    row("browser_fetch", &["browser"], Private, "(method: String, url: String, headers: String, body: String, milliseconds: Int) -> String ! FileError", Address("url", Read), &[Network]),
    // The app's window and its next handler: in order.
    row("graphics_run", &["graphics"], Private, "(settings: String, handler: fun(event: String) -> List<Float>) -> ()", State("#app"), &[]),
    row("graphics_next", &["graphics"], Private, "(handler: fun(event: String) -> List<Float>) -> ()", State("#app"), &[]),
    row("graphics_images", &["graphics"], Private, "(images: List<Bytes>) -> ()", State("#app"), &[]),
    row("graphics_requests", &["graphics"], Private, "(text: String) -> ()", State("#app"), &[]),
    row("graphics_pick", &["graphics"], Private, "(list: List<Float>, files: List<Bytes>, width: Float, height: Float, x: Float, y: Float) -> Int", State("#app"), &[]),
    row("graphics_measure", &["graphics"], Private, "(text: String, font: Bytes, size: Float, width: Float, line_height: Float, spacing: Float, part: Int) -> Float", Nothing, &[]),
    row("graphics_frame", &["graphics"], Private, "(list: List<Float>, files: List<Bytes>, width: Float, height: Float) -> Int", Nothing, &[]),
    // A file of the program's own, read when it is built.
    row("asset", &["graphics"], Imported, "(path: String) -> Bytes", Nothing, &[]),
    row("ui_target", &["ui"], Private, "() -> Int", Nothing, &[]),
    // `make()`, a list of the type `like` is, or what it gave last for the
    // same three objects.
    row("ui_kept", &["ui"], Private, "(app: any, desk: any, place: any, like: any, make: any) -> as like", Worked, &[]),
    // `work`: `like` is a list of the type read, or of the message given.
    row("work_apart", &["device"], Private, "(like: any) -> Bool", Nothing, &[]),
    row("work_pack", &["device"], Private, "(value: any) -> Bytes", Nothing, &[]),
    row("work_unpack", &["device"], Private, "(bytes: Bytes, like: any) -> as like", Nothing, &[]),
    row("work_give", &["device"], Private, "(number: Int, away: any, back: any, here: any) -> ()", State("#app"), &[]),
    row("work_take", &["device"], Private, "(number: Int, like: any) -> as like", State("#app"), &[]),

    row("sound_kind", &["sound"], Private, "(file: Bytes) -> Int", Nothing, &[]),
    row("sound_shape", &["sound"], Private, "(file: Bytes) -> Int", Nothing, &[]),
    row("sound_encode", &["sound"], Private, "(samples: List<Float>, rate: Int, channels: Int, format: Int) -> Bytes", Nothing, &[]),
    row("sound_encode_wav", &["sound"], Private, "(file: Bytes, format: Int) -> Bytes", Nothing, &[]),
    // The speakers: sounds start and are waited for in order.
    row("sound_run", &["sound"], Private, "(numbers: List<Float>, files: List<Bytes>, names: List<String>) -> ()", State("#sound"), &[]),
    row("sound_wait", &["sound"], Private, "(channel: String) -> ()", State("#sound"), &[]),
    row("sound_ready", &["sound"], Private, "() -> String", State("#sound"), &[]),
    row("sound_record", &["sound"], Private, "(seconds: Float) -> Bytes", State("#sound"), &[Device]),
];

/// The rows by name.
static BY_NAME: LazyLock<HashMap<&str, &BuiltIn>> = LazyLock::new(|| {
    BUILT_INS
        .iter()
        .map(|built_in| (built_in.name, built_in))
        .collect()
});

/// The built-in function called `short`, whatever its module.
pub fn by_short_name(short: &str) -> Option<&'static BuiltIn> {
    BY_NAME.get(short).copied()
}

/// The built-in function a name in the merged program stands for: `print` is
/// always there, `files.read_file` comes from `files`.
pub fn find(name: &str) -> Option<&'static BuiltIn> {
    match name.rsplit_once('.') {
        Some((module, short)) => {
            by_short_name(short).filter(|built_in| built_in.modules.contains(&module))
        }
        None => by_short_name(name).filter(|built_in| built_in.modules.is_empty()),
    }
}

/// The functions any file can call without an import.
pub fn everywhere() -> impl Iterator<Item = &'static str> {
    BUILT_INS
        .iter()
        .filter(|built_in| built_in.seen == Everywhere)
        .map(|built_in| built_in.name)
}

/// The functions of a library module that are not written in it.
pub fn of_module(module: &str) -> impl Iterator<Item = &'static BuiltIn> {
    BUILT_INS
        .iter()
        .filter(move |built_in| built_in.modules.contains(&module))
}

impl BuiltIn {
    /// Whether it works on values of many types: the checker has rules for
    /// it besides its signature.
    pub fn takes_any(&self) -> bool {
        self.signature.contains(": any")
    }

    /// Whether it takes an operation and its fields, as text.
    pub fn is_operation(&self) -> bool {
        self.signature == OPERATION
    }

    /// The names of its parameters.
    pub fn parameters(&self) -> Vec<String> {
        signature(self.signature, &mut |_, _| Type::Error)
            .parameters
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }
}

/// What a built-in function gives.
#[derive(Clone, Debug, PartialEq)]
pub enum Gives {
    This(Type),
    /// `as like`: the type of that argument, a list.
    Like(usize),
    /// `as the results of works`: a list of what the functions of that
    /// argument, a list, give.
    ResultsOf(usize),
}

pub struct Shape {
    pub parameters: Vec<(String, Type)>,
    pub gives: Gives,
}

/// Reads a row's signature. `declared` gives the types declared in Destrier
/// by their name and what is between their `<>`: `FileError`, `json.Json`,
/// `Pair` of two types. `any` is [`Type::Error`], which fits everything.
pub fn signature(text: &str, declared: &mut dyn FnMut(&str, Vec<Type>) -> Type) -> Shape {
    let mut reader = Reader {
        whole: text,
        rest: text,
        declared,
    };
    reader.shape()
}

struct Reader<'a> {
    whole: &'a str,
    rest: &'a str,
    declared: &'a mut dyn FnMut(&str, Vec<Type>) -> Type,
}

impl Reader<'_> {
    fn shape(&mut self) -> Shape {
        let parameters = self.parameters();
        self.expect("->");
        let gives = if self.take("as the results of ") {
            Gives::ResultsOf(self.parameter(&parameters))
        } else if self.take("as ") {
            Gives::Like(self.parameter(&parameters))
        } else {
            Gives::This(self.type_())
        };
        assert!(
            self.rest.trim().is_empty(),
            "{}: {:?}",
            self.whole,
            self.rest
        );
        Shape { parameters, gives }
    }

    fn take(&mut self, text: &str) -> bool {
        self.rest = self.rest.trim_start();
        match self.rest.strip_prefix(text) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn expect(&mut self, text: &str) {
        assert!(
            self.take(text),
            "{}: expected `{text}` at {:?}",
            self.whole,
            self.rest
        );
    }

    fn word(&mut self) -> &str {
        self.rest = self.rest.trim_start();
        let end = self
            .rest
            .find(|letter: char| !(letter.is_alphanumeric() || matches!(letter, '_' | '.')))
            .unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        word
    }

    fn parameter(&mut self, parameters: &[(String, Type)]) -> usize {
        let name = self.word().to_string();
        parameters
            .iter()
            .position(|(parameter, _)| *parameter == name)
            .unwrap_or_else(|| panic!("{}: no parameter `{name}`", self.whole))
    }

    fn parameters(&mut self) -> Vec<(String, Type)> {
        self.expect("(");
        let mut parameters = Vec::new();
        while !self.take(")") {
            if !parameters.is_empty() {
                self.expect(",");
            }
            let name = self.word().to_string();
            self.expect(":");
            parameters.push((name, self.type_()));
        }
        parameters
    }

    fn type_(&mut self) -> Type {
        let mut ty = self.plain_type();
        if self.take("?") {
            ty = Type::optional(ty);
        }
        if self.take("!") {
            let failure = self.plain_type();
            ty = Type::Fallible(Box::new(ty), Box::new(failure));
        }
        ty
    }

    fn plain_type(&mut self) -> Type {
        if self.take("()") {
            return Type::Unit;
        }
        let name = self.word().to_string();
        match name.as_str() {
            "any" => Type::Error,
            "Int" => Type::Int,
            "Float" => Type::Float,
            "Bool" => Type::Bool,
            "String" => Type::String,
            "Bytes" => Type::Bytes,
            "Never" => Type::Never,
            "Printable" => Type::printable(),
            "Body" => Type::body(),
            "fun" => {
                let parameters = self.parameters();
                self.expect("->");
                Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters,
                    return_type: self.type_(),
                }))
            }
            "List" | "Generator" => {
                self.expect("<");
                let item = Box::new(self.type_());
                self.expect(">");
                match name.as_str() {
                    "List" => Type::List(item),
                    _ => Type::Generator(item),
                }
            }
            "Map" | "Pair" => {
                self.expect("<");
                let first = self.type_();
                self.expect(",");
                let second = self.type_();
                self.expect(">");
                match name.as_str() {
                    "Map" => Type::Map(Box::new(first), Box::new(second)),
                    _ => (self.declared)(&name, vec![first, second]),
                }
            }
            "FileError" | "time.Instant" | "json.Json" => (self.declared)(&name, Vec::new()),
            _ => panic!("{}: no type `{name}`", self.whole),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each row once, with a signature that reads, and the parameter its
    /// effect is on.
    #[test]
    fn every_row_is_whole() {
        let mut seen = std::collections::HashSet::new();
        for built_in in BUILT_INS {
            assert!(seen.insert(built_in.name), "{} twice", built_in.name);
            let parameters = built_in.parameters();
            if let Path(name, _) | Address(name, _) = built_in.order {
                assert!(
                    parameters.iter().any(|parameter| parameter == name),
                    "{}: no parameter `{name}`",
                    built_in.name
                );
            }
            let everywhere = matches!(built_in.seen, Everywhere | Generated);
            assert_eq!(everywhere, built_in.modules.is_empty(), "{}", built_in.name);
        }
    }
}
