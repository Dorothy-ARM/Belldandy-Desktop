#include "gemm.h"

#include <algorithm>
#include <cmath>
#include <vector>

#if defined(__aarch64__) && (defined(__linux__) || defined(__ANDROID__))
#include <sys/auxv.h>
#endif
#if (defined(__x86_64__) || defined(_M_X64)) && defined(_MSC_VER)
#include <intrin.h>
#endif

namespace verdandi {

namespace {

enum class IsaLevel {
    Scalar,
    Arm64Neon,
    Arm64DotProd,
    Arm64I8mm,
    X86Avx2Fma,
};

IsaLevel detect_isa() {
#if defined(__aarch64__)
#if defined(__linux__) || defined(__ANDROID__)
    // Linux ARM64 ELF HWCAP constants (Documentation/arch/arm64/elf_hwcaps.rst):
    //   HWCAP_ASIMDDP = 1 << 20
    //   HWCAP2_I8MM   = 1 << 13
    // Strictly never checks or uses SME / SME2.
    const unsigned long hwcap = getauxval(AT_HWCAP);
    const unsigned long hwcap2 = getauxval(AT_HWCAP2);
    constexpr unsigned long kHwcapAsimddp = 1UL << 20;
    constexpr unsigned long kHwcap2I8mm = 1UL << 13;
    if ((hwcap2 & kHwcap2I8mm) != 0UL && (hwcap & kHwcapAsimddp) != 0UL) {
        return IsaLevel::Arm64I8mm;
    }
    if ((hwcap & kHwcapAsimddp) != 0UL) {
        return IsaLevel::Arm64DotProd;
    }
#endif
    return IsaLevel::Arm64Neon;
#elif defined(__x86_64__) || defined(_M_X64)
#if defined(_MSC_VER)
    int regs[4] = {0, 0, 0, 0};
    __cpuid(regs, 0);
    if (regs[0] >= 7) {
        __cpuid(regs, 1);
        bool osxsave = (regs[2] & (1 << 27)) != 0;
        bool avx = (regs[2] & (1 << 28)) != 0;
        bool fma = (regs[2] & (1 << 12)) != 0;
        if (osxsave && avx && fma && ((_xgetbv(0) & 6ULL) == 6ULL)) {
            __cpuidex(regs, 7, 0);
            if ((regs[1] & (1 << 5)) != 0) {
                return IsaLevel::X86Avx2Fma;
            }
        }
    }
    return IsaLevel::Scalar;
#else
    if (__builtin_cpu_supports("avx2") && __builtin_cpu_supports("fma")) {
        return IsaLevel::X86Avx2Fma;
    }
    return IsaLevel::Scalar;
#endif
#else
    return IsaLevel::Scalar;
#endif
}

IsaLevel active_isa() {
    static const IsaLevel level = detect_isa();
    return level;
}

}  // namespace

#if !defined(__aarch64__)
void quantize_rows_sym_i8(
    const float* X,
    int32_t M,
    int32_t K,
    int8_t* Xq,
    float* Xs) {
    for (int32_t m = 0; m < M; ++m) {
        const float* row = X + static_cast<size_t>(m) * K;
        float max_abs = 0.0f;
        for (int32_t k = 0; k < K; ++k) {
            float a = std::fabs(row[k]);
            if (a > max_abs) max_abs = a;
        }
        const float scale = (max_abs > 0.0f) ? (max_abs / 127.0f) : 1.0f;
        const float inv = (max_abs > 0.0f) ? (127.0f / max_abs) : 0.0f;
        Xs[m] = scale;
        int8_t* dst = Xq + static_cast<size_t>(m) * K;
        for (int32_t k = 0; k < K; ++k) {
            int32_t q = static_cast<int32_t>(std::lrintf(row[k] * inv));
            if (q > 127) q = 127;
            else if (q < -127) q = -127;
            dst[k] = static_cast<int8_t>(q);
        }
    }
}
#endif

const char* active_isa_name() {
    switch (active_isa()) {
        case IsaLevel::Arm64I8mm: return "arm64-i8mm";
        case IsaLevel::Arm64DotProd: return "arm64-dotprod";
        case IsaLevel::Arm64Neon: return "arm64-neon";
        case IsaLevel::X86Avx2Fma: return "x86-avx2-fma";
        case IsaLevel::Scalar: return "scalar";
    }
    return "scalar";
}

#if defined(__x86_64__) || defined(_M_X64)
bool has_avx2_fma() {
    return active_isa() == IsaLevel::X86Avx2Fma;
}
#endif

void linear_fp32_scalar(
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
        for (int32_t n = 0; n < N; ++n) {
            const float* wrow = W + static_cast<size_t>(n) * K;
            float acc0 = 0.0f, acc1 = 0.0f, acc2 = 0.0f, acc3 = 0.0f;
            int32_t k = 0;
            for (; k + 4 <= K; k += 4) {
                acc0 += xrow[k] * wrow[k];
                acc1 += xrow[k + 1] * wrow[k + 1];
                acc2 += xrow[k + 2] * wrow[k + 2];
                acc3 += xrow[k + 3] * wrow[k + 3];
            }
            float sum = (acc0 + acc1) + (acc2 + acc3);
            for (; k < K; ++k) sum += xrow[k] * wrow[k];
            if (bias != nullptr) sum += bias[n];
            yrow[n] = sum;
        }
    }
}

