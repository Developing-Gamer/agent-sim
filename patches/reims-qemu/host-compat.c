/*
 * agent-sim: lets the QEMU of Reims vGPU's Linux release run on a host older than the one it was built on, and gives
 * it the switches a QEMU built from source has through the patches beside this file. scripts/mac-host.sh compiles it
 * and starts that QEMU with it in LD_PRELOAD; no file of the release is changed.
 * SPDX-License-Identifier: GPL-2.0-or-later (it runs inside QEMU, under QEMU's license)
 *
 * - g_variant_builder_init_static: new in GLib 2.84, the one symbol the release needs that Ubuntu 24.04's GLib 2.80
 *   lacks. It may keep the type it is given instead of copying it; g_variant_builder_init, which copies, does the
 *   same work.
 * - uname: with AGENT_SIM_MAC_KERNEL_FLOOR=off the kernel's release reads 7.2.0, the oldest reims-graphics-pci starts
 *   on. agent-sim sets it only when the host's Vulkan device is a CPU implementation such as lavapipe: the floor
 *   guards a GPU's import of the guest's pages, which a CPU device doesn't make
 *   (0001-kernel-floor-off-for-cpu-vulkan.patch).
 * - hid_set_next_idle: with AGENT_SIM_MAC_IDLE_REPORTS=off the USB keyboard reports a key's change and nothing else
 *   (0002-no-idle-reports-from-the-usb-keyboard.patch says why). It is a function of QEMU's own, so its first
 *   instruction becomes a return in this process's memory. A QEMU without that symbol keeps its reports.
 */
#define _GNU_SOURCE
#include <elf.h>
#include <fcntl.h>
#include <link.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/utsname.h>
#include <unistd.h>

static int off(const char *name)
{
	const char *v = getenv(name);

	return v && strcmp(v, "off") == 0;
}

/* weak: QEMU's helper reims-vgpu-compile inherits LD_PRELOAD and has no GLib */
extern void g_variant_builder_init(void *builder, const void *type) __attribute__((weak));

void g_variant_builder_init_static(void *builder, const void *type)
{
	g_variant_builder_init(builder, type);
}

int uname(struct utsname *u)
{
	int r = (int)syscall(SYS_uname, u);

	if (r == 0 && off("AGENT_SIM_MAC_KERNEL_FLOOR"))
		strcpy(u->release, "7.2.0");
	return r;
}

/* where the program itself (the first entry) is loaded */
static int program(struct dl_phdr_info *info, size_t size, void *base)
{
	(void)size;
	*(ElfW(Addr) *)base = info->dlpi_addr;
	return 1;
}

/* the address of a function of the program's, from the symbol table in its file; 0 without one */
static ElfW(Addr) function(const char *name)
{
	ElfW(Addr) base = 0, at = 0;
	struct stat st;
	int fd = open("/proc/self/exe", O_RDONLY | O_CLOEXEC);
	const char *elf = MAP_FAILED;

	if (fd >= 0 && fstat(fd, &st) == 0)
		elf = mmap(NULL, st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
	if (elf != MAP_FAILED) {
		const ElfW(Ehdr) *head = (const void *)elf;
		const ElfW(Shdr) *section = (const void *)(elf + head->e_shoff);

		dl_iterate_phdr(program, &base);
		for (int i = 0; i < head->e_shnum; i++) {
			const ElfW(Sym) *symbol = (const void *)(elf + section[i].sh_offset);

			if (section[i].sh_type != SHT_SYMTAB)
				continue;
			for (size_t n = section[i].sh_size / sizeof(*symbol); n > 0; n--, symbol++)
				if (ELF64_ST_TYPE(symbol->st_info) == STT_FUNC &&
				    strcmp(elf + section[section[i].sh_link].sh_offset + symbol->st_name, name) == 0)
					at = base + symbol->st_value;
		}
		munmap((void *)elf, st.st_size);
	}
	if (fd >= 0)
		close(fd);
	return at;
}

__attribute__((constructor)) static void no_idle_reports(void)
{
	ElfW(Addr) at = off("AGENT_SIM_MAC_IDLE_REPORTS") ? function("hid_set_next_idle") : 0;
	size_t page = (size_t)sysconf(_SC_PAGESIZE);

	if (at && mprotect((void *)(at & -page), page, PROT_READ | PROT_WRITE | PROT_EXEC) == 0) {
		*(unsigned char *)at = 0xc3; /* ret */
		mprotect((void *)(at & -page), page, PROT_READ | PROT_EXEC);
	}
}
