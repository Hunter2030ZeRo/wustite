use crate::{
    Context, JsString,
    builtins::OrdinaryObject,
    object::shape::shared_shape::{WeakSharedShape, template::ObjectTemplate},
    property::{Attribute, PropertyKey},
    vm::{
        Constant,
        opcode::{IndexOperand, Operation, RegisterOperand},
    },
};
use boa_gc::{Finalize, GcRefCell, Trace};

/// `StoreEmptyObject` implements the Opcode Operation for `Opcode::StoreEmptyObject`
///
/// Operation:
///  - Store empty object `{}` in dst.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StoreEmptyObject;

impl StoreEmptyObject {
    #[inline(always)]
    pub(crate) fn operation(dst: RegisterOperand, context: &mut Context) {
        let o = context
            .intrinsics()
            .templates()
            .ordinary_object()
            .create(OrdinaryObject, Vec::default());
        context.vm.set_register(dst.into(), o.into());
    }
}

impl Operation for StoreEmptyObject {
    const NAME: &'static str = "StoreEmptyObject";
    const INSTRUCTION: &'static str = "INST - StoreEmptyObject";
    const COST: u8 = 1;
}

/// Names and source registers are immutable. Keep only a weak reference to
/// the final shape so the code block cannot retain another realm.
#[derive(Debug, Trace, Finalize)]
pub(crate) struct LiteralLayout {
    pub(crate) fields: Box<[(JsString, u32)]>,
    cached: GcRefCell<Option<WeakSharedShape>>,
}

impl LiteralLayout {
    pub(crate) fn new(fields: Vec<(JsString, u32)>) -> Self {
        Self {
            fields: fields.into_boxed_slice(),
            cached: GcRefCell::default(),
        }
    }

    pub(crate) fn template(&self, context: &Context) -> ObjectTemplate {
        let intrinsics = context.intrinsics();
        if let Some(shape) = self
            .cached
            .borrow()
            .as_ref()
            .and_then(WeakSharedShape::upgrade)
            && shape.has_prototype(&intrinsics.constructors().object().prototype())
        {
            return ObjectTemplate::new(&shape);
        }
        let mut template = intrinsics.templates().ordinary_object().clone();
        for (name, _) in &self.fields {
            template.property(PropertyKey::String(name.clone()), Attribute::all());
        }
        *self.cached.borrow_mut() = Some(template.shape().into());
        template
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StoreObjectLiteral;

impl StoreObjectLiteral {
    pub(crate) fn operation((dst, index): (RegisterOperand, IndexOperand), context: &mut Context) {
        let Constant::ObjectLiteral(layout) =
            &context.vm.frame().code_block().constants[usize::from(index)]
        else {
            unreachable!("expected a literal layout")
        };
        let obj = layout.template(context).create_record(
            layout
                .fields
                .iter()
                .map(|(_, src)| context.vm.get_register(*src as usize).clone()),
        );
        context.vm.set_register(dst.into(), obj.into());
    }
}

impl Operation for StoreObjectLiteral {
    const NAME: &'static str = "StoreObjectLiteral";
    const INSTRUCTION: &'static str = "INST - StoreObjectLiteral";
    const COST: u8 = 5;
}
