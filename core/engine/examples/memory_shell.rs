//! Minimal synchronous host for `benches/compare_memory.py`.
use boa_engine::{Context, Source};
use std::{
    error::Error,
    io::{self, Write},
    path::PathBuf,
};

fn main() -> Result<(), Box<dyn Error>> {
    let path = PathBuf::from(std::env::args_os().nth(1).ok_or("expected a script")?);
    let mut context = Context::default();
    let result = context.eval(Source::from_filepath(&path)?)?;
    let checksum = result.as_number().ok_or("expected a numeric checksum")?;
    writeln!(io::stdout(), "ready {checksum}")?;
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    // Keep the realm and any retained workload data live through the sample.
    drop(context);
    Ok(())
}
