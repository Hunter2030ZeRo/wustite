//! Offline compilation of a single complete guarded loop. Only the loader
//! allocates executable memory. The target VM always supplies register indices.
use super::{Active, Code, LIMIT, LoopStats, MAX_OPS, NumberCode, Plan, RegionId, WARMUP};
use crate::vm::{
    CodeBlock,
    jit::{
        compiler::{Image, NumberPlan, install_text, integer_text, isa},
        structure_map::Input,
    },
};

// Bump for changes to the bytecode, lowering, frame layouts or return convention.
// Linux x86-64 SysV only. All integral fields are little endian.
const MAGIC: &[u8; 8] = b"WIA64L\0\x08";
const FEATURES: usize = MAGIC.len() + 4 + 4;
const HEADER: usize = FEATURES + 1;
const MAX_TEXT: usize = 64 * 1024;

/// A failure preparing or installing an Inferno loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AotError {
    /// The requested region is not a supported loop.
    #[error("unsupported Inferno AOT loop")]
    Unsupported,
    /// The host cannot execute all instructions in this image.
    #[error("unsupported CPU features in Inferno AOT image")]
    UnsupportedCpu,
    /// The artifact has an invalid header, length or checksum.
    #[error("invalid or damaged Inferno AOT image")]
    InvalidImage,
    /// The code block or frame contract differs from the producer's.
    #[error("Inferno AOT image does not match the target loop")]
    Mismatch,
    /// Compilation, profiling or installation already started at this site.
    #[error("Inferno AOT requires a fresh loop site")]
    Busy,
    /// The system could not allocate or protect the executable mapping.
    #[error("could not install Inferno AOT text")]
    Mapping,
}

/// A position-independent Inferno loop and its bytecode compatibility record.
/// This object owns ordinary data, with no executable pages or VM addresses.
#[derive(Debug)]
pub struct InfernoAot {
    bytes: Vec<u8>,
    id: RegionId,
    text_start: usize,
}

enum LoopPlan {
    Integer(Plan),
    Number(Box<NumberPlan>),
}

impl LoopPlan {
    fn lower(block: &CodeBlock, input: Input<'_>) -> Option<Self> {
        if input.summary.instructions as usize > MAX_OPS + 2 {
            return None;
        }
        // An interior jump can count as a barrier even in an integer CFG.
        if let Some(plan) = Plan::read(input, block.register_count, None) {
            return Some(Self::Integer(plan));
        }
        if input.summary.barriers == 0 {
            return None;
        }
        NumberPlan::read(block, input, None)
            .map(Box::new)
            .map(Self::Number)
    }

    // Bytecode alone cannot distinguish Math.abs from Math.sqrt, or two
    // different code-unit literals. Bind all external names and literal slots
    // used by lowering to the image. No realm object or pointer is serialized.
    fn identity(&self, block: &CodeBlock, input: Input<'_>) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes());
        bytes.push(u8::from(matches!(self, Self::Number(_))));
        for value in [
            block.register_count,
            input.head,
            input.tail,
            input.end,
            LIMIT as u32,
        ] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend((block.bytecode.bytes.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&block.bytecode.bytes);
        if matches!(self, Self::Number(_)) {
            fn string(bytes: &mut Vec<u8>, value: &crate::JsString) {
                bytes.extend((value.len() as u64).to_le_bytes());
                for unit in value {
                    bytes.extend(unit.to_le_bytes());
                }
            }
            bytes.extend((block.ic.len() as u64).to_le_bytes());
            for site in &block.ic {
                string(&mut bytes, &site.name);
            }
            bytes.extend((block.bindings.len() as u64).to_le_bytes());
            for binding in &block.bindings {
                string(&mut bytes, binding.name());
            }
            for (i, c) in block.constants.iter().enumerate() {
                match c {
                    crate::vm::Constant::String(text) => {
                        bytes.push(0);
                        bytes.extend((i as u64).to_le_bytes());
                        string(&mut bytes, text);
                    }
                    crate::vm::Constant::ObjectLiteral(layout) => {
                        bytes.push(1);
                        bytes.extend((i as u64).to_le_bytes());
                        bytes.extend((layout.fields.len() as u64).to_le_bytes());
                        for (name, register) in &layout.fields {
                            string(&mut bytes, name);
                            bytes.extend(register.to_le_bytes());
                        }
                    }
                    _ => {}
                }
            }
        }
        bytes
    }
}

fn loop_input(block: &CodeBlock, id: RegionId) -> Option<Input<'_>> {
    let map = block.structure_map();
    map.loop_regions().get(id.0 as usize)?;
    map.input(id)
}

