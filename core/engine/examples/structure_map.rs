//! Inspect static metadata without executing the function or enabling native code.
use boa_engine::{
    Context, Source,
    builtins::function::OrdinaryFunction,
    vm::structure_map::{BlockId, RegionId},
};
use std::io::{self, Write as _};

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    let ctx = &mut Context::default();
    let src = "(function sum(n){let x=0;for(let i=0;i<n;i++){x+=i;}return x;})";
    let object = ctx
        .eval(Source::from_bytes(src))
        .unwrap()
        .as_object()
        .unwrap();
    let function = object.downcast_ref::<OrdinaryFunction>().unwrap();
    let map = function.codeblock().structure_map();
    map.verify().unwrap();
    let len = map.blocks().last().map_or(0, |block| block.end);
    writeln!(
        out,
        "sum   {len} bytecode bytes   {} map bytes",
        map.storage_bytes()
    )?;
    writeln!(
        out,
        "{} instructions   {} blocks   {} edges   {} regions   {} operations   {} values",
        map.instruction_facts().len(),
        map.blocks().len(),
        map.edges().len(),
        map.regions().len(),
        map.operation_sites().len(),
        map.values().len()
    )?;
    for (i, b) in map.blocks().iter().enumerate() {
        write!(out, "B{i}  {:#06x}..{:#06x}", b.start, b.end)?;
        for e in map.successors(BlockId(
            u32::try_from(i).expect("block index must fit in BlockId"),
        )) {
            write!(out, "  {:?} -> B{}", e.kind, e.target.0)?;
        }
        writeln!(out)?;
    }
    for (i, r) in map.regions().iter().enumerate() {
        writeln!(
            out,
            "R{i}  {:?} {:#06x}..{:#06x}  {:?}  {} exits",
            r.kind,
            r.head,
            r.end,
            r.summary,
            map.exits(RegionId(
                u32::try_from(i).expect("region index must fit in RegionId")
            ))
            .count()
        )?;
    }
    for (i, f) in map.operation_sites().iter().enumerate() {
        writeln!(out, "S{i}  {f:?}")?;
    }
    for (i, v) in map.values().iter().enumerate() {
        writeln!(out, "V{i}  {v:?}")?;
    }
    Ok(())
}
