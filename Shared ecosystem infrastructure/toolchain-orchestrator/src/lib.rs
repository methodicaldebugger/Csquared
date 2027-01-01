
use fusion_interop_model::{
    ArtifactKind, ForeignLanguage, ForeignSource, IntegrationKind, InteropSpec,
};

use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fmt;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

// -----------------------------------------------------------------------------
// Tool discovery
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    CCompiler,
    CppCompiler,
    RustCompiler,
    Linker,
    Archiver,
    WasmCompiler,
}

impl Tool {
    fn candidates(self) -> &'static [&'static str] {
        match self {
            Self::CCompiler => &["clang", "cc", "gcc"],
            Self::CppCompiler => &["clang++", "c++", "g++"],
            Self::RustCompiler => &["rustc"],
            Self::Linker => &["clang", "cc", "ld"],
            Self::Archiver => &["llvm-ar", "ar"],
            Self::WasmCompiler => &["clang"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    pub target: String,
    pub c_compiler: Option<PathBuf>,
    pub cpp_compiler: Option<PathBuf>,
    pub rustc: Option<PathBuf>,
    pub linker: Option<PathBuf>,
    pub archiver: Option<PathBuf>,
    pub wasm_compiler: Option<PathBuf>,
}

impl Toolchain {
    pub fn discover(target: Option<&str>) -> Self {
        let target = target
            .map(str::to_owned)
            .or_else(|| env::var("TARGET").ok())
            .unwrap_or_else(|| env::consts::ARCH.to_string());

        Self {
            target,
            c_compiler: find_tool(Tool::CCompiler),
            cpp_compiler: find_tool(Tool::CppCompiler),
            rustc: find_tool(Tool::RustCompiler),
            linker: find_tool(Tool::Linker),
            archiver: find_tool(Tool::Archiver),
            wasm_compiler: find_tool(Tool::WasmCompiler),
        }
    }

    pub fn compiler_for(
        &self,
        language: ForeignLanguage,
    ) -> Option<&Path> {
        match language {
            ForeignLanguage::C => self.c_compiler.as_deref(),
            ForeignLanguage::Cpp => self.cpp_compiler.as_deref(),
            ForeignLanguage::Rust => self.rustc.as_deref(),
            _ => None,
        }
    }

    pub fn require(&self, tool: Tool) -> Result<&Path, OrchestratorError> {
        let value = match tool {
            Tool::CCompiler => self.c_compiler.as_deref(),
            Tool::CppCompiler => self.cpp_compiler.as_deref(),
            Tool::RustCompiler => self.rustc.as_deref(),
            Tool::Linker => self.linker.as_deref(),
            Tool::Archiver => self.archiver.as_deref(),
            Tool::WasmCompiler => self.wasm_compiler.as_deref(),
        };

        value.ok_or_else(|| OrchestratorError::ToolUnavailable {
            tool,
            target: self.target.clone(),
        })
    }
}

// -----------------------------------------------------------------------------
// Build request and results
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildRequest {
    pub spec: InteropSpec,
    pub output_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildArtifact {
    pub path: PathBuf,
    pub kind: ArtifactKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildOutput {
    pub artifacts: Vec<BuildArtifact>,
}

impl BuildOutput {
    pub fn new(artifacts: Vec<BuildArtifact>) -> Self {
        Self { artifacts }
    }
}

// -----------------------------------------------------------------------------
// Errors
// -----------------------------------------------------------------------------

#[derive(Debug)]
pub enum OrchestratorError {
    InvalidSpec(String),

    ToolUnavailable {
        tool: Tool,
        target: String,
    },

    UnsupportedLanguage(ForeignLanguage),

    UnsupportedIntegration(IntegrationKind),

    UnsupportedArtifact(ArtifactKind),

    Io(String),

    CommandFailed {
        program: PathBuf,
        status: String,
        stdout: String,
        stderr: String,
    },
}

impl fmt::Display for OrchestratorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(message) => {
                write!(f, "invalid interop specification: {message}")
            }

            Self::ToolUnavailable { tool, target } => {
                write!(
                    f,
                    "required tool {:?} is unavailable for target {target}",
                    tool
                )
            }

            Self::UnsupportedLanguage(language) => {
                write!(
                    f,
                    "no foreign build backend for {}",
                    language.name()
                )
            }

            Self::UnsupportedIntegration(kind) => {
                write!(
                    f,
                    "integration backend for {kind} is not implemented"
                )
            }

            Self::UnsupportedArtifact(kind) => {
                write!(
                    f,
                    "artifact type {:?} is not supported by this backend",
                    kind
                )
            }

            Self::Io(message) => {
                write!(f, "toolchain I/O error: {message}")
            }

            Self::CommandFailed {
                program,
                status,
                stderr,
                ..
            } => {
                write!(
                    f,
                    "{} failed: {}{}",
                    program.display(),
                    status,
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", stderr.trim())
                    }
                )
            }
        }
    }
}

