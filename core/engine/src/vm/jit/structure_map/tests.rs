use super::*;
use crate::{
    Context, Source,
    builtins::function::OrdinaryFunction,
    vm::opcode::{BytecodeEmitter, RegisterOperand},
};
use std::rc::Rc;

fn compile(src: &str) -> Rc<StructureMap> {
    let ctx = &mut Context::default();
    let f = ctx
        .eval(Source::from_bytes(src))
        .unwrap()
        .as_object()
        .unwrap();
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    let map = Rc::new(fun.codeblock().structure_map().clone());
    map.verify().unwrap();
    map
}

#[test]
fn empty_and_sparse_byte_offsets() {
    StructureMap::default().verify().unwrap();
    let map = compile("(function(n){return n+1;})");
    assert!(map.instruction_fact(0).is_some());
    assert!(map.instruction_fact(1).is_none());
    assert_eq!(map.block_by_pc(1), Some(BlockId(0)));
    assert_eq!(map.block_by_pc(map.blocks().last().unwrap().end), None);
    assert!(map.instruction_fact(u32::MAX).is_none());
    assert!(map.region_instructions(RegionId(u32::MAX)).is_none());
    assert!(
        map.values()
            .iter()
            .any(|v| matches!(v.origin, ValueOrigin::Argument(0)) && v.ty == Fact::Unknown)
    );
}

#[test]
fn loop_and_branch_share_entry_and_exit() {
    let map = compile("(function(n){let i=0;while(i<n)i++;return i;})");
    let site = &map.loop_regions()[0];
    let id = map.loop_by_tail(site.tail).unwrap();
    assert_eq!(map.regions_by_entry_pc(site.head).count(), 2);
    assert_eq!(site.summary.operations, 2);
    assert_eq!(site.summary.barriers, 0);
    assert_eq!(map.exits(id).count(), 1);
    let e = map.exits(id).next().unwrap();
    assert_eq!(e.kind, EdgeKind::Taken);
    assert_eq!(Some(e.target), map.block_by_pc(site.end));
    assert!(map.predecessors(e.target).any(|incoming| incoming == e));
    assert!(
        map.predecessors(map.block_by_pc(site.head).unwrap())
            .any(|e| e.kind == EdgeKind::Jump)
    );
}

#[test]
fn nested_regions_and_calls_are_counted_once_per_interval() {
    let map = compile("(function(n,f){for(let i=0;i<n;i++){for(let j=0;j<n;j++){f(j);}}})");
    let loops = map.loop_regions();
    assert_eq!(loops.len(), 2);
    assert!(loops[1].head < loops[0].head && loops[0].end < loops[1].end);
    for r in loops {
        assert_eq!(r.summary.calls, 1);
        assert!(r.summary.barriers > 0);
    }
    assert!(loops[1].summary.instructions > loops[0].summary.instructions);
}

#[test]
fn block_local_proofs_stop_at_joins_and_calls() {
    let mut b = BytecodeEmitter::new();
    let r = RegisterOperand::new;
    b.emit_store_one(r(0));
    b.emit_move(r(1), r(0));
    b.emit_add(r(2), r(0), r(1));
    let branch = b.next_opcode_location();
    b.emit_jump_if_true(Address::new(0), r(1));
    b.emit_store_zero(r(0));
    let join = b.next_opcode_location();
    b.patch_jump(branch, join);
    b.emit_move(r(1), r(0));
    b.emit_store_one(r(0));
    b.emit_call(0u32.into());
    b.emit_move(r(2), r(0));
    b.emit_return();
    let map = StructureMapBuilder::default().finish(&b.into_bytecode(), 3, &[]);
    assert_eq!(map.values()[1].ty, Fact::Proven(SlotType::Int32));
    assert_eq!(map.values()[2].ty, Fact::Proven(SlotType::Int32));
    assert_eq!(map.values()[2].int32.unwrap().singleton(), Some(2));
    assert_eq!(map.operation_sites()[0].lhs.value, Some(ValueId(0)));
    assert_eq!(
        map.operation_sites()[0].rhs.unwrap().value,
        Some(ValueId(1))
    );
    assert_eq!(map.values()[4].ty, Fact::Unknown);
    assert_eq!(map.values()[6].ty, Fact::Unknown);
    assert_eq!(map.values()[4].int32, None);
    assert_eq!(map.values()[6].int32, None);
}

