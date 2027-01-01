//! Generated Destrier code, kept as `.dst` text with named gaps rather than
//! as strings inside the compiler (`src/web/admin/table.dst`).
//!
//! A file is cut into sections, each below a line `//// name`. In a section:
//!
//! - `$name` is a gap, `${name}` one that a letter follows (`${field}_from`);
//! - a gap alone on its line takes any number of lines, each indented as the
//!   gap is, or none at all: the line then goes away.
//!
//! What fills a gap is not looked at again, so a `$` in it stays as it is.

/// A file of sections.
#[derive(Clone, Copy)]
pub struct Template {
    /// Its name, for messages about it.
    pub name: &'static str,
    pub text: &'static str,
}

/// Gaps and what goes into them: `gaps![class, next = step + 1]`.
pub type Gap = (&'static str, String);

/// The gaps named, each filled by the variable of its name or by what
/// follows `=`.
#[macro_export]
macro_rules! gaps {
    ($($name:ident $(= $value:expr)?),* $(,)?) => {
        [$((stringify!($name), $crate::gaps!(@ $name $($value)?).to_string())),*]
    };
    (@ $name:ident) => { $name };
    (@ $name:ident $value:expr) => { $value };
}

impl Template {
    /// The names of its sections, in order.
    pub fn sections(&self) -> impl Iterator<Item = &'static str> {
        self.text
            .lines()
            .filter_map(|line| line.strip_prefix("//// "))
    }

    /// The text of a section, without the blank lines around it.
    fn section(&self, name: &str) -> &'static str {
        let head = format!("//// {name}\n");
        let Some(found) = self.text.find(&head) else {
            panic!("{} has no section `{name}`", self.name);
        };
        let text = &self.text[found + head.len()..];
        text[..text.find("\n//// ").unwrap_or(text.len())].trim_matches('\n')
    }

    /// A section with its gaps filled, ended by a line break. A gap is
    /// looked for in `gaps`, then in `common`.
    pub fn fill(&self, section: &str, common: &[Gap], gaps: &[Gap]) -> String {
        let value = |name: &str| -> &str {
            let found = gaps.iter().chain(common).find(|(gap, _)| *gap == name);
            match found {
                Some((_, value)) => value,
                None => panic!("nothing fills `${name}` of `{section}` in {}", self.name),
            }
        };
        let mut out = String::new();
        for line in self.section(section).lines() {
            let indent = &line[..line.len() - line.trim_start().len()];
            if let Some((name, "")) = line.trim().strip_prefix('$').map(split_name) {
                put_block(&mut out, indent, value(name));
                continue;
            }
            let mut rest = line;
            while let Some(at) = rest.find('$') {
                out.push_str(&rest[..at]);
                let (name, after) = split_name(&rest[at + 1..]);
                out.push_str(value(name));
                rest = after;
            }
            out.push_str(rest);
            out.push('\n');
        }
        out
    }
}

/// The name a gap starts with, after its `$`, and what follows the gap.
fn split_name(text: &str) -> (&str, &str) {
    if let Some((name, after)) = text.strip_prefix('{').and_then(|text| text.split_once('}')) {
        return (name, after);
    }
    let end = text
        .find(|letter: char| !letter.is_ascii_alphanumeric() && letter != '_')
        .unwrap_or(text.len());
    text.split_at(end)
}

/// Writes the lines of `text` below each other at `indent`; those indented
/// further than the first stay so.
fn put_block(out: &mut String, indent: &str, text: &str) {
    let first = text.len() - text.trim_start_matches(' ').len();
    for line in text.lines() {
        if !line.trim().is_empty() {
            out.push_str(indent);
            out.push_str(line.get(first..).unwrap_or_default());
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: Template = Template {
        name: "sample",
        text: "//// one\nfun $name() {\n    $body\n    ${name}_done(\"$name\", $price)\n}\n\n//// two\n$name\n",
    };

    #[test]
    fn gaps_are_filled() {
        assert_eq!(SAMPLE.sections().collect::<Vec<_>>(), ["one", "two"]);
        let name = "save";
        let filled = SAMPLE.fill(
            "one",
            &gaps![name, price = 1],
            &gaps![body = "if a {\n    $b\n}\n", price = 2],
        );
        assert_eq!(
            filled,
            "fun save() {\n    if a {\n        $b\n    }\n    save_done(\"save\", 2)\n}\n"
        );
        // A gap filled with nothing takes its line with it.
        let filled = SAMPLE.fill("one", &[], &gaps![name, price = 1, body = ""]);
        assert_eq!(filled, "fun save() {\n    save_done(\"save\", 1)\n}\n");
    }
}
