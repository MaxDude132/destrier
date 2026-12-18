//! The web server benchmark's app written with axum (tokio, one worker
//! thread per core), for comparison with benchmarks/server/app.dst: the same
//! routes, the same SQLite tables. Run by ../../server.py.
//!
//! SQLite is read through rusqlite with one connection per tokio worker
//! thread (a thread_local, like server_app.py's), queried in the handler
//! itself: each query is a few microseconds on a cached page, less than a
//! hand-off to spawn_blocking costs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

fn database_path() -> String {
    std::env::var("BENCH_DATABASE").unwrap_or_else(|_| "bench.db".to_string())
}

thread_local! {
    static DATABASE: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

fn with_database<T>(work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    DATABASE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(Connection::open(database_path())?);
        }
        work(slot.as_ref().unwrap())
    })
}

#[derive(Serialize)]
struct Greeting {
    message: &'static str,
    count: i64,
    tags: [&'static str; 3],
}

#[derive(Serialize)]
struct Item {
    id: i64,
    name: String,
    price: f64,
    stock: i64,
}

#[derive(Serialize)]
struct Visit {
    visits: i64,
}

#[derive(Serialize)]
struct SaleLine {
    item: String,
    quantity: i64,
}

#[derive(Deserialize)]
struct Upload {
    name: String,
    lines: Vec<String>,
}

#[derive(Serialize)]
struct Received {
    name: String,
    lines: usize,
    characters: usize,
}

type Failure = (StatusCode, String);

fn server_error(error: rusqlite::Error) -> Failure {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

async fn json() -> Json<Greeting> {
    Json(Greeting {
        message: "Hello, world!",
        count: 3,
        tags: ["fast", "small", "json"],
    })
}

async fn item(Path(id): Path<i64>) -> Result<Json<Item>, Failure> {
    let found = with_database(|database| {
        database
            .prepare_cached("SELECT id, name, price, stock FROM item WHERE id = ?")?
            .query_row([id], |row| {
                Ok(Item {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    price: row.get(2)?,
                    stock: row.get(3)?,
                })
            })
            .optional()
    })
    .map_err(server_error)?;
    found
        .map(Json)
        .ok_or((StatusCode::NOT_FOUND, format!("no item {id}")))
}

// A counter shared by every request (the Destrier app's store).
type Visits = Arc<Mutex<HashMap<String, i64>>>;

async fn visit(State(visits): State<Visits>) -> Json<Visit> {
    let mut visits = visits.lock().unwrap();
    let count = visits.entry("home".to_string()).or_insert(0);
    *count += 1;
    Json(Visit { visits: *count })
}

async fn sales(Path(day): Path<i64>) -> Result<Json<Vec<SaleLine>>, Failure> {
    let lines = with_database(|database| {
        database
            .prepare_cached(
                "SELECT item.name, sale.quantity FROM sale JOIN item ON item.id = sale.item_id \
                 WHERE sale.day = ? ORDER BY sale.id LIMIT 20",
            )?
            .query_map([day % 50], |row| {
                Ok(SaleLine {
                    item: row.get(0)?,
                    quantity: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .map_err(server_error)?;
    Ok(Json(lines))
}

async fn upload(Json(body): Json<Upload>) -> Json<Received> {
    let characters = body.lines.iter().map(|line| line.chars().count()).sum();
    Json(Received {
        name: body.name,
        lines: body.lines.len(),
        characters,
    })
}

async fn echo(body: String) -> String {
    body
}

async fn echo_socket(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(echo_messages)
}

async fn echo_messages(mut socket: WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        if message.to_text().is_ok() && socket.send(message).await.is_err() {
            break;
        }
    }
}

fn fill(path: &str) -> rusqlite::Result<()> {
    let mut database = Connection::open(path)?;
    database.pragma_update(None, "journal_mode", "WAL")?;
    database.execute(
        "CREATE TABLE IF NOT EXISTS item (id INTEGER PRIMARY KEY, name TEXT NOT NULL, \
         price REAL NOT NULL, stock INTEGER NOT NULL)",
        [],
    )?;
    if database.query_row("SELECT COUNT(*) FROM item", [], |row| row.get::<_, i64>(0))? == 0 {
        let transaction = database.transaction()?;
        for n in 1..=1000i64 {
            transaction.execute(
                "INSERT INTO item (name, price, stock) VALUES (?, ?, ?)",
                (format!("item {n}"), n as f64 / 4.0, n % 17),
            )?;
        }
        transaction.commit()?;
    }
    database.execute(
        "CREATE TABLE IF NOT EXISTS sale (id INTEGER PRIMARY KEY, item_id INTEGER NOT NULL \
         REFERENCES item (id), day INTEGER NOT NULL, quantity INTEGER NOT NULL)",
        [],
    )?;
    database.execute("CREATE INDEX IF NOT EXISTS sale_day ON sale (day, id)", [])?;
    if database.query_row("SELECT COUNT(*) FROM sale", [], |row| row.get::<_, i64>(0))? == 0 {
        let transaction = database.transaction()?;
        for n in 0..20000i64 {
            transaction.execute(
                "INSERT INTO sale (item_id, day, quantity) VALUES (?, ?, ?)",
                (n % 1000 + 1, n % 50, n % 7 + 1),
            )?;
        }
        transaction.commit()?;
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    fill(&database_path()).expect("fill the database");
    let app = Router::new()
        .route("/json", get(json))
        .route("/items/{id}", get(item))
        .route("/visit", get(visit))
        .route("/sales/{day}", get(sales))
        .route("/upload", post(upload))
        .route("/echo", post(echo).get(echo_socket))
        .with_state(Visits::default());
    let port = std::env::var("PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(8000u16);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("listen");
    axum::serve(listener, app).await.expect("serve");
}
