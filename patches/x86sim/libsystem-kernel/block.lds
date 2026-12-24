/* The part of libsystem_kernel.dylib (x86Sim 0.8.1) that holds the phone's side of shared message queues, mach_sq.c:
   the addresses 0x84c60 to 0x885e4. The rest of the library calls it at the addresses in .entry (entry.S). */
FIRST = 0x84c60;
LAST = 0x885e4;

SECTIONS {
  . = FIRST + SLIDE;
  .block : { KEEP(*(.entry)) *(.text .text.*) *(.rodata .rodata.*) }
  ASSERT(SIZEOF(.block) <= LAST - FIRST, "mach_sq.c is too large for its place in the library")
  .got : { *(.got .got.plt) }
  .data : { *(.data .data.* .bss .bss.*) }
  ASSERT(SIZEOF(.got) == 0 && SIZEOF(.data) == 0, "only code and constants can go into the library")
  /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}

/* what it uses of the library */
sq_state = 0x472340 + SLIDE;
sq_view = 0x472348 + SLIDE;
sq_pid = 0x472358 + SLIDE;
mach_task_self_ = 0xd2edc + SLIDE;

bsdthread_registered = 0x52160 + SLIDE;
__simple_printf = 0x35360 + SLIDE;
__simple_abort = 0x35bc0 + SLIDE;
__darling_vdso_clock_gettime = 0x37850 + SLIDE;
dserver_rpc_mach_sq_attach = 0xaf3a0 + SLIDE;
dserver_rpc_mach_msg_overwrite = 0x96080 + SLIDE;
dserver_rpc_mach_msg_sq_receive = 0xaf7d0 + SLIDE;
dserver_rpc_mach_port_insert_member = 0x97ee0 + SLIDE;
dserver_rpc_mach_port_extract_member = 0x983f0 + SLIDE;
dserver_rpc_mk_timer_arm = 0xa10b0 + SLIDE;
dserver_rpc_mk_timer_cancel = 0xa15a0 + SLIDE;
