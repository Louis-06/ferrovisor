/* Sonde Vulkan (phase 7a) : charge un ICD Vulkan Windows (par défaut vulkan_virtio.dll, Venus),
 * crée une instance, liste les GPU et leurs propriétés, crée un périphérique et une file.
 * Aucun chargeur Vulkan requis : on passe par l'interface ICD (vk_icdGetInstanceProcAddr).
 * Usage : vk_probe.exe [chemin de l'ICD] */
#include <stdio.h>
#include <stdlib.h>
#include <windows.h>
#include <vulkan/vulkan.h>
#include <stdint.h>
#include "tri_vert.h"
#include "tri_frag.h"

typedef PFN_vkVoidFunction(VKAPI_PTR *PFN_icdGIPA)(VkInstance, const char *);


/* Rendu hors écran d'un triangle vert (64x64, RGBA8) sur fond noir, relecture des pixels. */
#define W 64
#define H 64
static PFN_vkVoidFunction (VKAPI_PTR *g_gdpa)(VkDevice, const char *);
static VkDevice g_dev;
#define DF(name) PFN_##name name = (PFN_##name)g_gdpa(g_dev, #name)
static uint32_t find_mem(VkPhysicalDeviceMemoryProperties *mp, uint32_t bits, VkMemoryPropertyFlags want)
{
    for (uint32_t i = 0; i < mp->memoryTypeCount; i++)
        if ((bits & (1u << i)) && (mp->memoryTypes[i].propertyFlags & want) == want) return i;
    return UINT32_MAX;
}
static int render_triangle(PFN_icdGIPA gipa, VkInstance inst, VkPhysicalDevice pd, VkDevice dev)
{
    PFN_vkGetDeviceProcAddr gdpa = (PFN_vkGetDeviceProcAddr)gipa(inst, "vkGetDeviceProcAddr");
    g_gdpa = gdpa; g_dev = dev;
    PFN_vkGetPhysicalDeviceMemoryProperties gmp = (PFN_vkGetPhysicalDeviceMemoryProperties)gipa(inst, "vkGetPhysicalDeviceMemoryProperties");
    DF(vkGetDeviceQueue); DF(vkCreateImage); DF(vkGetImageMemoryRequirements); DF(vkAllocateMemory); DF(vkBindImageMemory);
    DF(vkCreateImageView); DF(vkCreateBuffer); DF(vkGetBufferMemoryRequirements); DF(vkBindBufferMemory); DF(vkMapMemory);
    DF(vkCreateRenderPass); DF(vkCreateFramebuffer); DF(vkCreateShaderModule); DF(vkCreatePipelineLayout);
    DF(vkCreateGraphicsPipelines); DF(vkCreateCommandPool); DF(vkAllocateCommandBuffers); DF(vkBeginCommandBuffer);
    DF(vkCmdBeginRenderPass); DF(vkCmdBindPipeline); DF(vkCmdDraw); DF(vkCmdEndRenderPass); DF(vkCmdCopyImageToBuffer);
    DF(vkEndCommandBuffer); DF(vkQueueSubmit); DF(vkQueueWaitIdle); DF(vkInvalidateMappedMemoryRanges);
    VkPhysicalDeviceMemoryProperties mp; gmp(pd, &mp);
    VkQueue q; vkGetDeviceQueue(dev, 0, 0, &q);
    VkResult r;
    VkImageCreateInfo ii = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, NULL, 0, VK_IMAGE_TYPE_2D, VK_FORMAT_R8G8B8A8_UNORM, { W, H, 1 }, 1, 1,
        VK_SAMPLE_COUNT_1_BIT, VK_IMAGE_TILING_OPTIMAL, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
        VK_SHARING_MODE_EXCLUSIVE, 0, NULL, VK_IMAGE_LAYOUT_UNDEFINED };
    VkImage img; if ((r = vkCreateImage(dev, &ii, NULL, &img))) { printf("  vkCreateImage = %d\n", r); return 1; }
    VkMemoryRequirements mr; vkGetImageMemoryRequirements(dev, img, &mr);
    VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, mr.size, find_mem(&mp, mr.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) };
    if (ai.memoryTypeIndex == UINT32_MAX) ai.memoryTypeIndex = find_mem(&mp, mr.memoryTypeBits, 0);
    VkDeviceMemory im; if ((r = vkAllocateMemory(dev, &ai, NULL, &im))) { printf("  vkAllocateMemory(image) = %d\n", r); return 1; }
    vkBindImageMemory(dev, img, im, 0);
    VkImageViewCreateInfo vi = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, img, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_R8G8B8A8_UNORM,
        { 0, 0, 0, 0 }, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 } };
    VkImageView view; if ((r = vkCreateImageView(dev, &vi, NULL, &view))) { printf("  vkCreateImageView = %d\n", r); return 1; }
    VkBufferCreateInfo bi = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, NULL, 0, W * H * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_SHARING_MODE_EXCLUSIVE };
    VkBuffer buf; vkCreateBuffer(dev, &bi, NULL, &buf);
    vkGetBufferMemoryRequirements(dev, buf, &mr);
    ai.allocationSize = mr.size;
    ai.memoryTypeIndex = find_mem(&mp, mr.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    if (ai.memoryTypeIndex == UINT32_MAX) ai.memoryTypeIndex = find_mem(&mp, mr.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
    VkDeviceMemory bm; if ((r = vkAllocateMemory(dev, &ai, NULL, &bm))) { printf("  vkAllocateMemory(buffer) = %d\n", r); return 1; }
    vkBindBufferMemory(dev, buf, bm, 0);
    VkAttachmentDescription ad = { 0, VK_FORMAT_R8G8B8A8_UNORM, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE,
        VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL };
    VkAttachmentReference ar = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
    VkSubpassDescription sp = { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, NULL, 1, &ar };
    VkRenderPassCreateInfo rpi = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, NULL, 0, 1, &ad, 1, &sp };
    VkRenderPass rp; if ((r = vkCreateRenderPass(dev, &rpi, NULL, &rp))) { printf("  vkCreateRenderPass = %d\n", r); return 1; }
    VkFramebufferCreateInfo fi = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, rp, 1, &view, W, H, 1 };
    VkFramebuffer fb; if ((r = vkCreateFramebuffer(dev, &fi, NULL, &fb))) { printf("  vkCreateFramebuffer = %d\n", r); return 1; }
    VkShaderModuleCreateInfo smv = { VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, NULL, 0, sizeof tri_vert, tri_vert };
    VkShaderModuleCreateInfo smf = { VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, NULL, 0, sizeof tri_frag, tri_frag };
    VkShaderModule mv, mf;
    if ((r = vkCreateShaderModule(dev, &smv, NULL, &mv)) || (r = vkCreateShaderModule(dev, &smf, NULL, &mf))) { printf("  vkCreateShaderModule = %d\n", r); return 1; }
    VkPipelineLayoutCreateInfo pli = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
    VkPipelineLayout pl; vkCreatePipelineLayout(dev, &pli, NULL, &pl);
    VkPipelineShaderStageCreateInfo st[2] = {
        { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, mv, "main" },
        { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, mf, "main" } };
    VkPipelineVertexInputStateCreateInfo vis = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
    VkPipelineInputAssemblyStateCreateInfo ias = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST };
    VkViewport vp = { 0, 0, W, H, 0, 1 }; VkRect2D sc = { { 0, 0 }, { W, H } };
    VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
    VkPipelineRasterizationStateCreateInfo rs = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO };
    rs.polygonMode = VK_POLYGON_MODE_FILL; rs.cullMode = VK_CULL_MODE_NONE; rs.frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE; rs.lineWidth = 1.0f;
    VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT };
    VkPipelineColorBlendAttachmentState cba = { 0 }; cba.colorWriteMask = 0xF;
    VkPipelineColorBlendStateCreateInfo cbs = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, 0, 0, 1, &cba };
    VkGraphicsPipelineCreateInfo gpi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO };
    gpi.stageCount = 2; gpi.pStages = st; gpi.pVertexInputState = &vis; gpi.pInputAssemblyState = &ias; gpi.pViewportState = &vps;
    gpi.pRasterizationState = &rs; gpi.pMultisampleState = &ms; gpi.pColorBlendState = &cbs; gpi.layout = pl; gpi.renderPass = rp;
    VkPipeline pipe; if ((r = vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gpi, NULL, &pipe))) { printf("  vkCreateGraphicsPipelines = %d\n", r); return 1; }
    VkCommandPoolCreateInfo cpi = { VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, NULL, 0, 0 };
    VkCommandPool pool; vkCreateCommandPool(dev, &cpi, NULL, &pool);
    VkCommandBufferAllocateInfo cai = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, NULL, pool, VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1 };
    VkCommandBuffer cb; vkAllocateCommandBuffers(dev, &cai, &cb);
    VkCommandBufferBeginInfo cbi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, NULL, VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT };
    vkBeginCommandBuffer(cb, &cbi);
    VkClearValue cv = { .color = { { 0, 0, 0, 1 } } };
    VkRenderPassBeginInfo rbi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, rp, fb, { { 0, 0 }, { W, H } }, 1, &cv };
    vkCmdBeginRenderPass(cb, &rbi, VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
    vkCmdDraw(cb, 3, 1, 0, 0);
    vkCmdEndRenderPass(cb);
    VkBufferImageCopy bc = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { W, H, 1 } };
    vkCmdCopyImageToBuffer(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buf, 1, &bc);
    vkEndCommandBuffer(cb);
    VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO, NULL, 0, NULL, NULL, 1, &cb };
    if ((r = vkQueueSubmit(q, 1, &si, VK_NULL_HANDLE))) { printf("  vkQueueSubmit = %d\n", r); return 1; }
    if ((r = vkQueueWaitIdle(q))) { printf("  vkQueueWaitIdle = %d\n", r); return 1; }
    VkMappedMemoryRange mrg = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, bm, 0, VK_WHOLE_SIZE };
    uint8_t *px = NULL;
    if ((r = vkMapMemory(dev, bm, 0, W * H * 4, 0, (void **)&px)) || !px) { printf("  vkMapMemory = %d\n", r); return 1; }
    vkInvalidateMappedMemoryRanges(dev, 1, &mrg);
    int green = 0, black = 0, other = 0;
    for (int i = 0; i < W * H; i++) {
        uint8_t *p = px + i * 4;
        if (p[0] == 0 && p[1] == 255 && p[2] == 0) green++;
        else if (p[0] == 0 && p[1] == 0 && p[2] == 0) black++;
        else other++;
    }
    uint8_t *c = px + ((H / 2) * W + W / 2) * 4, *k = px;
    printf("  rendu triangle %dx%d : pixel centre (%u,%u,%u,%u), coin (%u,%u,%u,%u) ; verts %d, noirs %d, autres %d\n",
           W, H, c[0], c[1], c[2], c[3], k[0], k[1], k[2], k[3], green, black, other);
    int ok = c[1] == 255 && c[0] == 0 && k[1] == 0 && green > 500 && black > 500;
    printf("  RESULTAT TRIANGLE : %s\n", ok ? "OK (rendu GPU hote, relecture conforme)" : "ECHEC");
    return ok ? 0 : 1;
}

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
    int rc = 0;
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
        if (!r) rc |= render_triangle(gipa, inst, pd[i], dev);
    }
    return rc;
}
