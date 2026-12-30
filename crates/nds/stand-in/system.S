@ The reset, the waits and the small functions, after GBATEK's description of what each call does.

#include "common.inc"

#ifdef ARM9
        .equ    SP_SUPERVISOR, 0x00803FC0
        .equ    SP_INTERRUPT, 0x00803FA0
        .equ    SP_SYSTEM, 0x00803EC0
        .equ    WAY_BACK, 0x027FFE24
        .equ    DEBUGGER_PLACE, 0x027FFFF8
        .equ    CONTROL, 0x12078        @ DTCM and high vectors on, ITCM and caches off
#else
        .equ    SP_SUPERVISOR, 0x0380FFDC
        .equ    SP_INTERRUPT, 0x0380FFB0
        .equ    SP_SYSTEM, 0x0380FF00
        .equ    WAY_BACK, 0x027FFE34
        .equ    DEBUGGER_PLACE, 0x027FFFFA
#endif

        .text
function soft_reset
        mov     r12, #IO
        strb    r12, [r12, #IME]        @ a 0 in the bit that counts
        msr     cpsr_c, #SYSTEM
        ldr     r11, =WAY_BACK          @ now, while the data cache may still have it
        ldr     r11, [r11]
        .irp    n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9
        mov     r\n, #0
        .endr
#ifdef ARM9
        mcr     p15, 0, r0, c7, c5, 0   @ empties the code cache
        mcr     p15, 0, r0, c7, c6, 0   @ and the data cache
        mcr     p15, 0, r0, c7, c10, 4  @ drains the write buffer
        ldr     r12, =CONTROL
        mcr     p15, 0, r12, c1, c0, 0
#endif
        shared_end r12
        mov     r10, #(0x200 / 32)
1:      stmdb   r12!, {r0-r7}
        subs    r10, r10, #1
        bne     1b
        msr     cpsr_c, #SUPERVISOR
        ldr     sp, =SP_SUPERVISOR
        mov     lr, #0
        msr     spsr_cxsf, r0
        msr     cpsr_c, #INTERRUPT
        ldr     sp, =SP_INTERRUPT
        mov     lr, #0
        msr     spsr_cxsf, r0
        msr     cpsr_c, #SYSTEM_IRQ_ON  @ none comes yet: IME is 0
        ldr     sp, =SP_SYSTEM
        mov     lr, r11
        mov     r11, #0
        mov     r12, #0
        bx      lr

@ Games count on how long a turn takes, so the loop has to be these two, in one word.
function wait_by_loop
        adr     r12, 1f + 1
        bx      r12
        .thumb
        .balign 4
1:      subs    r0, #1
        bgt     1b
        bx      pc
        nop
        .arm
        b       swi_leave

#ifdef ARM9
        .macro  halt_cpu
        mcr     p15, 0, r12, c7, c0, 4  @ the value doesn't matter
        .endm

function halt
        halt_cpu
        b       swi_leave
#else
@ r12 is IO here.
        .macro  halt_cpu
        mov     r3, #0x80
        strb    r3, [r12, #HALTCNT]
        .endm

function halt
        mov     r11, #0x80
        b       1f
function sleep
        mov     r11, #0xC0
        b       1f
function custom_halt
        mov     r11, r2
1:      mov     r12, #IO
        strb    r11, [r12, #HALTCNT]
        b       swi_leave
#endif

@ Clears those of the flags in r1 that are up; Z is set if there were none. IME is 0 meanwhile,
@ since the handler sets flags in the same word. r12 is IO, and r11 the end of the shared memory.
        .macro  take_flags
        strb    r12, [r12, #IME]        @ a 0 in the bit that counts
        ldr     r3, [r11, #WAIT_FLAGS]
        tst     r3, r1
        bic     r3, r3, r1
        str     r3, [r11, #WAIT_FLAGS]
        mov     r3, #1
        strb    r3, [r12, #IME]
        .endm

function vblank_intr_wait
        mov     r0, #1
        mov     r1, #1
function intr_wait
        mov     r12, #IO
        shared_end r11
#ifdef ARM9
@ The console's never looks for old flags: it always waits for an interrupt.
        cmp     r0, #0
        moveq   r3, #1
        strbeq  r3, [r12, #IME]
        beq     1f
        take_flags
#else
        take_flags
        beq     1f
        cmp     r0, #0                  @ old flags do unless they are to be dropped
        beq     swi_leave
#endif
1:      halt_cpu
        take_flags
        beq     1b
        b       swi_leave

function is_debugger
        ldr     r12, =DEBUGGER_PLACE
        mov     r0, #0
        strh    r0, [r12]               @ the console tries for memory with it, and games see it
        b       swi_leave

#ifdef ARM9
function custom_post
        mov     r12, #IO
        str     r0, [r12, #POSTFLG]
        b       swi_leave
#else

function get_boot_procs
        mov     r0, #0
        b       swi_leave

@ Goes to the level a step at a time: a jump would be heard.
function sound_bias
        cmp     r0, #0
        movne   r0, #0x200
        ldr     r12, =(IO + SOUNDBIAS)
1:      ldrh    r3, [r12]
        mov     r11, r3, lsl #22        @ the level alone
        cmp     r11, r0, lsl #22
        beq     swi_leave
        addlo   r3, r3, #1
        subhi   r3, r3, #1
        strh    r3, [r12]
        mov     r11, r1
2:      subs    r11, r11, #1
        bgt     2b
        b       1b

@ The code and its constants are where the console shows them to nobody else. The tables needn't
@ be, and wouldn't all fit.
function get_sine
        ldr     r12, =sines
        mov     r11, #0x40
        b       1f
function get_pitch
        ldr     r12, =pitches
        mov     r11, #0x300
1:      cmp     r0, r11
        addlo   r12, r12, r0, lsl #1
        ldrhlo  r0, [r12]
        movhs   r0, #0
        b       swi_leave

function get_volume
        ldr     r12, =volumes
        cmp     r0, #0x2D4
        ldrblo  r0, [r12, r0]
        movhs   r0, #0
        b       swi_leave
#endif
