//! The widgets an email cannot show (spec item 379).
//!
//! An email is written with the widgets of the `ui` module, as `Ui<Mail>`.
//! The type already keeps out every widget that sends a message (`on_click`,
//! `on_change`): no program has a `Mail` to send. What is left is the
//! widgets that make no sense in an email whatever they send: a field, a
//! button that opens nothing (one with `to` is a link), a drawing, a video, a
//! dialog. This pass follows the widgets given
//! where a `Ui<Mail>` is wanted through the functions and the bindings that
//! make them, and reports each of those where it is written.
//!
//! It runs once the program type checks, on the program as it is written.
//! What it cannot follow (a widget kept in a field of a generic class) is
//! refused by `mail` itself when the message is sent.

use crate::checker::Checked;
use crate::diagnostic::Diagnostic;
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::Type;
use crate::web::visit::{self, Visitor};
use std::rc::Rc;

/// How the type of an email's widgets and that of any widgets are shown.
const MAIL: &str = "ui.Ui<mail.Mail>";
const WIDGET: &str = "ui.Ui<";

const LINK: &str = "give it the page it opens: `button(\"Open\", to = \"/open\")` is a link that looks like a button";
const PAGE: &str = "use a `link` to a page of the site that has it";
const PLACE: &str = "write its content in place";
const PICTURE: &str = "use an `image`";

/// The functions of `ui` (and the variants they make) an email cannot show,
/// with what to write instead.
const REFUSED: [(&str, &str); 31] = [
    ("button", LINK),
    ("text_field", PAGE),
    ("text_area", PAGE),
    ("checkbox", PAGE),
    ("choice", PAGE),
    ("slider", PAGE),
    ("reorderable_list", PAGE),
    ("switch", PAGE),
    ("select", PAGE),
    ("date_field", PAGE),
    ("tabs", PLACE),
    ("menu", PLACE),
    ("menu_item", PLACE),
    ("dialog", PLACE),
    ("toast", PLACE),
    ("stack", "put the widgets in a `column` or a `row`"),
    ("drawing", PICTURE),
    ("fitted_drawing", PICTURE),
    ("video", "use an `image` in a `link` to the video"),
    ("audio", "use a `link` to the sound"),
    ("Ui.Press", LINK),
    ("Ui.Field", PAGE),
    ("Ui.Check", PAGE),
    ("Ui.Choice", PAGE),
    ("Ui.Slider", PAGE),
    ("Ui.Grip", PAGE),
    ("Ui.Day", PAGE),
    ("Ui.Layer", PLACE),
    ("Ui.Drawn", PICTURE),
    ("Ui.Fitted", PICTURE),
    ("Ui.Media", "use a `link` to it"),
];

/// Reports the widgets an email cannot show, for a program that type checks.
pub fn check(program: &Program, checked: &Checked) -> Vec<Diagnostic> {
    let sends_mail = program
        .items
        .iter()
        .any(|item| matches!(item, Item::Enum(found) if found.name.name == "mail.Mail"));
    if !sends_mail {
        return Vec::new();
    }
    let mut functions = HashMap::default();
    let mut script = Vec::new();
    for item in &program.items {
        match item {
            Item::Function(function) => {
                functions.insert(function.name.name.clone(), function);
            }
            Item::Class(class) => {
                for method in &class.methods {
                    let name = format!("{}.{}", class.name.name, method.name.name);
                    functions.insert(name, method);
                }
            }
            Item::Statement(statement) => script.push(statement.clone()),
            _ => {}
        }
    }
    let mut pass = Pass {
        checked,
        functions,
        followed: HashSet::default(),
        reported: HashSet::default(),
        diagnostics: Vec::new(),
    };
    if !script.is_empty() {
        let mut body = Block {
            statements: script,
            span: Span::at(0),
        };
        pass.roots(Scope::of(&mut body));
    }
    let mut own: Vec<(String, &Function)> = (pass.functions.iter())
        .filter(|(name, _)| !crate::modules::is_library_name(name))
        .map(|(name, function)| (name.clone(), *function))
        .collect();
    own.sort_by_key(|(_, function)| function.span.start);
    for (name, function) in own {
        let gives_mail = pass
            .functions_type(function)
            .is_some_and(|text| text.contains("mail.Mail"));
        if gives_mail {
            pass.function(&name, function, None);
        }
        pass.roots(Scope::of(&mut function.body.clone()));
    }
    pass.diagnostics
        .sort_by_key(|diagnostic| diagnostic.span.start);
    pass.diagnostics
}

