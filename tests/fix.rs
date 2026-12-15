//! `mur fix`: old `?` on failures, and `??` on failures, rewritten with
//! the types in hand.

use murmur::fix::{fix_markdown, fix_murmur};
use std::path::PathBuf;

fn place(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("murmur-fix-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder.join("main.mur")
}

const BEFORE: &str = r#"fun find(id: Int) -> String? {
    if id == 1 { "Max" }
}

fun parse(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

fun load(id: Int) -> String? ! String {
    if id < 0 { fail "negative" }
    find(id)
}

fun total(first: String, second: String) -> Int ! String {
    a = parse(first)?
    name = find(1)?
    b = (load(2)?)?
    parse(second)? + a
}

fun fallbacks(items: List<Int>) -> Int {
    parsed = parse("3")
    a = parse("1") ?? 0
    b = parsed ?? 0
    c = items[3] ?? 0
    d = parsed? { parsed } else { 0 }
    e = parsed ? parsed : 0
    a + b + c + d + e + (parse("4") ?? 1) * 2
}
"#;

const AFTER: &str = r#"fun find(id: Int) -> String? {
    if id == 1 { "Max" }
}

fun parse(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

fun load(id: Int) -> String? ! String {
    if id < 0 { fail "negative" }
    find(id)
}

fun total(first: String, second: String) -> Int ! String {
    a = parse(first)!
    name = find(1)?
    b = (load(2)!)?
    parse(second)! + a
}

fun fallbacks(items: List<Int>) -> Int {
    parsed = parse("3")
    a = match parse("1") {
        Failure(_) => 0
        succeeded => succeeded
    }
    b = parsed ! parsed : 0
    c = items.get(3) ?? 0
    d = parsed! { parsed } else { 0 }
    e = parsed ! parsed : 0
    a + b + c + d + e + (match parse("4") {
        Failure(_) => 1
        succeeded => succeeded
    }) * 2
}
"#;

#[test]
fn fixes_pass_up_blocks_choices_and_fallbacks() {
    let path = place("murmur");
    let (fixed, count) = fix_murmur(&path, BEFORE);
    assert_eq!(fixed, AFTER);
    assert_eq!(count, 9);
    // Fixed code has nothing left to fix.
    assert_eq!(fix_murmur(&path, &fixed), (AFTER.to_string(), 0));
}

#[test]
fn fixes_murmur_blocks_in_markdown() {
    let path = place("markdown").with_extension("md");
    let text = "# Notes\n\n```murmur\nfun parse(text: String) -> Int ! String {\n    text.to_int() ?? fail \"no\"\n}\n\nfun twice(text: String) -> Int ! String {\n    parse(text)? * 2\n}\n```\n\nText with `value?` stays.\n";
    let (fixed, count) = fix_markdown(&path, text);
    assert_eq!(count, 1);
    assert_eq!(fixed, text.replace("parse(text)? * 2", "parse(text)! * 2"));
}
