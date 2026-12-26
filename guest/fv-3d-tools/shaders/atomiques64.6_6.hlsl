#include "commun.hlsli"
// Atomiques de 64 bits : tampon brut, tampon structuré, tampon typé, texture et tableau de textures. Chaque groupe a ses
// propres cases ; les moitiés haute et basse varient en sens contraire, pour voir une opération faite sur 32 bits.
#define RACINE64 "UAV(u0), DescriptorTable(UAV(u1, numDescriptors = 3))"
RWTexture2D<uint64_t> image : register(u1);
RWTexture2DArray<uint64_t> tableau : register(u2);
RWBuffer<uint64_t> type : register(u3);
[RootSignature(RACINE64)] [numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint g : SV_GroupID, uint i : SV_GroupIndex) {
    uint base = 2048 + g * 64;
    uint64_t v = ((uint64_t)(i + 1) << 32) | (255 - i);
    if (i == 0) {
        sortie.Store<uint64_t>(base, 0); sortie.Store<uint64_t>(base + 8, ~0ull); sortie.Store<uint64_t>(base + 16, 0);
        sortie.Store<uint64_t>(base + 24, 0); sortie.Store<uint64_t>(base + 32, ~0ull); sortie.Store<uint64_t>(base + 40, 5);
        image[uint2(g, 1)] = 0; image[uint2(g, 2)] = ~0ull; tableau[uint3(g, 0, 1)] = 0; type[g] = 0;
    }
    AllMemoryBarrierWithGroupSync();
    sortie.InterlockedMax64(base, v);
    sortie.InterlockedMin64(base + 8, v);
    sortie.InterlockedAdd64(base + 16, 0xFFFFFFFFull + i);
    sortie.InterlockedOr64(base + 24, 1ull << i);
    sortie.InterlockedAnd64(base + 32, ~(1ull << i));
    sortie.InterlockedXor64(base + 40, v);
    InterlockedMax(image[uint2(g, 1)], v);
    InterlockedMin(image[uint2(g, 2)], v);
    InterlockedMax(tableau[uint3(g, 0, 1)], v);
    InterlockedMax(type[g], v);
    AllMemoryBarrierWithGroupSync();
    uint64_t haut = ((uint64_t)64 << 32) | 192, bas = ((uint64_t)1 << 32) | 255;
    verifie(0, sortie.Load<uint64_t>(base) == haut);
    verifie(1, sortie.Load<uint64_t>(base + 8) == bas);
    verifie(2, sortie.Load<uint64_t>(base + 16) == 64 * 0xFFFFFFFFull + 2016);
    verifie(3, sortie.Load<uint64_t>(base + 24) == ~0ull);
    verifie(4, sortie.Load<uint64_t>(base + 32) == 0);
    // Le ou exclusif de 1 à 64 vaut 64 ; celui de 192 à 255 vaut 0.
    verifie(5, sortie.Load<uint64_t>(base + 40) == (((uint64_t)64 << 32) | 5));
    verifie(6, image[uint2(g, 1)] == haut);
    verifie(7, image[uint2(g, 2)] == bas);
    verifie(8, tableau[uint3(g, 0, 1)] == haut);
    verifie(9, type[g] == haut);
    rend(id.x);
}
