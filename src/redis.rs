//! Redis blocks: `redis Cache on redis(url) { list Inbox(user: Int): Message }`.
//!
//! Before the program is checked, this pass turns each declared key into a
//! class whose functions send Redis commands, values written as JSON:
//!
//! ```text
//! class Inbox {
//!     user: Int
//!     fun redis_key() -> String { "Inbox:{self.user}" }
//!     fun push(item: Message) -> Unit ! RedisError { ... }
//!     fun pop() -> Message? ! RedisError { ... }
//!     ...
//! }
//! ```
//!
//! A key without parameters is one Redis key, and its class's functions
//! need no object (`Visits.add()`); with parameters it stands for a family,
//! one key per argument (`Inbox(5)` is `Inbox:5`). The block's own name is a
//! class too, with `run(words)` for any other command.
//!
//! The functions reach the runtime through the compiler's own
//! `#redis.redis_run`, `redis_listen` and `redis_subscribe`, whose first
//! argument names the key, a literal: the effect analysis makes each key a
//! target of its own. Inside an atomic group, writes are held and sent
//! together when the group commits, and the keys it read are watched, so
//! that the group runs again when another client changed them (runtime
//! redis.c).
//!
//! `@Cache.on(News) fun told(item: String)` makes `told` the handler of the
//! channel `News`: the program subscribes when it starts and runs the
//! handler, in an atomic group, for each message.

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::web::visit::{self, Visitor};

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<redis>";

/// The pseudo-module of the runtime functions Redis keys use.
pub const MODULE: &str = "#redis";

/// The functions of the pseudo-module [`MODULE`].
pub const FUNCTIONS: [&str; 4] = [
    "redis_run",
    "redis_listen",
    "redis_follow",
    "redis_subscribe",
];

/// The library names generated code uses, as written there.
const LIBRARY_NAMES: [(&str, &str); 19] = [
    ("RedisError#", "redis.RedisError"),
    ("Reply#", "redis.Reply"),
    ("Address#", "sql.Location"),
    ("checked#", "redis.reply_checked"),
    ("done#", "redis.reply_done"),
    ("sure#", "redis.reply_sure"),
    ("held#", "redis.reply_held"),
    ("conflict#", "redis.reply_conflict"),
    ("text#", "redis.reply_text"),
    ("number#", "redis.reply_number"),
    ("texts#", "redis.reply_texts"),
    ("pairs#", "redis.reply_pairs"),
    ("reply_of#", "redis.reply_of"),
    ("corrupt#", "redis.reply_corrupt"),
    ("milliseconds#", "redis.reply_milliseconds"),
    ("set#", "redis.reply_set"),
    ("seconds#", "redis.reply_seconds"),
    ("group_made#", "redis.reply_group_made"),
    ("Duration#", "time.Duration"),
];

/// A function annotated `@Block.on(Key)`.
struct Handler {
    block: usize,
    key: usize,
    function: String,
    /// The handler's error type, when it can fail.
    error: Option<TypeExpression>,
}

/// Whether a database's location is `redis(url)`, which alone can hold
/// keys (with `connect(url)`, the database may be elsewhere).
pub fn on_redis(location: &Expression) -> bool {
    matches!(&location.kind, ExpressionKind::Call { callee, .. }
        if matches!(&callee.kind, ExpressionKind::Name(name) if name == "redis.redis"))
}

/// The short name a full name was declared with: `cache.Inbox` is `Inbox`.
fn short(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Writes a Destrier string literal holding `text`.
fn literal(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' | '\\' | '{' | '}' => {
                out.push('\\');
                out.push(character);
            }
            _ => out.push(character),
        }
    }
    out.push('"');
    out
}

