//! `match` and patterns.

use super::lower::Branch;
use super::types::CType;
use super::{CodegenError, Generator, Result, Value};
use crate::source::Span;
use crate::syntax::*;
use inkwell::basic_block::BasicBlock;
use inkwell::values::{BasicValueEnum, IntValue};
use inkwell::{FloatPredicate, IntPredicate};

/// A name a pattern binds, once all of the pattern matches.
pub(super) struct Bound<'ctx> {
    name: String,
    value: Value<'ctx>,
    /// For `..rest`: which items of the list it is, from one position to
    /// before another. The list of them is made when the name is bound.
    items: Option<(IntValue<'ctx>, IntValue<'ctx>)>,
}

impl<'ctx> Bound<'ctx> {
    fn value(name: &str, value: Value<'ctx>) -> Bound<'ctx> {
        Bound {
            name: name.to_string(),
            value,
            items: None,
        }
    }
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// Emits the tests of a pattern against a value. On a mismatch, jumps to
    /// `fail`; otherwise continues in the current block. `covered` says
    /// whether earlier arms already handled absence and failure, so that a
    /// binding gets the narrowed type. Bindings borrow from the value.
    pub(super) fn test_pattern(
        &mut self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
        pattern: &Pattern,
        covered: (bool, bool),
        fail: BasicBlock<'ctx>,
        bindings: &mut Vec<Bound<'ctx>>,
    ) -> Result<()> {
        match &pattern.kind {
            PatternKind::Wildcard => Ok(()),
            PatternKind::Binding(name) => {
                let narrowed = self.strip(value, ty, covered.0, covered.1)?;
                bindings.push(Bound::value(name, narrowed));
                Ok(())
            }
            PatternKind::None => match ty {
                CType::Optional(_) => {
                    let present = self.extract(value, 0)?.into_int_value();
                    let absent = self.builder.build_not(present, "")?;
                    self.require(absent, fail)
                }
                CType::Fallible(success, _) => {
                    let failed = self.extract(value, 0)?.into_int_value();
                    let succeeded = self.builder.build_not(failed, "")?;
                    self.require(succeeded, fail)?;
                    let payload = self.extract(value, 1)?;
                    self.test_pattern(payload, success, pattern, (false, false), fail, bindings)
                }
                CType::None => Ok(()),
                _ => {
                    // Never absent: the pattern never matches.
                    self.builder.build_unconditional_branch(fail)?;
                    self.start_dead_block();
                    Ok(())
                }
            },
            PatternKind::Failure(inner) => match ty {
                CType::Fallible(_, error) => {
                    let failed = self.extract(value, 0)?.into_int_value();
                    self.require(failed, fail)?;
                    let carried = self.extract(value, 2)?;
                    self.test_pattern(carried, error, inner, (false, false), fail, bindings)
                }
                _ => {
                    self.builder.build_unconditional_branch(fail)?;
                    self.start_dead_block();
                    Ok(())
                }
            },
            PatternKind::AnyOf(patterns) => {
                let possible: Vec<&Pattern> = patterns
                    .iter()
                    .filter(|item| self.may_match(ty, item))
                    .collect();
                let Some((last, others)) = possible.split_last() else {
                    self.builder.build_unconditional_branch(fail)?;
                    self.start_dead_block();
                    return Ok(());
                };
                // They bind no names, so nothing is carried from the one that
                // matched to what comes after.
                let matched = self.append_block("pattern.any");
                for item in others {
                    let next = self.append_block("pattern.or");
                    self.test_pattern(value, ty, item, covered, next, bindings)?;
                    self.builder.build_unconditional_branch(matched)?;
                    self.builder.position_at_end(next);
                }
                self.test_pattern(value, ty, last, covered, fail, bindings)?;
                self.builder.build_unconditional_branch(matched)?;
                self.builder.position_at_end(matched);
                Ok(())
            }
            _ => {
                // Literals, ranges and classes look at the present value.
                let plain = match ty {
                    CType::Fallible(..) | CType::Optional(_) => {
                        let present = self.is_present(value, ty)?;
                        self.require(present, fail)?;
                        match ty {
                            CType::Fallible(success, _) => {
                                let payload = self.extract(value, 1)?;
                                return self.test_pattern(
                                    payload,
                                    success,
                                    pattern,
                                    (false, false),
                                    fail,
                                    bindings,
                                );
                            }
                            _ => self.strip(value, ty, true, false)?,
                        }
                    }
                    CType::None => {
                        self.builder.build_unconditional_branch(fail)?;
                        self.start_dead_block();
                        return Ok(());
                    }
                    _ => Value {
                        value,
                        ty: ty.clone(),
                    },
                };
                self.test_plain_pattern(plain, pattern, fail, bindings)
            }
        }
    }

    fn test_plain_pattern(
        &mut self,
        value: Value<'ctx>,
        pattern: &Pattern,
        fail: BasicBlock<'ctx>,
        bindings: &mut Vec<Bound<'ctx>>,
    ) -> Result<()> {
        match &pattern.kind {
            PatternKind::Integer(expected) => {
                let literal = self.int_literal(*expected)?;
                let test = self.int_equal(value.value.into_int_value(), literal)?;
                self.count_int(literal, true)?;
                self.require(test, fail)
            }
            PatternKind::Float(expected) => {
                let test = self.builder.build_float_compare(
                    FloatPredicate::OEQ,
                    value.value.into_float_value(),
                    self.context.f64_type().const_float(expected.0),
                    "",
                )?;
                self.require(test, fail)
            }
            PatternKind::Bool(expected) => {
                let test = self.builder.build_int_compare(
                    IntPredicate::EQ,
                    value.value.into_int_value(),
                    self.context.bool_type().const_int(*expected as u64, false),
                    "",
                )?;
                self.require(test, fail)
            }
            PatternKind::String(expected) => {
                let literal = self.string_literal(expected);
                let test = self
                    .call_runtime_value("destrier_string_equal", &[value.value, literal.into()])?
                    .into_int_value();
                self.require(test, fail)
            }
            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                let number = value.value.into_int_value();
                let start_word = self.int_literal(*start)?;
                let end_word = self.int_literal(*end)?;
                let low = self.int_compare(IntPredicate::SGE, number, start_word)?;
                let high = self.int_compare(
                    if *inclusive {
                        IntPredicate::SLE
                    } else {
                        IntPredicate::SLT
                    },
                    number,
                    end_word,
                )?;
                self.count_int(start_word, true)?;
                self.count_int(end_word, true)?;
                let both = self.builder.build_and(low, high, "")?;
                self.require(both, fail)
            }
            PatternKind::List {
                before,
                rest,
                after,
            } => self.test_list_pattern(value, (before, rest.as_ref(), after), fail, bindings),
            PatternKind::Destructure { class, .. } if matches!(value.ty, CType::Dynamic(_)) => {
                let CType::Dynamic(shape) = value.ty else {
                    unreachable!("a shape value")
                };
                // Objects in shape values are of their class's default
                // instance (see dynamic.rs); a variant of a generic enum, of
                // the instance for the enum's type arguments.
                let instance = self
                    .class_names
                    .get(&class.name)
                    .copied()
                    .and_then(|class| self.shape_value_instance(class, shape));
                let Some(instance) = instance else {
                    self.builder.build_unconditional_branch(fail)?;
                    self.start_dead_block();
                    return Ok(());
                };
                let (test, object) = self.dynamic_is_instance(value.value, shape, instance)?;
                self.require(test, fail)?;
                self.test_plain_pattern(object, pattern, fail, bindings)
            }
            PatternKind::Destructure { class, fields, .. } => {
                let CType::Class(instance) = &value.ty else {
                    self.builder.build_unconditional_branch(fail)?;
                    self.start_dead_block();
                    return Ok(());
                };
                let instance = *instance;
                let wanted = self.class_names.get(&class.name).copied();
                if wanted != Some(self.class_of(instance)) {
                    // Values here are always of another class.
                    self.builder.build_unconditional_branch(fail)?;
                    self.start_dead_block();
                    return Ok(());
                }
                for field in fields {
                    let Some((path, _)) = self
                        .checked
                        .types
                        .field_path(self.class_of(instance), &field.name.name)
                    else {
                        return Err(CodegenError::new(
                            "internal error: unknown field in pattern",
                            field.name.span,
                        ));
                    };
                    // Follow exposed fields (borrowed, as the object is).
                    let mut object = value.value;
                    let mut current = instance;
                    let mut field_type = CType::Never;
                    for &index in &path {
                        let layout = self.instances[current].llvm;
                        field_type = self.instances[current].fields[index].clone();
                        object =
                            self.load_field(layout, object.into_pointer_value(), index as u32 + 2)?;
                        if let CType::Class(next) = field_type {
                            current = next;
                        }
                    }
                    let field_value = object;
                    match &field.pattern {
                        None => bindings.push(Bound::value(
                            &field.name.name,
                            Value {
                                value: field_value,
                                ty: field_type,
                            },
                        )),
                        Some(inner) => self.test_pattern(
                            field_value,
                            &field_type,
                            inner,
                            (false, false),
                            fail,
                            bindings,
                        )?,
                    }
                }
                Ok(())
            }
            PatternKind::Wildcard
            | PatternKind::Binding(_)
            | PatternKind::None
            | PatternKind::AnyOf(_)
            | PatternKind::Failure(_) => self.test_pattern(
                value.value,
                &value.ty,
                pattern,
                (false, false),
                fail,
                bindings,
            ),
        }
    }

