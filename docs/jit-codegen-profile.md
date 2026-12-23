# Where x86-64 loop execution spends cycles

Engine revision `fbdf233f`, Linux x86-64, Intel Core Ultra 9 185H, CPU 2.
These measurements cover pinned Number loops and two dense array callbacks.
They do not estimate an application-wide speedup or the cost of adaptive
tiering. No engine code changed during the investigation.

## Measurements

Median user-mode cycles per extra JavaScript iteration from five pairs of
fresh processes. Each pair subtracts the counters for 500,000 iterations
from those for 12,500,000 and divides by 12 million. This reduces fixed
startup and compiler costs but still includes repeated runtime work such
as polls, view setup and batch exits. Clock frequency was uncontrolled.

| Expression | SnakeDance | Graviton | Inferno |
|---|---:|---:|---:|
| `s=Math.imul(s+i,31)` | 18.52 | 18.25 | 18.20 |
| `s=(s+i)&65535` | 16.61 | 16.71 | 16.72 |
| `s+=(-17>>>i)+(i<<i)+(-123>>i)` | 10.86 | 10.65 | 10.68 |
| `s+=a[i&3]` | 7.37 | 7.27 | 7.22 |
| `s=s*0.99+i*0.01` | 6.05 | 6.03 | 6.18 |
| `s+=Math.sqrt(i)` | 7.60 | 6.14 | 6.10 |
| `s+=~i & n` | 6.17 | 6.07 | 4.85 |
| `s+=a[i%4]` | 8.44 | 3.67 | 2.13 |
| `s+=a[i%3]` | 10.77 | 3.99 | 2.05 |
| `s+=a.charCodeAt(i%5)` | 16.00 | 7.27 | 2.19 |

[All 300 runs](measurements/jit-codegen-counters-cpu2.csv) spent at least
99.99% of loop iterations in the selected tier, with zero bailouts. Reported
JIT time was below 1% of call time for every large run. Even the largest
median branch-miss delta was below 500 per million iterations. The tests
use predictable loops and tiny input arrays, so this tells us little about
unpredictable branches or cache misses on larger data sets.

## Priorities for the emitters

1. **Keep proven integer recurrences in general-purpose registers.**
   The three tiers retire roughly 46, 27 and 13 instructions per iteration
   for the imul case, yet all take about 18 cycles. Inferno's hot loop at
   offsets 0xa2–0xd5 converts the index to double, adds the previous result,
   truncates and checks the sum, multiplies by 31, then converts the result
   back to double for the next iteration. The next addition depends on
   this entire chain. See [Imul lowering](../core/engine/src/vm/jit/compiler/inferno/number/reduction.rs)
   and [word conversion](../core/engine/src/vm/jit/compiler/number/numeric.rs).
   The mask recurrence has a similar dependency. In both cases at least
   98.9% of sampled user cycles were in the JIT mapping. A first prototype
   should prove integral inputs and an exactly representable sum, prove
   truncation before other uses, and restore all live Number values on
   polls and exits. Preserve signed zero, nonfinite and overflow behavior.
2. **Carry masked-index range information to the load.** Both `i&3` and
   `i%4` select the same elements of the same four-element Float64Array for
   this nonnegative counter. Inferno retires 28.1 versus 6.1 instructions.
   The masked path converts both operands, converts the masked result to
   double, then [checks the index](../core/engine/src/vm/jit/compiler/number.rs)
   by round-tripping it through an integer again. It performs eight branches
   per iteration. The modulo path guards length at entry and uses one
   branch in the fast loop. The [reduction selector](../core/engine/src/vm/jit/compiler/inferno/number/reduction.rs)
   recognizes a positive constant remainder of the counter. Extend its
   proofs to nonnegative constant masks. Keep a bounds check when the mask
   can exceed the live view length. The two JS expressions are not generally
   interchangeable for negative or fractional inputs.
3. **Reuse checked integer operands across adjacent shifts.** Inferno
   emits three BMI2 shifts but six checked double-to-integer conversions,
   four for the same index and two for literals, plus three conversions
   back to double. There are 36 instructions and eight branches per
   iteration. Start with constants and reuse within one straight-line
   block, invalidating on definitions, clobbers and control-flow joins.
   SnakeDance can retain its one-pass emitter. Measure compilation overhead
   separately before adding analysis there.
4. **Respect arithmetic dependencies.** For square root, Graviton and
   Inferno retire 23.1 and 7.1 instructions respectively. The divider-active
   counter shows about six active cycles per iteration in both, close to
   the observed 6.14 and 6.10 total cycles. For the moving average, the
   multiply and add form an ordered recurrence in all three tiers. Reducing
   moves alone has limited promise here. Fusing or reassociating these
   operations can change JavaScript rounding.

### Reading the generated loop

The hot Inferno imul prefix below is from the JIT mapping, in Intel
syntax. The backedge takes the value in xmm5 straight back to the add.
The overflow check protects replay if truncation produces the sentinel.
Moving independent instructions around the loop cannot remove this chain.

```asm
a2: xorpd     xmm0,xmm0
a6: cvtsi2sd  xmm0,eax
aa: vaddsd    xmm1,xmm5,xmm0
ae: cvttsd2si r8,xmm1
b3: cmp       r8,0x1
b7: jo        0xec
bd: imul      r8d,r8d,0x1f
c4: xorpd     xmm0,xmm0
c8: cvtsi2sd  xmm0,r8d
cd: movapd    xmm5,xmm0
d1: inc       eax
d3: cmp       eax,edx
d5: jb        0xa2
```