/// What a body holds, those of the functions declared in it included, in one
/// list each: the names and members it reads, the
/// calls it makes, and what its own names stand for.
#[derive(Default)]
struct Scope {
    names: Vec<(String, Span)>,
    /// `object.member`: where the object is, the member's name and place.
    members: Vec<(Span, String, Span)>,
    calls: Vec<(Expression, Vec<Argument>)>,
    /// `name: Type = value`, by where the type is written.
    annotated: Vec<(Span, Expression)>,
    /// Where a `button` with `to` is called: it is a link.
    links: HashSet<Span>,
    bindings: HashMap<String, Vec<Expression>>,
    functions: HashMap<String, Vec<Function>>,
}

impl Scope {
    fn of(body: &mut Block) -> Rc<Scope> {
        let mut scope = Scope::default();
        scope.block(body);
        Rc::new(scope)
    }
}

impl Visitor for Scope {
    fn statement(&mut self, statement: &mut Statement) {
        match statement {
            Statement::Binding {
                name,
                type_expression,
                value,
                ..
            } => {
                if let Some(written) = type_expression {
                    self.annotated.push((written.span, value.clone()));
                }
                let values = self.bindings.entry(name.name.clone()).or_default();
                values.push(value.clone());
            }
            Statement::Function(function) => {
                let found = self.functions.entry(function.name.name.clone());
                found.or_default().push((**function).clone());
            }
            Statement::Expression(_) => {}
        }
        visit::walk_statement(self, statement);
    }

    fn expression(&mut self, expression: &mut Expression) {
        match &expression.kind {
            ExpressionKind::Name(name) => self.names.push((name.clone(), expression.span)),
            ExpressionKind::TypeApplied { name, .. } => {
                self.names.push((name.name.clone(), name.span));
            }
            ExpressionKind::Field { object, field } => {
                if let ExpressionKind::Name(name) = &object.kind {
                    let full = format!("{name}.{}", field.name);
                    self.names.push((full, expression.span));
                }
                self.members
                    .push((object.span, field.name.clone(), field.span));
            }
            ExpressionKind::Call { callee, arguments } => {
                let named = |argument: &Argument| {
                    (argument.name.as_ref()).is_some_and(|name| name.name == "to")
                };
                if arguments.iter().any(named) {
                    self.links.insert(match &callee.kind {
                        ExpressionKind::TypeApplied { name, .. } => name.span,
                        _ => callee.span,
                    });
                }
                self.calls.push(((**callee).clone(), arguments.clone()));
            }
            _ => {}
        }
        visit::walk_expression(self, expression);
    }
}

struct Pass<'a> {
    checked: &'a Checked,
    /// The program's functions and methods (`Class.method`), by full name.
    functions: HashMap<String, &'a Function>,
    /// The values and functions already followed, and for whom.
    followed: HashSet<(Span, Option<Span>)>,
    reported: HashSet<Span>,
    diagnostics: Vec<Diagnostic>,
}