/// Expands the program's `redis` blocks and the handlers of their
/// channels.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let mut blocks = Vec::new();
    let mut errors = Vec::new();
    let mut index = 0;
    while index < program.items.len() {
        if matches!(program.items[index], Item::Redis(_)) {
            let Item::Redis(block) = program.items.remove(index) else {
                unreachable!("just matched");
            };
            blocks.push(block);
            continue;
        }
        // A database's keys: only a database on Redis has them.
        // Every database on Redis gets the class of what only Redis has.
        if let Item::Database(database) = &mut program.items[index]
            && (on_redis(&database.location)
                || database
                    .members
                    .iter()
                    .any(|member| matches!(member, DatabaseMember::Key(_))))
        {
            let mut keys = Vec::new();
            database.members.retain(|member| match member {
                DatabaseMember::Key(key) => {
                    keys.push(key.clone());
                    false
                }
                _ => true,
            });
            if !keys.is_empty() && !on_redis(&database.location) {
                errors.push(
                    Diagnostic::error(
                        format!(
                            "only a database on Redis has keys such as `{}`",
                            short(&keys[0].name.name)
                        ),
                        keys[0].span,
                    )
                    .with_label("a Redis key")
                    .with_help(
                        "declare the database `on redis(url)`, or keep the keys in a database of their own on Redis",
                    ),
                );
            }
            blocks.push(RedisBlock {
                name: database.name.clone(),
                location: database.location.clone(),
                keys,
                span: database.span,
            });
        }
        index += 1;
    }
    if blocks.is_empty() {
        return errors;
    }
    for block in &blocks {
        for key in &block.keys {
            if key.kind == RedisKind::Channel && !key.parameters.is_empty() {
                // A family of channels is fine to publish to and listen
                // to; only handlers need one channel (checked below).
            }
            for parameter in &key.parameters {
                if let Parameter::Named { default, name, .. } = parameter
                    && default.is_some()
                {
                    errors.push(
                        Diagnostic::error(
                            "a Redis key's parameters have no default values",
                            name.span,
                        )
                        .with_label("this parameter")
                        .with_help("each argument is part of the key's name in Redis"),
                    );
                }
            }
        }
    }
    let handlers = take_handlers(program, &blocks, &mut errors);
    if !errors.is_empty() {
        return errors;
    }

    let mut names: HashMap<String, String> = LIBRARY_NAMES
        .iter()
        .map(|(written, full)| (written.to_string(), full.to_string()))
        .collect();
    for function in FUNCTIONS {
        names.insert(format!("{function}#"), format!("{MODULE}.{function}"));
    }
    names.insert("parse#".to_string(), "json.parse".to_string());
    names.insert("to_json#".to_string(), "json.to_json".to_string());
    let mut types: HashMap<String, TypeExpression> = HashMap::default();
    let mut locations: HashMap<String, Expression> = HashMap::default();
    let mut source = String::new();
    for (b, block) in blocks.iter().enumerate() {
        let class = format!("Block#{b}");
        let location = format!("Location#{b}");
        // The database's own class is the SQL one's: this one, under a name
        // no file can write, holds what only Redis has (`run`).
        names.insert(class.clone(), format!("{}#keys", block.name.name));
        names.insert(location.clone(), format!("{}#location", block.name.name));
        locations.insert(format!("Here#{b}"), block.location.clone());
        let target = literal(&block.name.name);
        source.push_str(&format!(
            r#"fun {location}() -> Address# {{
    Here#{b}()
}}

class {class} {{
    fun url() -> String {{
        {location}().address
    }}

    fun run(words: List<String>) -> Reply# ! RedisError# {{
        reply_of#(redis_run#({target}, "raw", {class}.url(), words))!
    }}
}}

"#
        ));
        for (k, key) in block.keys.iter().enumerate() {
            source.push_str(&key_source(b, k, key, &mut names, &mut types));
        }
    }
    let mut start = String::new();
    for (h, handler) in handlers.iter().enumerate() {
        let block = &blocks[handler.block];
        let key = &block.keys[handler.key];
        let value = format!("Value#{}#{}", handler.block, handler.key);
        let function = format!("Handler#{h}");
        let user = format!("User#{h}");
        names.insert(function.clone(), format!("{}#on#{h}", handler.function));
        names.insert(user.clone(), handler.function.clone());
        let what = format!("a message on {} is not of its type", short(&key.name.name));
        source.push_str(&format!(
            r#"fun {function}(text: String) -> String {{
    match parse#<{value}>(text) {{
        Failure(error) => "{what}: {{error}}"
        item => {function}#run(item)
    }}
}}