#[test]
fn handlers_tables_and_suspensions() {
    let map = compile("(function(n){try{if(n)throw n;return 1;}catch(e){return 2;}finally{n++;}})");
    assert!(map.edges().iter().any(|e| e.kind == EdgeKind::Exception));
    assert!(map.edges().iter().any(|e| e.kind == EdgeKind::Table));
    let gen_map = compile("(function*(){yield 1;yield 2;})");
    assert!(gen_map.edges().iter().any(|e| e.kind == EdgeKind::Resume));
    for b in gen_map.blocks() {
        let id = gen_map.block_by_pc(b.start).unwrap();
        if gen_map
            .successors(id)
            .iter()
            .any(|e| e.kind == EdgeKind::Table)
        {
            assert!(
                gen_map
                    .successors(id)
                    .iter()
                    .any(|e| e.kind == EdgeKind::Fallthrough)
            );
        }
    }
}

#[test]
fn verifier_detects_corrupt_edges_and_definitions() {
    let mut map = (*compile("(function(n){while(n<10)n++;return n;})")).clone();
    map.incoming[0] = u32::MAX;
    assert!(map.verify().is_err());
    let mut map = (*compile("(function(){return 12;})")).clone();
    map.values[0].register = u32::MAX;
    assert!(map.verify().is_err());
}

#[test]
fn immutable_facts_survive_execution_and_clone() {
    let ctx = &mut Context::default();
    let f = ctx
        .eval(Source::from_bytes(
            "(function(n){let i=0;while(i<n)i++;return i;})",
        ))
        .unwrap()
        .as_object()
        .unwrap();
    let before = f
        .downcast_ref::<OrdinaryFunction>()
        .unwrap()
        .codeblock()
        .structure_map()
        .clone();
    f.call(&crate::JsValue::undefined(), &[2048.into()], ctx)
        .unwrap();
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    let code = fun.codeblock();
    assert_eq!(code.structure_map(), &before);
    let copy = code.clone();
    assert!(Rc::ptr_eq(&code.structure_map, &copy.structure_map));
    #[cfg(all(
        feature = "snakedance",
        target_arch = "x86_64",
        target_os = "linux",
        not(feature = "fuzz")
    ))]
    {
        assert!(code.jit_loop_stats().next().unwrap().iterations[0] > 0);
        assert_eq!(copy.jit_loop_stats().next().unwrap().iterations, [0; 3]);
    }
}

#[test]
fn resolve_leaf_and_call_without_crossing_control_edges() {
    let m = compile("(function(f,n){let s=0;for(let i=0;i<n;i++)s+=f(i);return s;})");
    let c = m.unary_call(RegionId(0)).unwrap();
    let facts = m.region_instructions(RegionId(0)).unwrap();
    assert_eq!(facts[c.callee_at].action, Action::Push(c.callee));
    assert_eq!(facts[c.result_at - 1].action, Action::CallOne);
    assert_eq!(facts[c.result_at].action, Action::Pop(c.result));
    assert!(compile("(o=>o.x*1.2+o.y)").leaf_expression().is_some());
    for src in ["(o=>o.x++)", "(x=>x?1:2)", "(x=>f(x))", "(x=>x+free)"] {
        assert!(compile(src).leaf_expression().is_none(), "{src}");
    }
    for src in [
        "(function(f,n){for(let i=0;i<n;i++){if(i<5)f(i);}})",
        "(function(f,n){for(let i=0;i<n;i++){f(f(i));}})",
    ] {
        assert!(compile(src).unary_call(RegionId(0)).is_none());
    }
}

