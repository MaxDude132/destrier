//! Drives the language server through an in-memory connection, as an
//! editor would.

use destrier::server::{self, Server, path_to_uri};
use lsp_server::{Connection, Message, Notification};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Client {
    connection: Connection,
    next_id: i32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Client {
    fn start(root: &Path) -> Client {
        let (client, server_side) = Connection::memory();
        let parameters = json!({ "rootUri": path_to_uri(root) });
        let thread = std::thread::spawn(move || {
            let mut server = Server::new(&parameters);
            server::serve(&server_side, &mut server).expect("the server runs");
        });
        Client {
            connection: client,
            next_id: 1,
            thread: Some(thread),
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.connection
            .sender
            .send(Message::Notification(Notification::new(
                method.to_string(),
                params,
            )))
            .expect("server is listening");
    }

    fn receive(&self) -> Message {
        self.connection
            .receiver
            .recv_timeout(Duration::from_secs(20))
            .expect("the server answers")
    }

    /// The diagnostics published for `uri` by the next notifications.
    fn diagnostics_for(&self, uri: &str) -> Vec<Value> {
        loop {
            if let Message::Notification(notification) = self.receive()
                && notification.method == "textDocument/publishDiagnostics"
                && notification.params["uri"] == uri
            {
                return notification.params["diagnostics"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
            }
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.connection
            .sender
            .send(Message::Request(server::request(id, method, params)))
            .expect("server is listening");
        loop {
            if let Message::Response(response) = self.receive() {
                assert!(response.error.is_none(), "{:?}", response.error);
                return response.result.unwrap_or(Value::Null);
            }
        }
    }

    fn open(&self, uri: &str, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({ "textDocument": { "uri": uri, "languageId": "destrier", "version": 1, "text": text } }),
        );
    }

    fn change(&self, uri: &str, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": text }] }),
        );
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("destrier-lsp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    root
}

fn position(line: u64, character: u64, uri: &str) -> Value {
    json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } })
}

const SHAPES: &str = "\
class Circle { radius: Float }

fun area(circle: Circle) -> Float { 3.0 * circle.radius * circle.radius }
";

const MAIN: &str = "\
from geometry.shapes import Circle, area

circle = Circle(radius = 2.0)
total = area(circle)
print(total)
";

#[test]
fn errors_as_you_type() {
    let root = project(
        "errors",
        &[("main.dst", MAIN), ("geometry/shapes.dst", SHAPES)],
    );
    let client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    client.open(&main, MAIN);
    assert_eq!(client.diagnostics_for(&main), Vec::<Value>::new());

    client.change(&main, "x: Int = \"text\"\n");
    let diagnostics = client.diagnostics_for(&main);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0]["range"]["start"],
        json!({ "line": 0, "character": 9 })
    );
    assert!(
        diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("expected `Int`")
    );

    client.change(&main, MAIN);
    assert_eq!(client.diagnostics_for(&main), Vec::<Value>::new());
}

#[test]
fn errors_in_imported_files_and_unsaved_text() {
    let root = project(
        "imported",
        &[("main.dst", MAIN), ("geometry/shapes.dst", SHAPES)],
    );
    let client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    let shapes = path_to_uri(&root.join("geometry/shapes.dst"));
    // The editor has an unsaved, broken version of shapes.dst open.
    client.open(
        &shapes,
        "class Circle { radius: Float }\nfun area(circle: Circle) -> Float { circle.size }\n",
    );
    let own = client.diagnostics_for(&shapes);
    assert_eq!(own.len(), 1, "{own:?}");
    client.open(&main, MAIN);
    let imported = client.diagnostics_for(&shapes);
    assert_eq!(imported.len(), 1, "{imported:?}");
    assert_eq!(imported[0]["range"]["start"]["line"], 1);
}