void linear_q8_scalar(
    const int8_t* Xq,
    const float* Xs,
    int32_t M,
    int32_t K,
    const int8_t* Wq,
    const float* Ws,
    const float* bias,
    float* Y,
    int32_t N) {
    for (int32_t m = 0; m < M; ++m) {
        const int8_t* xrow = Xq + static_cast<size_t>(m) * K;
        const float xs = Xs[m];
        float* yrow = Y + static_cast<size_t>(m) * N;
        for (int32_t n = 0; n < N; ++n) {
            const int8_t* wrow = Wq + static_cast<size_t>(n) * K;
            int32_t acc0 = 0, acc1 = 0, acc2 = 0, acc3 = 0;
            int32_t k = 0;
            for (; k + 4 <= K; k += 4) {
                acc0 += static_cast<int32_t>(xrow[k]) * static_cast<int32_t>(wrow[k]);
                acc1 += static_cast<int32_t>(xrow[k + 1]) * static_cast<int32_t>(wrow[k + 1]);
                acc2 += static_cast<int32_t>(xrow[k + 2]) * static_cast<int32_t>(wrow[k + 2]);
                acc3 += static_cast<int32_t>(xrow[k + 3]) * static_cast<int32_t>(wrow[k + 3]);
            }
            int32_t sum = (acc0 + acc1) + (acc2 + acc3);
            for (; k < K; ++k) {
                sum += static_cast<int32_t>(xrow[k]) * static_cast<int32_t>(wrow[k]);
            }
            float val = static_cast<float>(sum) * xs * Ws[n];
            if (bias != nullptr) val += bias[n];
            yrow[n] = val;
        }
    }
}

void linear_fp32(
    const float* X,
    int32_t M,
    int32_t K,
    const float* W,
    const float* bias,
    float* Y,
    int32_t N) {
#if defined(__aarch64__)
    linear_fp32_neon(X, M, K, W, bias, Y, N);
#elif defined(__x86_64__) || defined(_M_X64)
    if (active_isa() == IsaLevel::X86Avx2Fma) {
        linear_fp32_avx2(X, M, K, W, bias, Y, N);
        return;
    }
    linear_fp32_scalar(X, M, K, W, bias, Y, N);
#else
    linear_fp32_scalar(X, M, K, W, bias, Y, N);
#endif
}

