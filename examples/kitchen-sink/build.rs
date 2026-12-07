fn main() {
    if let Err(err) = frosh_build::Builder::new().require_frosh_cli(false).run() {
        println!("cargo::error={err}");
        std::process::exit(1);
    }
}