#[test]
fn hover_definition_symbols_and_formatting() {
    let root = project(
        "navigation",
        &[("main.dst", MAIN), ("geometry/shapes.dst", SHAPES)],
    );
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    let shapes = path_to_uri(&root.join("geometry/shapes.dst"));
    client.open(&main, MAIN);
    client.diagnostics_for(&main);

    // Hover on the binding `total`.
    let hover = client.request("textDocument/hover", position(3, 2, &main));
    assert_eq!(hover["contents"]["value"], "```destrier\ntotal: Float\n```");
    // Hover on the use of `circle`.
    let hover = client.request("textDocument/hover", position(3, 15, &main));
    assert_eq!(
        hover["contents"]["value"],
        "```destrier\ncircle: geometry.shapes.Circle\n```"
    );

    // `area` is declared in geometry/shapes.dst.
    let definition = client.request("textDocument/definition", position(3, 9, &main));
    assert_eq!(definition["uri"], shapes);
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 2, "character": 4 })
    );
    // `total` is the binding on line 3.
    let definition = client.request("textDocument/definition", position(4, 7, &main));
    assert_eq!(definition["uri"], main);
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 3, "character": 0 })
    );
    // A named argument of a constructor: the field of Circle.
    let definition = client.request("textDocument/definition", position(2, 16, &main));
    assert_eq!(definition["uri"], shapes);
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 0, "character": 15 })
    );

    // The outline of shapes.dst.
    client.open(&shapes, SHAPES);
    client.diagnostics_for(&shapes);
    // `circle.radius` goes to the field of Circle.
    let definition = client.request("textDocument/definition", position(2, 52, &shapes));
    assert_eq!(definition["uri"], shapes);
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 0, "character": 15 })
    );
    // A parameter.
    let definition = client.request("textDocument/definition", position(2, 44, &shapes));
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 2, "character": 9 })
    );

    let symbols = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": shapes } }),
    );
    let names: Vec<&str> = symbols
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| symbol["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Circle", "area"]);
    assert_eq!(symbols[0]["children"][0]["name"], "radius");

    // Formatting replaces the whole document.
    client.change(&main, "x=1\n");
    client.diagnostics_for(&main);
    let edits = client.request(
        "textDocument/formatting",
        json!({ "textDocument": { "uri": main }, "options": {} }),
    );
    assert_eq!(edits[0]["newText"], "x = 1\n");
}

const SHOP: &str = "\
from sql import sqlite
from system import environment

