// ABI C manuelle de fv-ffi : accès direct aux pixels de l'écran d'une VM, sans copie
// intermédiaire côté Rust. Complète l'API UniFFI (`DisplaySession`).
//
// Utilisation (toujours sur le MÊME thread, typiquement le thread principal) :
//
//     FvFrame f;
//     if (fv_display_acquire(handle, &f)) {
//         // lire f.pixels (BGRA, f.stride octets par ligne) ; ne rien conserver au-delà
//         fv_display_release(handle);
//     }
//
// Sûreté :
//  - `acquire` prend le verrou du framebuffer : le thread de lecture RFB est bloqué tant que
//    `release` n'a pas été appelé. Copiez vite (une passe mémoire) puis relâchez.
//  - `f.pixels` n'est valide qu'entre `acquire` et `release`, en lecture seule.
//  - `acquire` et `release` doivent être appelés depuis le même thread ; un seul acquire à
//    la fois par poignée (un second renvoie false).
//  - La poignée vient de `DisplaySession.displayHandle()` ; elle devient invalide à `close()`.
#ifndef FV_DISPLAY_H
#define FV_DISPLAY_H

#include <stdbool.h>
#include <stdint.h>

typedef struct FvFrame {
    const uint8_t *pixels;   // pixels BGRA (octets B, G, R, X), `height * stride` octets
    uint32_t width;
    uint32_t height;
    uint32_t stride;         // octets par ligne
    uint64_t generation;     // change à chaque modification de l'image
    uint32_t dirty_x;        // union des zones modifiées depuis le dernier acquire
    uint32_t dirty_y;
    uint32_t dirty_w;        // 0 si rien n'a changé
    uint32_t dirty_h;
    bool closed;             // la session d'affichage est terminée (VM arrêtée)
} FvFrame;

bool fv_display_acquire(uint64_t handle, FvFrame *out);
void fv_display_release(uint64_t handle);

#endif
