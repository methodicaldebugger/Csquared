use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "cloud-build", about = "Build csquared foreign-language projects locally with reproducible caching")]
pub struct CloudBuildCli {
    #[arg(short, long, default_value = "x86_64-unknown-linux-gnu")]
    pub target: String,
    #[arg(short, long, default_value = "c")]
    pub language: String,
    #[arg(long, default_value = "2")]
    pub optimization: u8,
    #[arg(long, default_value = ".csquared-cache")]
    pub cache_dir: PathBuf,
    #[arg(long, default_value = "csquared-artifacts")]
    pub artifact_dir: PathBuf,
    #[arg(long, default_value = "900")]
    pub timeout: u64,
    /// Immutable container image, e.g. toolchain@sha256:<digest>; enables sandbox mode.
    #[arg(long)]
    pub sandbox_image: Option<String>,
    /// Require a VM-backed OCI runtime (Kata Containers).
    #[arg(long, requires = "sandbox_image")]
    pub vm_isolation: bool,
    /// Host workspace disk quota in MiB; requires CSQUARED_DISK_QUOTA_HELPER.
    #[arg(long)]
    pub disk_quota_mb: Option<u32>,
    /// JSON BuildGraph to schedule instead of a single build.
    #[arg(long)]
    pub graph: Option<PathBuf>,
    /// Select Cargo target names (repeatable). Empty selects all supported targets.
    #[arg(long = "artifact-target")]
    pub artifact_targets: Vec<String>,
    #[arg(value_name = "SOURCE_DIR")]
    pub path: PathBuf,
}