database Shop on sqlite(environment(\"SHOP_DB\") ?? \"shop.db\") {
    table User {
        name: String
        age: Int = 0
    }
    table Order {
        user: User on delete cascade
        total: Float
    }
    view BigOrder { \"SELECT * FROM \\\"order\\\" WHERE total > 100\" }
    trigger counted after insert on Order { \"UPDATE \\\"user\\\" SET age = age WHERE id = new.user_id\" }
}

fun greet(name: String, greeting: String = \"Hello\") -> String {
    \"{greeting} {name}\"
}

adults = User.filter(User.age > 18).all()!
for order in Order.all()! {
    print(order.user!.name)
}
print(greet(\"Ann\"))
";

fn hover_text(client: &mut Client, line: u64, character: u64, uri: &str) -> Value {
    client.request("textDocument/hover", position(line, character, uri))["contents"]["value"]
        .clone()
}

fn definition_start(client: &mut Client, line: u64, character: u64, uri: &str) -> Value {
    client.request("textDocument/definition", position(line, character, uri))["range"]["start"]
        .clone()
}

#[test]
fn databases_and_default_values() {
    let root = project("databases", &[("main.dst", SHOP)]);
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    // Checked as `dst check` does: the tables are classes, `greet("Ann")`
    // leaves out an argument with a default value.
    client.open(&main, SHOP);
    assert_eq!(client.diagnostics_for(&main), Vec::<Value>::new());

    // `User` in `User.filter(...)` is the table.
    assert_eq!(
        hover_text(&mut client, 20, 10, &main),
        "```destrier\ntable User\n```"
    );
    assert_eq!(
        definition_start(&mut client, 20, 10, &main),
        json!({ "line": 4, "character": 10 })
    );
    // `User.age` is its column.
    assert_eq!(
        hover_text(&mut client, 20, 27, &main),
        "```destrier\nage: Int = 0\n```"
    );
    assert_eq!(
        definition_start(&mut client, 20, 27, &main),
        json!({ "line": 6, "character": 8 })
    );
    // `order.user` is the reference column, `.name` a column of User.
    assert_eq!(
        hover_text(&mut client, 22, 17, &main),
        "```destrier\nuser: User on delete cascade\n```"
    );
    assert_eq!(
        definition_start(&mut client, 22, 23, &main),
        json!({ "line": 5, "character": 8 })
    );
    // A column in the declaration.
    assert_eq!(
        hover_text(&mut client, 9, 9, &main),
        "```destrier\nuser: User on delete cascade\n```"
    );
    // The rows a query gives.
    assert_eq!(
        hover_text(&mut client, 20, 2, &main),
        "```destrier\nadults: List<User>\n```"
    );
    // A function with a default value, at a call that leaves it out.
    assert_eq!(
        hover_text(&mut client, 24, 8, &main),
        "```destrier\nfun greet(name: String, greeting: String = \"Hello\") -> String\n```"
    );
    assert_eq!(
        definition_start(&mut client, 24, 8, &main),
        json!({ "line": 16, "character": 4 })
    );

    // The outline: the database with its tables, columns, view and trigger.
    let symbols = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": main } }),
    );
    assert_eq!(symbols[0]["name"], "Shop");
    let members: Vec<&str> = symbols[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| symbol["name"].as_str().unwrap())
        .collect();
    assert_eq!(members, ["User", "Order", "BigOrder", "counted"]);
    assert_eq!(symbols[0]["children"][1]["children"][0]["name"], "user");

    // An error the effect analysis finds: an `atomic` block over two
    // databases.
    let two = SHOP.replace(
        "fun greet",
        "database Logs on sqlite(\"logs.db\") {\n    table Entry {\n        text: String\n    }\n}\n\n\
         fun both() -> Unit ! sql.SqlError {\n    atomic {\n        User.create(\"x\")!\n        \
         Entry.create(\"y\")!\n    }\n}\n\nfun greet",
    );
    client.change(&main, &two);
    let diagnostics = client.diagnostics_for(&main);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(
        diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("an `atomic` block can use only one database"),
        "{diagnostics:?}"
    );
}

const INITIAL: &str = "\
migration Shop {
    create table User {
        name: String
        age: Int = 0
    }
    create table Order {
        user: User on delete cascade
        total: Float
    }
    create view BigOrder { \"SELECT * FROM \\\"order\\\" WHERE total > 100\" }
    create trigger counted after insert on Order {
        \"UPDATE \\\"user\\\" SET age = age WHERE id = new.user_id\"
    }
}
";

const SECOND: &str = "\
migration Shop {
    add User.nickname: String?
    data {
        for user in User.all()! {
            user.with(age = user.age + 1).save()!
        }
    }
}
";

#[test]
fn tables_in_files_of_their_own() {
    let database = "from sql import sqlite\nfrom .users import User\nfrom .orders import Order\n\n\
                    database Shop on sqlite(\":memory:\") {\n    table User\n    table Order\n}\n";
    let users = "table User {\n    name: String\n}\n";
    let orders = "from .users import User\n\ntable Order {\n    user: User\n    total: Float\n}\n";
    let main = "from shop.orders import Order\n\nprint(Order.filter(Order.total > 2.0).count()!)\n";
    let root = project(
        "table-files",
        &[
            ("main.dst", main),
            ("shop/database.dst", database),
            ("shop/users.dst", users),
            ("shop/orders.dst", orders),
        ],
    );
    let mut client = Client::start(&root);
    let users_uri = path_to_uri(&root.join("shop/users.dst"));
    let database_uri = path_to_uri(&root.join("shop/database.dst"));
    let main_uri = path_to_uri(&root.join("main.dst"));

    // A table's file is checked with the database that lists it.
    client.open(&users_uri, users);
    assert_eq!(client.diagnostics_for(&users_uri), Vec::<Value>::new());
    client.change(&users_uri, "table User {\n    name: Strin\n}\n");
    let diagnostics = client.diagnostics_for(&users_uri);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0]["range"]["start"]["line"], 1);
    client.change(&users_uri, users);
    assert_eq!(client.diagnostics_for(&users_uri), Vec::<Value>::new());
    let symbols = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": users_uri } }),
    );
    assert_eq!(symbols[0]["name"], "User");

    // `table User` in the database goes to the table.
    client.open(&database_uri, database);
    assert_eq!(client.diagnostics_for(&database_uri), Vec::<Value>::new());
    let definition = client.request("textDocument/definition", position(5, 10, &database_uri));
    assert_eq!(definition["uri"], users_uri);
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 0, "character": 6 })
    );
    assert_eq!(
        hover_text(&mut client, 5, 10, &database_uri),
        "```destrier\ntable User\n```"
    );

    // A script importing a table only.
    client.open(&main_uri, main);
    assert_eq!(client.diagnostics_for(&main_uri), Vec::<Value>::new());
    assert_eq!(
        hover_text(&mut client, 2, 8, &main_uri),
        "```destrier\ntable Order\n```"
    );

    // A column, from the script.
    let orders_uri = path_to_uri(&root.join("shop/orders.dst"));
    let found = references(&mut client, &main_uri, 2, 27);
    assert_eq!(
        found,
        [(main_uri.clone(), 2, 25), (orders_uri.clone(), 4, 4)]
    );

    // Renaming a table from its line in the database: its file, the
    // imports, the listing, the reference column's type.
    let edit = rename(&mut client, &database_uri, 5, 10, "Customer");
    let mut files = vec![
        (database_uri.clone(), database.to_string()),
        (users_uri.clone(), users.to_string()),
        (orders_uri.clone(), orders.to_string()),
        (main_uri.clone(), main.to_string()),
    ];
    apply(&edit, &mut files);
    for (_, text) in &files[..3] {
        assert!(!text.contains("User"), "{text}");
    }
    assert_eq!(files[3].1, main);
    assert_eq!(files[2].1, orders.replace("User", "Customer"));
}

