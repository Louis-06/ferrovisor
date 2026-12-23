#include "commun.hlsli"
// Le tas : 0 tampon brut (i*7+1), 1 structuré, 2 constantes, 3 texture 4x4 (r = x, g = y), 4 tampon écrit, 5 image écrite.
struct S { uint a; float b; uint2 c; };
struct K { uint4 v[2]; };
[RootSignature(RACINE_TAS)] [numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    ByteAddressBuffer brut = ResourceDescriptorHeap[0];
    verifie(0, brut.Load(id.x % 64 * 4) == id.x % 64 * 7 + 1);
    StructuredBuffer<S> str = ResourceDescriptorHeap[1];
    S s = str[id.x % 16];
    verifie(1, s.a == id.x % 16 && s.b == id.x % 16 * 0.5 && s.c.y == 42);
    ConstantBuffer<K> k = ResourceDescriptorHeap[2];
    verifie(2, all(k.v[1] == uint4(5, 6, 7, 8)));
    Texture2D<float4> t = ResourceDescriptorHeap[3];
    uint2 px = uint2(id.x & 3, id.x >> 2 & 3);
    verifie(3, all(uint2(t.Load(int3(px, 0)).rg * 255 + 0.5) == px));
    SamplerState net = SamplerDescriptorHeap[0], tour = SamplerDescriptorHeap[1];
    verifie(4, all(uint2(t.SampleLevel(net, (px + 0.5) / 4 + 1, 0).rg * 255 + 0.5) == 3));
    verifie(5, all(uint2(t.SampleLevel(tour, (px + 0.5) / 4 + 1, 0).rg * 255 + 0.5) == px));
    RWByteAddressBuffer e = ResourceDescriptorHeap[4];
    e.Store(id.x * 4, id.x * 11);
    RWTexture2D<float4> image = ResourceDescriptorHeap[5];
    if (id.x < 16) image[px] = float4(px / 255.0, 0, 1);
    DeviceMemoryBarrier();
    verifie(6, e.Load(id.x * 4) == id.x * 11);
    // Indice différent d'un fil à l'autre.
    ByteAddressBuffer choix = ResourceDescriptorHeap[NonUniformResourceIndex(id.x & 1 ? 0 : 6)];
    verifie(7, choix.Load(4) == (id.x & 1 ? 8 : 1008));
    rend(id.x);
}
