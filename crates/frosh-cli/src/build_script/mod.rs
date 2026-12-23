use std::io::{self, Write};
use std::path::Path;

mod source;

// [spec:frosh:req:cli.init-pinned-source]
fn main() -> io::Result<()> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let checkout = crate_dir.ancestors().nth(2).unwrap_or(crate_dir);
    io::stdout().write_all(source::directives(checkout).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::main;

    // [spec:frosh:req:cli.init-pinned-source/test]
    #[test]
    fn the_build_script_runs() -> Result<(), String> {
        struct Report {
            error: Option<String>,
        }

        fn produce() -> Report {
            Report {
                error: main().err().map(|err| err.to_string()),
            }
        }

        fn assert_report(Report { error }: Report) -> Result<(), String> {
            if let Some(error) = error {
                return Err(format!("the build script failed: {error}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
