// Test hôte sans VM : initialise libvirglrenderer avec Neptune (comme QEMU le fait), lit le capset 7
// (Neptune), crée un contexte Neptune (le serveur de rendu démarre un worker qui charge libdxmt-native
// selon NPT_*_LIBRARY_PATH et vérifie l'ABI), puis détruit tout.
// Compilation : cc -I<préfixe>/include/virgl -L<préfixe>/lib -lvirglrenderer -Wl,-rpath,<préfixe>/lib virgl-neptune-probe.c
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <virglrenderer.h>

static void write_fence(void *cookie, uint32_t fence) { (void)cookie; (void)fence; }
static struct virgl_renderer_callbacks cbs = { .version = 1, .write_fence = write_fence };

int main(void) {
    int flags = VIRGL_RENDERER_NO_VIRGL | VIRGL_RENDERER_NEPTUNE | VIRGL_RENDERER_RENDER_SERVER | VIRGL_RENDERER_USE_EXTERNAL_BLOB;
    int r = virgl_renderer_init(NULL, flags, &cbs);
    printf("virgl_renderer_init(NEPTUNE|RENDER_SERVER) = %d\n", r);
    if (r) return 1;
    uint32_t ver = 0, size = 0;
    virgl_renderer_get_cap_set(7, &ver, &size);
    printf("capset 7 (Neptune) : version=%u taille=%u\n", ver, size);
    if (size) {
        unsigned char *caps = calloc(1, size);
        virgl_renderer_fill_caps(7, ver, caps);
        uint32_t wire, flagsw;
        memcpy(&wire, caps, 4); memcpy(&flagsw, caps + 4, 4);
        printf("  premiers mots : wire=%u caps_flags=0x%08x\n", wire, flagsw);
        free(caps);
    }
    const char *name = "probe";
    r = virgl_renderer_context_create_with_flags(1, 7 /* capset Neptune */, (uint32_t)strlen(name), name);
    printf("context_create_with_flags(capset 7) = %d\n", r);
    usleep(1500 * 1000);      // laisse le worker charger DXMT et journaliser
    if (!r) virgl_renderer_context_destroy(1);
    virgl_renderer_cleanup(NULL);
    printf("cleanup OK\n");
    return r ? 2 : 0;
}