    /// Tests a list pattern: the length of the list, then its items, the
    /// ones after `..` counted from the end.
    fn test_list_pattern(
        &mut self,
        value: Value<'ctx>,
        (before, rest, after): (&[Pattern], Option<&ListRest>, &[Pattern]),
        fail: BasicBlock<'ctx>,
        bindings: &mut Vec<Bound<'ctx>>,
    ) -> Result<()> {
        let CType::List(element) = &value.ty else {
            self.builder.build_unconditional_branch(fail)?;
            self.start_dead_block();
            return Ok(());
        };
        let i64_type = self.context.i64_type();
        let list = value.value.into_pointer_value();
        let length = self.list_length(list)?;
        let least = i64_type.const_int((before.len() + after.len()) as u64, false);
        if rest.is_none() || !(before.is_empty() && after.is_empty()) {
            let predicate = match rest {
                Some(_) => IntPredicate::SGE,
                None => IntPredicate::EQ,
            };
            let test = self
                .builder
                .build_int_compare(predicate, length, least, "")?;
            self.require(test, fail)?;
        }
        for (position, item) in before.iter().enumerate() {
            let index = i64_type.const_int(position as u64, false);
            let loaded = self.load_element(list, element, index)?;
            self.test_pattern(loaded, element, item, (false, false), fail, bindings)?;
        }
        for (position, item) in after.iter().enumerate() {
            let from_end = i64_type.const_int((after.len() - position) as u64, false);
            let index = self.builder.build_int_sub(length, from_end, "")?;
            let loaded = self.load_element(list, element, index)?;
            self.test_pattern(loaded, element, item, (false, false), fail, bindings)?;
        }
        if let Some(name) = rest.and_then(|rest| rest.name.as_ref()) {
            let start = i64_type.const_int(before.len() as u64, false);
            let last = i64_type.const_int(after.len() as u64, false);
            let end = self.builder.build_int_sub(length, last, "")?;
            bindings.push(Bound {
                name: name.name.clone(),
                value,
                items: Some((start, end)),
            });
        }
        Ok(())
    }

