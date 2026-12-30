/* One of the two BIOSes. build.sh gives where it runs (base), and how many bytes its code and
   constants may take (code_end). */
ENTRY(vectors)
SECTIONS {
    .code base : {
        KEEP(*(.vectors))
        *(EXCLUDE_FILE(*tables.o) .text EXCLUDE_FILE(*tables.o) .text.*)
        *(EXCLUDE_FILE(*tables.o) .rodata EXCLUDE_FILE(*tables.o) .rodata.*)
    }
    .tables : { *tables.o(.rodata .rodata.*) }
    .writable : { *(.data .data.* .bss .bss.* COMMON) }
    /DISCARD/ : { *(.comment .note* .ARM.*) }
}
ASSERT(SIZEOF(.code) <= code_end, "the code and its constants go too far")
ASSERT(SIZEOF(.writable) == 0, "a BIOS has no memory of its own for variables")
