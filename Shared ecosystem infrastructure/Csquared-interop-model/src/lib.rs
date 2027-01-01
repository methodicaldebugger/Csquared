
use std::fmt;
use std::path::PathBuf;

// -----------------------------------------------------------------------------
// Integration mechanisms
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntegrationKind {
    NativeAbi,
    ManagedRuntime,
    EmbeddedRuntime,
    Process,
    WebAssembly,
}

impl IntegrationKind {
    pub const ALL: [Self; 5] = [
        Self::NativeAbi,
        Self::ManagedRuntime,
        Self::EmbeddedRuntime,
        Self::Process,
        Self::WebAssembly,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::NativeAbi => "native-abi",
            Self::ManagedRuntime => "managed-runtime",
            Self::EmbeddedRuntime => "embedded-runtime",
            Self::Process => "process",
            Self::WebAssembly => "wasm",
        }
    }

    pub fn is_in_process(self) -> bool {
        matches!(
            self,
            Self::NativeAbi
                | Self::ManagedRuntime
                | Self::EmbeddedRuntime
                | Self::WebAssembly
        )
    }
}

impl fmt::Display for IntegrationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

// -----------------------------------------------------------------------------
// Foreign languages
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ForeignLanguage {
    C,
    Cpp,
    Rust,
    Zig,
    Go,
    Swift,
    Java,
    Kotlin,
    CSharp,
    Python,
    Other,
}

impl ForeignLanguage {
    pub fn name(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Rust => "rust",
            Self::Zig => "zig",
            Self::Go => "go",
            Self::Swift => "swift",
            Self::Java => "java",
            Self::Kotlin => "kotlin",
            Self::CSharp => "csharp",
            Self::Python => "python",
            Self::Other => "other",
        }
    }
}

