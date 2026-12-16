/* Sonde de contrainte (phase 14, plantage après la vérification du pilote) : mappe une texture
 * « staging » Direct3D 11 et écrit dedans en boucle avec des instructions SIMD sans décodage
 * matériel (`stp s16, s17, [x]`, `ldp q0, q1`, `str q0`...), pendant que l'hôte réinitialise le
 * périphérique PCI (`pnputil /restart-device`). Si le mappage vit dans la fenêtre PCI du GPU
 * (BAR de mémoire partagée), les accès pendant que le décodage mémoire est coupé ne doivent pas
 * arrêter la machine virtuelle. Usage : d3d11_mapstress.exe [secondes] */
#define COBJMACROS
#include <stdio.h>
#include <stdlib.h>
#include <windows.h>
#include <d3d11.h>

int main(int argc, char **argv)
{
    int secs = argc > 1 ? atoi(argv[1]) : 30;
    ID3D11Device *dev = NULL;
    ID3D11DeviceContext *ctx = NULL;
    D3D_FEATURE_LEVEL fl = 0;
    HRESULT hr = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0, NULL, 0, D3D11_SDK_VERSION, &dev, &fl, &ctx);
    printf("D3D11CreateDevice = 0x%08lx\n", (unsigned long)hr);
    if (FAILED(hr)) return 1;
    D3D11_TEXTURE2D_DESC td = { 1024, 1024, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, { 1, 0 }, D3D11_USAGE_STAGING, 0,
                                D3D11_CPU_ACCESS_READ | D3D11_CPU_ACCESS_WRITE, 0 };
    ID3D11Texture2D *st = NULL;
    hr = ID3D11Device_CreateTexture2D(dev, &td, NULL, &st);
    printf("CreateTexture2D(staging) = 0x%08lx\n", (unsigned long)hr);
    if (FAILED(hr)) return 1;
    D3D11_MAPPED_SUBRESOURCE m;
    hr = ID3D11DeviceContext_Map(ctx, (ID3D11Resource *)st, 0, D3D11_MAP_READ_WRITE, 0, &m);
    printf("Map = 0x%08lx, pData = %p, RowPitch = %u\n", (unsigned long)hr, m.pData, m.RowPitch);
    if (FAILED(hr)) return 1;
    fflush(stdout);
    unsigned char *p = m.pData;
    DWORD end = GetTickCount() + (DWORD)secs * 1000;
    unsigned long long n = 0;
    while ((long)(end - GetTickCount()) > 0) {
        for (int i = 0; i < 2000; i++) {
            unsigned char *q = p + (size_t)(i & 63) * 64;
#if defined(__aarch64__)
            __asm__ volatile("stp s16, s17, [%0]\n\t"
                             "stp d2, d3, [%0, #16]\n\t"
                             "stp q4, q5, [%0, #32]\n\t"
                             "ldp q6, q7, [%0]\n\t"
                             "str q0, [%0, #48]\n\t"
                             "ldr q1, [%0, #48]\n\t"
                             : : "r"(q) : "memory", "v0", "v1", "v2", "v3", "v4", "v5", "v6", "v7", "v16", "v17");
#else
            q[0] = (unsigned char)i;
#endif
            n++;
        }
    }
    printf("fin : %llu itérations, premier octet %u\n", n, p[0]);
    return 0;
}