void linear_q8(
    const float* X,
    int32_t M,
    int32_t K,
    const int8_t* W_q8,
    const float* W_scales,
    const float* bias,
    float* Y,
    int32_t N,
    int8_t* xq_buf,
    float* xs_buf) {
#if defined(__aarch64__)
    quantize_rows_sym_i8_neon(X, M, K, xq_buf, xs_buf);
    switch (active_isa()) {
#if defined(__linux__) || defined(__ANDROID__)
        case IsaLevel::Arm64I8mm:
            linear_q8_i8mm(xq_buf, xs_buf, M, K, W_q8, W_scales, bias, Y, N);
            return;
        case IsaLevel::Arm64DotProd:
            linear_q8_dotprod(xq_buf, xs_buf, M, K, W_q8, W_scales, bias, Y, N);
            return;
#endif
        case IsaLevel::Arm64Neon:
            linear_q8_neon(xq_buf, xs_buf, M, K, W_q8, W_scales, bias, Y, N);
            return;
        default:
            break;
    }
#elif defined(__x86_64__) || defined(_M_X64)
    if (active_isa() == IsaLevel::X86Avx2Fma) {
        quantize_rows_sym_i8_avx2(X, M, K, xq_buf, xs_buf);
        linear_q8_avx2(xq_buf, xs_buf, M, K, W_q8, W_scales, bias, Y, N);
        return;
    }
    quantize_rows_sym_i8(X, M, K, xq_buf, xs_buf);
#else
    quantize_rows_sym_i8(X, M, K, xq_buf, xs_buf);
#endif
    linear_q8_scalar(xq_buf, xs_buf, M, K, W_q8, W_scales, bias, Y, N);
}

}  // namespace verdandi

