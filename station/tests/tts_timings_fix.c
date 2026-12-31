/* Проверка поиска патча TTS.Timings (Nullable<float>::getValue) на синтетике и реальных ELF-файлах maind. */
#include "../tts_timings_fix.h"
#include <stdio.h>
#include <stdlib.h>

static void put32(unsigned char *buf, size_t off, uint32_t v) {
    for (size_t b = 0; b < 4; b++) buf[off + b] = (unsigned char)(v >> (8 * b));
}

static uint32_t enc_adrp(uintptr_t pc, uintptr_t target, uint32_t rd) {
    int64_t pages = ((int64_t)(target & ~(uintptr_t)0xfff) - (int64_t)(pc & ~(uintptr_t)0xfff)) >> 12;
    uint32_t immlo = (uint32_t)(pages & 3);
    uint32_t immhi = (uint32_t)((pages >> 2) & 0x7ffff);
    return 0x90000000u | (immlo << 29) | (immhi << 5) | (rd & 31u);
}

static uint32_t enc_add_imm(uintptr_t target, uint32_t rd, uint32_t rn) {
    return 0x91000000u | (((uint32_t)(target & 0xfffu)) << 10) | ((rn & 31u) << 5) | (rd & 31u);
}

static uint32_t enc_bl(uintptr_t pc, uintptr_t target) {
    int64_t delta = ((int64_t)target - (int64_t)pc) / 4;
    return 0x94000000u | ((uint32_t)delta & 0x03ffffffu);
}

static int run_synthetic(int with_has_ref, int guard_in_between, int bad_offset) {
    static const char skip[] = "\0 Skip TTS timings due to no interruption and command spotters.";
    static const char has_val[] = "\0hasValue()";
    enum { CODE_SIZE = 0x1000, DATA_SIZE = 0x400 };
    const uintptr_t data_base = 0x600000, code_base = 0x1e7c000;
    const uintptr_t skip_addr = data_base + 0x081;
    const uintptr_t has_addr = data_base + 0x181;

    unsigned char *data = calloc(1, DATA_SIZE);
    unsigned char *code = calloc(1, CODE_SIZE);
    if (!data || !code) return 0;
    memcpy(data + 0x080, skip, sizeof skip);
    memcpy(data + 0x180, has_val, sizeof has_val);

    /* handleTtsTimings: skip ref at +0x010, call site at +0x2fc, getValue at +0x600, verify at +0x700 */
    const uintptr_t skip_ref = code_base + 0x010;
    const uintptr_t call_at = code_base + 0x2fc;
    const uintptr_t getval = code_base + 0x600;
    const uintptr_t verify = code_base + 0x700;

    put32(code, skip_ref - 4 - code_base, enc_adrp(skip_ref - 4, skip_addr, 1));
    put32(code, skip_ref - code_base, enc_add_imm(skip_addr, 1, 1));

    /* str x0, [sp, #0x20] ; add x0, sp, #0x20 ; bl getval */
    uint32_t str_imm = bad_offset ? 5u : 4u; /* 4*8 = 0x20, 5*8 = 0x28 */
    size_t str_off = guard_in_between ? (call_at - 12 - code_base) : (call_at - 8 - code_base);
    put32(code, str_off, 0xf90003e0u | (str_imm << 10));
    if (guard_in_between) put32(code, call_at - 8 - code_base, 0x36000040u); /* tbz w0, #0, ... */
    put32(code, call_at - 4 - code_base, 0x910003e0u | (0x20u << 10));
    put32(code, call_at - code_base, enc_bl(call_at, getval));

    /* getValue: stp; mov; bl verify; ldr s0, [x0]; ldp; ret */
    put32(code, getval + 0x00 - code_base, 0xa9bf7bfdu);
    put32(code, getval + 0x04 - code_base, 0x910003fdu);
    put32(code, getval + 0x08 - code_base, enc_bl(getval + 0x08, verify));
    put32(code, getval + 0x0c - code_base, 0xbd400000u); /* ldr s0, [x0] */
    put32(code, getval + 0x10 - code_base, 0xd65f03c0u);

    /* verify: ldrb w8, [x0, #4]; cbz w8, ...; adrp+add hasValue() */
    put32(code, verify + 0x00 - code_base, 0x39401008u); /* ldrb w8, [x0, #4] */
    if (with_has_ref) {
        put32(code, verify + 0x20 - code_base, enc_adrp(verify + 0x20, has_addr, 3));
        put32(code, verify + 0x24 - code_base, enc_add_imm(has_addr, 3, 3));
    }

    struct ff_seg segs[] = {{data_base, data, DATA_SIZE, 0}, {code_base, code, CODE_SIZE, 1}};
    struct ff_patch patch;
    enum ff_result fr = ff_find(segs, 2, 1, &patch);
    enum ff_result r = tt_find(segs, 2, 1, &patch);
    int want_match = with_has_ref && !guard_in_between && !bad_offset;
    int ok = fr == FF_NOT_NEEDED && (want_match
        ? (r == FF_FOUND && patch.vaddr == call_at && patch.len == 4
           && patch.bytes[0] == 0x00 && patch.bytes[1] == 0x00
           && patch.bytes[2] == 0x40 && patch.bytes[3] == 0xbd)
        : (r == FF_NOT_NEEDED));
    free(code);
    free(data);
    return ok;
}

int main(int argc, char **argv) {
    if (!run_synthetic(1, 0, 0) || !run_synthetic(0, 0, 0)
        || !run_synthetic(1, 1, 0) || !run_synthetic(1, 0, 1)) {
        puts("tts_timings_fix synthetic: FAIL");
        return 1;
    }
    for (int k = 1; k < argc; k++) {
        FILE *f = fopen(argv[k], "rb");
        if (!f) return 1;
        fseek(f, 0, SEEK_END);
        long size = ftell(f);
        rewind(f);
        unsigned char *d = malloc((size_t)size);
        if (!d || fread(d, 1, (size_t)size, f) != (size_t)size) return 1;
        fclose(f);
        int a64 = d[4] == 2;
        struct ff_seg segs[8];
        int n = 0;
        uint32_t phoff = ff_u32(d + (a64 ? 32 : 28)), phsize = a64 ? 56 : 32, count = ff_u16(d + (a64 ? 56 : 44));
        for (uint32_t i = 0; i < count && n < 8; i++) {
            const unsigned char *p = d + phoff + i * phsize;
            uint32_t flags = ff_u32(p + (a64 ? 4 : 24));
            if (ff_u32(p) != 1 || !(flags & 4) || (flags & 2)) continue;
            segs[n].data = d + ff_u32(p + (a64 ? 8 : 4));
            segs[n].vaddr = ff_u32(p + (a64 ? 16 : 8));
            segs[n].size = ff_u32(p + (a64 ? 32 : 16));
            segs[n++].exec = (int)(flags & 1);
        }
        struct ff_patch patch;
        enum ff_result r = tt_find(segs, n, a64, &patch);
        if (r == FF_FOUND) printf("%s: fix at 0x%lx, %u bytes\n", argv[k], (unsigned long)patch.vaddr, patch.len);
        else printf("%s: %s\n", argv[k], r == FF_NOT_NEEDED ? "not needed" : "unknown code");
        free(d);
    }
    return 0;
}
