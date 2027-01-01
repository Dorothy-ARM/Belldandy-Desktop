#include "gemm.h"

#if defined(__x86_64__) || defined(_M_X64)

#include <immintrin.h>

#include <algorithm>
#include <cmath>
#include <cstddef>
#include <cstdint>

namespace verdandi {

namespace {

inline float hsum256_ps(__m256 v) {
    __m128 lo = _mm256_castps256_ps128(v);
    __m128 hi = _mm256_extractf128_ps(v, 1);
    __m128 sum = _mm_add_ps(lo, hi);
    __m128 shuf = _mm_movehdup_ps(sum);
    sum = _mm_add_ps(sum, shuf);
    shuf = _mm_movehl_ps(shuf, sum);
    sum = _mm_add_ss(sum, shuf);
    return _mm_cvtss_f32(sum);
}

inline int32_t hsum256_epi32(__m256i v) {
    __m128i lo = _mm256_castsi256_si128(v);
    __m128i hi = _mm256_extracti128_si256(v, 1);
    __m128i sum = _mm_add_epi32(lo, hi);
    sum = _mm_add_epi32(sum, _mm_shuffle_epi32(sum, _MM_SHUFFLE(1, 0, 3, 2)));
    sum = _mm_add_epi32(sum, _mm_shuffle_epi32(sum, _MM_SHUFFLE(2, 3, 0, 1)));
    return _mm_cvtsi128_si32(sum);
}

inline float hmax256_ps(__m256 v) {
    __m128 lo = _mm256_castps256_ps128(v);
    __m128 hi = _mm256_extractf128_ps(v, 1);
    __m128 m = _mm_max_ps(lo, hi);
    m = _mm_max_ps(m, _mm_movehdup_ps(m));
    m = _mm_max_ps(m, _mm_movehl_ps(m, m));
    return _mm_cvtss_f32(m);
}

}  // namespace

void quantize_rows_sym_i8_avx2(
    const float* X,
    int32_t M,
    int32_t K,
    int8_t* Xq,
    float* Xs) {
    const __m256 sign_mask = _mm256_set1_ps(-0.0f);
    for (int32_t m = 0; m < M; ++m) {
        const float* row = X + static_cast<size_t>(m) * K;
        __m256 vmax = _mm256_setzero_ps();
        int32_t k = 0;
        for (; k + 8 <= K; k += 8) {
            __m256 v = _mm256_loadu_ps(row + k);
            __m256 av = _mm256_andnot_ps(sign_mask, v);
            vmax = _mm256_max_ps(vmax, av);
        }
        float max_abs = hmax256_ps(vmax);
        for (; k < K; ++k) {
            float a = std::fabs(row[k]);
            if (a > max_abs) max_abs = a;
        }
        const float scale = (max_abs > 0.0f) ? (max_abs / 127.0f) : 1.0f;
        const float inv = (max_abs > 0.0f) ? (127.0f / max_abs) : 0.0f;
        Xs[m] = scale;
        int8_t* dst = Xq + static_cast<size_t>(m) * K;
        // Use exact lrintf scalar rounding on the tiny quantization loop so quantized rows
        // match scalar quantization bit-for-bit regardless of MXCSR rounding mode.
        for (int32_t j = 0; j < K; ++j) {
            int32_t q = static_cast<int32_t>(std::lrintf(row[j] * inv));
            if (q > 127) q = 127;
            else if (q < -127) q = -127;
            dst[j] = static_cast<int8_t>(q);
        }
    }
}

void linear_fp32_avx2(
    const float* X,
    int32_t M,
    int32_t K,
    const float* W,
    const float* bias,
    float* Y,
    int32_t N) {
    for (int32_t m = 0; m < M; ++m) {
        const float* xrow = X + static_cast<size_t>(m) * K;
        float* yrow = Y + static_cast<size_t>(m) * N;
        int32_t n = 0;
        for (; n + 4 <= N; n += 4) {
            const float* w0 = W + static_cast<size_t>(n) * K;
            const float* w1 = W + static_cast<size_t>(n + 1) * K;
            const float* w2 = W + static_cast<size_t>(n + 2) * K;
            const float* w3 = W + static_cast<size_t>(n + 3) * K;
            __m256 a0 = _mm256_setzero_ps();
            __m256 a1 = _mm256_setzero_ps();
            __m256 a2 = _mm256_setzero_ps();
            __m256 a3 = _mm256_setzero_ps();
            int32_t k = 0;
            for (; k + 8 <= K; k += 8) {
                __m256 vx = _mm256_loadu_ps(xrow + k);
                a0 = _mm256_fmadd_ps(vx, _mm256_loadu_ps(w0 + k), a0);
                a1 = _mm256_fmadd_ps(vx, _mm256_loadu_ps(w1 + k), a1);
                a2 = _mm256_fmadd_ps(vx, _mm256_loadu_ps(w2 + k), a2);
                a3 = _mm256_fmadd_ps(vx, _mm256_loadu_ps(w3 + k), a3);
            }
            float s0 = hsum256_ps(a0);
            float s1 = hsum256_ps(a1);
            float s2 = hsum256_ps(a2);
            float s3 = hsum256_ps(a3);
            for (; k < K; ++k) {
                const float xv = xrow[k];
                s0 += xv * w0[k];
                s1 += xv * w1[k];
                s2 += xv * w2[k];
                s3 += xv * w3[k];
            }
            if (bias != nullptr) {
                s0 += bias[n];
                s1 += bias[n + 1];
                s2 += bias[n + 2];
                s3 += bias[n + 3];
            }
            yrow[n] = s0;
            yrow[n + 1] = s1;
            yrow[n + 2] = s2;
            yrow[n + 3] = s3;
        }
        for (; n < N; ++n) {
            const float* wrow = W + static_cast<size_t>(n) * K;
            __m256 a = _mm256_setzero_ps();
            int32_t k = 0;
            for (; k + 8 <= K; k += 8) {
                a = _mm256_fmadd_ps(_mm256_loadu_ps(xrow + k), _mm256_loadu_ps(wrow + k), a);
            }
            float sum = hsum256_ps(a);
            for (; k < K; ++k) sum += xrow[k] * wrow[k];
            if (bias != nullptr) sum += bias[n];
            yrow[n] = sum;
        }
    }
}

// Exact signed int8 x signed int8 -> int32 dot product via sign-extended int16 + vpmaddwd.
// Never uses vpmaddubsw (which is unsigned x signed and saturates int16); guaranteed exact
// bit-for-bit equality with `linear_q8_scalar` for all dimensions and inputs.
// Uses a 2x4 (2 rows of X x 4 rows of W) micro-tile so each weight block is reused across
// two activation rows, halving L1/L2 weight bandwidth while fitting within 16 YMM registers.
void linear_q8_avx2(
    const int8_t* Xq,
    const float* Xs,
    int32_t M,
    int32_t K,
    const int8_t* Wq,
    const float* Ws,
    const float* bias,
    float* Y,
    int32_t N) {
    int32_t m = 0;
    for (; m + 2 <= M; m += 2) {
        const int8_t* x0 = Xq + static_cast<size_t>(m) * K;
        const int8_t* x1 = Xq + static_cast<size_t>(m + 1) * K;
        const float xs0 = Xs[m];
        const float xs1 = Xs[m + 1];
        float* y0 = Y + static_cast<size_t>(m) * N;
        float* y1 = Y + static_cast<size_t>(m + 1) * N;
        int32_t n = 0;
        for (; n + 4 <= N; n += 4) {
            const int8_t* w0 = Wq + static_cast<size_t>(n) * K;
            const int8_t* w1 = Wq + static_cast<size_t>(n + 1) * K;
            const int8_t* w2 = Wq + static_cast<size_t>(n + 2) * K;
            const int8_t* w3 = Wq + static_cast<size_t>(n + 3) * K;
            __m256i a00 = _mm256_setzero_si256();
            __m256i a01 = _mm256_setzero_si256();
            __m256i a02 = _mm256_setzero_si256();
            __m256i a03 = _mm256_setzero_si256();
            __m256i a10 = _mm256_setzero_si256();
            __m256i a11 = _mm256_setzero_si256();
            __m256i a12 = _mm256_setzero_si256();
            __m256i a13 = _mm256_setzero_si256();
            int32_t k = 0;
            for (; k + 16 <= K; k += 16) {
                __m256i x0_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(x0 + k)));
                __m256i x1_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(x1 + k)));
                __m256i w0_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w0 + k)));
                __m256i w1_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w1 + k)));
                __m256i w2_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w2 + k)));
                __m256i w3_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w3 + k)));
                a00 = _mm256_add_epi32(a00, _mm256_madd_epi16(x0_16, w0_16));
                a01 = _mm256_add_epi32(a01, _mm256_madd_epi16(x0_16, w1_16));
                a02 = _mm256_add_epi32(a02, _mm256_madd_epi16(x0_16, w2_16));
                a03 = _mm256_add_epi32(a03, _mm256_madd_epi16(x0_16, w3_16));
                a10 = _mm256_add_epi32(a10, _mm256_madd_epi16(x1_16, w0_16));
                a11 = _mm256_add_epi32(a11, _mm256_madd_epi16(x1_16, w1_16));
                a12 = _mm256_add_epi32(a12, _mm256_madd_epi16(x1_16, w2_16));
                a13 = _mm256_add_epi32(a13, _mm256_madd_epi16(x1_16, w3_16));
            }
            int32_t s00 = hsum256_epi32(a00);
            int32_t s01 = hsum256_epi32(a01);
            int32_t s02 = hsum256_epi32(a02);
            int32_t s03 = hsum256_epi32(a03);
            int32_t s10 = hsum256_epi32(a10);
            int32_t s11 = hsum256_epi32(a11);
            int32_t s12 = hsum256_epi32(a12);
            int32_t s13 = hsum256_epi32(a13);
            for (; k < K; ++k) {
                const int32_t vx0 = static_cast<int32_t>(x0[k]);
                const int32_t vx1 = static_cast<int32_t>(x1[k]);
                const int32_t vw0 = static_cast<int32_t>(w0[k]);
                const int32_t vw1 = static_cast<int32_t>(w1[k]);
                const int32_t vw2 = static_cast<int32_t>(w2[k]);
                const int32_t vw3 = static_cast<int32_t>(w3[k]);
                s00 += vx0 * vw0; s01 += vx0 * vw1; s02 += vx0 * vw2; s03 += vx0 * vw3;
                s10 += vx1 * vw0; s11 += vx1 * vw1; s12 += vx1 * vw2; s13 += vx1 * vw3;
            }
            float b0 = (bias != nullptr) ? bias[n] : 0.0f;
            float b1 = (bias != nullptr) ? bias[n + 1] : 0.0f;
            float b2 = (bias != nullptr) ? bias[n + 2] : 0.0f;
            float b3 = (bias != nullptr) ? bias[n + 3] : 0.0f;
            y0[n]     = static_cast<float>(s00) * xs0 * Ws[n]     + b0;
            y0[n + 1] = static_cast<float>(s01) * xs0 * Ws[n + 1] + b1;
            y0[n + 2] = static_cast<float>(s02) * xs0 * Ws[n + 2] + b2;
            y0[n + 3] = static_cast<float>(s03) * xs0 * Ws[n + 3] + b3;
            y1[n]     = static_cast<float>(s10) * xs1 * Ws[n]     + b0;
            y1[n + 1] = static_cast<float>(s11) * xs1 * Ws[n + 1] + b1;
            y1[n + 2] = static_cast<float>(s12) * xs1 * Ws[n + 2] + b2;
            y1[n + 3] = static_cast<float>(s13) * xs1 * Ws[n + 3] + b3;
        }
        for (; n < N; ++n) {
            const int8_t* wrow = Wq + static_cast<size_t>(n) * K;
            __m256i acc0 = _mm256_setzero_si256();
            __m256i acc1 = _mm256_setzero_si256();
            int32_t k = 0;
            for (; k + 16 <= K; k += 16) {
                __m256i x0_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(x0 + k)));
                __m256i x1_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(x1 + k)));
                __m256i w16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(wrow + k)));
                acc0 = _mm256_add_epi32(acc0, _mm256_madd_epi16(x0_16, w16));
                acc1 = _mm256_add_epi32(acc1, _mm256_madd_epi16(x1_16, w16));
            }
            int32_t s0 = hsum256_epi32(acc0);
            int32_t s1 = hsum256_epi32(acc1);
            for (; k < K; ++k) {
                const int32_t vw = static_cast<int32_t>(wrow[k]);
                s0 += static_cast<int32_t>(x0[k]) * vw;
                s1 += static_cast<int32_t>(x1[k]) * vw;
            }
            float b = (bias != nullptr) ? bias[n] : 0.0f;
            y0[n] = static_cast<float>(s0) * xs0 * Ws[n] + b;
            y1[n] = static_cast<float>(s1) * xs1 * Ws[n] + b;
        }
    }
    for (; m < M; ++m) {
        const int8_t* xrow = Xq + static_cast<size_t>(m) * K;
        const float xs = Xs[m];
        float* yrow = Y + static_cast<size_t>(m) * N;
        int32_t n = 0;
        for (; n + 4 <= N; n += 4) {
            const int8_t* w0 = Wq + static_cast<size_t>(n) * K;
            const int8_t* w1 = Wq + static_cast<size_t>(n + 1) * K;
            const int8_t* w2 = Wq + static_cast<size_t>(n + 2) * K;
            const int8_t* w3 = Wq + static_cast<size_t>(n + 3) * K;
            __m256i a0 = _mm256_setzero_si256();
            __m256i a1 = _mm256_setzero_si256();
            __m256i a2 = _mm256_setzero_si256();
            __m256i a3 = _mm256_setzero_si256();
            int32_t k = 0;
            for (; k + 16 <= K; k += 16) {
                __m128i x8 = _mm_loadu_si128(reinterpret_cast<const __m128i*>(xrow + k));
                __m256i x16 = _mm256_cvtepi8_epi16(x8);
                __m256i w0_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w0 + k)));
                __m256i w1_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w1 + k)));
                __m256i w2_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w2 + k)));
                __m256i w3_16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(w3 + k)));
                a0 = _mm256_add_epi32(a0, _mm256_madd_epi16(x16, w0_16));
                a1 = _mm256_add_epi32(a1, _mm256_madd_epi16(x16, w1_16));
                a2 = _mm256_add_epi32(a2, _mm256_madd_epi16(x16, w2_16));
                a3 = _mm256_add_epi32(a3, _mm256_madd_epi16(x16, w3_16));
            }
            int32_t s0 = hsum256_epi32(a0);
            int32_t s1 = hsum256_epi32(a1);
            int32_t s2 = hsum256_epi32(a2);
            int32_t s3 = hsum256_epi32(a3);
            for (; k < K; ++k) {
                const int32_t xv = static_cast<int32_t>(xrow[k]);
                s0 += xv * static_cast<int32_t>(w0[k]);
                s1 += xv * static_cast<int32_t>(w1[k]);
                s2 += xv * static_cast<int32_t>(w2[k]);
                s3 += xv * static_cast<int32_t>(w3[k]);
            }
            float v0 = static_cast<float>(s0) * xs * Ws[n];
            float v1 = static_cast<float>(s1) * xs * Ws[n + 1];
            float v2 = static_cast<float>(s2) * xs * Ws[n + 2];
            float v3 = static_cast<float>(s3) * xs * Ws[n + 3];
            if (bias != nullptr) {
                v0 += bias[n];
                v1 += bias[n + 1];
                v2 += bias[n + 2];
                v3 += bias[n + 3];
            }
            yrow[n] = v0;
            yrow[n + 1] = v1;
            yrow[n + 2] = v2;
            yrow[n + 3] = v3;
        }
        for (; n < N; ++n) {
            const int8_t* wrow = Wq + static_cast<size_t>(n) * K;
            __m256i acc = _mm256_setzero_si256();
            int32_t k = 0;
            for (; k + 16 <= K; k += 16) {
                __m256i x16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(xrow + k)));
                __m256i w16 = _mm256_cvtepi8_epi16(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(wrow + k)));
                acc = _mm256_add_epi32(acc, _mm256_madd_epi16(x16, w16));
            }
            int32_t sum = hsum256_epi32(acc);
            for (; k < K; ++k) {
                sum += static_cast<int32_t>(xrow[k]) * static_cast<int32_t>(wrow[k]);
            }
            float val = static_cast<float>(sum) * xs * Ws[n];
            if (bias != nullptr) val += bias[n];
            yrow[n] = val;
        }
    }
}