impl crate::Context {
    /// Disable runtime native compilation for the lifetime of this context.
    /// Only installed Inferno images can run. All other sites interpret,
    /// including previously compiled JIT loops and cached array callbacks.
    pub fn enable_inferno_aot_only(&mut self) {
        self.vm.inferno_aot_only = true;
    }

    // Native functions and resumed generators can enter via different frame
    // paths. Check the live stack so an installed block also covers callees.
    pub(crate) fn inferno_aot_only(&self) -> bool {
        self.vm.inferno_aot_only
            || self
                .vm
                .frames
                .iter()
                .rev()
                .any(|f| f.code_block.jit_profile.has_aot.get())
    }
}

impl CodeBlock {
    /// Compile a complete loop before calling the function. The region index
    /// follows the order of [`Self::loop_offsets`]. No profile is required.
    ///
    /// # Errors
    /// Returns [`AotError::Unsupported`] for unsupported bytecode or loop IDs.
    pub fn compile_inferno_aot(&self, id: RegionId) -> Result<InfernoAot, AotError> {
        let input = loop_input(self, id).ok_or(AotError::Unsupported)?;
        let plan = LoopPlan::lower(self, input).ok_or(AotError::Unsupported)?;
        let Image(text, required) = match &plan {
            LoopPlan::Integer(p) => integer_text(p),
            LoopPlan::Number(p) => p.inferno_text(),
        }
        .filter(|Image(t, _)| !t.is_empty() && t.len() <= MAX_TEXT)
        .ok_or(AotError::Unsupported)?;
        let mut bytes = MAGIC.to_vec();
        bytes.extend(id.0.to_le_bytes());
        bytes.extend((text.len() as u32).to_le_bytes());
        bytes.push(required);
        bytes.extend(plan.identity(self, input));
        let text_start = bytes.len();
        bytes.extend(text);
        bytes.extend(crc32fast::hash(&bytes).to_le_bytes());
        Ok(InfernoAot {
            bytes,
            id,
            text_start,
        })
    }
}

impl InfernoAot {
    /// Serialized native image. Protect it like a native executable.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reopen an image produced by [`CodeBlock::compile_inferno_aot`].
    ///
    /// # Safety
    /// The caller must ensure the native code and metadata came unmodified
    /// from this same trusted engine build. CRC checks only detect accidental
    /// damage. Loading attacker-controlled code can execute arbitrary instructions.
    ///
    /// # Errors
    /// Returns [`AotError::InvalidImage`] for malformed or corrupt records.
    pub unsafe fn from_trusted_bytes(bytes: Vec<u8>) -> Result<Self, AotError> {
        let (id, text_start) = Self::layout(&bytes)?;
        Ok(Self {
            bytes,
            id,
            text_start,
        })
    }

    // Parsing is safe on arbitrary bytes. Only the trusted constructor
    // grants permission to turn the resulting range into executable code.
    fn layout(bytes: &[u8]) -> Result<(RegionId, usize), AotError> {
        let invalid = AotError::InvalidImage;
        if bytes.len() < HEADER + 4 || !bytes.starts_with(MAGIC) {
            return Err(invalid);
        }
        let (payload, checksum) = bytes.split_at(bytes.len() - 4);
        if crc32fast::hash(payload).to_le_bytes() != checksum {
            return Err(invalid);
        }
        let id = RegionId(u32::from_le_bytes(
            bytes[8..12].try_into().map_err(|_| invalid)?,
        ));
        let len = u32::from_le_bytes(bytes[12..FEATURES].try_into().map_err(|_| invalid)?) as usize;
        if !(1..=MAX_TEXT).contains(&len) || payload.len() <= HEADER + len {
            return Err(invalid);
        }
        let text_start = payload.len() - len;
        Ok((id, text_start))
    }

