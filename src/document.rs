//! `dst docs`: writes the documentation of a project as a folder of pages, a
//! page for each module, from its public declarations and the comments right
//! above them. The program is not checked: signatures are shown as written.

use crate::source::shown_path;
use crate::stable::{HashMap, HashSet};
use crate::syntax::{Class, Field, Function, Item};
use std::path::{Path, PathBuf};

/// A module's page.
struct Module {
    /// `shop.prices`: what an import writes.
    name: String,
    /// The comment at the top of its file.
    about: String,
    declared: Vec<Declared>,
}

/// A public declaration, or a member of one.
struct Declared {
    /// `Order`, `Order.total`.
    name: String,
    /// `class`, `function`...
    kind: &'static str,
    /// The declaration as written, without the bodies.
    code: String,
    /// The comment above it.
    about: String,
    /// The fields with a comment of their own, `(name, comment)`.
    fields: Vec<(String, String)>,
    /// Methods and variants.
    members: Vec<Declared>,
}

/// Writes the pages of the `.dst` files of `path` (a file, or a folder and
/// those below it) in `output`. Gives how many modules have a page.
pub fn write(path: &Path, output: &Path) -> Result<usize, String> {
    let (folder, files) = if path.is_dir() {
        let mut files = Vec::new();
        crate::modules::project_files(path, 0, &mut files);
        files.sort();
        (path.to_path_buf(), files)
    } else if path.is_file() {
        let folder = path.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        (folder, vec![path.to_path_buf()])
    } else {
        return Err(format!("cannot find `{}`", shown_path(path)));
    };
    let mut modules = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file)
            .map_err(|error| format!("cannot read `{}`: {error}", shown_path(file)))?;
        let name: Vec<String> = file
            .strip_prefix(&folder)
            .unwrap_or(file)
            .with_extension("")
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        let module = module(name.join("."), &text)
            .ok_or_else(|| format!("`{}` does not parse: see `dst check`", shown_path(file)))?;
        if !module.declared.is_empty() {
            modules.push(module);
        }
    }
    if modules.is_empty() {
        return Ok(0);
    }
    let title = title(path);
    std::fs::create_dir_all(output)
        .map_err(|error| format!("cannot create `{}`: {error}", shown_path(output)))?;
    let links = Links::of(&modules);
    let mut pages = vec![("index.html".to_string(), index(&title, &modules))];
    for module in &modules {
        pages.push((page_name(&module.name), page(&title, module, &links)));
    }
    for (name, text) in pages {
        let file = output.join(name);
        std::fs::write(&file, text)
            .map_err(|error| format!("cannot write `{}`: {error}", shown_path(&file)))?;
    }
    Ok(modules.len())
}

/// The project's name: its `destrier.toml`'s, or its folder's.
fn title(path: &Path) -> String {
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let project = crate::packages::find_manifest(&full);
    let named = project.as_ref().and_then(|folder| {
        let text = std::fs::read_to_string(folder.join("destrier.toml")).ok()?;
        let manifest: toml_edit::DocumentMut = text.parse().ok()?;
        Some(manifest.get("package")?.get("name")?.as_str()?.to_string())
    });
    named.unwrap_or_else(|| {
        full.with_extension("")
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    })
}

// ----- Reading a file ----------------------------------------------------

