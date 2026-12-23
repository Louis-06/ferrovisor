#include "commun.hlsli"
int octet(uint v, uint i) { return (int)(v << (24 - 8 * i)) >> 24; }
[RootSignature(RACINE)] [numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint a = id.x * 0x01234567 + 0x89ABCDEF, b = id.x * 0x0F1E2D3C ^ 0xF00DBEEF;
    int s = -1000; uint u = 1000;
    for (uint i = 0; i < 4; i++) {
        s += octet(a, i) * octet(b, i);
        u += ((a >> 8 * i) & 255) * ((b >> 8 * i) & 255);
    }
    verifie(0, dot4add_i8packed(a, b, -1000) == s);
    verifie(1, dot4add_u8packed(a, b, 1000) == u);
    float16_t2 x = float16_t2(id.x, 3), y = float16_t2(0.5, id.x);
    verifie(2, dot2add(x, y, 10.0) == id.x * 0.5 + 3.0 * id.x + 10);
    verifie(3, dot4add_i8packed(0x80808080, 0x80808080, 0) == 65536);
    verifie(4, dot4add_u8packed(0xFFFFFFFF, 0xFFFFFFFF, 0) == 260100);
    rend(id.x);
}
