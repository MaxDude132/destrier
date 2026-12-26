//! The OpenAPI 3.1 document of a server, written when compiling from its
//! routes: each route's parameters, body and answers, and a schema for
//! every class they use. The server gives it at `/openapi.json`.

use super::generate::{Gathered, Source, form_class, string_literal};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::tree::type_text;
use serde_json::{Map, Value, json};

pub fn document(
    app: &App,
    gathered: &Gathered,
    classes: &HashMap<String, Class>,
    types: &HashMap<String, TypeExpression>,
) -> String {
    let setting = |name: &str, fallback: &str| {
        app.arguments
            .iter()
            .find(|argument| {
                argument
                    .name
                    .as_ref()
                    .is_some_and(|given| given.name == name)
            })
            .and_then(|argument| string_literal(&argument.value))
            .unwrap_or_else(|| fallback.to_string())
    };
    let mut writer = Writer {
        classes,
        types,
        schemas: Map::new(),
    };
    let mut paths = Map::new();
    let mut schemes: Map<String, Value> = Map::new();
    for placed in gathered.routes.iter().filter(|placed| placed.docs) {
        let mut parameters = Vec::new();
        let mut body = None;
        let mut security: Vec<Value> = Vec::new();
        for input in placed.inputs.iter().chain(&placed.dependency_inputs) {
            match &input.source {
                Source::Value {
                    location,
                    optional,
                    list,
                    ..
                } => {
                    let name = if *location == "header" {
                        input.name.replace('_', "-")
                    } else {
                        input.name.clone()
                    };
                    let required =
                        *location == "path" || (!optional && !list && input.default.is_none());
                    parameters.push(json!({
                        "name": name,
                        "in": location,
                        "required": required,
                        "schema": writer.schema(&input.type_expression),
                    }));
                }
                Source::Body => {
                    body = Some(json!({
                        "required": input.default.is_none(),
                        "content": {
                            "application/json": { "schema": writer.schema(&input.type_expression) }
                        }
                    }));
                }
                Source::Form(kinds) | Source::FormOutcome(kinds) => {
                    let media = if kinds.contains(":upload") {
                        "multipart/form-data"
                    } else {
                        "application/x-www-form-urlencoded"
                    };
                    body = Some(json!({
                        "required": true,
                        "content": { media: { "schema": writer.schema(form_class(&input.type_expression)) } }
                    }));
                }
                Source::SignedIn { optional } => {
                    schemes.insert(
                        "session".to_string(),
                        json!({ "type": "apiKey", "in": "cookie", "name": "session" }),
                    );
                    schemes.insert(
                        "bearer".to_string(),
                        json!({ "type": "http", "scheme": "bearer" }),
                    );
                    security.push(json!({ "session": [] }));
                    security.push(json!({ "bearer": [] }));
                    if *optional {
                        security.push(json!({}));
                    }
                }
                Source::Bearer { optional } => {
                    schemes.insert(
                        "bearer".to_string(),
                        json!({ "type": "http", "scheme": "bearer" }),
                    );
                    security.push(json!({ "bearer": [] }));
                    if *optional {
                        security.push(json!({}));
                    }
                }
                Source::Basic { optional } => {
                    schemes.insert(
                        "basic".to_string(),
                        json!({ "type": "http", "scheme": "basic" }),
                    );
                    security.push(json!({ "basic": [] }));
                    if *optional {
                        security.push(json!({}));
                    }
                }
                Source::Request
                | Source::Dependency(_)
                | Source::Language
                | Source::Translation
                | Source::OAuthUser => {}
            }
        }
        let (success, error) = match placed.route.return_type.as_ref().map(|ty| &ty.kind) {
            Some(TypeKind::Fallible { success, error }) => {
                (Some((**success).clone()), Some((**error).clone()))
            }
            Some(_) => (placed.route.return_type.clone(), None),
            None => (None, None),
        };
        let mut responses = Map::new();
        let success_text = success
            .as_ref()
            .map(type_text)
            .unwrap_or_else(|| "()".to_string());
        let signs = success_text == "server.SignOut" || success_text.starts_with("server.SignIn<");
        let status = if (success_text == "()" && placed.status == 200) || signs {
            204
        } else {
            placed.status
        };
        let content = match success_text.as_str() {
            "()" | "http.Response" => None,
            _ if signs => None,
            page if page == "ui.PlainPage" || page.starts_with("ui.Ui<") => Some(json!({
                "text/html": { "schema": { "type": "string" } }
            })),
            "String" | "Generator<String>" => Some(json!({
                placed.media_type.clone().unwrap_or_else(|| "text/plain".to_string()): { "schema": { "type": "string" } }
            })),
            _ => Some(json!({
                "application/json": { "schema": writer.schema(success.as_ref().expect("a value")) }
            })),
        };
        let mut answer = json!({ "description": reason(status) });
        if let Some(content) = content {
            answer["content"] = content;
        }
        responses.insert(status.to_string(), answer);
        // `validation.Invalid` is answered as the 422 list, like the request's
        // own problems.
        let fails_invalid = placed
            .dependency_errors
            .iter()
            .chain(&error)
            .any(|failure| type_text(failure) == INVALID);
        let reads_request = fails_invalid
            || placed
                .inputs
                .iter()
                .chain(&placed.dependency_inputs)
                .any(|input| {
                    matches!(
                        input.source,
                        Source::Value { .. } | Source::Body | Source::Form(_)
                    )
                });
        if reads_request {
            responses.insert(
                "422".to_string(),
                json!({
                    "description": "The request's parameters or body are not valid",
                    "content": { "application/json": { "schema": {
                        "type": "object",
                        "properties": { "detail": { "type": "array", "items": {
                            "type": "object",
                            "properties": {
                                "location": { "type": "string" },
                                "field": { "type": "string" },
                                "message": { "type": "string" }
                            }
                        } } }
                    } } }
                }),
            );
        }
        let needs_sign_in = placed
            .inputs
            .iter()
            .chain(&placed.dependency_inputs)
            .any(|input| {
                matches!(
                    input.source,
                    Source::SignedIn { optional: false }
                        | Source::Bearer { optional: false }
                        | Source::Basic { optional: false }
                )
            });
        if needs_sign_in {
            responses.insert(
                "401".to_string(),
                json!({ "description": "Not signed in, or the credentials are wrong" }),
            );
        }
        if placed.limit.is_some() {
            responses.insert(
                "429".to_string(),
                json!({ "description": "Too many requests: try again later" }),
            );
        }
        // The handler's failure and its dependencies', each with the
        // status its class gives when that is a literal, else as `default`.
        let mut failures: Vec<TypeExpression> = placed.dependency_errors.clone();
        if let Some(error) = &error
            && !failures
                .iter()
                .any(|known| type_text(known) == type_text(error))
        {
            failures.push(error.clone());
        }
        // A failure named by a shape stands for every class of the program
        // that fits it.
        let failures: Vec<TypeExpression> = failures
            .iter()
            .filter(|failure| type_text(failure) != INVALID)
            .flat_map(|failure| writer.classes_fitting(failure))
            .fold(Vec::new(), |mut known, failure| {
                if !known
                    .iter()
                    .any(|seen| type_text(seen) == type_text(&failure))
                {
                    known.push(failure);
                }
                known
            });
        let mut by_status: Vec<(String, Vec<TypeExpression>)> = Vec::new();
        for failure in failures {
            let key = writer
                .literal_status(&failure)
                .map_or("default".to_string(), |status| status.to_string());
            match by_status.iter_mut().find(|(known, _)| *known == key) {
                Some((_, list)) => list.push(failure),
                None => by_status.push((key, vec![failure])),
            }
        }
        for (key, list) in by_status {
            let names: Vec<String> = list
                .iter()
                .map(|failure| short(&type_text(failure)).to_string())
                .collect();
            let mut schemas: Vec<Value> =
                list.iter().map(|failure| writer.schema(failure)).collect();
            let schema = if schemas.len() == 1 {
                schemas.remove(0)
            } else {
                json!({ "anyOf": schemas })
            };
            let description = match key.parse::<i64>() {
                Ok(status) => format!("{}: {}", reason(status), names.join(", ")),
                Err(_) => format!("A failure: {}", names.join(", ")),
            };
            responses.insert(
                key,
                json!({
                    "description": description,
                    "content": { "application/json": { "schema": schema } }
                }),
            );
        }
        let mut operation = json!({
            "operationId": placed.route.name.replace('.', "_"),
            "responses": responses,
        });
        if let Some(summary) = &placed.summary {
            operation["summary"] = json!(summary);
        }
        if !placed.tags.is_empty() {
            operation["tags"] = json!(placed.tags);
        }
        if !parameters.is_empty() {
            operation["parameters"] = json!(parameters);
        }
        if let Some(body) = body {
            operation["requestBody"] = body;
        }
        if !security.is_empty() {
            operation["security"] = json!(security);
        }
        let entry = paths
            .entry(placed.path.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        entry[placed.route.method.to_lowercase()] = operation;
    }
    let mut info = json!({
        "title": setting("title", "Destrier API"),
        "version": setting("version", "0.1.0"),
    });
    let description = setting("description", "");
    if !description.is_empty() {
        info["description"] = json!(description);
    }
    let mut document = json!({
        "openapi": "3.1.0",
        "info": info,
        "paths": paths,
    });
    let mut components = Map::new();
    if !writer.schemas.is_empty() {
        components.insert("schemas".to_string(), json!(writer.schemas));
    }
    if !schemes.is_empty() {
        components.insert("securitySchemes".to_string(), json!(schemes));
    }
    if !components.is_empty() {
        document["components"] = json!(components);
    }
    document.to_string()
}

const INVALID: &str = "validation.Invalid";

fn short(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn reason(status: i64) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        _ => "Answer",
    }
}