#[test]
fn migration_files() {
    let shop = SHOP.replace(
        "age: Int = 0\n",
        "age: Int = 0\n        nickname: String?\n",
    );
    let root = project(
        "migrations",
        &[
            ("main.dst", &shop),
            ("migrations/Shop/0001_initial.dst", INITIAL),
            ("migrations/Shop/0002_nickname.dst", SECOND),
        ],
    );
    let mut client = Client::start(&root);
    let first = path_to_uri(&root.join("migrations/Shop/0001_initial.dst"));
    let second = path_to_uri(&root.join("migrations/Shop/0002_nickname.dst"));

    // A migration file is checked with the program that declares its
    // database, `data` block included.
    client.open(&second, SECOND);
    assert_eq!(client.diagnostics_for(&second), Vec::<Value>::new());
    client.change(&second, &SECOND.replace("String?", "Strin?"));
    let diagnostics = client.diagnostics_for(&second);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0]["range"]["start"],
        json!({ "line": 1, "character": 23 })
    );
    client.change(&second, &SECOND.replace("user.age + 1", "user.age + \"1\""));
    let diagnostics = client.diagnostics_for(&second);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0]["range"]["start"]["line"], 4);

    client.change(&second, SECOND);
    assert_eq!(client.diagnostics_for(&second), Vec::<Value>::new());
    // In the `data` block, `User` is the table as the migrations left it.
    let definition = client.request("textDocument/definition", position(3, 21, &second));
    assert_eq!(definition["uri"], first);
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 1, "character": 17 })
    );
    assert_eq!(
        hover_text(&mut client, 3, 21, &second),
        "```destrier\ntable User\n```"
    );
    assert_eq!(
        hover_text(&mut client, 4, 13, &second),
        "```destrier\nuser: migrations.Shop.0002_nickname.User\n```"
    );
    assert_eq!(
        definition_start(&mut client, 4, 34, &second),
        json!({ "line": 3, "character": 8 })
    );

    // Its outline.
    client.open(&first, INITIAL);
    client.diagnostics_for(&first);
    let symbols = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": first } }),
    );
    assert_eq!(symbols[0]["name"], "migration Shop");
    assert_eq!(symbols[0]["children"][1]["name"], "Order");

    // A column's uses leave the migrations alone: they use the table as it
    // was then, and `dst migrations make` records a rename.
    let main = path_to_uri(&root.join("main.dst"));
    client.open(&main, &shop);
    client.diagnostics_for(&main);
    let found = references(&mut client, &main, 6, 9);
    assert_eq!(found, [(main.clone(), 6, 8), (main.clone(), 21, 26)]);
    let found = references(&mut client, &second, 4, 34);
    assert!(found.iter().all(|(uri, _, _)| *uri != main), "{found:?}");
}

