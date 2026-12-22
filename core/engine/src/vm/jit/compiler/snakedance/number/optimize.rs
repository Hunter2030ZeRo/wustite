//! Upper tiers keep the runtime's receiver and call guards. Only numerical
//! instructions, local tag proofs, and machine register placement change.
use super::{Checks, Executable, Image, Inst, Kernel, N, Plan, generate};

impl Executable {
    pub(super) fn upper(plan: &Plan, tier: usize) -> Option<Self> {
        let kernel = Kernel::baseline(plan);
        match tier {
            1 => Some(Self::Graviton(graviton(kernel)?.install()?)),
            #[cfg(feature = "jit-inferno")]
            2 => Some(Self::Inferno(inferno(kernel)?.install()?)),
            _ => None,
        }
    }

    #[cfg(feature = "jit-number-bench")]
    pub(super) fn pinned(plan: &Plan) -> Option<Self> {
        use std::sync::OnceLock;
        static BACKEND: OnceLock<String> = OnceLock::new();
        match BACKEND
            .get_or_init(|| {
                std::env::var("WUSTITE_NUMBER_BACKEND").unwrap_or_else(|_| "snakedance".into())
            })
            .as_str()
        {
            "snakedance" => Some(Self::SnakeDance(
                generate(&Kernel::baseline(plan))?.install()?,
            )),
            "graviton" => Self::upper(plan, 1),
            "inferno" => Self::upper(plan, 2),
            _ => None,
        }
    }
}

impl Inst {
    fn destination(self) -> Option<u8> {
        match self {
            Self::Boolean(d, _)
            | Self::CopyPrimitive(d, _)
            | Self::Compare(_, d, ..)
            | Self::CompareUnits(_, d, ..)
            | Self::Set(d, _)
            | Self::Move(d, _)
            | Self::Field(d, _)
            | Self::Index(d, ..)
            | Self::Math(_, d, ..)
            | Self::Rem(d, ..)
            | Self::Project(d, _) => Some(d),
            _ => None,
        }
    }
}

fn joins(ops: &[Inst]) -> u128 {
    let mut mask = 0;
    for &op in ops {
        if let Inst::Jump(t) | Inst::Truth(_, _, t) | Inst::Unless(_, _, _, t) = op
            && t != usize::MAX
        {
            mask |= 1 << t;
        }
    }
    mask
}

/// A successful input guard proves the slot numeric until overwritten or
/// joined with an unknown path. Preserve all object and record tag stores.
fn reduce_checks(kernel: Kernel<'_>, joins: u128) -> Box<[Checks]> {
    let mut checks: Box<[Checks]> = kernel.checks.into();
    let mut numeric = 0u16;
    for (i, check) in checks.iter_mut().enumerate() {
        if joins & (1 << i) != 0 {
            numeric = 0;
        }
        for input in &mut check.inputs {
            if let Some(s) = *input {
                if numeric & (1 << s) != 0 {
                    *input = None;
                }
                numeric |= 1 << s;
            }
        }
        if let Inst::CopyPrimitive(d, _) = kernel.ops[i] {
            numeric &= !(1 << d);
        }
        if let Some(tag) = check.tag {
            let d = kernel.ops[i].destination().expect("tagged definition");
            if tag == 0 {
                if numeric & (1 << d) != 0 {
                    check.tag = None;
                }
                numeric |= 1 << d;
            } else {
                numeric &= !(1 << d);
            }
        }
    }
    checks
}

fn graviton(kernel: Kernel<'_>) -> Option<Image> {
    let checks = reduce_checks(kernel, joins(kernel.ops));
    let mut ops = kernel.ops.to_vec();
    let prelude = hoist(kernel.width, &mut ops);
    generate(&Kernel {
        ops: &ops,
        checks: &checks,
        prelude: &prelude,
        ..kernel
    })
}

/// Use only spare XMM registers. A copy stays at the original definition:
/// untaken arms and zero-trip exits must still expose the incoming value.
fn hoist(width: usize, ops: &mut [Inst]) -> Vec<Inst> {
    let mut prelude = Vec::new();
    for op in ops {
        let (Inst::Set(dst, _) | Inst::Field(dst, _)) = *op else {
            continue;
        };
        let same = |other: &Inst| match (*op, *other) {
            (Inst::Set(_, a), Inst::Set(_, b)) => a == b,
            (Inst::Field(_, a), Inst::Field(_, b)) => a == b,
            _ => false,
        };
        let reg = if let Some(n) = prelude.iter().position(same) {
            (width + n) as u8
        } else {
            let n = width + prelude.len();
            if n >= N {
                continue;
            }
            let r = n as u8;
            prelude.push(match *op {
                Inst::Set(_, bits) => Inst::Set(r, bits),
                Inst::Field(_, k) => Inst::Field(r, k),
                _ => unreachable!(),
            });
            r
        };
        *op = Inst::Move(dst, reg);
    }
    prelude
}