"#
        ));
        match &handler.error {
            None => source.push_str(&format!(
                r#"fun {function}#run(item: {value}) -> String {{
    atomic {{
        {user}(item)
    }}
    ""
}}

"#
            )),
            Some(error) => {
                let error_name = format!("Error#{h}");
                types.insert(error_name.clone(), error.clone());
                source.push_str(&format!(
                    r#"fun {function}#run(item: {value}) -> String {{
    match {function}#atomic(item) {{
        Failure(error) => "{{error}}"
        _ => ""
    }}
}}

fun {function}#atomic(item: {value}) -> Unit ! {error_name} {{
    atomic {{
        {user}(item)!
    }}
}}

"#
                ));
            }
        }
        names.insert(
            format!("{function}#run"),
            format!("{}#on#{h}#run", handler.function),
        );
        names.insert(
            format!("{function}#atomic"),
            format!("{}#on#{h}#atomic", handler.function),
        );
        start.push_str(&format!(
            "redis_subscribe#({}, Block#{}.url(), {}, {function})\n",
            literal(&key.name.name),
            handler.block,
            literal(short(&key.name.name)),
        ));
    }
    let base = sources.end() + 1;
    let whole = format!("{source}{start}");
    let (mut generated, problems) = parser::parse_generated_at(&whole, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, whole.clone()).at(base));
    if !problems.is_empty() {
        return problems;
    }
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
    let mut substitute = Substitute { types, locations };
    for item in &mut generated.items {
        visit::walk_item(&mut substitute, item);
    }
    // Errors about a key's functions point at its declaration.
    let spans: HashMap<String, (Span, Span)> = blocks
        .iter()
        .flat_map(|block| {
            std::iter::once((block.name.name.clone(), (block.name.span, block.span))).chain(
                block
                    .keys
                    .iter()
                    .map(|key| (key.name.name.clone(), (key.name.span, key.span))),
            )
        })
        .collect();
    for item in &mut generated.items {
        if let Item::Class(class) = item
            && let Some((name_span, span)) = spans.get(&class.name.name)
        {
            class.name.span = *name_span;
            class.span = *span;
        }
    }
    // The subscriptions start before anything else runs.
    let (statements, declarations): (Vec<Item>, Vec<Item>) = generated
        .items
        .into_iter()
        .partition(|item| matches!(item, Item::Statement(_)));
    program.items.extend(declarations);
    for (offset, statement) in statements.into_iter().enumerate() {
        program.items.insert(offset, statement);
    }
    Vec::new()
}

/// The class of one key, and its helpers.
fn key_source(
    b: usize,
    k: usize,
    key: &RedisKey,
    names: &mut HashMap<String, String>,
    types: &mut HashMap<String, TypeExpression>,
) -> String {
    let full = &key.name.name;
    let class = format!("Key#{b}#{k}");
    let value = format!("Value#{b}#{k}");
    let decode = format!("Decode#{b}#{k}");
    let entry = format!("Entry#{b}#{k}");
    let message = format!("Message#{b}#{k}");
    names.insert(class.clone(), full.clone());
    names.insert(decode.clone(), format!("{full}#decode"));
    names.insert(entry.clone(), format!("{full}#entry"));
    names.insert(message.clone(), format!("{full}#message"));
    if let Some(value_type) = &key.value_type {
        types.insert(value.clone(), value_type.clone());
    }
    let mut fields = String::new();
    let mut key_text = short(full).to_string();
    for (p, parameter) in key.parameters.iter().enumerate() {
        if let Parameter::Named {
            name,
            type_expression,
            ..
        } = parameter
        {
            let placeholder = format!("Parameter#{b}#{k}#{p}");
            types.insert(placeholder.clone(), type_expression.clone());
            fields.push_str(&format!("    {}: {placeholder}\n", name.name));
            key_text.push_str(&format!(":{{self.{}}}", name.name));
        }
    }
    let escaped = key_text.replace('"', "\\\"");
    let receiver = if key.parameters.is_empty() {
        class.clone()
    } else {
        "self".to_string()
    };
    let the_key = format!("{receiver}.redis_key()");
    let url = format!("Block#{b}.url()");
    let target = literal(full);
    let read = |words: &str| format!("redis_run#({target}, \"read\", {url}, [{words}])");
    let write = |words: &str| format!("redis_run#({target}, \"write\", {url}, [{words}])");
    let mut methods = format!(
        r#"    fun redis_key() -> String {{
        "{escaped}"
    }}
