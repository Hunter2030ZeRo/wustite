//! Portable scheduling hints. No executable text, addresses, JS values,
//! trusted type assertions or externally supplied offsets enter the VM.
use super::RegionId;
use crate::vm::CodeBlock;

const MAGIC: &[u8; 8] = b"WUSTPR\0\x01";
const RECORD: usize = 5 * 8;
const HOT: u64 = 4096;

/// Failure loading a data-only JIT execution profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    /// Unknown format, truncated data or checksum failure.
    #[error("invalid JIT profile")]
    Invalid,
    /// Different engine, bytecode, property names or loop layout.
    #[error("JIT profile does not match this code block")]
    Mismatch,
    /// Import is allowed only once, before AOT installation or JIT execution.
    #[error("loop profiling already started")]
    Busy,
}

fn identity(block: &CodeBlock) -> Vec<u8> {
    let mut data = MAGIC.to_vec();
    data.extend(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes());
    data.extend(block.register_count.to_le_bytes());
    data.extend((block.bytecode.bytes.len() as u64).to_le_bytes());
    data.extend_from_slice(&block.bytecode.bytes);
    data.extend((block.ic.len() as u64).to_le_bytes());
    for site in &block.ic {
        data.extend((site.name.len() as u64).to_le_bytes());
        for unit in &site.name {
            data.extend(unit.to_le_bytes());
        }
    }
    data.extend((block.loop_offsets().len() as u64).to_le_bytes());
    for (head, tail, exit) in block.loop_offsets() {
        data.extend(head.to_le_bytes());
        data.extend(tail.to_le_bytes());
        data.extend(exit.to_le_bytes());
    }
    data
}

impl CodeBlock {
    /// Encode this execution's committed work, guard failures and side exits.
    /// The caller chooses the cache location. The record includes bytecode.
    #[must_use]
    pub fn export_jit_profile(&self) -> Vec<u8> {
        let mut data = identity(self);
        for stats in self.jit_loop_stats() {
            for value in stats
                .iterations
                .into_iter()
                .chain([stats.bailouts, stats.side_exits])
            {
                data.extend(value.to_le_bytes());
            }
        }
        data.extend(crc32fast::hash(&data).to_le_bytes());
        data
    }

    /// Seed first-backedge admission and return hot AOT candidates in order
    /// of prior work. Every candidate still requires fresh lowering and guards.
    /// The previous run's counters are never credited to this execution.
    ///
    /// # Errors
    /// Returns [`ProfileError`] on busy sites, corruption or a different block.
    /// All validation completes before any hint is installed.
    pub fn import_jit_profile(&self, bytes: &[u8]) -> Result<Vec<RegionId>, ProfileError> {
        if self.jit_profile.sites.get().is_some() {
            return Err(ProfileError::Busy);
        }
        let Some(payload) = bytes.len().checked_sub(4) else {
            return Err(ProfileError::Invalid);
        };
        let (data, checksum) = bytes.split_at(payload);
        if !data.starts_with(MAGIC) || crc32fast::hash(data).to_le_bytes() != checksum {
            return Err(ProfileError::Invalid);
        }
        let id = identity(self);
        let records = data
            .strip_prefix(id.as_slice())
            .ok_or(ProfileError::Mismatch)?;
        let count = self.loop_offsets().len();
        if count.checked_mul(RECORD) != Some(records.len()) {
            return Err(ProfileError::Invalid);
        }
        let mut hot = Vec::new();
        for (i, record) in records.as_chunks::<RECORD>().0.iter().enumerate() {
            let mut work = 0u64;
            for tier in record[..24].as_chunks::<8>().0 {
                work = work.saturating_add(u64::from_le_bytes(*tier));
            }
            if work >= HOT && record[24..].iter().all(|&b| b == 0) {
                hot.push((std::cmp::Reverse(work), i));
            }
        }
        hot.sort_unstable();
        let states = self.jit_profile.states(count);
        Ok(hot
            .into_iter()
            .map(|(_, i)| {
                states[i].profiled_hot.set(true);
                RegionId(i as u32)
            })
            .collect())
    }
}
