# Verdandi (Desktop Port)

- **Origin**: `Dorothy-ARM/Belldandy` (`E:\hoshi-english\components\verdandi`, commit `f81964f9`)
- **Licenses**:
  - Engine C++20 runtime (`components/verdandi`): **GPL-3.0-or-later** (per upstream `components/verdandi/README.md`)
  - Pinned ZipFA English model weights (`aloudreader/zipfa-english`): **Apache-2.0**
- **Pinned Model**: `verdandi-en-zipfa-v1-q8` (`verdandi-en-v1-q8.pack`, 10,898,176 bytes, SHA-256 `cdfafb9fbd5caa005b32be9b1b5c8ef968ec931faf7a38e37f52c4ef93b7f863`)
- **Desktop additions**:
  - `src/pack.cpp`: Windows UTF-8 -> UTF-16 `CreateFileW` with `FILE_SHARE_READ | FILE_SHARE_DELETE`.
  - `src/zipformer2.cpp`: MSVC `__restrict__` compatibility definition.
  - `src/kernels/gemm_x86_avx2.cpp`: Isolated x86_64 AVX2+FMA kernel (exact signed INT8×INT8->INT32 via `cvtepi8_epi16` + `madd_epi16` + `add_epi32`, runtime CPUID dispatch, safe scalar fallback on non-AVX2 CPUs).
