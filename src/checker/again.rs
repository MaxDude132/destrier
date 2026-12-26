//! Checking a program again after a pass rewrote a part of it.
//!
//! The passes between the checker and code generation (list blocks, enum
//! equality, `expect`, failures, built-ins used as values, default values,
//! database reads, JSON) each write a little code from what the checker
//! found, and need the types of the program they leave. A function's body is
//! checked from its own text and the declarations around it alone, so after
//! such a pass only the functions it changed or added are checked again.
//!
//! Which ones is read from the tree, not told by the passes: the checker
//! keeps a hash of each declaration's header and body.
//!
//! The passes also give classes and enums more methods (`equals`, and the
//! helpers of default values, whose names no program can write). That
//! concerns the bodies where one class was compared with another member by
//! member, or an enum with `==`: those are checked again too. After any
//! other change to a declaration, the whole program is.

use super::*;
use crate::stable::FxHasher;
use std::hash::{Hash, Hasher};

/// The checker as it was after checking a program without errors, kept with
/// what it found until the last pass is done. A copy of the results does not
/// carry it: checking the copy again starts over.
#[derive(Default)]
pub struct Memory(Option<Box<Checker>>);

impl Clone for Memory {
    fn clone(&self) -> Memory {
        Memory(None)
    }
}

impl Memory {
    pub(super) fn keep(checker: Checker) -> Memory {
        Memory(Some(Box::new(checker)))
    }
}

/// What is checked on its own: a function, a class (its defaults and
/// methods), or the script, always the last one. Other declarations have an
/// empty one, so that units and declarations count alike.
#[derive(Default)]
pub(super) struct Unit {
    /// The hash of its text when it was checked.
    body: u64,
    /// The spans of everything written down about it.
    spans: Vec<Span>,
    json_requests: Vec<JsonRequest>,
    equality_requests: Vec<EnumId>,
    order_requests: Vec<EnumId>,
    default_requests: Vec<DefaultRequest>,
    value_requests: Vec<ValueRequest>,
    failure_requests: Vec<FailureRequest>,
    asset_paths: Vec<(Span, String)>,
    /// The keys of its `local_defaults`.
    local_defaults: Vec<usize>,
    /// Whether it went by all the members of some class (see
    /// [`took_shape`]).
    took_shape: bool,
}

/// The hashes of a program's declarations.
#[derive(Default)]
pub(super) struct Hashes {
    /// What bodies see of each declaration, methods aside.
    headers: Vec<u64>,
    /// The headers of each one's methods.
    methods: Vec<Vec<u64>>,
    /// The whole of each function and class, then of the script.
    bodies: Vec<u64>,
}

fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish()
}

fn header(function: &Function) -> u64 {
    let hasher = &mut FxHasher::default();
    function.name.hash(hasher);
    function.type_parameters.hash(hasher);
    function.parameters.len().hash(hasher);
    for parameter in &function.parameters {
        match parameter {
            Parameter::SelfParameter(span) => span.hash(hasher),
            Parameter::Named {
                name,
                type_expression,
                default,
            } => (name, type_expression, default.is_some()).hash(hasher),
        }
    }
    function.return_type.hash(hasher);
    hasher.finish()
}

impl Hashes {
    pub(super) fn of(program: &Program) -> Hashes {
        let mut hashes = Hashes::default();
        let mut script = FxHasher::default();
        for item in &program.items {
            let mut hasher = FxHasher::default();
            let mut methods = Vec::new();
            let body = match item {
                Item::Function(function) => {
                    hasher.write_u64(header(function));
                    hash_of(function)
                }
                Item::Class(class) => {
                    class.name.hash(&mut hasher);
                    class.type_parameters.hash(&mut hasher);
                    for field in &class.fields {
                        (&field.name, &field.type_expression).hash(&mut hasher);
                        (field.exposed, field.default.is_some()).hash(&mut hasher);
                    }
                    methods.extend(class.methods.iter().map(header));
                    hash_of(class)
                }
                Item::Enum(enumeration) => {
                    enumeration.name.hash(&mut hasher);
                    enumeration.type_parameters.hash(&mut hasher);
                    enumeration.variants.hash(&mut hasher);
                    methods.extend(enumeration.methods.iter().map(hash_of));
                    0
                }
                Item::Statement(statement) => {
                    statement.hash(&mut script);
                    continue;
                }
                other => {
                    other.hash(&mut hasher);
                    0
                }
            };
            hashes.headers.push(hasher.finish());
            hashes.methods.push(methods);
            hashes.bodies.push(body);
        }
        hashes.bodies.push(script.finish());
        hashes
    }
}

