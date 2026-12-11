// Test hôte sans VM : charge libdxmt-native.dylib comme le fait virglrenderer (dlopen), vérifie
// l'ABI embarqueur, crée un périphérique D3D11 (Metal réel), puis un contexte immédiat, et sonde D3D12.
// Compilation : cc -o dxmt-smoke dxmt-smoke.c      Usage : dxmt-smoke /chemin/libdxmt-native.dylib
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>

typedef int (*PFN_D3D11CreateDevice)(void *adapter, int driver_type, void *software, unsigned flags,
                                     const int *levels, unsigned n_levels, unsigned sdk,
                                     void **device, int *level_out, void **context);
typedef int (*PFN_D3D12CreateDevice)(void *adapter, int min_level, const void *riid, void **device);
typedef int (*PFN_CreateDXGIFactory1)(const void *riid, void **factory);
typedef uint32_t (*PFN_abi)(void);
typedef unsigned (*PFN_release)(void *self);

static unsigned release(void *obj) {   // IUnknown::Release = entrée 2 de la vtable
    void **vtbl = *(void ***)obj;
    return ((PFN_release)vtbl[2])(obj);
}

int main(int argc, char **argv) {
    const char *path = argc > 1 ? argv[1] : "libdxmt-native.dylib";
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!h) { printf("dlopen KO : %s\n", dlerror()); return 1; }
    printf("dlopen OK : %s\n", path);
    PFN_abi abi = (PFN_abi)dlsym(h, "dxmt_native_abi_version");
    printf("dxmt_native_abi_version : %s %u\n", abi ? "OK" : "ABSENT", abi ? abi() : 0);
    const char *syms[] = { "D3D11CreateDevice", "D3D11On12CreateDevice", "CreateDXGIFactory1", "D3D10CoreCreateDevice",
                           "D3D12CreateDevice", "D3D12SerializeRootSignature", "dxmt_event_create", "dxmt_event_dup_fd" };
    for (unsigned i = 0; i < sizeof syms / sizeof *syms; i++)
        printf("  symbole %-30s %s\n", syms[i], dlsym(h, syms[i]) ? "présent" : "absent");
    int rc = 0;
    PFN_D3D11CreateDevice create = (PFN_D3D11CreateDevice)dlsym(h, "D3D11CreateDevice");
    if (create) {
        const int levels[] = { 0xb100, 0xb000 };       // 11_1, 11_0
        void *dev = 0, *ctx = 0; int got = 0;
        int hr = create(0, 1 /*HARDWARE*/, 0, 0, levels, 2, 7, &dev, &got, &ctx);
        printf("D3D11CreateDevice : hr=0x%08x niveau=0x%x device=%p ctx=%p\n", (unsigned)hr, got, dev, ctx);
        if (hr < 0 || !dev) rc = 2;
        if (ctx) release(ctx);
        if (dev) release(dev);
    } else rc = 3;
    PFN_D3D12CreateDevice c12 = (PFN_D3D12CreateDevice)dlsym(h, "D3D12CreateDevice");
    if (c12) {
        // IID_ID3D12Device {189819f1-1db6-4b57-be54-1821339b85f7}
        static const unsigned char iid[16] = {0xf1,0x19,0x98,0x18,0xb6,0x1d,0x57,0x4b,0xbe,0x54,0x18,0x21,0x33,0x9b,0x85,0xf7};
        void *dev = 0;
        int hr = c12(0, 0xb000, iid, &dev);
        printf("D3D12CreateDevice : hr=0x%08x device=%p\n", (unsigned)hr, dev);
        if (dev) release(dev);
    }
    return rc;
}
