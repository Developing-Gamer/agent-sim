/*
 * agent-sim: lets the QEMU of Reims vGPU's Linux release run on a host older than the one it was built on.
 * scripts/mac-host.sh compiles it and starts that QEMU with it in LD_PRELOAD; nothing in the release is changed.
 * SPDX-License-Identifier: GPL-2.0-or-later (it runs inside QEMU, under QEMU's license)
 *
 * - g_variant_builder_init_static: new in GLib 2.84, the one symbol the release needs that Ubuntu 24.04's GLib 2.80
 *   lacks. It may keep the type it is given instead of copying it; g_variant_builder_init, which copies, does the
 *   same work.
 * - uname: with AGENT_SIM_MAC_KERNEL_FLOOR=off the kernel's release reads 7.2.0, the oldest reims-graphics-pci starts
 *   on. agent-sim sets it only when the host's Vulkan device is a CPU implementation such as lavapipe: the floor
 *   guards a GPU's import of the guest's pages, which a CPU device doesn't make. A QEMU built from source has the
 *   same switch through 0001-kernel-floor-off-for-cpu-vulkan.patch.
 */
#define _GNU_SOURCE
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/utsname.h>
#include <unistd.h>

/* weak: QEMU's helper reims-vgpu-compile inherits LD_PRELOAD and has no GLib */
extern void g_variant_builder_init(void *builder, const void *type) __attribute__((weak));

void g_variant_builder_init_static(void *builder, const void *type)
{
	g_variant_builder_init(builder, type);
}

int uname(struct utsname *u)
{
	const char *floor = getenv("AGENT_SIM_MAC_KERNEL_FLOOR");
	int r = (int)syscall(SYS_uname, u);

	if (r == 0 && floor && strcmp(floor, "off") == 0)
		strcpy(u->release, "7.2.0");
	return r;
}
