#include "commun.hlsli"
[RootSignature(RACINE)] [numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint16_t a = (uint16_t)(id.x * 1000); int16_t b = (int16_t)(id.x * 1000);
    verifie(0, (uint)a == (id.x * 1000 & 0xFFFF)); verifie(1, (int)b == (int)(id.x * 1000 << 16) >> 16);
    float16_t h = (float16_t)id.x * (float16_t)0.5;
    verifie(2, (float)h == id.x * 0.5); verifie(3, f32tof16(id.x * 0.5) == asuint16(h));
    uint off = 2048 + id.x * 8;
    sortie.Store<uint16_t4>(off, uint16_t4(a, a + 1, 3, 4));
    DeviceMemoryBarrier();
    verifie(4, sortie.Load(off) == ((uint)a | (uint)(uint16_t)(a + 1) << 16));
    uint16_t4 r = sortie.Load<uint16_t4>(off);
    verifie(5, all(r == uint16_t4(a, a + 1, 3, 4)));
    verifie(6, WaveActiveMax(a) >= a);
    rend(id.x);
}
