//! The looks of CSS classes as `Style` values, for `dst fix` (spec item
//! 211): a page's classes become functions giving a `Style`, and this fills
//! them from the site's stylesheets.
//!
//! ```text
//! .card { padding: 16px; background: #fff; border-radius: 8px; }
//! .card:hover { box-shadow: 0 2px 8px rgba(0, 0, 0, .2); }
//! ```
//!
//! becomes
//!
//! ```text
//! fun card_style() -> Style {
//!     Style(padding = 16, background = Color.hex("#ffffff"), corner = 8, hover = Style(shadow = 1))
//! }
//! ```
//!
//! Only rules whose selector is one class (with `:hover`, `:active`,
//! `:focus` or `:disabled`) are read, and only properties with a meaning
//! for a widget; the others are named in a comment of the function, to be
//! carried over by hand. A `@media` rule's classes go in `narrow` when it
//! asks for a `max-width`, and in `wide` for a `min-width`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A class's look as read from the stylesheets: the values of its
/// `Style`, in order, the states' and the screen sizes' own, and what was
/// left out.
#[derive(Default, Debug)]
pub struct ClassLook {
    /// Where it was found: `static/site.css`.
    pub files: Vec<String>,
    values: Vec<(String, String)>,
    parts: BTreeMap<String, Vec<(String, String)>>,
    pub left_out: Vec<String>,
}

impl ClassLook {
    /// The `Style(...)` written out, and the ui names it uses.
    pub fn style(&self) -> (String, Vec<&'static str>) {
        let mut used = Vec::new();
        let mut arguments: Vec<String> = self
            .values
            .iter()
            .map(|(name, value)| {
                note_names(value, &mut used);
                format!("{name} = {value}")
            })
            .collect();
        for (part, values) in &self.parts {
            if values.is_empty() {
                continue;
            }
            let inner: Vec<String> = values
                .iter()
                .map(|(name, value)| {
                    note_names(value, &mut used);
                    format!("{name} = {value}")
                })
                .collect();
            arguments.push(format!("{part} = Style({})", inner.join(", ")));
        }
        (format!("Style({})", arguments.join(", ")), used)
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.parts.values().all(Vec::is_empty)
    }
}

/// The ui names (`Color`, `Border`...) a written value uses.
pub fn note_names(value: &str, used: &mut Vec<&'static str>) {
    for name in ["Color", "Border", "Align", "Justify", "TextAlign"] {
        if (value.starts_with(name) || value.contains(&format!("{name}."))) && !used.contains(&name)
        {
            used.push(name);
        }
    }
}

/// The stylesheets of the site around `folder`: its `.css` files, and its
/// folders' (not `target`, `node_modules` or hidden ones), a few levels
/// down, in name order.
pub fn stylesheets(folder: &Path) -> Vec<(String, String)> {
    let mut found = Vec::new();
    walk(folder, folder, 0, &mut found);
    found
}

fn walk(root: &Path, folder: &Path, depth: usize, found: &mut Vec<(String, String)>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        if path.is_dir() {
            walk(root, &path, depth + 1, found);
        } else if name.ends_with(".css")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            let shown = path.strip_prefix(root).unwrap_or(&path);
            found.push((crate::source::shown_path(shown), text));
        }
    }
}

