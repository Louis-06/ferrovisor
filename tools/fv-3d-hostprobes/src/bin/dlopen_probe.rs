//! Essai [4] de `scripts/lib/verify-3d-stack.sh` (ancien `dl.c` généré à la volée) : charge
//! virglrenderer par son chemin complet (`@rpath` résolu) et cherche `virgl_renderer_init`.
//! Usage : `dlopen_probe /chemin/libvirglrenderer.1.dylib`.

fn main() {
    let chemin = std::env::args().nth(1).unwrap_or_default();
    let h = match fv_3d_hostprobes::Bibliotheque::ouvrir(&chemin) {
        Ok(h) => h,
        Err(e) => {
            println!("dlopen KO : {e}");
            std::process::exit(1);
        }
    };
    let present = !h.symbole("virgl_renderer_init").is_null();
    println!(
        "dlopen OK, virgl_renderer_init : {}",
        if present { "présent" } else { "ABSENT" }
    );
    std::process::exit(i32::from(!present));
}
