#include "commun.hlsli"
ByteAddressBuffer nombres : register(t0);
cbuffer C : register(b0) { uint4 reglages; }
[RootSignature(RACINE)] [numthreads(64, 1, 1)] [WaveSize(32)]
void main(uint3 id : SV_DispatchThreadID) {
    uint p = id.x * 0x05060708 + 0x80FF017F;
    uint4 u = unpack_u8u32(p); int4 s = unpack_s8s32(p);
    bool bu = true, bs = true;
    for (uint i = 0; i < 4; i++) {
        bu = bu && u[i] == ((p >> 8 * i) & 255);
        bs = bs && s[i] == ((int)(p << (24 - 8 * i)) >> 24);
    }
    verifie(0, bu); verifie(1, bs);
    verifie(2, pack_u8(u) == p); verifie(3, pack_s8(s) == p);
    int4 g = int4(-5, 300, 200, -200) + (int)(id.x & 3);
    verifie(4, pack_clamp_u8(g) == (0u | 255u << 8 | (uint)g.z << 16));
    verifie(5, pack_clamp_s8(g) == ((uint)(g.x & 255) | 127u << 8 | 127u << 16 | 128u << 24));
    verifie(6, !IsHelperLane());
    rend(id.x);
}
