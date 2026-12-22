fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(fv_tpmd::main_entry(&args));
}