"#
    );
    let common = format!(
        r#"
    fun forget() -> Unit ! RedisError# {{
        done#({forget})!
    }}

    fun expire(after: Duration#) -> Unit ! RedisError# {{
        done#({expire})!
    }}

    fun exists() -> Bool ! RedisError# {{
        number#(checked#({exists})!) > 0
    }}
"#,
        forget = write(&format!("\"DEL\", {the_key}")),
        expire = write(&format!("\"PEXPIRE\", {the_key}, milliseconds#(after)")),
        exists = read(&format!("\"EXISTS\", {the_key}")),
    );
    let set = |value_text: &str, keep: bool| {
        format!(
            "redis_run#({target}, \"write\", {url}, set#({the_key}, {value_text}, expires, {keep}))"
        )
    };
    let mut helpers = format!(
        r#"fun {decode}(text: String) -> {value} ! RedisError# {{
    parse#<{value}>(text).map_failure(corrupt#)!
}}

"#
    );
    match key.kind {
        RedisKind::Value => {
            methods.push_str(&format!(
                r#"
    fun get() -> {value}? ! RedisError# {{
        found = text#(checked#({get})!) ?? return none
        {decode}(found)!
    }}

    fun put(value: {value}, expires: Duration#? = none) -> Unit ! RedisError# {{
        done#({put})!
    }}
"#,
                get = read(&format!("\"GET\", {the_key}")),
                put = set("to_json#(value)", false),
            ));
            methods.push_str(&common);
        }
        RedisKind::Counter => {
            helpers.clear();
            let peek = format!("redis_run#({target}, \"peek\", {url}, [\"GET\", {the_key}])");
            methods.push_str(&format!(
                r#"
    fun get() -> Int ! RedisError# {{
        number#(checked#({get})!)
    }}

    fun add(step: Int = 1) -> Int ! RedisError# {{
        tokens = checked#({add})!
        if held#(tokens) {{
            number#(checked#({peek})!) + step
        }} else {{
            number#(tokens)
        }}
    }}

    fun put(value: Int, expires: Duration#? = none) -> Unit ! RedisError# {{
        done#({put})!
    }}
"#,
                get = read(&format!("\"GET\", {the_key}")),
                add = write(&format!("\"INCRBY\", {the_key}, \"{{step}}\"")),
                put = set("\"{value}\"", false),
            ));
            methods.push_str(&common);
        }
        RedisKind::List => {
            let wait_pop = format!(
                "redis_run#({target}, \"wait\", {url}, [\"BLPOP\", {the_key}, seconds#(timeout)])"
            );
            let pop = |command: &str, index: &str| {
                format!(
                    r#"tokens = checked#({take})!
        found = text#(if held#(tokens) {{
            checked#({peek})!
        }} else {{
            tokens
        }}) ?? return none
        {decode}(found)!"#,
                    take = write(&format!("\"{command}\", {the_key}")),
                    peek = read(&format!("\"LINDEX\", {the_key}, \"{index}\"")),
                )
            };
            methods.push_str(&format!(
                r#"
    fun push(item: {value}) -> Unit ! RedisError# {{
        done#({push})!
    }}

    fun push_front(item: {value}) -> Unit ! RedisError# {{
        done#({push_front})!
    }}

    fun pop() -> {value}? ! RedisError# {{
        {pop}
    }}

    fun pop_back() -> {value}? ! RedisError# {{
        {pop_back}
    }}

    fun items() -> List<{value}> ! RedisError# {{
        texts#(checked#({items})!).map({decode}).all_or_failure()!
    }}

    fun take(count: Int) -> List<{value}> ! RedisError# {{
        if count <= 0 {{
            return []
        }}
        texts#(checked#({take})!).map({decode}).all_or_failure()!
    }}

    fun size() -> Int ! RedisError# {{
        number#(checked#({size})!)
    }}

    fun wait_pop(timeout: Duration#) -> {value}? ! RedisError# {{
        found = texts#(checked#({wait})!).get(1) ?? return none
        {decode}(found)!
    }}
