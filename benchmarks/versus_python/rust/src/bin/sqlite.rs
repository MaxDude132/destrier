// SQLite: add 20,000 rows in one transaction, read each back by key, then
// run 200 filtered counts and one sorted read of every row. Plain rusqlite
// (cached prepared statements) with rows read into a small struct.
use rusqlite::{Connection, Row, params};

struct Item {
    #[allow(dead_code)]
    id: i64,
    #[allow(dead_code)]
    name: String,
    price: f64,
    stock: i64,
}

impl Item {
    fn from_row(row: &Row) -> rusqlite::Result<Item> {
        Ok(Item {
            id: row.get(0)?,
            name: row.get(1)?,
            price: row.get(2)?,
            stock: row.get(3)?,
        })
    }
}

// Python prints floats with repr: 12.0, not 12 as Rust's Display does.
fn python_float(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e16 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

fn main() -> rusqlite::Result<()> {
    let mut database = Connection::open_in_memory()?;
    database.execute(
        "CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price REAL NOT NULL, stock INTEGER NOT NULL)",
        [],
    )?;
    let transaction = database.transaction()?;
    {
        let mut insert =
            transaction.prepare("INSERT INTO item (name, price, stock) VALUES (?, ?, ?)")?;
        for n in 1..=20000i64 {
            insert.execute(params![format!("item {n}"), n as f64 / 4.0, n % 17])?;
        }
    }
    transaction.commit()?;

    let mut by_key =
        database.prepare_cached("SELECT id, name, price, stock FROM item WHERE id = ?")?;
    let mut stocks = Vec::with_capacity(20000);
    for id in 1..=20000i64 {
        stocks.push(by_key.query_row([id], Item::from_row)?.stock);
    }
    let mut count =
        database.prepare_cached("SELECT COUNT(*) FROM item WHERE stock = ? AND price > 100.0")?;
    let counts = (0..200i64)
        .map(|level| count.query_row([level % 17], |row| row.get::<_, i64>(0)))
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    let mut sorted = database
        .prepare("SELECT id, name, price, stock FROM item WHERE stock > 3 ORDER BY price DESC")?;
    let ordered = sorted
        .query_map([], Item::from_row)?
        .collect::<rusqlite::Result<Vec<Item>>>()?;
    println!("{}", stocks.iter().sum::<i64>());
    println!("{}", counts.iter().sum::<i64>());
    println!("{}", ordered.len());
    println!(
        "{}",
        python_float(ordered.iter().map(|item| item.price).sum())
    );
    Ok(())
}