impl Pass<'_> {
    fn is_widget(&self, ty: Option<&Type>) -> bool {
        ty.is_some_and(|ty| self.checked.types.display(ty).contains(WIDGET))
    }

    fn is_mail(&self, ty: &Type) -> bool {
        self.checked.types.display(ty).contains(MAIL)
    }

    /// The names in a function's return type, when it gives widgets.
    fn functions_type(&self, function: &Function) -> Option<String> {
        struct Types(String);
        impl Visitor for Types {
            fn type_expression(&mut self, written: &mut TypeExpression) {
                if let TypeKind::Named { name, .. } = &written.kind {
                    self.0.push_str(&name.name);
                    self.0.push(' ');
                }
                visit::walk_type_expression(self, written);
            }
        }
        let mut types = Types(String::new());
        types.type_expression(&mut function.return_type.clone()?);
        types.0.contains("ui.Ui ").then_some(types.0)
    }

    /// Follows what a body gives where an email's widgets are wanted: to a
    /// call's parameter or a class's field, or a name declared as such.
    fn roots(&mut self, scope: Rc<Scope>) {
        for (written, value) in &scope.annotated {
            if let Some(ty) = self.checked.annotations.get(written)
                && self.is_mail(ty)
            {
                self.value(value, &scope, None);
            }
        }
        for (callee, arguments) in &scope.calls {
            let Some(parameters) = self.parameters(callee) else {
                continue;
            };
            for (position, argument) in arguments.iter().enumerate() {
                let parameter = match &argument.name {
                    Some(name) => parameters.iter().find(|(known, _)| *known == name.name),
                    None => parameters.get(position),
                };
                if parameter.is_some_and(|(_, ty)| self.is_mail(ty)) {
                    self.value(&argument.value, &scope, None);
                }
            }
        }
    }

    /// The parameters of what a call calls: a function's, a method's, or
    /// the fields of the class it makes.
    fn parameters(&self, callee: &Expression) -> Option<Vec<(String, Type)>> {
        let types = &self.checked.types;
        let class_named = |name: &str| types.classes.iter().find(|class| class.name == name);
        if let Some(Type::Function(signature)) = self.checked.expression_types.get(&callee.span) {
            return Some(signature.parameters.clone());
        }
        match &callee.kind {
            ExpressionKind::Name(name) => {
                if let Some(class) = class_named(name) {
                    return Some(class.fields.clone());
                }
                let signature = (self.checked.functions.iter()).find(|each| each.name == *name)?;
                Some(signature.parameters.clone())
            }
            ExpressionKind::Field { object, field } => {
                let Some(Type::Class(class)) = self.checked.expression_types.get(&object.span)
                else {
                    return None;
                };
                let class = &types.classes[*class];
                if field.name == "with" {
                    return Some(class.fields.clone());
                }
                let method = class.methods.iter().find(|each| each.name == field.name)?;
                Some(method.parameters.clone())
            }
            _ => None,
        }
    }

    /// Follows a value written in `scope`. `blame` is the place in the
    /// program's own code to report, once inside of a library's.
    fn value(&mut self, value: &Expression, scope: &Rc<Scope>, blame: Option<Span>) {
        if !self.followed.insert((value.span, blame)) {
            return;
        }
        let mut inside = Scope::default();
        inside.expression(&mut value.clone());
        self.inside(&inside, scope, blame);
    }

    fn function(&mut self, name: &str, function: &Function, blame: Option<Span>) {
        if !self.followed.insert((function.span, blame)) {
            return;
        }
        // An error is told in the program's own code: at its call of the
        // library.
        let blame = blame.filter(|_| crate::modules::is_library_name(name));
        let scope = Scope::of(&mut function.body.clone());
        self.inside(&scope, &scope, blame);
    }

    /// Follows every name read in `inside`, which is in `scope`.
    fn inside(&mut self, inside: &Scope, scope: &Rc<Scope>, blame: Option<Span>) {
        for (name, span) in &inside.names {
            let place = blame.unwrap_or(*span);
            if let Some(widget) = name.strip_prefix("ui.") {
                if widget == "button" && inside.links.contains(span) {
                    continue;
                }
                if let Some((_, instead)) = REFUSED.iter().find(|(known, _)| *known == widget) {
                    self.report(widget, instead, place);
                }
                continue;
            }
            if let Some(values) = scope.bindings.get(name) {
                for value in values {
                    if self.is_widget(self.checked.expression_types.get(&value.span)) {
                        self.value(value, scope, blame);
                    }
                }
            }
            if let Some(functions) = scope.functions.get(name) {
                for function in functions {
                    if self.functions_type(function).is_some()
                        && self.followed.insert((function.span, blame))
                    {
                        let mut own = Scope::default();
                        own.block(&mut function.body.clone());
                        self.inside(&own, scope, blame);
                    }
                }
            }
            self.named(name, place);
        }
        for (object, member, span) in &inside.members {
            if let Some(Type::Class(class)) = self.checked.expression_types.get(object) {
                let info = &self.checked.types.classes[*class];
                let template = match &info.instance_of {
                    Some((template, _)) => &self.checked.types.classes[*template].name,
                    None => &info.name,
                };
                self.named(&format!("{template}.{member}"), blame.unwrap_or(*span));
            }
        }
    }

    /// Follows the function or method `name` when it gives widgets.
    fn named(&mut self, name: &str, place: Span) {
        if let Some(function) = self.functions.get(name).copied()
            && self.functions_type(function).is_some()
        {
            self.function(name, function, Some(place));
        }
    }

    fn report(&mut self, widget: &str, instead: &str, place: Span) {
        if self.reported.insert(place) {
            self.diagnostics.push(
                Diagnostic::error(format!("an email cannot show a `{widget}`"), place)
                    .with_label("in the widgets of an email")
                    .with_help(instead.to_string()),
            );
        }
    }
}
