//! `parse_arguments<Options>(arguments())` of the `cli` module: a class
//! filled from the command line.
//!
//! The class is known here, before checking, so each class gets a reading
//! function written from its fields, which turns the arguments into the
//! class's JSON and parses it:
//!
//! ```text
//! fun cli#read1(arguments: List<String>) -> Options ! cli.ArgumentError {
//!     options = cli.argument_options(["key:string::::o:", "tempo:int::::o:"], ["C", "120"], ["The key.", ""], ["", ""])
//!     cli.arguments_read(json.parse<Options>(cli.arguments_json(arguments, options)!), options)
//! }
//! ```
//!
//! and the call becomes `cli#read1(arguments())`. A field's default written
//! `option(120, short = "t")` is read here, and becomes `120`.

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::tree::type_text;
use crate::variants::shown_name;
use crate::web::visit::{self, Visitor};
use std::fmt::Write;

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<cli>";

const CALLED: &str = "cli.parse_arguments";
const OPTION: &str = "cli.option";

/// The short name a field chose with `option(..., short = "o")`: the letter
/// and where, or `-` for none.
type Shorts = HashMap<(String, String), (String, Span)>;

/// The headings that fields start in the help, `option(..., heading = "Details")`.
type Headings = HashMap<(String, String), String>;

/// The options that a field's may be given with,
/// `option(..., only_with = ["output"])`: each name, with where.
type Companions = HashMap<(String, String), Vec<(String, Span)>>;

/// What `option(...)` says of the fields besides their defaults.
#[derive(Default)]
struct Settings {
    shorts: Shorts,
    headings: Headings,
    companions: Companions,
}

/// Takes `option(...)` off the defaults of every class's fields, leaving the
/// value it holds: `none` for an optional field without one, and no default
/// for another.
fn take_options(program: &mut Program, diagnostics: &mut Vec<Diagnostic>) -> Settings {
    let Settings {
        mut shorts,
        mut headings,
        mut companions,
    } = Settings::default();
    for item in &mut program.items {
        let Item::Class(class) = item else {
            continue;
        };
        for field in &mut class.fields {
            let Some(default) = &mut field.default else {
                continue;
            };
            let ExpressionKind::Call { callee, arguments } = &mut default.kind else {
                continue;
            };
            if !matches!(&callee.kind, ExpressionKind::Name(name) if name == OPTION) {
                continue;
            }
            let mut value = None;
            let mut short = None;
            let mut heading = None;
            let mut only_with = None;
            for (index, argument) in std::mem::take(arguments).into_iter().enumerate() {
                match argument.name.as_ref().map(|name| name.name.as_str()) {
                    Some("default") => value = Some(argument.value),
                    Some("short") => short = Some(argument.value),
                    Some("heading") => heading = Some(argument.value),
                    Some("only_with") => only_with = Some(argument.value),
                    None if index == 0 => value = Some(argument.value),
                    None if index == 1 => short = Some(argument.value),
                    None if index == 2 => heading = Some(argument.value),
                    None if index == 3 => only_with = Some(argument.value),
                    _ => diagnostics.push(
                        Diagnostic::error(
                            "`option` takes a default, `short`, `heading` and `only_with`",
                            argument.value.span,
                        )
                        .with_label("not one of them")
                        .with_help("write `option(none, short = \"o\")`"),
                    ),
                }
            }
            if let Some(short) = short {
                match letter(&short) {
                    Some(letter) => {
                        shorts.insert(
                            (class.name.name.clone(), field.name.name.clone()),
                            (letter, short.span),
                        );
                    }
                    None => diagnostics.push(
                        Diagnostic::error("a short name is one letter or digit", short.span)
                            .with_label("not a short name")
                            .with_help(
                                "write it as text, `short = \"o\"`; `short = \"\"` gives the \
                                 option none, and `h` is always the help",
                            ),
                    ),
                }
            }
            if let Some(heading) = heading {
                match plain_text(&heading) {
                    Some(text) => {
                        headings.insert(
                            (class.name.name.clone(), field.name.name.clone()),
                            text.trim().to_string(),
                        );
                    }
                    None => diagnostics.push(
                        Diagnostic::error("a heading is written as plain text", heading.span)
                            .with_label("not known while compiling")
                            .with_help("write it as text, `heading = \"Details\"`"),
                    ),
                }
            }
            if let Some(only_with) = only_with {
                let names = match &only_with.kind {
                    ExpressionKind::List(items) => items
                        .iter()
                        .map(|item| Some((plain_text(item)?.to_string(), item.span)))
                        .collect::<Option<Vec<_>>>(),
                    _ => None,
                };
                match names {
                    Some(names) => {
                        companions
                            .insert((class.name.name.clone(), field.name.name.clone()), names);
                    }
                    None => diagnostics.push(
                        Diagnostic::error(
                            "`only_with` is a list of fields, written as plain text",
                            only_with.span,
                        )
                        .with_label("not known while compiling")
                        .with_help("name the fields, `only_with = [\"output\", \"verbose\"]`"),
                    ),
                }
            }
            let span = default.span;
            let optional = matches!(field.type_expression.kind, TypeKind::Optional(_));
            field.default = value.or_else(|| {
                optional.then_some(Expression {
                    kind: ExpressionKind::None,
                    span,
                })
            });
        }
    }
    Settings {
        shorts,
        headings,
        companions,
    }
}

