/* This Source Code Form is subject to the terms of the Mozilla Public License,
   v. 2.0. If a copy of the MPL was not distributed with this file, You can
   obtain one at https://mozilla.org/MPL/2.0/. */

#include <cstdint>

extern "C" uint32_t touchhle_ios_filter_step(const float *input_coefficients,
    const float *input_history, uint32_t input_length, uint32_t input_head,
    const float *feedback_coefficients, const float *output_history,
    uint32_t output_length, uint32_t output_head, float sample, float *result) {
#if defined(__aarch64__)
    uint64_t saved_fpcr, saved_fpsr;
    asm volatile("mrs %0, fpcr" : "=r"(saved_fpcr));
    asm volatile("mrs %0, fpsr" : "=r"(saved_fpsr));
    uint64_t standard = (saved_fpcr & ~((3ULL << 22) | 0x9f00ULL)) | (3ULL << 24);
    asm volatile("msr fpcr, %0" :: "r"(standard) : "memory");
    asm volatile("msr fpsr, xzr" ::: "memory");
#endif
    float response = 0.0f;
    uint32_t cursor = input_head;
    for (uint32_t tap = 0; tap < input_length; ++tap) {
        float value = tap == 0 ? sample : input_history[cursor];
        response += input_coefficients[tap] * value;
        if (++cursor == input_length)
            cursor = 0;
    }
    cursor = output_head;
    for (uint32_t tap = 0; tap < output_length; ++tap) {
        response -= feedback_coefficients[tap] * output_history[cursor];
        if (++cursor == output_length)
            cursor = 0;
    }
    *result = response;
#if defined(__aarch64__)
    uint64_t flags;
    asm volatile("mrs %0, fpsr" : "=r"(flags) :: "memory");
    asm volatile("msr fpcr, %0" :: "r"(saved_fpcr) : "memory");
    asm volatile("msr fpsr, %0" :: "r"(saved_fpsr) : "memory");
    return uint32_t(flags) & 0x9f;
#else
    return 0;
#endif
}
