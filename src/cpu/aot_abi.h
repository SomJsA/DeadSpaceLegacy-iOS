/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#ifndef TOUCHHLE_DS_AOT_ABI_H
#define TOUCHHLE_DS_AOT_ABI_H

#include <stdint.h>

#define DS_AOT_ABI_VERSION 1
#define DS_AOT_BLOCK_ABI_VERSION 2

enum DSAotResult {
    DS_AOT_CONTINUE = 0,
    DS_AOT_SVC = 1,
    DS_AOT_MEMORY_FAULT = 2,
    DS_AOT_UNSUPPORTED = 3,
    DS_AOT_MISSING_PC = 4
};

typedef struct DSAotFrame {
    /* regs[15] never contains the Thumb bit. CPSR bit 5 is the mode. */
    uint32_t regs[16];
    uint32_t extregs[64];
    uint32_t cpsr;
    uint32_t fpscr;
    /* Callbacks copy complete ranges and return 1 (success) or 0 (failure).
       memory, source and destination pointers are valid only for this call. */
    void *memory;
    uint32_t (*read)(void *memory, uint32_t address, uint8_t *dst, uint32_t size);
    uint32_t (*write)(void *memory, uint32_t address, const uint8_t *src, uint32_t size);
    /* Decrement once for every executed instruction, including failed predicates.
       Return with regs[15] at the next instruction when the budget is exhausted. */
    uint64_t ticks_left;
    /* DS_AOT_SVC includes the service immediate and leaves the PC advanced.
       DS_AOT_UNSUPPORTED leaves the PC at the rejected instruction. */
    uint32_t svc_number;
    uint32_t fault_encoding;
    /* ABI 2 only. The host must regain dispatch before executing this
       exclusive guest PC. UINT32_MAX means there is no host boundary.
       Inside one invocation, check this field, the remaining tick budget,
       and the expected PC/mode before each additional fallthrough
       instruction. Control transfers, host services and faults end the block. */
    uint32_t stop_before_pc;
} DSAotFrame;

typedef struct DSAotImage {
    /* UTF-8 basename of the exact Mach-O loaded by the host. */
    const char *name;
    uint32_t image_base;
    uint8_t sha256[32];
} DSAotImage;

#ifdef __cplusplus
extern "C" {
#endif
uint32_t ds_aot_abi_version(void);
const uint8_t *ds_aot_guest_sha256(void);
uint32_t ds_aot_guest_image_base(void);
/* Writes the count and returns static storage; zero may return NULL. */
const DSAotImage *ds_aot_dependency_images(uint32_t *count);
uint32_t ds_aot_dispatch(DSAotFrame *frame, uint32_t pc_and_mode);

/* Exclusive monitor helpers are host symbols, and do not change the ABI 2
   frame layout. Pass only the active frame's opaque memory pointer. */
void ds_aot_exclusive_set(void *memory, uint32_t address, uint32_t size);
uint32_t ds_aot_exclusive_test_clear(void *memory, uint32_t address, uint32_t size);
void ds_aot_exclusive_clear(void *memory);
/* A32 rejects null-region and unaligned exclusive accesses and clears the
   monitor when it rejects them. T32 applies its instruction-specific checks
   in the generated code instead. */
uint32_t ds_aot_exclusive_validate_arm(void *memory, uint32_t address, uint32_t size);
#ifdef __cplusplus
}
#endif
#endif