"#,
                wait = wait_pop,
                push = write(&format!("\"RPUSH\", {the_key}, to_json#(item)")),
                push_front = write(&format!("\"LPUSH\", {the_key}, to_json#(item)")),
                pop = pop("LPOP", "0"),
                pop_back = pop("RPOP", "-1"),
                items = read(&format!("\"LRANGE\", {the_key}, \"0\", \"-1\"")),
                take = read(&format!("\"LRANGE\", {the_key}, \"0\", \"{{count - 1}}\"")),
                size = read(&format!("\"LLEN\", {the_key}")),
            ));
            methods.push_str(&common);
        }
        RedisKind::Set => {
            methods.push_str(&format!(
                r#"
    fun add(item: {value}) -> Unit ! RedisError# {{
        done#({add})!
    }}

    fun remove(item: {value}) -> Unit ! RedisError# {{
        done#({remove})!
    }}

    fun has(item: {value}) -> Bool ! RedisError# {{
        number#(checked#({has})!) > 0
    }}

    fun items() -> List<{value}> ! RedisError# {{
        texts#(checked#({items})!).map({decode}).all_or_failure()!
    }}

    fun size() -> Int ! RedisError# {{
        number#(checked#({size})!)
    }}
"#,
                add = write(&format!("\"SADD\", {the_key}, to_json#(item)")),
                remove = write(&format!("\"SREM\", {the_key}, to_json#(item)")),
                has = read(&format!("\"SISMEMBER\", {the_key}, to_json#(item)")),
                items = read(&format!("\"SMEMBERS\", {the_key}")),
                size = read(&format!("\"SCARD\", {the_key}")),
            ));
            methods.push_str(&common);
        }
        RedisKind::Hash => {
            helpers.push_str(&format!(
                r#"fun {entry}(pair: Pair<String, String>) -> Pair<String, {value}> ! RedisError# {{
    Pair(pair.first, {decode}(pair.second)!)
}}

"#
            ));
            methods.push_str(&format!(
                r#"
    fun get(field: String) -> {value}? ! RedisError# {{
        found = text#(checked#({get})!) ?? return none
        {decode}(found)!
    }}

    fun put(field: String, value: {value}) -> Unit ! RedisError# {{
        done#({put})!
    }}

    fun remove(field: String) -> Unit ! RedisError# {{
        done#({remove})!
    }}

    fun has(field: String) -> Bool ! RedisError# {{
        number#(checked#({has})!) > 0
    }}

    fun all() -> Map<String, {value}> ! RedisError# {{
        pairs#(checked#({all})!).map({entry}).all_or_failure()!.to_map()
    }}

    fun fields() -> List<String> ! RedisError# {{
        texts#(checked#({fields})!)
    }}

    fun size() -> Int ! RedisError# {{
        number#(checked#({size})!)
    }}
