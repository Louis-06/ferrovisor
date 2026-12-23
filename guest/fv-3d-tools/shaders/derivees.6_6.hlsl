#include "commun.hlsli"
[RootSignature(RACINE)] [numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex, uint3 g : SV_GroupID) {
    float2 p = float2(id.x * 3, id.y * 5);
    verifie(0, ddx(p.x) == 3); verifie(1, ddy(p.y) == 5);
    verifie(2, ddx(p.y) == 0); verifie(3, ddy(p.x) == 0);
    verifie(4, ddx_fine(p.x + p.y) == 3); verifie(5, ddy_fine(p.x + p.y) == 5);
    verifie(6, QuadReadAcrossX(id.x) == (id.x ^ 1)); verifie(7, QuadReadAcrossY(id.y) == (id.y ^ 1));
    verifie(8, QuadReadAcrossDiagonal(id.x) == (id.x ^ 1));
    rend(g.x * 64 + gi);
}