/// The looks of `classes` in the stylesheets, by class.
pub fn class_looks(sheets: &[(String, String)], classes: &[String]) -> BTreeMap<String, ClassLook> {
    let mut looks: BTreeMap<String, ClassLook> = BTreeMap::new();
    for (file, text) in sheets {
        for rule in rules(text) {
            for selector in rule.selectors.split(',') {
                let selector = selector.trim();
                let Some(rest) = selector.strip_prefix('.') else {
                    continue;
                };
                let (class, state) = match rest.split_once(':') {
                    Some((class, state)) => (class, Some(state)),
                    None => (rest, None),
                };
                if !classes.iter().any(|known| known == class)
                    || !class
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    continue;
                }
                let part = match (state, rule.media.as_deref()) {
                    (None, None) => None,
                    (Some("hover"), None) => Some("hover"),
                    (Some("active"), None) => Some("pressed"),
                    (Some("focus" | "focus-visible"), None) => Some("focused"),
                    (Some("disabled"), None) => Some("disabled"),
                    (None, Some("narrow")) => Some("narrow"),
                    (None, Some("wide")) => Some("wide"),
                    _ => {
                        let look = looks.entry(class.to_string()).or_default();
                        look.left_out.push(format!("{selector} {{ ... }}"));
                        continue;
                    }
                };
                let look = looks.entry(class.to_string()).or_default();
                if !look.files.contains(file) {
                    look.files.push(file.clone());
                }
                for (property, value) in &rule.declarations {
                    let read = declaration(property, value);
                    if read.is_empty() {
                        let place = part.map(|part| format!(" ({part})")).unwrap_or_default();
                        look.left_out.push(format!("{property}: {value}{place}"));
                    }
                    let values = match part {
                        None => &mut look.values,
                        Some(part) => look.parts.entry(part.to_string()).or_default(),
                    };
                    for (name, written) in read {
                        // A later declaration wins, as in CSS.
                        values.retain(|(known, _)| *known != name);
                        values.push((name, written));
                    }
                }
            }
        }
    }
    looks
}

/// A rule of a stylesheet: its selectors, its declarations, and the
/// screen size its `@media` asks for (`narrow`, `wide`, or another one).
struct Rule {
    selectors: String,
    declarations: Vec<(String, String)>,
    media: Option<String>,
}

fn rules(text: &str) -> Vec<Rule> {
    let text = without_comments(text);
    let mut found = Vec::new();
    read_rules(&text, None, &mut found);
    found
}

fn without_comments(text: &str) -> String {
    let mut kept = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        kept.push_str(&rest[..start]);
        rest = match rest[start + 2..].find("*/") {
            Some(end) => &rest[start + 2 + end + 2..],
            None => "",
        };
    }
    kept.push_str(rest);
    kept
}

fn read_rules(text: &str, media: Option<&str>, found: &mut Vec<Rule>) {
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let head = rest[..open].trim();
        // The block's end, nested blocks included.
        let mut depth = 0;
        let mut close = None;
        for (index, character) in rest[open..].char_indices() {
            match character {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + index);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            return;
        };
        let body = &rest[open + 1..close];
        if let Some(query) = head.strip_prefix("@media") {
            let size = if query.contains("max-width") {
                "narrow"
            } else if query.contains("min-width") {
                "wide"
            } else {
                "other"
            };
            if media.is_none() {
                read_rules(body, Some(size), found);
            }
        } else if !head.starts_with('@') {
            let declarations = body
                .split(';')
                .filter_map(|declaration| {
                    let (property, value) = declaration.split_once(':')?;
                    let value = value.trim().trim_end_matches("!important").trim();
                    Some((property.trim().to_ascii_lowercase(), value.to_string()))
                })
                .filter(|(property, value)| !property.is_empty() && !value.is_empty())
                .collect();
            found.push(Rule {
                selectors: head.to_string(),
                declarations,
                media: media.map(str::to_string),
            });
        }
        rest = &rest[close + 1..];
    }
}

/// The declarations of an inline `style` text (`color: red; padding: 8px`),
/// as properties and values.
pub fn inline_declarations(text: &str) -> Vec<(String, String)> {
    text.split(';')
        .filter_map(|declaration| {
            let (property, value) = declaration.split_once(':')?;
            let value = value.trim().trim_end_matches("!important").trim();
            Some((property.trim().to_ascii_lowercase(), value.to_string()))
        })
        .filter(|(property, value)| !property.is_empty() && !value.is_empty())
        .collect()
}