/// Checks `program`, of which `known` is what was found before a pass
/// changed it: what did not change since is not checked again.
pub fn check_again(program: &Program, known: Checked) -> (Checked, Vec<Diagnostic>) {
    let hashes = Hashes::of(program);
    let mut checked = known;
    if let Some(mut checker) = checked.memory.0.take()
        && checker.same_declarations(program, &hashes, &checked.types)
    {
        checker.types = std::mem::take(&mut checked.types);
        checker.functions = std::mem::take(&mut checked.functions);
        checker.expression_types = std::mem::take(&mut checked.expression_types);
        let more_methods = checker.declare_more(program, &hashes);
        checker.check_units(program, hashes, more_methods, &mut checked);
        let found = checker.finish(checked);
        #[cfg(test)]
        tests::same_as_checking_everything(program, &found);
        return found;
    }
    check_hashed(program, hashes)
}

/// Checks the whole of `program`.
pub(super) fn check_hashed(program: &Program, hashes: Hashes) -> (Checked, Vec<Diagnostic>) {
    let mut checker = Checker {
        entry_end: program.entry_end,
        sources_end: program.sources_end,
        private_spans: (program.private_members.iter())
            .map(|member| (member.name, *member))
            .collect(),
        ..Checker::default()
    };
    checker.declare(program);
    checker.resolve_declarations(program);
    let mut checked = Checked::default();
    checker.check_units(program, hashes, false, &mut checked);
    checker.finish(checked)
}

/// Writes the summary `dst check` prints, once the last pass is done, and
/// lets go of what checking again needs.
pub fn finish(program: &Program, checked: &mut Checked) {
    if let Some(mut checker) = checked.memory.0.take() {
        std::mem::swap(&mut checker.types, &mut checked.types);
        std::mem::swap(&mut checker.functions, &mut checked.functions);
        checked.summary = without_library(&checker.summary(program));
        std::mem::swap(&mut checker.types, &mut checked.types);
        std::mem::swap(&mut checker.functions, &mut checked.functions);
    }
}

impl Checker {
    /// Whether the declarations are those this checker resolved, with
    /// nothing but more methods in them and new functions after them.
    fn same_declarations(&self, program: &Program, hashes: &Hashes, types: &Types) -> bool {
        let known = &self.hashes.headers;
        let more_methods = |item: &Item| match item {
            // What the variants have in common is what the enum has.
            Item::Class(class) => {
                self.declarations
                    .get(&class.name.name)
                    .is_some_and(|declaration| match declaration {
                        Declaration::Class(id) => types.classes[*id].enumeration.is_none(),
                        _ => false,
                    })
            }
            _ => true,
        };
        hashes.headers.starts_with(known)
            && declarations(program)
                .zip(self.hashes.methods.iter().zip(&hashes.methods))
                .all(|(item, (old, new))| {
                    old == new
                        || (new.starts_with(old) && !self.combined_classes && more_methods(item))
                })
            && declarations(program).skip(known.len()).all(|item| {
                matches!(item, Item::Function(function)
                    if !self.declarations.contains_key(&function.name.name))
            })
    }

