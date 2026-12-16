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
    // `radius` is a field of Circle.
    let definition = client.request("textDocument/definition", position(2, 16, &main));
    assert_eq!(
        definition,
        Value::Null,
        "a named argument is not a field use"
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
