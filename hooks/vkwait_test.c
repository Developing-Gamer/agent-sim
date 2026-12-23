// Checks the Vulkan layer of vkwait.c on a CPU driver: a wait for any of three timeline semaphores ends when one of them
// is signalled, whichever it is, ends on time when none is, and sleeps meanwhile. CI runs it on lavapipe:
//
//   cc -o vkwait_test vkwait_test.c -lvulkan
//   VK_LAYER_PATH=prebuilt VK_INSTANCE_LAYERS=VK_LAYER_AGENTSIM_vkwait ./vkwait_test
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <vulkan/vulkan.h>

#define MS 1000000ull
#define CHECK(what, ok) do { \
	if (!(ok)) { fprintf(stderr, "vkwait_test: line %d: %s\n", __LINE__, what); exit(1); } \
} while (0)

static VkDevice device;
static VkSemaphore semaphores[3];
static uint64_t ns(clockid_t clock) {
	struct timespec t;
	clock_gettime(clock, &t);
	return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec;
}
static void *signal_later(void *which) {
	nanosleep(&(struct timespec){.tv_nsec = 100 * MS}, NULL);
	VkSemaphoreSignalInfo info = {
		.sType = VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO, .semaphore = *(VkSemaphore *)which, .value = 1};
	CHECK("vkSignalSemaphore", vkSignalSemaphore(device, &info) == VK_SUCCESS);
	return NULL;
}

int main(void) {
	VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_2};
	VkInstanceCreateInfo with = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
	VkInstance instance;
	CHECK("vkCreateInstance", vkCreateInstance(&with, NULL, &instance) == VK_SUCCESS);
	VkPhysicalDevice physical;
	uint32_t n = 1;
	CHECK("a Vulkan device", vkEnumeratePhysicalDevices(instance, &n, &physical) >= 0 && n == 1);
	VkPhysicalDeviceProperties is;
	vkGetPhysicalDeviceProperties(physical, &is);
	CHECK("a CPU driver (set VK_ICD_FILENAMES)", is.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU);
	VkPhysicalDeviceVulkan12Features features = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, .timelineSemaphore = VK_TRUE};
	VkDeviceQueueCreateInfo queue = {
		.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &(float){1}};
	VkDeviceCreateInfo to = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &features,
		.queueCreateInfoCount = 1, .pQueueCreateInfos = &queue};
	CHECK("vkCreateDevice", vkCreateDevice(physical, &to, NULL, &device) == VK_SUCCESS);

	for (int signalled = 0; signalled <= 3; signalled++) {   // 3: none
		VkSemaphoreTypeCreateInfo type = {
			.sType = VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, .semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE};
		VkSemaphoreCreateInfo info = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, .pNext = &type};
		for (int i = 0; i < 3; i++)
			CHECK("vkCreateSemaphore", vkCreateSemaphore(device, &info, NULL, &semaphores[i]) == VK_SUCCESS);
		pthread_t thread;
		if (signalled < 3) pthread_create(&thread, NULL, signal_later, &semaphores[signalled]);
		VkSemaphoreWaitInfo any = {
			.sType = VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO, .flags = VK_SEMAPHORE_WAIT_ANY_BIT,
			.semaphoreCount = 3, .pSemaphores = semaphores, .pValues = (uint64_t[]){1, 1, 1}};
		uint64_t wall = ns(CLOCK_MONOTONIC), cpu = ns(CLOCK_THREAD_CPUTIME_ID);
		VkResult r = vkWaitSemaphores(device, &any, signalled < 3 ? UINT64_MAX : 100 * MS);
		wall = ns(CLOCK_MONOTONIC) - wall;
		cpu = ns(CLOCK_THREAD_CPUTIME_ID) - cpu;
		printf("signalled %d: result %d after %.1f ms, %.2f ms of CPU\n", signalled, r, wall / 1e6, cpu / 1e6);
		CHECK("the result", r == (signalled < 3 ? VK_SUCCESS : VK_TIMEOUT));
		CHECK("not before the signal or the timeout", wall >= 99 * MS);
		CHECK("soon after it", wall < 400 * MS);
		CHECK("asleep meanwhile", cpu < 30 * MS);
		CHECK("a poll", vkWaitSemaphores(device, &any, 0) == r);
		if (signalled < 3) pthread_join(thread, NULL);
		for (int i = 0; i < 3; i++) vkDestroySemaphore(device, semaphores[i], NULL);
	}
	vkDestroyDevice(device, NULL);
	vkDestroyInstance(instance, NULL);
	return 0;
}