impl std::error::Error for OrchestratorError {}

// -----------------------------------------------------------------------------
// Orchestrator
// -----------------------------------------------------------------------------

pub struct Orchestrator {
    pub toolchain: Toolchain,
}

impl Orchestrator {
    pub fn new(toolchain: Toolchain) -> Self {
        Self { toolchain }
    }

    /// Validate and build a foreign integration.
    ///
    /// The current native backend handles C and C++ compilation and linking.
    /// Other integration mechanisms return an explicit unsupported error.
    pub fn build(
        &self,
        request: &BuildRequest,
    ) -> Result<Vec<BuildArtifact>, OrchestratorError> {
        request
            .spec
            .validate()
            .map_err(|error| {
                OrchestratorError::InvalidSpec(error.to_string())
            })?;

        match request.spec.kind {
            IntegrationKind::NativeAbi => {
                self.build_native(request)
            }

            IntegrationKind::Process => {
                // A process integration needs a real executable build
                // backend. Returning its source path as an executable
                // would falsely report a successful build.
                Err(OrchestratorError::UnsupportedIntegration(
                    IntegrationKind::Process,
                ))
            }

            kind => {
                Err(OrchestratorError::UnsupportedIntegration(kind))
            }
        }
    }

    // -------------------------------------------------------------------------
    // Native compilation
    // -------------------------------------------------------------------------

    fn build_native(
        &self,
        request: &BuildRequest,
    ) -> Result<Vec<BuildArtifact>, OrchestratorError> {
        fs::create_dir_all(&request.output_dir)
            .map_err(|error| {
                OrchestratorError::Io(error.to_string())
            })?;

        let mut objects = Vec::new();

        for source in &request.spec.sources {
            let object = object_path(
                &request.output_dir,
                &source.path,
            );

            self.compile_source(
                source,
                &object,
                &request.spec,
            )?;

            objects.push(BuildArtifact {
                path: object,
                kind: ArtifactKind::Object,
            });
        }

        let requested = if request.spec.artifacts.is_empty() {
            vec![ArtifactKind::Object]
        } else {
            request.spec.artifacts.clone()
        };

        let mut output = Vec::new();

        for artifact_kind in requested {
            match artifact_kind {
                ArtifactKind::Object => {
                    output.extend(objects.clone());
                }

                ArtifactKind::StaticLibrary => {
                    let path = self.build_static_library(
                        request,
                        &objects,
                    )?;

                    output.push(BuildArtifact {
                        path,
                        kind: ArtifactKind::StaticLibrary,
                    });
                }

                ArtifactKind::SharedLibrary => {
                    let path = self.link_native(
                        request,
                        &objects,
                        ArtifactKind::SharedLibrary,
                    )?;

                    output.push(BuildArtifact {
                        path,
                        kind: ArtifactKind::SharedLibrary,
                    });
                }

                ArtifactKind::Executable => {
                    let path = self.link_native(
                        request,
                        &objects,
                        ArtifactKind::Executable,
                    )?;

                    output.push(BuildArtifact {
                        path,
                        kind: ArtifactKind::Executable,
                    });
                }

                unsupported => {
                    return Err(
                        OrchestratorError::UnsupportedArtifact(
                            unsupported,
                        ),
                    );
                }
            }
        }

        Ok(output)
    }

