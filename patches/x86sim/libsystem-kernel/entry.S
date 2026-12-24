// Where the library calls the block. mach_sq_init, _prepare, _postfork_child, _defer_signal and _msg are where x86Sim
// has them; 0053-libsystem-kernel-run-loops-without-calls.py points the calls for port sets and timers at the others.
	.section .entry, "ax", @progbits
	.macro at address, function
	.fill 0x\address - 0x84c60 - (. - start), 1, 0xcc
	jmp \function
	.endm
start:
	at 84c60 mach_sq_init
	at 84c70 mach_sq_insert_member
	at 84c80 mach_sq_extract_member
	at 84c90 mach_sq_timer_arm
	at 84ca0 mach_sq_timer_cancel
	at 84d40 mach_sq_prepare
	at 84f00 mach_sq_postfork_child
	at 84f30 mach_sq_defer_signal
	at 84fd0 mach_sq_msg
	.balign 16, 0xcc
