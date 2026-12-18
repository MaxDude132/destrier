// JSON: write 2,000 orders of 20 items each as JSON text, read it back into
// structs and as plain JSON values, and write it again (serde_json).
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize)]
struct Item {
    id: i64,
    name: String,
    price: f64,
    tags: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Order {
    customer: String,
    items: Vec<Item>,
}

fn item(n: i64) -> Item {
    Item {
        id: n,
        name: format!("item number {n}"),
        price: n as f64 * 1.25 + 0.1,
        tags: vec![format!("tag{}", n % 10), format!("group{}", n % 3)],
    }
}

fn order(n: i64) -> Order {
    Order {
        customer: format!("customer {n}"),
        items: (0..20).map(|k| item(n * 20 + k)).collect(),
    }
}

fn main() {
    let orders: Vec<Order> = (0..2000).map(order).collect();
    let text = serde_json::to_string(&orders).unwrap();
    let back: Vec<Order> = serde_json::from_str(&text).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let again = serde_json::to_string(&back).unwrap();
    println!(
        "{}",
        text.len() + back.iter().map(|order| order.items.len()).sum::<usize>() + again.len()
    );
    println!("{}", value[1999]["items"][19]["name"].as_str().unwrap());
}