fn module(name: String, text: &str) -> Option<Module> {
    let (program, problems) = crate::parser::parse_program_at(text, 0);
    if !problems.is_empty() {
        return None;
    }
    let reader = Reader {
        text,
        private: program
            .private
            .iter()
            .map(|name| name.span.start)
            .chain(program.private_members.iter().map(|one| one.name.start))
            .collect(),
    };
    let mut declared: Vec<Declared> = Vec::new();
    for item in &program.items {
        let (item, start) = match item {
            Item::Annotated(annotated) => (annotated.item.as_ref(), annotated.span.start),
            item => (item, item_start(item)),
        };
        if let Item::Annotated(_) = item {
            continue;
        }
        if text[start..].starts_with('@')
            && crate::web::annotations::MARKS.iter().any(|(mark, _)| {
                text[start + 1..]
                    .strip_prefix(mark)
                    .is_some_and(|rest| rest.starts_with(char::is_whitespace))
            })
        {
            // Tests are not for those who use the module.
            continue;
        }
        let mut one = match item {
            Item::Function(function) => {
                let Some((owner, method)) = function.name.name.split_once('.') else {
                    if reader.is_public(function.name.span.start) {
                        declared.push(reader.function(function, start, &function.name.name));
                    }
                    continue;
                };
                // A method of the enum before it.
                if let Some(owner) = declared.last_mut().filter(|one| one.name == owner) {
                    let name = format!("{owner}.{method}", owner = owner.name);
                    owner.members.push(reader.function(function, start, &name));
                }
                continue;
            }
            Item::Class(class) => {
                if let Some((owner, _)) = class.name.name.split_once('.') {
                    // A variant of the enum before it.
                    if let Some(owner) = declared.last_mut().filter(|one| one.name == owner) {
                        owner.members.push(reader.variant(class));
                    }
                    continue;
                }
                if !reader.is_public(class.name.span.start) {
                    continue;
                }
                reader.class(class, start)
            }
            Item::Enum(declaration) => {
                if !reader.is_public(declaration.name.span.start) {
                    continue;
                }
                reader.whole(&declaration.name.name, "enum", start, declaration.span.end)
            }
            Item::TypeDeclaration(declaration) => {
                if !reader.is_public(declaration.name.span.start) {
                    continue;
                }
                reader.whole(&declaration.name.name, "type", start, declaration.span.end)
            }
            Item::Database(database) => {
                if !reader.is_public(database.name.span.start) {
                    continue;
                }
                reader.whole(&database.name.name, "database", start, database.span.end)
            }
            Item::Table(table) => {
                if !reader.is_public(table.name.span.start) {
                    continue;
                }
                reader.whole(&table.name.name, "table", start, table.span.end)
            }
            _ => continue,
        };
        if one.kind == "enum" {
            // Its variants have their own places below.
            one.code = one
                .code
                .split_once('{')
                .map_or(one.code.clone(), |(head, _)| head.trim_end().to_string());
        }
        declared.push(one);
    }
    Some(Module {
        name,
        about: reader.top(),
        declared,
    })
}

fn item_start(item: &Item) -> usize {
    match item {
        Item::Function(function) => function.span.start,
        Item::Class(class) => class.span.start,
        Item::Enum(declaration) => declaration.span.start,
        Item::TypeDeclaration(declaration) => declaration.span.start,
        Item::Database(database) => database.span.start,
        Item::Table(table) => table.span.start,
        _ => 0,
    }
}

struct Reader<'a> {
    text: &'a str,
    /// Where the names declared `private` are.
    private: HashSet<usize>,
}

impl Reader<'_> {
    fn is_public(&self, name: usize) -> bool {
        !self.private.contains(&name)
    }

    fn whole(&self, name: &str, kind: &'static str, start: usize, end: usize) -> Declared {
        Declared {
            name: name.to_string(),
            kind,
            code: self.code(start, end),
            about: self.above(start),
            fields: Vec::new(),
            members: Vec::new(),
        }
    }

    fn function(&self, function: &Function, start: usize, name: &str) -> Declared {
        self.whole(name, "function", start, function.body.span.start)
    }

    fn class(&self, class: &Class, start: usize) -> Declared {
        let mut one = self.whole(&class.name.name, "class", start, class.span.end);
        let head = self.text[start..class.span.end]
            .split('{')
            .next()
            .unwrap_or("")
            .trim_end();
        one.code = head.to_string();
        let fields = self.fields(&class.fields);
        if !fields.is_empty() {
            one.code.push_str(" {\n");
            for field in &fields {
                one.code
                    .push_str(&format!("    {}\n", self.field_code(field)));
            }
            one.code.push('}');
        }
        one.fields = self.comments(&fields);
        for method in &class.methods {
            if self.is_public(method.name.span.start) {
                let name = format!("{}.{}", class.name.name, method.name.name);
                one.members
                    .push(self.function(method, method.span.start, &name));
            }
        }
        one
    }

    /// A variant, as an app writes it: `Shape.Circle { radius: Float }`.
    fn variant(&self, class: &Class) -> Declared {
        let fields = self.fields(&class.fields);
        let codes: Vec<String> = fields.iter().map(|field| self.field_code(field)).collect();
        let held = if codes.is_empty() {
            String::new()
        } else {
            format!(" {{ {} }}", codes.join(", "))
        };
        Declared {
            name: class.name.name.clone(),
            kind: "variant",
            code: format!("{}{held}", class.name.name),
            about: self.above(class.name.span.start),
            fields: self.comments(&fields),
            members: Vec::new(),
        }
    }

    fn fields<'f>(&self, fields: &'f [Field]) -> Vec<&'f Field> {
        fields
            .iter()
            .filter(|field| self.is_public(field.name.span.start))
            .collect()
    }

    fn field_code(&self, field: &Field) -> String {
        let end = field
            .default
            .as_ref()
            .map_or(field.type_expression.span.end, |default| default.span.end);
        let exposed = if field.exposed { "expose " } else { "" };
        format!("{exposed}{}", self.code(field.name.span.start, end))
    }

    fn comments(&self, fields: &[&Field]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|field| (field.name.name.clone(), self.above(field.name.span.start)))
            .filter(|(_, about)| !about.is_empty())
            .collect()
    }

    /// The text from `start` to `end`, its lines moved left by as much as
    /// its first line is.
    fn code(&self, start: usize, end: usize) -> String {
        let line = self.text[..start].rfind('\n').map_or(0, |at| at + 1);
        let indent = self.text[line..start]
            .chars()
            .take_while(|next| next.is_whitespace())
            .count();
        let mut lines = self.text[start..end].trim_end().lines();
        let mut code = lines.next().unwrap_or("").to_string();
        for line in lines {
            let blank = line.len() - line.trim_start().len();
            code.push('\n');
            code.push_str(&line[blank.min(indent)..]);
        }
        code
    }

    /// The comment on the lines right above the one `place` is on.
    fn above(&self, place: usize) -> String {
        let line = self.text[..place].rfind('\n').map_or(0, |at| at + 1);
        let mut lines: Vec<&str> = self.text[..line]
            .lines()
            .rev()
            .map_while(|line| line.trim_start().strip_prefix("//"))
            .collect();
        lines.reverse();
        comment(&lines)
    }

    /// The comment at the top of the file, when a blank line follows it.
    fn top(&self) -> String {
        let lines: Vec<&str> = self
            .text
            .lines()
            .map_while(|line| line.strip_prefix("//"))
            .collect();
        match self.text.lines().nth(lines.len()) {
            Some(next) if !next.trim().is_empty() => String::new(),
            _ => comment(&lines),
        }
    }
}

