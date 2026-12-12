//! Édition de liens de libusb et usbredir **statiques** (construits depuis les sources par
//! `scripts/build-usb-helper.sh`) : le démon tourne en root et ne doit charger aucune
//! bibliothèque d'un dossier modifiable par l'utilisateur (Homebrew). Sans ces bibliothèques,
//! le binaire se compile quand même (tests du protocole et de la sécurité) mais refuse de
//! capturer ; l'installation exige la vraie version.
use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(fv_usbdeps)");
    println!("cargo:rerun-if-env-changed=FV_USBHELPER_DEPS");
    println!("cargo:rerun-if-changed=build.rs");
    let prefix = std::env::var_os("FV_USBHELPER_DEPS")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join("Library/Caches/Ferrovisor/usb-helper/prefix"))
        });
    let Some(prefix) = prefix else { return };
    let lib = prefix.join("lib");
    let need = ["libusb-1.0.a", "libusbredirhost.a", "libusbredirparser.a"];
    for n in need {
        println!("cargo:rerun-if-changed={}", lib.join(n).display());
    }
    if !need.iter().all(|n| lib.join(n).is_file()) {
        println!(
            "cargo:warning=libusb/usbredir statiques introuvables dans {} : fv-usb-helper sera \
             compilé SANS capture (lancer scripts/build-usb-helper.sh)",
            lib.display()
        );
        return;
    }
    println!("cargo:rustc-cfg=fv_usbdeps");
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=usbredirhost");
    println!("cargo:rustc-link-lib=static=usbredirparser");
    println!("cargo:rustc-link-lib=static=usb-1.0");
    println!("cargo:rustc-link-lib=framework=IOKit");
    println!("cargo:rustc-link-lib=framework=CoreFoundation");
    println!("cargo:rustc-link-lib=framework=Security");
    println!("cargo:rustc-link-lib=objc");
}
