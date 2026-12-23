#include "commun.hlsli"
[RootSignature(RACINE)] [numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint64_t v = ((uint64_t)(id.x + 1) << 33) | (id.x * 7 + 1);
    uint n = WaveGetLaneCount(), moi = WaveGetLaneIndex();
    uint4 actifs = WaveActiveBallot(true);
    uint64_t somme = 0, avant = 0, mini = ~(uint64_t)0, maxi = 0, tous = ~(uint64_t)0, un = 0, x = 0;
    int64_t smini = 0x7FFFFFFFFFFFFFFFLL;
    int64_t w = (int64_t)v * ((id.x & 1) ? -1 : 1);
    for (uint i = 0; i < n; i++) {
        if (!(actifs.x >> i & 1)) continue;
        uint64_t l = WaveReadLaneAt(v, i);
        int64_t lw = WaveReadLaneAt(w, i);
        if (i < moi) avant += l;
        somme += l; mini = min(mini, l); maxi = max(maxi, l); tous &= l; un |= l; x ^= l; smini = min(smini, lw);
    }
    verifie(0, WaveReadLaneAt(v, moi) == v);
    verifie(1, WaveActiveSum(v) == somme);
    verifie(2, WavePrefixSum(v) == avant);
    verifie(3, WaveActiveMin(v) == mini);
    verifie(4, WaveActiveMax(v) == maxi);
    verifie(5, WaveActiveBitAnd(v) == tous);
    verifie(6, WaveActiveBitOr(v) == un);
    verifie(7, WaveActiveBitXor(v) == x);
    verifie(8, WaveActiveMin(w) == smini);
    verifie(9, WaveReadLaneFirst(v) == WaveReadLaneAt(v, firstbitlow(actifs.x)));
    verifie(10, !WaveActiveAllEqual(v));
    verifie(11, WaveActiveAllEqual(somme));
    verifie(12, n == 32);
    verifie(13, somme != 0 && maxi > mini);
    rend(id.x);
}