    /// Binds the names of a pattern that matched, in the current scope. The
    /// values belong to the matched one, except the lists of `..rest`, which
    /// are made here and belong to the scope; their names are returned.
    pub(super) fn bind_matched(&mut self, bindings: Vec<Bound<'ctx>>) -> Result<Vec<String>> {
        let mut made = Vec::new();
        for bound in bindings {
            let Some((start, end)) = bound.items else {
                self.bind(&bound.name, bound.value.value, bound.value.ty, false);
                continue;
            };
            let items = self.call_runtime_value(
                "destrier_list_slice",
                &[bound.value.value, start.into(), end.into()],
            )?;
            self.bind(&bound.name, items, bound.value.ty, true);
            made.push(bound.name);
        }
        Ok(made)
    }

    /// Continues when `test` holds, jumps to `fail` otherwise.
    fn require(&mut self, test: IntValue<'ctx>, fail: BasicBlock<'ctx>) -> Result<()> {
        let next = self.append_block("pattern.next");
        self.builder.build_conditional_branch(test, next, fail)?;
        self.builder.position_at_end(next);
        Ok(())
    }

    /// Whether a value of type `ty` may match a pattern, in this copy of the
    /// code.
    fn may_match(&self, ty: &CType, pattern: &Pattern) -> bool {
        // Nothing makes the variant.
        if super::unmade::variant_of(pattern).is_some_and(|variant| self.unmade.contains(variant)) {
            return false;
        }
        match (ty, &pattern.kind) {
            // Another class than the value's.
            (CType::Class(instance), PatternKind::Destructure { class, .. }) => {
                self.class_names.get(&class.name).copied() == Some(self.class_of(*instance))
            }
            // The items of a list that never has any (`[]`).
            (CType::List(element), PatternKind::List { before, after, .. }) => {
                **element != CType::Never || (before.is_empty() && after.is_empty())
            }
            (_, PatternKind::AnyOf(patterns)) => {
                patterns.iter().any(|item| self.may_match(ty, item))
            }
            _ => true,
        }
    }