extern "C" int32_t verdandi_verify_simd_parity(void) {
#if defined(__x86_64__) || defined(_M_X64)
    if (verdandi::active_isa() != verdandi::IsaLevel::X86Avx2Fma) {
        return 1;
    }
    const int32_t dims[][3] = {
        {1, 1, 1}, {1, 7, 3}, {2, 15, 5}, {3, 16, 4},
        {5, 31, 9}, {4, 32, 16}, {7, 33, 17}, {6, 128, 64}, {5, 192, 128},
    };
    uint32_t seed = 0x12345678U;
    auto next_f32 = [&seed]() -> float {
        seed = seed * 1664525U + 1013904223U;
        return (static_cast<float>(seed & 0xFFFFU) / 32768.0f) - 1.0f;
    };
    for (const auto& d : dims) {
        const int32_t M = d[0], K = d[1], N = d[2];
        std::vector<float> X(static_cast<size_t>(M) * K);
        std::vector<float> W(static_cast<size_t>(N) * K);
        std::vector<float> bias(static_cast<size_t>(N));
        for (float& v : X) v = next_f32();
        for (float& v : W) v = next_f32();
        for (float& v : bias) v = next_f32();

        std::vector<float> y_fp_scalar(static_cast<size_t>(M) * N);
        std::vector<float> y_fp_avx2(static_cast<size_t>(M) * N);
        verdandi::linear_fp32_scalar(X.data(), M, K, W.data(), bias.data(), y_fp_scalar.data(), N);
        verdandi::linear_fp32_avx2(X.data(), M, K, W.data(), bias.data(), y_fp_avx2.data(), N);
        for (size_t i = 0; i < y_fp_scalar.size(); ++i) {
            if (std::fabs(y_fp_scalar[i] - y_fp_avx2[i]) > 1e-4f) {
                return -1;
            }
        }

        std::vector<int8_t> xq_s(static_cast<size_t>(M) * K), xq_a(static_cast<size_t>(M) * K);
        std::vector<float> xs_s(static_cast<size_t>(M)), xs_a(static_cast<size_t>(M));
        std::vector<int8_t> wq(static_cast<size_t>(N) * K);
        std::vector<float> ws(static_cast<size_t>(N));
        verdandi::quantize_rows_sym_i8(X.data(), M, K, xq_s.data(), xs_s.data());
        verdandi::quantize_rows_sym_i8_avx2(X.data(), M, K, xq_a.data(), xs_a.data());
        if (xq_s != xq_a || xs_s != xs_a) {
            return -2;
        }
        verdandi::quantize_rows_sym_i8(W.data(), N, K, wq.data(), ws.data());
        std::vector<float> y_q8_scalar(static_cast<size_t>(M) * N);
        std::vector<float> y_q8_avx2(static_cast<size_t>(M) * N);
        // Without bias, INT32 dot product * xs * ws must match bit-for-bit.
        verdandi::linear_q8_scalar(xq_s.data(), xs_s.data(), M, K, wq.data(), ws.data(), nullptr, y_q8_scalar.data(), N);
        verdandi::linear_q8_avx2(xq_a.data(), xs_a.data(), M, K, wq.data(), ws.data(), nullptr, y_q8_avx2.data(), N);
        if (y_q8_scalar != y_q8_avx2) {
            return -3;
        }
        // With bias, AVX2+FMA may contract `* ws + bias` into a single FMA (<= 1 ULP).
        verdandi::linear_q8_scalar(xq_s.data(), xs_s.data(), M, K, wq.data(), ws.data(), bias.data(), y_q8_scalar.data(), N);
        verdandi::linear_q8_avx2(xq_a.data(), xs_a.data(), M, K, wq.data(), ws.data(), bias.data(), y_q8_avx2.data(), N);
        for (size_t i = 0; i < y_q8_scalar.size(); ++i) {
            if (std::fabs(y_q8_scalar[i] - y_q8_avx2[i]) > 1e-6f) {
                return -4;
            }
        }
    }
    // Verify AVX2+FMA fast math activations & softmax against scalar reference across [-25, +25].
    constexpr int32_t kActLen = 99;
    std::vector<float> act_ref(kActLen), act_avx(kActLen);
    for (int32_t i = 0; i < kActLen; ++i) {
        act_ref[i] = -25.0f + 50.0f * (static_cast<float>(i) / static_cast<float>(kActLen - 1));
    }
    act_avx = act_ref;
    verdandi::swoosh_r_inplace_avx2(act_avx.data(), kActLen);
    for (int32_t i = 0; i < kActLen; ++i) {
        float v = act_ref[i], u = v - 1.0f;
        float sp = (u > 20.0f) ? u : ((u < -20.0f) ? std::exp(u) : (std::max(0.0f, u) + std::log1p(std::exp(-std::fabs(u)))));
        float expected = sp - 0.08f * v - 0.3132616877555847f;
        if (std::fabs(act_avx[i] - expected) > 1e-5f) return -5;
    }
    act_avx = act_ref;
    verdandi::swoosh_l_inplace_avx2(act_avx.data(), kActLen);
    for (int32_t i = 0; i < kActLen; ++i) {
        float v = act_ref[i], u = v - 4.0f;
        float sp = (u > 20.0f) ? u : ((u < -20.0f) ? std::exp(u) : (std::max(0.0f, u) + std::log1p(std::exp(-std::fabs(u)))));
        float expected = sp - 0.08f * v - 0.035f;
        if (std::fabs(act_avx[i] - expected) > 1e-5f) return -6;
    }
    act_avx = act_ref;
    verdandi::softmax_row_inplace_avx2(act_avx.data(), kActLen);
    {
        float max_v = *std::max_element(act_ref.begin(), act_ref.end());
        float sum_e = 0.0f;
        std::vector<float> sm(kActLen);
        for (int32_t i = 0; i < kActLen; ++i) { sm[i] = std::exp(act_ref[i] - max_v); sum_e += sm[i]; }
        for (int32_t i = 0; i < kActLen; ++i) {
            if (std::fabs(act_avx[i] - sm[i] / sum_e) > 1e-5f) return -7;
        }
    }
    std::vector<float> tanh_out(kActLen);
    verdandi::nonlin_tanh_mul_avx2(act_ref.data(), act_ref.data(), tanh_out.data(), kActLen);
    for (int32_t i = 0; i < kActLen; ++i) {
        if (std::fabs(tanh_out[i] - act_ref[i] * std::tanh(act_ref[i])) > 1e-5f) return -8;
    }
#endif
    return 1;
}