/// A text written without anything filled in.
fn plain_text(expression: &Expression) -> Option<&str> {
    let ExpressionKind::String(parts) = &expression.kind else {
        return None;
    };
    match parts.as_slice() {
        [] => Some(""),
        [StringPart::Text(text)] => Some(text),
        _ => None,
    }
}

/// The letter a `short = "o"` gives, `-` for an empty text.
fn letter(expression: &Expression) -> Option<String> {
    let text = plain_text(expression)?;
    let mut characters = text.chars();
    match (characters.next(), characters.next()) {
        (None, _) => Some("-".to_string()),
        (Some(only), None) if only.is_ascii_alphanumeric() && only != 'h' => Some(only.to_string()),
        _ => None,
    }
}

/// Rewrites each `parse_arguments<T>(...)` call of the program.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let mut problems = Vec::new();
    let settings = take_options(program, &mut problems);
    if !problems.is_empty() {
        return problems;
    }
    let mut classes: HashMap<String, Class> = HashMap::default();
    for item in &program.items {
        if let Item::Class(class) = item {
            classes.insert(class.name.name.clone(), class.clone());
        }
    }
    // Enums whose variants carry nothing: an argument names a variant.
    let mut plain_enums: HashMap<String, Vec<String>> = HashMap::default();
    for item in &program.items {
        if let Item::Enum(declaration) = item {
            let plain = declaration.variants.iter().all(|variant| {
                classes
                    .get(&format!("{}.{}", declaration.name.name, variant.name))
                    .is_some_and(|class| class.fields.is_empty())
            });
            if plain && declaration.type_parameters.is_empty() {
                plain_enums.insert(
                    declaration.name.name.clone(),
                    declaration
                        .variants
                        .iter()
                        .map(|variant| variant.name.clone())
                        .collect(),
                );
            }
        }
    }
    let named_enums = plain_enums
        .keys()
        .filter(|name| crate::variants::names_itself(program, name))
        .cloned()
        .collect();
    let mut rewriter = Rewriter {
        classes,
        plain_enums,
        named_enums,
        settings,
        sources,
        readers: HashMap::default(),
        names: HashMap::default(),
        source: String::new(),
        count: 0,
        diagnostics: Vec::new(),
    };
    for item in &mut program.items {
        visit::walk_item(&mut rewriter, item);
    }
    let mut diagnostics = std::mem::take(&mut rewriter.diagnostics);
    let Rewriter {
        readers,
        names: placeholders,
        source,
        ..
    } = rewriter;
    if !diagnostics.is_empty() || source.is_empty() {
        return diagnostics;
    }
    let base = sources.end() + 1;
    let (mut generated, errors) = parser::parse_program_at(&source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, source).at(base));
    if !errors.is_empty() {
        diagnostics.extend(errors);
        return diagnostics;
    }
    let mut names: HashMap<String, String> = readers
        .values()
        .map(|full| (placeholder(full), full.clone()))
        .collect();
    names.extend(placeholders);
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
    program.items.extend(generated.items);
    diagnostics
}