"#,
                get = read(&format!("\"HGET\", {the_key}, field")),
                put = write(&format!("\"HSET\", {the_key}, field, to_json#(value)")),
                remove = write(&format!("\"HDEL\", {the_key}, field")),
                has = read(&format!("\"HEXISTS\", {the_key}, field")),
                all = read(&format!("\"HGETALL\", {the_key}")),
                fields = read(&format!("\"HKEYS\", {the_key}")),
                size = read(&format!("\"HLEN\", {the_key}")),
            ));
            methods.push_str(&common);
        }
        RedisKind::Sorted => {
            let peek_score = format!(
                "redis_run#({target}, \"peek\", {url}, [\"ZSCORE\", {the_key}, to_json#(item)])"
            );
            helpers.push_str(&format!(
                r#"fun {entry}(pair: Pair<String, String>) -> Pair<{value}, Float> ! RedisError# {{
    Pair({decode}(pair.first)!, pair.second.to_float() ?? 0.0)
}}

"#
            ));
            methods.push_str(&format!(
                r#"
    fun add(item: {value}, score: Float) -> Unit ! RedisError# {{
        done#({add})!
    }}

    fun increase(item: {value}, by: Float) -> Float ! RedisError# {{
        tokens = checked#({increase})!
        if held#(tokens) {{
            ((text#(checked#({peek})!) ?? "0").to_float() ?? 0.0) + by
        }} else {{
            (text#(tokens) ?? "0").to_float() ?? 0.0
        }}
    }}

    fun remove(item: {value}) -> Unit ! RedisError# {{
        done#({remove})!
    }}

    fun score(item: {value}) -> Float? ! RedisError# {{
        found = text#(checked#({score})!) ?? return none
        found.to_float()
    }}

    fun rank(item: {value}) -> Int? ! RedisError# {{
        tokens = checked#({rank})!
        if (tokens.get(1) ?? "_") == "_" {{
            return none
        }}
        number#(tokens)
    }}

    fun lowest(count: Int) -> List<Pair<{value}, Float>> ! RedisError# {{
        if count <= 0 {{
            return []
        }}
        pairs#(checked#({lowest})!).map({entry}).all_or_failure()!
    }}

    fun highest(count: Int) -> List<Pair<{value}, Float>> ! RedisError# {{
        if count <= 0 {{
            return []
        }}
        pairs#(checked#({highest})!).map({entry}).all_or_failure()!
    }}

    fun between(low: Float, high: Float) -> List<{value}> ! RedisError# {{
        texts#(checked#({between})!).map({decode}).all_or_failure()!
    }}

    fun size() -> Int ! RedisError# {{
        number#(checked#({size})!)
    }}
"#,
                add = write(&format!(
                    "\"ZADD\", {the_key}, \"{{score}}\", to_json#(item)"
                )),
                increase = write(&format!(
                    "\"ZINCRBY\", {the_key}, \"{{by}}\", to_json#(item)"
                )),
                peek = peek_score,
                remove = write(&format!("\"ZREM\", {the_key}, to_json#(item)")),
                score = read(&format!("\"ZSCORE\", {the_key}, to_json#(item)")),
                rank = read(&format!("\"ZRANK\", {the_key}, to_json#(item)")),
                lowest = read(&format!(
                    "\"ZRANGE\", {the_key}, \"0\", \"{{count - 1}}\", \"WITHSCORES\""
                )),
                highest = read(&format!(
                    "\"ZREVRANGE\", {the_key}, \"0\", \"{{count - 1}}\", \"WITHSCORES\""
                )),
                between = read(&format!(
                    "\"ZRANGEBYSCORE\", {the_key}, \"{{low}}\", \"{{high}}\""
                )),
                size = read(&format!("\"ZCARD\", {the_key}")),
            ));
            methods.push_str(&common);
        }
        RedisKind::Stream => {
            let create_group = format!(
                "redis_run#({target}, \"raw\", {url}, [\"XGROUP\", \"CREATE\", {the_key}, group, \"0\", \"MKSTREAM\"])"
            );
            let what_entry = format!("an entry of {} is not of its type", short(full));
            helpers.push_str(&format!(
                r#"fun {entry}(texts: List<String>) -> List<Pair<String, {value}>> ! RedisError# {{
    entries = for index in 0..(texts.length() / 3) {{
        Pair(texts.get(3 * index) ?? "", texts.get(3 * index + 2) ?? "")
    }}
    fun decoded(pair: Pair<String, String>) -> Pair<String, {value}> ! RedisError# {{
        Pair(pair.first, {decode}(pair.second)!)
    }}
    entries.to_list().map(decoded).all_or_failure()!
}}

