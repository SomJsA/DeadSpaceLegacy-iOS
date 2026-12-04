/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#ifndef TOUCHHLE_DS_AOT_NATIVE_H
#define TOUCHHLE_DS_AOT_NATIVE_H

#include "aot_abi.h"
#include <stdbool.h>

enum AotShiftKind { AOT_LSL, AOT_LSR, AOT_ASR, AOT_ROR, AOT_RRX };

typedef struct {
    uint32_t value;
    bool carry;
} AotShift;

static inline bool aot_c(const DSAotFrame *s) {
    return (s->cpsr >> 29) & 1;
}

static inline AotShift aot_shift(uint32_t x, enum AotShiftKind kind, uint32_t n, bool carry) {
    if (kind == AOT_RRX)
        return (AotShift){(x >> 1) | ((uint32_t)carry << 31), x & 1};
    if (n == 0)
        return (AotShift){x, carry};
    switch (kind) {
    case AOT_LSL:
        return (AotShift){n < 32 ? x << n : 0, n <= 32 && ((x >> (32 - n)) & 1)};
    case AOT_LSR:
        return (AotShift){n < 32 ? x >> n : 0, n <= 32 && ((x >> (n - 1)) & 1)};
    case AOT_ASR:
        n = n < 32 ? n : 32;
        return (AotShift){(uint32_t)((int32_t)x >> (n == 32 ? 31 : n)), (x >> (n - 1)) & 1};
    case AOT_ROR:
        n &= 31;
        x = n ? (x >> n) | (x << (32 - n)) : x;
        return (AotShift){x, x >> 31};
    default:
        return (AotShift){x, carry};
    }
}

static inline void aot_nzc(DSAotFrame *s, uint32_t result, bool c) {
    const uint32_t nzc = (result & UINT32_C(0x80000000)) |
                         ((uint32_t)(result == 0) << 30) |
                         ((uint32_t)c << 29);
    s->cpsr = (s->cpsr & UINT32_C(0x1fffffff)) | nzc;
}

static inline uint32_t aot_clz32(uint32_t value) {
    return value ? (uint32_t)__builtin_clz(value) : 32;
}

static inline void aot_nz64(DSAotFrame *s, uint64_t value) {
    s->cpsr = (s->cpsr & ~UINT32_C(0xc0000000)) |
              ((uint32_t)(value >> 63) << 31) | ((uint32_t)(value == 0) << 30);
}

static inline uint32_t aot_add(DSAotFrame *s, uint32_t a, uint32_t b,
                               bool carry, bool set_flags) {
    uint64_t sum = (uint64_t)a + b + carry;
    uint32_t result = (uint32_t)sum;
    if (set_flags) {
        bool overflow = (~(a ^ b) & (a ^ result)) >> 31;
        aot_nzc(s, result, sum >> 32);
        s->cpsr = (s->cpsr & ~UINT32_C(0x10000000)) | ((uint32_t)overflow << 28);
    }
    return result;
}

/* Conditions use their ARM encoding, independently of the disassembler API. */
static inline bool aot_condition(const DSAotFrame *s, uint32_t cond) {
    bool n = s->cpsr >> 31;
    bool z = (s->cpsr >> 30) & 1;
    bool c = (s->cpsr >> 29) & 1;
    bool v = (s->cpsr >> 28) & 1;
    switch (cond) {
    case 0: return z;
    case 1: return !z;
    case 2: return c;
    case 3: return !c;
    case 4: return n;
    case 5: return !n;
    case 6: return v;
    case 7: return !v;
    case 8: return c && !z;
    case 9: return !c || z;
    case 10: return n == v;
    case 11: return n != v;
    case 12: return !z && n == v;
    case 13: return z || n != v;
    case 14: return true;
    default: return false;
    }
}

static inline uint32_t aot_itstate(const DSAotFrame *s) {
    return ((s->cpsr >> 25) & 3) | ((s->cpsr >> 8) & 252);
}

static inline void aot_set_itstate(DSAotFrame *s, uint32_t it) {
    s->cpsr &= ~((UINT32_C(63) << 10) | (UINT32_C(3) << 25));
    s->cpsr |= ((it & 252) << 8) | ((it & 3) << 25);
}

static inline void aot_it_advance(DSAotFrame *s, uint32_t it) {
    aot_set_itstate(s, it & 7 ? (it & 224) | ((it << 1) & 31) : 0);
}

static inline void aot_advance_it(DSAotFrame *s, uint32_t it) {
    aot_set_itstate(s, (it & 7) ? (it & 224) | ((it << 1) & 31) : 0);
}

static inline void aot_exchange(DSAotFrame *s, uint32_t target) {
    s->cpsr = (s->cpsr & ~UINT32_C(0x20)) | ((target & 1) << 5);
    s->regs[15] = target & (target & 1 ? ~UINT32_C(1) : ~UINT32_C(3));
}

static inline bool aot_read(DSAotFrame *s, uint32_t address, uint32_t width, uint32_t *out) {
    uint8_t bytes[4] = {0};
    if (!s->read(s->memory, address, bytes, width))
        return false;
    *out = (uint32_t)bytes[0] | ((uint32_t)bytes[1] << 8) |
           ((uint32_t)bytes[2] << 16) | ((uint32_t)bytes[3] << 24);
    return true;
}

static inline bool aot_write(DSAotFrame *s, uint32_t address, uint32_t width, uint32_t value) {
    uint8_t bytes[4] = {(uint8_t)value, (uint8_t)(value >> 8),
                        (uint8_t)(value >> 16), (uint8_t)(value >> 24)};
    return s->write(s->memory, address, bytes, width);
}
#endif