/// How a reading function is named in the generated text, before it is
/// renamed to its full name (which the parser would not take).
fn placeholder(full: &str) -> String {
    full.replace('#', "Reader")
}

/// One option of a class, or of a class it holds.
struct Gathered {
    field: String,
    span: Span,
    /// The kind of its value and an enum's variants, `enum:Major=major|Minor=minor`.
    kind: String,
    flags: String,
    /// The enum when it names its variants itself, and its variants.
    named: Option<(String, Vec<String>)>,
    short: Option<(String, Span)>,
    /// The fields that lead to its class, from the outside.
    groups: Vec<String>,
    only_with: Option<Vec<(String, Span)>>,
    preset: String,
    about: String,
    heading: String,
}

struct Rewriter<'a> {
    classes: HashMap<String, Class>,
    /// Enum -> its variants' names.
    plain_enums: HashMap<String, Vec<String>>,
    /// Those with a `name() -> String` of their own, which says how each
    /// variant is written and shown.
    named_enums: HashSet<String>,
    settings: Settings,
    sources: &'a SourceMap,
    /// Reading function by class.
    readers: HashMap<String, String>,
    /// Placeholder -> full name, for the generated text.
    names: HashMap<String, String>,
    source: String,
    count: usize,
    diagnostics: Vec<Diagnostic>,
}

/// Text as it is written inside a Destrier string literal.
fn literal(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('{', "\\{");
    format!("\"{escaped}\"")
}

