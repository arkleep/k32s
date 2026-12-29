ENTRY(k32s_start)
PHDRS {
  constants PT_LOAD FILEHDR PHDRS FLAGS(4);
  data PT_LOAD FLAGS(6);
  code PT_LOAD FLAGS(5);
  tls PT_TLS FLAGS(4);
}
SECTIONS {
  . = 0x3F700100;
  .rodata : {
    KEEP(*(.k32s_header))
    *(.rodata .rodata.* .rodata1 .gnu.linkonce.r.* .irom1.text .rodata_desc .rodata_desc.* .rodata_custom_desc .rodata_custom_desc.*)
    *(.gcc_except_table .gcc_except_table.* .eh_frame .eh_frame.* .xt_except_table .xt_except_desc .xt_except_desc_end .tm_clone_table)
    . = ALIGN(4);
    k32s_init_start = .;
    KEEP(*(SORT_BY_INIT_PRIORITY(EXCLUDE_FILE(*crtend.* *crtbegin.*) .init_array.*)))
    KEEP(*(EXCLUDE_FILE(*crtend.* *crtbegin.*) .init_array))
    k32s_init_end = .;
    k32s_ctors_start = .;
    KEEP(*(EXCLUDE_FILE(*crtend.* *crtbegin.*) .ctors .ctors.*))
    k32s_ctors_end = .;
    k32s_system_start = .;
    KEEP(*(SORT_BY_INIT_PRIORITY(.esp_sys_init_fn.*)))
    k32s_system_end = .;
    . = ALIGN(16);
  } :constants
  .tdata : ALIGN(8) { *(.tdata.k32s_agent) . = k32s_tls_offset; *(.tdata .tdata.* .gnu.linkonce.td.*) } :constants :tls
  .tbss (NOLOAD) : { *(.tbss .tbss.* .gnu.linkonce.tb.*) } :tls
  k32s_tls_start = ADDR(.tdata) + k32s_tls_offset;
  k32s_tls_len = SIZEOF(.tdata) - k32s_tls_offset;
  ASSERT(SIZEOF(.tdata) + SIZEOF(.tbss) <= k32s_tls_end, "k32s: too many thread-local variables")
  k32s_constants_end = ADDR(.tdata) + SIZEOF(.tdata);
  . = 0x3FA10000 + (k32s_constants_end + 15) / 16 * 16 % 0x10000;
  .data : ALIGN(16) { *(.data .data.* .data1 .sdata .sdata.* .dram1 .dram1.* .gnu.linkonce.d.* .jcr .rtc.data .rtc.data.* .rtc.rodata .rtc.rodata.* .rtc.force_fast .rtc.force_fast.* .rtc.force_slow .rtc.force_slow.* .dram2_data) . = ALIGN(16); } :data
  .bss (NOLOAD) : ALIGN(16) { *(.bss .bss.* COMMON .dynbss .sbss .sbss.* .gnu.linkonce.b.* .ext_ram.bss .ext_ram.bss.* .ext_ram_noinit* .noinit .noinit.* .rtc.bss .rtc_noinit .rtc_noinit.*) . = ALIGN(16); } :data
  k32s_heap = .;
  . = 0x40300000 + (ADDR(.data) + SIZEOF(.data)) % 0x10000;
  .text : ALIGN(16) { *(.literal .literal.* .text .text.* .stub .gnu.warning .gnu.linkonce.literal.* .gnu.linkonce.t.*.literal .gnu.linkonce.t.* .iram1 .iram1.* .iram0.text .iram.text .rtc.literal .rtc.text .rtc.text.*) . = ALIGN(16); } :code
  /DISCARD/ : { *(.comment .xt.* .xtensa.info .note.* .iram.data .iram.bss .bootloader_data_rtc_mem .rtc_timer_data_in_rtc_mem) }
}