    /// Declares the functions and methods written since the program was
    /// checked. Gives whether there are more methods.
    fn declare_more(&mut self, program: &Program, hashes: &Hashes) -> bool {
        let new: Vec<&Function> = declarations(program)
            .skip(self.hashes.headers.len())
            .filter_map(|item| match item {
                Item::Function(function) => Some(function),
                _ => None,
            })
            .collect();
        let known = std::mem::take(&mut self.hashes.methods);
        let extended: Vec<(&Item, usize)> = declarations(program)
            .zip(known.iter().zip(&hashes.methods))
            .filter(|(_, (old, new))| old.len() < new.len())
            .map(|(item, (old, _))| (item, old.len()))
            .collect();
        if new.is_empty() && extended.is_empty() {
            return false;
        }
        self.awaited_keys = Some(Vec::new());
        let first = self.functions.len();
        for function in &new {
            let name = function.name.name.clone();
            let place = Declaration::Function(self.functions.len());
            if self.declarations.insert(name.clone(), place).is_some() {
                self.error(Diagnostic::error(
                    format!("`{name}` is declared twice"),
                    function.name.span,
                ));
            }
            self.functions.push(Arc::new(Signature {
                defaults: None,
                name,
                parameters: Vec::new(),
                return_type: Type::Error,
            }));
        }
        let types: Vec<&TypeDeclaration> = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::TypeDeclaration(declaration) => Some(declaration),
                _ => None,
            })
            .collect();
        for (index, function) in new.into_iter().enumerate() {
            self.resolve_function(first + index, function, &types);
        }
        if extended.is_empty() {
            self.require_awaited_keys();
            return false;
        }
        for (item, count) in extended {
            match item {
                Item::Class(class) => {
                    if let Some(Declaration::Class(id)) =
                        self.declarations.get(&class.name.name).copied()
                    {
                        self.resolve_more_methods(id, &class.methods[count..], &types);
                    }
                }
                Item::Enum(enumeration) => {
                    if let Some(Declaration::Enum(id)) =
                        self.declarations.get(&enumeration.name.name).copied()
                    {
                        self.resolve_methods_of(id, enumeration, count);
                        self.types.refill_enum(id);
                    }
                }
                _ => {}
            }
        }
        self.types.forget_members();
        self.require_awaited_keys();
        let (equality, order) = &mut self.declared_requests;
        for (requests, name) in [(equality, "equals"), (order, "compare")] {
            requests.retain(|&id| {
                let methods = &self.types.enums[id].methods;
                !methods.iter().any(|method| method.name == name)
            });
        }
        true
    }

    /// Adds `methods` to the class `id` and to those filled in from it.
    fn resolve_more_methods(
        &mut self,
        id: ClassId,
        methods: &[Function],
        declarations: &[&TypeDeclaration],
    ) {
        let before = self.type_parameters.len();
        self.type_parameters
            .extend(self.types.classes[id].type_parameters.clone());
        for method in methods {
            let (signature, has_self) = self.signature(method, declarations, Some(id));
            let info = &mut self.types.classes[id];
            if !has_self {
                info.static_methods.push(super::called_on_class(&signature));
            }
            info.methods.push(signature);
        }
        self.type_parameters.truncate(before);
        self.types.refill_class(id);
    }

    /// Checks the bodies that are not as they were when last checked.
    /// `more_methods`: whether some class or enum has more than it had then.
    fn check_units(
        &mut self,
        program: &Program,
        hashes: Hashes,
        more_methods: bool,
        checked: &mut Checked,
    ) {
        let mut units = std::mem::take(&mut self.units);
        // The script stays last, after the functions added.
        let script = units.pop().unwrap_or_default();
        let old = units.len();
        units.resize_with(hashes.headers.len(), Unit::default);
        units.push(script);
        let mut stale: Vec<bool> = units
            .iter()
            .zip(&hashes.bodies)
            .map(|(unit, body)| {
                unit.body != *body
                    || (more_methods
                        && (unit.took_shape
                            || !unit.equality_requests.is_empty()
                            || !unit.order_requests.is_empty()))
            })
            .collect();
        // (What the declarations went by is not a unit's.)
        took_shape();
        if stale.contains(&true) {
            self.forget_stale(&mut units, &mut stale, old, checked);
            self.check_bodies(program, &mut units, &stale, checked);
            for (unit, body) in units.iter_mut().zip(&hashes.bodies) {
                unit.body = *body;
            }
        }
        collect_requests(&units, &self.declared_requests, checked);
        self.units = units;
        self.hashes = hashes;
    }

    /// Drops what was written down about the units to check again. A helper
    /// copies parts of the function it is for, spans included: units that
    /// share a span with one of these are checked again with it.
    fn forget_stale(
        &mut self,
        units: &mut [Unit],
        stale: &mut [bool],
        old: usize,
        checked: &mut Checked,
    ) {
        let last = units.len() - 1;
        let mut dropped: HashSet<Span> = HashSet::default();
        for (unit, _) in units.iter().zip(&*stale).filter(|(_, stale)| **stale) {
            dropped.extend(unit.spans.iter().copied());
        }
        if dropped.is_empty() {
            return;
        }
        loop {
            let mut more = false;
            for index in (0..old).chain([last]) {
                let unit = &units[index];
                if !stale[index] && unit.spans.iter().any(|span| dropped.contains(span)) {
                    stale[index] = true;
                    more = true;
                    dropped.extend(unit.spans.iter().copied());
                }
            }
            if !more {
                break;
            }
        }
        for span in &dropped {
            self.expression_types.remove(span);
            checked.forget(span);
        }
        for (unit, _) in units.iter_mut().zip(&*stale).filter(|(_, stale)| **stale) {
            for key in &unit.local_defaults {
                checked.local_defaults.remove(key);
            }
            *unit = Unit::default();
        }
    }

    /// Moves what checking one unit found to where all of it is kept.
    pub(super) fn settle(&mut self, unit: &mut Unit, checked: &mut Checked) {
        unit.spans = std::mem::take(&mut self.typed);
        macro_rules! by_span {
            ($($field:ident),*) => {$(
                unit.spans.extend(self.$field.keys());
                checked.$field.extend(self.$field.drain());
            )*};
        }
        macro_rules! span_sets {
            ($($field:ident),*) => {$(
                unit.spans.extend(self.$field.iter());
                checked.$field.extend(self.$field.drain());
            )*};
        }
        by_span!(
            annotations,
            local_functions,
            block_parameters,
            item_conversions,
            narrowed_fields,
            comparison_types,
            explicit_calls,
            fetches,
            batch_values,
            match_covers
        );
        span_sets!(eager_fors, shape_equalities, batch_items);
        unit.local_defaults.extend(self.local_defaults.keys());
        checked.local_defaults.extend(self.local_defaults.drain());
        self.consumed_fors.clear();
        unit.took_shape = took_shape();
        unit.json_requests = std::mem::take(&mut self.json_requests);
        unit.equality_requests = std::mem::take(&mut self.equality_requests);
        unit.order_requests = std::mem::take(&mut self.order_requests);
        unit.default_requests = std::mem::take(&mut self.default_requests);
        unit.value_requests = std::mem::take(&mut self.value_requests);
        unit.failure_requests = std::mem::take(&mut self.failure_requests);
        unit.asset_paths = std::mem::take(&mut self.asset_paths);
    }

    /// Gives what was found, keeping the checker with it when there was
    /// nothing to report.
    fn finish(mut self, mut checked: Checked) -> (Checked, Vec<Diagnostic>) {
        let mut diagnostics = std::mem::take(&mut self.diagnostics);
        diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        checked.types = std::mem::take(&mut self.types);
        checked.functions = std::mem::take(&mut self.functions);
        checked.expression_types = std::mem::take(&mut self.expression_types);
        if diagnostics.is_empty() {
            checked.memory = Memory::keep(self);
        }
        (checked, diagnostics)
    }
}