struct Writer<'a> {
    classes: &'a HashMap<String, Class>,
    types: &'a HashMap<String, TypeExpression>,
    schemas: Map<String, Value>,
}

impl Writer<'_> {
    /// The status a failure class always gives: its `status` method's body
    /// when that is a whole number.
    fn literal_status(&self, type_expression: &TypeExpression) -> Option<i64> {
        let TypeKind::Named { name, arguments } = &type_expression.kind else {
            return None;
        };
        if !arguments.is_empty() {
            return None;
        }
        let class = self.classes.get(&name.name)?;
        let method = class
            .methods
            .iter()
            .find(|method| method.name.name == "status")?;
        match method.body.statements.as_slice() {
            [Statement::Expression(expression)] => match &expression.kind {
                ExpressionKind::Integer(value) => Some(*value),
                _ => None,
            },
            _ => None,
        }
    }

    /// The classes a failure type stands for: itself, or for a shape, the
    /// program's own classes with every field and method it requires (by
    /// name), sorted by name. A shape no class fits stays itself.
    fn classes_fitting(&self, failure: &TypeExpression) -> Vec<TypeExpression> {
        let members = match &failure.kind {
            TypeKind::Shape(members) => members.clone(),
            TypeKind::Named { name, arguments } if arguments.is_empty() => {
                match self.types.get(&name.name).map(|value| &value.kind) {
                    Some(TypeKind::Shape(members)) => members.clone(),
                    _ => return vec![failure.clone()],
                }
            }
            _ => return vec![failure.clone()],
        };
        let mut names: Vec<&String> = self
            .classes
            .iter()
            .filter(|(name, class)| {
                !crate::modules::is_library_name(name)
                    && class.type_parameters.is_empty()
                    && members.iter().all(|member| match member {
                        ShapeMember::Field(field) => class
                            .fields
                            .iter()
                            .any(|own| own.name.name == field.name.name),
                        ShapeMember::Method(signature) => class
                            .methods
                            .iter()
                            .any(|own| own.name.name == signature.name.name),
                    })
            })
            .map(|(name, _)| name)
            .collect();
        if names.is_empty() {
            return vec![failure.clone()];
        }
        names.sort();
        names
            .into_iter()
            .map(|name| TypeExpression {
                kind: TypeKind::Named {
                    name: Identifier {
                        name: name.clone(),
                        span: failure.span,
                    },
                    arguments: Vec::new(),
                },
                span: failure.span,
            })
            .collect()
    }

    /// The fields a shape requires, as an object's properties.
    fn shape_schema(&mut self, members: &[ShapeMember]) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for member in members {
            if let ShapeMember::Field(field) = member {
                properties.insert(field.name.name.clone(), self.schema(&field.type_expression));
                if !matches!(field.type_expression.kind, TypeKind::Optional(_)) {
                    required.push(field.name.name.clone());
                }
            }
        }
        let mut schema = json!({ "type": "object", "properties": properties });
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        schema
    }

    fn schema(&mut self, type_expression: &TypeExpression) -> Value {
        match &type_expression.kind {
            TypeKind::Optional(inner) => {
                json!({ "anyOf": [self.schema(inner), { "type": "null" }] })
            }
            TypeKind::Named { name, arguments } => match (name.name.as_str(), arguments.as_slice())
            {
                ("Int", []) => json!({ "type": "integer" }),
                ("Float", []) => json!({ "type": "number" }),
                ("String", []) => json!({ "type": "string" }),
                ("Bool", []) => json!({ "type": "boolean" }),
                ("uuid.Uuid", []) => json!({ "type": "string", "format": "uuid" }),
                ("decimal.Decimal", []) => json!({ "type": "string", "format": "decimal" }),
                ("server.Upload", []) => json!({ "type": "string", "format": "binary" }),
                ("server.Image", []) => json!({
                    "type": "string",
                    "format": "binary",
                    "contentMediaType": "image/*",
                }),
                ("List", [item]) => json!({ "type": "array", "items": self.schema(item) }),
                ("Set", [item]) => {
                    json!({ "type": "array", "uniqueItems": true, "items": self.schema(item) })
                }
                ("Map", [_, value]) => {
                    json!({ "type": "object", "additionalProperties": self.schema(value) })
                }
                (class, []) if self.classes.contains_key(class) => {
                    let key = short(class).to_string();
                    if !self.schemas.contains_key(&key) {
                        // Placed first, so that a class that holds itself ends.
                        self.schemas.insert(key.clone(), json!({}));
                        let declaration = self.classes[class].clone();
                        let mut properties = Map::new();
                        let mut required = Vec::new();
                        // Generated code's own fields (`batch#`) are not JSON.
                        for field in declaration
                            .fields
                            .iter()
                            .filter(|field| !field.name.name.contains('#'))
                        {
                            properties.insert(
                                field.name.name.clone(),
                                self.schema(&field.type_expression),
                            );
                            if field.default.is_none()
                                && !matches!(field.type_expression.kind, TypeKind::Optional(_))
                            {
                                required.push(field.name.name.clone());
                            }
                        }
                        let mut schema = json!({ "type": "object", "properties": properties });
                        if !required.is_empty() {
                            schema["required"] = json!(required);
                        }
                        self.schemas.insert(key.clone(), schema);
                    }
                    json!({ "$ref": format!("#/components/schemas/{key}") })
                }
                (named, []) => match self.types.get(named).map(|value| value.kind.clone()) {
                    Some(TypeKind::Shape(members)) => self.shape_schema(&members),
                    _ => json!({}),
                },
                _ => json!({}),
            },
            TypeKind::Shape(members) => self.shape_schema(members),
            _ => json!({}),
        }
    }
}
