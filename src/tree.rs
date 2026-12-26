//! Prints a syntax tree as indented text, for `dst parse` and for tests.
//!
//! Each node is one line; its children are indented two spaces below it.
//! Types and patterns are printed inline, in source form.

use crate::syntax::*;
use std::fmt::Write;

pub fn print_program(program: &Program) -> String {
    let mut printer = Printer::default();
    for item in &program.items {
        printer.item(item);
    }
    if !program.private.is_empty() {
        let names: Vec<&str> = program
            .private
            .iter()
            .map(|name| name.name.as_str())
            .collect();
        printer.line(format!("Private {}", names.join(", ")));
    }
    if !program.private_members.is_empty() {
        let mut names = Vec::new();
        for item in &program.items {
            let Item::Class(class) = item else {
                continue;
            };
            let members = class.fields.iter().map(|field| &field.name);
            for member in members.chain(class.methods.iter().map(|method| &method.name)) {
                if (program.private_members.iter()).any(|private| private.name == member.span) {
                    names.push(format!("{}.{}", class.name.name, member.name));
                }
            }
        }
        printer.line(format!("Private members {}", names.join(", ")));
    }
    printer.out
}

#[derive(Default)]
struct Printer {
    out: String,
    depth: usize,
}

impl Printer {
    fn line(&mut self, text: impl AsRef<str>) {
        for _ in 0..self.depth {
            self.out.push_str("  ");
        }
        self.out.push_str(text.as_ref());
        self.out.push('\n');
    }

    fn nested(&mut self, print: impl FnOnce(&mut Self)) {
        self.depth += 1;
        print(self);
        self.depth -= 1;
    }

    fn table(&mut self, table: &Table) {
        self.line(format!("Table {}", table.name.name));
        self.nested(|printer| {
            for column in &table.columns {
                let mut line = format!(
                    "Column {}: {}",
                    column.field.name.name,
                    type_text(&column.field.type_expression)
                );
                if column.unique {
                    line.push_str(" unique");
                }
                if let Some((action, _)) = column.on_delete {
                    line.push_str(&format!(" on delete {}", action.word()));
                }
                if let Some(through) = &column.through {
                    line.push_str(&format!(" through {}", through.name));
                }
                if let Some(back) = &column.back {
                    line.push_str(&format!(" back {}", back.name));
                }
                printer.line(line);
                if let Some(default) = &column.field.default {
                    printer.nested(|printer| printer.labelled("Default", default));
                }
            }
            for key in &table.unique {
                printer.line(format!("Unique {}", key.text()));
            }
        });
    }