/// The items that are not statements of the script, in order.
fn declarations(program: &Program) -> impl Iterator<Item = &Item> {
    program
        .items
        .iter()
        .filter(|item| !matches!(item, Item::Statement(_)))
}

/// The requests of every unit, in the order of the program.
fn collect_requests(units: &[Unit], declared: &(Vec<EnumId>, Vec<EnumId>), checked: &mut Checked) {
    macro_rules! collect {
        ($($field:ident),*) => {$(
            checked.$field = units
                .iter()
                .flat_map(|unit| unit.$field.iter().cloned())
                .collect();
        )*};
    }
    collect!(
        json_requests,
        default_requests,
        value_requests,
        failure_requests,
        asset_paths
    );
    checked.equality_requests.clear();
    let found = units.iter().flat_map(|unit| &unit.equality_requests);
    for id in declared.0.iter().chain(found) {
        if !checked.equality_requests.contains(id) {
            checked.equality_requests.push(*id);
        }
    }
    checked.order_requests.clear();
    let found = units.iter().flat_map(|unit| &unit.order_requests);
    for id in declared.1.iter().chain(found) {
        if !checked.order_requests.contains(id) {
            checked.order_requests.push(*id);
        }
    }
}

impl Checked {
    /// Drops what is known about the code at `span`.
    fn forget(&mut self, span: &Span) {
        self.annotations.remove(span);
        self.local_functions.remove(span);
        self.block_parameters.remove(span);
        self.item_conversions.remove(span);
        self.narrowed_fields.remove(span);
        self.comparison_types.remove(span);
        self.explicit_calls.remove(span);
        self.fetches.remove(span);
        self.batch_values.remove(span);
        self.match_covers.remove(span);
        self.eager_fors.remove(span);
        self.shape_equalities.remove(span);
        self.batch_items.remove(span);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    /// Everything found about a program, as text: classes filled in have
    /// other numbers when they were met in another order.
    fn shown((checked, diagnostics): &(Checked, Vec<Diagnostic>)) -> BTreeMap<String, String> {
        let types = &checked.types;
        let mut out = BTreeMap::new();
        for diagnostic in diagnostics {
            let at = format!("diagnostic {:?}", diagnostic.span);
            out.insert(at, diagnostic.message.clone());
        }
        for (span, ty) in &checked.expression_types {
            out.insert(format!("type {span:?}"), types.display(ty));
        }
        for (span, ty) in &checked.annotations {
            out.insert(format!("annotation {span:?}"), types.display(ty));
        }
        for (span, function) in &checked.local_functions {
            let captures: Vec<String> = (function.captures.iter())
                .map(|(name, ty)| format!("{name}: {}", types.display(ty)))
                .collect();
            let signature = types.display_signature(&function.signature);
            out.insert(
                format!("local {span:?}"),
                format!("{signature} {captures:?}"),
            );
        }
        for (span, given) in &checked.explicit_calls {
            let given: Vec<String> = given.iter().map(|ty| types.display(ty)).collect();
            out.insert(format!("explicit {span:?}"), given.join(", "));
        }
        macro_rules! maps {
            ($($field:ident),*) => {$(
                for (key, value) in &checked.$field {
                    out.insert(format!("{} {key:?}", stringify!($field)), format!("{value:?}"));
                }
            )*};
        }
        maps!(
            local_defaults,
            block_parameters,
            item_conversions,
            narrowed_fields,
            comparison_types,
            fetches,
            batch_values,
            match_covers
        );
        out.insert(
            "sets".to_string(),
            format!(
                "{} {} {}",
                checked.eager_fors.len(),
                checked.shape_equalities.len(),
                checked.batch_items.len()
            ),
        );
        for span in &checked.eager_fors {
            out.insert(format!("eager {span:?}"), String::new());
        }
        let json: Vec<String> = (checked.json_requests.iter())
            .map(|found| {
                format!(
                    "{:?} {} {}",
                    found.span,
                    types.display(&found.ty),
                    found.reads
                )
            })
            .collect();
        let values: Vec<String> = (checked.value_requests.iter())
            .map(|found| format!("{:?} {}", found.span, found.name))
            .collect();
        out.insert("json".to_string(), json.join("\n"));
        out.insert("values".to_string(), values.join("\n"));
        out.insert(
            "requests".to_string(),
            format!(
                "{:?} {:?} {:?} {:?} {:?}",
                checked.default_requests,
                checked.failure_requests,
                checked.equality_requests,
                checked.order_requests,
                checked.asset_paths
            ),
        );
        for (index, class) in types.classes.iter().enumerate() {
            let members = types.members(&Type::Class(index)).unwrap_or_default();
            let methods: Vec<String> = (members.methods.iter())
                .map(|method| types.display_signature(method))
                .collect();
            out.insert(format!("class {}", class.name), methods.join("\n"));
        }
        for function in &checked.functions {
            out.insert(
                format!("function {}", function.name),
                types.display_signature(function),
            );
        }
        out
    }

    /// Checks the whole of `program` too, and compares.
    pub(super) fn same_as_checking_everything(
        program: &Program,
        found: &(Checked, Vec<Diagnostic>),
    ) {
        let whole = check_hashed(program, Hashes::of(program));
        let (again, whole) = (shown(found), shown(&whole));
        for (key, value) in &whole {
            assert_eq!(again.get(key), Some(value), "{key}, checked again");
        }
        for key in again.keys() {
            // A class only the code before the pass filled in stays.
            assert!(
                whole.contains_key(key) || (key.starts_with("class ") && key.contains('<')),
                "{key} is not in the program any more"
            );
        }
    }

    fn collect(folder: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).expect("a folder of programs") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                collect(&path, out);
            } else if path.extension().is_some_and(|extension| extension == "dst") {
                out.push(path);
            }
        }
    }

    /// Every program of the tests and the examples goes through all the
    /// passes: [`check_again`] compares each time.
    #[test]
    fn checking_again_finds_what_checking_everything_does() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for folder in ["tests/cases/run", "examples", "benchmarks"] {
            collect(&root.join(folder), &mut files);
        }
        files.sort();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let checked = std::sync::atomic::AtomicUsize::new(0);
        let failed = std::sync::Mutex::new(Vec::new());
        let work = || {
            while let Some(file) =
                files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            {
                let text = std::fs::read_to_string(file).expect("a program");
                let path = file.to_string_lossy().into_owned();
                let result = std::panic::catch_unwind(|| {
                    if let Ok(mut loaded) = crate::modules::load(&path, text) {
                        crate::json::check(&mut loaded.program, &mut loaded.sources);
                        checked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                });
                if result.is_err() {
                    failed.lock().unwrap().push(path);
                }
            }
        };
        let workers = std::thread::available_parallelism().map_or(4, |count| count.get());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                std::thread::Builder::new()
                    .stack_size(64 << 20)
                    .spawn_scoped(scope, work)
                    .expect("a thread");
            }
        });
        // Two classes compared member by member, one of which gains a
        // helper for its default value; the same through a `type`; an enum
        // that gains `equals`.
        for text in [
            "class B {\n    name: String\n    fun show(times: Int = 2) -> String { self.name.repeat(times) }\n}\nclass A {\n    name: String\n    fun show(times: Int) -> String { self.name.repeat(times) }\n}\nfun f(b: B) -> String { b.show(3) }\nfun g() -> String { f(A(\"z\")) }\nprint(B(\"y\").show())\nprint(g())\n",
            "class B {\n    name: String\n    fun show(times: Int = 2) -> String { self.name.repeat(times) }\n}\ntype Named = B & { name: String }\nfun f(b: Named) -> String { b.name }\nprint(B(\"y\").show())\nprint(f(B(\"z\")))\n",
            "enum Color { Red, Green }\nclass Box<T> {\n    item: T\n    fun same(other: Color, extra: Color = Color.Red) -> Bool { other == extra }\n}\nprint(Box(1).same(Color.Green))\nprint([Color.Red] == [Color.Green])\n",
        ] {
            let mut loaded = crate::modules::load("main.dst", text.to_string())
                .unwrap_or_else(|(errors, _)| panic!("{errors:?}"));
            crate::json::check(&mut loaded.program, &mut loaded.sources);
        }
        let failed = failed.into_inner().unwrap();
        assert!(failed.is_empty(), "{failed:#?}");
        assert!(checked.into_inner() > 100, "the programs were found");
    }
}