#[cfg(feature = "jit-inferno")]
pub(super) fn inferno(kernel: Kernel<'_>) -> Option<Image> {
    let joins = joins(kernel.ops);
    let checks = reduce_checks(kernel, joins);
    let mut ops = kernel.ops.to_vec();
    let prelude = hoist(kernel.width, &mut ops);
    let mut reuse_index = 0;
    let mut eax = None;
    let mut available = [None; N];
    for (i, op) in ops.iter_mut().enumerate() {
        if joins & (1 << i) != 0 {
            available.fill(None);
            eax = None;
        }
        let Some(d) = op.destination() else { continue };
        // Strict IEEE: same opcode and operand order, no reassociation.
        if let Inst::Math(kind, _, a, b) = *op
            && let Some(s) = available.iter().position(|e| *e == Some((kind, a, b)))
        {
            *op = Inst::Move(d, s as u8);
        }
        for e in &mut available {
            if matches!(e, Some((_, a, b)) if *a == d || *b == d) {
                *e = None;
            }
        }
        available[d as usize] = match *op {
            Inst::Math(kind, _, a, b) if d != a && d != b => Some((kind, a, b)),
            _ => None,
        };
        // EAX can carry a proven exact nonnegative key to the next view.
        // Each view still has its own length check. Narrow and unsigned integer loads clobber EAX.
        eax = match *op {
            Inst::Index(_, view, key) => {
                if eax == Some(key) {
                    reuse_index |= 1 << i;
                }
                (key != d
                    && matches!(
                        kernel.arrays[view as usize].1,
                        super::Kind::F64
                            | super::Kind::F32
                            | super::Kind::I32
                            | super::Kind::Records(_)
                            | super::Kind::Column(_)
                    ))
                .then_some(key)
            }
            Inst::Rem(_, _, k) => (k as u32).is_power_of_two().then_some(d),
            Inst::Compare(..)
            | Inst::CompareUnits(..)
            | Inst::Boolean(..)
            | Inst::Set(..)
            | Inst::Math(super::O::Rem, ..) => None,
            Inst::Math(kind, ..) if kind.is_numeric_transform() => None,
            _ => eax.filter(|s| *s != d),
        };
    }
    generate(&Kernel {
        ops: &ops,
        checks: &checks,
        prelude: &prelude,
        cache_views: true,
        reuse_index,
        ..kernel
    })
}

#[cfg(all(test, feature = "jit-inferno"))]
#[test]
fn four_views_use_distinct_bases_and_reconvert_after_byte_load() {
    use super::{Frame, Kind, O, View};
    type Entry = unsafe extern "C" fn(*mut Frame) -> i32;
    let arrays = [
        (0, Kind::F64),
        (0, Kind::F32),
        (0, Kind::U8),
        (0, Kind::I32),
    ];
    let ops = [
        Inst::Unless(1, 0, false, usize::MAX),
        Inst::Index(2, 0, 0),
        Inst::Index(3, 1, 0),
        Inst::Index(4, 2, 0),
        Inst::Index(5, 3, 0),
        Inst::Math(O::Inc, 0, 0, 0),
    ];
    let checks = ops.map(|op| Checks::new(op, 0, 0, &arrays));
    let kernel = Kernel {
        slots: 6,
        width: 6,
        roots: 0,
        arrays: &arrays,
        ops: &ops,
        checks: &checks,
        prelude: &[],
        cache_views: false,
        reuse_index: 0,
    };
    let page = inferno(kernel).unwrap().install().unwrap();
    let doubles = [1.25f64, -0.0];
    let floats = [2.5f32, 3.5];
    let bytes = [7u8, 8];
    let integers = [10i32, -11];
    let mut frame = Frame::default();
    frame.values[1] = 2.;
    frame.views = [
        doubles.as_ptr().cast(),
        floats.as_ptr().cast(),
        bytes.as_ptr(),
        integers.as_ptr().cast(),
    ]
    .map(|data| View { data, len: 2 });
    // SAFETY: page implements the Number ABI. Each view points to two live
    // elements of the declared kind for the duration of this call.
    let count = unsafe { std::mem::transmute::<*const u8, Entry>(page.as_ptr())(&raw mut frame) };
    assert_eq!(count, 2);
    assert_eq!(frame.values[2].to_bits(), (-0.0f64).to_bits());
    assert_eq!(frame.values[3..6], [3.5, 8., -11.]);
}