// Fast 8-wide AVX2+FMA exp(x) accurate to < 2e-7 relative error across [-87, 88].
// Exact mathematical counterpart to ARM64 NEON `vexpq_f32_fast` in fast_math.h.
static inline __m256 vexp256_ps_fast(__m256 x) {
    const __m256 lo = _mm256_set1_ps(-87.33654475f);
    const __m256 hi = _mm256_set1_ps(88.0f);
    x = _mm256_min_ps(_mm256_max_ps(x, lo), hi);

    const __m256 log2e = _mm256_set1_ps(1.4426950408889634f);
    const __m256 ln2_hi = _mm256_set1_ps(0.693359375f);
    const __m256 ln2_lo = _mm256_set1_ps(-2.12194440e-4f);

    __m256 fx = _mm256_round_ps(_mm256_mul_ps(x, log2e), _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC);
    __m256 r = _mm256_fnmadd_ps(fx, ln2_hi, x);
    r = _mm256_fnmadd_ps(fx, ln2_lo, r);

    __m256 p = _mm256_set1_ps(1.9875691500e-4f);
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(1.3981999507e-3f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(8.3334519073e-3f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(4.1665795894e-2f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(1.6666665459e-1f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(5.0000001201e-1f));
    __m256 r2 = _mm256_mul_ps(r, r);
    __m256 y = _mm256_add_ps(_mm256_fmadd_ps(p, r2, r), _mm256_set1_ps(1.0f));

    __m256i n = _mm256_cvtps_epi32(fx);
    __m256i pow2n = _mm256_slli_epi32(_mm256_add_epi32(n, _mm256_set1_epi32(127)), 23);
    return _mm256_mul_ps(y, _mm256_castsi256_ps(pow2n));
}

// Fast 8-wide AVX2+FMA softplus(u) = max(u, 0) + log1p(exp(-|u|)), max abs err < 2e-7.
static inline __m256 vsoftplus256_ps_fast(__m256 u) {
    const __m256 zero = _mm256_setzero_ps();
    const __m256 sign_mask = _mm256_set1_ps(-0.0f);
    __m256 neg_abs = _mm256_or_ps(u, sign_mask);
    __m256 t = vexp256_ps_fast(neg_abs);
    __m256 y = _mm256_div_ps(t, _mm256_add_ps(t, _mm256_set1_ps(2.0f)));
    __m256 y2 = _mm256_mul_ps(y, y);
    __m256 q = _mm256_set1_ps(1.0f / 11.0f);
    q = _mm256_fmadd_ps(q, y2, _mm256_set1_ps(1.0f / 9.0f));
    q = _mm256_fmadd_ps(q, y2, _mm256_set1_ps(1.0f / 7.0f));
    q = _mm256_fmadd_ps(q, y2, _mm256_set1_ps(1.0f / 5.0f));
    q = _mm256_fmadd_ps(q, y2, _mm256_set1_ps(1.0f / 3.0f));
    q = _mm256_fmadd_ps(q, y2, _mm256_set1_ps(1.0f));
    __m256 log1p_t = _mm256_mul_ps(_mm256_add_ps(y, y), q);
    return _mm256_add_ps(_mm256_max_ps(u, zero), log1p_t);
}

void swoosh_r_inplace_avx2(float* x, size_t n) {
    const __m256 v_shift = _mm256_set1_ps(1.0f);
    const __m256 v_slope = _mm256_set1_ps(0.08f);
    const __m256 v_bias = _mm256_set1_ps(0.3132616877555847f);
    size_t i = 0;
    for (; i + 8 <= n; i += 8) {
        __m256 vx = _mm256_loadu_ps(x + i);
        __m256 sp = vsoftplus256_ps_fast(_mm256_sub_ps(vx, v_shift));
        __m256 out = _mm256_sub_ps(_mm256_fnmadd_ps(vx, v_slope, sp), v_bias);
        _mm256_storeu_ps(x + i, out);
    }
    for (; i < n; ++i) {
        float v = x[i];
        float u = v - 1.0f;
        float sp = (u > 20.0f) ? u : ((u < -20.0f) ? std::exp(u) : (std::max(0.0f, u) + std::log1p(std::exp(-std::fabs(u)))));
        x[i] = sp - 0.08f * v - 0.3132616877555847f;
    }
}

void swoosh_l_inplace_avx2(float* x, size_t n) {
    const __m256 v_shift = _mm256_set1_ps(4.0f);
    const __m256 v_slope = _mm256_set1_ps(0.08f);
    const __m256 v_bias = _mm256_set1_ps(0.035f);
    size_t i = 0;
    for (; i + 8 <= n; i += 8) {
        __m256 vx = _mm256_loadu_ps(x + i);
        __m256 sp = vsoftplus256_ps_fast(_mm256_sub_ps(vx, v_shift));
        __m256 out = _mm256_sub_ps(_mm256_fnmadd_ps(vx, v_slope, sp), v_bias);
        _mm256_storeu_ps(x + i, out);
    }
    for (; i < n; ++i) {
        float v = x[i];
        float u = v - 4.0f;
        float sp = (u > 20.0f) ? u : ((u < -20.0f) ? std::exp(u) : (std::max(0.0f, u) + std::log1p(std::exp(-std::fabs(u)))));
        x[i] = sp - 0.08f * v - 0.035f;
    }
}

void glu_sigmoid_row_avx2(const float* ab, float* dst, int32_t D) {
    const float* b = ab + D;
    const __m256 one = _mm256_set1_ps(1.0f);
    const __m256 sign_mask = _mm256_set1_ps(-0.0f);
    int32_t c = 0;
    for (; c + 8 <= D; c += 8) {
        __m256 va = _mm256_loadu_ps(ab + c);
        __m256 vb = _mm256_loadu_ps(b + c);
        __m256 e = vexp256_ps_fast(_mm256_xor_ps(vb, sign_mask));
        __m256 sig = _mm256_div_ps(one, _mm256_add_ps(one, e));
        _mm256_storeu_ps(dst + c, _mm256_mul_ps(va, sig));
    }
    for (; c < D; ++c) {
        float bv = b[c];
        float sig = (bv >= 0.0f) ? (1.0f / (1.0f + std::exp(-bv))) : (std::exp(bv) / (1.0f + std::exp(bv)));
        dst[c] = ab[c] * sig;
    }
}

void softmax_row_inplace_avx2(float* row, int32_t n) {
    if (n <= 0) return;
    float max_s = row[0];
    int32_t j = 0;
    if (n >= 8) {
        __m256 vmax = _mm256_loadu_ps(row);
        for (j = 8; j + 8 <= n; j += 8) {
            vmax = _mm256_max_ps(vmax, _mm256_loadu_ps(row + j));
        }
        max_s = hmax256_ps(vmax);
    }
    for (; j < n; ++j) {
        if (row[j] > max_s) max_s = row[j];
    }

    const __m256 v_max = _mm256_set1_ps(max_s);
    __m256 v_sum = _mm256_setzero_ps();
    j = 0;
    for (; j + 8 <= n; j += 8) {
        __m256 e = vexp256_ps_fast(_mm256_sub_ps(_mm256_loadu_ps(row + j), v_max));
        _mm256_storeu_ps(row + j, e);
        v_sum = _mm256_add_ps(v_sum, e);
    }
    float sum_e = hsum256_ps(v_sum);
    for (; j < n; ++j) {
        float e = std::exp(row[j] - max_s);
        row[j] = e;
        sum_e += e;
    }

    const float inv_sum = 1.0f / sum_e;
    const __m256 v_inv = _mm256_set1_ps(inv_sum);
    j = 0;
    for (; j + 8 <= n; j += 8) {
        _mm256_storeu_ps(row + j, _mm256_mul_ps(_mm256_loadu_ps(row + j), v_inv));
    }
    for (; j < n; ++j) {
        row[j] *= inv_sum;
    }
}

void nonlin_tanh_mul_avx2(const float* s, const float* v, float* dst, int32_t n) {
    const __m256 sign_mask = _mm256_set1_ps(-0.0f);
    const __m256 neg_two = _mm256_set1_ps(-2.0f);
    const __m256 one = _mm256_set1_ps(1.0f);
    int32_t c = 0;
    for (; c + 8 <= n; c += 8) {
        __m256 vs = _mm256_loadu_ps(s + c);
        __m256 vv = _mm256_loadu_ps(v + c);
        __m256 abs_s = _mm256_andnot_ps(sign_mask, vs);
        __m256 e = vexp256_ps_fast(_mm256_mul_ps(neg_two, abs_s));
        __m256 mag = _mm256_div_ps(_mm256_sub_ps(one, e), _mm256_add_ps(one, e));
        __m256 th = _mm256_or_ps(_mm256_and_ps(vs, sign_mask), mag);
        _mm256_storeu_ps(dst + c, _mm256_mul_ps(vv, th));
    }
    for (; c < n; ++c) {
        dst[c] = v[c] * std::tanh(s[c]);
    }
}

}  // namespace verdandi

#endif  // defined(__x86_64__) || defined(_M_X64)
