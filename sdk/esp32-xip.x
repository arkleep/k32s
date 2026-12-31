ENTRY(_start)
PHDRS {
  constants PT_LOAD FILEHDR PHDRS FLAGS(4);
  code PT_LOAD FLAGS(5);
  data PT_LOAD FLAGS(6);
}
SECTIONS {
  . = 0x3F400000 + SIZEOF_HEADERS;
  .rodata : ALIGN(16) { *(.rodata .rodata.*) . = ALIGN(16); } :constants
  constants_end = .;
  . = 0x3FA00000;
  .data : ALIGN(16) { *(.data .data.*) . = ALIGN(16); } :data
  .bss (NOLOAD) : ALIGN(16) { *(.bss .bss.* COMMON) } :data
  . = 0x40400000 + (constants_end - 0x3F400000) + SIZEOF(.data);
  .text : ALIGN(16) { *(.start) *(.literal .literal.* .text .text.*) . = ALIGN(16); } :code
  /DISCARD/ : { *(.eh_frame .eh_frame.* .xt.* .xtensa.info .comment) }
}
