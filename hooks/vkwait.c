// A Vulkan layer for mtlvk, the Linux process that draws the phone's Metal on Vulkan: on a CPU driver (Mesa's
// lavapipe) it sleeps where Mesa spins.
//
// mtlvk's completion thread waits for any of several timeline semaphores: the progress of the work in flight first,
// then the shared events that work signals and the semaphore that wakes the thread. Mesa can sleep on one of lavapipe's
// timelines but not on several, so its vkWaitSemaphores with VK_SEMAPHORE_WAIT_ANY_BIT reads them in a loop without a
// pause until one is reached (__vk_sync_wait_many). That kept a core busy for as long as a frame was being drawn, about
// as much CPU as all the rest of mtlvk together, and longer the busier the machine was.
//
// Here such a wait sleeps on its first semaphore, the one a finished frame signals, so frames complete as soon as
// before; the others are looked at every SLICE_NS. On any other device (a GPU, whose driver can wait for several) the
// layer changes nothing.
//
// scripts/phone.sh loads it into mtlvk (AGENT_SIM_VKWAIT=0: not); hooks/build.sh builds it on Linux.
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <vulkan/vk_layer.h>
#include <vulkan/vulkan.h>

// How late another semaphore than the first can be seen. The completion thread used 0.65 cores in a scroll with Mesa's
// wait, 0.10 with 250 us here, 0.07 with 500 and 0.06 with 1000; none of 2000 waits of a phone ended by another one.
#define SLICE_NS 1000000ull

// What is below the layer, for each instance and device: found by the loader's table pointer, which every handle of one
// instance (its physical devices too) or device starts with
struct below {
	struct below *next;
	void *key;
	VkInstance instance;
	PFN_vkGetInstanceProcAddr instance_proc;
	PFN_vkGetDeviceProcAddr device_proc;
	PFN_vkWaitSemaphores wait;   // NULL: not a CPU device, or one without timeline semaphores
	PFN_vkGetSemaphoreCounterValue value;
};
static struct below *list;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

static struct below find(const void *handle) {
	struct below found = {0};
	void *key = *(void *const *)handle;
	pthread_mutex_lock(&lock);
	for (struct below *b = list; b; b = b->next)
		if (b->key == key) found = *b;
	pthread_mutex_unlock(&lock);
	return found;
}
static void add(const void *handle, struct below b) {
	struct below *n = malloc(sizeof *n);
	if (!n) abort();
	*n = b;
	n->key = *(void *const *)handle;
	pthread_mutex_lock(&lock);
	n->next = list;
	list = n;
	pthread_mutex_unlock(&lock);
}
static void drop(void *key) {
	pthread_mutex_lock(&lock);
	for (struct below **p = &list; *p; p = &(*p)->next)
		if ((*p)->key == key) {
			struct below *gone = *p;
			*p = gone->next;
			free(gone);
			break;
		}
	pthread_mutex_unlock(&lock);
}