#[test]
fn quick_fix_for_pass_up_operators() {
    let text = "\
fun parse(text: String) -> Int ! String {
    text.to_int() ?? fail \"not a number\"
}

fun double(text: String) -> Int ! String {
    parse(text)? * 2
}
";
    let root = project("quick-fix", &[("main.dst", text)]);
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    client.open(&main, text);
    let diagnostics = client.diagnostics_for(&main);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let actions = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": main },
            "range": { "start": { "line": 5, "character": 0 }, "end": { "line": 5, "character": 20 } },
            "context": { "diagnostics": diagnostics },
        }),
    );
    assert_eq!(actions.as_array().map(Vec::len), Some(1), "{actions}");
    assert_eq!(actions[0]["kind"], "quickfix");
    assert_eq!(actions[0]["title"], "Write `!` to pass the failure up");
    assert_eq!(
        actions[0]["edit"]["changes"][main.as_str()],
        json!([{
            "range": {
                "start": { "line": 5, "character": 15 },
                "end": { "line": 5, "character": 16 },
            },
            "newText": "!",
        }])
    );
    // Nothing to fix elsewhere.
    let none = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": main },
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 3 } },
            "context": { "diagnostics": [] },
        }),
    );
    assert_eq!(none, json!([]));
}

const RESOURCES: &str = "\
class Connection {
    name: String

    fun close() -> Unit {
        print(\"closed\")
    }
}

with connection = Connection(\"main\") {
    print(connection.name)
}
";

#[test]
fn resources_of_with() {
    let root = project("resources", &[("main.dst", RESOURCES)]);
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    client.open(&main, RESOURCES);
    client.diagnostics_for(&main);
    // Hover on the use of the resource.
    assert_eq!(
        hover_text(&mut client, 9, 10, &main),
        "```destrier\nconnection: Connection\n```"
    );
    // Its definition is the name after `with`.
    assert_eq!(
        definition_start(&mut client, 9, 10, &main),
        json!({ "line": 8, "character": 5 })
    );
}

/// The labels of a completion answer.
fn labels(completion: &Value) -> Vec<String> {
    completion["items"]
        .as_array()
        .expect("a completion list")
        .iter()
        .map(|item| item["label"].as_str().unwrap().to_string())
        .collect()
}

fn complete(client: &mut Client, uri: &str, text: &str, line: u64, character: u64) -> Vec<String> {
    client.change(uri, text);
    client.diagnostics_for(uri);
    labels(&client.request("textDocument/completion", position(line, character, uri)))
}

fn has(labels: &[String], wanted: &[&str]) -> bool {
    wanted
        .iter()
        .all(|wanted| labels.iter().any(|label| label == wanted))
}

#[test]
fn completion() {
    let root = project(
        "completion",
        &[("main.dst", MAIN), ("geometry/shapes.dst", SHAPES)],
    );
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    client.open(&main, MAIN);
    client.diagnostics_for(&main);

    // The members of a value, as `.` is typed: the line does not parse yet.
    let typed = MAIN.replace("print(total)", "print(circle.)");
    let found = complete(&mut client, &main, &typed, 4, 13);
    assert_eq!(found, ["radius"]);
    // Half a member: the same list, which the editor filters.
    let typed = MAIN.replace("print(total)", "print(circle.ra)");
    assert_eq!(complete(&mut client, &main, &typed, 4, 15), ["radius"]);
    // Built-in types have their methods.
    let typed = MAIN.replace("print(total)", "print(total.)");
    let found = complete(&mut client, &main, &typed, 4, 12);
    assert!(has(&found, &["to_string", "round", "power"]), "{found:?}");
    let typed = MAIN.replace("print(total)", "words = \"a b\".");
    let found = complete(&mut client, &main, &typed, 4, 14);
    assert!(has(&found, &["split", "length"]), "{found:?}");

    // Names in scope, the file's imports, built-in functions, keywords.
    let typed = MAIN.replace("print(total)", "print(to)");
    let found = complete(&mut client, &main, &typed, 4, 8);
    assert!(
        has(
            &found,
            &["total", "circle", "Circle", "area", "print", "fun", "match"]
        ),
        "{found:?}"
    );
    // Nearest first, with its type.
    client.change(&main, &typed);
    client.diagnostics_for(&main);
    let completion = client.request("textDocument/completion", position(4, 8, &main));
    assert_eq!(completion["items"][0]["label"], "total");
    assert_eq!(completion["items"][0]["detail"], "total: Float");
    // A binding is not offered before it is made.
    let found = complete(&mut client, &main, MAIN, 2, 0);
    assert!(!found.contains(&"total".to_string()), "{found:?}");
    // Nothing in comments or strings.
    let typed = MAIN.replace("print(total)", "print(\"to\") // to");
    assert!(complete(&mut client, &main, &typed, 4, 9).is_empty());
    assert!(complete(&mut client, &main, &typed, 4, 17).is_empty());

    // Imports: the modules, then the names a module declares.
    let typed = MAIN.replace("from geometry.shapes", "from geometry.");
    assert_eq!(complete(&mut client, &main, &typed, 0, 14), ["shapes"]);
    let typed = MAIN.replace("from geometry.shapes", "from ");
    let found = complete(&mut client, &main, &typed, 0, 5);
    assert!(
        has(&found, &["geometry", "sql", "time", "json"]),
        "{found:?}"
    );
    let typed = MAIN.replace("Circle, area", "Circle, ");
    assert_eq!(complete(&mut client, &main, &typed, 0, 36), ["area"]);
    let typed = MAIN.replace(
        "from geometry.shapes import Circle, area",
        "from files import ",
    );
    let found = complete(&mut client, &main, &typed, 0, 18);
    assert!(has(&found, &["read_file", "TemporaryFolder"]), "{found:?}");
}