/// A comment's text, without the lines drawn between a file's parts.
fn comment(lines: &[&str]) -> String {
    lines
        .iter()
        .filter(|line| !line.trim_start().starts_with("---"))
        .map(|line| line.strip_prefix(' ').unwrap_or(line).trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_string()
}

// ----- Writing the pages -------------------------------------------------

/// Where each public type of the project is described.
struct Links {
    types: HashMap<String, Vec<String>>,
}

impl Links {
    fn of(modules: &[Module]) -> Links {
        let mut types: HashMap<String, Vec<String>> = HashMap::default();
        for module in modules {
            for one in module.declared.iter().filter(|one| one.kind != "function") {
                types
                    .entry(one.name.clone())
                    .or_default()
                    .push(module.name.clone());
            }
        }
        Links { types }
    }

    /// Code as HTML, the project's types in it linked to where they are
    /// described: in the same module, or the only one that has the name.
    fn code(&self, code: &str, module: &str) -> String {
        let mut html = String::new();
        let mut rest = code;
        while !rest.is_empty() {
            let is_word = |next: char| next.is_alphanumeric() || next == '_';
            let word = rest.find(|next| !is_word(next)).unwrap_or(rest.len());
            if word == 0 {
                let other = rest.find(is_word).unwrap_or(rest.len());
                html.push_str(&escape(&rest[..other]));
                rest = &rest[other..];
                continue;
            }
            let name = &rest[..word];
            let owners = self.types.get(name).map_or(&[][..], Vec::as_slice);
            let owner = owners
                .iter()
                .find(|owner| *owner == module)
                .or(match owners {
                    [only] => Some(only),
                    _ => None,
                });
            match owner {
                Some(owner) => html.push_str(&format!(
                    "<a href=\"{}#{name}\">{name}</a>",
                    page_name(owner)
                )),
                None => html.push_str(&escape(name)),
            }
            rest = &rest[word..];
        }
        html
    }
}

/// The file of a module's page. No module is called `index`'s page: a module
/// of that name gets another file.
fn page_name(module: &str) -> String {
    if module == "index" {
        "index_.html".to_string()
    } else {
        format!("{module}.html")
    }
}

const STYLE: &str = "\
:root { color-scheme: light dark; --line: #8884; --quiet: #777; --code: #8881; }
body { font: 16px/1.55 system-ui, sans-serif; margin: 2rem auto; max-width: 50rem; padding: 0 1rem; }
a { color: #2d6cdf; text-decoration: none; }
a:hover { text-decoration: underline; }
@media (prefers-color-scheme: dark) { a { color: #7aa7ff; } }
code, pre { font: 14px/1.5 ui-monospace, monospace; }
pre { background: var(--code); border-radius: 6px; overflow-x: auto; padding: .7rem .9rem; }
p code, li code, td code { background: var(--code); border-radius: 4px; padding: .1rem .3rem; }
h2 { border-top: 1px solid var(--line); font-size: 1.2rem; margin-top: 2rem; padding-top: 1.2rem; }
h3 { font-size: 1rem; margin-bottom: .4rem; }
section section { margin-left: 1.2rem; }
.kind { color: var(--quiet); font-weight: normal; }
dt { font-family: ui-monospace, monospace; font-size: 14px; }
dd { margin: 0 0 .5rem 1.2rem; }
dd p { margin: 0; }
input { font: inherit; padding: .4rem .6rem; width: 100%; box-sizing: border-box; }
li { margin: .15rem 0; }
[hidden] { display: none; }
";

fn frame(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}</title>\n<style>\n{STYLE}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
        escape(title)
    )
}

fn index(title: &str, modules: &[Module]) -> String {
    let mut body = format!("<h1>{}</h1>\n", escape(title));
    body.push_str(
        "<input type=\"search\" placeholder=\"Search\" aria-label=\"Search\" id=\"search\">\n",
    );
    for module in modules {
        let file = page_name(&module.name);
        body.push_str(&format!(
            "<section>\n<h2><a href=\"{file}\">{}</a></h2>\n",
            escape(&module.name)
        ));
        body.push_str(&paragraphs(first_paragraph(&module.about)));
        body.push_str("<ul>\n");
        for one in &module.declared {
            let about = first_sentence(&one.about);
            let about = if about.is_empty() {
                String::new()
            } else {
                format!(": {}", inline(&about))
            };
            body.push_str(&format!(
                "<li><a href=\"{file}#{0}\"><code>{0}</code></a>{about}</li>\n",
                escape(&one.name)
            ));
        }
        body.push_str("</ul>\n</section>\n");
    }
    body.push_str(
        "<script>\nconst search = document.getElementById(\"search\");\n\
         search.addEventListener(\"input\", () => {\n\
         \x20   const words = search.value.toLowerCase();\n\
         \x20   for (const section of document.querySelectorAll(\"section\")) {\n\
         \x20       let any = section.querySelector(\"h2\").textContent.toLowerCase().includes(words);\n\
         \x20       const whole = any;\n\
         \x20       for (const line of section.querySelectorAll(\"li\")) {\n\
         \x20           const shown = whole || line.textContent.toLowerCase().includes(words);\n\
         \x20           line.hidden = !shown;\n\
         \x20           any = any || shown;\n\
         \x20       }\n\
         \x20       section.hidden = !any;\n\
         \x20   }\n\
         });\n</script>\n",
    );
    frame(title, &body)
}

fn page(title: &str, module: &Module, links: &Links) -> String {
    let name = escape(&module.name);
    let mut body = format!(
        "<p><a href=\"index.html\">{}</a></p>\n<h1>{name}</h1>\n",
        escape(title)
    );
    body.push_str(&paragraphs(&module.about));
    let example = module
        .declared
        .iter()
        .find(|one| !matches!(one.kind, "table"));
    if let Some(one) = example {
        body.push_str(&format!(
            "<pre>from {name} import {}</pre>\n",
            escape(&one.name)
        ));
    }
    for one in &module.declared {
        describe(one, 2, module, links, &mut body);
    }
    frame(&format!("{} - {title}", module.name), &body)
}

fn describe(one: &Declared, level: usize, module: &Module, links: &Links, body: &mut String) {
    let name = escape(&one.name);
    body.push_str(&format!(
        "<section id=\"{name}\">\n<h{level}><a href=\"#{name}\">{name}</a> \
         <span class=\"kind\">{}</span></h{level}>\n<pre>{}</pre>\n",
        one.kind,
        links.code(&one.code, &module.name)
    ));
    body.push_str(&paragraphs(&one.about));
    if !one.fields.is_empty() {
        body.push_str("<dl>\n");
        for (field, about) in &one.fields {
            body.push_str(&format!(
                "<dt>{}</dt>\n<dd>{}</dd>\n",
                escape(field),
                paragraphs(about).trim_end()
            ));
        }
        body.push_str("</dl>\n");
    }
    for member in &one.members {
        describe(member, 3, module, links, body);
    }
    body.push_str("</section>\n");
}

fn first_paragraph(text: &str) -> &str {
    text.split("\n\n").next().unwrap_or("")
}

fn first_sentence(text: &str) -> String {
    let joined = first_paragraph(text).replace('\n', " ");
    match joined.find(". ") {
        Some(end) => joined[..=end].to_string(),
        None => joined,
    }
}

/// A comment as HTML: paragraphs, lists of lines starting with `- `, and
/// code, indented by four spaces.
fn paragraphs(text: &str) -> String {
    let mut html = String::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(code) = line.strip_prefix("    ") {
            let mut block = vec![code.to_string()];
            while let Some(next) =
                lines.next_if(|next| next.starts_with("    ") || next.trim().is_empty())
            {
                block.push(next.strip_prefix("    ").unwrap_or("").to_string());
            }
            html.push_str(&format!(
                "<pre>{}</pre>\n",
                escape(block.join("\n").trim_end())
            ));
            continue;
        }
        let is_item = |line: &str| line.starts_with("- ");
        let ends = |next: &str| next.trim().is_empty() || is_item(next) || next.starts_with("    ");
        if is_item(line) {
            html.push_str("<ul>\n");
            let mut item = Some(line);
            while let Some(first) = item {
                let mut whole = first[2..].to_string();
                while let Some(next) =
                    lines.next_if(|next| next.starts_with("  ") && !next.trim().is_empty())
                {
                    whole.push(' ');
                    whole.push_str(next.trim());
                }
                html.push_str(&format!("<li>{}</li>\n", inline(&whole)));
                item = lines.next_if(|next| is_item(next));
            }
            html.push_str("</ul>\n");
            continue;
        }
        let mut whole = line.trim().to_string();
        while let Some(next) = lines.next_if(|next| !ends(next)) {
            whole.push(' ');
            whole.push_str(next.trim());
        }
        html.push_str(&format!("<p>{}</p>\n", inline(&whole)));
    }
    html
}

/// Text with `code` and `https://` links in it.
fn inline(text: &str) -> String {
    let mut html = String::new();
    for (index, part) in text.split('`').enumerate() {
        if index % 2 == 1 {
            html.push_str(&format!("<code>{}</code>", escape(part)));
            continue;
        }
        for (index, word) in part.split(' ').enumerate() {
            if index > 0 {
                html.push(' ');
            }
            let link = word.trim_end_matches(['.', ',', ')', ':', ';']);
            if link.starts_with("https://") || link.starts_with("http://") {
                let after = escape(&word[link.len()..]);
                let link = escape(link);
                html.push_str(&format!("<a href=\"{link}\">{link}</a>{after}"));
            } else {
                html.push_str(&escape(word));
            }
        }
    }
    html
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "\
// Prices and orders.
//
//     from shop import Order

// What a customer buys.
class Order {
    // In cents.
    total: Int
    private secret: Int = 0
    notes: List<String> = []

    // With a discount of `percent`.
    fun less(percent: Int) -> Order {
        Order(self.total)
    }

    private fun hidden() -> Int {
        self.secret
    }
}

// Why an order was refused.
enum Refused {
    // Not enough on the account.
    Short { by: Int }
    Closed

    fun to_string() -> String {
        \"refused\"
    }
}

// Pays for `order`:
// - at once,
// - or never. See https://example.com/pay.
fun pay(
    order: Order,
) -> Int ! Refused {
    order.total
}

private fun quiet() -> Int {
    1
}

@test
fun pays() {
    expect(true)
}
";

    #[test]
    fn a_page_describes_what_is_public() {
        let module = module("shop".to_string(), FILE).unwrap();
        assert_eq!(
            module.about,
            "Prices and orders.\n\n    from shop import Order"
        );
        let names: Vec<&str> = module
            .declared
            .iter()
            .map(|one| one.name.as_str())
            .collect();
        assert_eq!(names, ["Order", "Refused", "pay"]);
        assert_eq!(
            module.declared[0].code,
            "class Order {\n    total: Int\n    notes: List<String> = []\n}"
        );
        assert_eq!(module.declared[0].members.len(), 1);
        assert_eq!(
            module.declared[1].members[0].code,
            "Refused.Short { by: Int }"
        );
        assert_eq!(
            module.declared[1].members[0].about,
            "Not enough on the account."
        );
        let links = Links::of(std::slice::from_ref(&module));
        let page = page("shop", &module, &links);
        for part in [
            "<pre>fun pay(\n    order: <a href=\"shop.html#Order\">Order</a>,\n) -&gt; Int ! ",
            "<li>or never. See <a href=\"https://example.com/pay\">https://example.com/pay</a>.</li>",
            "<dt>total</dt>\n<dd><p>In cents.</p></dd>",
            "<pre>from shop import Order</pre>",
            "<section id=\"Refused.to_string\">",
        ] {
            assert!(page.contains(part), "{part}\nin\n{page}");
        }
        assert!(
            !page.contains("secret") && !page.contains("hidden("),
            "{page}"
        );
    }
}