fun {message}(text: String) -> Pair<String, {value}> {{
    at = text.index_of("\n") ?? 0
    match parse#<{value}>(text.slice(at + 1, text.length())) {{
        Failure(error) => panic("redis: {what}: {{error}}")
        item => Pair(text.slice(0, at), item)
    }}
}}

"#,
                what = what_entry,
            ));
            methods.push_str(&format!(
                r#"
    fun add(item: {value}) -> Unit ! RedisError# {{
        done#({add})!
    }}

    fun read(after: String = "0", count: Int = 100) -> List<Pair<String, {value}>> ! RedisError# {{
        if count <= 0 {{
            return []
        }}
        {entry}(texts#(checked#({read})!))!
    }}

    fun follow(after: String = "$") -> Generator<Pair<String, {value}>> {{
        redis_follow#({target}, {url}, {the_key}, after).map({message})
    }}

    fun read_group(
        group: String,
        consumer: String,
        count: Int = 10,
        wait: Duration#? = none,
    ) -> List<Pair<String, {value}>> ! RedisError# {{
        group_made#({create})!
        blocking = match wait {{
            none => ["COUNT", "{{count.maximum(1)}}"]
            given => ["COUNT", "{{count.maximum(1)}}", "BLOCK", milliseconds#(given)]
        }}
        words = ["XREADGROUP", "GROUP", group, consumer] + blocking + ["STREAMS", {the_key}, ">"]
        {entry}(texts#(checked#(redis_run#({target}, "wait", {url}, words))!).skip(1))!
    }}

    fun acknowledge(group: String, id: String) -> Unit ! RedisError# {{
        done#({acknowledge})!
    }}

    fun size() -> Int ! RedisError# {{
        number#(checked#({size})!)
    }}
"#,
                add = write(&format!(
                    "\"XADD\", {the_key}, \"*\", \"v\", to_json#(item)"
                )),
                read = read(&format!(
                    "\"XRANGE\", {the_key}, \"({{after}}\", \"+\", \"COUNT\", \"{{count}}\""
                )),
                create = create_group,
                acknowledge = write(&format!("\"XACK\", {the_key}, group, id")),
                size = read(&format!("\"XLEN\", {the_key}")),
            ));
            methods.push_str(&common);
        }
        RedisKind::Channel => {
            let what = format!("a message on {} is not of its type", short(full));
            helpers = format!(
                r#"fun {message}(text: String) -> {value} {{
    match parse#<{value}>(text) {{
        Failure(error) => panic("redis: {what}: {{error}}")
        item => item
    }}
}}

"#
            );
            methods.push_str(&format!(
                r#"
    fun publish(item: {value}) -> Unit ! RedisError# {{
        done#({publish})!
    }}

    fun listen() -> Generator<{value}> {{
        redis_listen#({target}, {url}, {the_key}).map({message})
    }}
"#,
                publish = write(&format!("\"PUBLISH\", {the_key}, to_json#(item)")),
            ));
        }
    }
    format!("{helpers}class {class} {{\n{fields}{methods}}}\n\n")
}