#[test]
fn completion_of_tables_and_columns() {
    let root = project("completion-tables", &[("main.dst", SHOP)]);
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    client.open(&main, SHOP);
    client.diagnostics_for(&main);

    // `User.`: the columns, and what a table can do.
    let typed = SHOP.replace("User.filter(User.age > 18)", "User.filter(User.)");
    let found = complete(&mut client, &main, &typed, 20, 26);
    assert!(
        has(&found, &["name", "age", "filter", "all", "create"]),
        "{found:?}"
    );
    // A row: its columns, the reference included, and its methods.
    let typed = SHOP.replace("print(order.user!.name)", "print(order.)");
    let found = complete(&mut client, &main, &typed, 22, 16);
    assert!(has(&found, &["user", "total", "id", "save"]), "{found:?}");
    let typed = SHOP.replace("print(order.user!.name)", "print(order.user!.)");
    let found = complete(&mut client, &main, &typed, 22, 22);
    assert!(has(&found, &["name", "age"]), "{found:?}");

    // `table ` in a database: the tables not listed yet.
    let database = "from sql import sqlite\nfrom .users import User\nfrom .orders import Order\n\n\
                    database Shop on sqlite(\":memory:\") {\n    table User\n    table \n}\n";
    let users = "table User {\n    name: String\n}\n";
    let orders = "from .users import User\n\ntable Order {\n    user: User\n    total: Float\n}\n";
    let root = project(
        "completion-table-files",
        &[
            ("shop/database.dst", database),
            ("shop/users.dst", users),
            ("shop/orders.dst", orders),
        ],
    );
    let mut client = Client::start(&root);
    let database_uri = path_to_uri(&root.join("shop/database.dst"));
    client.open(&database_uri, database);
    client.diagnostics_for(&database_uri);
    let completion = client.request("textDocument/completion", position(6, 10, &database_uri));
    assert_eq!(labels(&completion), ["Order"]);
}