// -----------------------------------------------------------------------------
// Artifacts
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtifactKind {
    StaticLibrary,
    SharedLibrary,
    Object,
    Executable,
    WasmModule,
    ForeignPackage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Linkage {
    Static,
    Dynamic,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactMetadata {
    pub kind: ArtifactKind,
    pub target: Option<String>,
    pub architecture: Option<String>,
    pub format: Option<String>,
    pub linkage: Linkage,
}

impl ArtifactMetadata {
    pub fn new(kind: ArtifactKind) -> Self {
        let linkage = match kind {
            ArtifactKind::StaticLibrary => Linkage::Static,
            ArtifactKind::SharedLibrary => Linkage::Dynamic,
            _ => Linkage::None,
        };

        Self {
            kind,
            target: None,
            architecture: None,
            format: None,
            linkage,
        }
    }
}

// -----------------------------------------------------------------------------
// Foreign source
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignSource {
    pub language: ForeignLanguage,
    pub path: PathBuf,
}

impl ForeignSource {
    pub fn new(language: ForeignLanguage, path: impl Into<PathBuf>) -> Self {
        Self {
            language,
            path: path.into(),
        }
    }
}

// -----------------------------------------------------------------------------
// ABI description
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallingConvention {
    C,
    System,
    Stdcall,
    Fastcall,
    Thiscall,
    Platform,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbiDescriptor {
    pub name: String,
    pub calling_convention: CallingConvention,
    pub target: Option<String>,
    pub symbol_prefix: Option<String>,
    pub symbol_suffix: Option<String>,
    pub requires_symbol_export: bool,
}

impl AbiDescriptor {
    pub fn c() -> Self {
        Self {
            name: "C".into(),
            calling_convention: CallingConvention::C,
            target: None,
            symbol_prefix: None,
            symbol_suffix: None,
            requires_symbol_export: false,
        }
    }

    pub fn validate(&self) -> Result<(), InteropError> {
        if self.name.trim().is_empty() {
            return Err(InteropError::Invalid(
                "ABI name cannot be empty".into(),
            ));
        }

        Ok(())
    }
}

// -----------------------------------------------------------------------------
// Foreign type and ownership descriptions
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ownership {
    /// The caller retains responsibility for the value.
    Borrowed,

    /// Ownership is transferred to the receiving side.
    Owned,

    /// The receiving side writes a value into caller-provided storage.
    OutParameter,

    /// The value is shared and has an explicitly defined lifetime policy.
    Shared,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForeignType {
    Void,
    Bool,
    SignedInteger { bits: u16 },
    UnsignedInteger { bits: u16 },
    Float { bits: u16 },
    Utf8String,
    ByteBuffer,
    Opaque,
    Pointer(Box<ForeignType>),
    Array(Box<ForeignType>),
    Named(String),
}

impl ForeignType {
    pub fn validate(&self) -> Result<(), InteropError> {
        match self {
            Self::SignedInteger { bits }
            | Self::UnsignedInteger { bits }
            | Self::Float { bits } => {
                if *bits == 0 {
                    return Err(InteropError::Invalid(
                        "foreign numeric type cannot have zero bits".into(),
                    ));
                }
            }

            Self::Pointer(inner) | Self::Array(inner) => {
                inner.validate()?;
            }

            Self::Named(name) if name.trim().is_empty() => {
                return Err(InteropError::Invalid(
                    "named foreign type cannot have an empty name".into(),
                ));
            }

            _ => {}
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterSpec {
    pub name: String,
    pub foreign_type: ForeignType,
    pub ownership: Ownership,
}

impl ParameterSpec {
    pub fn new(
        name: impl Into<String>,
        foreign_type: ForeignType,
        ownership: Ownership,
    ) -> Self {
        Self {
            name: name.into(),
            foreign_type,
            ownership,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionBinding {
    pub foreign_name: String,
    pub csquared_name: Option<String>,
    pub parameters: Vec<ParameterSpec>,
    pub return_type: ForeignType,
    pub return_ownership: Ownership,
    pub abi: AbiDescriptor,
}

impl FunctionBinding {
    pub fn new(
        foreign_name: impl Into<String>,
        return_type: ForeignType,
    ) -> Self {
        Self {
            foreign_name: foreign_name.into(),
            csquared_name: None,
            parameters: Vec::new(),
            return_type,
            return_ownership: Ownership::Borrowed,
            abi: AbiDescriptor::c(),
        }
    }

    pub fn validate(&self) -> Result<(), InteropError> {
        if self.foreign_name.trim().is_empty() {
            return Err(InteropError::Invalid(
                "foreign function name cannot be empty".into(),
            ));
        }

        if self
            .csquared_name
            .as_ref()
            .is_some_and(|name| name.trim().is_empty())
        {
            return Err(InteropError::Invalid(
                "Csquared function name cannot be empty".into(),
            ));
        }

        self.abi.validate()?;
        self.return_type.validate()?;

        for parameter in &self.parameters {
            if parameter.name.trim().is_empty() {
                return Err(InteropError::Invalid(
                    "function parameter name cannot be empty".into(),
                ));
            }

            parameter.foreign_type.validate()?;
        }

        Ok(())
    }
}

// -----------------------------------------------------------------------------
// Runtime requirements
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeKind {
    None,
    Jvm,
    DotNet,
    Python,
    Lua,
    Wasm,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRequirement {
    pub kind: RuntimeKind,
    pub minimum_version: Option<String>,
    pub maximum_version: Option<String>,
    pub required: bool,
    pub runtime_name: Option<String>,
}

impl RuntimeRequirement {
    pub fn new(kind: RuntimeKind) -> Self {
        Self {
            kind,
            minimum_version: None,
            maximum_version: None,
            required: true,
            runtime_name: None,
        }
    }
}

// -----------------------------------------------------------------------------
// Integration capabilities
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InteropCapability {
    CompileSource,
    LinkStaticLibrary,
    LinkSharedLibrary,
    LoadDynamicLibrary,
    CallForeignFunction,
    ExchangeData,
    ManageForeignOwnership,
    EmbedRuntime,
    LaunchProcess,
    CommunicateWithProcess,
    LoadWasmModule,
    DebugForeignCode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationProfile {
    pub kind: IntegrationKind,
    pub capabilities: Vec<InteropCapability>,
    pub abi: Option<AbiDescriptor>,
    pub runtimes: Vec<RuntimeRequirement>,
}

impl IntegrationProfile {
    pub fn new(kind: IntegrationKind) -> Self {
        Self {
            kind,
            capabilities: Vec::new(),
            abi: None,
            runtimes: Vec::new(),
        }
    }

    pub fn supports(&self, capability: InteropCapability) -> bool {
        self.capabilities.contains(&capability)
    }
}

// -----------------------------------------------------------------------------
// Build requirements
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InteropRequirements {
    pub target: Option<String>,
    pub sysroot: Option<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub library_dirs: Vec<PathBuf>,
    pub libraries: Vec<String>,
    pub defines: Vec<String>,
    pub extra_args: Vec<String>,
}

impl InteropRequirements {
    pub fn for_target(target: impl Into<String>) -> Self {
        Self {
            target: Some(target.into()),
            ..Self::default()
        }
    }
}

// -----------------------------------------------------------------------------
// Interop specification
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteropSpec {
    pub name: String,
    pub kind: IntegrationKind,
    pub sources: Vec<ForeignSource>,
    pub artifacts: Vec<ArtifactKind>,
    pub requirements: InteropRequirements,
}

impl InteropSpec {
    pub fn new(name: impl Into<String>, kind: IntegrationKind) -> Self {
        Self {
            name: name.into(),
            kind,
            sources: Vec::new(),
            artifacts: Vec::new(),
            requirements: InteropRequirements::default(),
        }
    }

    pub fn validate(&self) -> Result<(), InteropError> {
        if self.name.trim().is_empty() {
            return Err(InteropError::Invalid(
                "integration name cannot be empty".into(),
            ));
        }

        if self.kind == IntegrationKind::Process {
            if self.sources.len() != 1 {
                return Err(InteropError::Invalid(
                    "process integrations must contain exactly one executable source"
                        .into(),
                ));
            }

            if self
                .artifacts
                .iter()
                .any(|artifact| *artifact != ArtifactKind::Executable)
            {
                return Err(InteropError::Invalid(
                    "process integrations may only declare executable artifacts"
                        .into(),
                ));
            }
        } else if self.sources.is_empty() {
            return Err(InteropError::Invalid(format!(
                "integration '{}' has no foreign sources",
                self.name
            )));
        }

        Ok(())
    }
}

// -----------------------------------------------------------------------------
// Errors
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteropError {
    Invalid(String),
}

impl fmt::Display for InteropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for InteropError {}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_bootstrap_levels_are_stable() {
        assert_eq!(IntegrationKind::ALL.len(), 5);
        assert_eq!(IntegrationKind::NativeAbi.name(), "native-abi");
        assert_eq!(IntegrationKind::WebAssembly.name(), "wasm");
    }

    #[test]
    fn c_native_abi_spec_validates() {
        let mut spec =
            InteropSpec::new("physics", IntegrationKind::NativeAbi);

        spec.sources.push(ForeignSource::new(
            ForeignLanguage::C,
            "foreign/physics.c",
        ));

        spec.artifacts.push(ArtifactKind::StaticLibrary);

        assert!(spec.validate().is_ok());
    }

    #[test]
    fn empty_non_process_spec_is_rejected() {
        let spec =
            InteropSpec::new("broken", IntegrationKind::NativeAbi);

        assert!(spec.validate().is_err());
    }

    #[test]
    fn process_requires_exactly_one_source() {
        let spec = InteropSpec::new("worker", IntegrationKind::Process);
        assert!(spec.validate().is_err());
    }

    #[test]
    fn function_binding_validates() {
        let mut binding =
            FunctionBinding::new("calculate", ForeignType::SignedInteger {
                bits: 32,
            });

        binding.parameters.push(ParameterSpec::new(
            "value",
            ForeignType::SignedInteger { bits: 32 },
            Ownership::Borrowed,
        ));

        assert!(binding.validate().is_ok());
    }

    #[test]
    fn empty_abi_name_is_rejected() {
        let abi = AbiDescriptor {
            name: String::new(),
            calling_convention: CallingConvention::C,
            target: None,
            symbol_prefix: None,
            symbol_suffix: None,
            requires_symbol_export: false,
        };

        assert!(abi.validate().is_err());
    }
}
