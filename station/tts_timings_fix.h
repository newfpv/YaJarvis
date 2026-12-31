/*
 * В старых прошивках (2024–2025) VoiceServiceState::handleTtsTimings разбирает серверную
 * директиву TTS.Timings и читает timings[i]["time"] через getFloatNullable(...).getValue().
 * Когда облако Яндекса присылает элемент таймингов без поля "time", getFloatNullable возвращает
 * пустой Nullable<float> (0.0f, hasValue=0), а безусловный вызов getValue() уходит в
 * Nullable.h:55 VERIFY(hasValue()) -> abort() (SIGABRT) на каждом голосовом ответе Алисы.
 *
 * Правим одну инструкцию в памяти процесса: заменяем `bl Nullable<float>::getValue` внутри
 * handleTtsTimings на `ldr s0, [x0]` (0xbd400000). Если поле "time" есть, загружается его
 * точное значение float; если поля нет — getFloatNullable уже обнулил стек, загружается 0.0f
 * без фатального abort(). Файлы прошивки не меняются; при любом несовпадении сигнатуры или в
 * уже исправленной прошивке (с проверкой hasValue до getValue) код не трогаем.
 */
#ifndef JARVIS_TTS_TIMINGS_FIX_H
#define JARVIS_TTS_TIMINGS_FIX_H

#include "flac_fix.h"

static int tt_bl_target(uintptr_t pc, uint32_t op, uintptr_t *out) {
    if ((op & 0xfc000000u) != 0x94000000u) return 0;
    uint32_t imm = (op & 0x03ffffffu) << 6;
    int64_t delta = (int64_t)((int32_t)imm >> 4);
    int64_t target = (int64_t)pc + delta;
    if (target < 0) return 0;
    *out = (uintptr_t)target;
    return 1;
}

static const struct ff_seg *tt_exec_seg(const struct ff_seg *segs, int count, uintptr_t addr, size_t need) {
    for (int i = 0; i < count; i++) {
        if (!segs[i].exec || segs[i].size < need) continue;
        if (addr >= segs[i].vaddr && addr - segs[i].vaddr <= segs[i].size - need) return &segs[i];
    }
    return NULL;
}

static int tt_is_nullable_float_getvalue(const struct ff_seg *segs, int count, uintptr_t callee, uintptr_t has_str) {
    const struct ff_seg *cs = tt_exec_seg(segs, count, callee, 0x18);
    if (!cs) return 0;
    size_t coff = (size_t)(callee - cs->vaddr);
    for (size_t k = 0; k + 8 <= 0x18; k += 4) {
        uintptr_t verify = 0;
        if (!tt_bl_target(callee + k, ff_u32(cs->data + coff + k), &verify)) continue;
        if (ff_u32(cs->data + coff + k + 4) != 0xbd400000u) continue; /* ldr s0, [x0] */
        const struct ff_seg *vs = tt_exec_seg(segs, count, verify, 0x40);
        if (!vs) continue;
        size_t voff = (size_t)(verify - vs->vaddr);
        size_t vlim = vs->size - voff < 0x100 ? vs->size - voff : 0x100;
        int has_ldrb = 0, has_ref = 0;
        for (size_t j = 0; j + 4 <= vlim; j += 4) {
            uint32_t vo = ff_u32(vs->data + voff + j);
            if ((vo & 0xffffffe0u) == 0x39401000u) has_ldrb = 1; /* ldrb wN, [x0, #4] */
            if (ff_a64_ref(vs->data, vs->vaddr, voff + j, has_str)) has_ref = 1;
        }
        if (has_ldrb && has_ref) return 1;
    }
    return 0;
}

static enum ff_result tt_find(const struct ff_seg *segs, int count, int a64, struct ff_patch *out) {
    if (!a64) return FF_NOT_NEEDED;
    static const char skip[] = "\0 Skip TTS timings due to no interruption and command spotters.";
    static const char has_value[] = "\0hasValue()";
    uintptr_t skip_str = 0, has_str = 0;
    for (int i = 0; i < count; i++) {
        if (!skip_str) {
            const unsigned char *p = ff_mem(segs[i].data, segs[i].size, skip, sizeof skip - 1);
            if (p) skip_str = segs[i].vaddr + (uintptr_t)(p - segs[i].data) + 1;
        }
        if (!has_str) {
            const unsigned char *p = ff_mem(segs[i].data, segs[i].size, has_value, sizeof has_value);
            if (p) has_str = segs[i].vaddr + (uintptr_t)(p - segs[i].data) + 1;
        }
    }
    if (!skip_str || !has_str) return FF_NOT_NEEDED;

    int found = 0;
    for (int i = 0; i < count; i++) {
        if (!segs[i].exec) continue;
        const struct ff_seg *s = &segs[i];
        for (size_t add = 0; add + 4 <= s->size; add += 4) {
            if (!ff_a64_ref(s->data, s->vaddr, add, skip_str)) continue;
            size_t end = add + 0x600 < s->size ? add + 0x600 : s->size;
            for (size_t at = add + 0x80; at + 4 <= end; at += 4) {
                uintptr_t callee = 0;
                if (!tt_bl_target(s->vaddr + at, ff_u32(s->data + at), &callee)) continue;
                uint32_t prev2 = ff_u32(s->data + at - 8);
                uint32_t prev1 = ff_u32(s->data + at - 4);
                /* Безусловный вызов после getFloatNullable: str x0, [sp, #K]; add x0, sp, #K; bl getValue. */
                if ((prev2 & 0xffc003ffu) != 0xf90003e0u) continue;
                if ((prev1 & 0xffc003ffu) != 0x910003e0u) continue;
                if (((prev2 >> 10) & 0xfffu) * 8u != ((prev1 >> 10) & 0xfffu)) continue;
                if (!tt_is_nullable_float_getvalue(segs, count, callee, has_str)) continue;
                found++;
                out->vaddr = s->vaddr + at;
                out->bytes[0] = 0x00;
                out->bytes[1] = 0x00;
                out->bytes[2] = 0x40;
                out->bytes[3] = 0xbd; /* ldr s0, [x0] */
                out->len = 4;
            }
        }
    }
    if (found == 1) return FF_FOUND;
    return found == 0 ? FF_NOT_NEEDED : FF_UNKNOWN;
}

#endif
