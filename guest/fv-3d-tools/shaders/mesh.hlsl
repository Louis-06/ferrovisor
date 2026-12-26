// Shaders de maillage (6.5) de la sonde d3d12_mesh : une grille de cases, deux triangles par case.
#define RS "RootConstants(num32BitConstants = 4, b0), SRV(t0)"
struct Charge { uint rang[4]; };
struct Sommet { float4 p : SV_Position; float2 uv : TEXCOORD0; nointerpolation uint n : NUMERO; };
struct SommetCoupe { float4 p : SV_Position; float2 uv : TEXCOORD0; nointerpolation uint n : NUMERO; float coupe : SV_ClipDistance0; };
struct Face { float4 c : COULEUR; uint id : SV_PrimitiveID; bool cache : SV_CullPrimitive; };
struct FaceCouche { float4 c : COULEUR; uint couche : SV_RenderTargetArrayIndex; };
struct FaceSeule { float4 c : COULEUR; };
cbuffer Const : register(b0) { uint cote; float teinte; uint base; uint reste; };
StructuredBuffer<float4> couleurs : register(t0);
groupshared Charge charge;

float4 place(uint n, float2 k) {
    return float4((float2(n % cote, n / cote) + k) / cote * float2(2, -2) + float2(-1, 1), 0.5, 1);
}

// Chaque fil remplit une case de la charge ; le groupe lance quatre groupes de maillage.
[RootSignature(RS)] [numthreads(4, 1, 1)]
void as_main(uint i : SV_GroupIndex, uint3 g : SV_GroupID) {
    charge.rang[i] = base + g.x * 4 + i;
    DispatchMesh(4, 1, 1, charge);
}

// Quatre fils : un sommet chacun, les deux premiers écrivent aussi un triangle. La case 5 est supprimée.
[RootSignature(RS)] [outputtopology("triangle")] [numthreads(4, 1, 1)]
void ms_main(uint i : SV_GroupIndex, uint3 g : SV_GroupID, in payload Charge c,
             out vertices Sommet v[4], out indices uint3 t[2], out primitives Face f[2]) {
    SetMeshOutputCounts(4, 2);
    uint n = c.rang[g.x];
    float2 k = float2(i & 1, i >> 1);
    v[i].p = place(n, k);
    v[i].uv = k;
    v[i].n = n;
    if (i < 2) {
        t[i] = i ? uint3(2, 1, 3) : uint3(0, 1, 2);
        f[i].c = float4(i, teinte, n / 255.0, 1);
        f[i].id = n;
        f[i].cache = n == 5;
    }
}
[RootSignature(RS)] float4 ps_main(Sommet s, Face f) : SV_Target { return float4(f.c.rgb, s.n == f.id); }

// Sans amplification, un seul fil : boucles, composantes écrites dans des branches, tampon lu, plan de coupe, couche.
[RootSignature(RS)] [outputtopology("triangle")] [numthreads(1, 1, 1)]
void ms_seul(uint3 g : SV_GroupID, out vertices SommetCoupe v[4], out indices uint3 t[2], out primitives FaceCouche f[2]) {
    uint n = g.x + g.y * cote;
    SetMeshOutputCounts(n == 6 ? 0 : 4, n == 6 ? 0 : 2);
    if (n == 6) return;
    for (uint i = 0; i < 4; i++) {
        float2 k = float2(i & 1, i >> 1);
        v[i].p = place(n, k);
        v[i].uv.x = k.x;
        [branch] if (n & 1) v[i].uv.y = k.y * couleurs[n].w;
        else v[i].uv.y = 1 - k.y;
        v[i].n = n;
        v[i].coupe = n == 3 ? 0.5 - k.x : 1;
    }
    t[0] = uint3(0, 1, 2);
    t[1] = uint3(2, 1, 3);
    f[0].c = f[1].c = couleurs[n];
    f[0].couche = f[1].couche = n / 8;
}
[RootSignature(RS)] float4 ps_seul(Sommet s, FaceSeule f) : SV_Target { return float4(f.c.r, s.n / 255.0, s.uv); }