    pub(super) fn lower_match(
        &mut self,
        subject: &Expression,
        arms: &[MatchArm],
        span: Span,
        used: bool,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        self.push_scope();
        let (value, _) = self.subject(subject)?;
        let mut covered = (false, false);
        let mut branches = Vec::new();
        let start_ownership = self.ownership();
        let mut ownership = Vec::new();
        for arm in arms {
            // An arm that can never run in this copy of the code: its bindings
            // have no values.
            if !self.may_match(&value.ty, &arm.pattern) {
                continue;
            }
            // The checker knows which arms above cover absence and failure
            // (`Failure(FileError { .. })` covers every failure).
            if let Some(&(none, failure)) = self.checked.match_covers.get(&arm.pattern.span) {
                covered = (covered.0 || none, covered.1 || failure);
            }
            let next = self.append_block("match.next");
            self.push_scope();
            let mut bindings = Vec::new();
            self.test_pattern(
                value.value,
                &value.ty,
                &arm.pattern,
                covered,
                next,
                &mut bindings,
            )?;
            let made = self.bind_matched(bindings)?;
            if let Some(guard) = &arm.guard {
                let test = self.lower(guard)?;
                match test.ty {
                    CType::Bool => {
                        let body = self.append_block("match.body");
                        let otherwise = if made.is_empty() {
                            next
                        } else {
                            self.append_block("match.guard.no")
                        };
                        self.builder.build_conditional_branch(
                            test.value.into_int_value(),
                            body,
                            otherwise,
                        )?;
                        if !made.is_empty() {
                            // The lists made for `..rest` end with the arm.
                            self.builder.position_at_end(otherwise);
                            let scope = self.state().scopes.last().expect("the arm's scope");
                            let lists: Vec<_> = scope
                                .iter()
                                .filter(|local| local.owned && made.contains(&local.name))
                                .map(|local| (local.value, local.ty.clone()))
                                .collect();
                            for (list, ty) in lists {
                                self.release(list, &ty)?;
                            }
                            self.builder.build_unconditional_branch(next)?;
                        }
                        self.builder.position_at_end(body);
                        // The arm runs only when its guard is true.
                        let mut narrowed = Vec::new();
                        super::lower::condition_names(guard, true, &mut narrowed);
                        self.narrow_names(&narrowed)?;
                    }
                    _ => {
                        return Err(CodegenError::new(
                            "code generation only supports `Bool` guards",
                            guard.span,
                        ));
                    }
                }
            } else {
                match &arm.pattern.kind {
                    PatternKind::None => covered.0 = true,
                    PatternKind::Failure(inner)
                        if matches!(
                            inner.kind,
                            PatternKind::Wildcard | PatternKind::Binding(_)
                        ) =>
                    {
                        covered.1 = true
                    }
                    _ => {}
                }
            }
            self.enter_branch(arm.body.span)?;
            if let ExpressionKind::Block(block) = &arm.body.kind {
                self.enter_branch(block.span)?;
            }
            self.state().tail = tail;
            if !matches!(arm.body.kind, ExpressionKind::Block(_)) {
                self.probe(arm.body.span.start)?;
            }
            let body = self.lower_expression(&arm.body, used)?;
            self.state().tail = false;
            self.pop_scope()?;
            branches.push(Branch {
                block: self.current_block(),
                value: body,
            });
            ownership.push(self.ownership());
            self.set_ownership(&start_ownership);
            self.builder.position_at_end(next);
        }
        // The checker made sure the arms cover every case.
        self.builder.build_unreachable()?;
        self.start_dead_block();
        self.join_ownership(&mut branches, &ownership)?;
        let result = self.finish_branches(branches, used, span)?;
        self.pop_scope()?;
        Ok(result)
    }
}
