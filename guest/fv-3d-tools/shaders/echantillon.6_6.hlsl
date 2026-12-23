#include "commun.hlsli"
// Échantillonnage avec dérivées implicites dans un shader de calcul.
[RootSignature(RACINE_TAS)] [numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex, uint3 g : SV_GroupID) {
    Texture2D<float4> t = ResourceDescriptorHeap[7]; // niveaux : b = numéro du niveau * 50
    SamplerState net = SamplerDescriptorHeap[1];
    float2 uv = (id.xy + 0.5) / 4;
    verifie(0, uint(t.Sample(net, uv).b * 255 + 0.5) == 0);
    verifie(1, uint(t.Sample(net, uv * 2).b * 255 + 0.5) == 50);
    rend(g.x * 64 + gi);
}