#[test]
fn binary_calls_retain_both_argument_pushes() {
    let m = compile("(function(f,n){let s=0;for(let i=0;i<n;i++)s+=f(i+1,i*2);return s;})");
    let c = m.leaf_call(RegionId(0)).unwrap();
    let facts = m.region_instructions(RegionId(0)).unwrap();
    assert!(m.unary_call(RegionId(0)).is_none());
    assert_eq!(facts[c.first_at].action, Action::Push(c.argument));
    assert_eq!(
        facts[c.result_at - 2].action,
        Action::Push(c.second.unwrap())
    );
    assert_eq!(facts[c.result_at - 1].action, Action::CallTwo);
}

#[test]
fn ternary_calls_preserve_push_sites() {
    let m = compile("(function(f,n){let s=0;for(let i=0;i<n;i++)s+=f(i+1,i*2,i-5);return s;})");
    let c = m.leaf_call(RegionId(0)).unwrap();
    let facts = m.region_instructions(RegionId(0)).unwrap();
    assert!(m.unary_call(RegionId(0)).is_none());
    assert_eq!(facts[c.first_at].action, Action::Push(c.argument));
    assert_eq!(
        facts[c.second_at.unwrap()].action,
        Action::Push(c.second.unwrap())
    );
    assert_eq!(
        facts[c.result_at - 2].action,
        Action::Push(c.third.unwrap())
    );
    assert_eq!(facts[c.result_at - 1].action, Action::CallThree);
    let m = compile("(function(f,n){let s=0;for(let i=0;i<n;i++)s+=f(i,i,i,i);return s;})");
    assert!(m.leaf_call(RegionId(0)).is_none());
}

#[test]
fn integer_evidence_is_definition_local_and_preserves_js_boundaries() {
    let mut b = BytecodeEmitter::new();
    let r = RegisterOperand::new;
    b.emit_store_int32(r(1), 7);
    b.emit_bit_and(r(2), r(0), r(1));
    b.emit_move(r(3), r(2));
    b.emit_add(r(2), r(3), r(1));
    b.emit_store_int32(r(1), i32::MAX);
    b.emit_add(r(2), r(1), r(2)); // overflow
    b.emit_store_double(r(1), -0.0);
    b.emit_store_double(r(1), 1.25);
    b.emit_store_double(r(1), 42.);
    b.emit_store_zero(r(2));
    b.emit_neg(r(2));
    b.emit_store_int32(r(1), -1);
    b.emit_store_zero(r(2));
    b.emit_mul(r(3), r(1), r(2)); // -0
    b.emit_unsigned_shift_right(r(3), r(1), r(2)); // u32::MAX
    b.emit_store_one(r(2));
    b.emit_unsigned_shift_right(r(3), r(0), r(2));
    b.emit_bit_and(r(3), r(0), r(4)); // could be BigInt
    b.emit_to_int32(r(0), r(0));
    b.emit_return();
    let map = StructureMapBuilder::default().finish(&b.into_bytecode(), 5, &[]);
    let range = |i: usize| map.values()[i].int32.map(|r| (r.min, r.max));
    assert_eq!(range(1), Some((0, 7)));
    assert_eq!(range(2), Some((0, 7)));
    assert_eq!(range(3), Some((7, 14)));
    assert_eq!(range(8), Some((42, 42)));
    assert_eq!(range(16), Some((0, i32::MAX)));
    assert_eq!(range(18), Some((i32::MIN, i32::MAX)));
    for i in [5, 6, 7, 10, 13, 14, 17] {
        assert_eq!(range(i), None, "definition {i}");
        assert_ne!(map.values()[i].ty, Fact::Proven(SlotType::Int32));
    }
}
