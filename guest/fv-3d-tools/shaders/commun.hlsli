// Chaque fil écrit 0x600D0000, plus un bit par vérification fausse. `d3d12_models` attend 0x600D0000 partout.
#define RACINE "UAV(u0)"
#define RACINE_TAS "RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | SAMPLER_HEAP_DIRECTLY_INDEXED), UAV(u0)"
RWByteAddressBuffer sortie : register(u0);
static uint fautes = 0;
void verifie(uint numero, bool juste) { if (!juste) fautes |= 1u << numero; }
void rend(uint fil) { sortie.Store(fil * 4, 0x600D0000 | fautes); }
