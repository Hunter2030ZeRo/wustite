//! Report allocation and loop counters for a script. DUMP prints bytecode, FIXED selects fixed promotion.
#![allow(clippy::print_stdout)]
#![cfg_attr(
    not(all(target_arch = "x86_64", target_os = "linux")),
    allow(unused_imports)
)]
#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() {}
use boa_engine::{Context, Script, Source};
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = std::env::args().nth(1).ok_or("expected a script path")?;
    let ctx = &mut Context::default();
    let script = Script::parse(Source::from_filepath(file.as_ref())?, None, ctx)?;
    let block = script.codeblock(ctx)?;
    if std::env::var_os("DUMP").is_some() {
        println!("{block}");
    }
    if std::env::var_os("FIXED").is_some() {
        let _ = block.set_jit_promotion_policy(boa_engine::vm::PromotionPolicy::Fixed);
    }
    boa_gc::reset_stats();
    let start = std::time::Instant::now();
    let v = script.evaluate(ctx)?;
    let t = start.elapsed();
    let s = boa_gc::stats();
    println!(
        "value {} time {:?} GC {} {:?}, nonroots {:?} mark {:?} remark {:?} sweep {:?}, allocated {} {}",
        v.display(),
        t,
        s.collections,
        s.total_time,
        s.trace_non_roots_time,
        s.mark_time,
        s.remark_time,
        s.sweep_time,
        s.objects_allocated,
        s.total_bytes_allocated
    );
    for s in block.jit_loop_stats() {
        println!("typed reads {:?}", s.native_typed_reads);
        println!(
            "record stores {:?} reads {:?}",
            s.native_records, s.native_record_reads
        );
        println!(
            "tiers {:?} mixed {} num {} trace {} exits {} bail {} decodes {} admitted {}",
            s.iterations,
            s.mixed_iterations,
            s.number_iterations,
            s.trace_iterations,
            s.side_exits,
            s.bailouts,
            s.region_decodes,
            s.admitted_at
        );
    }
    Ok(())
}
