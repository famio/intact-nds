@ CpuSet, CpuFastSet and LZ77 with 8-bit writes, which games use every frame, after GBATEK's
@ description of what each call does.

#include "common.inc"

        .equ    FILL, 1 << 24
        .equ    WORDS, 1 << 26
        .equ    ONE, 1 << 11            @ of the units left, a count at the top of r12

@ One unit after another, since copies that overlap show it. There is at least one. Four to a
@ branch, which costs more than they do.
        .macro  copy load, store, size
9:      \load   r3, [r0], #\size
        \store  r3, [r1], #\size
        subs    r12, r12, #ONE
        .rept   3
        \load\()ne  r3, [r0], #\size
        \store\()ne r3, [r1], #\size
        subsne  r12, r12, #ONE
        .endr
        bne     9b
        b       swi_leave
        .endm

        .macro  fill store, size
9:      \store  r3, [r1], #\size
        subs    r12, r12, #ONE
        .rept   3
        \store\()ne r3, [r1], #\size
        subsne  r12, r12, #ONE
        .endr
        bne     9b
        b       swi_leave
        .endm

        .text
function cpu_set
        movs    r12, r2, lsl #11
        beq     swi_leave
        tst     r2, #WORDS
        bne     1f
        bic     r0, r0, #1
        bic     r1, r1, #1
        mov     r3, r12, lsr #(11 - 1)  @ in bytes
        refuse_bios r0, r3, r11
        tst     r2, #FILL
        bne     2f
        copy    ldrh, strh, 2
2:      ldrh    r3, [r0]
        fill    strh, 2

1:      bic     r0, r0, #3
        bic     r1, r1, #3
        mov     r3, r12, lsr #(11 - 2)
        refuse_bios r0, r3, r11
        tst     r2, #FILL
        ldrne   r3, [r0]
@ Copies, or fills with r3 if Z is clear.
single_words:
        bne     3f
        copy    ldr, str, 4
3:      fill    str, 4

@ The console takes the count of words for one of bytes when it works out the blocks of eight,
@ so three quarters go as single words.
function cpu_fast_set
        movs    r12, r2, lsl #11
        beq     swi_leave
        bic     r0, r0, #3
        bic     r1, r1, #3
        mov     r3, r12, lsr #(11 - 2)  @ in bytes
        refuse_bios r0, r3, r11
        movs    r11, r12, lsr #(11 + 5)
        beq     3f
        sub     r12, r12, r11, lsl #(11 + 3)
        push    {r2, r4-r9}
        tst     r2, #FILL
        mov     r2, r11
        bne     2f
1:      ldmia   r0!, {r3-r9, r11}
        stmia   r1!, {r3-r9, r11}
        subs    r2, r2, #1
        bne     1b
        pop     {r2, r4-r9}
        cmp     r0, r0                  @ sets Z: a copy
        b       single_words

2:      ldr     r3, [r0]
        .irp    n, 4, 5, 6, 7, 8, 9, 11
        mov     r\n, r3
        .endr
1:      stmia   r1!, {r3-r9, r11}
        subs    r2, r2, #1
        bne     1b
        pop     {r2, r4-r9}
        movs    r11, #1                 @ clears Z: a fill
        b       single_words

3:      tst     r2, #FILL
        ldrne   r3, [r0]
        b       single_words

from    .req    r0
to      .req    r1
back    .req    r2                      @ how far back a copy's bytes are
flags   .req    r3                      @ at the top, those of the blocks to come, then a 1
byte    .req    r4
count   .req    r11
left    .req    r12

        .macro  copy_byte when
        ldrb\when byte, [to, -back]
        strb\when byte, [to], #1
        subs\when count, count, #1
        .endm

function lz77_bytes
        ldr     left, [from]
        mov     count, left, lsr #8
        refuse_bios from, count, flags
        add     from, from, #4
        movs    left, left, lsr #8
        beq     swi_leave
        push    {back, byte}
1:      ldrb    flags, [from], #1
        mov     flags, flags, lsl #24
        orr     flags, flags, #(1 << 23)
2:      movs    flags, flags, lsl #1
        beq     1b                      @ only the 1 was left
        bcs     3f
        ldrb    byte, [from], #1
        strb    byte, [to], #1
        subs    left, left, #1
        bne     2b
        b       4f

3:      ldrb    count, [from], #1
        ldrb    back, [from], #1
        and     byte, count, #0x0F
        add     back, back, byte, lsl #8
        add     back, back, #1
        mov     count, count, lsr #4
        add     count, count, #3
        cmp     count, left             @ the size ends the last copy
        movhi   count, left
        sub     left, left, count
5:      copy_byte
        copy_byte ne
        copy_byte ne
        bne     5b
        cmp     left, #0
        bne     2b
4:      pop     {back, byte}
        b       swi_leave
