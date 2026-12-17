//! Serveur de test local : `cargo run -p fv-catalog --example serve -- <dossier>` sert les fichiers
//! du dossier sur 127.0.0.1 (avec `Range`) et affiche l'URL de base à mettre dans
//! `FV_CATALOG_TEST_BASE_URL`. Ctrl-C l'arrête.

fn main() {
    let dir = std::env::args().nth(1).expect("usage : serve <dossier>");
    let server = fv_catalog::testserver::TestServer::start(dir);
    println!("{}", server.base_url());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
