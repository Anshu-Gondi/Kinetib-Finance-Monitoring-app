#ifndef ZAKANTO_H
#define ZAKANTO_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef enum ZakantoStatus {
    ZAKANTO_OK = 0,
    ZAKANTO_INVALID_ARG = 1,
    ZAKANTO_BUFFER_TOO_SMALL = 2,
    ZAKANTO_IO_ERROR = 3,
    ZAKANTO_MISMATCH = 4
} ZakantoStatus;

enum ZakantoCpuFeatures {
    ZAKANTO_FEAT_SSE42 = 1u << 0,
    ZAKANTO_FEAT_AVX2 = 1u << 1,
    ZAKANTO_FEAT_AVX512 = 1u << 2,
    ZAKANTO_FEAT_NEON = 1u << 3,
    ZAKANTO_FEAT_DOTPROD = 1u << 4,
    ZAKANTO_FEAT_AES_NI = 1u << 5
};

typedef struct ZakantoSignals {
    uint64_t simd_lanes;
    uint64_t cpu_count;
    uint64_t cpu_features;
    uint64_t machine_id_hash64;
    uint64_t first_run_unix_secs;
    uint64_t current_unix_secs;
    int32_t battery_percent;
    uint32_t battery_charging;
    uint64_t hw_entropy_seed;
} ZakantoSignals;

int32_t zakanto_collect_signals(
    uint64_t first_run_unix_secs,
    uint64_t current_unix_secs,
    uint64_t machine_id_hash64,
    int32_t battery_percent,
    uint32_t battery_charging,
    uint64_t entropy_seed,
    ZakantoSignals *out_signals
);

int32_t zakanto_derive_key(
    const ZakantoSignals *signals,
    const uint8_t *domain_salt,
    size_t domain_salt_len,
    const uint8_t *machine_id,
    size_t machine_id_len,
    uint8_t *out_key32,
    size_t out_key32_len
);

int32_t zakanto_verify_key_ct(
    const uint8_t *expected_key32,
    const uint8_t *actual_key32,
    size_t key_len
);

/* Derives a key-dependent runtime word/gate so wrong keys corrupt real constants/logic. */
int32_t zakanto_unmask_word(
    const uint8_t *key32,
    size_t key_len,
    uint64_t slot_index,
    uint64_t masked_word,
    uint64_t *out_word
);

#ifdef __cplusplus
}
#endif

#if defined(__cplusplus)
namespace zakanto {

struct alignas(64) CacheAlignedKey32 {
    uint8_t bytes[32];
    uint64_t seal_tag;
    uint8_t _pad[24];
};

inline bool unmask_runtime_word(
    const CacheAlignedKey32 &key,
    uint64_t slot_index,
    uint64_t masked_word,
    uint64_t &out_word
) noexcept {
    return zakanto_unmask_word(key.bytes, 32, slot_index ^ key.seal_tag, masked_word, &out_word) == ZAKANTO_OK;
}

} // namespace zakanto
#endif

#endif
