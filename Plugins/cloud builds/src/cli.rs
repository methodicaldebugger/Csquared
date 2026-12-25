use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "cloud-build", about = "Build Fusion foreign-language projects locally with reproducible caching")]
pub struct CloudBuildCli {
    #[arg(short, long, default_value = "x86_64-unknown-linux-gnu")]
    pub target: String,
    #[arg(short, long, default_value = "c")]
    pub language: String,
    #[arg(long, default_value = "2")]
    pub optimization: u8,
    #[arg(long, default_value = ".fusion-cache")]
    pub cache_dir: PathBuf,
    #[arg(long, default_value = "fusion-artifacts")]
    pub artifact_dir: PathBuf,
    #[arg(long, default_value = "900")]
    pub timeout: u64,
    /// Immutable container image, e.g. toolchain@sha256:<digest>; enables sandbox mode.
    #[arg(long)]
    pub sandbox_image: Option<String>,
    /// Select Cargo target names (repeatable). Empty selects all supported targets.
    #[arg(long = "artifact-target")]
    pub artifact_targets: Vec<String>,
    #[arg(value_name = "SOURCE_DIR")]
    pub path: PathBuf,
}