    fn item(&mut self, item: &Item) {
        match item {
            Item::Function(function) => self.function(function),
            Item::Enum(enumeration) => {
                let names = |list: &[crate::syntax::Identifier]| {
                    list.iter()
                        .map(|name| name.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                self.line(format!(
                    "Enum {}{}",
                    enumeration.name.name,
                    type_parameters_text(&enumeration.type_parameters)
                ));
                self.nested(|printer| {
                    printer.line(format!("Variants {}", names(&enumeration.variants)));
                    if !enumeration.methods.is_empty() {
                        printer.line(format!("Methods {}", names(&enumeration.methods)));
                    }
                });
            }
            Item::Class(class) => {
                self.line(format!(
                    "Class {}{}",
                    class.name.name,
                    type_parameters_text(&class.type_parameters)
                ));
                self.nested(|printer| {
                    for field in &class.fields {
                        printer.line(format!(
                            "{} {}: {}",
                            if field.exposed {
                                "Exposed field"
                            } else {
                                "Field"
                            },
                            field.name.name,
                            type_text(&field.type_expression)
                        ));
                        if let Some(default) = &field.default {
                            printer.nested(|printer| printer.labelled("Default", default));
                        }
                    }
                    for method in &class.methods {
                        printer.function(method);
                    }
                });
            }
            Item::TypeDeclaration(declaration) => {
                self.line(format!(
                    "Type {}{} = {}",
                    declaration.name.name,
                    type_parameters_text(&declaration.type_parameters),
                    type_text(&declaration.value)
                ));
            }
            Item::Statement(statement) => self.statement(statement),
            Item::Import(import) => {
                let path: Vec<&str> = import.path.iter().map(|part| part.name.as_str()).collect();
                let names: Vec<String> = import
                    .names
                    .iter()
                    .map(|name| match &name.alias {
                        Some(alias) => format!("{} as {}", name.name, alias.name),
                        None => name.name.clone(),
                    })
                    .collect();
                self.line(format!(
                    "Import {} from {}{}",
                    names.join(", "),
                    ".".repeat(import.level),
                    path.join(".")
                ));
            }
            Item::Annotated(annotated) => {
                self.line("Annotated");
                self.nested(|printer| {
                    for annotation in &annotated.annotations {
                        printer.labelled("Annotation", annotation);
                    }
                    printer.item(&annotated.item);
                });
            }
            Item::App(app) => {
                self.line(format!("App {} ({:?})", app.name.name, app.kind));
                self.nested(|printer| {
                    for argument in &app.arguments {
                        printer.labelled("Argument", &argument.value);
                    }
                });
            }
            Item::Table(table) => self.table(table),
            Item::Store(store) => {
                self.line(format!(
                    "Store {}: {}",
                    store.name.name,
                    type_text(&store.value_type)
                ));
                if let Some(limit) = &store.limit {
                    self.nested(|printer| printer.labelled("Limit", limit));
                }
                if let Some(location) = &store.location {
                    self.nested(|printer| printer.labelled("On", location));
                }
            }
            Item::Redis(block) => {
                self.line(format!("Redis {}", block.name.name));
                self.nested(|printer| {
                    printer.labelled("On", &block.location);
                    for key in &block.keys {
                        let value = key
                            .value_type
                            .as_ref()
                            .map(|ty| format!(": {}", type_text(ty)))
                            .unwrap_or_default();
                        printer.line(format!(
                            "{} {}({}){value}",
                            key.kind.word(),
                            key.name.name,
                            key.parameters.len()
                        ));
                    }
                });
            }
            Item::Database(database) => {
                self.line(format!("Database {}", database.name.name));
                self.nested(|printer| {
                    printer.labelled("Location", &database.location);
                    if database.migrate_on_open.is_some() {
                        printer.line("Migrate on open");
                    }
                    if let Some((languages, _)) = &database.languages {
                        printer.labelled("Languages", languages);
                    }
                    for member in &database.members {
                        match member {
                            DatabaseMember::Table(table) => printer.table(table),
                            DatabaseMember::Listed(name) => {
                                printer.line(format!("Listed table {}", name.name))
                            }
                            DatabaseMember::Key(key) => printer.line(format!(
                                "{} {}({})",
                                key.kind.word(),
                                key.name.name,
                                key.parameters.len()
                            )),
                            DatabaseMember::View(view) => {
                                printer.line(format!("View {}", view.name.name));
                                printer.nested(|printer| printer.labelled("Query", &view.query));
                            }
                            DatabaseMember::Trigger(trigger) => {
                                printer.line(format!(
                                    "Trigger {} {} {} on {}",
                                    trigger.name.name,
                                    trigger.timing.name,
                                    trigger.event.name,
                                    trigger.table.name
                                ));
                                printer.nested(|printer| printer.labelled("Body", &trigger.body));
                            }
                        }
                    }
                });
            }
            Item::Foreign(foreign) => {
                self.line(format!("Foreign {:?}", foreign.library));
                self.nested(|printer| {
                    for handle in &foreign.handles {
                        printer.line(format!(
                            "Handle {} = {:?}",
                            handle.name.name, handle.release
                        ));
                    }
                    for declared in &foreign.structs {
                        let fields: Vec<String> = declared
                            .fields
                            .iter()
                            .map(|(name, ty)| format!("{}: {}", name.name, ty.written()))
                            .collect();
                        printer.line(format!(
                            "Struct {} {{ {} }}",
                            declared.name.name,
                            fields.join(", ")
                        ));
                    }
                    for declared in &foreign.callbacks {
                        let parameters: Vec<String> = declared
                            .parameters
                            .iter()
                            .map(|(name, ty)| format!("{}: {}", name.name, ty.written()))
                            .collect();
                        let result = declared
                            .result
                            .as_ref()
                            .map(|ty| format!(" -> {}", ty.written()))
                            .unwrap_or_default();
                        printer.line(format!(
                            "Callback {}({}){result}",
                            declared.name.name,
                            parameters.join(", ")
                        ));
                    }
                    for function in &foreign.functions {
                        let parameters: Vec<String> = function
                            .parameters
                            .iter()
                            .map(|(name, ty)| format!("{}: {}", name.name, ty.written()))
                            .collect();
                        let result = function
                            .result
                            .as_ref()
                            .map(|ty| format!(" -> {}", ty.written()))
                            .unwrap_or_default();
                        let symbol = function
                            .symbol
                            .as_ref()
                            .map(|symbol| format!(" = {symbol:?}"))
                            .unwrap_or_default();
                        printer.line(format!(
                            "{}Fun {}({}){result}{symbol}",
                            if function.pure { "Pure " } else { "" },
                            function.name.name,
                            parameters.join(", ")
                        ));
                    }
                });
            }
            Item::Migration(migration) => {
                self.line(format!("Migration {}", migration.database.name));
                self.nested(|printer| {
                    for step in &migration.steps {
                        let mut line = if step.destructive.is_some() {
                            "Destructive ".to_string()
                        } else {
                            String::new()
                        };
                        line.push_str(&match &step.kind {
                            StepKind::CreateTable(table) => format!(
                                "Create table {} ({})",
                                table.name.name,
                                table
                                    .columns
                                    .iter()
                                    .map(|column| format!(
                                        "{}: {}",
                                        column.field.name.name,
                                        type_text(&column.field.type_expression)
                                    ))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            StepKind::DropTable(name) => format!("Drop table {}", name.name),
                            StepKind::RenameTable { from, to } => {
                                format!("Rename table {} to {}", from.name, to.name)
                            }
                            StepKind::AddColumn {
                                table,
                                column,
                                after,
                            } => format!(
                                "Add {}.{}: {}{}",
                                table.name,
                                column.field.name.name,
                                type_text(&column.field.type_expression),
                                after.as_ref().map_or(String::new(), |after| format!(
                                    " after {}",
                                    after.name
                                ))
                            ),
                            StepKind::DropColumn { table, column } => {
                                format!("Drop {}.{}", table.name, column.name)
                            }
                            StepKind::RenameColumn { table, from, to } => {
                                format!("Rename {}.{} to {}", table.name, from.name, to.name)
                            }
                            StepKind::MoveColumn {
                                table,
                                column,
                                after,
                            } => {
                                format!("Move {}.{} after {}", table.name, column.name, after.name)
                            }
                            StepKind::ChangeColumn { table, column } => format!(
                                "Change {}.{}: {}",
                                table.name,
                                column.field.name.name,
                                type_text(&column.field.type_expression)
                            ),
                            StepKind::AddUnique { table, key } => {
                                format!("Add unique {} {}", table.name, key.text())
                            }
                            StepKind::DropUnique { table, key } => {
                                format!("Drop unique {} {}", table.name, key.text())
                            }
                            StepKind::CreateView(view) => format!("Create view {}", view.name.name),
                            StepKind::DropView(name) => format!("Drop view {}", name.name),
                            StepKind::CreateTrigger(trigger) => {
                                format!("Create trigger {}", trigger.name.name)
                            }
                            StepKind::DropTrigger(name) => format!("Drop trigger {}", name.name),
                        });
                        printer.line(line);
                    }
                    if let Some(data) = &migration.data {
                        printer.line("Data");
                        printer.nested(|printer| {
                            for statement in &data.statements {
                                printer.statement(statement);
                            }
                        });
                    }
                });
            }
        }
    }

    fn function(&mut self, function: &Function) {
        let return_type = function
            .return_type
            .as_ref()
            .map_or(String::new(), |return_type| {
                format!(" -> {}", type_text(return_type))
            });
        self.line(format!(
            "Function {}{}({}){return_type}",
            function.name.name,
            type_parameters_text(&function.type_parameters),
            parameters_text(&function.parameters)
        ));
        self.nested(|printer| {
            for parameter in &function.parameters {
                if let Parameter::Named {
                    name,
                    default: Some(default),
                    ..
                } = parameter
                {
                    printer.labelled(&format!("Default {}", name.name), default);
                }
            }
            printer.block_contents(&function.body)
        });
    }

    fn block_contents(&mut self, block: &Block) {
        for statement in &block.statements {
            self.statement(statement);
        }
    }

    fn block(&mut self, label: &str, block: &Block) {
        self.line(label);
        self.nested(|printer| printer.block_contents(block));
    }

    fn statement(&mut self, statement: &Statement) {
        match statement {
            Statement::Binding {
                name,
                type_expression,
                value,
                ..
            } => {
                let annotation = type_expression
                    .as_ref()
                    .map_or(String::new(), |type_expression| {
                        format!(": {}", type_text(type_expression))
                    });
                self.line(format!("Binding {}{annotation}", name.name));
                self.nested(|printer| printer.expression(value));
            }
            Statement::Expression(expression) => self.expression(expression),
            Statement::Function(function) => self.function(function),
        }
    }

    fn labelled(&mut self, label: &str, expression: &Expression) {
        self.line(label);
        self.nested(|printer| printer.expression(expression));
    }

    fn expression(&mut self, expression: &Expression) {
        match &expression.kind {
            ExpressionKind::Integer(value) => self.line(format!("Integer {value}")),
            ExpressionKind::BigInteger(digits) => self.line(format!("Integer {digits}")),
            ExpressionKind::Float(value) => self.line(format!("Float {value:?}")),
            ExpressionKind::Bool(value) => self.line(format!("Bool {value}")),
            ExpressionKind::None => self.line("None"),
            ExpressionKind::Unit => self.line("Unit"),
            ExpressionKind::Name(name) => self.line(format!("Name {name}")),
            ExpressionKind::TypeApplied { name, types } => {
                let types: Vec<String> = types.iter().map(type_text).collect();
                self.line(format!("Name {}<{}>", name.name, types.join(", ")));
            }
            ExpressionKind::SelfValue => self.line("Self"),
            ExpressionKind::String(parts) => {
                if let [StringPart::Text(text)] = parts.as_slice() {
                    self.line(format!("String {text:?}"));
                    return;
                }
                self.line("String");
                self.nested(|printer| {
                    for part in parts {
                        match part {
                            StringPart::Text(text) => printer.line(format!("Text {text:?}")),
                            StringPart::Interpolation(inner) => {
                                printer.labelled("Interpolation", inner)
                            }
                        }
                    }
                });
            }
            ExpressionKind::List(elements) => {
                self.line("List");
                self.nested(|printer| {
                    elements
                        .iter()
                        .for_each(|element| printer.expression(element))
                });
            }
            ExpressionKind::Unary { operator, operand } => {
                self.labelled(&format!("Unary {}", operator.symbol()), operand);
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                self.line(format!("Binary {}", operator.symbol()));
                self.nested(|printer| {
                    printer.expression(left);
                    printer.expression(right);
                });
            }
            ExpressionKind::Call { callee, arguments } => {
                self.line("Call");
                self.nested(|printer| {
                    printer.expression(callee);
                    for argument in arguments {
                        match &argument.name {
                            Some(name) => printer
                                .labelled(&format!("Argument {}", name.name), &argument.value),
                            None => printer.labelled("Argument", &argument.value),
                        }
                    }
                });
            }
            ExpressionKind::Field { object, field } => {
                self.labelled(&format!("Field .{}", field.name), object);
            }
            ExpressionKind::Index { object, index } => {
                self.line("Index");
                self.nested(|printer| {
                    printer.expression(object);
                    printer.expression(index);
                });
            }
            ExpressionKind::PassUp(inner, operator) => {
                self.labelled(&format!("PassUp {}", operator.symbol()), inner)
            }
            ExpressionKind::Presence {
                subject,
                test,
                then_block,
                else_block,
                ..
            } => {
                self.line(format!("Presence {}", test.symbol()));
                self.nested(|printer| {
                    printer.expression(subject);
                    printer.block("Then", then_block);
                    if let Some(else_block) = else_block {
                        printer.block("Else", else_block);
                    }
                });
            }
            ExpressionKind::Choose {
                subject,
                test,
                when_present,
                when_absent,
                ..
            } => {
                self.line(format!("Choose {}", test.symbol()));
                self.nested(|printer| {
                    printer.expression(subject);
                    printer.labelled("Present", when_present);
                    printer.labelled("Absent", when_absent);
                });
            }
            ExpressionKind::Is { value, pattern } => {
                self.line(format!("Is {}", pattern_text(pattern)));
                self.nested(|printer| printer.expression(value));
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.line("If");
                self.nested(|printer| {
                    printer.labelled("Condition", condition);
                    printer.block("Then", then_block);
                    if let Some(else_branch) = else_branch {
                        match &else_branch.kind {
                            ExpressionKind::Block(block) => printer.block("Else", block),
                            _ => printer.labelled("Else", else_branch),
                        }
                    }
                });
            }
            ExpressionKind::Match { subject, arms } => {
                self.line("Match");
                self.nested(|printer| {
                    printer.expression(subject);
                    for arm in arms {
                        let guard = if arm.guard.is_some() { " if" } else { "" };
                        printer.line(format!("Arm {}{guard}", pattern_text(&arm.pattern)));
                        printer.nested(|printer| {
                            if let Some(guard) = &arm.guard {
                                printer.labelled("Guard", guard);
                            }
                            printer.expression(&arm.body);
                        });
                    }
                });
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                self.line(format!("For {}", variable.name));
                self.nested(|printer| {
                    printer.labelled("In", iterable);
                    printer.block("Body", body);
                });
            }
            ExpressionKind::Block(block) => self.block("Block", block),
            ExpressionKind::Atomic(block) => self.block("Atomic", block),
            ExpressionKind::With { bindings, body } => {
                self.line("With");
                self.nested(|printer| {
                    for binding in bindings {
                        printer
                            .labelled(&format!("Resource {}", binding.name.name), &binding.value);
                    }
                    printer.block("Body", body);
                });
            }
            ExpressionKind::Foreign(call) => {
                self.line(format!("Foreign {:?} {}", call.library, call.symbol));
                self.nested(|printer| {
                    for value in &call.arguments {
                        printer.expression(value);
                    }
                });
            }
            ExpressionKind::Partial { function, captured } => {
                self.line(format!("Partial {function}"));
                self.nested(|printer| {
                    for value in captured {
                        printer.expression(value);
                    }
                });
            }
            ExpressionKind::Return(value) => match value {
                Some(value) => self.labelled("Return", value),
                None => self.line("Return"),
            },
            ExpressionKind::Fail(value) => self.labelled("Fail", value),
            ExpressionKind::Spread(value) => self.labelled("Spread", value),
        }
    }
}

fn parameters_text(parameters: &[Parameter]) -> String {
    parameters
        .iter()
        .map(|parameter| match parameter {
            Parameter::SelfParameter(_) => "self".to_string(),
            Parameter::Named {
                name,
                type_expression,
                default,
            } => format!(
                "{}: {}{}",
                name.name,
                type_text(type_expression),
                if default.is_some() { " = ..." } else { "" }
            ),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A type in source form, with parentheses wherever grouping is not obvious.
/// `<T, U: Named>`, or nothing when there are none.
fn type_parameters_text(parameters: &[crate::syntax::TypeParameterDeclaration]) -> String {
    if parameters.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = parameters
        .iter()
        .map(|parameter| match &parameter.bound {
            Some(bound) => format!("{}: {}", parameter.name.name, type_text(bound)),
            None => parameter.name.name.clone(),
        })
        .collect();
    format!("<{}>", parts.join(", "))
}

pub fn type_text(type_expression: &TypeExpression) -> String {
    match &type_expression.kind {
        TypeKind::Named { name, arguments } => {
            if arguments.is_empty() {
                name.name.clone()
            } else {
                let arguments: Vec<_> = arguments.iter().map(type_text).collect();
                format!("{}<{}>", name.name, arguments.join(", "))
            }
        }
        TypeKind::Unit => "()".to_string(),
        TypeKind::Pack(name) => format!("...{}", name.name),
        TypeKind::Shape(members) => {
            let members: Vec<_> = members
                .iter()
                .map(|member| match member {
                    ShapeMember::Field(field) => {
                        format!("{}: {}", field.name.name, type_text(&field.type_expression))
                    }
                    ShapeMember::Method(signature) => {
                        let return_type = signature
                            .return_type
                            .as_ref()
                            .map_or(String::new(), |return_type| {
                                format!(" -> {}", type_text(return_type))
                            });
                        format!(
                            "fun {}({}){return_type}",
                            signature.name.name,
                            parameters_text(&signature.parameters)
                        )
                    }
                })
                .collect();
            if members.is_empty() {
                "{}".to_string()
            } else {
                format!("{{ {} }}", members.join(", "))
            }
        }
        TypeKind::Intersection(left, right) => {
            format!("({} & {})", type_text(left), type_text(right))
        }
        TypeKind::Optional(inner) => format!("{}?", type_text(inner)),
        TypeKind::Fallible { success, error } => {
            format!("({} ! {})", type_text(success), type_text(error))
        }
        TypeKind::Function {
            parameters,
            return_type,
        } => {
            let parameters: Vec<_> = parameters
                .iter()
                .map(|parameter| match &parameter.name {
                    Some(name) => {
                        format!("{}: {}", name.name, type_text(&parameter.type_expression))
                    }
                    None => type_text(&parameter.type_expression),
                })
                .collect();
            format!(
                "(({}) -> {})",
                parameters.join(", "),
                type_text(return_type)
            )
        }
    }
}

/// A pattern in source form.
pub fn pattern_text(pattern: &Pattern) -> String {
    match &pattern.kind {
        PatternKind::Wildcard => "_".to_string(),
        PatternKind::Binding(name) => name.clone(),
        PatternKind::Integer(value) => value.to_string(),
        PatternKind::Float(value) => format!("{value:?}"),
        PatternKind::String(text) => format!("{text:?}"),
        PatternKind::Bool(value) => value.to_string(),
        PatternKind::None => "none".to_string(),
        PatternKind::Range {
            start,
            end,
            inclusive,
        } => {
            format!("{start}{}{end}", if *inclusive { "..=" } else { ".." })
        }
        PatternKind::Failure(inner) => format!("Failure({})", pattern_text(inner)),
        PatternKind::AnyOf(patterns) => {
            let parts: Vec<String> = patterns.iter().map(pattern_text).collect();
            parts.join(" | ")
        }
        PatternKind::List {
            before,
            rest,
            after,
        } => {
            let mut parts: Vec<String> = before.iter().map(pattern_text).collect();
            if let Some(rest) = rest {
                let name = rest.name.as_ref().map_or("", |name| name.name.as_str());
                parts.push(format!("..{name}"));
            }
            parts.extend(after.iter().map(pattern_text));
            format!("[{}]", parts.join(", "))
        }
        PatternKind::Destructure {
            class,
            fields,
            has_rest,
        } => {
            let mut parts: Vec<String> = fields
                .iter()
                .map(|field| match &field.pattern {
                    Some(pattern) => format!("{}: {}", field.name.name, pattern_text(pattern)),
                    None => field.name.name.clone(),
                })
                .collect();
            if *has_rest {
                parts.push("..".to_string());
            }
            let mut text = String::new();
            write!(text, "{} {{ {} }}", class.name, parts.join(", ")).unwrap();
            text
        }
    }
}