    fn compile_source(
        &self,
        source: &ForeignSource,
        output: &Path,
        spec: &InteropSpec,
    ) -> Result<(), OrchestratorError> {
        let tool = match source.language {
            ForeignLanguage::C => Tool::CCompiler,
            ForeignLanguage::Cpp => Tool::CppCompiler,

            // Rust is discovered by Toolchain, but this implementation
            // does not yet provide its crate/build-script handling.
            language => {
                return Err(
                    OrchestratorError::UnsupportedLanguage(language)
                );
            }
        };

        let compiler = self.toolchain.require(tool)?;

        let mut command = Command::new(compiler);

        command
            .arg("-c")
            .arg(&source.path)
            .arg("-o")
            .arg(output);

        self.apply_common_arguments(
            &mut command,
            &spec.requirements,
        );

        run(command)
    }

    // -------------------------------------------------------------------------
    // Static library
    // -------------------------------------------------------------------------

    fn build_static_library(
        &self,
        request: &BuildRequest,
        objects: &[BuildArtifact],
    ) -> Result<PathBuf, OrchestratorError> {
        let archiver = self.toolchain.require(Tool::Archiver)?;

        let output = static_library_path(
            &request.output_dir,
            &request.spec.name,
        );

        let mut command = Command::new(archiver);

        command.arg("rcs").arg(&output);

        for object in objects {
            command.arg(&object.path);
        }

        run(command)?;

        Ok(output)
    }

    // -------------------------------------------------------------------------
    // Shared library and executable linking
    // -------------------------------------------------------------------------

    fn link_native(
        &self,
        request: &BuildRequest,
        objects: &[BuildArtifact],
        kind: ArtifactKind,
    ) -> Result<PathBuf, OrchestratorError> {
        let uses_cpp = request
            .spec
            .sources
            .iter()
            .any(|source| source.language == ForeignLanguage::Cpp);

        let linker = if uses_cpp {
            self.toolchain.require(Tool::CppCompiler)?
        } else {
            self.toolchain.require(Tool::CCompiler)?
        };

        let output = match kind {
            ArtifactKind::SharedLibrary => {
                shared_library_path(
                    &request.output_dir,
                    &request.spec.name,
                )
            }

            ArtifactKind::Executable => {
                executable_path(
                    &request.output_dir,
                    &request.spec.name,
                )
            }

            other => {
                return Err(
                    OrchestratorError::UnsupportedArtifact(other)
                );
            }
        };

        let mut command = Command::new(linker);

        if kind == ArtifactKind::SharedLibrary {
            command.arg("-shared");
        }

        for object in objects {
            command.arg(&object.path);
        }

        for dir in &request.spec.requirements.library_dirs {
            command.arg("-L").arg(dir);
        }

        for library in &request.spec.requirements.libraries {
            command.arg(format!("-l{library}"));
        }

        self.apply_common_arguments(
            &mut command,
            &request.spec.requirements,
        );

        command.arg("-o").arg(&output);

        run(command)?;

        Ok(output)
    }

    fn apply_common_arguments(
        &self,
        command: &mut Command,
        requirements: &fusion_interop_model::InteropRequirements,
    ) {
        if let Some(target) = &requirements.target {
            command.arg("--target").arg(target);
        }

        if let Some(sysroot) = &requirements.sysroot {
            command.arg("--sysroot").arg(sysroot);
        }

        for directory in &requirements.include_dirs {
            command.arg("-I").arg(directory);
        }

        for define in &requirements.defines {
            command.arg("-D").arg(define);
        }

        command.args(&requirements.extra_args);
    }
}

// -----------------------------------------------------------------------------
// Command execution
// -----------------------------------------------------------------------------