/// Applies a rename's edits to the texts of `files`.
fn apply(edit: &Value, files: &mut [(String, String)]) {
    for (uri, text) in files.iter_mut() {
        let Some(edits) = edit["changes"][uri.as_str()].as_array() else {
            continue;
        };
        let mut edits: Vec<(usize, usize, String)> = edits
            .iter()
            .map(|edit| {
                let point = |key: &str| {
                    server::offset_of(
                        text,
                        (
                            edit["range"][key]["line"].as_u64().unwrap() as usize,
                            edit["range"][key]["character"].as_u64().unwrap() as usize,
                        ),
                    )
                };
                (
                    point("start"),
                    point("end"),
                    edit["newText"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        edits.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
        for (start, end, new_text) in edits {
            text.replace_range(start..end, &new_text);
        }
    }
}

fn rename(client: &mut Client, uri: &str, line: u64, character: u64, new_name: &str) -> Value {
    client.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
            "newName": new_name,
        }),
    )
}

fn references(
    client: &mut Client,
    uri: &str,
    line: u64,
    character: u64,
) -> Vec<(String, u64, u64)> {
    let found = client.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
            "context": { "includeDeclaration": true },
        }),
    );
    found
        .as_array()
        .expect("a list of locations")
        .iter()
        .map(|location| {
            (
                location["uri"].as_str().unwrap().to_string(),
                location["range"]["start"]["line"].as_u64().unwrap(),
                location["range"]["start"]["character"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn references_and_rename_across_files() {
    let other = "from geometry.shapes import area as surface, Circle\n\n\
                 fun double(circle: Circle) -> Float { 2.0 * surface(circle) }\n";
    let root = project(
        "rename",
        &[
            ("main.dst", MAIN),
            ("geometry/shapes.dst", SHAPES),
            ("geometry/other.dst", other),
        ],
    );
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    let shapes = path_to_uri(&root.join("geometry/shapes.dst"));
    let other_uri = path_to_uri(&root.join("geometry/other.dst"));
    client.open(&main, MAIN);
    client.diagnostics_for(&main);

    // `area`: declared in shapes.dst, imported and called in main.dst, and
    // in other.dst, which main.dst does not import, under another name.
    let found = references(&mut client, &main, 3, 9);
    assert_eq!(
        found,
        [
            (other_uri.clone(), 0, 28),
            (shapes.clone(), 2, 4),
            (main.clone(), 0, 36),
            (main.clone(), 3, 8),
        ]
    );
    assert_eq!(found.len(), 4, "{found:?}");
    // Without the declaration.
    let without = client.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": main },
            "position": { "line": 3, "character": 9 },
            "context": { "includeDeclaration": false },
        }),
    );
    assert_eq!(without.as_array().unwrap().len(), 3);

    // Renaming the class from its use: the declaration, the parameter
    // types, the imports and the constructor call, in every file.
    let edit = rename(&mut client, &main, 2, 10, "Round");
    let mut files = vec![
        (main.clone(), MAIN.to_string()),
        (shapes.clone(), SHAPES.to_string()),
        (other_uri.clone(), other.to_string()),
    ];
    apply(&edit, &mut files);
    assert_eq!(files[0].1, MAIN.replace("Circle", "Round"),);
    assert_eq!(files[1].1, SHAPES.replace("Circle", "Round"));
    assert_eq!(files[2].1, other.replace("Circle", "Round"));

    // A field: its declaration, `circle.radius`, the named argument.
    let edit = rename(&mut client, &shapes, 0, 17, "size");
    let mut sized = vec![
        (main.clone(), MAIN.to_string()),
        (shapes.clone(), SHAPES.to_string()),
    ];
    apply(&edit, &mut sized);
    assert_eq!(sized[0].1, MAIN.replace("radius", "size"));
    assert_eq!(sized[1].1, SHAPES.replace("radius", "size"));

    // The renamed files check.
    for index in [1, 2, 0] {
        let (uri, text) = &files[index];
        if index == 0 {
            client.change(uri, text);
        } else {
            client.open(uri, text);
        }
        assert_eq!(client.diagnostics_for(uri), Vec::<Value>::new(), "{uri}");
    }
    client.change(&main, MAIN);
    client.diagnostics_for(&main);
    client.change(&shapes, SHAPES);
    client.diagnostics_for(&shapes);
    client.change(&other_uri, other);
    client.diagnostics_for(&other_uri);

    // An `as` name renames only itself, in its file.
    let edit = rename(&mut client, &other_uri, 2, 50, "measure");
    let mut renamed = vec![(other_uri.clone(), other.to_string())];
    apply(&edit, &mut renamed);
    assert_eq!(renamed[0].1, other.replace("surface", "measure"));
    assert_eq!(edit["changes"].as_object().unwrap().len(), 1);

    // A parameter: only its function.
    let edit = rename(&mut client, &shapes, 2, 44, "c");
    let mut renamed = vec![(shapes.clone(), SHAPES.to_string())];
    apply(&edit, &mut renamed);
    assert_eq!(
        renamed[0].1,
        SHAPES
            .replace("circle: Circle", "c: Circle")
            .replace("circle.", "c.")
    );

    // What can be renamed: the name under the cursor.
    let prepared = client.request("textDocument/prepareRename", position(3, 9, &main));
    assert_eq!(prepared["placeholder"], "area");
    assert_eq!(
        prepared["range"]["start"],
        json!({ "line": 3, "character": 8 })
    );
    // Not a built-in function, and not to a keyword.
    let prepared = client.request("textDocument/prepareRename", position(4, 2, &main));
    assert_eq!(prepared, Value::Null);
    let id = 900;
    client
        .connection
        .sender
        .send(Message::Request(server::request(
            id,
            "textDocument/rename",
            json!({
                "textDocument": { "uri": main },
                "position": { "line": 3, "character": 9 },
                "newName": "match",
            }),
        )))
        .unwrap();
    loop {
        if let Message::Response(response) = client.receive() {
            let error = response.error.expect("refused");
            assert!(error.message.contains("keyword"), "{}", error.message);
            break;
        }
    }
}

const STORE: &str = "\
from sql import sqlite

database Store on sqlite(\":memory:\") {
    table Customer {
        name: String
    }
    table Purchase {
        customer: Customer on delete cascade
        total: Float = 0.0
    }
}

enum Shape {
    Circle { radius: Float }
    Square { side: Float }
}

fun area(shape: Shape) -> Float {
    match shape {
        Shape.Circle { radius } => 3.0 * radius * radius
        Shape.Square { side } => side * side
    }
}

ann = Customer.create(name = \"Ann\")!
Purchase.create(customer_id = ann.id, total = 2.0)!
for purchase in Purchase.filter(Purchase.total > 1.0).all()! {
    print(purchase.customer!.name)
    print(purchase.customer_id)
}
print(area(Shape.Circle(radius = 1.0)))
";

#[test]
fn rename_columns_tables_and_variants() {
    let root = project("rename-tables", &[("main.dst", STORE)]);
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.dst"));
    client.open(&main, STORE);
    assert_eq!(client.diagnostics_for(&main), Vec::<Value>::new());

    let check = |client: &mut Client, edit: &Value, expected: &str| {
        let mut files = vec![(main.clone(), STORE.to_string())];
        apply(edit, &mut files);
        assert_eq!(files[0].1, expected);
        client.change(&main, &files[0].1);
        assert_eq!(client.diagnostics_for(&main), Vec::<Value>::new());
        client.change(&main, STORE);
        client.diagnostics_for(&main);
    };

    // A reference column: its uses, the named argument, and `customer_id`.
    let edit = rename(&mut client, &main, 27, 21, "buyer");
    check(&mut client, &edit, &STORE.replace("customer", "buyer"));
    // From `customer_id`, the same.
    let found = references(&mut client, &main, 28, 21);
    assert_eq!(found.len(), 4, "{found:?}");

    // A column used in a filter.
    let edit = rename(&mut client, &main, 26, 45, "amount");
    check(&mut client, &edit, &STORE.replace("total", "amount"));

    // A table.
    let edit = rename(&mut client, &main, 24, 8, "Client");
    check(&mut client, &edit, &STORE.replace("Customer", "Client"));

    // An enum and a variant, written `Shape.Circle`.
    let edit = rename(&mut client, &main, 12, 6, "Form");
    check(&mut client, &edit, &STORE.replace("Shape", "Form"));
    let edit = rename(&mut client, &main, 30, 18, "Round");
    check(&mut client, &edit, &STORE.replace("Circle", "Round"));

    // A field bound by a shorthand pattern keeps its local's name.
    let edit = rename(&mut client, &main, 13, 15, "size");
    check(
        &mut client,
        &edit,
        &STORE
            .replace("Circle { radius: Float }", "Circle { size: Float }")
            .replace("Shape.Circle { radius }", "Shape.Circle { size: radius }")
            .replace("Circle(radius = 1.0)", "Circle(size = 1.0)"),
    );
    // And the local keeps the field's.
    let edit = rename(&mut client, &main, 19, 41, "r");
    check(
        &mut client,
        &edit,
        &STORE.replace(
            "Shape.Circle { radius } => 3.0 * radius * radius",
            "Shape.Circle { radius: r } => 3.0 * r * r",
        ),
    );
}
