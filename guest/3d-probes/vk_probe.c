/* Sonde Vulkan (phase 7a) : charge un ICD Vulkan Windows (par défaut vulkan_virtio.dll, Venus),
 * crée une instance, liste les GPU et leurs propriétés, crée un périphérique et une file.
 * Aucun chargeur Vulkan requis : on passe par l'interface ICD (vk_icdGetInstanceProcAddr).
 * Usage : vk_probe.exe [chemin de l'ICD] */
#include <stdio.h>
#include <stdlib.h>
#include <windows.h>
#include <vulkan/vulkan.h>

typedef PFN_vkVoidFunction(VKAPI_PTR *PFN_icdGIPA)(VkInstance, const char *);

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "vulkan_virtio.dll";
    HMODULE h = LoadLibraryA(path);
    if (!h) { printf("LoadLibrary(%s) a échoué : %lu\n", path, GetLastError()); return 2; }
    PFN_icdGIPA gipa = (PFN_icdGIPA)GetProcAddress(h, "vk_icdGetInstanceProcAddr");
    if (!gipa) { printf("vk_icdGetInstanceProcAddr absent\n"); return 2; }
    PFN_vkCreateInstance ci = (PFN_vkCreateInstance)gipa(NULL, "vkCreateInstance");
    VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO, NULL, "fv-vk-probe", 1, "none", 1, VK_API_VERSION_1_1 };
    VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, NULL, 0, &app };
    VkInstance inst;
    VkResult r = ci(&ici, NULL, &inst);
    printf("vkCreateInstance = %d\n", r);
    if (r) return 1;
    PFN_vkEnumeratePhysicalDevices enumpd = (PFN_vkEnumeratePhysicalDevices)gipa(inst, "vkEnumeratePhysicalDevices");
    PFN_vkGetPhysicalDeviceProperties gpdp = (PFN_vkGetPhysicalDeviceProperties)gipa(inst, "vkGetPhysicalDeviceProperties");
    PFN_vkGetPhysicalDeviceMemoryProperties gmp = (PFN_vkGetPhysicalDeviceMemoryProperties)gipa(inst, "vkGetPhysicalDeviceMemoryProperties");
    PFN_vkGetPhysicalDeviceQueueFamilyProperties gqf = (PFN_vkGetPhysicalDeviceQueueFamilyProperties)gipa(inst, "vkGetPhysicalDeviceQueueFamilyProperties");
    PFN_vkCreateDevice cd = (PFN_vkCreateDevice)gipa(inst, "vkCreateDevice");
    uint32_t n = 0;
    r = enumpd(inst, &n, NULL);
    printf("vkEnumeratePhysicalDevices = %d, %u GPU\n", r, n);
    if (r || !n) return 1;
    VkPhysicalDevice *pd = calloc(n, sizeof *pd);
    enumpd(inst, &n, pd);
    for (uint32_t i = 0; i < n; i++) {
        VkPhysicalDeviceProperties p;
        gpdp(pd[i], &p);
        printf("GPU %u : %s | type %d | API %u.%u.%u | pilote 0x%x | vendeur 0x%x | périph 0x%x\n", i, p.deviceName,
               p.deviceType, VK_VERSION_MAJOR(p.apiVersion), VK_VERSION_MINOR(p.apiVersion),
               VK_VERSION_PATCH(p.apiVersion), p.driverVersion, p.vendorID, p.deviceID);
        printf("  maxImageDimension2D=%u maxComputeWorkGroupInvocations=%u maxBoundDescriptorSets=%u\n",
               p.limits.maxImageDimension2D, p.limits.maxComputeWorkGroupInvocations, p.limits.maxBoundDescriptorSets);
        VkPhysicalDeviceMemoryProperties mp;
        gmp(pd[i], &mp);
        for (uint32_t k = 0; k < mp.memoryHeapCount; k++)
            printf("  tas %u : %llu Mio (drapeaux %u)\n", k, (unsigned long long)(mp.memoryHeaps[k].size >> 20), mp.memoryHeaps[k].flags);
        uint32_t qn = 0;
        gqf(pd[i], &qn, NULL);
        VkQueueFamilyProperties *qf = calloc(qn, sizeof *qf);
        gqf(pd[i], &qn, qf);
        for (uint32_t k = 0; k < qn; k++) printf("  famille de files %u : drapeaux 0x%x, %u files\n", k, qf[k].queueFlags, qf[k].queueCount);
        float prio = 1.0f;
        VkDeviceQueueCreateInfo qci = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, NULL, 0, 0, 1, &prio };
        VkDeviceCreateInfo dci = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, NULL, 0, 1, &qci };
        VkDevice dev;
        r = cd(pd[i], &dci, NULL, &dev);
        printf("  vkCreateDevice = %d\n", r);
    }
    return 0;
}
