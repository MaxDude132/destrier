//! Drives the language server through an in-memory connection, as an
//! editor would.

use lsp_server::{Connection, Message, Notification};
use murmur::server::{self, Server, path_to_uri};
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
            json!({ "textDocument": { "uri": uri, "languageId": "murmur", "version": 1, "text": text } }),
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
    let root = std::env::temp_dir().join(format!("murmur-lsp-{name}-{}", std::process::id()));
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
        &[("main.mur", MAIN), ("geometry/shapes.mur", SHAPES)],
    );
    let client = Client::start(&root);
    let main = path_to_uri(&root.join("main.mur"));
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
        &[("main.mur", MAIN), ("geometry/shapes.mur", SHAPES)],
    );
    let client = Client::start(&root);
    let main = path_to_uri(&root.join("main.mur"));
    let shapes = path_to_uri(&root.join("geometry/shapes.mur"));
    // The editor has an unsaved, broken version of shapes.mur open.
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
        &[("main.mur", MAIN), ("geometry/shapes.mur", SHAPES)],
    );
    let mut client = Client::start(&root);
    let main = path_to_uri(&root.join("main.mur"));
    let shapes = path_to_uri(&root.join("geometry/shapes.mur"));
    client.open(&main, MAIN);
    client.diagnostics_for(&main);

    // Hover on the binding `total`.
    let hover = client.request("textDocument/hover", position(3, 2, &main));
    assert_eq!(hover["contents"]["value"], "```murmur\ntotal: Float\n```");
    // Hover on the use of `circle`.
    let hover = client.request("textDocument/hover", position(3, 15, &main));
    assert_eq!(
        hover["contents"]["value"],
        "```murmur\ncircle: geometry.shapes.Circle\n```"
    );

    // `area` is declared in geometry/shapes.mur.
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

    // The outline of shapes.mur.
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
