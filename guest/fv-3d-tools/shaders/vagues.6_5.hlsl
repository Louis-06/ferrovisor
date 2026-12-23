#include "commun.hlsli"
void groupe(uint base, uint cle, bool actif) {
    uint n = WaveGetLaneCount(), moi = WaveGetLaneIndex();
    uint4 m = WaveMatch(cle);
    uint attendu = 0, compte = 0, somme = 0, prod = 1, et = ~0u, ou = 0, x = 0; float reel = 0;
    uint v = moi * 5 + 3; bool pair = (moi & 2) != 0; float f = moi * 0.25;
    uint vivants = WaveActiveBallot(true).x;
    for (uint i = 0; i < n; i++) {
        if (!(vivants >> i & 1) || WaveReadLaneAt(cle, i) != cle) continue;
        attendu |= 1u << i;
        if (i >= moi) continue;
        uint l = i * 5 + 3;
        compte += (i & 2) != 0; somme += l; prod *= l; et &= l; ou |= l; x ^= l; reel += i * 0.25;
    }
    verifie(base + 0, all(m == uint4(attendu, 0, 0, 0)));
    verifie(base + 1, WaveMultiPrefixCountBits(pair, m) == compte);
    verifie(base + 2, WaveMultiPrefixSum(v, m) == somme);
    verifie(base + 3, WaveMultiPrefixProduct(v, m) == prod);
    verifie(base + 4, WaveMultiPrefixBitAnd(v, m) == et);
    verifie(base + 5, WaveMultiPrefixBitOr(v, m) == ou);
    verifie(base + 6, WaveMultiPrefixBitXor(v, m) == x);
    verifie(base + 7, WaveMultiPrefixSum(f, m) == reel);
}
[RootSignature(RACINE)] [numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    groupe(0, id.x % 5 * 0x40000001, true);
    // Fils éteints : seuls les vivants comptent.
    if (id.x % 3 != 1) groupe(8, id.x % 4 == 0 ? 7 : id.x & 0x80000001, false);
    rend(id.x);
}