impl Rewriter<'_> {
    /// The comment lines right above a field: what the help says of it.
    fn about(&self, field: &Field) -> String {
        let file = self.sources.file(field.name.span.start);
        let mut line = file.line_index(field.name.span.start);
        let mut lines = Vec::new();
        while line > 0 {
            line -= 1;
            let Some(comment) = file.line_text(line).trim().strip_prefix("//") else {
                break;
            };
            lines.push(comment.trim_start_matches('/').trim().to_string());
        }
        lines.reverse();
        lines.join(" ").trim().to_string()
    }

    /// The default of a field as the help shows it, when it is a plain
    /// number, text, `true`, `false` or an enum's variant.
    fn preset(&self, field: &Field, is_enum: bool) -> String {
        let Some(default) = &field.default else {
            return String::new();
        };
        let file = self.sources.file(default.span.start);
        // `none` says nothing to whoever runs the program: the option is
        // left out like any other.
        if default.kind == ExpressionKind::None {
            return String::new();
        }
        let written = file.slice(default.span).trim();
        let inner = written
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or(written);
        let plain = !inner.is_empty()
            && inner.chars().all(|character| {
                character.is_alphanumeric() || matches!(character, '_' | '.' | '-' | ' ' | '/')
            });
        if !plain {
            return String::new();
        }
        if is_enum {
            return shown_name(inner.rsplit('.').next().unwrap_or(inner));
        }
        inner.to_string()
    }

    /// The options of a class as the lists `cli.argument_options` takes.
    fn options(&mut self, class: &str, span: Span) -> Option<String> {
        let mut options = Vec::new();
        self.gather(
            class,
            span,
            &mut Vec::new(),
            &mut vec![class.to_string()],
            &mut options,
        )?;
        let mut chosen: HashMap<String, Span> = HashMap::default();
        let mut taken: HashMap<String, Span> = HashMap::default();
        for option in &options {
            if let Some((short, span)) = &option.short
                && short != "-"
                && let Some(before) = chosen.insert(short.clone(), *span)
            {
                self.diagnostics.push(
                    Diagnostic::error(format!("two options are named `-{short}`"), *span)
                        .with_label("already taken")
                        .with_related(before, "by this field"),
                );
                return None;
            }
            if let Some(before) = taken.insert(option.field.clone(), option.span) {
                let title = if option.field == "arguments" {
                    "two fields take the arguments that are not options".to_string()
                } else {
                    format!(
                        "two options are named `--{}`",
                        option.field.replace('_', "-")
                    )
                };
                self.diagnostics.push(
                    Diagnostic::error(title, option.span)
                        .with_label("already taken")
                        .with_related(before, "by this field")
                        .with_help("the fields of a class of options kept in another are options at the same level: rename one of the two"),
                );
                return None;
            }
        }
        let mut kinds = Vec::new();
        for option in &options {
            // What it goes with, by field: a class of options stands for
            // all of its own.
            let mut only = String::new();
            if let Some(names) = &option.only_with {
                only.push('+');
                let mut fields: Vec<&str> = Vec::new();
                for (name, span) in names {
                    let named: Vec<&str> = options
                        .iter()
                        .filter(|other| other.field == *name || other.groups.contains(name))
                        .map(|other| other.field.as_str())
                        .collect();
                    if named.is_empty() {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!("no option comes from a field `{name}`"),
                                *span,
                            )
                            .with_label("not a field of the options")
                            .with_help(
                                "`only_with` takes the names of fields, as the class writes them",
                            ),
                        );
                        return None;
                    }
                    fields.extend(named);
                }
                only.push_str(&fields.join(","));
            }
            kinds.push(literal(&format!(
                "{}:{}:{}:{}:{}:{only}",
                option.field,
                option.kind,
                option.short.as_ref().map_or("", |(short, _)| short),
                option.groups.join("."),
                option.flags,
            )));
        }
        // The names an enum gives its variants are known once it runs.
        let mut names = Vec::new();
        let mut presets = Vec::new();
        for option in &options {
            let Some((full, variants)) = &option.named else {
                names.push("[]".to_string());
                presets.push(literal(&option.preset));
                continue;
            };
            let place = format!("CliEnum{}", self.names.len());
            self.names.insert(place.clone(), full.clone());
            let shown = |variant: &String| format!("{place}.{variant}.name()");
            let all: Vec<String> = variants.iter().map(shown).collect();
            names.push(format!("[{}]", all.join(", ")));
            presets.push(
                variants
                    .iter()
                    .find(|variant| shown_name(variant) == option.preset)
                    .map_or_else(|| literal(""), shown),
            );
        }
        let texts = |text: fn(&Gathered) -> &str| {
            let texts: Vec<String> = options.iter().map(|option| literal(text(option))).collect();
            texts.join(", ")
        };
        Some(format!(
            "[{}], [{}], [{}], [{}]{}",
            kinds.join(", "),
            presets.join(", "),
            texts(|option| &option.about),
            texts(|option| &option.heading),
            if options.iter().any(|option| option.named.is_some()) {
                format!(", [{}]", names.join(", "))
            } else {
                String::new()
            },
        ))
    }

    /// Adds the options of a class to `options`, with those of the classes
    /// its fields hold: `groups` are the fields that lead to it, `inside`
    /// the classes around it.
    fn gather(
        &mut self,
        class: &str,
        span: Span,
        groups: &mut Vec<String>,
        inside: &mut Vec<String>,
        options: &mut Vec<Gathered>,
    ) -> Option<()> {
        let declaration = self.classes.get(class)?.clone();
        for field in declaration
            .fields
            .iter()
            .filter(|field| !field.name.name.contains('#'))
        {
            let place = (class.to_string(), field.name.name.clone());
            let heading = self.settings.headings.get(&place).cloned();
            let (inner, optional) = match &field.type_expression.kind {
                TypeKind::Optional(inner) => (type_text(inner), true),
                _ => (type_text(&field.type_expression), false),
            };
            let positional = field.name.name == "arguments";
            if !optional && !positional && self.is_group(&inner) {
                self.group(class, field, &inner, span, inside)?;
                let first = options.len();
                groups.push(field.name.name.clone());
                inside.push(inner.clone());
                self.gather(&inner, span, groups, inside, options)?;
                inside.pop();
                groups.pop();
                // The heading of a class of options is above its first one.
                if let Some(heading) = heading
                    && let Some(option) = options.get_mut(first)
                    && option.heading.is_empty()
                {
                    option.heading = heading;
                }
                continue;
            }
            let element = inner
                .strip_prefix("List<")
                .and_then(|rest| rest.strip_suffix('>'));
            let kind_of = |name: &str| match name {
                "String" => Some(("string", String::new())),
                "Int" => Some(("int", String::new())),
                "Float" => Some(("float", String::new())),
                _ => self.plain_enums.get(name).map(|variants| {
                    let variants: Vec<String> = variants
                        .iter()
                        .map(|variant| format!("{variant}={}", shown_name(variant)))
                        .collect();
                    ("enum", variants.join("|"))
                }),
            };
            let found = match (inner.as_str(), element) {
                _ if positional => {
                    (inner == "List<String>" && !optional).then(|| ("string", String::new(), true))
                }
                ("Bool", _) => Some(("bool", String::new(), false)),
                (_, Some(element)) => {
                    kind_of(element).map(|(kind, variants)| (kind, variants, true))
                }
                (name, None) => kind_of(name).map(|(kind, variants)| (kind, variants, false)),
            };
            let Some((kind, variants, many)) = found else {
                let (label, help) = if positional {
                    (
                        "not `List<String>`",
                        "the field `arguments` takes the arguments that are not options: \
                         declare it as `arguments: List<String>`",
                    )
                } else if optional && self.is_group(&inner) {
                    (
                        "a class of options is always there",
                        "declare it without the `?`: its own fields may be left out, each with \
                         a default or a `?`",
                    )
                } else {
                    (
                        "not an option's value",
                        "an option gives text, an `Int`, a `Float`, a `Bool`, an enum without \
                         fields, or a list of them (not of `Bool`); a class of such fields \
                         gives an option for each",
                    )
                };
                self.diagnostics.push(
                    Diagnostic::error(
                        format!("the arguments cannot fill the field `{}`", field.name.name),
                        field.type_expression.span,
                    )
                    .with_label(label)
                    .with_related(span, "read from the arguments here")
                    .with_help(help),
                );
                return None;
            };
            let may_be_left_out = optional || field.default.is_some();
            // A flag's default goes without saying.
            let preset = if kind == "bool" {
                String::new()
            } else {
                self.preset(field, kind == "enum")
            };
            options.push(Gathered {
                field: field.name.name.clone(),
                span: field.name.span,
                kind: format!("{kind}:{variants}"),
                named: self
                    .named_enums
                    .get(element.unwrap_or(&inner))
                    .map(|name| (name.clone(), self.plain_enums[name].clone())),
                flags: format!(
                    "{}{}",
                    if many { "m" } else { "" },
                    if may_be_left_out { "o" } else { "" }
                ),
                short: self.settings.shorts.get(&place).cloned(),
                groups: groups.clone(),
                only_with: self.settings.companions.get(&place).cloned(),
                preset,
                about: self.about(field),
                heading: heading.unwrap_or_default(),
            });
        }
        Some(())
    }

    /// Whether a type is a class whose fields are options of their own.
    fn is_group(&self, name: &str) -> bool {
        !crate::json::is_time_text(name)
            && self
                .classes
                .get(name)
                .is_some_and(|class| class.type_parameters.is_empty() && !class.fields.is_empty())
    }

    /// Reports what a field holding a class of options cannot have.
    fn group(
        &mut self,
        class: &str,
        field: &Field,
        inner: &str,
        span: Span,
        inside: &[String],
    ) -> Option<()> {
        let place = (class.to_string(), field.name.name.clone());
        let shown = inner.rsplit('.').next().unwrap_or(inner);
        let problem = if inside.iter().any(|around| around == inner) {
            Some((
                format!("the options of `{shown}` never end"),
                field.type_expression.span,
                format!("`{shown}` holds itself"),
                "a class of options cannot be a field of itself",
            ))
        } else if let Some((_, short)) = self.settings.shorts.get(&place) {
            Some((
                "a class of options has no short name".to_string(),
                *short,
                format!("`{}` is not an option itself", field.name.name),
                "give the short names in the class, to its fields",
            ))
        } else if self.settings.companions.contains_key(&place) {
            Some((
                "`only_with` is for an option, not for a class of them".to_string(),
                field.name.span,
                format!("`{}` is not an option itself", field.name.name),
                "write `only_with` in the class, on the fields it is about",
            ))
        } else if let Some(default) = &field.default
            && !matches!(&default.kind, ExpressionKind::Call { callee, arguments }
                if arguments.is_empty()
                    && matches!(&callee.kind, ExpressionKind::Name(name) if name == inner))
        {
            Some((
                format!("the default of a class of options is `{shown}()`"),
                default.span,
                "other defaults than the class's own".to_string(),
                "write the defaults in the class, on its fields",
            ))
        } else {
            None
        };
        let Some((title, at, label, help)) = problem else {
            return Some(());
        };
        self.diagnostics.push(
            Diagnostic::error(title, at)
                .with_label(label)
                .with_related(span, "read from the arguments here")
                .with_help(help),
        );
        None
    }

    /// The reading function for a class; written once per class.
    fn reader(&mut self, class: &str, class_span: Span, span: Span) -> Option<String> {
        if let Some(found) = self.readers.get(class) {
            return Some(found.clone());
        }
        match self.classes.get(class) {
            Some(declaration) if declaration.type_parameters.is_empty() => {}
            _ => {
                self.diagnostics.push(
                    Diagnostic::error("`parse_arguments` fills a class", class_span)
                        .with_label("not a class")
                        .with_help(
                            "declare a class with a field for each option: \
                             `class Options { tempo: Int = 120 }`",
                        ),
                );
                return None;
            }
        }
        let options = self.options(class, span)?;
        self.count += 1;
        let full = format!("cli#read{}", self.count);
        let class_name = format!("CliClass{}", self.count);
        self.names.insert(class_name.clone(), class.to_string());
        for (short, full_name) in [
            ("CliParse", "json.parse"),
            ("CliRead", "cli.arguments_read"),
            ("CliJson", "cli.arguments_json"),
            ("CliOptions", "cli.argument_options"),
            ("CliError", "cli.ArgumentError"),
        ] {
            self.names.insert(short.to_string(), full_name.to_string());
        }
        let _ = write!(
            self.source,
            "fun {}(arguments: List<String>) -> ({class_name} ! CliError) {{\n    \
             options = CliOptions({options})\n    \
             CliRead(CliParse<{class_name}>(CliJson(arguments, options)!), options)\n}}\n\n",
            placeholder(&full),
        );
        self.readers.insert(class.to_string(), full.clone());
        Some(full)
    }
}

impl Visitor for Rewriter<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        visit::walk_expression(self, expression);
        let span = expression.span;
        let help = "name the class to fill: `parse_arguments<Options>(arguments())`";
        let ExpressionKind::Call { callee, .. } = &mut expression.kind else {
            return;
        };
        let (class, class_span) = match &callee.kind {
            ExpressionKind::Name(called) if called == CALLED => {
                self.diagnostics.push(
                    Diagnostic::error("`parse_arguments` takes the class to fill", callee.span)
                        .with_label("no class given")
                        .with_help(help),
                );
                return;
            }
            ExpressionKind::TypeApplied { name, types } if name.name == CALLED => {
                let [only] = types.as_slice() else {
                    self.diagnostics.push(
                        Diagnostic::error("`parse_arguments` takes one class", name.span)
                            .with_label(format!("{} types given", types.len()))
                            .with_help(help),
                    );
                    return;
                };
                (type_text(only), only.span)
            }
            _ => return,
        };
        let Some(reader) = self.reader(&class, class_span, span) else {
            return;
        };
        callee.kind = ExpressionKind::Name(reader);
    }
}
