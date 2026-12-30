@ Div and Sqrt, a bit at a time without a loop: on the ARM9 a branch costs as much as three
@ instructions here, where nothing is cached.

#include "common.inc"

        .text
@ r0 / r1 to r0, the remainder to r1, and the quotient without its sign to r3.
function div
        cmp     r1, #0
        beq     1f
        eor     r12, r0, r1             @ the quotient's sign, at the top
        movs    r11, r0                 @ the remainder's
        rsbmi   r0, r0, #0
        cmp     r1, #0
        rsbmi   r1, r1, #0
        mov     r3, #0
@ What is left is shifted down for the comparison, as the divisor might overflow going up. Where
@ a quotient has none of eight bits, they are passed over.
        .irp    low, 24, 16, 8, 0
        cmp     r1, r0, lsr #\low
        bhi     2f
        .irp    n, 7, 6, 5, 4, 3, 2, 1, 0
        cmp     r1, r0, lsr #(\low + \n)
        subls   r0, r0, r1, lsl #(\low + \n)
        orrls   r3, r3, #(1 << (\low + \n))
        .endr
2:
        .endr
        cmp     r11, #0
        rsbmi   r0, r0, #0
        mov     r1, r0
        cmp     r12, #0
        mov     r0, r3
        rsbmi   r0, r0, #0
        b       swi_leave
1:      movs    r1, r0
        mov     r3, #1
        mov     r0, #1
        mvnmi   r0, #0
        b       swi_leave

@ For each bit n of the root from the top: with the root so far as r, bit n belongs to it if what
@ is left of the number is at least (2r + 2^n) * 2^n. r12 has 2r * 2^n.
function sqrt
        mov     r12, #0
        .irp    n, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0
        add     r11, r12, #(1 << (2 * \n))
        cmp     r0, r11
        mov     r12, r12, lsr #1
        subhs   r0, r0, r11
        addhs   r12, r12, #(1 << (2 * \n))
        .endr
        mov     r0, r12
        b       swi_leave
