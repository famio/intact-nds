@ The vectors, and the way in and out of exceptions, interrupts and SWIs. The stack frames are
@ GBATEK's and what test programs find; the functions are made after GBATEK's description of what
@ each call does.

#include "common.inc"

#ifdef ARM9
        .equ    DEBUG_TOP, 0x027FFD9C
#else
        .equ    DEBUG_TOP, 0x0380FFDC
#endif

        .section .vectors, "ax"
        .global vectors
vectors:
        b       debug                   @ reset: a jump to 0 or an unused SWI
        b       debug                   @ undefined
        b       on_swi
        b       debug                   @ prefetch abort
        b       debug                   @ data abort
        b       debug                   @ reserved
        b       on_interrupt
        b       debug                   @ FIQ

        .text
@ Every exception that isn't an interrupt or an SWI goes to the debug handler, if there is one.
@ The stack is a byte off, as the console's is: the test program arm7wrestler checks that. LDM
@ and STM don't mind, but a load of one word from sp itself would come rotated.
debug:
        ldr     sp, =(DEBUG_TOP + 1 - 12)
        stmib   sp, {r12, lr}
        mrs     r12, spsr
        str     r12, [sp]
        ldr     r12, [sp, #11]          @ at DEBUG_TOP
        cmp     r12, #0
1:      beq     1b
        call_in r12
        ldmia   sp!, {r12}
        msr     spsr_cxsf, r12
        ldmia   sp!, {r12, lr}
        subs    pc, lr, #4

@ Games' thread switching reads and changes these six words.
on_interrupt:
        push    {r0-r3, r12, lr}
        shared_end r0
        ldr     r3, [r0, #HANDLER]
        call_in r3
        pop     {r0-r3, r12, lr}
        subs    pc, lr, #4

@ The functions run in system mode, so that an interrupt can come and its handler use SWIs. They
@ begin with the caller's registers but r12, keep r2, r4 to r10, sp and lr, and end at swi_leave.
on_swi:
        sub     sp, sp, #16
        stmib   sp, {r11, r12, lr}
        mrs     r12, spsr
        str     r12, [sp]
        tst     r12, #0x80              @ whether the caller masks interrupts
        ldrb    r12, [lr, #-2]          @ the number, in ARM and Thumb code alike
        msrne   cpsr_c, #0x9F
        msreq   cpsr_c, #0x1F
        cmp     r12, #0x20
        ldrlo   pc, [pc, r12, lsl #2]
        b       swi_leave
functions:
        .word   soft_reset, vectors, vectors, wait_by_loop              @ 0x00
        .word   intr_wait, vblank_intr_wait, halt                       @ 0x04
#ifdef ARM9
        .word   vectors, vectors                                        @ 0x07
#else
        .word   sleep, sound_bias
#endif
        .word   div, vectors, cpu_set, cpu_fast_set                     @ 0x09
        .word   sqrt, get_crc16, is_debugger                            @ 0x0D
        .word   bit_unpack, lz77_bytes, lz77_calls, huffman_calls       @ 0x10
        .word   runs_bytes, runs_calls                                  @ 0x14
#ifdef ARM9
        .word   diff8, vectors, diff16, vectors                         @ 0x16
        .word   vectors, vectors, vectors, vectors                      @ 0x1A
        .word   vectors, custom_post                                    @ 0x1E
#else
        .word   vectors, vectors, vectors, vectors                      @ 0x16
        .word   get_sine, get_pitch, get_volume, get_boot_procs         @ 0x1A
        .word   vectors, custom_halt                                    @ 0x1E
#endif
        .if     . - functions - 0x20 * 4
        .error  "the table has to have all 32 functions"
        .endif

@ The functions that are in C, which keep r2 and lr themselves only where the compiler likes.
        .macro  in_c name, function
\name:
        push    {r2, lr}
        bl      \function
        b       leave_c
        .endm

        in_c    bit_unpack, unpack_bits
        in_c    lz77_calls, unpack_lz77
        in_c    huffman_calls, unpack_huffman
        in_c    runs_bytes, unpack_runs_bytes
        in_c    runs_calls, unpack_runs
#ifdef ARM9
        in_c    diff8, undo_diff8
        in_c    diff16, undo_diff16
#endif

get_crc16:
        push    {r1, r2, lr}
        bl      crc16
        pop     {r1, r2, lr}
        cmp     r2, #0
        beq     swi_leave
        add     r12, r1, r2             @ the last two bytes, wherever they are
        ldrb    r3, [r12, #-2]
        ldrb    r11, [r12, #-1]
        orr     r3, r3, r11, lsl #8
        b       swi_leave

leave_c:
        pop     {r2, lr}
function swi_leave
        msr     cpsr_c, #SUPERVISOR
        ldr     r12, [sp], #4
        msr     spsr_cxsf, r12
        ldmia   sp!, {r11, r12, pc}^

#ifndef ARM9
@ call_game(a, b, c, function), for the C code. The ARM9's compiler does the same with BLX.
function call_game
        push    {r4, lr}
        call_in r3
        pop     {r4, lr}
        bx      lr
#endif
