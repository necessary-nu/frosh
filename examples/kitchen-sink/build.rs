fn main() {
    if let Err(err) = frosh_build::Builder::new().run() {
        panic!("frosh build script failed: {err}");
    }
}