/// Takes the `@Block.on(Key)` annotations off the functions they annotate.
fn take_handlers(
    program: &mut Program,
    blocks: &[RedisBlock],
    errors: &mut Vec<Diagnostic>,
) -> Vec<Handler> {
    let mut handlers = Vec::new();
    for item in &mut program.items {
        let Item::Annotated(annotated) = item else {
            continue;
        };
        let mut found = None;
        annotated.annotations.retain(|annotation| {
            let ExpressionKind::Call { callee, arguments } = &annotation.kind else {
                return true;
            };
            let ExpressionKind::Field { object, field } = &callee.kind else {
                return true;
            };
            let ExpressionKind::Name(block_name) = &object.kind else {
                return true;
            };
            if field.name != "on" {
                return true;
            }
            let Some(block) = blocks
                .iter()
                .position(|block| block.name.name == *block_name)
            else {
                return true;
            };
            let key = match arguments.as_slice() {
                [argument] if argument.name.is_none() => match &argument.value.kind {
                    ExpressionKind::Name(name) => blocks[block]
                        .keys
                        .iter()
                        .position(|key| key.name.name == *name),
                    _ => None,
                },
                _ => None,
            };
            match key {
                Some(key) if blocks[block].keys[key].kind == RedisKind::Channel => {
                    if !blocks[block].keys[key].parameters.is_empty() {
                        errors.push(
                            Diagnostic::error(
                                "a handler listens to one channel, and this one takes parameters",
                                annotation.span,
                            )
                            .with_label("a family of channels")
                            .with_help(
                                "listen to one of them with `for item in Room(5).listen()`, in a background job",
                            ),
                        );
                    }
                    found = Some((block, key, annotation.span));
                }
                _ => errors.push(
                    Diagnostic::error(
                        format!("`@{}.on` takes one of its channels", short(block_name)),
                        annotation.span,
                    )
                    .with_label("not a channel of this database")
                    .with_help("declare it in the database, `channel News: String`, and name it"),
                ),
            }
            false
        });
        let Some((block, key, span)) = found else {
            continue;
        };
        let Item::Function(function) = annotated.item.as_ref() else {
            errors.push(
                Diagnostic::error("`on` annotates a function", span)
                    .with_label("not on a function"),
            );
            continue;
        };
        if function.parameters.len() != 1 {
            errors.push(
                Diagnostic::error(
                    "a channel's handler takes one parameter, the message",
                    function.name.span,
                )
                .with_label("this handler")
                .with_help(format!(
                    "write `fun {}(item: {})`",
                    short(&function.name.name),
                    blocks[block].keys[key]
                        .value_type
                        .as_ref()
                        .map(crate::tree::type_text)
                        .unwrap_or_default()
                )),
            );
            continue;
        }
        let error = match &function.return_type {
            None => None,
            Some(TypeExpression {
                kind: TypeKind::Fallible { error, .. },
                ..
            }) => Some(error.as_ref().clone()),
            Some(_) => None,
        };
        handlers.push(Handler {
            block,
            key,
            function: function.name.name.clone(),
            error,
        });
    }
    // An annotation left with no other annotation is a plain function.
    for item in &mut program.items {
        if let Item::Annotated(annotated) = item
            && annotated.annotations.is_empty()
        {
            let inner = std::mem::replace(annotated.item.as_mut(), Item::Statement(empty()));
            *item = inner;
        }
    }
    handlers
}

/// A placeholder statement, replaced at once.
fn empty() -> Statement {
    Statement::Expression(Expression {
        kind: ExpressionKind::Unit,
        span: Span::at(0),
    })
}

/// Puts the declared types and the blocks' locations where the generated
/// code names them.
struct Substitute {
    types: HashMap<String, TypeExpression>,
    locations: HashMap<String, Expression>,
}

impl Visitor for Substitute {
    fn type_expression(&mut self, type_expression: &mut TypeExpression) {
        if let TypeKind::Named { name, arguments } = &type_expression.kind
            && arguments.is_empty()
            && let Some(ty) = self.types.get(&name.name)
        {
            *type_expression = ty.clone();
            return;
        }
        visit::walk_type_expression(self, type_expression);
    }

    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Call { callee, arguments } = &expression.kind
            && arguments.is_empty()
            && let ExpressionKind::Name(name) = &callee.kind
            && let Some(location) = self.locations.get(name)
        {
            *expression = location.clone();
            return;
        }
        visit::walk_expression(self, expression);
    }
}
