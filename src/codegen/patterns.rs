//! `match` and patterns.

use super::lower::Branch;
use super::types::CType;
use super::{CodegenError, Generator, Result, Value};
use crate::source::Span;
use crate::syntax::*;
use inkwell::basic_block::BasicBlock;
use inkwell::values::{BasicValueEnum, IntValue};
use inkwell::{FloatPredicate, IntPredicate};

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
        bindings: &mut Vec<(String, Value<'ctx>)>,
    ) -> Result<()> {
        match &pattern.kind {
            PatternKind::Wildcard => Ok(()),
            PatternKind::Binding(name) => {
                let narrowed = self.strip(value, ty, covered.0, covered.1)?;
                bindings.push((name.clone(), narrowed));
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
        bindings: &mut Vec<(String, Value<'ctx>)>,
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
                    self.context.f64_type().const_float(*expected),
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
                        None => bindings.push((
                            field.name.name.clone(),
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

    /// Continues when `test` holds, jumps to `fail` otherwise.
    fn require(&mut self, test: IntValue<'ctx>, fail: BasicBlock<'ctx>) -> Result<()> {
        let next = self.append_block("pattern.next");
        self.builder.build_conditional_branch(test, next, fail)?;
        self.builder.position_at_end(next);
        Ok(())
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
            // An arm for another class than the value's, in this copy of the
            // code: it can never run, and its bindings have no values.
            if let (CType::Class(instance), PatternKind::Destructure { class, .. }) =
                (&value.ty, &arm.pattern.kind)
                && self.class_names.get(&class.name).copied() != Some(self.class_of(*instance))
            {
                continue;
            }
            // Nor one for a variant that nothing makes.
            if super::unmade::variant_of(&arm.pattern)
                .is_some_and(|variant| self.unmade.contains(variant))
            {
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
            for (name, bound) in bindings {
                self.bind(&name, bound.value, bound.ty, false);
            }
            if let Some(guard) = &arm.guard {
                let test = self.lower(guard)?;
                match test.ty {
                    CType::Bool => {
                        let body = self.append_block("match.body");
                        self.builder.build_conditional_branch(
                            test.value.into_int_value(),
                            body,
                            next,
                        )?;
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