/// A declaration as `Style` fields; empty when it has none.
pub fn declaration(property: &str, value: &str) -> Vec<(String, String)> {
    let one = |name: &str, written: Option<String>| -> Vec<(String, String)> {
        written
            .map(|written| vec![(name.to_string(), written)])
            .unwrap_or_default()
    };
    let words: Vec<&str> = value.split_whitespace().collect();
    match property {
        "padding" => match words.as_slice() {
            [all] => one("padding", pixels(all)),
            [y, x] | [y, x, _] => both("padding_y", pixels(y), "padding_x", pixels(x)),
            [top, right, bottom, left] if top == bottom && right == left => {
                both("padding_y", pixels(top), "padding_x", pixels(right))
            }
            _ => Vec::new(),
        },
        "padding-inline" => one("padding_x", single(&words)),
        "padding-block" => one("padding_y", single(&words)),
        "margin" => match words.as_slice() {
            [all] => one("margin", pixels(all)),
            _ => Vec::new(),
        },
        "gap" | "row-gap" | "column-gap" => one("gap", single(&words)),
        "width" | "height" if value == "100%" => {
            one(&format!("fill_{property}"), Some("true".to_string()))
        }
        "width" | "height" | "min-width" | "max-width" | "min-height" | "max-height" => {
            one(&property.replace('-', "_"), pixels(value))
        }
        "flex-grow" => one("grow", whole(value)),
        "flex" => one("grow", words.first().and_then(|grow| whole(grow))),
        "flex-wrap" if value == "wrap" => one("wrap", Some("true".to_string())),
        "align-items" => one(
            "align",
            aligned(value).map(|align| format!("Align.{align}")),
        ),
        "justify-content" => one(
            "justify",
            match value {
                "flex-start" | "start" | "left" => Some("Start"),
                "center" => Some("Center"),
                "flex-end" | "end" | "right" => Some("End"),
                "space-between" => Some("SpaceBetween"),
                "space-around" => Some("SpaceAround"),
                "space-evenly" => Some("SpaceEvenly"),
                _ => None,
            }
            .map(|justify| format!("Justify.{justify}")),
        ),
        "background" | "background-color" => one("background", color(value)),
        "color" => one("color", color(value)),
        "border" => match words.as_slice() {
            [width, _, rest @ ..] if !rest.is_empty() => {
                let width = pixels(width);
                let color = color(&rest.join(" "));
                match (width, color) {
                    (Some(width), Some(color)) => {
                        one("border", Some(format!("Border({width}, {color})")))
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        },
        "border-radius" => one("corner", single(&words)),
        "box-shadow" if value != "none" => {
            // A blur of 12 pixels or more floats higher.
            let blur: i64 = words
                .get(2)
                .and_then(|blur| pixels(blur))
                .and_then(|blur| blur.parse().ok())
                .unwrap_or(0);
            let level = if blur >= 24 {
                3
            } else if blur >= 12 {
                2
            } else {
                1
            };
            one("shadow", Some(level.to_string()))
        }
        "opacity" => one("opacity", value.parse::<f64>().ok().map(float_text)),
        "font-size" => one("size", pixels(value)),
        "font-weight" => match value {
            "bold" | "bolder" | "600" | "700" | "800" | "900" => {
                one("bold", Some("true".to_string()))
            }
            "normal" | "400" => one("bold", Some("false".to_string())),
            _ => Vec::new(),
        },
        "font-style" if value == "italic" => one("italic", Some("true".to_string())),
        "text-decoration" | "text-decoration-line" => match value {
            "underline" => one("underline", Some("true".to_string())),
            "line-through" => one("strike", Some("true".to_string())),
            "none" => one("underline", Some("false".to_string())),
            _ => Vec::new(),
        },
        "font-family" => one(
            "font",
            value
                .split(',')
                .next()
                .map(|family| family.trim().trim_matches(['"', '\'']))
                .filter(|family| !family.is_empty())
                .map(|family| format!("\"{family}\"")),
        ),
        "line-height" => one("line_height", value.parse::<f64>().ok().map(float_text)),
        "text-align" => one(
            "text_align",
            match value {
                "left" | "start" => Some("Start"),
                "center" => Some("Center"),
                "right" | "end" => Some("End"),
                "justify" => Some("Justify"),
                _ => None,
            }
            .map(|align| format!("TextAlign.{align}")),
        ),
        _ => Vec::new(),
    }
}

fn both(
    first: &str,
    first_value: Option<String>,
    second: &str,
    second_value: Option<String>,
) -> Vec<(String, String)> {
    match (first_value, second_value) {
        (Some(a), Some(b)) => vec![(first.to_string(), a), (second.to_string(), b)],
        _ => Vec::new(),
    }
}

fn single(words: &[&str]) -> Option<String> {
    match words {
        [value] => pixels(value),
        _ => None,
    }
}

fn aligned(value: &str) -> Option<&'static str> {
    match value {
        "flex-start" | "start" => Some("Start"),
        "center" => Some("Center"),
        "flex-end" | "end" => Some("End"),
        "stretch" => Some("Stretch"),
        _ => None,
    }
}

/// `16px`, `1.5rem` (16 pixels to the rem), `0` as whole pixels.
fn pixels(value: &str) -> Option<String> {
    let value = value.trim();
    let (number, scale) = if let Some(number) = value.strip_suffix("px") {
        (number, 1.0)
    } else if let Some(number) = value.strip_suffix("rem") {
        (number, 16.0)
    } else if let Some(number) = value.strip_suffix("em") {
        (number, 16.0)
    } else if value == "0" {
        ("0", 1.0)
    } else {
        return None;
    };
    let number: f64 = number.trim().parse().ok()?;
    Some(((number * scale).round() as i64).to_string())
}

fn whole(value: &str) -> Option<String> {
    value
        .trim()
        .parse::<i64>()
        .ok()
        .map(|value| value.to_string())
}

fn float_text(value: f64) -> String {
    let text = value.to_string();
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

/// A CSS color as `Color.hex("#rrggbb")` (or with alpha).
fn color(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let hex = if let Some(digits) = value.strip_prefix('#') {
        let ok = matches!(digits.len(), 3 | 6 | 8) && digits.chars().all(|c| c.is_ascii_hexdigit());
        ok.then(|| {
            if digits.len() == 3 {
                digits.chars().flat_map(|c| [c, c]).collect()
            } else {
                digits.to_string()
            }
        })?
    } else if let Some(inside) = value
        .strip_prefix("rgba(")
        .or_else(|| value.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let parts: Vec<&str> = inside
            .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
            .filter(|part| !part.is_empty())
            .collect();
        let channel = |part: &str| -> Option<u8> {
            match part.strip_suffix('%') {
                Some(share) => share
                    .parse::<f64>()
                    .ok()
                    .map(|share| (share * 2.55).round() as u8),
                None => part
                    .parse::<f64>()
                    .ok()
                    .map(|value| value.round().clamp(0.0, 255.0) as u8),
            }
        };
        let [red, green, blue, rest @ ..] = parts.as_slice() else {
            return None;
        };
        let mut hex = format!(
            "{:02x}{:02x}{:02x}",
            channel(red)?,
            channel(green)?,
            channel(blue)?
        );
        if let Some(alpha) = rest.first() {
            let alpha = match alpha.strip_suffix('%') {
                Some(share) => share.parse::<f64>().ok()? / 100.0,
                None => alpha.parse::<f64>().ok()?,
            };
            if alpha < 1.0 {
                hex.push_str(&format!(
                    "{:02x}",
                    (alpha.clamp(0.0, 1.0) * 255.0).round() as u8
                ));
            }
        }
        hex
    } else {
        match value.as_str() {
            "white" => "ffffff".to_string(),
            "black" => "000000".to_string(),
            "red" => "ff0000".to_string(),
            "green" => "008000".to_string(),
            "blue" => "0000ff".to_string(),
            "gray" | "grey" => "808080".to_string(),
            "transparent" => "00000000".to_string(),
            _ => return None,
        }
    };
    Some(format!("Color.hex(\"#{hex}\")"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_becomes_style_values() {
        let sheet = "/* site */\n.card { padding: 8px 16px; background: #fff; border-radius: .5rem;\n\
                     border: 1px solid rgb(200, 200, 200); display: grid; }\n\
                     .card:hover { box-shadow: 0 2px 12px rgba(0,0,0,.2) }\n\
                     @media (max-width: 600px) { .card { padding: 4px } }\n\
                     .other, .card p { color: red }";
        let looks = class_looks(
            &[("site.css".to_string(), sheet.to_string())],
            &["card".to_string()],
        );
        let look = &looks["card"];
        let (style, used) = look.style();
        assert_eq!(
            style,
            "Style(padding_y = 8, padding_x = 16, background = Color.hex(\"#ffffff\"), corner = 8, \
             border = Border(1, Color.hex(\"#c8c8c8\")), hover = Style(shadow = 2), \
             narrow = Style(padding = 4))"
        );
        assert_eq!(used, vec!["Color", "Border"]);
        assert_eq!(look.left_out, vec!["display: grid"]);
        assert_eq!(look.files, vec!["site.css"]);
    }
}
