//! Contract for Fusion's native first-class callable ABI.
//!
//! This module describes the compiler/runtime contract. It deliberately does
//! not expose a Rust `repr(C)` callable value: LLVM owns the concrete runtime
//! representation and foreign ABIs are reached through adapters.

/// Canonical LLVM aggregate used for a native Fusion callable value.
pub const LLVM_NATIVE_CALLABLE_TYPE: &str = "%FusionCallable";
/// LLVM declaration for the canonical callable pair: entry pointer, environment pointer.
pub const LLVM_NATIVE_CALLABLE_DECLARATION: &str = "%FusionCallable = type { ptr, ptr }";
/// Every Fusion-callable entry receives this hidden pointer before source arguments.
pub const HIDDEN_ENVIRONMENT_PARAMETER_INDEX: usize = 0;
/// Source argument zero follows the hidden environment parameter.
pub const FIRST_SOURCE_PARAMETER_INDEX: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCallableKind {
    OrdinaryFusionFunction,
    FusionClosure,
    BuiltinAdapter,
    ForeignCAdapter,
    SpecializedGenericFunction,
}

/// Lifetime policy for native closure environments in the current backend.
///
/// The backend's heap is a program-lifetime arena: environments remain valid
/// after the creating function returns and are reclaimed by the single heap
/// cleanup pass at application exit. This is intentionally conservative until
/// callable retain/release and lexical destruction are implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeEnvironmentOwnership {
    /// Reference counts are maintained, while physical reclamation remains
    /// deferred to the program arena until lexical drop insertion is complete.
    ReferenceCountedProgramHeapArena,
}

impl NativeEnvironmentOwnership {
    pub const fn survives_scope_exit(self) -> bool {
        matches!(self, Self::ReferenceCountedProgramHeapArena)
    }

    pub const fn reclaimed_at_program_exit(self) -> bool {
        matches!(self, Self::ReferenceCountedProgramHeapArena)
    }

    pub const fn tracks_references(self) -> bool {
        matches!(self, Self::ReferenceCountedProgramHeapArena)
    }
}

pub const NATIVE_CLOSURE_ENVIRONMENT_OWNERSHIP: NativeEnvironmentOwnership =
    NativeEnvironmentOwnership::ReferenceCountedProgramHeapArena;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvironmentRequirement {
    /// Entry must receive a null environment pointer.
    Null,
    /// Entry may receive null, or a valid environment when captures are needed.
    Optional,
    /// Entry requires a live environment for its entire invocation.
    Required,
}

impl NativeCallableKind {
    pub const fn environment_requirement(self) -> EnvironmentRequirement {
        match self {
            Self::OrdinaryFusionFunction
            | Self::BuiltinAdapter
            | Self::ForeignCAdapter => EnvironmentRequirement::Null,
            Self::FusionClosure => EnvironmentRequirement::Required,
            // A specialized generic function is an adapter or specialized
            // Fusion entry; it has no environment unless it closes over state.
            Self::SpecializedGenericFunction => EnvironmentRequirement::Optional,
        }
    }

    /// Foreign C functions never use the internal Fusion callable convention
    /// directly. Their adapter owns translation to and from the foreign ABI.
    pub const fn requires_foreign_abi_adapter(self) -> bool {
        matches!(self, Self::ForeignCAdapter)
    }
}

/// Describes the source-invisible calling convention shared by native Fusion
/// functions, closures, and adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCallableAbi {
    pub hidden_environment_parameter_index: usize,
    pub first_source_parameter_index: usize,
    pub environment_parameter_type: &'static str,
    pub callable_value_type: &'static str,
}

pub const NATIVE_CALLABLE_ABI: NativeCallableAbi = NativeCallableAbi {
    hidden_environment_parameter_index: HIDDEN_ENVIRONMENT_PARAMETER_INDEX,
    first_source_parameter_index: FIRST_SOURCE_PARAMETER_INDEX,
    environment_parameter_type: "ptr",
    callable_value_type: LLVM_NATIVE_CALLABLE_TYPE,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callable_abi_places_hidden_environment_before_source_arguments() {
        assert_eq!(NATIVE_CALLABLE_ABI.hidden_environment_parameter_index, 0);
        assert_eq!(NATIVE_CALLABLE_ABI.first_source_parameter_index, 1);
        assert_eq!(NATIVE_CALLABLE_ABI.environment_parameter_type, "ptr");
    }

    #[test]
    fn callable_value_is_an_entry_environment_pair() {
        assert_eq!(
            LLVM_NATIVE_CALLABLE_DECLARATION,
            "%FusionCallable = type { ptr, ptr }"
        );
        assert_eq!(NATIVE_CALLABLE_ABI.callable_value_type, "%FusionCallable");
    }

    #[test]
    fn ordinary_functions_and_adapters_use_null_environment() {
        for kind in [
            NativeCallableKind::OrdinaryFusionFunction,
            NativeCallableKind::BuiltinAdapter,
            NativeCallableKind::ForeignCAdapter,
        ] {
            assert_eq!(kind.environment_requirement(), EnvironmentRequirement::Null);
        }
    }

    #[test]
    fn closure_environment_ownership_outlives_scopes_and_ends_at_program_exit() {
        assert!(NATIVE_CLOSURE_ENVIRONMENT_OWNERSHIP.survives_scope_exit());
        assert!(NATIVE_CLOSURE_ENVIRONMENT_OWNERSHIP.reclaimed_at_program_exit());
        assert!(NATIVE_CLOSURE_ENVIRONMENT_OWNERSHIP.tracks_references());
    }

    #[test]
    fn closures_require_a_live_environment() {
        assert_eq!(
            NativeCallableKind::FusionClosure.environment_requirement(),
            EnvironmentRequirement::Required
        );
    }

    #[test]
    fn foreign_functions_are_reached_through_an_adapter() {
        assert!(NativeCallableKind::ForeignCAdapter.requires_foreign_abi_adapter());
        assert!(!NativeCallableKind::OrdinaryFusionFunction.requires_foreign_abi_adapter());
    }
}