fn run(mut command: Command) -> Result<(), OrchestratorError> {
    let program: PathBuf =
        command.get_program().to_owned().into();

    let output: Output = command
        .output()
        .map_err(|error| {
            OrchestratorError::Io(format!(
                "could not start {}: {error}",
                program.display()
            ))
        })?;

    if output.status.success() {
        return Ok(());
    }

    Err(OrchestratorError::CommandFailed {
        program,
        status: output.status.to_string(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

// -----------------------------------------------------------------------------
// Output paths
// -----------------------------------------------------------------------------

fn object_path(
    output_dir: &Path,
    source: &Path,
) -> PathBuf {
    let stem = source
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("foreign");

    // Include a hash of the source path so that two files with the same
    // filename in different directories do not overwrite each other.
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    let hash = hasher.finish();

    output_dir.join(format!("{stem}-{hash:016x}.o"))
}

fn static_library_path(
    output_dir: &Path,
    name: &str,
) -> PathBuf {
    #[cfg(windows)]
    {
        output_dir.join(format!("{name}.lib"))
    }

    #[cfg(not(windows))]
    {
        output_dir.join(format!("lib{name}.a"))
    }
}

fn shared_library_path(
    output_dir: &Path,
    name: &str,
) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        output_dir.join(format!("{name}.dll"))
    }

    #[cfg(target_os = "macos")]
    {
        output_dir.join(format!("lib{name}.dylib"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        output_dir.join(format!("lib{name}.so"))
    }
}

fn executable_path(
    output_dir: &Path,
    name: &str,
) -> PathBuf {
    #[cfg(windows)]
    {
        output_dir.join(format!("{name}.exe"))
    }

    #[cfg(not(windows))]
    {
        output_dir.join(name)
    }
}

// -----------------------------------------------------------------------------
// Tool lookup
// -----------------------------------------------------------------------------

fn find_tool(tool: Tool) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;

    for directory in env::split_paths(&path) {
        for candidate in tool.candidates() {
            let candidate_path = directory.join(candidate);

            if candidate_path.is_file() {
                return Some(candidate_path);
            }

            #[cfg(windows)]
            {
                let executable =
                    directory.join(format!("{candidate}.exe"));

                if executable.is_file() {
                    return Some(executable);
                }
            }
        }
    }

    None
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use fusion_interop_model::{
        ForeignSource,
        InteropSpec,
    };

    #[test]
    fn discovers_a_toolchain_without_running_it() {
        let toolchain = Toolchain::discover(Some("native"));

        assert_eq!(toolchain.target, "native");
    }

    #[test]
    fn object_paths_do_not_collide_for_different_directories() {
        let first = object_path(
            Path::new("out"),
            Path::new("one/math.c"),
        );

        let second = object_path(
            Path::new("out"),
            Path::new("two/math.c"),
        );

        assert_ne!(first, second);
    }

    #[test]
    fn process_build_is_not_falsely_reported_as_successful() {
        let toolchain = Toolchain::discover(None);
        let orchestrator = Orchestrator::new(toolchain);

        let mut spec =
            InteropSpec::new("worker", IntegrationKind::Process);

        spec.sources.push(ForeignSource::new(
            ForeignLanguage::C,
            "worker.c",
        ));

        spec.artifacts.push(ArtifactKind::Executable);

        let request = BuildRequest {
            spec,
            output_dir: PathBuf::from("build"),
        };

        let result = orchestrator.build(&request);

        assert!(matches!(
            result,
            Err(OrchestratorError::UnsupportedIntegration(
                IntegrationKind::Process
            ))
        ));
    }

    #[test]
    fn c_native_build_produces_an_object_when_compiler_exists() {
        let toolchain = Toolchain::discover(None);

        if toolchain.c_compiler.is_none() {
            return;
        }

        let base = env::temp_dir().join(format!(
            "fusion-orchestrator-test-{}",
            std::process::id()
        ));

        let _ = fs::remove_dir_all(&base);

        fs::create_dir_all(base.join("src")).unwrap();

        fs::write(
            base.join("src/test.c"),
            "int fusion_test(void) { return 42; }\n",
        )
        .unwrap();

        let mut spec =
            InteropSpec::new("test-c", IntegrationKind::NativeAbi);

        spec.sources.push(ForeignSource::new(
            ForeignLanguage::C,
            base.join("src/test.c"),
        ));

        spec.artifacts.push(ArtifactKind::Object);

        let result = Orchestrator::new(toolchain).build(
            &BuildRequest {
                spec,
                output_dir: base.join("out"),
            },
        );

        let artifacts = result.unwrap();

        assert_eq!(artifacts.len(), 1);
        assert!(artifacts[0].path.is_file());

        let _ = fs::remove_dir_all(base);
    }
}
