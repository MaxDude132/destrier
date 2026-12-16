//! Calls of C functions declared in `foreign` blocks.

use super::{Generator, Result, Value};
use crate::source::Span;
use crate::syntax::ForeignCall;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn lower_foreign(&mut self, call: &ForeignCall, span: Span) -> Result<Value<'ctx>> {
        let _ = (call, span);
        todo!("foreign calls")
    }
}