static uint64_t now_ns(void) {
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec;
}
static VkSemaphoreWaitInfo only(const VkSemaphoreWaitInfo *info, uint32_t i) {
	return (VkSemaphoreWaitInfo){
		.sType = VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
		.semaphoreCount = 1,
		.pSemaphores = &info->pSemaphores[i],
		.pValues = &info->pValues[i],
	};
}
static VKAPI_ATTR VkResult VKAPI_CALL wait_semaphores(VkDevice device, const VkSemaphoreWaitInfo *info,
                                                      uint64_t timeout) {
	struct below b = find(device);
	if (!(info->flags & VK_SEMAPHORE_WAIT_ANY_BIT) || info->semaphoreCount < 2 || !timeout)
		return b.wait(device, info, timeout);
	uint64_t start = now_ns(), end = timeout > UINT64_MAX - start ? UINT64_MAX : start + timeout;
	for (;;) {
		for (uint32_t i = 0; i < info->semaphoreCount; i++) {
			uint64_t value;
			VkResult r = b.value(device, info->pSemaphores[i], &value);
			if (r != VK_SUCCESS) return r;
			if (value < info->pValues[i]) continue;
			// the answer is the driver's own wait, which orders the caller's reads after the work, not the counter
			VkSemaphoreWaitInfo reached = only(info, i);
			r = b.wait(device, &reached, 0);
			if (r != VK_TIMEOUT) return r;
		}
		uint64_t now = now_ns();
		if (now >= end) return VK_TIMEOUT;
		VkSemaphoreWaitInfo first = only(info, 0);
		VkResult r = b.wait(device, &first, end - now < SLICE_NS ? end - now : SLICE_NS);
		if (r != VK_TIMEOUT) return r;
	}
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL instance_proc(VkInstance instance, const char *name);
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL device_proc(VkDevice device, const char *name);

static VKAPI_ATTR VkResult VKAPI_CALL create_instance(const VkInstanceCreateInfo *info, const VkAllocationCallbacks *a,
                                                      VkInstance *instance) {
	VkLayerInstanceCreateInfo *link = (VkLayerInstanceCreateInfo *)info->pNext;
	while (link && !(link->sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO && link->function == VK_LAYER_LINK_INFO))
		link = (VkLayerInstanceCreateInfo *)link->pNext;
	if (!link) return VK_ERROR_INITIALIZATION_FAILED;
	PFN_vkGetInstanceProcAddr next = link->u.pLayerInfo->pfnNextGetInstanceProcAddr;
	link->u.pLayerInfo = link->u.pLayerInfo->pNext;   // the layer below reads its own link
	VkResult r = ((PFN_vkCreateInstance)next(NULL, "vkCreateInstance"))(info, a, instance);
	if (r == VK_SUCCESS) add(*instance, (struct below){.instance = *instance, .instance_proc = next});
	return r;
}
static VKAPI_ATTR void VKAPI_CALL destroy_instance(VkInstance instance, const VkAllocationCallbacks *a) {
	if (!instance) return;
	void *key = *(void **)instance;
	((PFN_vkDestroyInstance)find(instance).instance_proc(instance, "vkDestroyInstance"))(instance, a);
	drop(key);
}
static VKAPI_ATTR VkResult VKAPI_CALL create_device(VkPhysicalDevice physical, const VkDeviceCreateInfo *info,
                                                    const VkAllocationCallbacks *a, VkDevice *device) {
	VkLayerDeviceCreateInfo *link = (VkLayerDeviceCreateInfo *)info->pNext;
	while (link && !(link->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO && link->function == VK_LAYER_LINK_INFO))
		link = (VkLayerDeviceCreateInfo *)link->pNext;
	if (!link) return VK_ERROR_INITIALIZATION_FAILED;
	struct below b = {.device_proc = link->u.pLayerInfo->pfnNextGetDeviceProcAddr};
	PFN_vkGetInstanceProcAddr next = link->u.pLayerInfo->pfnNextGetInstanceProcAddr;
	link->u.pLayerInfo = link->u.pLayerInfo->pNext;
	VkInstance instance = find(physical).instance;
	VkResult r = ((PFN_vkCreateDevice)next(instance, "vkCreateDevice"))(physical, info, a, device);
	if (r != VK_SUCCESS) return r;
	VkPhysicalDeviceProperties is;
	((PFN_vkGetPhysicalDeviceProperties)next(instance, "vkGetPhysicalDeviceProperties"))(physical, &is);
	if (is.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU) {
		b.wait = (PFN_vkWaitSemaphores)b.device_proc(*device, "vkWaitSemaphores");
		b.value = (PFN_vkGetSemaphoreCounterValue)b.device_proc(*device, "vkGetSemaphoreCounterValue");
		if (!b.value) b.wait = NULL;
	}
	add(*device, b);
	return r;
}
static VKAPI_ATTR void VKAPI_CALL destroy_device(VkDevice device, const VkAllocationCallbacks *a) {
	if (!device) return;
	void *key = *(void **)device;
	((PFN_vkDestroyDevice)find(device).device_proc(device, "vkDestroyDevice"))(device, a);
	drop(key);
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL device_proc(VkDevice device, const char *name) {
	if (!strcmp(name, "vkGetDeviceProcAddr")) return (PFN_vkVoidFunction)device_proc;
	if (!strcmp(name, "vkDestroyDevice")) return (PFN_vkVoidFunction)destroy_device;
	struct below b = find(device);
	if (b.wait && (!strcmp(name, "vkWaitSemaphores") || !strcmp(name, "vkWaitSemaphoresKHR")))
		return (PFN_vkVoidFunction)wait_semaphores;
	return b.device_proc ? b.device_proc(device, name) : NULL;
}
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL instance_proc(VkInstance instance, const char *name) {
	if (!strcmp(name, "vkGetInstanceProcAddr")) return (PFN_vkVoidFunction)instance_proc;
	if (!strcmp(name, "vkCreateInstance")) return (PFN_vkVoidFunction)create_instance;
	if (!strcmp(name, "vkDestroyInstance")) return (PFN_vkVoidFunction)destroy_instance;
	if (!strcmp(name, "vkCreateDevice")) return (PFN_vkVoidFunction)create_device;
	if (!strcmp(name, "vkGetDeviceProcAddr")) return (PFN_vkVoidFunction)device_proc;
	if (!instance) return NULL;
	struct below b = find(instance);
	return b.instance_proc ? b.instance_proc(instance, name) : NULL;
}

__attribute__((visibility("default"))) VKAPI_ATTR VkResult VKAPI_CALL
vkNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *v) {
	if (v->loaderLayerInterfaceVersion < 2) return VK_ERROR_INITIALIZATION_FAILED;
	v->loaderLayerInterfaceVersion = 2;
	v->pfnGetInstanceProcAddr = instance_proc;
	v->pfnGetDeviceProcAddr = device_proc;
	v->pfnGetPhysicalDeviceProcAddr = NULL;
	return VK_SUCCESS;
}
