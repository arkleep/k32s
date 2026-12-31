ENTRY(_start)
PHDRS {
  data PT_LOAD FLAGS(6);
  code PT_LOAD FLAGS(5);
}
SECTIONS {
  . = 0x3FA00000;
  .data : ALIGN(16) {
    *(.rodata .rodata.*)
    *(.data .data.*)
    . = ALIGN(16);
  } :data
  .bss (NOLOAD) : ALIGN(16) { *(.bss .bss.* COMMON) } :data
  . = 0x4009E500;
  .text : ALIGN(16) { *(.start) *(.literal .literal.* .text .text.*) . = ALIGN(16); } :code
  ASSERT(. <= 0x400A0000, "Code exceeds 6912 bytes. Link with sdk/esp32-xip.x for larger programs.")
  /DISCARD/ : { *(.eh_frame .eh_frame.* .xt.* .xtensa.info .comment) }
}