    /// Install this loop before its first backedge. The VM still checks
    /// runtime limits, types and overflow. No optimizer or emitter runs here.
    /// A successful install disables tiering throughout this block and its
    /// dynamic callees. Uninstalled loops in that scope interpret.
    ///
    /// # Errors
    /// Rejects incompatible blocks and occupied sites. On failure no code
    /// is installed and the normal interpreter/JIT path remains available.
    pub fn install(&self, block: &CodeBlock) -> Result<(), AotError> {
        self.install_for_cpu(block, isa::host())
    }

    fn install_for_cpu(&self, block: &CodeBlock, available: u8) -> Result<(), AotError> {
        if self.bytes[FEATURES] & !available != 0 {
            return Err(AotError::UnsupportedCpu);
        }
        let input = loop_input(block, self.id).ok_or(AotError::Mismatch)?;
        let plan = LoopPlan::lower(block, input).ok_or(AotError::Mismatch)?;
        if self.bytes[HEADER..self.text_start] != plan.identity(block, input) {
            return Err(AotError::Mismatch);
        }
        let state = &block.jit_profile.states(block.structure_map.len())[self.id.0 as usize];
        if state.hits.get() != 0 || state.admitted_at.get() != 0 {
            return Err(AotError::Busy);
        }
        let text = &self.bytes[self.text_start..self.bytes.len() - 4];
        let page = install_text(text).ok_or(AotError::Mapping)?;
        let counters = LoopStats {
            aot_loaded: true,
            ..Default::default()
        };
        match plan {
            LoopPlan::Integer(plan) => {
                *state.inner.borrow_mut() = Some(Box::new(Active {
                    plan,
                    code: Code::Inferno(page),
                    stats: counters,
                    pressure: 0,
                    tried_region: true,
                    calibration: None,
                    linear_ns: 0,
                    tier_work: 0,
                    promotion: super::Promotion::default(),
                }));
            }
            LoopPlan::Number(plan) => {
                *state.number.borrow_mut() =
                    Some(Box::new(NumberCode::from_aot(*plan, page, &counters)));
            }
        }
        state.aot.set(true);
        block.jit_profile.has_aot.set(true);
        state.checked_number.set(true);
        state.cached_summary.set(Some(input.summary));
        state.admitted_at.set(1);
        state.hits.set(WARMUP);
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn reject_bad_layouts_before_mapping() {
    let mut bytes = MAGIC.to_vec();
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend([0, 0, 0]);
    bytes.extend(crc32fast::hash(&bytes).to_le_bytes());
    for n in 0..bytes.len() {
        assert_eq!(InfernoAot::layout(&bytes[..n]), Err(AotError::InvalidImage));
    }
    assert_eq!(InfernoAot::layout(&bytes), Ok((RegionId(0), HEADER + 1)));
    for i in 0..bytes.len() {
        bytes[i] ^= 1;
        assert_eq!(InfernoAot::layout(&bytes), Err(AotError::InvalidImage));
        bytes[i] ^= 1;
    }
    for len in [0u32, 2, u32::MAX] {
        bytes[12..FEATURES].copy_from_slice(&len.to_le_bytes());
        bytes.truncate(HEADER + 2);
        bytes.extend(crc32fast::hash(&bytes).to_le_bytes());
        assert_eq!(InfernoAot::layout(&bytes), Err(AotError::InvalidImage));
    }
}

#[test]
fn check_isa_before_installing_or_disabling_jit() {
    use crate::{Context, Source, builtins::function::OrdinaryFunction};
    for (expr, feature) in [
        ("i >>> n", isa::BMI2),
        ("~i & n", isa::BMI1),
        ("(i + 0.5) * n", isa::AVX),
    ] {
        let src = format!("(function(n){{let s=0;for(let i=0;i<n;i++)s+={expr};return s}})");
        let f = Context::default()
            .eval(Source::from_bytes(&src))
            .unwrap()
            .as_object()
            .unwrap();
        let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
        let block = fun.codeblock();
        let image = block.compile_inferno_aot(RegionId(0)).unwrap();
        assert_eq!(
            image.bytes[FEATURES] & feature,
            isa::host() & feature,
            "{expr}"
        );
        if image.bytes[FEATURES] != 0 {
            assert_eq!(
                image.install_for_cpu(block, 0),
                Err(AotError::UnsupportedCpu)
            );
            assert!(!block.jit_loop_stats().next().unwrap().aot_loaded);
        }
        image.install(block).unwrap();
    }
}
