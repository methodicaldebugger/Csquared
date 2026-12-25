use libloading::{Library, Symbol};
use std::{error::Error, path::{Path, PathBuf}, process::Command};

pub struct CFFIBridge { lib_path: PathBuf }

impl CFFIBridge {
    /// Compile one C source file with Clang found on PATH. This helper is for
    /// trusted local development only; production builds should use LocalExecutor.
    pub fn compile_c_source(source: &Path, output_dir: &Path) -> Result<PathBuf, Box<dyn Error>> {
        if !source.is_file() { return Err(format!("C source does not exist: {}", source.display()).into()); }
        std::fs::create_dir_all(output_dir)?;
        let stem = source.file_stem().and_then(|s| s.to_str()).ok_or("Invalid source filename")?;
        let extension = if cfg!(target_os = "windows") { "dll" } else if cfg!(target_os = "macos") { "dylib" } else { "so" };
        let prefix = if cfg!(target_os = "windows") { "" } else { "lib" };
        let output = output_dir.join(format!("{prefix}{stem}.{extension}"));
        let mut command = Command::new("clang");
        command.arg("-shared");
        if !cfg!(target_os = "windows") { command.arg("-fPIC"); }
        let status = command.arg("-o").arg(&output).arg(source).status()?;
        if !status.success() { return Err("Clang compilation failed".into()); }
        Ok(output)
    }

    pub fn new(lib_path: PathBuf) -> Self { Self { lib_path } }

    pub fn call_add_numbers(&self, a: i32, b: i32) -> Result<i32, Box<dyn Error>> {
        // Keep the Library alive for the entire symbol invocation.
        unsafe {
            let library = Library::new(&self.lib_path)?;
            let func: Symbol<unsafe extern "C" fn(i32, i32) -> i32> = library.get(b"add_numbers")?;
            Ok(func(a, b))
        }
    }
}