The masked load first produces a usable unsigned integer in EAX, then
immediately converts and rechecks it. This excerpt ends before the
nonnegative and length checks.

```asm
7d: and       eax,edx
7f: cvtsi2sd  xmm7,eax
83: cvttsd2si eax,xmm7
87: cvtsi2sd  xmm15,eax
8c: ucomisd   xmm15,xmm7
91: jp        0xfa
97: jne       0xfa
```

By comparison, after its entry guards the modulo-four prefix uses
the wrapped index directly.

```asm
cc: movsd xmm0,QWORD PTR [r9+rax*8]
d2: addsd xmm3,xmm0
d6: inc   eax
d8: and   eax,0x3
dd: dec   edx
df: jne   0xcc
```

### Independent representation control

The [C control](../benches/word_recurrence.c) uses the same bounded inputs
and returns the same two results as the JavaScript loops at 45 million
iterations. It omits all VM work. Median cycles per iteration from
[five runs](measurements/jit-word-control-cpu2.csv) were 16.24 for a double
accumulator and 2.03 for a word accumulator with the mask, and 17.17 and
3.05 with multiplication. GCC also chose shift/subtract for multiplication
by 31. This supports testing word representations in the compiler. It does
not give an expected JIT speedup or isolate the cost of a single opcode.

### AOT scope

The large inputs matched the interpreter and trusted Inferno AOT results
in separate processes. AOT reported zero JIT time and zero bailouts.
The v5 text was byte-identical to the pinned Inferno JIT image for nine of
ten cases. For `charCodeAt`, the two loads used a byte with scale one in
the JIT and a 16-bit word with scale two in AOT. The [cold plan](../core/engine/src/vm/jit/compiler/number/text.rs)
accepts UTF-16 and widens Latin-1 at batch entry. The loop findings apply
to the shared text. Installation and widening costs were not benchmarked.

## Array callbacks

[Three sampling runs](measurements/jit-codegen-samples-cpu2.csv) per case
used 65,535 dense elements and the pinned Inferno callback path. Median
shares of all user-mode cycle samples, including unresolved samples, were

| Workload | JIT mapping | Array::publish_numbers | Zero IP |
|---|---:|---:|---:|
| 2,500 maps | 15.4% | 55.4% | 9.9% |
| 6,000 reductions | 92.4% | 0% | 0.2% |

The [callback](../core/engine/src/vm/jit/compiler/number/array.rs) writes
a private Vec of doubles. [Publication](../core/engine/src/builtins/array/mod.rs)
collects this into [ThinVec storage](../core/engine/src/object/property_map.rs).
Perf annotation placed the dominant samples in the scalar loop loading
and storing individual doubles and updating the destination length.
Investigate constructing the final dense buffer directly, retaining the
species, extensibility, shape, empty-storage and length checks. Ordered
reduce keeps the accumulator in the kernel and has a different bottleneck.
Samples are statistical, can skid across instructions, and exclude kernel
time. They do not measure the wall time saved by removing a copy.

## Reproduction

Use an Intel P-core exposing the listed perf events. The driver rejects
multiplexed counters below 99.9% running time. The long interpreter check
was run separately for these data. The flag below runs it in the driver.

```bash
CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_LTO=false \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo build --locked --release \
  -p boa_engine --example inferno_aot --features inferno-aot,jit-number-bench
bin=target/release/examples/inferno_aot
python3 -B benches/profile_codegen.py "$bin" --verify-long > counters.csv
python3 -B benches/profile_codegen.py --summarize counters.csv
gcc -O3 -march=native -fno-unroll-loops -ffp-contract=off -fno-tree-vectorize \
  benches/word_recurrence.c -o /tmp/word_recurrence
for mode in 0 1 2 3; do
  taskset -c 2 perf stat -r 5 -e cpu_core/cycles/u,cpu_core/instructions/u \
    /tmp/word_recurrence "$mode" 45000000
done
```

Use the following ordinary function expressions in `map.js` and `reduce.js`
respectively. For the scalar sampling runs use the driver's sources and
45 million iterations. Use a fresh process for each sample run.

```js
(function(n){let a=Array(65535).fill(1.25),s=0;for(let i=0;i<n;i++)s+=a.map(x=>x*1.5+3)[65534];return s})
(function(n){let a=Array(65535).fill(1.25),s=0;for(let i=0;i<n;i++)s+=a.reduce((x,y)=>x+y,0);return s})
```

```bash
taskset -c 2 perf record -e cpu_core/cycles/u -c 60013 -o map.data \
  env WUSTITE_NUMBER_BACKEND=inferno "$bin" jit map.js 2500
perf script -i map.data -F ip,sym,dso
perf annotate --stdio -i map.data --symbol='<boa_engine::builtins::array::Array>::publish_numbers'
```

The pinned outer loop counters do not include callback iterations.
Check executable anonymous mappings with `perf script --show-mmap-events`
and group sample IPs in the JIT mapping (reported here as `/tmp/perf-<tid>.map`).
Inspect generated text separately from timing runs. For these single-loop
cases GDB captured the 4 KiB JIT page when the benchmark switched its
protection to executable. Disassemble with
`objdump -D -b binary -m i386:x86-64 -Mintel` and distinguish the optimized
prefix loop from the checked loop that follows it. For the matching AOT
images read the little-endian text length from bytes 12–15 and take that
many bytes immediately before the four-byte checksum.
