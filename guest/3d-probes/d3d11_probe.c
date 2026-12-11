/* Sonde Direct3D 11 (phase 7a) : crée un périphérique matériel, affiche l'adaptateur et le niveau
 * de fonctionnalités, efface une texture en rouge, la relit (CopyResource + Map) et vérifie le
 * pixel. Usage : d3d11_probe.exe [warp] */
#define COBJMACROS
#include <stdio.h>
#include <string.h>
#include <windows.h>
#include <d3d11.h>
#include <dxgi.h>

int main(int argc, char **argv)
{
    D3D_DRIVER_TYPE type = (argc > 1 && !strcmp(argv[1], "warp")) ? D3D_DRIVER_TYPE_WARP : D3D_DRIVER_TYPE_HARDWARE;
    ID3D11Device *dev = NULL;
    ID3D11DeviceContext *ctx = NULL;
    D3D_FEATURE_LEVEL fl = 0;
    HRESULT hr = D3D11CreateDevice(NULL, type, NULL, 0, NULL, 0, D3D11_SDK_VERSION, &dev, &fl, &ctx);
    printf("D3D11CreateDevice(%s) = 0x%08lx, niveau 0x%x\n", type == D3D_DRIVER_TYPE_WARP ? "WARP" : "matériel", (unsigned long)hr, fl);
    if (FAILED(hr)) return 1;
    IDXGIDevice *dxd = NULL;
    if (SUCCEEDED(ID3D11Device_QueryInterface(dev, &IID_IDXGIDevice, (void **)&dxd))) {
        IDXGIAdapter *ad = NULL;
        IDXGIDevice_GetAdapter(dxd, &ad);
        DXGI_ADAPTER_DESC d;
        IDXGIAdapter_GetDesc(ad, &d);
        printf("Adaptateur : %ls | vendeur 0x%x | périph 0x%x | mémoire dédiée %llu Mio\n", d.Description, d.VendorId, d.DeviceId,
               (unsigned long long)(d.DedicatedVideoMemory >> 20));
    }
    D3D11_TEXTURE2D_DESC td = { 256, 256, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, { 1, 0 }, D3D11_USAGE_DEFAULT,
                                D3D11_BIND_RENDER_TARGET, 0, 0 };
    ID3D11Texture2D *rt = NULL, *st = NULL;
    hr = ID3D11Device_CreateTexture2D(dev, &td, NULL, &rt);
    printf("CreateTexture2D(rendu) = 0x%08lx\n", (unsigned long)hr);
    if (FAILED(hr)) return 1;
    td.Usage = D3D11_USAGE_STAGING; td.BindFlags = 0; td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    hr = ID3D11Device_CreateTexture2D(dev, &td, NULL, &st);
    printf("CreateTexture2D(staging) = 0x%08lx\n", (unsigned long)hr);
    ID3D11RenderTargetView *rtv = NULL;
    hr = ID3D11Device_CreateRenderTargetView(dev, (ID3D11Resource *)rt, NULL, &rtv);
    printf("CreateRenderTargetView = 0x%08lx\n", (unsigned long)hr);
    float red[4] = { 1, 0, 0, 1 };
    ID3D11DeviceContext_ClearRenderTargetView(ctx, rtv, red);
    ID3D11DeviceContext_CopyResource(ctx, (ID3D11Resource *)st, (ID3D11Resource *)rt);
    D3D11_MAPPED_SUBRESOURCE m;
    hr = ID3D11DeviceContext_Map(ctx, (ID3D11Resource *)st, 0, D3D11_MAP_READ, 0, &m);
    printf("Map = 0x%08lx\n", (unsigned long)hr);
    if (FAILED(hr)) return 1;
    unsigned char *p = m.pData;
    printf("pixel (0,0) = %u %u %u %u -> %s\n", p[0], p[1], p[2], p[3], (p[0] == 255 && p[1] == 0 && p[2] == 0) ? "OK" : "ERREUR");
    return 0;
}
