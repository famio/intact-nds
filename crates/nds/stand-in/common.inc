@ What the assembly files share. ARM9 is defined for the ARM9's image; the other is the ARM7's.

        .syntax unified
#ifdef ARM9
        .arch   armv5te
#else
        .arch   armv4t
#endif
        .arm

        .equ    IO, 0x04000000
        .equ    IME, 0x208
        .equ    POSTFLG, 0x300
        .equ    HALTCNT, 0x301
        .equ    SOUNDBIAS, 0x504

@ Modes for the CPSR, with interrupts masked unless said otherwise.
        .equ    SUPERVISOR, 0xD3
        .equ    INTERRUPT, 0xD2
        .equ    SYSTEM, 0xDF
        .equ    SYSTEM_IRQ_ON, 0x5F

@ From the end of the memory that the game shares with the BIOS.
        .equ    HANDLER, -4
        .equ    WAIT_FLAGS, -8

        .macro  function name
        .global \name
        .type   \name, %function
\name:
        .endm

@ The end of that memory: the DTCM's on the ARM9, wherever the game has moved it.
        .macro  shared_end out
#ifdef ARM9
        mrc     p15, 0, \out, c9, c1, 0
        bic     \out, \out, #0xFF       @ the size and such, below the address
        bic     \out, \out, #0xF00
        add     \out, \out, #0x4000
#else
        mov     \out, #IO               @ the ARM7's memory repeats up to here
#endif
        .endm

@ Calls the game's function in a register, ARM or Thumb.
        .macro  call_in reg
#ifdef ARM9
        blx     \reg
#else
@ It gets a return address in its own state, since a Thumb one that returns by `pop {pc}` stays
@ in Thumb.
        tst     \reg, #1
        adreq   lr, 2f
        adrne   lr, 1f + 1
        bx      \reg
        .thumb
1:      bx      pc
        nop
        .arm
2:
#endif
        .endm

@ Leaves the call if any of the source is in the BIOS, which the ARM7's doesn't give away.
@ Its end is where it begins plus \length bytes, which may go round to 0.
        .macro  refuse_bios source, length, scratch
#ifndef ARM9
        add     \scratch, \source, \length
        cmp     \source, #0x4000
        cmphs   \scratch, #0x4000
        blo     swi_leave
#endif
        .endm
