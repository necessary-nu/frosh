pub mod build;
pub mod cli;

pub use build::{
    BuildConfig, BuildManifest, BuildOutput, CommandRunner, CommandSpec, ManifestEntry,
    SystemRunner, detect_package_name, generate_embedded_module, plan_build_commands, run_build,
};
