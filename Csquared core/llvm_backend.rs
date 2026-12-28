use crate::ast::{
    Expression, MatchArm, Operator, Pattern, PatternKind, Program, Statement, UnaryOperator,
};
use crate::errors::FusionError;
use crate::types::{StructDefinition, Type};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as FmtWrite;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LlType {
    I64,
    I1,
    F64,
    Ptr,
    Callable,
    Void,
}

impl LlType {
    fn text(self) -> &'static str {
        match self {
            LlType::I64 => "i64",
            LlType::I1 => "i1",
            LlType::F64 => "double",
            LlType::Ptr => "ptr",
            LlType::Callable => "%FusionCallable",
            LlType::Void => "void",
        }
    }
}

#[derive(Debug, Clone)]
struct FunctionSig {
    params: Vec<LlType>,
    ret: LlType,
}

#[derive(Debug, Clone)]
struct ForeignCallSig {
    link_name: String,
    parameters: Vec<crate::foreign::ForeignAbiType>,
    return_type: crate::foreign::ForeignAbiType,
}

#[derive(Debug, Clone)]
struct LoopTargets {
    break_label: String,
    continue_label: String,
}

pub struct LLVMBackend {
    module: String,
    globals: Vec<String>,
    string_ids: HashMap<String, usize>,
    functions: HashMap<String, FunctionSig>,
    /// Foreign C declarations retain their exact ABI widths separately from
    /// Fusion's native scalar representation (i64/double/pointer).
    foreign_functions: HashMap<String, ForeignCallSig>,
    /// Compatibility symbol to authoritative HIR function declaration.
    function_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    /// HIR declaration to the backend symbol assigned during lowering.
    function_symbols_by_id: HashMap<crate::hir::HirDefinitionId, String>,
    /// Top-level function declarations keyed by their defining module and source name.
    function_identities_by_module_name:
        HashMap<(String, String), crate::hir::HirDefinitionId>,
    /// Resolved function-call source spans mapped to identity-selected LLVM symbols.
    function_call_targets: HashMap<(String, usize, usize), String>,
    /// Function-valued identifier/property occurrences mapped to authoritative declarations.
    function_value_references:
        HashMap<(String, usize, usize), crate::hir::HirResolvedFunctionReference>,
    /// Native adapter definitions already emitted for first-class function values.
    emitted_callable_adapters: HashSet<String>,
    /// Structural signatures retained for local variables initialized from
    /// resolved native function values or functions returning callable values.
    callable_signatures_by_local: HashMap<String, crate::hir::HirType>,
    /// Callable signatures returned by resolved direct calls, keyed by source occurrence.
    callable_return_signatures_by_callsite:
        HashMap<(String, usize, usize), crate::hir::HirType>,
    /// Declared callable return signatures for top-level Fusion functions.
    callable_return_signatures_by_function:
        HashMap<crate::hir::HirDefinitionId, crate::hir::HirType>,
    /// Resolved method-call source spans mapped to identity-selected LLVM symbols.
    method_call_targets: HashMap<(String, usize, usize), String>,
    method_call_return_types: HashMap<(String, usize, usize), crate::hir::HirDefinitionId>,
    /// Nominal return identities for resolved free-function calls.
    function_call_return_types: HashMap<(String, usize, usize), crate::hir::HirDefinitionId>,
    /// Module context follows flattened program statement ranges, preventing
    /// identical source offsets in different modules from colliding.
    current_module: Option<String>,
    /// Backend-oriented HIR bodies available for incremental direct emission.
    hir_bodies: Vec<crate::hir::HirBody>,
    /// Compatibility layouts for standalone programs without project metadata.
    structs: HashMap<String, StructDefinition>,
    /// Project struct layouts keyed by stable declaration identity.
    struct_layouts_by_id: HashMap<crate::hir::HirDefinitionId, StructDefinition>,
    /// Enum payload layouts keyed by stable variant declaration identity.
    enum_payloads_by_id: HashMap<crate::hir::HirDefinitionId, Vec<Type>>,
    /// Concrete LLVM named-type declarations assigned from stable HIR identities.
    llvm_type_names_by_id: HashMap<crate::hir::HirDefinitionId, String>,
    /// LLVM payload-record names keyed by stable enum-variant identity.
    enum_variant_layout_names_by_id: HashMap<crate::hir::HirDefinitionId, String>,
    /// Source field declaration identity to zero-based LLVM struct field index.
    struct_field_indices_by_id: HashMap<crate::hir::HirDefinitionId, usize>,
    /// Structural callable signatures declared by nominal struct fields.
    callable_signatures_by_field: HashMap<crate::hir::HirDefinitionId, crate::hir::HirType>,
    /// Structural callable signatures declared by enum variant payload positions.
    callable_signatures_by_variant_payload:
        HashMap<(crate::hir::HirDefinitionId, usize), crate::hir::HirType>,
    /// Source enum-variant identity to its stable declaration-order discriminant.
    enum_variant_discriminants_by_id: HashMap<crate::hir::HirDefinitionId, u32>,
    /// Stable source declaration identities retained beside lowered LLVM symbols.
    type_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    /// HIR identities for impl methods, keyed by lowered receiver symbol/name.
    method_definition_ids: HashMap<(String, String), crate::hir::HirDefinitionId>,
    trait_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    constant_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    /// Module constants lowered to package-owned LLVM globals.
    global_constants: HashMap<String, (LlType, String)>,
    unsupported_global_constants: HashSet<String>,
    /// `static mut` declarations; the native backend does not lower mutable globals yet.
    static_mut_globals: HashSet<String>,
    struct_field_definition_ids: HashMap<(String, String), crate::hir::HirDefinitionId>,
    enum_variant_definition_ids: HashMap<(String, String), crate::hir::HirDefinitionId>,
    tuple_types: HashMap<String, Vec<Type>>,
    array_types: HashMap<String, Type>,
    next_temp: u32,
    next_block: u32,
    next_tuple_drop: u64,
    /// Nominal-aggregate HIR locals of the body being emitted directly. Array and
    /// tuple literals consult this to decide which `Identifier` elements hold a
    /// refcounted aggregate that the container must retain and later release.
    hir_aggregate_locals: HashSet<crate::hir::HirLocalId>,
    locals: HashMap<String, (LlType, String)>,
    /// Fixed-width integer annotations retained while values use the i64 native carrier.
    integer_types_by_local: HashMap<String, String>,
    current_ret_integer_type: Option<String>,
    /// AST-emitted callable locals that own a reference and must be released
    /// when reassigned or when the function exits. HIR emission tracks this
    /// separately with per-local ownership flags.
    ast_owned_callable_locals: HashSet<String>,
    /// Nominal HIR identities carried by local pointer values.
    nominal_types_by_local: HashMap<String, crate::hir::HirDefinitionId>,
    /// Innermost loop first; break and continue always target the nearest loop.
    loop_targets: Vec<LoopTargets>,
    current_ret: LlType,
    current_is_main: bool,
    /// Whether emitted IR targets the BDWGC-backed memory runtime (collector allocation and
    /// finalizers) rather than the system allocator. Defaults from `FUSION_GC_BACKEND`; tests
    /// and embedders can choose explicitly with `with_bdwgc` instead of mutating the process
    /// environment.
    use_bdwgc: bool,
}

/// Replace one LLVM function body with an empty `void` body. The signature
/// must be the exact text before the opening brace. Returns the original IR
/// unchanged when the function is absent (small runtime fixtures may omit it).
fn replace_llvm_void_function_with_noop(ir: &str, signature: &str) -> String {
    let marker = format!("{} {{", signature);
    let Some(start) = ir.find(&marker) else {
        return ir.to_string();
    };
    let body_start = start + marker.len();
    let Some(body_end_relative) = ir[body_start..].find("\n}") else {
        return ir.to_string();
    };
    let body_end = body_start + body_end_relative;

    format!(
        "{}{}\nentry:\n  ret void\n}}{}",
        &ir[..start],
        marker,
        &ir[body_end + 2..],
    )
}

fn configure_native_heap_runtime(runtime_ir: &str, use_bdwgc: bool) -> String {
    if !use_bdwgc {
        // Finalizer registration is a BDWGC-only operation. The shared runtime
        // template contains these calls so the BDWGC transformation can retain
        // them, but the system allocator must not emit references to either the
        // adapter function or its collector callback.
        return runtime_ir
            .replace(
                "  call void @fusion_mem_register_finalizer(ptr %allocation, ptr @fusion_heap_gc_finalizer)\n",
                "",
            )
            .replace(
                "  call void @fusion_mem_register_finalizer(ptr %header, ptr @fusion_heap_gc_finalizer)\n",
                "",
            )
            .replace(
                "  call void @fusion_mem_register_finalizer(ptr %raw, ptr @fusion_tuple_gc_finalizer)\n",
                "",
            );
    }

    // All native heap objects, including tuple/array backing storage, are
    // collector-managed in BDWGC mode. Scanned container slots preserve
    // references to their elements, so neither heap nor tuple arena roots are
    // needed. Tuple destructors run from the collector finalizer.
    let configured = runtime_ir
        .replace("@fusion_heap_head = global ptr null\n", "")
        .replace("@fusion_tuple_head = global ptr null\n", "")
        .replace(
            "  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1\n  %old_head = load ptr, ptr @fusion_heap_head\n  %old_int = ptrtoint ptr %old_head to i64\n  store i64 %old_int, ptr %next_slot, align 8\n  store ptr %raw, ptr @fusion_heap_head\n",
            "",
        )
        .replace(
            "  %raw = call ptr @malloc(i64 %total)",
            "  %raw = call ptr @fusion_mem_alloc(i64 %total)",
        )
        // Tuple/array backing storage is scanned as well: its slots can hold
        // pointer values, including pointer-to-integer encoded references.
        .replace(
            "  %raw = call ptr @malloc(i64 %bytes)",
            "  %raw = call ptr @fusion_mem_alloc(i64 %bytes)",
        )
        .replace(
            "  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1\n  %old_head = load ptr, ptr @fusion_tuple_head\n  %old_int = ptrtoint ptr %old_head to i64\n  store i64 %old_int, ptr %next_slot, align 8\n  store ptr %raw, ptr @fusion_tuple_head\n",
            "",
        )
        .replace(
            "  %raw = call ptr @fusion_mem_alloc(i64 %bytes)\n  %count_slot = getelementptr",
            "  %raw = call ptr @fusion_mem_alloc(i64 %bytes)\n  call void @fusion_mem_register_finalizer(ptr %raw, ptr @fusion_tuple_gc_finalizer)\n  %count_slot = getelementptr",
        )
        // The system backend still frees tuple allocations during cleanup;
        // BDWGC cleanup is replaced below because finalizers own destruction.
                .replace(
            "  call void @free(ptr %raw)",
            "  call void @fusion_mem_free(ptr %raw)",
        );
        
    let gc_finalizer = r#"; BDWGC callback for aggregate and closure allocations.
; The collector passes the allocation base. fusion_heap_alloc reserves the first
; 16 bytes as a stable prefix, followed by the logical refcount/destructor header.
define void @fusion_heap_gc_finalizer(ptr %base, ptr %client_data) {
entry:
  %header = getelementptr inbounds i8, ptr %base, i64 16
  %destructor_slot = getelementptr inbounds i8, ptr %header, i64 8
  ; Claim the destructor exactly once. Explicit refcount release uses the same
  ; atomic exchange before invoking it.
  %destructor = atomicrmw xchg ptr %destructor_slot, ptr null acq_rel
  %has_destructor = icmp ne ptr %destructor, null
  br i1 %has_destructor, label %run_destructor, label %exit
run_destructor:
  %payload = getelementptr inbounds i8, ptr %header, i64 16
  call void %destructor(ptr %payload)
  br label %exit
exit:
  ret void
}"#;
    let tuple_gc_finalizer = r#"; BDWGC callback for tuple/array backing allocations.
; Layout: [count @ +0][legacy link @ +8][destructor @ +16][slots @ +24].
define void @fusion_tuple_gc_finalizer(ptr %base, ptr %client_data) {
entry:
  %destructor_slot = getelementptr inbounds i8, ptr %base, i64 16
  ; Claim the container destructor exactly once.
  %destructor = atomicrmw xchg ptr %destructor_slot, ptr null acq_rel
  %has_destructor = icmp ne ptr %destructor, null
  br i1 %has_destructor, label %run_destructor, label %exit
run_destructor:
  %data = getelementptr inbounds i8, ptr %base, i64 24
  call void %destructor(ptr %data)
  br label %exit
exit:
  ret void
}"#;
    let configured = format!("{}\n{}\n{}", configured, gc_finalizer, tuple_gc_finalizer);
    let gc_arena_cleanup = r#"define void @fusion_heap_cleanup() {
entry:
  ; Aggregate and closure allocations are no longer rooted by a program-wide
  ; linked list. BDWGC reclaims them when no scanned root/reference remains.
  ret void
}"#;
    // Replace the cleanup function by its boundaries rather than matching its
    // entire body. This keeps the transformation robust to harmless changes
    // in the system-backend cleanup implementation.
    let Some(cleanup_start) = configured.find("define void @fusion_heap_cleanup() {") else {
        return configured;
    };
    let Some(cleanup_end_relative) = configured[cleanup_start..].find("\n}") else {
        return configured;
    };
    let cleanup_end = cleanup_start + cleanup_end_relative + 2;
    let configured = format!(
        "{}{}{}",
        &configured[..cleanup_start],
        gc_arena_cleanup,
        &configured[cleanup_end..],
    );
    let tuple_cleanup_start = match configured.find("define void @fusion_tuple_cleanup() {") {
        Some(start) => start,
        None => return configured,
    };
    let tuple_cleanup_end_relative = match configured[tuple_cleanup_start..].find("\n}") {
        Some(end) => end,
        None => return configured,
    };
    let tuple_cleanup_end = tuple_cleanup_start + tuple_cleanup_end_relative + 2;
    let gc_tuple_cleanup = r#"define void @fusion_tuple_cleanup() {
entry:
  ; Tuple/array storage and its destructor are owned by BDWGC finalization.
  ret void
}"#;
    let mut result = format!(
    "{}{}{}",
    &configured[..tuple_cleanup_start],
    gc_tuple_cleanup,
    &configured[tuple_cleanup_end..],
);

// BDWGC manages object lifetime through reachability, not reference counts.
// Destructors are invoked by the GC finalizers.
for signature in [
    "define void @fusion_closure_env_retain(ptr %environment)",
    "define void @fusion_closure_env_release(ptr %environment)",
    "define void @fusion_callable_retain(%FusionCallable %callable)",
    "define void @fusion_callable_release(%FusionCallable %callable)",
    "define void @fusion_aggregate_retain(ptr %aggregate)",
    "define void @fusion_aggregate_release(ptr %aggregate)",
] {
    result = replace_llvm_void_function_with_noop(&result, signature);
}

assert!(
    !result.contains("@fusion_tuple_head"),
    "BDWGC transformation left the tuple root list in place"
);
assert!(
    result.contains(
        "call void @fusion_mem_register_finalizer(ptr %raw, ptr @fusion_tuple_gc_finalizer)"
    ),
    "BDWGC transformation did not register the tuple finalizer"
);

result
}

impl LLVMBackend {
    /// Selects the BDWGC-backed memory runtime (`true`) or the system allocator (`false`),
    /// overriding the `FUSION_GC_BACKEND` default read by `new`.
    pub fn with_bdwgc(mut self, enabled: bool) -> Self {
        self.use_bdwgc = enabled;
        self
    }

    pub fn new() -> Self {
        Self {
            module: String::new(),
            globals: Vec::new(),
            string_ids: HashMap::new(),
            functions: HashMap::new(),
            foreign_functions: HashMap::new(),
            function_definition_ids: HashMap::new(),
            function_symbols_by_id: HashMap::new(),
            function_identities_by_module_name: HashMap::new(),
            function_call_targets: HashMap::new(),
            function_value_references: HashMap::new(),
            emitted_callable_adapters: HashSet::new(),
            callable_signatures_by_local: HashMap::new(),
            callable_return_signatures_by_callsite: HashMap::new(),
            callable_return_signatures_by_function: HashMap::new(),
            method_call_targets: HashMap::new(),
            method_call_return_types: HashMap::new(),
            function_call_return_types: HashMap::new(),
            current_module: None,
            hir_bodies: Vec::new(),
            structs: HashMap::new(),
            struct_layouts_by_id: HashMap::new(),
            enum_payloads_by_id: HashMap::new(),
            llvm_type_names_by_id: HashMap::new(),
            enum_variant_layout_names_by_id: HashMap::new(),
            struct_field_indices_by_id: HashMap::new(),
            callable_signatures_by_field: HashMap::new(),
            callable_signatures_by_variant_payload: HashMap::new(),
            enum_variant_discriminants_by_id: HashMap::new(),
            type_definition_ids: HashMap::new(),
            method_definition_ids: HashMap::new(),
            trait_definition_ids: HashMap::new(),
            constant_definition_ids: HashMap::new(),
            global_constants: HashMap::new(),
            unsupported_global_constants: HashSet::new(),
            use_bdwgc: std::env::var("FUSION_GC_BACKEND")
                .map(|value| value.eq_ignore_ascii_case("bdwgc"))
                .unwrap_or(false),
            static_mut_globals: HashSet::new(),
            struct_field_definition_ids: HashMap::new(),
            enum_variant_definition_ids: HashMap::new(),
            tuple_types: HashMap::new(),
            array_types: HashMap::new(),
            next_temp: 0,
            next_block: 0,
            next_tuple_drop: 0,
            hir_aggregate_locals: HashSet::new(),
            locals: HashMap::new(),
            integer_types_by_local: HashMap::new(),
            current_ret_integer_type: None,
            ast_owned_callable_locals: HashSet::new(),
            nominal_types_by_local: HashMap::new(),
            loop_targets: Vec::new(),
            current_ret: LlType::Void,
            current_is_main: false,
        }
    }

    /// Register the backend symbol for a top-level HIR function. Calls use this
    /// identity map to select their LLVM target; source spellings are not used
    /// as declaration identity once this registration is present.
    pub fn register_hir_function_symbol(
        &mut self,
        identity: crate::hir::HirDefinitionId,
        backend_symbol: impl Into<String>,
    ) {
        let backend_symbol = backend_symbol.into();
        self.function_definition_ids
            .insert(backend_symbol.clone(), identity.clone());
        self.function_symbols_by_id.insert(identity, backend_symbol);
    }

    /// Register top-level functions from a lowered project. Impl-method symbols
    /// are registered separately once their backend ABI names are assigned.
    pub fn register_hir_project_functions(&mut self, project: &crate::hir::HirProject) {
        self.callable_signatures_by_field.clear();
        self.callable_signatures_by_variant_payload.clear();
        for module in &project.modules {
            for statement in &module.statements {
                match statement {
                    crate::hir::HirStatement::Function(function) => {
                        if let Some(identity) = &function.identity {
                            // HIR's compatibility name may already be module-mangled.
                            // Always derive the canonical backend symbol from the original
                            // declaration identity to avoid mangling that encoded name twice.
                            let symbol = hir_function_backend_symbol(identity);
                            self.function_identities_by_module_name.insert(
                                (module.name.clone(), function.name.clone()),
                                identity.clone(),
                            );
                            self.register_hir_function_symbol(identity.clone(), symbol);
                        }
                    }
                    crate::hir::HirStatement::Impl { methods, .. } => {
                        for method in methods {
                            if let Some(identity) = &method.identity {
                                let symbol = hir_method_backend_symbol(identity);
                                self.register_hir_function_symbol(identity.clone(), symbol);
                            }
                        }
                    }
                    crate::hir::HirStatement::Struct { fields, .. } => {
                        for field in fields {
                            let Some(identity) = field.identity.as_ref() else {
                                continue;
                            };
                            if let Some(signature) = hir_callable_type_from_type_expr(
                                &field.type_name.expression,
                            ) {
                                self.callable_signatures_by_field
                                    .insert(identity.clone(), signature);
                            }
                        }
                    }
                    crate::hir::HirStatement::Enum { variants, .. } => {
                        for variant in variants {
                            let Some(identity) = variant.identity.as_ref() else {
                                continue;
                            };
                            for (index, field) in variant.fields.iter().enumerate() {
                                if let Some(signature) = hir_callable_type_from_type_expr(
                                    &field.expression,
                                ) {
                                    self.callable_signatures_by_variant_payload
                                        .insert((identity.clone(), index), signature);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Bind a compatibility call-site spelling to a resolved HIR declaration
    /// and its final backend symbol. This is the bridge used while the AST
    /// expression walker is being replaced by direct HIR call emission.
    pub fn register_hir_call_target(
        &mut self,
        identity: crate::hir::HirDefinitionId,
        compatibility_symbol: impl Into<String>,
        backend_symbol: impl Into<String>,
    ) {
        let compatibility_symbol = compatibility_symbol.into();
        let backend_symbol = backend_symbol.into();
        self.function_definition_ids
            .insert(compatibility_symbol, identity.clone());
        self.function_symbols_by_id.insert(identity, backend_symbol);
    }

    pub fn function_symbol_for_id(&self, identity: &crate::hir::HirDefinitionId) -> Option<&str> {
        self.function_symbols_by_id
            .get(identity)
            .map(String::as_str)
    }

    fn resolved_backend_function_symbol(&self, compatibility_symbol: &str) -> String {
        self.function_definition_ids
            .get(compatibility_symbol)
            .and_then(|identity| self.function_symbols_by_id.get(identity))
            .cloned()
            .unwrap_or_else(|| compatibility_symbol.to_string())
    }

    /// Returns the stable HIR identity for a lowered nominal type symbol.
    pub fn type_definition_id(&self, backend_symbol: &str) -> Option<&crate::hir::HirDefinitionId> {
        self.type_definition_ids.get(backend_symbol)
    }

    /// Returns a project's struct layout by declaration identity. Project code
    /// should use this API instead of looking up a nominal layout by source name.
    pub fn struct_layout_by_id(
        &self,
        identity: &crate::hir::HirDefinitionId,
    ) -> Option<&StructDefinition> {
        self.struct_layouts_by_id.get(identity)
    }

    /// Returns an enum variant's payload types by stable variant identity.
    pub fn enum_payload_layout_by_id(
        &self,
        identity: &crate::hir::HirDefinitionId,
    ) -> Option<&[Type]> {
        self.enum_payloads_by_id.get(identity).map(Vec::as_slice)
    }

    /// Returns the emitted LLVM named type associated with a nominal HIR type.
    pub fn llvm_type_name_by_id(&self, identity: &crate::hir::HirDefinitionId) -> Option<&str> {
        self.llvm_type_names_by_id.get(identity).map(String::as_str)
    }

    /// Returns the emitted LLVM payload record type for an enum variant.
    pub fn enum_variant_layout_name_by_id(
        &self,
        identity: &crate::hir::HirDefinitionId,
    ) -> Option<&str> {
        self.enum_variant_layout_names_by_id
            .get(identity)
            .map(String::as_str)
    }

    /// Returns the zero-based field slot for a stable struct-field identity.
    pub fn struct_field_index_by_id(
        &self,
        identity: &crate::hir::HirDefinitionId,
    ) -> Option<usize> {
        self.struct_field_indices_by_id.get(identity).copied()
    }

    /// Returns the declaration-order tag value for a stable enum-variant identity.
    pub fn enum_variant_discriminant_by_id(
        &self,
        identity: &crate::hir::HirDefinitionId,
    ) -> Option<u32> {
        self.enum_variant_discriminants_by_id.get(identity).copied()
    }

    /// Resolve a compatibility-AST type symbol through its HIR identity to the
    /// concrete LLVM named type. This is the intended bridge for instruction lowering.
    pub fn llvm_type_name_for_symbol(&self, backend_symbol: &str) -> Option<&str> {
        let identity = self.type_definition_ids.get(backend_symbol)?;
        self.llvm_type_name_by_id(identity)
    }

    fn nominal_identity_for_type_name(&self, name: &str) -> Option<crate::hir::HirDefinitionId> {
        self.type_definition_ids.get(name).cloned()
    }

    fn nominal_identity_for_expression(
        &self,
        expression: &Expression,
    ) -> Option<crate::hir::HirDefinitionId> {
        match expression {
            Expression::StructConstructor { name, .. } => self.nominal_identity_for_type_name(name),
            Expression::EnumConstructor { enum_name, .. } => {
                self.nominal_identity_for_type_name(enum_name)
            }
            Expression::Identifier { name, .. } => self.nominal_types_by_local.get(name).cloned(),
            Expression::Closure { .. } => None,
            Expression::Call { span, .. } => self
                .function_call_return_types
                .get(&(
                    self.current_module.clone().unwrap_or_default(),
                    span.start,
                    span.end,
                ))
                .cloned(),
            Expression::MethodCall { span, .. } => self
                .method_call_return_types
                .get(&(
                    self.current_module.clone().unwrap_or_default(),
                    span.start,
                    span.end,
                ))
                .cloned(),
            Expression::Property { object, name, .. } => {
                let owner = self.nominal_identity_for_expression(object)?;
                let (_, field_type) = self.struct_field_by_owner_and_name(&owner, name)?;
                match field_type {
                    Type::Struct(type_name) | Type::Enum(type_name) => {
                        self.nominal_identity_for_type_name(&type_name)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn struct_field_by_owner_and_name(
        &self,
        owner: &crate::hir::HirDefinitionId,
        field_name: &str,
    ) -> Option<(crate::hir::HirDefinitionId, Type)> {
        for ((owner_symbol, candidate), field_id) in &self.struct_field_definition_ids {
            if candidate != field_name || self.type_definition_ids.get(owner_symbol) != Some(owner)
            {
                continue;
            }
            let index = self.struct_field_index_by_id(field_id)?;
            let field_type = self
                .struct_layouts_by_id
                .get(owner)?
                .fields
                .get(index)?
                .1
                .clone();
            return Some((field_id.clone(), field_type));
        }
        None
    }

    fn callable_signature_for_struct_field(
        &self,
        object: &Expression,
        field_name: &str,
    ) -> Option<crate::hir::HirType> {
        let owner = self.nominal_identity_for_expression(object)?;
        let (field_id, field_type) = self.struct_field_by_owner_and_name(&owner, field_name)?;
        if !matches!(&field_type, Type::Function(_, _)) {
            return None;
        }
        self.callable_signatures_by_field.get(&field_id).cloned().or_else(|| {
            self.hir_type_from_fusion_type(&field_type)
                .filter(|ty| matches!(ty, crate::hir::HirType::Function { .. }))
        })
    }

    fn emit_struct_field_address(
        &mut self,
        object: &Expression,
        field_name: &str,
        out: &mut String,
    ) -> Result<(String, LlType, Type), FusionError> {
        let owner = self.nominal_identity_for_expression(object).ok_or_else(|| {
            self.unsupported(format!("cannot resolve HIR identity for field access '{}'; receiver must have a known nominal type", field_name))
        })?;
        let (field_id, field_type) = self
            .struct_field_by_owner_and_name(&owner, field_name)
            .ok_or_else(|| {
                self.unsupported(format!(
                    "unknown field '{}' on {}::{}",
                    field_name, owner.module, owner.name
                ))
            })?;
        let llvm_owner = self
            .llvm_type_name_by_id(&owner)
            .ok_or_else(|| {
                self.unsupported(format!(
                    "LLVM layout missing for {}::{}",
                    owner.module, owner.name
                ))
            })?
            .to_string();
        let index = self
            .struct_field_index_by_id(&field_id)
            .ok_or_else(|| self.unsupported("HIR field identity has no LLVM field index"))?;
        let object_value = self.emit_expr(object, out)?;
        let address = self.temp();
        writeln!(
            out,
            "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}",
            address, llvm_owner, object_value, index
        )
        .unwrap();
        let native_type = self.native_type_for_fusion_type(&field_type);
        Ok((address, native_type, field_type))
    }

    fn emit_heap_allocation_for_named_type(
        &mut self,
        llvm_type_name: &str,
        out: &mut String,
    ) -> String {
        self.emit_heap_allocation_for_named_type_with_destructor(llvm_type_name, "null", out)
    }

    fn emit_heap_allocation_for_named_type_with_destructor(
        &mut self,
        llvm_type_name: &str,
        destructor: &str,
        out: &mut String,
    ) -> String {
        let end = self.temp();
        writeln!(
            out,
            "  {} = getelementptr {}, ptr null, i32 1",
            end, llvm_type_name
        )
        .unwrap();
        let size = self.temp();
        writeln!(out, "  {} = ptrtoint ptr {} to i64", size, end).unwrap();
        let pointer = self.temp();
        writeln!(
            out,
            "  {} = call ptr @fusion_aggregate_alloc(i64 {}, ptr {})",
            pointer, size, destructor
        )
        .unwrap();
        pointer
    }

    fn aggregate_destructor_symbol(identity: &crate::hir::HirDefinitionId) -> String {
        let prefix = match identity.kind {
            crate::hir::HirDefinitionKind::Enum => "fusion_drop_enum",
            _ => "fusion_drop_struct",
        };
        format!(
            "{}{}",
            prefix,
            sanitize_symbol(&format!("{}_{}", identity.module, identity.name))
        )
    }

    fn emit_aggregate_retain_for_ast_copy(
        &self,
        expression: &Expression,
        field_type: &Type,
        value: &str,
        out: &mut String,
    ) {
        let is_nominal_aggregate = self.nominal_identity_for_expression(expression).is_some()
            || self.nominal_identity_for_field_type(field_type).is_some();
        if is_nominal_aggregate
            && matches!(
                expression,
                Expression::Identifier { .. }
                    | Expression::Index { .. }
                    | Expression::Property { .. }
            )
        {
            writeln!(out, "  call void @fusion_aggregate_retain(ptr {})", value).unwrap();
        }
    }

    fn nominal_identity_for_field_type(&self, ty: &Type) -> Option<crate::hir::HirDefinitionId> {
        match ty {
            Type::Struct(name) | Type::Enum(name) => self
                .type_definition_ids
                .get(name)
                .cloned()
                .or_else(|| {
                    let mut matches = self
                        .type_definition_ids
                        .values()
                        .filter(|identity| identity.name == name.as_str());
                    let first = matches.next()?.clone();
                    if matches.next().is_none() { Some(first) } else { None }
                }),
            Type::Applied(base, _) => self.nominal_identity_for_field_type(base),
            _ => None,
        }
    }

    fn emit_struct_destructor_definitions(&mut self) {
        let mut structs: Vec<_> = self
            .struct_layouts_by_id
            .iter()
            .map(|(identity, layout)| (identity.clone(), layout.clone()))
            .collect();
        structs.sort_by(|(left, _), (right, _)| left.cmp(right));

        for (identity, layout) in structs {
            let Some(llvm_name) = self.llvm_type_names_by_id.get(&identity).cloned() else {
                continue;
            };
            let symbol = Self::aggregate_destructor_symbol(&identity);
            let mut definition = String::new();
            writeln!(definition, "define void @{}(ptr %aggregate) {{", symbol).unwrap();
            writeln!(definition, "entry:").unwrap();
            for (index, (_, field_type)) in layout.fields.iter().enumerate() {
                let drop_callable = self.native_type_for_fusion_type(field_type) == LlType::Callable;
                let drop_aggregate = !drop_callable
                    && self.nominal_identity_for_field_type(field_type).is_some();
                if !drop_callable && !drop_aggregate { continue; }
                let address = format!("%field_addr_{}", index);
                let value = format!("%field_value_{}", index);
                writeln!(
                    definition,
                    "  {} = getelementptr inbounds {}, ptr %aggregate, i32 0, i32 {}",
                    address, llvm_name, index
                ).unwrap();
                if drop_callable {
                    writeln!(definition, "  {} = load %FusionCallable, ptr {}, align 8", value, address).unwrap();
                    writeln!(definition, "  call void @fusion_callable_release(%FusionCallable {})", value).unwrap();
                } else {
                    writeln!(definition, "  {} = load ptr, ptr {}, align 8", value, address).unwrap();
                    writeln!(definition, "  call void @fusion_aggregate_release(ptr {})", value).unwrap();
                }
            }
            writeln!(definition, "  ret void").unwrap();
            writeln!(definition, "}}\n").unwrap();
            self.module.push_str(&definition);
        }

        // Enum payload records are separately allocated managed objects. The enum
        // itself owns the active payload; its destructor dispatches by tag and
        // releases only the fields belonging to that active variant.
        let mut enums: Vec<_> = self
            .type_definition_ids
            .values()
            .filter(|identity| identity.kind == crate::hir::HirDefinitionKind::Enum)
            .cloned()
            .collect();
        enums.sort();
        enums.dedup();
        for identity in enums {
            let Some(enum_llvm_name) = self.llvm_type_names_by_id.get(&identity).cloned() else {
                continue;
            };
            let mut expected_scope = identity.scope.clone();
            expected_scope.push(identity.name.clone());
            let mut variants: Vec<_> = self.enum_variant_definition_ids.values()
                .filter(|variant| variant.module == identity.module && variant.scope == expected_scope)
                .cloned()
                .collect();
            variants.sort();
            variants.dedup();
            if variants.is_empty() { continue; }

            let symbol = Self::aggregate_destructor_symbol(&identity);
            let mut definition = String::new();
            writeln!(definition, "define void @{}(ptr %aggregate) {{", symbol).unwrap();
            writeln!(definition, "entry:").unwrap();
            writeln!(definition, "  %tag_addr = getelementptr inbounds {}, ptr %aggregate, i32 0, i32 0", enum_llvm_name).unwrap();
            writeln!(definition, "  %tag = load i32, ptr %tag_addr, align 4").unwrap();
            let cases: Vec<_> = variants.iter().filter_map(|variant| {
                self.enum_variant_discriminants_by_id.get(variant).map(|tag| (variant.clone(), *tag))
            }).collect();
            if cases.is_empty() {
                writeln!(definition, "  ret void\n}}\n").unwrap();
                self.module.push_str(&definition);
                continue;
            }
            writeln!(definition, "  switch i32 %tag, label %done [").unwrap();
            for (_variant, tag) in &cases {
                let label = format!("variant_{}", tag);
                writeln!(definition, "    i32 {}, label %{}", tag, label).unwrap();
            }
            writeln!(definition, "  ]").unwrap();

            for (variant, tag) in cases {
                let payload_types = self.enum_payloads_by_id.get(&variant).cloned().unwrap_or_default();
                let label = format!("variant_{}", tag);
                writeln!(definition, "{}:", label).unwrap();
                let payload_layout = self.enum_variant_layout_names_by_id.get(&variant).cloned();
                if !payload_types.is_empty() {
                    if let Some(payload_layout) = payload_layout {
                        writeln!(definition, "  %payload_addr_{} = getelementptr inbounds {}, ptr %aggregate, i32 0, i32 1", tag, enum_llvm_name).unwrap();
                        writeln!(definition, "  %payload_{} = load ptr, ptr %payload_addr_{}, align 8", tag, tag).unwrap();
                        for (index, field_type) in payload_types.iter().enumerate() {
                            let drop_callable = self.native_type_for_fusion_type(field_type) == LlType::Callable;
                            let drop_aggregate = !drop_callable && self.nominal_identity_for_field_type(field_type).is_some();
                            if !drop_callable && !drop_aggregate { continue; }
                            writeln!(definition, "  %payload_field_addr_{}_{} = getelementptr inbounds {}, ptr %payload_{}, i32 0, i32 {}", tag, index, payload_layout, tag, index).unwrap();
                            if drop_callable {
                                writeln!(definition, "  %payload_callable_{}_{} = load %FusionCallable, ptr %payload_field_addr_{}_{}, align 8", tag, index, tag, index).unwrap();
                                writeln!(definition, "  call void @fusion_callable_release(%FusionCallable %payload_callable_{}_{})", tag, index).unwrap();
                            } else {
                                writeln!(definition, "  %payload_aggregate_{}_{} = load ptr, ptr %payload_field_addr_{}_{}, align 8", tag, index, tag, index).unwrap();
                                writeln!(definition, "  call void @fusion_aggregate_release(ptr %payload_aggregate_{}_{})", tag, index).unwrap();
                            }
                        }
                    }
                }
                writeln!(definition, "  br label %done").unwrap();
            }
            writeln!(definition, "done:").unwrap();
            writeln!(definition, "  ret void").unwrap();
            writeln!(definition, "}}\n").unwrap();
            self.module.push_str(&definition);
        }
    }

    /// Resolve a lowered owner/field pair through its field HIR identity.
    pub fn struct_field_index_for_symbol(
        &self,
        owner_symbol: &str,
        field_name: &str,
    ) -> Option<usize> {
        let identity = self
            .struct_field_definition_ids
            .get(&(owner_symbol.to_string(), field_name.to_string()))?;
        self.struct_field_index_by_id(identity)
    }

    /// Resolve a lowered enum/variant pair through its variant HIR identity.
    pub fn enum_variant_discriminant_for_symbol(
        &self,
        enum_symbol: &str,
        variant_name: &str,
    ) -> Option<u32> {
        let identity = self
            .enum_variant_definition_ids
            .get(&(enum_symbol.to_string(), variant_name.to_string()))?;
        self.enum_variant_discriminant_by_id(identity)
    }

    /// Project-aware entry point. It builds the HIR call-resolution table,
    /// registers declaration identities, then emits the flattened compatibility
    /// program with identity-directed function targets.
    pub fn emit_project(
        mut self,
        project: &crate::module_system::Project,
    ) -> Result<String, String> {
        let hir = crate::hir_lower::HirLowerer::lower_project(project)
            .map_err(|error| format!("HIR call resolution: {}", error))?;
        self.register_hir_project_functions(&hir);
        for module in &hir.modules {
            for statement in &module.statements {
                if let crate::hir::HirStatement::Function(function) = statement {
                    if let (Some(identity), Some(annotation)) =
                        (function.identity.as_ref(), function.return_type.as_ref())
                    {
                        if let Some(signature) = hir_callable_type_from_type_expr(&annotation.expression) {
                            self.callable_return_signatures_by_function
                                .insert(identity.clone(), signature);
                        }
                    }
                }
            }
        }
        self.function_value_references = hir
            .resolved_function_references
            .iter()
            .cloned()
            .map(|reference| {
                ((reference.module.clone(), reference.span.start, reference.span.end), reference)
            })
            .collect();
        self.hir_bodies = hir.bodies.clone();
        for call in &hir.resolved_calls {
            let key = (call.module.clone(), call.span.start, call.span.end);
            let symbol = self
                .function_symbol_for_id(&call.declaration)
                .map(str::to_string);
            // The nominal return identity is useful independently of whether
            // this backend has a callable symbol for the declaration (for
            // example, while emitting a package-scoped translation unit).
            // Prefer the legacy nominal field, but retain the structural HIR
            // result as the authoritative fallback for nominal return types.
            let nominal_return = call.return_type.clone().or_else(|| {
                match &call.return_hir_type {
                    crate::hir::HirType::Nominal(identity) => Some(identity.clone()),
                    _ => None,
                }
            });
            if matches!(&call.return_hir_type, crate::hir::HirType::Function { .. }) {
                self.callable_return_signatures_by_callsite
                    .insert(key.clone(), call.return_hir_type.clone());
            }
            match call.kind {
                crate::hir::HirCallKind::Function => {
                    if let Some(symbol) = symbol {
                        self.function_call_targets.insert(key.clone(), symbol);
                    }
                    if let Some(return_type) = nominal_return {
                        self.function_call_return_types.insert(key, return_type);
                    }
                }
                crate::hir::HirCallKind::Method => {
                    if let Some(symbol) = symbol {
                        self.method_call_targets.insert(key.clone(), symbol);
                    }
                    if let Some(return_type) = nominal_return {
                        self.method_call_return_types.insert(key, return_type);
                    }
                }
            }
        }
        self.emit_program(&project.program)
            .map_err(|error| error.to_string())
    }

    pub fn emit_program(self, program: &Program) -> Result<String, FusionError> {
        self.emit_program_inner(program, true)
    }

    /// Emit a library translation unit without requiring an application `main`.
    /// Package-scoped emission uses this before selecting definitions by module identity.
    pub fn emit_library_program(self, program: &Program) -> Result<String, FusionError> {
        self.emit_program_inner(program, false)
    }

    fn emit_program_inner(
        mut self,
        program: &Program,
        require_main: bool,
    ) -> Result<String, FusionError> {
        self.collect_declarations(program)?;
        self.emit_preamble();
        self.emit_foreign_declarations()?;
        for (statement_index, stmt) in program.statements.iter().enumerate() {
            self.current_module = program
                .modules
                .iter()
                .find(|module| {
                    statement_index >= module.statement_start
                        && statement_index < module.statement_end
                })
                .map(|module| module.name.clone());
            if let Statement::Function {
                name,
                foreign_abi,
                ..
            } = stmt
            {
                if foreign_abi.is_none() {
                    let identity = self.current_module.as_ref().and_then(|module| {
                        self.function_identities_by_module_name
                            .get(&(module.clone(), name.clone()))
                            .cloned()
                    });
                    let emitted_symbol = identity
                        .as_ref()
                        .and_then(|identity| self.function_symbol_for_id(identity))
                        .unwrap_or(name)
                        .to_string();
                    self.emit_function(
                        stmt,
                        name,
                        &emitted_symbol,
                        identity.as_ref(),
                    )?;
                }
            } else if let Statement::Impl {
                type_name, methods, ..
            } = stmt
            {
                for method in methods {
                    if let Statement::Function { name, .. } = method {
                        let identity = self
                            .method_definition_ids
                            .get(&(type_name.nominal_name().unwrap_or(type_name.as_str()).to_string(), name.clone()))
                            .cloned();
                        if let Some(identity) = identity {
                            let symbol = self
                                .function_symbol_for_id(&identity)
                                .map(str::to_string)
                                .unwrap_or_else(|| hir_method_backend_symbol(&identity));
                            self.emit_function(method, &symbol, &symbol, Some(&identity))?;
                        }
                    }
                }
            } else if let Statement::Main { body, .. } = stmt {
                self.emit_main(body)?;
            }
        }
        if require_main && !self.functions.contains_key("main") {
            // Application emission requires an entry point; library emission does not.
            return Err(self.unsupported("program has no main"));
        }
        let mut out = String::new();
        out.push_str(&self.module);
        for g in &self.globals {
            out.push_str(g);
            out.push('\n');
        }
        out.push('\n');
        out.push_str("declare i32 @printf(ptr, ...)\n");
        out.push_str("declare i32 @puts(ptr)\n");
        out.push_str("declare i32 @strcmp(ptr, ptr)\n");
        out.push_str("declare ptr @malloc(i64)\n");
        out.push_str("declare void @free(ptr)\n");
        let use_bdwgc = self.use_bdwgc;
        if use_bdwgc {
            out.push_str("declare ptr @fusion_mem_alloc(i64)\n");
            out.push_str("declare void @fusion_mem_free(ptr)\n");
            out.push_str("declare void @fusion_mem_register_finalizer(ptr, ptr)\n");
        }
        out.push_str("declare void @llvm.trap()\n");
        out.push_str("declare { i64, i1 } @llvm.sadd.with.overflow.i64(i64, i64)\n");
        out.push_str("declare { i64, i1 } @llvm.ssub.with.overflow.i64(i64, i64)\n");
        out.push_str("declare { i64, i1 } @llvm.smul.with.overflow.i64(i64, i64)\n");
        let runtime_ir = r#"
@fusion_tuple_head = global ptr null
@fusion_heap_head = global ptr null

define ptr @fusion_heap_alloc(i64 %bytes) {
entry:
  %nonzero = icmp ugt i64 %bytes, 0
  %payload_bytes = select i1 %nonzero, i64 %bytes, i64 1
  %total = add i64 %payload_bytes, 16
  %raw = call ptr @malloc(i64 %total)
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %old_head = load ptr, ptr @fusion_heap_head
  %old_int = ptrtoint ptr %old_head to i64
  store i64 %old_int, ptr %next_slot, align 8
  store ptr %raw, ptr @fusion_heap_head
  %data = getelementptr inbounds i8, ptr %raw, i64 16
  ret ptr %data
}

; Closure environment header (immediately before the payload):
;   [i64 atomic reference count][ptr destructor][capture payload]
; In BDWGC mode the allocation is collector-managed. Explicit release invokes
; the destructor at refcount zero; the GC finalizer handles unreachable cycles.
define ptr @fusion_closure_env_alloc(i64 %bytes) {
entry:
  %allocation_bytes = add i64 %bytes, 16
  %allocation = call ptr @fusion_heap_alloc(i64 %allocation_bytes)
  store atomic i64 1, ptr %allocation release, align 8
  %destructor_slot = getelementptr inbounds i8, ptr %allocation, i64 8
  store ptr null, ptr %destructor_slot, align 8
  ; The adapter resolves this interior header pointer to the GC allocation base.
  ; The finalizer checks the destructor slot at collection time, after it is installed.
  call void @fusion_mem_register_finalizer(ptr %allocation, ptr @fusion_heap_gc_finalizer)
  %environment = getelementptr inbounds i8, ptr %allocation, i64 16
  ret ptr %environment
}

define void @fusion_closure_env_retain(ptr %environment) {
entry:
  %is_null = icmp eq ptr %environment, null
  br i1 %is_null, label %exit, label %retain
retain:
  %header = getelementptr inbounds i8, ptr %environment, i64 -16
  %previous = atomicrmw add ptr %header, i64 1 acq_rel
  br label %exit
exit:
  ret void
}

define void @fusion_closure_env_release(ptr %environment) {
entry:
  %is_null = icmp eq ptr %environment, null
  br i1 %is_null, label %exit, label %release
release:
  %header = getelementptr inbounds i8, ptr %environment, i64 -16
  %previous = atomicrmw sub ptr %header, i64 1 acq_rel
  %last_reference = icmp eq i64 %previous, 1
  br i1 %last_reference, label %destroy, label %exit
destroy:
  %destructor_slot = getelementptr inbounds i8, ptr %environment, i64 -8
  %destructor = atomicrmw xchg ptr %destructor_slot, ptr null acq_rel
  %has_destructor = icmp ne ptr %destructor, null
  br i1 %has_destructor, label %run_destructor, label %exit
run_destructor:
  call void %destructor(ptr %environment)
  br label %exit
exit:
  ret void
}

define void @fusion_callable_retain(%FusionCallable %callable) {
entry:
  %environment = extractvalue %FusionCallable %callable, 1
  call void @fusion_closure_env_retain(ptr %environment)
  ret void
}

define void @fusion_callable_release(%FusionCallable %callable) {
entry:
  %environment = extractvalue %FusionCallable %callable, 1
  call void @fusion_closure_env_release(ptr %environment)
  ret void
}

; Nominal aggregate header immediately precedes the user-visible payload:
;   [i64 atomic reference count][ptr destructor][aggregate payload]
; In BDWGC mode the allocation is collector-managed. Explicit release invokes
; the type-specific destructor at refcount zero; the finalizer handles objects
; that become unreachable while still carrying cyclic references.
define ptr @fusion_aggregate_alloc(i64 %bytes, ptr %destructor) {
entry:
  %allocation_bytes = add i64 %bytes, 16
  %header = call ptr @fusion_heap_alloc(i64 %allocation_bytes)
  store atomic i64 1, ptr %header release, align 8
  %destructor_slot = getelementptr inbounds i8, ptr %header, i64 8
  store ptr %destructor, ptr %destructor_slot, align 8
  call void @fusion_mem_register_finalizer(ptr %header, ptr @fusion_heap_gc_finalizer)
  %payload = getelementptr inbounds i8, ptr %header, i64 16
  ret ptr %payload
}

define void @fusion_aggregate_retain(ptr %aggregate) {
entry:
  %is_null = icmp eq ptr %aggregate, null
  br i1 %is_null, label %exit, label %retain
retain:
  %header = getelementptr inbounds i8, ptr %aggregate, i64 -16
  %previous = atomicrmw add ptr %header, i64 1 acq_rel
  br label %exit
exit:
  ret void
}

define void @fusion_aggregate_release(ptr %aggregate) {
entry:
  %is_null = icmp eq ptr %aggregate, null
  br i1 %is_null, label %exit, label %release
release:
  %header = getelementptr inbounds i8, ptr %aggregate, i64 -16
  %previous = atomicrmw sub ptr %header, i64 1 acq_rel
  %last_reference = icmp eq i64 %previous, 1
  br i1 %last_reference, label %destroy, label %exit
destroy:
  %destructor_slot = getelementptr inbounds i8, ptr %aggregate, i64 -8
  %destructor = atomicrmw xchg ptr %destructor_slot, ptr null acq_rel
  %has_destructor = icmp ne ptr %destructor, null
  br i1 %has_destructor, label %run_destructor, label %exit
run_destructor:
  call void %destructor(ptr %aggregate)
  br label %exit
exit:
  ret void
}

define void @fusion_heap_cleanup() {
entry:
  br label %loop
loop:
  %raw = load ptr, ptr @fusion_heap_head
  %done = icmp eq ptr %raw, null
  br i1 %done, label %exit, label %body
body:
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %next_int = load i64, ptr %next_slot, align 8
  %next = inttoptr i64 %next_int to ptr
  store ptr %next, ptr @fusion_heap_head
  call void @free(ptr %raw)
  br label %loop
exit:
  ret void
}

define ptr @fusion_tuple_new(i64 %count) {
entry:
  %slots = add i64 %count, 3
  %bytes = mul i64 %slots, 8
  %raw = call ptr @malloc(i64 %bytes)
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %old_head = load ptr, ptr @fusion_tuple_head
  %old_int = ptrtoint ptr %old_head to i64
  store i64 %old_int, ptr %next_slot, align 8
  store ptr %raw, ptr @fusion_tuple_head
  %count_slot = getelementptr inbounds i64, ptr %raw, i64 0
  store i64 %count, ptr %count_slot, align 8
  %destructor_slot = getelementptr inbounds i64, ptr %raw, i64 2
  store ptr null, ptr %destructor_slot, align 8
  %data = getelementptr inbounds i64, ptr %raw, i64 3
  ret ptr %data
}

define void @fusion_tuple_cleanup() {
entry:
  br label %loop
loop:
  %raw = load ptr, ptr @fusion_tuple_head
  %done = icmp eq ptr %raw, null
  br i1 %done, label %exit, label %body
body:
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %next_int = load i64, ptr %next_slot, align 8
  %next = inttoptr i64 %next_int to ptr
  store ptr %next, ptr @fusion_tuple_head
  %destructor_slot = getelementptr inbounds i64, ptr %raw, i64 2
  %destructor = load ptr, ptr %destructor_slot, align 8
  %has_destructor = icmp ne ptr %destructor, null
  br i1 %has_destructor, label %destroy, label %free_allocation
destroy:
  %data = getelementptr inbounds i64, ptr %raw, i64 3
  call void %destructor(ptr %data)
  br label %free_allocation
free_allocation:
  call void @free(ptr %raw)
  br label %loop
exit:
  ret void
}

define i64 @fusion_tuple_len(ptr %data) {
entry:
  %header = getelementptr inbounds i64, ptr %data, i64 -3
  %length = load i64, ptr %header, align 8
  ret i64 %length
}
"#;
        let runtime_ir = configure_native_heap_runtime(runtime_ir, use_bdwgc);
        out.push_str(&runtime_ir);
        out.push_str("\n");
        Ok(out)
    }

    fn output_ends_in_terminator(out: &str) -> bool {
        out.lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(|line| {
                let line = line.trim_start();
                line == "unreachable"
                    || line.starts_with("ret ")
                    || line.starts_with("br ")
                    || line.starts_with("switch ")
                    || line.starts_with("resume ")
                    || line.starts_with("unreachable")
            })
            .unwrap_or(false)
    }

    fn unsupported(&self, msg: impl Into<String>) -> FusionError {
        FusionError::Syntax {
            message: format!("LLVM backend: {}", msg.into()),
            span: crate::span::Span::new(0, 0),
        }
    }

    fn collect_declarations(&mut self, program: &Program) -> Result<(), FusionError> {
        self.type_definition_ids = crate::module_system::backend_type_definition_ids(program);
        self.method_definition_ids = crate::module_system::backend_method_definition_ids(program);
        self.trait_definition_ids = crate::module_system::backend_trait_definition_ids(program);
        self.constant_definition_ids =
            crate::module_system::backend_constant_definition_ids(program);
        self.global_constants.clear();
        self.unsupported_global_constants.clear();
        self.static_mut_globals.clear();
        for statement in &program.statements {
            let Statement::ConstDeclaration {
                name,
                declared_type,
                value,
                storage,
                ..
            } = statement
            else {
                continue;
            };
            if *storage == crate::ast::StorageClass::StaticMut {
                self.static_mut_globals.insert(name.clone());
                continue;
            }
            let Some(identity) = self.constant_definition_ids.get(name).cloned() else {
                continue;
            };
            let (ty, initializer) = match value {
                Expression::Number { value, .. } => (LlType::I64, Some(value.to_string())),
                Expression::Float { value, .. } => (LlType::F64, Some(format!("{:.17e}", value))),
                Expression::Boolean { value, .. } => (
                    LlType::I1,
                    Some((if *value { "true" } else { "false" }).to_string()),
                ),
                Expression::String { value, .. } => {
                    let pointer = self.string_ptr(value);
                    (LlType::Ptr, Some(pointer))
                }
                _ => (
                    declared_type
                        .as_deref()
                        .map(|name| self.llvm_type_name(name))
                        .unwrap_or(LlType::I64),
                    None,
                ),
            };
            if let Some(initializer) = initializer {
                let symbol = format!(
                    "_F{}",
                    crate::module_system::mangle_function(
                        &identity.module,
                        &format!("$data${}", identity.name)
                    )
                );
                self.globals.push(format!(
                    "@{} = constant {} {}, align 8",
                    symbol,
                    ty.text(),
                    initializer
                ));
                self.global_constants.insert(name.clone(), (ty, symbol));
            } else {
                self.unsupported_global_constants.insert(name.clone());
            }
        }
        let (field_ids, variant_ids) = crate::module_system::backend_member_definition_ids(program);
        self.struct_field_definition_ids = field_ids;
        self.enum_variant_definition_ids = variant_ids;
        for (statement_index, s) in program.statements.iter().enumerate() {
            match s {
                Statement::Function {
                    name,
                    parameters,
                    return_type,
                    body,
                    foreign_abi,
                    ..
                } => {
                    if foreign_abi.is_some() {
                        let abi_parameters = parameters.iter().map(|parameter| {
                            parameter.type_name.as_deref()
                                .and_then(crate::foreign::ForeignAbiType::from_type_name)
                                .ok_or_else(|| self.unsupported(format!(
                                    "foreign parameter '{}' has no supported ABI type", parameter.name
                                )))
                        }).collect::<Result<Vec<_>, _>>()?;
                        let abi_return = return_type.as_deref().unwrap_or("void");
                        let abi_return = crate::foreign::ForeignAbiType::from_type_name(abi_return)
                            .ok_or_else(|| self.unsupported(format!(
                                "foreign function '{}' has unsupported return type '{}'", name, abi_return
                            )))?;
                        let link_name = match s {
                            Statement::Function { link_name, .. } => link_name.clone().unwrap_or_else(|| name.clone()),
                            _ => name.clone(),
                        };
                        let signature = ForeignCallSig {
                            link_name,
                            parameters: abi_parameters,
                            return_type: abi_return,
                        };
                        let native_params = signature.parameters.iter()
                            .map(Self::foreign_native_llvm_type).collect();
                        let native_ret = Self::foreign_native_llvm_type(&signature.return_type);
                        self.functions.insert(name.clone(), FunctionSig { params: native_params, ret: native_ret });
                        self.foreign_functions.insert(name.clone(), signature);
                        continue;
                    }
                    let params = parameters
                        .iter()
                        .map(|p| {
                            p.type_name
                                .as_deref()
                                .map(|p| self.llvm_type_name(p))
                                .unwrap_or(LlType::I64)
                        })
                        .collect();
                    let ret = match return_type.as_deref() {
                        Some("void") => LlType::Void,
                        Some(t) => self.llvm_type_name(t),
                        None => self.infer_return_type(body),
                    };
                    let signature = FunctionSig { params, ret };
                    // Project functions are keyed by declaration identity as well as
                    // by their legacy source spelling. This lets same-named functions
                    // in different modules retain distinct signatures and definitions.
                    let module_name = program
                        .modules
                        .iter()
                        .find(|module| {
                            statement_index >= module.statement_start
                                && statement_index < module.statement_end
                        })
                        .map(|module| module.name.clone());
                    let identity = module_name.as_ref().and_then(|module| {
                        self.function_identities_by_module_name
                            .get(&(module.clone(), name.clone()))
                    });
                    if let Some(identity) = identity {
                        if let Some(symbol) = self.function_symbol_for_id(identity).map(str::to_string) {
                            self.functions.insert(symbol, signature.clone());
                        }
                    }
                    self.functions.entry(name.clone()).or_insert(signature);
                }
                Statement::Impl {
                    type_name, methods, ..
                } => {
                    for method in methods {
                        if let Statement::Function {
                            name,
                            parameters,
                            return_type,
                            body,
                            ..
                        } = method
                        {
                            let identity = self
                                .method_definition_ids
                                .get(&(type_name.nominal_name().unwrap_or(type_name.as_str()).to_string(), name.clone()))
                                .cloned();
                            let Some(identity) = identity else {
                                continue;
                            };
                            let symbol = self
                                .function_symbol_for_id(&identity)
                                .map(str::to_string)
                                .unwrap_or_else(|| hir_method_backend_symbol(&identity));
                            let has_explicit_self =
                                parameters.first().map(|parameter| parameter.name.as_str())
                                    == Some("self");
                            let mut params = Vec::with_capacity(
                                parameters.len() + usize::from(!has_explicit_self),
                            );
                            // The receiver is always the first ABI argument, whether `self`
                            // is written explicitly in source or supplied implicitly.
                            params.push(LlType::Ptr);
                            let user_parameters = if has_explicit_self {
                                &parameters[1..]
                            } else {
                                parameters.as_slice()
                            };
                            params.extend(user_parameters.iter().map(|parameter| {
                                parameter
                                    .type_name
                                    .as_deref()
                                    .map(|ty| self.llvm_type_name(ty))
                                    .unwrap_or(LlType::I64)
                            }));
                            let ret = match return_type.as_deref() {
                                Some("void") => LlType::Void,
                                Some(ty) => self.llvm_type_name(ty),
                                None => self.infer_return_type(body),
                            };
                            self.functions.insert(symbol, FunctionSig { params, ret });
                        }
                    }
                }
                Statement::Struct { name, fields, .. } => {
                    let layout = StructDefinition {
                        generic_parameters: Vec::new(),
                        fields: fields
                            .iter()
                            .map(|f| (f.name.clone(), self.type_from_annotation(&f.type_name)))
                            .collect(),
                    };
                    if let Some(identity) = self.type_definition_ids.get(name).cloned() {
                        self.struct_layouts_by_id.insert(identity, layout);
                    } else {
                        self.structs.insert(name.clone(), layout);
                    }
                }
                Statement::Enum { name, variants, .. } => {
                    for variant in variants {
                        let identity = self
                            .enum_variant_definition_ids
                            .get(&(name.clone(), variant.name.clone()))
                            .cloned();
                        if let Some(identity) = identity {
                            let payload = variant
                                .fields
                                .iter()
                                .map(|field| self.type_from_annotation(field))
                                .collect();
                            self.enum_payloads_by_id.insert(identity, payload);
                        }
                    }
                }
                _ => {}
            }
        }
        // Assign stable LLVM type names directly from HIR declaration identities.
        // These are real named LLVM layout declarations, not traversal-order
        // counters, so package subsets keep identical names for the same type.
        let mut nominal_ids: Vec<_> = self.type_definition_ids.values().cloned().collect();
        nominal_ids.sort();
        nominal_ids.dedup();
        for identity in nominal_ids {
            let llvm_name = match identity.kind {
                crate::hir::HirDefinitionKind::Struct | crate::hir::HirDefinitionKind::Enum => {
                    // Stable across package subsets and unrelated graph changes:
                    // the same nominal declaration always receives the same LLVM
                    // identified-type name, regardless of discovery order.
                    format!(
                        "%fusion.type.{}",
                        crate::module_system::mangle_type(&identity.module, &identity.name)
                    )
                }
                _ => continue,
            };
            self.llvm_type_names_by_id.insert(identity, llvm_name);
        }

        // Map each field declaration to its actual position in the source
        // struct declaration. The identity is scoped beneath the owning type.
        for statement in &program.statements {
            if let Statement::Struct { name, fields, .. } = statement {
                for (index, field) in fields.iter().enumerate() {
                    if let Some(identity) = self
                        .struct_field_definition_ids
                        .get(&(name.clone(), field.name.clone()))
                    {
                        self.struct_field_indices_by_id
                            .insert(identity.clone(), index);
                    }
                }
            }
        }

        for statement in &program.statements {
            if let Statement::Enum { name, variants, .. } = statement {
                for (discriminant, variant) in variants.iter().enumerate() {
                    if let Some(identity) = self
                        .enum_variant_definition_ids
                        .get(&(name.clone(), variant.name.clone()))
                    {
                        self.enum_variant_discriminants_by_id
                            .insert(identity.clone(), discriminant as u32);
                    }
                }
            }
        }

        let mut variant_ids: Vec<_> = self.enum_variant_definition_ids.values().cloned().collect();
        variant_ids.sort();
        variant_ids.dedup();
        for identity in variant_ids {
            let owner = identity.scope.join("::");
            let variant_key = format!("{}::{}", owner, identity.name);
            let stable = crate::module_system::mangle_type(&identity.module, &variant_key);
            self.enum_variant_layout_names_by_id
                .insert(identity, format!("%fusion.variant.{}", stable));
        }

        self.functions.insert(
            "print".into(),
            FunctionSig {
                params: vec![LlType::I64],
                ret: LlType::Void,
            },
        );
        Ok(())
    }

    fn foreign_abi_llvm_type(ty: &crate::foreign::ForeignAbiType) -> &'static str {
        use crate::foreign::ForeignAbiType as A;
        match ty {
            A::Void => "void",
            A::I8 | A::U8 => "i8",
            A::I16 | A::U16 => "i16",
            A::I32 | A::U32 => "i32",
            A::I64 | A::U64 => "i64",
            A::F32 => "float",
            A::F64 => "double",
            A::OpaquePointer => "ptr",
        }
    }

    fn foreign_native_llvm_type(ty: &crate::foreign::ForeignAbiType) -> LlType {
        use crate::foreign::ForeignAbiType as A;
        match ty {
            A::Void => LlType::Void,
            A::F32 | A::F64 => LlType::F64,
            A::OpaquePointer => LlType::Ptr,
            A::I8 | A::U8 | A::I16 | A::U16 | A::I32 | A::U32 | A::I64 | A::U64 => LlType::I64,
        }
    }

    /// Preserve foreign linker symbols verbatim. Fusion's internal symbol
    /// sanitizer deliberately prefixes `_F`, but doing that to an `extern "C"`
    /// symbol would make the generated declaration disagree with the C object.
    fn foreign_llvm_symbol(symbol: &str) -> String {
        let mut chars = symbol.chars();
        let valid_start = chars
            .next()
            .map(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '.' | '$'))
            .unwrap_or(false);
        let valid_rest = chars.all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$')
        });
        if valid_start && valid_rest {
            symbol.to_string()
        } else {
            format!("\"{}\"", llvm_escape(symbol))
        }
    }

    fn emit_foreign_declarations(&mut self) -> Result<(), FusionError> {
        let mut declarations: Vec<_> = self.foreign_functions.iter().collect();
        declarations.sort_by(|(left, _), (right, _)| left.cmp(right));
        let mut emitted: HashMap<String, (Vec<String>, String)> = HashMap::new();
        for (source_name, signature) in declarations {
            let parameters: Vec<String> = signature.parameters.iter()
                .map(Self::foreign_abi_llvm_type).map(str::to_string).collect();
            let result = Self::foreign_abi_llvm_type(&signature.return_type).to_string();
            if let Some((existing_parameters, existing_result)) = emitted.get(&signature.link_name) {
                if existing_parameters != &parameters || existing_result != &result {
                    return Err(self.unsupported(format!(
                        "foreign symbol '{}' is declared with conflicting ABI signatures (including '{}')",
                        signature.link_name, source_name
                    )));
                }
                continue;
            }
            emitted.insert(signature.link_name.clone(), (parameters.clone(), result.clone()));
            writeln!(self.module, "declare ccc {} @{}({})", result,
                Self::foreign_llvm_symbol(&signature.link_name), parameters.join(", ")).unwrap();
        }
        if !emitted.is_empty() { self.module.push('\n'); }
        Ok(())
    }

    fn emit_foreign_call(
        &mut self,
        source_name: &str,
        arguments: &[Expression],
        out: &mut String,
    ) -> Result<String, FusionError> {
        let signature = self.foreign_functions.get(source_name).cloned()
            .ok_or_else(|| self.unsupported(format!("missing foreign ABI for '{}'", source_name)))?;
        if arguments.len() != signature.parameters.len() {
            return Err(self.unsupported(format!(
                "foreign function '{}' expects {} arguments, found {}",
                source_name, signature.parameters.len(), arguments.len()
            )));
        }

        let mut lowered_arguments = Vec::with_capacity(arguments.len());
        for (argument, abi_type) in arguments.iter().zip(&signature.parameters) {
            let value = self.emit_expr(argument, out)?;
            use crate::foreign::ForeignAbiType as A;
            let lowered = match abi_type {
                A::I8 | A::U8 | A::I16 | A::U16 | A::I32 | A::U32 => {
                    let width = Self::foreign_abi_llvm_type(abi_type);
                    let temp = self.temp();
                    writeln!(out, "  {} = trunc i64 {} to {}", temp, value, width).unwrap();
                    temp
                }
                A::I64 | A::U64 | A::F64 | A::OpaquePointer => value,
                A::F32 => {
                    let temp = self.temp();
                    writeln!(out, "  {} = fptrunc double {} to float", temp, value).unwrap();
                    temp
                }
                A::Void => return Err(self.unsupported("void is not a valid foreign parameter type")),
            };
            lowered_arguments.push(format!("{} {}", Self::foreign_abi_llvm_type(abi_type), lowered));
        }

        let result_type = Self::foreign_abi_llvm_type(&signature.return_type);
        let call = format!("call ccc {} @{}({})", result_type,
            Self::foreign_llvm_symbol(&signature.link_name), lowered_arguments.join(", "));
        use crate::foreign::ForeignAbiType as A;
        match signature.return_type {
            A::Void => {
                writeln!(out, "  {}", call).unwrap();
                Ok("0".into())
            }
            A::I8 | A::I16 | A::I32 => {
                let raw = self.temp();
                writeln!(out, "  {} = {}", raw, call).unwrap();
                let widened = self.temp();
                writeln!(out, "  {} = sext {} {} to i64", widened, result_type, raw).unwrap();
                Ok(widened)
            }
            A::U8 | A::U16 | A::U32 => {
                let raw = self.temp();
                writeln!(out, "  {} = {}", raw, call).unwrap();
                let widened = self.temp();
                writeln!(out, "  {} = zext {} {} to i64", widened, result_type, raw).unwrap();
                Ok(widened)
            }
            A::I64 | A::U64 | A::F64 | A::OpaquePointer => {
                let raw = self.temp();
                writeln!(out, "  {} = {}", raw, call).unwrap();
                Ok(raw)
            }
            A::F32 => {
                let raw = self.temp();
                writeln!(out, "  {} = {}", raw, call).unwrap();
                let widened = self.temp();
                writeln!(out, "  {} = fpext float {} to double", widened, raw).unwrap();
                Ok(widened)
            }
        }
    }

    fn type_from_annotation(&self, annotation: &crate::ast::TypeAnnotation) -> Type {
        use crate::type_expr::TypeExpr;

        fn convert(backend: &LLVMBackend, expression: &TypeExpr) -> Type {
            match expression {
                TypeExpr::Function { params, ret } => Type::Function(
                    params.iter().map(|parameter| convert(backend, parameter)).collect(),
                    Box::new(convert(backend, ret)),
                ),
                TypeExpr::Array(element) => Type::Array(Box::new(convert(backend, element))),
                TypeExpr::Tuple(elements) => Type::Tuple(
                    elements.iter().map(|element| convert(backend, element)).collect(),
                ),
                TypeExpr::Reference { .. } | TypeExpr::OpaquePointer => {
                    Type::Generic("*opaque".into())
                }
                TypeExpr::Named { name, args } if args.is_empty() => backend.type_from_name(name),
                TypeExpr::Named { .. } => backend.type_from_name(&expression.to_string()),
            }
        }

        convert(self, annotation.expression())
    }

    fn type_from_name(&self, n: &str) -> Type {
        match n {
            "num" | "i8" | "i16" | "i32" | "i64" | "i128" | "u8" | "u16" | "u32" | "u64"
            | "u128" | "isize" | "usize" => Type::Num,
            "float" | "f32" | "f64" => Type::Float,
            "bool" => Type::Bool,
            "string" => Type::String,
            x => Type::Struct(x.into()),
        }
    }

    fn llvm_storage_type(&self, ty: &Type) -> String {
        match ty {
            Type::Num => "i64".into(),
            Type::Float => "double".into(),
            Type::Bool => "i1".into(),
            Type::String
            | Type::Array(_)
            | Type::Tuple(_)
            | Type::Iterator(_)
            | Type::HashMap(_, _)
            | Type::Option(_)
            | Type::Result(_, _)
            | Type::Struct(_)
            | Type::Enum(_)
            | Type::Applied(_, _)
            | Type::File
            | Type::TcpStream
            | Type::Task(_) => "ptr".into(),
            Type::Function(_, _) => "%FusionCallable".into(),
            Type::Generic(name) if matches!(name.as_str(), "f32" | "f64") => "double".into(),
            Type::Generic(name) if name == "*opaque" => "ptr".into(),
            Type::Generic(_) | Type::Unknown => "i64".into(),
            Type::Void => "i8".into(),
        }
    }

    fn llvm_type_name(&self, n: &str) -> LlType {
        // Function-type annotations use the native callable aggregate ABI.
if let Ok(annotation) = crate::ast::TypeAnnotation::parse(n) {
    let fusion_type = self.type_from_annotation(&annotation);

    if matches!(fusion_type, Type::Function(_, _)) {
        return LlType::Callable;
    }
}
        // The current native runtime represents Fusion integers as i64 and
        // floating-point values as double. Fixed-width source annotations are
        // recognized here; ABI-width lowering remains a separate backend step.
        match n {
            "float" | "f32" | "f64" => LlType::F64,
            "bool" => LlType::I1,
            "string" | "*opaque" => LlType::Ptr,
            "void" => LlType::Void,
            _ if self.type_definition_ids.contains_key(n) => LlType::Ptr,
            _ => LlType::I64,
        }
    }

    fn infer_return_type(&self, body: &[Statement]) -> LlType {
        for s in body {
            if let Statement::Return { value: Some(e), .. } = s {
                return self.expr_type(e);
            }
            if let Statement::If {
                body: b, else_body, ..
            } = s
            {
                let t = self.infer_return_type(b);
                if t != LlType::Void {
                    return t;
                }
                if let Some(e) = else_body {
                    let t = self.infer_return_type(e);
                    if t != LlType::Void {
                        return t;
                    }
                }
            }
        }
        LlType::Void
    }

    fn emit_preamble(&mut self) {
        self.module.push_str("; Fusion LLVM IR\n");
        // Stage 3.1 establishes the canonical first-class callable value. It is
        // intentionally not used for source function storage/calls until the
        // subsequent ordinary-function-value and indirect-call stages.
        self.module.push_str("%FusionCallable = type { ptr, ptr }\n");
        // Keep source declaration identities visible in generated artifacts.
        // This deterministic manifest is also consumed by downstream tooling
        // that needs to map backend symbols back to module-qualified types.
        let mut identities: Vec<_> = self.type_definition_ids.iter().collect();
        identities.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (symbol, identity) in identities {
            self.module.push_str(&format!(
                "; fusion.type {}::{} [{}] = {}\n",
                identity.module,
                identity.name,
                match identity.kind {
                    crate::hir::HirDefinitionKind::Struct => "struct",
                    crate::hir::HirDefinitionKind::Enum => "enum",
                    _ => "nominal",
                },
                symbol,
            ));
        }
        let mut methods: Vec<_> = self.method_definition_ids.iter().collect();
        methods.sort_by(|(left, _), (right, _)| left.cmp(right));
        for ((receiver, method), identity) in methods {
            self.module.push_str(&format!(
                "; fusion.method {}::{} [{}] = {}::{}\n",
                identity.module,
                identity.name,
                identity.scope.join("/"),
                receiver,
                method,
            ));
        }
        let mut traits: Vec<_> = self.trait_definition_ids.iter().collect();
        traits.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (symbol, identity) in traits {
            self.module.push_str(&format!(
                "; fusion.trait {}::{} = {}\n",
                identity.module, identity.name, symbol
            ));
        }
        let mut constants: Vec<_> = self.constant_definition_ids.iter().collect();
        constants.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (symbol, identity) in constants {
            self.module.push_str(&format!(
                "; fusion.constant {}::{} = {}\n",
                identity.module, identity.name, symbol
            ));
        }
        let mut fields: Vec<_> = self.struct_field_definition_ids.iter().collect();
        fields.sort_by(|(left, _), (right, _)| left.cmp(right));
        for ((owner, field), identity) in fields {
            self.module.push_str(&format!(
                "; fusion.field {}::{}::{} = {}.{}\n",
                identity.module,
                identity.scope.join("::"),
                identity.name,
                owner,
                field
            ));
        }
        let mut variants: Vec<_> = self.enum_variant_definition_ids.iter().collect();
        variants.sort_by(|(left, _), (right, _)| left.cmp(right));
        for ((owner, variant), identity) in variants {
            self.module.push_str(&format!(
                "; fusion.variant {}::{}::{} = {}::{}\n",
                identity.module,
                identity.scope.join("::"),
                identity.name,
                owner,
                variant
            ));
        }

        let mut layouts: Vec<_> = self.llvm_type_names_by_id.iter().collect();
        layouts.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (identity, llvm_name) in layouts {
            match identity.kind {
                crate::hir::HirDefinitionKind::Struct => {
                    if let Some(layout) = self.struct_layouts_by_id.get(identity) {
                        let fields = layout
                            .fields
                            .iter()
                            .map(|(_, ty)| self.llvm_storage_type(ty))
                            .collect::<Vec<_>>()
                            .join(", ");
                        self.module
                            .push_str(&format!("{} = type {{ {} }}\n", llvm_name, fields));
                    }
                }
                crate::hir::HirDefinitionKind::Enum => {
                    // A tagged enum stores its discriminant and a pointer to a
                    // separately typed payload record. This keeps payload
                    // alignment/type information explicit without forcing a
                    // maximum-sized inline union into every enum value.
                    self.module
                        .push_str(&format!("{} = type {{ i32, ptr }}\n", llvm_name));
                }
                _ => {}
            }
        }
        let mut variant_layouts: Vec<_> = self.enum_variant_layout_names_by_id.iter().collect();
        variant_layouts.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (identity, llvm_name) in variant_layouts {
            let fields = self
                .enum_payloads_by_id
                .get(identity)
                .map(|payload| {
                    payload
                        .iter()
                        .map(|ty| self.llvm_storage_type(ty))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            self.module
                .push_str(&format!("{} = type {{ {} }}\n", llvm_name, fields));
        }
        let mut field_slots: Vec<_> = self.struct_field_indices_by_id.iter().collect();
        field_slots.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (identity, index) in field_slots {
            self.module.push_str(&format!(
                "; fusion.field-index {}::{}::{} = {}\n",
                identity.module,
                identity.scope.join("::"),
                identity.name,
                index
            ));
        }
        let mut discriminants: Vec<_> = self.enum_variant_discriminants_by_id.iter().collect();
        discriminants.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (identity, discriminant) in discriminants {
            self.module.push_str(&format!(
                "; fusion.variant-discriminant {}::{}::{} = {}\n",
                identity.module,
                identity.scope.join("::"),
                identity.name,
                discriminant
            ));
        }
        self.module.push_str("\n");
        self.emit_struct_destructor_definitions();
    }

    fn reset_function_state(&mut self, ret: LlType) {
        self.current_is_main = false;
        self.next_temp = 0;
        self.next_block = 0;
        self.locals.clear();
        self.integer_types_by_local.clear();
        self.current_ret_integer_type = None;
        self.ast_owned_callable_locals.clear();
        self.callable_signatures_by_local.clear();
        self.nominal_types_by_local.clear();
        self.tuple_types.clear();
        self.array_types.clear();
        self.current_ret = ret;
    }

    /// Trap when an i64-carried value is outside a narrower fixed-width integer type.
    /// Fusion currently keeps integer values in i64 slots; source-width constraints are
    /// therefore enforced at typed boundaries instead of changing the native storage ABI.
    fn emit_integer_range_check(
        &mut self,
        integer_type: &str,
        value: &str,
        out: &mut String,
    ) {
        let (lower, upper, unsigned) = match integer_type {
            "i8" => (Some("-128"), "127", false),
            "i16" => (Some("-32768"), "32767", false),
            "i32" => (Some("-2147483648"), "2147483647", false),
            "u8" => (None, "255", true),
            "u16" => (None, "65535", true),
            "u32" => (None, "4294967295", true),
            // These have the native 64-bit range in the current ABI. i128/u128
            // are not narrower than the i64 carrier and need a separate wide ABI.
            _ => return,
        };

        let too_low = lower.map(|bound| {
            let condition = self.temp();
            writeln!(out, "  {} = icmp slt i64 {}, {}", condition, value, bound).unwrap();
            condition
        });
        let too_high = self.temp();
        let predicate = if unsigned { "ugt" } else { "sgt" };
        writeln!(
            out,
            "  {} = icmp {} i64 {}, {}",
            too_high, predicate, value, upper
        )
        .unwrap();

        let invalid = if let Some(too_low) = too_low {
            let combined = self.temp();
            writeln!(out, "  {} = or i1 {}, {}", combined, too_low, too_high).unwrap();
            combined
        } else {
            too_high
        };
        let trap = self.block("int.range.trap");
        let valid = self.block("int.range.ok");
        writeln!(out, "  br i1 {}, label %{}, label %{}", invalid, trap, valid).unwrap();
        writeln!(out, "{}:", trap).unwrap();
        writeln!(out, "  call void @llvm.trap()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "{}:", valid).unwrap();
    }

    /// `left <op> right` on `i64` with overflow detection: the result when it fits, otherwise the
    /// program traps. `operation` is `sadd`, `ssub` or `smul`. Native integer arithmetic never
    /// wraps silently (see the integer overflow policy in `docs/integer-overflow-policy.md`).
    fn emit_checked_i64_arithmetic(
        &mut self,
        operation: &str,
        left: &str,
        right: &str,
        out: &mut String,
    ) -> String {
        let pair = self.temp();
        writeln!(
            out,
            "  {} = call {{ i64, i1 }} @llvm.{}.with.overflow.i64(i64 {}, i64 {})",
            pair, operation, left, right
        )
        .unwrap();
        let value = self.temp();
        writeln!(out, "  {} = extractvalue {{ i64, i1 }} {}, 0", value, pair).unwrap();
        let overflowed = self.temp();
        writeln!(out, "  {} = extractvalue {{ i64, i1 }} {}, 1", overflowed, pair).unwrap();
        let overflow = self.block("int.overflow");
        let fits = self.block("int.fits");
        writeln!(out, "  br i1 {}, label %{}, label %{}", overflowed, overflow, fits).unwrap();
        writeln!(out, "{}:", overflow).unwrap();
        writeln!(out, "  call void @llvm.trap()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "{}:", fits).unwrap();
        value
    }

    /// Signed division that traps on a zero divisor and on `i64::MIN / -1`.
    fn emit_checked_i64_division(&mut self, left: &str, right: &str, out: &mut String) -> String {
        let zero = self.temp();
        writeln!(out, "  {} = icmp eq i64 {}, 0", zero, right).unwrap();
        let minus_one = self.temp();
        writeln!(out, "  {} = icmp eq i64 {}, -1", minus_one, right).unwrap();
        let minimum = self.temp();
        writeln!(out, "  {} = icmp eq i64 {}, -9223372036854775808", minimum, left).unwrap();
        let overflow = self.temp();
        writeln!(out, "  {} = and i1 {}, {}", overflow, minus_one, minimum).unwrap();
        let bad = self.temp();
        writeln!(out, "  {} = or i1 {}, {}", bad, zero, overflow).unwrap();
        let trap = self.block("int.divide.trap");
        let fits = self.block("int.divide.ok");
        writeln!(out, "  br i1 {}, label %{}, label %{}", bad, trap, fits).unwrap();
        writeln!(out, "{}:", trap).unwrap();
        writeln!(out, "  call void @llvm.trap()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "{}:", fits).unwrap();
        let quotient = self.temp();
        writeln!(out, "  {} = sdiv i64 {}, {}", quotient, left, right).unwrap();
        quotient
    }

    fn temp(&mut self) -> String {
        let s = format!("%t{}", self.next_temp);
        self.next_temp += 1;
        s
    }
    fn block(&mut self, prefix: &str) -> String {
        let s = format!("{}.{}", prefix, self.next_block);
        self.next_block += 1;
        s
    }
    fn string_ptr(&mut self, value: &str) -> String {
        if let Some(id) = self.string_ids.get(value) {
            return format!(
                "getelementptr inbounds ([{} x i8], ptr @.str{}, i64 0, i64 0)",
                value.as_bytes().len() + 1,
                id
            );
        }
        let id = self.string_ids.len();
        self.string_ids.insert(value.to_string(), id);
        let escaped = llvm_escape(value);
        self.globals.push(format!(
            "@.str{} = private unnamed_addr constant [{} x i8] c\"{}\\00\", align 1",
            id,
            value.as_bytes().len() + 1,
            escaped
        ));
        format!(
            "getelementptr inbounds ([{} x i8], ptr @.str{}, i64 0, i64 0)",
            value.as_bytes().len() + 1,
            id
        )
    }

    fn emit_main(&mut self, body: &[Statement]) -> Result<(), FusionError> {
        self.reset_function_state(LlType::I64);
        self.current_is_main = true;
        self.functions.insert(
            "main".into(),
            FunctionSig {
                params: vec![],
                ret: LlType::I64,
            },
        );
        let use_bdwgc = self.use_bdwgc;
        if use_bdwgc {
            self.module.push_str("declare void @fusion_mem_init()\n");
        }

        let mut b = String::new();
        writeln!(b, "define i32 @main() {{").unwrap();
        writeln!(b, "entry:").unwrap();
        if use_bdwgc {
            writeln!(b, "  call void @fusion_mem_init()").unwrap();
        }
        self.emit_statements(body, &mut b)?;
        writeln!(b, "  call void @fusion_tuple_cleanup()").unwrap();
        writeln!(b, "  call void @fusion_heap_cleanup()").unwrap();
        writeln!(b, "  ret i32 0").unwrap();
        writeln!(b, "}}").unwrap();
        self.module.push_str(&b);
        Ok(())
    }

    /// Directly emits the supported scalar/control-flow subset of a backend HIR body.
    /// This deliberately rejects unsupported constructs so the project emitter can
    /// keep using its compatibility-AST path until each feature is migrated.
    pub fn emit_hir_body(
        &mut self,
        body: &crate::hir::HirBody,
        symbol: &str,
        parameter_types: &[crate::hir::HirType],
        return_type: &crate::hir::HirType,
    ) -> Result<String, FusionError> {
        use crate::hir::{HirStatement as S, HirTerminator as T};
        let return_is_nominal_aggregate =
            matches!(return_type, crate::hir::HirType::Nominal(_));
        let return_type = hir_scalar_llvm_type(return_type)
            .ok_or_else(|| self.unsupported("unsupported HIR function return type"))?;
        let parameter_types: Vec<LlType> = parameter_types
            .iter()
            .map(|ty| {
                hir_scalar_llvm_type(ty)
                    .ok_or_else(|| self.unsupported("unsupported HIR parameter type"))
            })
            .collect::<Result<_, _>>()?;
        self.reset_function_state(return_type);
        let mut slots = HashMap::new();
        // Callable locals have a separate ownership bit. Parameters begin as
        // borrowed values; declarations/copies become owned after their retain
        // (or fresh-value transfer) is stored.
        let mut callable_ownership: HashMap<crate::hir::HirLocalId, String> = HashMap::new();
        let mut aggregate_ownership: HashMap<crate::hir::HirLocalId, String> = HashMap::new();
        let mut loop_steps: HashMap<u32, String> = HashMap::new();
        // The HIR CFG represents foreach binding as a local plus an explicit
        // loop terminator. Materialize the current element on entry to its body.
        let mut foreach_bindings: HashMap<u32, (crate::hir::HirLocalId, String, String, LlType)> =
            HashMap::new();
        let mut out = String::new();
        write!(
            out,
            "define {} @{}(",
            return_type.text(),
            sanitize_symbol(symbol)
        )
        .unwrap();
        for (i, ty) in parameter_types.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write!(out, "{} %arg{}", ty.text(), i).unwrap();
        }
        out.push_str(") {\nentry:\n");
        for local in &body.locals {
            let ty = hir_scalar_llvm_type(&local.ty).ok_or_else(|| {
                self.unsupported(format!("unsupported HIR local type for {}", local.name))
            })?;
            let slot = format!("%hir_local_{}", local.id.0);
            writeln!(out, "  {} = alloca {}, align 8", slot, ty.text()).unwrap();
            if ty == LlType::Callable {
                let ownership_slot = format!("%hir_callable_owned_{}", local.id.0);
                writeln!(out, "  {} = alloca i1, align 1", ownership_slot).unwrap();
                writeln!(out, "  store i1 false, ptr {}", ownership_slot).unwrap();
                callable_ownership.insert(local.id, ownership_slot);
            } else if matches!(&local.ty, crate::hir::HirType::Nominal(_)) {
                let ownership_slot = format!("%hir_aggregate_owned_{}", local.id.0);
                writeln!(out, "  {} = alloca i1, align 1", ownership_slot).unwrap();
                writeln!(out, "  store i1 false, ptr {}", ownership_slot).unwrap();
                aggregate_ownership.insert(local.id, ownership_slot);
            }
            slots.insert(local.id, (ty, slot));
        }
        let callable_local_ids: HashSet<crate::hir::HirLocalId> =
            callable_ownership.keys().copied().collect();
        let callable_live_after_by_block: HashMap<u32, HashSet<crate::hir::HirLocalId>> = body
            .blocks
            .iter()
            .map(|block| {
                let live_after = Self::hir_callable_references_reachable_from(
                    body,
                    &block.successors(),
                    &callable_local_ids,
                );
                (block.id, live_after)
            })
            .collect();
        let aggregate_local_ids: HashSet<crate::hir::HirLocalId> =
            aggregate_ownership.keys().copied().collect();
        self.hir_aggregate_locals = aggregate_local_ids.clone();
        let aggregate_live_after_by_block: HashMap<u32, HashSet<crate::hir::HirLocalId>> = body
            .blocks
            .iter()
            .map(|block| {
                let live_after = Self::hir_callable_references_reachable_from(
                    body,
                    &block.successors(),
                    &aggregate_local_ids,
                );
                (block.id, live_after)
            })
            .collect();
        let mut parameter_index = 0;
        for local in body.locals.iter().filter(|local| local.parameter) {
            let (ty, slot) = slots.get(&local.id).cloned().unwrap();
            if parameter_types.get(parameter_index) != Some(&ty) {
                return Err(self.unsupported("HIR parameter signature mismatch"));
            }
            writeln!(
                out,
                "  store {} %arg{}, ptr {}",
                ty.text(),
                parameter_index,
                slot
            )
            .unwrap();
            parameter_index += 1;
        }
        if parameter_index != parameter_types.len() {
            return Err(self.unsupported("HIR parameter count mismatch"));
        }
        writeln!(out, "  br label %hir_bb_{}", body.entry).unwrap();
        for block in &body.blocks {
            writeln!(out, "hir_bb_{}:", block.id).unwrap();
            if let Some((local, collection_slot, index_slot, element_ty)) =
                foreach_bindings.get(&block.id).cloned()
            {
                let (_, local_slot) = slots
                    .get(&local)
                    .cloned()
                    .ok_or_else(|| self.unsupported("HIR foreach binding local slot missing"))?;
                let collection = self.temp();
                writeln!(out, "  {} = load ptr, ptr {}", collection, collection_slot).unwrap();
                let index = self.temp();
                writeln!(out, "  {} = load i64, ptr {}", index, index_slot).unwrap();
                let element_ptr = self.temp();
                writeln!(
                    out,
                    "  {} = getelementptr inbounds i64, ptr {}, i64 {}",
                    element_ptr, collection, index
                )
                .unwrap();
                let encoded = self.temp();
                writeln!(out, "  {} = load i64, ptr {}", encoded, element_ptr).unwrap();
                let decoded = match element_ty {
                    LlType::I64 => encoded,
                    LlType::I1 => {
                        let value = self.temp();
                        writeln!(out, "  {} = trunc i64 {} to i1", value, encoded).unwrap();
                        value
                    }
                    LlType::F64 => {
                        let value = self.temp();
                        writeln!(out, "  {} = bitcast i64 {} to double", value, encoded).unwrap();
                        value
                    }
                    LlType::Ptr => {
                        let value = self.temp();
                        writeln!(out, "  {} = inttoptr i64 {} to ptr", value, encoded).unwrap();
                        value
                    }
                    LlType::Callable => {
                        let pair_storage = self.temp();
                        writeln!(out, "  {} = inttoptr i64 {} to ptr", pair_storage, encoded).unwrap();
                        let callable = self.temp();
                        writeln!(out, "  {} = load %FusionCallable, ptr {}, align 8", callable, pair_storage).unwrap();
                        callable
                    }
                    LlType::Void => {
                        return Err(self.unsupported("cannot bind a void foreach element"))
                    }
                };
                if element_ty == LlType::Callable {
                    writeln!(
                        out,
                        "  call void @fusion_callable_retain(%FusionCallable {})",
                        decoded
                    )
                    .unwrap();
                    if let Some(ownership_slot) = callable_ownership.get(&local).cloned() {
                        self.emit_hir_release_if_owned(&local_slot, &ownership_slot, &mut out);
                        writeln!(out, "  store %FusionCallable {}, ptr {}", decoded, local_slot).unwrap();
                        writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                    } else {
                        writeln!(out, "  store %FusionCallable {}, ptr {}", decoded, local_slot).unwrap();
                    }
                } else if let Some(ownership_slot) = aggregate_ownership.get(&local).cloned() {
                    // The array owns its element. The loop variable takes its own
                    // reference so it can be reassigned or released independently,
                    // and rebinding on the next iteration drops the previous one.
                    writeln!(out, "  call void @fusion_aggregate_retain(ptr {})", decoded).unwrap();
                    self.emit_hir_aggregate_release_if_owned(&local_slot, &ownership_slot, &mut out);
                    writeln!(out, "  store ptr {}, ptr {}", decoded, local_slot).unwrap();
                    writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                } else {
                    writeln!(out, "  store {} {}, ptr {}", element_ty.text(), decoded, local_slot).unwrap();
                }
            }
            for operation in &block.operations {
                match &operation.statement {
                    S::VariableDeclaration {
                        name, value, span, ..
                    }
                    | S::ConstDeclaration {
                        name, value, span, ..
                    } => {
                        let local = body
                            .locals
                            .iter()
                            .find(|l| l.name == *name && l.declaration_span == *span)
                            .ok_or_else(|| self.unsupported("HIR declaration local missing"))?;
                        let (ty, slot) = slots.get(&local.id).cloned().unwrap();
                        let emitted = self.emit_hir_scalar_expr(
                            value,
                            &[0],
                            &operation.local_references,
                            &operation.call_references,
                            &slots,
                            &mut out,
                        )?;
                        self.emit_callable_retain_for_hir_copy(value, ty, &emitted, &mut out);
                        if ty == LlType::Callable {
                            if let Some(ownership_slot) = callable_ownership.get(&local.id).cloned() {
                                self.emit_hir_release_if_owned(&slot, &ownership_slot, &mut out);
                                writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                                writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                            } else {
                                writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                            }
                        } else if let Some(ownership_slot) = aggregate_ownership.get(&local.id).cloned() {
                            if Self::hir_expression_is_aggregate_copy(value) {
                                writeln!(out, "  call void @fusion_aggregate_retain(ptr {})", emitted).unwrap();
                            }
                            writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                            writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                        } else {
                            writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                        }
                    }
                    S::Assignment { value, .. } => {
                        let reference = operation
                            .local_references
                            .iter()
                            .find(|r| r.path == vec![0])
                            .ok_or_else(|| self.unsupported("assignment target is not a local"))?;
                        let (ty, slot) = slots
                            .get(&reference.local)
                            .cloned()
                            .ok_or_else(|| self.unsupported("assignment local missing"))?;
                        let emitted = self.emit_hir_scalar_expr(
                            value,
                            &[1],
                            &operation.local_references,
                            &operation.call_references,
                            &slots,
                            &mut out,
                        )?;
                        self.emit_callable_retain_for_hir_copy(value, ty, &emitted, &mut out);
                        if ty == LlType::Callable {
                            if let Some(ownership_slot) = callable_ownership.get(&reference.local).cloned() {
                                self.emit_hir_release_if_owned(&slot, &ownership_slot, &mut out);
                                writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                                writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                            } else {
                                writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                            }
                        } else if let Some(ownership_slot) = aggregate_ownership.get(&reference.local).cloned() {
                            if Self::hir_expression_is_aggregate_copy(value) {
                                writeln!(out, "  call void @fusion_aggregate_retain(ptr {})", emitted).unwrap();
                            }
                            self.emit_hir_aggregate_release_if_owned(&slot, &ownership_slot, &mut out);
                            writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                            writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                        } else {
                            writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted, slot).unwrap();
                        }
                    }
                    S::Expression { expression, .. } => {
                        let _ = self.emit_hir_scalar_expr(
                            expression,
                            &[0],
                            &operation.local_references,
                            &operation.call_references,
                            &slots,
                            &mut out,
                        )?;
                    }
                    _ => return Err(self.unsupported("unsupported direct HIR operation")),
                }
            }
            // Release callable locals at CFG edges once no reachable successor
            // can read them. This is a conservative last-use approximation of
            // lexical scope exit: branch/match joins retain a value if any
            // successor may still use it, while goto/break/continue edges clean
            // values that are dead beyond that edge. Return performs its own
            // retain-result-then-release-all sequence below.
            if !matches!(&block.terminator, T::Return(_) | T::Unreachable | T::Open) {
                if let Some(live_after) = callable_live_after_by_block.get(&block.id) {
                    let mut live_through_terminator = live_after.clone();
                    for reference in &block.terminator_local_references {
                        if callable_local_ids.contains(&reference.local) {
                            live_through_terminator.insert(reference.local);
                        }
                    }
                    if let T::Match { arms, .. } = &block.terminator {
                        for arm in arms {
                            for reference in &arm.guard_local_references {
                                if callable_local_ids.contains(&reference.local) {
                                    live_through_terminator.insert(reference.local);
                                }
                            }
                        }
                    }
                    for local in &body.locals {
                        if callable_local_ids.contains(&local.id)
                            && !live_through_terminator.contains(&local.id)
                        {
                            if let (Some((_, slot)), Some(ownership_slot)) =
                                (slots.get(&local.id), callable_ownership.get(&local.id))
                            {
                                self.emit_hir_release_if_owned(slot, ownership_slot, &mut out);
                            }
                        }
                    }
                }
                if let Some(live_after) = aggregate_live_after_by_block.get(&block.id) {
                    let mut live_through_terminator = live_after.clone();
                    for reference in &block.terminator_local_references {
                        if aggregate_local_ids.contains(&reference.local) {
                            live_through_terminator.insert(reference.local);
                        }
                    }
                    if let T::Match { arms, .. } = &block.terminator {
                        for arm in arms {
                            for reference in &arm.guard_local_references {
                                if aggregate_local_ids.contains(&reference.local) {
                                    live_through_terminator.insert(reference.local);
                                }
                            }
                        }
                    }
                    for local in &body.locals {
                        if aggregate_local_ids.contains(&local.id)
                            && !live_through_terminator.contains(&local.id)
                        {
                            if let (Some((_, slot)), Some(ownership_slot)) =
                                (slots.get(&local.id), aggregate_ownership.get(&local.id))
                            {
                                self.emit_hir_aggregate_release_if_owned(slot, ownership_slot, &mut out);
                            }
                        }
                    }
                }
            }
            match &block.terminator {
                T::Goto(target) => {
                    if let Some(step) = loop_steps.get(target) {
                        writeln!(out, "  br label %{}", step).unwrap();
                    } else {
                        writeln!(out, "  br label %hir_bb_{}", target).unwrap();
                    }
                }
                T::Branch {
                    condition,
                    then_block,
                    else_block,
                } => {
                    let value = self.emit_hir_scalar_expr(
                        condition,
                        &[0],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                        &slots,
                        &mut out,
                    )?;
                    writeln!(
                        out,
                        "  br i1 {}, label %hir_bb_{}, label %hir_bb_{}",
                        value, then_block, else_block
                    )
                    .unwrap();
                }
                T::Return(Some(value)) => {
                    let emitted = self.emit_hir_scalar_expr(
                        value,
                        &[0],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                        &slots,
                        &mut out,
                    )?;
                    self.emit_callable_retain_for_hir_copy(value, return_type, &emitted, &mut out);
                    if return_is_nominal_aggregate && Self::hir_expression_is_aggregate_copy(value) {
                        writeln!(out, "  call void @fusion_aggregate_retain(ptr {})", emitted).unwrap();
                    }
                    self.emit_hir_release_all_owned(&body.locals, &slots, &callable_ownership, &mut out);
                    self.emit_hir_release_all_owned_aggregates(&body.locals, &slots, &aggregate_ownership, &mut out);
                    writeln!(out, "  ret {} {}", return_type.text(), emitted).unwrap();
                }
                T::Return(None) => {
                    self.emit_hir_release_all_owned(&body.locals, &slots, &callable_ownership, &mut out);
                    self.emit_hir_release_all_owned_aggregates(&body.locals, &slots, &aggregate_ownership, &mut out);
                    match return_type {
                    LlType::Void => out.push_str("  ret void\n"),
                    LlType::I64 => out.push_str("  ret i64 0\n"),
                    LlType::I1 => out.push_str("  ret i1 false\n"),
                    LlType::F64 => out.push_str("  ret double 0.0\n"),
                    LlType::Ptr => out.push_str("  ret ptr null\n"),
                    LlType::Callable => out.push_str("  ret %FusionCallable zeroinitializer\n"),
                    }
                }
                T::For {
                    local,
                    start,
                    end,
                    body: body_target,
                    exit,
                    ..
                } => {
                    let (local_ty, slot) = slots
                        .get(local)
                        .cloned()
                        .ok_or_else(|| self.unsupported("HIR counted-loop local slot missing"))?;
                    if local_ty != LlType::I64 {
                        return Err(self.unsupported(
                            "direct HIR counted loops currently require integer variables",
                        ));
                    }
                    let start_value = self.emit_hir_scalar_expr(
                        start,
                        &[0],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                        &slots,
                        &mut out,
                    )?;
                    let end_value = self.emit_hir_scalar_expr(
                        end,
                        &[1],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                        &slots,
                        &mut out,
                    )?;
                    writeln!(out, "  store i64 {}, ptr {}", start_value, slot).unwrap();
                    let cond_label = format!("hir_for_cond_{}", block.id);
                    let step_label = format!("hir_for_step_{}", block.id);
                    loop_steps.insert(block.id, step_label.clone());
                    writeln!(out, "  br label %{}", cond_label).unwrap();
                    writeln!(out, "{}:", cond_label).unwrap();
                    let current = self.temp();
                    writeln!(out, "  {} = load i64, ptr {}", current, slot).unwrap();
                    let condition = self.temp();
                    writeln!(
                        out,
                        "  {} = icmp slt i64 {}, {}",
                        condition, current, end_value
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "  br i1 {}, label %hir_bb_{}, label %hir_bb_{}",
                        condition, body_target, exit
                    )
                    .unwrap();
                    writeln!(out, "{}:", step_label).unwrap();
                    let current = self.temp();
                    writeln!(out, "  {} = load i64, ptr {}", current, slot).unwrap();
                    let incremented = self.temp();
                    writeln!(out, "  {} = add i64 {}, 1", incremented, current).unwrap();
                    writeln!(out, "  store i64 {}, ptr {}", incremented, slot).unwrap();
                    writeln!(out, "  br label %{}", cond_label).unwrap();
                }
                T::Match {
                    value,
                    arms,
                    fallback,
                } => {
                    let scrutinee_is_fresh_aggregate = self.hir_expression_is_nominal_aggregate(
                        value,
                        &[0],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                    ) && !Self::hir_expression_is_aggregate_copy(value);
                    let scrutinee = self.emit_hir_scalar_expr(
                        value,
                        &[0],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                        &slots,
                        &mut out,
                    )?;
                    let value_ty = hir_expr_scalar_type(
                        value,
                        &[0],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                        &slots,
                    )
                    .ok_or_else(|| {
                        self.unsupported("direct HIR match requires a scalar scrutinee")
                    })?;
                    for (index, arm) in arms.iter().enumerate() {
                        let next = if index + 1 == arms.len() {
                            format!("hir_match_fallback_{}", block.id)
                        } else {
                            format!("hir_match_{}_{}", block.id, index + 1)
                        };
                        let condition = self.emit_hir_pattern_condition(
                            &arm.pattern,
                            value_ty,
                            &scrutinee,
                            &mut out,
                        )?;
                        if let Some(condition) = condition {
                            writeln!(
                                out,
                                "  br i1 {}, label %hir_match_arm_{}_{}, label %{}",
                                condition, block.id, index, next
                            )
                            .unwrap();
                        } else {
                            writeln!(out, "  br label %hir_match_arm_{}_{}", block.id, index)
                                .unwrap();
                        }
                        writeln!(out, "hir_match_arm_{}_{}:", block.id, index).unwrap();
                        for binding in &arm.bindings {
                            if !binding.path.is_empty() {
                                return Err(self.unsupported("direct HIR match binding currently supports whole-scrutinee scalar bindings"));
                            }
                            let (binding_ty, slot) =
                                slots.get(&binding.local).cloned().ok_or_else(|| {
                                    self.unsupported("HIR match binding local slot missing")
                                })?;
                            if binding_ty != value_ty {
                                return Err(self.unsupported(
                                    "HIR match binding type differs from scalar scrutinee type",
                                ));
                            }
                            if binding_ty == LlType::Callable {
                                writeln!(out, "  call void @fusion_callable_retain(%FusionCallable {})", scrutinee).unwrap();
                                if let Some(ownership_slot) = callable_ownership.get(&binding.local).cloned() {
                                    self.emit_hir_release_if_owned(&slot, &ownership_slot, &mut out);
                                    writeln!(out, "  store %FusionCallable {}, ptr {}", scrutinee, slot).unwrap();
                                    writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                                } else {
                                    writeln!(out, "  store %FusionCallable {}, ptr {}", scrutinee, slot).unwrap();
                                }
                            } else if let Some(ownership_slot) = aggregate_ownership.get(&binding.local).cloned() {
                                // Always retain: a failed guard falls through to a later
                                // arm that may bind the same scrutinee, so each binding
                                // must hold a reference of its own.
                                writeln!(out, "  call void @fusion_aggregate_retain(ptr {})", scrutinee).unwrap();
                                self.emit_hir_aggregate_release_if_owned(&slot, &ownership_slot, &mut out);
                                writeln!(out, "  store ptr {}, ptr {}", scrutinee, slot).unwrap();
                                writeln!(out, "  store i1 true, ptr {}", ownership_slot).unwrap();
                            } else {
                                writeln!(
                                    out,
                                    "  store {} {}, ptr {}",
                                    binding_ty.text(),
                                    scrutinee,
                                    slot
                                )
                                .unwrap();
                            }
                        }
                        if let Some(guard) = &arm.guard {
                            let guard_value = self.emit_hir_scalar_expr(
                                guard,
                                &[0],
                                &arm.guard_local_references,
                                &arm.guard_call_references,
                                &slots,
                                &mut out,
                            )?;
                            let guard_next = if index + 1 == arms.len() {
                                format!("hir_match_fallback_{}", block.id)
                            } else {
                                format!("hir_match_{}_{}", block.id, index + 1)
                            };
                            let guard_pass = format!("hir_match_guard_pass_{}_{}", block.id, index);
                            let guard_fail = format!("hir_match_guard_fail_{}_{}", block.id, index);
                            writeln!(
                                out,
                                "  br i1 {}, label %{}, label %{}",
                                guard_value, guard_pass, guard_fail
                            )
                            .unwrap();

                            // A failed guard abandons this arm's bindings. Release
                            // their independently retained references before trying
                            // the next arm; the scrutinee itself remains alive until
                            // a later arm succeeds or the match reaches fallback.
                            writeln!(out, "{}:", guard_fail).unwrap();
                            for binding in &arm.bindings {
                                let Some((binding_ty, slot)) = slots.get(&binding.local).cloned() else {
                                    continue;
                                };
                                if binding_ty == LlType::Callable {
                                    if let Some(ownership_slot) = callable_ownership.get(&binding.local).cloned() {
                                        self.emit_hir_release_if_owned(&slot, &ownership_slot, &mut out);
                                    }
                                } else if let Some(ownership_slot) = aggregate_ownership.get(&binding.local).cloned() {
                                    self.emit_hir_aggregate_release_if_owned(&slot, &ownership_slot, &mut out);
                                }
                            }
                            writeln!(out, "  br label %{}", guard_next).unwrap();

                            writeln!(out, "{}:", guard_pass).unwrap();
                            if scrutinee_is_fresh_aggregate {
                                // The binding(s) now own their retained references;
                                // drop the original reference produced by the call.
                                writeln!(out, "  call void @fusion_aggregate_release(ptr {})", scrutinee).unwrap();
                            }
                            writeln!(out, "  br label %hir_bb_{}", arm.block).unwrap();
                        } else {
                            if scrutinee_is_fresh_aggregate {
                                // No later arm can inspect this value after an
                                // unguarded pattern succeeds.
                                writeln!(out, "  call void @fusion_aggregate_release(ptr {})", scrutinee).unwrap();
                            }
                            writeln!(out, "  br label %hir_bb_{}", arm.block).unwrap();
                        }
                        if index + 1 < arms.len() {
                            writeln!(out, "hir_match_{}_{}:", block.id, index + 1).unwrap();
                        }
                    }
                    writeln!(out, "hir_match_fallback_{}:", block.id).unwrap();
                    if scrutinee_is_fresh_aggregate {
                        // No arm accepted the fresh scrutinee, so the match owns
                        // the only remaining reference and must release it here.
                        writeln!(out, "  call void @fusion_aggregate_release(ptr {})", scrutinee).unwrap();
                    }
                    writeln!(out, "  br label %hir_bb_{}", fallback).unwrap();
                }
                T::Break(Some(target)) => writeln!(out, "  br label %hir_bb_{}", target).unwrap(),
                T::Continue(Some(target)) => {
                    if let Some(step) = loop_steps.get(target) {
                        writeln!(out, "  br label %{}", step).unwrap();
                    } else {
                        writeln!(out, "  br label %hir_bb_{}", target).unwrap();
                    }
                }
                T::Break(None) | T::Continue(None) => {
                    return Err(self.unsupported("unresolved HIR loop-control target"))
                }
                T::Unreachable => out.push_str("  unreachable\n"),
                T::ForEach {
                    local,
                    iterable,
                    body: body_target,
                    exit,
                    ..
                } => {
                    let element_hir_type = match block.terminator_expression_types.iter().find(|typed| typed.path == vec![0]).map(|typed| &typed.ty) {
                        Some(crate::hir::HirType::Array(element)) => (**element).clone(),
                        _ => return Err(self.unsupported("direct HIR foreach currently requires an array with a resolved element type")),
                    };
                    let element_ty = hir_scalar_llvm_type(&element_hir_type).ok_or_else(|| {
                        self.unsupported("direct HIR foreach requires scalar array elements")
                    })?;
                    let (local_ty, _) = slots
                        .get(local)
                        .cloned()
                        .ok_or_else(|| self.unsupported("HIR foreach local slot missing"))?;
                    if local_ty != element_ty {
                        return Err(self.unsupported(
                            "HIR foreach local type does not match array element type",
                        ));
                    }
                    let collection = self.emit_hir_scalar_expr(
                        iterable,
                        &[0],
                        &block.terminator_local_references,
                        &block.terminator_call_references,
                        &slots,
                        &mut out,
                    )?;
                    let collection_slot = format!("%hir_foreach_collection_{}", block.id);
                    let index_slot = format!("%hir_foreach_index_{}", block.id);
                    let length_slot = format!("%hir_foreach_length_{}", block.id);
                    writeln!(out, "  {} = alloca ptr, align 8", collection_slot).unwrap();
                    writeln!(out, "  store ptr {}, ptr {}", collection, collection_slot).unwrap();
                    writeln!(out, "  {} = alloca i64, align 8", index_slot).unwrap();
                    writeln!(out, "  store i64 0, ptr {}", index_slot).unwrap();
                    writeln!(out, "  {} = alloca i64, align 8", length_slot).unwrap();
                    let length = self.temp();
                    writeln!(
                        out,
                        "  {} = call i64 @fusion_tuple_len(ptr {})",
                        length, collection
                    )
                    .unwrap();
                    writeln!(out, "  store i64 {}, ptr {}", length, length_slot).unwrap();
                    let cond_label = format!("hir_foreach_cond_{}", block.id);
                    let step_label = format!("hir_foreach_step_{}", block.id);
                    loop_steps.insert(block.id, step_label.clone());
                    foreach_bindings.insert(
                        *body_target,
                        (*local, collection_slot, index_slot.clone(), element_ty),
                    );
                    writeln!(out, "  br label %{}", cond_label).unwrap();
                    writeln!(out, "{}:", cond_label).unwrap();
                    let index = self.temp();
                    writeln!(out, "  {} = load i64, ptr {}", index, index_slot).unwrap();
                    let limit = self.temp();
                    writeln!(out, "  {} = load i64, ptr {}", limit, length_slot).unwrap();
                    let in_bounds = self.temp();
                    writeln!(out, "  {} = icmp slt i64 {}, {}", in_bounds, index, limit).unwrap();
                    writeln!(
                        out,
                        "  br i1 {}, label %hir_bb_{}, label %hir_bb_{}",
                        in_bounds, body_target, exit
                    )
                    .unwrap();
                    writeln!(out, "{}:", step_label).unwrap();
                    let current = self.temp();
                    writeln!(out, "  {} = load i64, ptr {}", current, index_slot).unwrap();
                    let next = self.temp();
                    writeln!(out, "  {} = add i64 {}, 1", next, current).unwrap();
                    writeln!(out, "  store i64 {}, ptr {}", next, index_slot).unwrap();
                    writeln!(out, "  br label %{}", cond_label).unwrap();
                }
                T::Open => return Err(self.unsupported("unterminated HIR basic block")),
            }
        }
        out.push_str("}\n");
        Ok(out)
    }

    /// Find callable locals referenced in any block reachable from the given
    /// successor set. The result is deliberately conservative across branches:
    /// a local is kept alive if even one reachable path can still read it.
    fn hir_callable_references_reachable_from(
        body: &crate::hir::HirBody,
        starts: &[u32],
        callable_locals: &HashSet<crate::hir::HirLocalId>,
    ) -> HashSet<crate::hir::HirLocalId> {
        let blocks_by_id: HashMap<u32, &crate::hir::HirBasicBlock> =
            body.blocks.iter().map(|block| (block.id, block)).collect();
        let mut pending: Vec<u32> = starts.to_vec();
        let mut visited = HashSet::new();
        let mut live = HashSet::new();
        while let Some(block_id) = pending.pop() {
            if !visited.insert(block_id) {
                continue;
            }
            let Some(block) = blocks_by_id.get(&block_id).copied() else {
                continue;
            };
            for operation in &block.operations {
                for reference in &operation.local_references {
                    if callable_locals.contains(&reference.local) {
                        live.insert(reference.local);
                    }
                }
            }
            for reference in &block.terminator_local_references {
                if callable_locals.contains(&reference.local) {
                    live.insert(reference.local);
                }
            }
            if let crate::hir::HirTerminator::Match { arms, .. } = &block.terminator {
                for arm in arms {
                    for reference in &arm.guard_local_references {
                        if callable_locals.contains(&reference.local) {
                            live.insert(reference.local);
                        }
                    }
                }
            }
            pending.extend(block.successors());
        }
        live
    }

    fn emit_hir_pattern_condition(
        &mut self,
        pattern: &crate::hir::HirPattern,
        value_ty: LlType,
        value: &str,
        out: &mut String,
    ) -> Result<Option<String>, FusionError> {
        use crate::hir::HirPattern as P;
        match pattern {
            P::Wildcard | P::Identifier(_) => Ok(None),
            P::At { pattern, .. } => self.emit_hir_pattern_condition(pattern, value_ty, value, out),
            P::Number(expected) if value_ty == LlType::I64 => {
                let temp = self.temp(); writeln!(out, "  {} = icmp eq i64 {}, {}", temp, value, expected).unwrap(); Ok(Some(temp))
            }
            P::Boolean(expected) if value_ty == LlType::I1 => {
                let literal = if *expected { "true" } else { "false" };
                let temp = self.temp(); writeln!(out, "  {} = icmp eq i1 {}, {}", temp, value, literal).unwrap(); Ok(Some(temp))
            }
            P::Range { start, end, inclusive } if value_ty == LlType::I64 => {
                let lower = self.temp(); writeln!(out, "  {} = icmp sge i64 {}, {}", lower, value, start).unwrap();
                let upper = self.temp(); writeln!(out, "  {} = icmp {} i64 {}, {}", upper, if *inclusive { "sle" } else { "slt" }, value, end).unwrap();
                let both = self.temp(); writeln!(out, "  {} = and i1 {}, {}", both, lower, upper).unwrap(); Ok(Some(both))
            }
            P::Or(alternatives) => {
                let mut combined: Option<String> = None;
                for alternative in alternatives {
                    let Some(next) = self.emit_hir_pattern_condition(alternative, value_ty, value, out)? else { return Ok(None); };
                    combined = Some(if let Some(previous) = combined {
                        let joined = self.temp(); writeln!(out, "  {} = or i1 {}, {}", joined, previous, next).unwrap(); joined
                    } else { next });
                }
                Ok(combined)
            }
            _ => Err(self.unsupported("direct HIR match currently supports wildcard, integer, boolean, range, and or-pattern tests")),
        }
    }

    /// Attach a destructor to tuple/array storage when it owns callable boxes
    /// or refcounted nominal aggregates. Callable pairs are boxed in tracked
    /// heap allocations; aggregate elements are stored as raw pointers that the
    /// container owns one reference to. The tuple cleanup pass invokes this
    /// callback before freeing the tuple's slot allocation, so each owned
    /// element reference is released exactly once.
    fn emit_tuple_callable_destructor(
        &mut self,
        callable_indices: &[usize],
        aggregate_indices: &[usize],
        collection: &str,
        out: &mut String,
    ) {
        if callable_indices.is_empty() && aggregate_indices.is_empty() {
            return;
        }
        let id = self.next_tuple_drop;
        self.next_tuple_drop += 1;
        let symbol = format!("_Ffusion_tuple_drop_{}", id);
        let mut definition = format!("define void @{}(ptr %data) {{\nentry:\n", symbol);
        for (ordinal, index) in callable_indices.iter().enumerate() {
            writeln!(definition, "  %slot{} = getelementptr inbounds i64, ptr %data, i64 {}", ordinal, index).unwrap();
            writeln!(definition, "  %encoded{} = load i64, ptr %slot{}", ordinal, ordinal).unwrap();
            writeln!(definition, "  %box{} = inttoptr i64 %encoded{} to ptr", ordinal, ordinal).unwrap();
            writeln!(definition, "  %callable{} = load %FusionCallable, ptr %box{}, align 8", ordinal, ordinal).unwrap();
            writeln!(definition, "  call void @fusion_callable_release(%FusionCallable %callable{})", ordinal).unwrap();
        }
        for (ordinal, index) in aggregate_indices.iter().enumerate() {
            writeln!(definition, "  %aggregate_slot{} = getelementptr inbounds i64, ptr %data, i64 {}", ordinal, index).unwrap();
            writeln!(definition, "  %aggregate_encoded{} = load i64, ptr %aggregate_slot{}", ordinal, ordinal).unwrap();
            writeln!(definition, "  %aggregate_element{} = inttoptr i64 %aggregate_encoded{} to ptr", ordinal, ordinal).unwrap();
            writeln!(definition, "  call void @fusion_aggregate_release(ptr %aggregate_element{})", ordinal).unwrap();
        }
        definition.push_str("  ret void\n}\n");
        self.module.push_str(&definition);
        self.module.push('\n');
        let destructor_slot = self.temp();
        writeln!(out, "  {} = getelementptr inbounds i64, ptr {}, i64 -1", destructor_slot, collection).unwrap();
        writeln!(out, "  store ptr @{}, ptr {}, align 8", symbol, destructor_slot).unwrap();
    }

    fn emit_hir_scalar_expr(
        &mut self,
        expression: &crate::hir::HirExpression,
        path: &[u32],
        refs: &[crate::hir::HirLocalReference],
        calls: &[crate::hir::HirCallReference],
        slots: &HashMap<crate::hir::HirLocalId, (LlType, String)>,
        out: &mut String,
    ) -> Result<String, FusionError> {
        use crate::hir::{HirExpression as E, HirOperator as O, HirUnaryOperator as U};
        match expression {
            E::Number(n) => Ok(n.to_string()),
            E::Float(value) => Ok(format!("{:.17e}", value)),
            E::Boolean(v) => Ok(if *v { "true" } else { "false" }.into()),
            E::String(value) => Ok(self.string_ptr(value)),
            E::Array(elements) | E::Tuple(elements) => {
                let collection = self.temp();
                writeln!(
                    out,
                    "  {} = call ptr @fusion_tuple_new(i64 {})",
                    collection,
                    elements.len()
                )
                .unwrap();
                let mut element_type: Option<LlType> = None;
                let mut callable_indices = Vec::new();
                let mut aggregate_indices = Vec::new();
                for (index, element) in elements.iter().enumerate() {
                    let mut child_path = path.to_vec();
                    child_path.push(index as u32);
                    let value =
                        self.emit_hir_scalar_expr(element, &child_path, refs, calls, slots, out)?;
                    let ty = hir_expr_scalar_type(element, &child_path, refs, calls, slots)
                        .ok_or_else(|| self.unsupported("HIR array element type is unresolved"))?;
                    if let Some(previous) = element_type {
                        if previous != ty {
                            return Err(self
                                .unsupported("heterogeneous HIR array elements are unsupported"));
                        }
                    } else {
                        element_type = Some(ty);
                    }
                    let encoded = match ty {
                        LlType::I64 => value,
                        LlType::I1 => {
                            let widened = self.temp();
                            writeln!(out, "  {} = zext i1 {} to i64", widened, value).unwrap();
                            widened
                        }
                        LlType::F64 => {
                            let bits = self.temp();
                            writeln!(out, "  {} = bitcast double {} to i64", bits, value).unwrap();
                            bits
                        }
                        LlType::Ptr => {
                            // A nominal aggregate stored in a container gains an owning
                            // reference: copies of existing locals are retained, while a
                            // fresh call result transfers its reference to the container.
                            if self.hir_expression_is_nominal_aggregate(element, &child_path, refs, calls) {
                                aggregate_indices.push(index);
                                if Self::hir_expression_is_aggregate_copy(element) {
                                    writeln!(out, "  call void @fusion_aggregate_retain(ptr {})", value).unwrap();
                                }
                            }
                            let bits = self.temp();
                            writeln!(out, "  {} = ptrtoint ptr {} to i64", bits, value).unwrap();
                            bits
                        }
                        LlType::Callable => {
                            callable_indices.push(index);
                            self.emit_callable_retain_for_hir_copy(element, ty, &value, out);
                            let pair_storage = self.temp();
                            writeln!(out, "  {} = call ptr @fusion_heap_alloc(i64 16)", pair_storage).unwrap();
                            writeln!(out, "  store %FusionCallable {}, ptr {}, align 8", value, pair_storage).unwrap();
                            let bits = self.temp();
                            writeln!(out, "  {} = ptrtoint ptr {} to i64", bits, pair_storage).unwrap();
                            bits
                        }
                        LlType::Void => {
                            return Err(
                                self.unsupported("void values cannot be stored in HIR arrays")
                            )
                        }
                    };
                    let element_slot = self.temp();
                    writeln!(
                        out,
                        "  {} = getelementptr inbounds i64, ptr {}, i64 {}",
                        element_slot, collection, index
                    )
                    .unwrap();
                    writeln!(out, "  store i64 {}, ptr {}", encoded, element_slot).unwrap();
                }
                self.emit_tuple_callable_destructor(&callable_indices, &aggregate_indices, &collection, out);
                Ok(collection)
            }
            E::Identifier { .. } => {
                let r = refs
                    .iter()
                    .find(|r| r.path == path)
                    .ok_or_else(|| self.unsupported("unresolved HIR local read"))?;
                let (ty, slot) = slots
                    .get(&r.local)
                    .cloned()
                    .ok_or_else(|| self.unsupported("HIR local slot missing"))?;
                let temp = self.temp();
                writeln!(out, "  {} = load {}, ptr {}", temp, ty.text(), slot).unwrap();
                Ok(temp)
            }
            E::Call { arguments, .. } => {
                self.emit_hir_call_expression(path, false, None, arguments, refs, calls, slots, out)
            }
            E::MethodCall {
                object, arguments, ..
            } => self.emit_hir_call_expression(
                path,
                true,
                Some(object),
                arguments,
                refs,
                calls,
                slots,
                out,
            ),
            E::Binary {
                left,
                operator,
                right,
            } => {
                let mut lp = path.to_vec();
                lp.push(0);
                let mut rp = path.to_vec();
                rp.push(1);
                let l = self.emit_hir_scalar_expr(left, &lp, refs, calls, slots, out)?;
                let r = self.emit_hir_scalar_expr(right, &rp, refs, calls, slots, out)?;
                let ty = hir_expr_scalar_type(left, &lp, refs, calls, slots).unwrap_or(LlType::I64);
                if matches!(ty, LlType::I64) {
                    match operator {
                        O::Plus => return Ok(self.emit_checked_i64_arithmetic("sadd", &l, &r, out)),
                        O::Minus => return Ok(self.emit_checked_i64_arithmetic("ssub", &l, &r, out)),
                        O::Multiply => {
                            return Ok(self.emit_checked_i64_arithmetic("smul", &l, &r, out))
                        }
                        O::Divide => return Ok(self.emit_checked_i64_division(&l, &r, out)),
                        _ => {}
                    }
                }
                let op = match (operator, ty) {
                    (O::Plus, LlType::I64) => format!("add i64 {}, {}", l, r),
                    (O::Minus, LlType::I64) => format!("sub i64 {}, {}", l, r),
                    (O::Multiply, LlType::I64) => format!("mul i64 {}, {}", l, r),
                    (O::Divide, LlType::I64) => format!("sdiv i64 {}, {}", l, r),
                    (O::Equal, LlType::I64) => format!("icmp eq i64 {}, {}", l, r),
                    (O::NotEqual, LlType::I64) => format!("icmp ne i64 {}, {}", l, r),
                    (O::Less, LlType::I64) => format!("icmp slt i64 {}, {}", l, r),
                    (O::LessEqual, LlType::I64) => format!("icmp sle i64 {}, {}", l, r),
                    (O::Greater, LlType::I64) => format!("icmp sgt i64 {}, {}", l, r),
                    (O::GreaterEqual, LlType::I64) => format!("icmp sge i64 {}, {}", l, r),
                    (O::And, LlType::I1) => format!("and i1 {}, {}", l, r),
                    (O::Or, LlType::I1) => format!("or i1 {}, {}", l, r),
                    _ => return Err(self.unsupported("unsupported HIR scalar operator/type")),
                };
                let temp = self.temp();
                writeln!(out, "  {} = {}", temp, op).unwrap();
                Ok(temp)
            }
            E::Unary {
                operator,
                expression,
            } => {
                let mut child = path.to_vec();
                child.push(0);
                let value =
                    self.emit_hir_scalar_expr(expression, &child, refs, calls, slots, out)?;
                if matches!(operator, U::Negate) {
                    return Ok(self.emit_checked_i64_arithmetic("ssub", "0", &value, out));
                }
                let temp = self.temp();
                match operator {
                    U::Negate => writeln!(out, "  {} = sub i64 0, {}", temp, value).unwrap(),
                    U::Not => writeln!(out, "  {} = xor i1 {}, true", temp, value).unwrap(),
                    _ => return Err(self.unsupported("unsupported HIR unary operator")),
                };
                Ok(temp)
            }
            _ => Err(self.unsupported("unsupported HIR scalar expression")),
        }
    }

    fn emit_hir_call_expression(
        &mut self,
        path: &[u32],
        is_method: bool,
        receiver: Option<&crate::hir::HirExpression>,
        arguments: &[crate::hir::HirExpression],
        refs: &[crate::hir::HirLocalReference],
        calls: &[crate::hir::HirCallReference],
        slots: &HashMap<crate::hir::HirLocalId, (LlType, String)>,
        out: &mut String,
    ) -> Result<String, FusionError> {
        let reference = calls
            .iter()
            .find(|reference| reference.path == path)
            .ok_or_else(|| self.unsupported("HIR call has no resolved declaration identity"))?;
        let call = &reference.call;
        if (call.kind == crate::hir::HirCallKind::Method) != is_method {
            return Err(self.unsupported("HIR call kind does not match expression"));
        }
        if call.is_async {
            return Err(
                self.unsupported("async HIR calls remain on the compatibility backend path")
            );
        }
        let symbol = self
            .function_symbols_by_id
            .get(&call.declaration)
            .cloned()
            .ok_or_else(|| {
                self.unsupported(format!(
                    "no LLVM symbol registered for HIR declaration {}::{}",
                    call.declaration.module, call.declaration.name
                ))
            })?;
        let return_ty = hir_scalar_llvm_type(&call.return_hir_type)
            .filter(|ty| *ty != LlType::Void)
            .ok_or_else(|| {
                self.unsupported("direct HIR calls currently require a scalar non-void return type")
            })?;
        let mut argument_values: Vec<(LlType, String)> = Vec::new();
        if let Some(receiver) = receiver {
            let receiver_ty = call
                .receiver_hir_type
                .as_ref()
                .and_then(hir_scalar_llvm_type)
                .ok_or_else(|| {
                    self.unsupported("direct HIR method calls require a supported receiver type")
                })?;
            let mut receiver_path = path.to_vec();
            receiver_path.push(0);
            let value =
                self.emit_hir_scalar_expr(receiver, &receiver_path, refs, calls, slots, out)?;
            argument_values.push((receiver_ty, value));
        }
        if arguments.len() != call.argument_hir_types.len()
            || arguments.len() != call.parameter_hir_types.len()
        {
            return Err(self.unsupported("resolved HIR call argument signature is incomplete"));
        }
        for (index, argument) in arguments.iter().enumerate() {
            let expected = hir_scalar_llvm_type(&call.parameter_hir_types[index])
                .or_else(|| hir_scalar_llvm_type(&call.argument_hir_types[index]))
                .ok_or_else(|| self.unsupported("direct HIR call argument type is not scalar"))?;
            let actual = hir_scalar_llvm_type(&call.argument_hir_types[index])
                .ok_or_else(|| self.unsupported("direct HIR call argument type is unresolved"))?;
            if expected != actual {
                return Err(self.unsupported(
                    "direct HIR call argument type does not match resolved parameter type",
                ));
            }
            let child_index = index as u32 + if is_method { 1 } else { 0 };
            let mut argument_path = path.to_vec();
            argument_path.push(child_index);
            let value =
                self.emit_hir_scalar_expr(argument, &argument_path, refs, calls, slots, out)?;
            argument_values.push((expected, value));
        }
        let target_signature = self.functions.get(&symbol).cloned().ok_or_else(|| {
            self.unsupported("resolved HIR call target has no registered LLVM signature")
        })?;
        if target_signature.ret != return_ty
            || target_signature.params.len() != argument_values.len()
            || target_signature
                .params
                .iter()
                .zip(&argument_values)
                .any(|(expected, (actual, _))| expected != actual)
        {
            return Err(self.unsupported(
                "resolved HIR call signature does not match the registered LLVM function ABI",
            ));
        }
        let args = argument_values
            .iter()
            .map(|(ty, value)| format!("{} {}", ty.text(), value))
            .collect::<Vec<_>>()
            .join(", ");
        let result = self.temp();
        writeln!(
            out,
            "  {} = call {} @{}({})",
            result,
            return_ty.text(),
            sanitize_symbol(&symbol),
            args
        )
        .unwrap();
        Ok(result)
    }

    fn emit_function(
        &mut self,
        stmt: &Statement,
        name: &str,
        emitted_symbol: &str,
        owner_identity: Option<&crate::hir::HirDefinitionId>,
    ) -> Result<(), FusionError> {
        let Statement::Function {
            parameters, body, return_type, ..
        } = stmt
        else {
            return Ok(());
        };
        let sig = self
            .functions
            .get(emitted_symbol)
            .or_else(|| self.functions.get(name))
            .cloned()
            .ok_or_else(|| self.unsupported(format!(
                "missing LLVM signature for function '{}' (symbol '{}')",
                name, emitted_symbol
            )))?;
        let hir_body = self
            .hir_bodies
            .iter()
            .find(|body| {
                if let Some(identity) = owner_identity {
                    body.owner.as_ref() == Some(identity)
                } else {
                    body.name == name
                        && self
                            .current_module
                            .as_deref()
                            .map(|module| module == body.module)
                            .unwrap_or(true)
                        && body
                            .owner
                            .as_ref()
                            .map(|owner| owner.kind == crate::hir::HirDefinitionKind::Function)
                            .unwrap_or(false)
                }
            })
            .cloned();
        if let Some(body) = hir_body.as_ref() {
            let parameter_types: Vec<_> = body
                .locals
                .iter()
                .filter(|local| local.parameter)
                .map(|local| local.ty.clone())
                .collect();
            let return_type = match sig.ret {
                LlType::I64 => crate::hir::HirType::Num,
                LlType::I1 => crate::hir::HirType::Bool,
                LlType::F64 => crate::hir::HirType::Float,
                LlType::Ptr => crate::hir::HirType::String,
                LlType::Callable => owner_identity
                    .and_then(|identity| self.callable_return_signatures_by_function.get(identity))
                    .cloned()
                    .unwrap_or(crate::hir::HirType::Unknown),
                LlType::Void => crate::hir::HirType::Void,
            };
            let signature_matches = parameter_types.len() == sig.params.len()
                && parameter_types
                    .iter()
                    .zip(&sig.params)
                    .all(|(hir, llvm)| hir_scalar_llvm_type(hir) == Some(*llvm));
            if signature_matches {
                if let Ok(llvm_body) =
                    self.emit_hir_body(&body, emitted_symbol, &parameter_types, &return_type)
                {
                    self.module.push_str(&llvm_body);
                    return Ok(());
                }
            }
        }
        self.reset_function_state(sig.ret);
        self.current_ret_integer_type = return_type
            .as_deref()
            .filter(|name| matches!(*name, "i8" | "i16" | "i32" | "u8" | "u16" | "u32"))
            .map(str::to_string);
        if let Some(body) = hir_body.as_ref() {
            // Source-preserving AST emission is still used for indirect calls.
            // Carry the authoritative structural signatures of callable
            // parameters into that compatibility path.
            self.remember_callable_parameter_signatures(body);
        }
        let mut b = String::new();
        write!(
            b,
            "define {} @{}(",
            sig.ret.text(),
            sanitize_symbol(emitted_symbol)
        )
        .unwrap();
        for (i, p) in sig.params.iter().enumerate() {
            if i > 0 {
                b.push_str(", ");
            }
            write!(b, "{} %arg{}", p.text(), i).unwrap();
        }
        b.push_str(") {\nentry:\n");
        let parameter_offset = sig.params.len().saturating_sub(parameters.len());
        for (i, p) in parameters.iter().enumerate() {
            let argument_index = i + parameter_offset;
            let ty = sig.params[argument_index];
            let slot = format!("%local_{}", sanitize_symbol(&p.name));
            writeln!(b, "  {} = alloca {}, align 8", slot, ty.text()).unwrap();
            if let Some(integer_type) = p.type_name.as_deref() {
                self.emit_integer_range_check(integer_type, &format!("%arg{}", argument_index), &mut b);
                if matches!(integer_type, "i8" | "i16" | "i32" | "u8" | "u16" | "u32") {
                    self.integer_types_by_local.insert(p.name.clone(), integer_type.to_string());
                }
            }
            writeln!(
                b,
                "  store {} %arg{}, ptr {}",
                ty.text(),
                argument_index,
                slot
            )
            .unwrap();
            self.locals.insert(p.name.clone(), (ty, slot));
            if let Some(identity) = p
                .type_name
                .as_deref()
                .and_then(|name| self.nominal_identity_for_type_name(name))
            {
                self.nominal_types_by_local.insert(p.name.clone(), identity);
            }
        }
        self.emit_statements(body, &mut b)?;
        if !Self::output_ends_in_terminator(&b) {
            self.emit_ast_release_owned_callables(&mut b);
            match sig.ret {
                LlType::Void => writeln!(b, "  ret void").unwrap(),
                LlType::I64 => writeln!(b, "  ret i64 0").unwrap(),
                LlType::I1 => writeln!(b, "  ret i1 false").unwrap(),
                LlType::F64 => writeln!(b, "  ret double 0.0").unwrap(),
                LlType::Ptr => writeln!(b, "  ret ptr null").unwrap(),
                LlType::Callable => writeln!(b, "  ret %FusionCallable zeroinitializer").unwrap(),
            }
        }
        writeln!(b, "}}").unwrap();
        self.module.push_str(&b);
        Ok(())
    }

    fn emit_statements(&mut self, body: &[Statement], out: &mut String) -> Result<(), FusionError> {
        for statement in body {
            self.emit_statement(statement, out)?;
            if Self::output_ends_in_terminator(out) {
                break;
            }
        }
        Ok(())
    }

    fn remember_callable_parameter_signatures(&mut self, body: &crate::hir::HirBody) {
        for local in body.locals.iter().filter(|local| local.parameter) {
            if matches!(&local.ty, crate::hir::HirType::Function { .. }) {
                self.callable_signatures_by_local
                    .insert(local.name.clone(), local.ty.clone());
            }
        }
    }

    fn hir_type_from_fusion_type(&self, ty: &Type) -> Option<crate::hir::HirType> {
        use crate::hir::HirType;

        Some(match ty {
            Type::Num => HirType::Num,
            Type::Float => HirType::Float,
            Type::Bool => HirType::Bool,
            Type::String => HirType::String,
            Type::Void => HirType::Void,
            Type::Array(element) => {
                HirType::Array(Box::new(self.hir_type_from_fusion_type(element)?))
            }
            Type::Tuple(elements) => HirType::Tuple(
                elements
                    .iter()
                    .map(|element| self.hir_type_from_fusion_type(element))
                    .collect::<Option<Vec<_>>>()?,
            ),
            Type::Function(parameters, return_type) => HirType::Function {
                parameters: parameters
                    .iter()
                    .map(|parameter| self.hir_type_from_fusion_type(parameter))
                    .collect::<Option<Vec<_>>>()?,
                return_type: Box::new(self.hir_type_from_fusion_type(return_type)?),
            },
            Type::Struct(name) | Type::Enum(name) => {
                HirType::Nominal(self.nominal_identity_for_type_name(name)?)
            }
            Type::Generic(name) if name == "*opaque" => HirType::Reference {
                mutable: false,
                inner: Box::new(HirType::Unknown),
            },
            Type::Generic(name) => HirType::Generic(name.clone()),
            _ => return None,
        })
    }

    fn remember_callable_signature_for_local(&mut self, local: &str, value: &Expression) {
        let signature = match value {
            Expression::Identifier { name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                self.function_value_references
                    .get(&key)
                    .map(|reference| reference.signature.clone())
                    .or_else(|| self.callable_signatures_by_local.get(name).cloned())
            }
            Expression::Property { object, name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                self.function_value_references
                    .get(&key)
                    .map(|reference| reference.signature.clone())
                    .or_else(|| self.callable_signature_for_struct_field(object, name))
            }
            Expression::Call { name, span, .. } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                self.callable_return_signatures_by_callsite
                    .get(&key)
                    .cloned()
                    .or_else(|| {
                        self.callable_signatures_by_local.get(name).and_then(|signature| {
                            match signature {
                                crate::hir::HirType::Function { return_type, .. }
                                    if matches!(return_type.as_ref(), crate::hir::HirType::Function { .. }) =>
                                {
                                    Some((**return_type).clone())
                                }
                                _ => None,
                            }
                        })
                    })
            }
            Expression::Index { array, index, .. } => {
                let element = match index.as_ref() {
                    Expression::Number { value, .. } if *value >= 0 => {
                        self.tuple_element_type(array, *value as usize)
                    }
                    _ => match self.fusion_type_of_expr(array) {
                        Type::Array(element) => Some(*element),
                        _ => None,
                    },
                };
                element
                    .and_then(|ty| self.hir_type_from_fusion_type(&ty))
                    .filter(|ty| matches!(ty, crate::hir::HirType::Function { .. }))
            }
            _ => None,
        };
        if let Some(signature) = signature {
            self.callable_signatures_by_local.insert(local.to_string(), signature);
        } else {
            self.callable_signatures_by_local.remove(local);
        }
    }

    fn emit_indirect_callable_call(
        &mut self,
        name: &str,
        arguments: &[Expression],
        out: &mut String,
    ) -> Result<String, FusionError> {
        let (_, slot) = self.locals.get(name).cloned().ok_or_else(|| {
            self.unsupported(format!("indirect callable '{}' has no local storage", name))
        })?;
        let signature = self.callable_signatures_by_local.get(name).cloned().ok_or_else(|| {
            self.unsupported(format!(
                "indirect call through '{}' has no resolved callable signature; only locals initialized from resolved Fusion function values are supported in this stage",
                name
            ))
        })?;
        let crate::hir::HirType::Function { parameters, return_type } = signature else {
            return Err(self.unsupported("local callable metadata is not a function signature"));
        };
        if arguments.len() != parameters.len() {
            return Err(self.unsupported(format!(
                "indirect call '{}' expects {} arguments, got {}",
                name, parameters.len(), arguments.len()
            )));
        }
        let return_ty = hir_scalar_llvm_type(&return_type)
            .ok_or_else(|| self.unsupported("indirect-call return type is not supported by the scalar LLVM ABI"))?;
        let callable = self.temp();
        writeln!(out, "  {} = load %FusionCallable, ptr {}", callable, slot).unwrap();
        let entry = self.temp();
        writeln!(out, "  {} = extractvalue %FusionCallable {}, 0", entry, callable).unwrap();
        let environment = self.temp();
        writeln!(out, "  {} = extractvalue %FusionCallable {}, 1", environment, callable).unwrap();

        let mut call_arguments = vec![format!("ptr {}", environment)];
        for (index, (argument, parameter_type)) in arguments.iter().zip(parameters.iter()).enumerate() {
            let expected = hir_scalar_llvm_type(parameter_type)
                .filter(|ty| *ty != LlType::Void)
                .ok_or_else(|| self.unsupported(format!("indirect-call parameter {} has an unsupported type", index + 1)))?;
            let actual = self.expr_type(argument);
            if actual != expected {
                return Err(self.unsupported(format!(
                    "indirect-call argument {} has LLVM type {}, expected {}",
                    index + 1, actual.text(), expected.text()
                )));
            }
            let value = self.emit_expr(argument, out)?;
            call_arguments.push(format!("{} {}", expected.text(), value));
        }

        if return_ty == LlType::Void {
            writeln!(out, "  call void {}({})", entry, call_arguments.join(", ")).unwrap();
            Ok("0".into())
        } else {
            let result = self.temp();
            writeln!(out, "  {} = call {} {}({})", result, return_ty.text(), entry, call_arguments.join(", ")).unwrap();
            Ok(result)
        }
    }

    /// Release a previously owned callable in a local slot, if the ownership
    /// bit says the slot currently contains an owned reference. The incoming
    /// value must already have been retained or freshly produced before this
    /// helper is called, making self-assignment safe.
    fn emit_hir_release_if_owned(
        &mut self,
        slot: &str,
        ownership_slot: &str,
        out: &mut String,
    ) {
        let owned = self.temp();
        writeln!(out, "  {} = load i1, ptr {}", owned, ownership_slot).unwrap();
        let release_label = self.block("hir_callable_release_old");
        let continue_label = self.block("hir_callable_after_release_old");
        writeln!(out, "  br i1 {}, label %{}, label %{}", owned, release_label, continue_label).unwrap();
        writeln!(out, "{}:", release_label).unwrap();
        let previous = self.temp();
        writeln!(out, "  {} = load %FusionCallable, ptr {}", previous, slot).unwrap();
        writeln!(out, "  call void @fusion_callable_release(%FusionCallable {})", previous).unwrap();
        writeln!(out, "  br label %{}", continue_label).unwrap();
        writeln!(out, "{}:", continue_label).unwrap();
        writeln!(out, "  store i1 false, ptr {}", ownership_slot).unwrap();
    }

    /// Release every callable local still owned by this function. Borrowed
    /// parameters are skipped until reassignment marks their slots as owned.
    fn emit_hir_release_all_owned(
        &mut self,
        locals: &[crate::hir::HirBodyLocal],
        slots: &HashMap<crate::hir::HirLocalId, (LlType, String)>,
        ownership: &HashMap<crate::hir::HirLocalId, String>,
        out: &mut String,
    ) {
        for local in locals {
            if let (Some((LlType::Callable, slot)), Some(ownership_slot)) =
                (slots.get(&local.id), ownership.get(&local.id))
            {
                self.emit_hir_release_if_owned(slot, ownership_slot, out);
            }
        }
    }

    /// Release a previously owned nominal aggregate in a local slot when its
    /// ownership bit is set. The caller must retain the replacement (or obtain
    /// a fresh owned value) before invoking this helper, so self-assignment is
    /// safe.
    fn emit_hir_aggregate_release_if_owned(
        &mut self,
        slot: &str,
        ownership_slot: &str,
        out: &mut String,
    ) {
        let owned = self.temp();
        writeln!(out, "  {} = load i1, ptr {}", owned, ownership_slot).unwrap();
        let release_label = self.block("hir_aggregate_release_old");
        let continue_label = self.block("hir_aggregate_after_release_old");
        writeln!(out, "  br i1 {}, label %{}, label %{}", owned, release_label, continue_label).unwrap();
        writeln!(out, "{}:", release_label).unwrap();
        let previous = self.temp();
        writeln!(out, "  {} = load ptr, ptr {}", previous, slot).unwrap();
        writeln!(out, "  call void @fusion_aggregate_release(ptr {})", previous).unwrap();
        writeln!(out, "  br label %{}", continue_label).unwrap();
        writeln!(out, "{}:", continue_label).unwrap();
        writeln!(out, "  store i1 false, ptr {}", ownership_slot).unwrap();
    }

    /// Release all nominal aggregate locals still owned by this function.
    /// Borrowed parameters remain unowned unless reassignment replaces them
    /// with a newly retained or freshly produced value.
    fn emit_hir_release_all_owned_aggregates(
        &mut self,
        locals: &[crate::hir::HirBodyLocal],
        slots: &HashMap<crate::hir::HirLocalId, (LlType, String)>,
        ownership: &HashMap<crate::hir::HirLocalId, String>,
        out: &mut String,
    ) {
        for local in locals {
            if let (Some((_, slot)), Some(ownership_slot)) =
                (slots.get(&local.id), ownership.get(&local.id))
            {
                self.emit_hir_aggregate_release_if_owned(slot, ownership_slot, out);
            }
        }
    }

    /// Whether a direct-HIR expression evaluates to a refcounted nominal
    /// aggregate: an aggregate local, or a call whose resolved return type is
    /// nominal. Strings and other pointer-typed values are not refcounted and
    /// must never be retained or released as aggregates.
    fn hir_expression_is_nominal_aggregate(
        &self,
        expression: &crate::hir::HirExpression,
        path: &[u32],
        refs: &[crate::hir::HirLocalReference],
        calls: &[crate::hir::HirCallReference],
    ) -> bool {
        match expression {
            crate::hir::HirExpression::Identifier { .. } => refs
                .iter()
                .find(|reference| reference.path == path)
                .map(|reference| self.hir_aggregate_locals.contains(&reference.local))
                .unwrap_or(false),
            crate::hir::HirExpression::Call { .. } | crate::hir::HirExpression::MethodCall { .. } => calls
                .iter()
                .find(|call| call.path == path)
                .map(|call| matches!(call.call.return_hir_type, crate::hir::HirType::Nominal(_)))
                .unwrap_or(false),
            _ => false,
        }
    }

    /// An identifier/property/index expression reads an existing aggregate
    /// reference and therefore creates another owning reference when stored.
    fn hir_expression_is_aggregate_copy(expression: &crate::hir::HirExpression) -> bool {
        matches!(
            expression,
            crate::hir::HirExpression::Identifier { .. }
                | crate::hir::HirExpression::Index { .. }
                | crate::hir::HirExpression::Property { .. }
        )
    }

    /// Retain a callable only when an expression copies an existing value.
    /// Fresh closure/function values transfer their initial ownership into the
    /// destination and must not be incremented here.
    fn emit_callable_retain_for_ast_copy(
        &self,
        expression: &Expression,
        value: &str,
        out: &mut String,
    ) {
        if self.expr_type(expression) == LlType::Callable
            && matches!(
                expression,
                Expression::Identifier { .. }
                    | Expression::Index { .. }
                    | Expression::Property { .. }
            )
        {
            writeln!(
                out,
                "  call void @fusion_callable_retain(%FusionCallable {})",
                value
            )
            .unwrap();
        }
    }

    /// Release AST-emitted callable locals that currently own references.
    /// Callable parameters are borrowed and are not added to this set unless
    /// they are reassigned locally. Returned callable values are retained
    /// before this helper runs, so returning a local transfers a distinct ref.
    fn emit_ast_release_owned_callables(&mut self, out: &mut String) {
        let mut names: Vec<_> = self.ast_owned_callable_locals.iter().cloned().collect();
        names.sort();
        for name in names {
            let slot = self
                .locals
                .get(&name)
                .and_then(|(ty, slot)| (*ty == LlType::Callable).then(|| slot.clone()));
            if let Some(slot) = slot {
                let value = self.temp();
                writeln!(out, "  {} = load %FusionCallable, ptr {}", value, slot).unwrap();
                writeln!(out, "  call void @fusion_callable_release(%FusionCallable {})", value).unwrap();
            }
        }
    }

    /// HIR uses explicit local references rather than AST names. The same
    /// ownership rule applies: reading a callable from an existing local,
    /// field, or indexed container creates another owning value.
    fn emit_callable_retain_for_hir_copy(
        &self,
        expression: &crate::hir::HirExpression,
        ty: LlType,
        value: &str,
        out: &mut String,
    ) {
        if ty == LlType::Callable
            && matches!(
                expression,
                crate::hir::HirExpression::Identifier { .. }
                    | crate::hir::HirExpression::Index { .. }
                    | crate::hir::HirExpression::Property { .. }
            )
        {
            writeln!(
                out,
                "  call void @fusion_callable_retain(%FusionCallable {})",
                value
            )
            .unwrap();
        }
    }

    fn emit_statement(&mut self, s: &Statement, out: &mut String) -> Result<(), FusionError> {
        match s {
            Statement::VariableDeclarations { declarations, .. } => {
                for d in declarations {
                    let value = if let Some(v) = &d.value {
                        self.emit_expr(v, out)?
                    } else {
                        self.zero_for(
                            self.llvm_type_name(d.declared_type.as_deref().unwrap_or("num")),
                        )
                    };
                    let ty = self.expr_type(d.value.as_ref().unwrap_or(&Expression::Number {
                        value: 0,
                        span: crate::span::Span::new(0, 0),
                    }));
                    let ty = d
                        .declared_type
                        .as_deref()
                        .map(|x| self.llvm_type_name(x))
                        .unwrap_or(ty);
                    if let Some(integer_type) = d.declared_type.as_deref() {
                        self.emit_integer_range_check(integer_type, &value, out);
                    }
                    let slot = format!("%local_{}_{}", sanitize_symbol(&d.name), self.next_temp);
                    writeln!(out, "  {} = alloca {}, align 8", slot, ty.text()).unwrap();
                    if let Some(source) = d.value.as_ref() {
                        self.emit_callable_retain_for_ast_copy(source, &value, out);
                    }
                    writeln!(out, "  store {} {}, ptr {}", ty.text(), value, slot).unwrap();
                    self.locals.insert(d.name.clone(), (ty, slot));
                    if let Some(integer_type) = d.declared_type.as_deref() {
                        if matches!(integer_type, "i8" | "i16" | "i32" | "u8" | "u16" | "u32") {
                            self.integer_types_by_local.insert(d.name.clone(), integer_type.to_string());
                        }
                    }
                    if ty == LlType::Callable {
                        self.ast_owned_callable_locals.insert(d.name.clone());
                    }
                    if let Some(value) = d.value.as_ref() {
                        if ty == LlType::Callable {
                            self.remember_callable_signature_for_local(&d.name, value);
                        } else {
                            self.callable_signatures_by_local.remove(&d.name);
                        }
                    }
                    if let Some(identity) = d
                        .declared_type
                        .as_deref()
                        .and_then(|name| self.nominal_identity_for_type_name(name))
                        .or_else(|| {
                            d.value
                                .as_ref()
                                .and_then(|value| self.nominal_identity_for_expression(value))
                        })
                    {
                        self.nominal_types_by_local.insert(d.name.clone(), identity);
                    }
                    if let Some(Expression::Tuple { elements, .. }) = d.value.as_ref() {
                        let tuple_types = elements
                            .iter()
                            .map(|e| self.fusion_type_of_expr(e))
                            .collect();
                        self.tuple_types.insert(d.name.clone(), tuple_types);
                    }
                    if let Some(Expression::Array { elements, .. }) = d.value.as_ref() {
                        let element_type = elements
                            .first()
                            .map(|e| self.fusion_type_of_expr(e))
                            .unwrap_or(Type::Unknown);
                        self.array_types.insert(d.name.clone(), element_type);
                    }
                }
            }
            Statement::ConstDeclaration {
                name,
                value,
                declared_type,
                ..
            } => {
                let tuple_types = if let Expression::Tuple { elements, .. } = value {
                    Some(
                        elements
                            .iter()
                            .map(|e| self.fusion_type_of_expr(e))
                            .collect(),
                    )
                } else {
                    None
                };
                let ty = declared_type
                    .as_deref()
                    .map(|x| self.llvm_type_name(x))
                    .unwrap_or_else(|| self.expr_type(value));
                let emitted_value = self.emit_expr(value, out)?;
                if let Some(integer_type) = declared_type.as_deref() {
                    self.emit_integer_range_check(integer_type, &emitted_value, out);
                }
                self.emit_callable_retain_for_ast_copy(value, &emitted_value, out);
                let slot = format!("%local_{}_{}", sanitize_symbol(name), self.next_temp);
                writeln!(out, "  {} = alloca {}, align 8", slot, ty.text()).unwrap();
                writeln!(out, "  store {} {}, ptr {}", ty.text(), emitted_value, slot).unwrap();
                self.locals.insert(name.clone(), (ty, slot));
                if let Some(integer_type) = declared_type.as_deref() {
                    if matches!(integer_type, "i8" | "i16" | "i32" | "u8" | "u16" | "u32") {
                        self.integer_types_by_local.insert(name.clone(), integer_type.to_string());
                    }
                }
                if ty == LlType::Callable {
                    self.ast_owned_callable_locals.insert(name.clone());
                    self.remember_callable_signature_for_local(name, value);
                } else {
                    self.callable_signatures_by_local.remove(name);
                }
                if let Some(identity) = declared_type
                    .as_deref()
                    .and_then(|name| self.nominal_identity_for_type_name(name))
                    .or_else(|| self.nominal_identity_for_expression(value))
                {
                    self.nominal_types_by_local.insert(name.clone(), identity);
                }
                if let Some(tuple_types) = tuple_types {
                    self.tuple_types.insert(name.clone(), tuple_types);
                }
                if let Expression::Array { elements, .. } = value {
                    let element_type = elements
                        .first()
                        .map(|e| self.fusion_type_of_expr(e))
                        .unwrap_or(Type::Unknown);
                    self.array_types.insert(name.clone(), element_type);
                }
            }
            Statement::Assignment { target, value, .. } => {
                if let Expression::Property {
                    object,
                    name: field_name,
                    ..
                } = target
                {
                    let (address, native_type, _) =
                        self.emit_struct_field_address(object, field_name, out)?;
                    let emitted = self.emit_expr(value, out)?;
                    if native_type == LlType::Callable {
                        self.emit_callable_retain_for_ast_copy(value, &emitted, out);
                    }
                    writeln!(
                        out,
                        "  store {} {}, ptr {}",
                        native_type.text(),
                        emitted,
                        address
                    )
                    .unwrap();
                    return Ok(());
                }
                let Expression::Identifier { name, .. } = target else {
                    return Err(self.unsupported(
                        "assignment target must be a local or a resolved struct field",
                    ));
                };

                if self.static_mut_globals.contains(name) {
                    return Err(self.unsupported(format!("assignment to `static mut` '{}' is not supported by the native backend yet; mutable globals currently run only in the interpreter", name)));
                }

                if let Some((ty, slot)) = self.locals.get(name).cloned() {
                    // Existing variable: evaluate the new value and store it.
                    let v = self.emit_expr(value, out)?;
                    if let Some(integer_type) = self.integer_types_by_local.get(name).cloned() {
                        self.emit_integer_range_check(&integer_type, &v, out);
                    }
                    self.emit_callable_retain_for_ast_copy(value, &v, out);
                    if ty == LlType::Callable {
                        if self.ast_owned_callable_locals.contains(name) {
                            let previous = self.temp();
                            writeln!(out, "  {} = load %FusionCallable, ptr {}", previous, slot).unwrap();
                            writeln!(out, "  call void @fusion_callable_release(%FusionCallable {})", previous).unwrap();
                        }
                        self.ast_owned_callable_locals.insert(name.clone());
                    }
                    writeln!(out, "  store {} {}, ptr {}", ty.text(), v, slot).unwrap();
                    if ty == LlType::Callable {
                        self.remember_callable_signature_for_local(name, value);
                    } else {
                        self.callable_signatures_by_local.remove(name);
                    }
                    if let Some(identity) = self.nominal_identity_for_expression(value) {
                        self.nominal_types_by_local.insert(name.clone(), identity);
                    }
                    if let Expression::Tuple { elements, .. } = value {
                        let tuple_types = elements
                            .iter()
                            .map(|e| self.fusion_type_of_expr(e))
                            .collect();
                        self.tuple_types.insert(name.clone(), tuple_types);
                    }
                    if let Expression::Array { elements, .. } = value {
                        let element_type = elements
                            .first()
                            .map(|e| self.fusion_type_of_expr(e))
                            .unwrap_or(Type::Unknown);
                        self.array_types.insert(name.clone(), element_type);
                    }
                } else {
                    // New variable: Fusion treats `x = value` as an inferred declaration.
                    let ty = self.expr_type(value);
                    let v = self.emit_expr(value, out)?;
                    self.emit_callable_retain_for_ast_copy(value, &v, out);
                    let slot = format!("%local_{}_{}", sanitize_symbol(name), self.next_temp);

                    writeln!(out, "  {} = alloca {}, align 8", slot, ty.text()).unwrap();
                    writeln!(out, "  store {} {}, ptr {}", ty.text(), v, slot).unwrap();

                    self.locals.insert(name.clone(), (ty, slot));
                    if ty == LlType::Callable {
                        self.ast_owned_callable_locals.insert(name.clone());
                        self.remember_callable_signature_for_local(name, value);
                    } else {
                        self.callable_signatures_by_local.remove(name);
                    }
                    if let Some(identity) = self.nominal_identity_for_expression(value) {
                        self.nominal_types_by_local.insert(name.clone(), identity);
                    }
                    if let Expression::Tuple { elements, .. } = value {
                        let tuple_types = elements
                            .iter()
                            .map(|e| self.fusion_type_of_expr(e))
                            .collect();
                        self.tuple_types.insert(name.clone(), tuple_types);
                    }
                    if let Expression::Array { elements, .. } = value {
                        let element_type = elements
                            .first()
                            .map(|e| self.fusion_type_of_expr(e))
                            .unwrap_or(Type::Unknown);
                        self.array_types.insert(name.clone(), element_type);
                    }
                }
            }
            Statement::Expression { expression, .. } | Statement::Call { expression, .. } => {
                let _ = self.emit_expr(expression, out)?;
            }
            Statement::Return { value, .. } => {
                if self.current_is_main {
                    return Err(self.unsupported(
                        "main cannot contain return; process termination is owned by the runtime",
                    ));
                }
                if let Some(v) = value {
                    let x = self.emit_expr(v, out)?;
                    if let Some(integer_type) = self.current_ret_integer_type.clone() {
                        self.emit_integer_range_check(&integer_type, &x, out);
                    }
                    self.emit_callable_retain_for_ast_copy(v, &x, out);
                    // Callers own what a function returns, so returning an existing
                    // aggregate (a parameter, local, field, or element) must hand
                    // back its own reference rather than a borrowed one.
                    let returned_type = self.fusion_type_of_expr(v);
                    self.emit_aggregate_retain_for_ast_copy(v, &returned_type, &x, out);
                    self.emit_ast_release_owned_callables(out);
                    writeln!(out, "  ret {} {}", self.current_ret.text(), x).unwrap();
                } else {
                    self.emit_ast_release_owned_callables(out);
                    writeln!(out, "  ret void").unwrap();
                }
            }
            Statement::If {
                condition,
                body,
                else_body,
                ..
            } => self.emit_if(condition, body, else_body.as_deref(), out)?,
            Statement::While {
                condition, body, ..
            } => self.emit_while(condition, body, out)?,
            Statement::For {
                variable,
                start,
                end,
                body,
                ..
            } => self.emit_for(variable, start, end, body, out)?,
            Statement::Break { .. } => {
                let target = self
                    .loop_targets
                    .last()
                    .map(|targets| targets.break_label.clone())
                    .ok_or_else(|| self.unsupported("break used outside a loop"))?;
                writeln!(out, "  br label %{}", target).unwrap();
            }
            Statement::Continue { .. } => {
                let target = self
                    .loop_targets
                    .last()
                    .map(|targets| targets.continue_label.clone())
                    .ok_or_else(|| self.unsupported("continue used outside a loop"))?;
                writeln!(out, "  br label %{}", target).unwrap();
            }
            Statement::Defer { .. } => {
                return Err(self.unsupported("defer requires cleanup CFG lowering"));
            }
            Statement::ForEach {
                variable,
                iterable,
                body,
                ..
            } => {
                self.emit_for_each(variable, iterable, body, out)?;
            }
            Statement::Match {
                expression, arms, ..
            } => {
                self.emit_nominal_match(expression, arms, out)?;
            }
            Statement::Struct { .. }
            | Statement::Enum { .. }
            | Statement::Trait { .. }
            | Statement::Impl { .. }
            | Statement::Main { .. }
            | Statement::Function { .. }
            | Statement::Import { .. } => {}
        }
        Ok(())
    }

    /// Lower match statements through the HIR-aware pattern pipeline. Nominal
    /// children resolve through stable declaration identities; scalar, tuple,
    /// range, and or-patterns share the same short-circuit decision CFG.
    fn emit_nominal_match(
        &mut self,
        expression: &Expression,
        arms: &[MatchArm],
        out: &mut String,
    ) -> Result<(), FusionError> {
        let nominal_identity = self.nominal_identity_for_expression(expression);
        let scrutinee_type = if let Some(identity) = nominal_identity.as_ref() {
            let symbol = self
                .type_definition_ids
                .iter()
                .find_map(|(symbol, candidate)| (candidate == identity).then(|| symbol.clone()))
                .ok_or_else(|| {
                    self.unsupported("nominal HIR identity has no compatibility type symbol")
                })?;
            match identity.kind {
                crate::hir::HirDefinitionKind::Enum => Type::Enum(symbol),
                crate::hir::HirDefinitionKind::Struct => Type::Struct(symbol),
                _ => {
                    return Err(self.unsupported(format!(
                        "match CFG lowering cannot match nominal {}::{}",
                        identity.module, identity.name
                    )))
                }
            }
        } else {
            self.fusion_type_of_expr(expression)
        };
        let emitted_scrutinee = self.emit_expr(expression, out)?;
        let scrutinee_is_object = matches!(
            &scrutinee_type,
            Type::Struct(_) | Type::Enum(_) | Type::Tuple(_) | Type::String | Type::Array(_)
        );
        let scrutinee_value = if scrutinee_is_object {
            emitted_scrutinee
        } else {
            let slot = self.temp();
            let native = self.native_type_for_fusion_type(&scrutinee_type);
            writeln!(out, "  {} = alloca {}, align 8", slot, native.text()).unwrap();
            writeln!(
                out,
                "  store {} {}, ptr {}",
                native.text(),
                emitted_scrutinee,
                slot
            )
            .unwrap();
            slot
        };

        let end_block = self.block("match.end");
        let saved_locals = self.locals.clone();
        let saved_nominal = self.nominal_types_by_local.clone();
        let saved_tuples = self.tuple_types.clone();
        let saved_arrays = self.array_types.clone();
        let saved_callable_signatures = self.callable_signatures_by_local.clone();
        let mut every_arm_terminates = !arms.is_empty();

        for (arm_index, arm) in arms.iter().enumerate() {
            let arm_block = self.block(&format!("match.arm.{}", arm_index));
            let next_block = self.block(&format!("match.next.{}", arm_index));
            self.emit_hir_pattern_test(
                &arm.pattern,
                &scrutinee_type,
                &scrutinee_value,
                scrutinee_is_object,
                &arm_block,
                &next_block,
                out,
            )?;
            writeln!(out, "{}:", arm_block).unwrap();

            if let Some(guard) = &arm.guard {
                let guard_value = self.emit_expr(guard, out)?;
                let body_block = self.block(&format!("match.guard.{}", arm_index));
                writeln!(
                    out,
                    "  br i1 {}, label %{}, label %{}",
                    guard_value, body_block, next_block
                )
                .unwrap();
                writeln!(out, "{}:", body_block).unwrap();
            }

            self.emit_statements(&arm.body, out)?;
            let arm_terminates = Self::output_ends_in_terminator(out);
            every_arm_terminates &= arm_terminates;
            if !arm_terminates {
                writeln!(out, "  br label %{}", end_block).unwrap();
            }
            self.locals = saved_locals.clone();
            self.nominal_types_by_local = saved_nominal.clone();
            self.tuple_types = saved_tuples.clone();
            self.array_types = saved_arrays.clone();
            self.callable_signatures_by_local = saved_callable_signatures.clone();
            writeln!(out, "{}:", next_block).unwrap();
        }
        let exhaustive = self.match_is_exhaustive(&scrutinee_type, arms);
        if exhaustive {
            writeln!(out, "  unreachable").unwrap();
        } else {
            writeln!(out, "  br label %{}", end_block).unwrap();
        }
        writeln!(out, "{}:", end_block).unwrap();
        if every_arm_terminates && exhaustive {
            writeln!(out, "  unreachable").unwrap();
        }
        self.locals = saved_locals;
        self.nominal_types_by_local = saved_nominal;
        self.tuple_types = saved_tuples;
        self.array_types = saved_arrays;
        self.callable_signatures_by_local = saved_callable_signatures;
        Ok(())
    }

    /// Emits a conditional pattern test. `value` is either the address of a
    /// scalar slot (`is_object == false`) or the opaque pointer to a nominal
    /// struct/enum object (`is_object == true`). The method branches to exactly
    /// one of `success` or `failure` and recursively handles nominal children.
    fn emit_hir_pattern_test(
        &mut self,
        pattern: &Pattern,
        value_type: &Type,
        value: &str,
        is_object: bool,
        success: &str,
        failure: &str,
        out: &mut String,
    ) -> Result<(), FusionError> {
        match &pattern.kind {
            PatternKind::Wildcard => {
                writeln!(out, "  br label %{}", success).unwrap();
            }
            PatternKind::Identifier(binding) => {
                self.emit_pattern_binding(binding, value_type, value, is_object, out)?;
                writeln!(out, "  br label %{}", success).unwrap();
            }
            PatternKind::At {
                name,
                pattern: nested,
            } => {
                self.emit_pattern_binding(name, value_type, value, is_object, out)?;
                self.emit_hir_pattern_test(
                    nested, value_type, value, is_object, success, failure, out,
                )?;
            }
            PatternKind::Variant { name, bindings } => {
                let Type::Enum(enum_symbol) = value_type else {
                    return Err(self.unsupported(format!(
                        "enum variant pattern '{}' applied to non-enum value",
                        name
                    )));
                };
                let (pattern_enum_symbol, variant_name) =
                    name.rsplit_once("::").ok_or_else(|| {
                        self.unsupported(format!(
                            "enum pattern '{}' must be qualified as Type::Variant",
                            name
                        ))
                    })?;
                let expected_enum_id = self
                    .type_definition_ids
                    .get(enum_symbol)
                    .cloned()
                    .ok_or_else(|| {
                        self.unsupported(format!("enum type '{}' has no HIR identity", enum_symbol))
                    })?;
                let pattern_enum_id = self
                    .type_definition_ids
                    .get(pattern_enum_symbol)
                    .cloned()
                    .ok_or_else(|| {
                        self.unsupported(format!(
                            "enum pattern '{}' has no HIR type identity",
                            name
                        ))
                    })?;
                if expected_enum_id != pattern_enum_id {
                    return Err(self.unsupported(format!(
                        "enum pattern '{}' resolves to {}::{}, but value is {}::{}",
                        name,
                        pattern_enum_id.module,
                        pattern_enum_id.name,
                        expected_enum_id.module,
                        expected_enum_id.name
                    )));
                }
                let variant_id = self
                    .enum_variant_definition_ids
                    .get(&(pattern_enum_symbol.to_string(), variant_name.to_string()))
                    .cloned()
                    .ok_or_else(|| {
                        self.unsupported(format!("unknown HIR enum variant '{}'", name))
                    })?;
                let discriminant = self
                    .enum_variant_discriminant_by_id(&variant_id)
                    .ok_or_else(|| {
                        self.unsupported(format!("enum variant '{}' has no discriminant", name))
                    })?;
                let enum_layout = self
                    .llvm_type_name_by_id(&expected_enum_id)
                    .ok_or_else(|| {
                        self.unsupported(format!(
                            "LLVM enum layout missing for {}::{}",
                            expected_enum_id.module, expected_enum_id.name
                        ))
                    })?
                    .to_string();
                let tag_address = self.temp();
                writeln!(
                    out,
                    "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 0",
                    tag_address, enum_layout, value
                )
                .unwrap();
                let tag = self.temp();
                writeln!(out, "  {} = load i32, ptr {}", tag, tag_address).unwrap();
                let compare = self.temp();
                writeln!(out, "  {} = icmp eq i32 {}, {}", compare, tag, discriminant).unwrap();
                let matched = self.block("pattern.variant.payload");
                writeln!(
                    out,
                    "  br i1 {}, label %{}, label %{}",
                    compare, matched, failure
                )
                .unwrap();
                writeln!(out, "{}:", matched).unwrap();

                let payload_types = self
                    .enum_payloads_by_id
                    .get(&variant_id)
                    .cloned()
                    .ok_or_else(|| {
                        self.unsupported(format!(
                            "payload layout missing for enum variant '{}'",
                            name
                        ))
                    })?;
                if payload_types.len() != bindings.len() {
                    return Err(self.unsupported(format!(
                        "enum pattern '{}' has {} binding(s), but its payload has {} field(s)",
                        name,
                        bindings.len(),
                        payload_types.len()
                    )));
                }
                let payload_layout = self
                    .enum_variant_layout_names_by_id
                    .get(&variant_id)
                    .cloned()
                    .ok_or_else(|| {
                        self.unsupported(format!("payload LLVM layout missing for '{}'", name))
                    })?;
                let payload_address = self.temp();
                writeln!(
                    out,
                    "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 1",
                    payload_address, enum_layout, value
                )
                .unwrap();
                let payload = self.temp();
                writeln!(out, "  {} = load ptr, ptr {}", payload, payload_address).unwrap();

                for (index, (child_pattern, child_type)) in
                    bindings.iter().zip(payload_types.iter()).enumerate()
                {
                    let field_address = self.temp();
                    writeln!(
                        out,
                        "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}",
                        field_address, payload_layout, payload, index
                    )
                    .unwrap();
                    let child_is_nominal = matches!(child_type, Type::Struct(_) | Type::Enum(_));
                    let child_is_object = child_is_nominal
                        || matches!(child_type, Type::Tuple(_) | Type::String | Type::Array(_));
                    let child_value = if child_is_object {
                        let loaded = self.temp();
                        writeln!(out, "  {} = load ptr, ptr {}", loaded, field_address).unwrap();
                        loaded
                    } else {
                        field_address
                    };
                    let child_success = self.block("pattern.payload.next");
                    self.emit_hir_pattern_test(
                        child_pattern,
                        child_type,
                        &child_value,
                        child_is_object,
                        &child_success,
                        failure,
                        out,
                    )?;
                    if matches!(child_type, Type::Function(_, _)) {
                        if let Some(signature) = self
                            .callable_signatures_by_variant_payload
                            .get(&(variant_id.clone(), index))
                            .cloned()
                        {
                            self.remember_callable_signature_for_pattern(
                                child_pattern,
                                &signature,
                            );
                        }
                    }
                    writeln!(out, "{}:", child_success).unwrap();
                }
                writeln!(out, "  br label %{}", success).unwrap();
            }
            PatternKind::Struct { name, fields, .. } => {
                let Type::Struct(struct_symbol) = value_type else {
                    return Err(self.unsupported(format!(
                        "struct pattern '{}' applied to non-struct value",
                        name
                    )));
                };
                let expected_id = self
                    .type_definition_ids
                    .get(struct_symbol)
                    .cloned()
                    .ok_or_else(|| {
                        self.unsupported(format!(
                            "struct type '{}' has no HIR identity",
                            struct_symbol
                        ))
                    })?;
                let pattern_id = self.type_definition_ids.get(name).cloned().ok_or_else(|| {
                    self.unsupported(format!(
                        "struct pattern '{}' has no HIR type identity",
                        name
                    ))
                })?;
                if expected_id != pattern_id {
                    return Err(self.unsupported(format!(
                        "struct pattern '{}' resolves to {}::{}, but value is {}::{}",
                        name,
                        pattern_id.module,
                        pattern_id.name,
                        expected_id.module,
                        expected_id.name
                    )));
                }
                let layout = self
                    .llvm_type_name_by_id(&expected_id)
                    .ok_or_else(|| {
                        self.unsupported(format!(
                            "LLVM struct layout missing for {}::{}",
                            expected_id.module, expected_id.name
                        ))
                    })?
                    .to_string();
                for (field_name, child_pattern) in fields {
                    let (field_id, field_type) = self
                        .struct_field_by_owner_and_name(&expected_id, field_name)
                        .ok_or_else(|| {
                            self.unsupported(format!(
                                "unknown HIR field '{}' on {}::{}",
                                field_name, expected_id.module, expected_id.name
                            ))
                        })?;
                    let index = self.struct_field_index_by_id(&field_id).ok_or_else(|| {
                        self.unsupported(format!("field '{}' has no LLVM index", field_name))
                    })?;
                    let address = self.temp();
                    writeln!(
                        out,
                        "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}",
                        address, layout, value, index
                    )
                    .unwrap();
                    let child_is_nominal = matches!(&field_type, Type::Struct(_) | Type::Enum(_));
                    let child_is_object = child_is_nominal
                        || matches!(&field_type, Type::Tuple(_) | Type::String | Type::Array(_));
                    let child_value = if child_is_object {
                        let loaded = self.temp();
                        writeln!(out, "  {} = load ptr, ptr {}", loaded, address).unwrap();
                        loaded
                    } else {
                        address
                    };
                    let child_success = self.block("pattern.struct.next");
                    self.emit_hir_pattern_test(
                        child_pattern,
                        &field_type,
                        &child_value,
                        child_is_object,
                        &child_success,
                        failure,
                        out,
                    )?;
                    writeln!(out, "{}:", child_success).unwrap();
                }
                writeln!(out, "  br label %{}", success).unwrap();
            }
            PatternKind::Number(expected) => {
                let native = self.native_type_for_fusion_type(value_type);
                if native != LlType::I64 {
                    return Err(self.unsupported("integer pattern applied to a non-integer value"));
                }
                let loaded = self.temp();
                writeln!(out, "  {} = load i64, ptr {}", loaded, value).unwrap();
                let compare = self.temp();
                writeln!(out, "  {} = icmp eq i64 {}, {}", compare, loaded, expected).unwrap();
                writeln!(
                    out,
                    "  br i1 {}, label %{}, label %{}",
                    compare, success, failure
                )
                .unwrap();
            }
            PatternKind::Float(expected) => {
                let loaded = self.temp();
                writeln!(out, "  {} = load double, ptr {}", loaded, value).unwrap();
                let compare = self.temp();
                writeln!(
                    out,
                    "  {} = fcmp oeq double {}, {:.17e}",
                    compare, loaded, expected
                )
                .unwrap();
                writeln!(
                    out,
                    "  br i1 {}, label %{}, label %{}",
                    compare, success, failure
                )
                .unwrap();
            }
            PatternKind::Boolean(expected) => {
                let loaded = self.temp();
                writeln!(out, "  {} = load i1, ptr {}", loaded, value).unwrap();
                let literal = if *expected { "true" } else { "false" };
                let compare = self.temp();
                writeln!(out, "  {} = icmp eq i1 {}, {}", compare, loaded, literal).unwrap();
                writeln!(
                    out,
                    "  br i1 {}, label %{}, label %{}",
                    compare, success, failure
                )
                .unwrap();
            }
            PatternKind::String(expected) => {
                if !matches!(value_type, Type::String | Type::Unknown) {
                    return Err(self.unsupported("string pattern applied to a non-string value"));
                }
                let literal = self.string_ptr(expected);
                let compare_result = self.temp();
                writeln!(
                    out,
                    "  {} = call i32 @strcmp(ptr {}, ptr {})",
                    compare_result, value, literal
                )
                .unwrap();
                let compare = self.temp();
                writeln!(out, "  {} = icmp eq i32 {}, 0", compare, compare_result).unwrap();
                writeln!(
                    out,
                    "  br i1 {}, label %{}, label %{}",
                    compare, success, failure
                )
                .unwrap();
            }
            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                let loaded = self.temp();
                writeln!(out, "  {} = load i64, ptr {}", loaded, value).unwrap();
                let lower = self.temp();
                writeln!(out, "  {} = icmp sge i64 {}, {}", lower, loaded, start).unwrap();
                let upper = self.temp();
                let predicate = if *inclusive { "sle" } else { "slt" };
                writeln!(
                    out,
                    "  {} = icmp {} i64 {}, {}",
                    upper, predicate, loaded, end
                )
                .unwrap();
                let compare = self.temp();
                writeln!(out, "  {} = and i1 {}, {}", compare, lower, upper).unwrap();
                writeln!(
                    out,
                    "  br i1 {}, label %{}, label %{}",
                    compare, success, failure
                )
                .unwrap();
            }
            PatternKind::Tuple(patterns) => {
                let Type::Tuple(element_types) = value_type else {
                    return Err(self.unsupported("tuple pattern applied to a non-tuple value"));
                };
                if patterns.len() != element_types.len() {
                    return Err(self.unsupported(format!(
                        "tuple pattern has {} element(s), value has {}",
                        patterns.len(),
                        element_types.len()
                    )));
                }
                for (index, (child_pattern, child_type)) in
                    patterns.iter().zip(element_types.iter()).enumerate()
                {
                    let encoded_address = self.temp();
                    writeln!(
                        out,
                        "  {} = getelementptr inbounds i64, ptr {}, i64 {}",
                        encoded_address, value, index
                    )
                    .unwrap();
                    let encoded = self.temp();
                    writeln!(out, "  {} = load i64, ptr {}", encoded, encoded_address).unwrap();
                    let native = self.native_type_for_fusion_type(child_type);
                    let decoded = match native {
                        LlType::I64 => encoded.clone(),
                        LlType::I1 => {
                            let v = self.temp();
                            writeln!(out, "  {} = trunc i64 {} to i1", v, encoded).unwrap();
                            v
                        }
                        LlType::F64 => {
                            let v = self.temp();
                            writeln!(out, "  {} = bitcast i64 {} to double", v, encoded).unwrap();
                            v
                        }
                        LlType::Ptr => {
                            let v = self.temp();
                            writeln!(out, "  {} = inttoptr i64 {} to ptr", v, encoded).unwrap();
                            v
                        }
                        LlType::Callable => {
                            // Tuple slots keep their established i64 representation.
                            // Callable slots contain a pointer to a heap-tracked
                            // %FusionCallable pair, so restore the aggregate before
                            // recursively binding or testing the child pattern.
                            let pair_storage = self.temp();
                            writeln!(out, "  {} = inttoptr i64 {} to ptr", pair_storage, encoded).unwrap();
                            let callable = self.temp();
                            writeln!(out, "  {} = load %FusionCallable, ptr {}, align 8", callable, pair_storage).unwrap();
                            let callable_slot = self.temp();
                            writeln!(out, "  {} = alloca %FusionCallable, align 8", callable_slot).unwrap();
                            writeln!(out, "  store %FusionCallable {}, ptr {}, align 8", callable, callable_slot).unwrap();
                            callable_slot
                        }
                        LlType::Void => {
                            return Err(
                                self.unsupported("void tuple elements cannot be pattern matched")
                            )
                        }
                    };
                    let child_is_object = matches!(
                        child_type,
                        Type::Struct(_)
                            | Type::Enum(_)
                            | Type::Tuple(_)
                            | Type::String
                            | Type::Array(_)
                    );
                    let child_value = if child_is_object {
                        decoded
                    } else {
                        let slot = self.temp();
                        writeln!(out, "  {} = alloca {}, align 8", slot, native.text()).unwrap();
                        if native == LlType::Callable {
                            writeln!(
                                out,
                                "  call void @fusion_callable_retain(%FusionCallable {})",
                                decoded
                            )
                            .unwrap();
                        }
                        writeln!(out, "  store {} {}, ptr {}", native.text(), decoded, slot)
                            .unwrap();
                        slot
                    };
                    let child_success = self.block("pattern.tuple.next");
                    self.emit_hir_pattern_test(
                        child_pattern,
                        child_type,
                        &child_value,
                        child_is_object,
                        &child_success,
                        failure,
                        out,
                    )?;
                    writeln!(out, "{}:", child_success).unwrap();
                }
                writeln!(out, "  br label %{}", success).unwrap();
            }
            PatternKind::Or(alternatives) => {
                if alternatives.is_empty() {
                    return Err(self.unsupported("empty or-pattern"));
                }
                let base_locals = self.locals.clone();
                let base_nominal = self.nominal_types_by_local.clone();
                let base_tuples = self.tuple_types.clone();
                let base_arrays = self.array_types.clone();
                let base_callable_signatures = self.callable_signatures_by_local.clone();
                let mut first_bindings = None;
                for (index, alternative) in alternatives.iter().enumerate() {
                    self.locals = base_locals.clone();
                    self.nominal_types_by_local = base_nominal.clone();
                    self.tuple_types = base_tuples.clone();
                    self.array_types = base_arrays.clone();
                    self.callable_signatures_by_local = base_callable_signatures.clone();
                    let alternative_success = self.block("pattern.or.success");
                    let alternative_failure = if index + 1 == alternatives.len() {
                        failure.to_string()
                    } else {
                        self.block("pattern.or.next")
                    };
                    self.emit_hir_pattern_test(
                        alternative,
                        value_type,
                        value,
                        is_object,
                        &alternative_success,
                        &alternative_failure,
                        out,
                    )?;
                    writeln!(out, "{}:", alternative_success).unwrap();
                    if first_bindings.is_none() {
                        first_bindings = Some((
                            self.locals.clone(),
                            self.nominal_types_by_local.clone(),
                            self.tuple_types.clone(),
                            self.array_types.clone(),
                            self.callable_signatures_by_local.clone(),
                        ));
                    }
                    writeln!(out, "  br label %{}", success).unwrap();
                    if index + 1 != alternatives.len() {
                        writeln!(out, "{}:", alternative_failure).unwrap();
                    }
                }
                if let Some((locals, nominal, tuples, arrays, callable_signatures)) = first_bindings {
                    self.locals = locals;
                    self.nominal_types_by_local = nominal;
                    self.tuple_types = tuples;
                    self.array_types = arrays;
                    self.callable_signatures_by_local = callable_signatures;
                }
            }
        }
        Ok(())
    }

    fn pattern_is_irrefutable(pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Identifier(_) => true,
            PatternKind::At { pattern, .. } => Self::pattern_is_irrefutable(pattern),
            PatternKind::Or(alternatives) => alternatives.iter().any(Self::pattern_is_irrefutable),
            PatternKind::Tuple(items) => items.iter().all(Self::pattern_is_irrefutable),
            PatternKind::Struct { fields, .. } => {
                fields.iter().all(|(_, p)| Self::pattern_is_irrefutable(p))
            }
            _ => false,
        }
    }

    fn match_is_exhaustive(&self, value_type: &Type, arms: &[MatchArm]) -> bool {
        if arms
            .iter()
            .any(|arm| arm.guard.is_none() && Self::pattern_is_irrefutable(&arm.pattern))
        {
            return true;
        }
        match value_type {
            Type::Bool => {
                let mut values = HashSet::new();
                for arm in arms.iter().filter(|arm| arm.guard.is_none()) {
                    Self::collect_bool_patterns(&arm.pattern, &mut values);
                }
                values.len() == 2
            }
            Type::Enum(symbol) => {
                let Some(owner) = self.type_definition_ids.get(symbol) else {
                    return false;
                };
                let mut expected_scope = owner.scope.clone();
                expected_scope.push(owner.name.clone());
                let all: HashSet<_> = self
                    .enum_variant_discriminants_by_id
                    .keys()
                    .filter(|id| id.module == owner.module && id.scope == expected_scope)
                    .cloned()
                    .collect();
                let mut covered = HashSet::new();
                for arm in arms.iter().filter(|arm| arm.guard.is_none()) {
                    self.collect_enum_variant_patterns(&arm.pattern, &mut covered);
                }
                !all.is_empty() && all.is_subset(&covered)
            }
            _ => false,
        }
    }

    fn collect_bool_patterns(pattern: &Pattern, values: &mut HashSet<bool>) {
        match &pattern.kind {
            PatternKind::Boolean(value) => {
                values.insert(*value);
            }
            PatternKind::At { pattern, .. } => Self::collect_bool_patterns(pattern, values),
            PatternKind::Or(items) => {
                for item in items {
                    Self::collect_bool_patterns(item, values);
                }
            }
            _ => {}
        }
    }

    fn collect_enum_variant_patterns(
        &self,
        pattern: &Pattern,
        covered: &mut HashSet<crate::hir::HirDefinitionId>,
    ) {
        match &pattern.kind {
            PatternKind::Variant { name, bindings }
                if bindings.iter().all(Self::pattern_is_irrefutable) =>
            {
                if let Some((owner, variant)) = name.rsplit_once("::") {
                    if let Some(id) = self
                        .enum_variant_definition_ids
                        .get(&(owner.to_string(), variant.to_string()))
                    {
                        covered.insert(id.clone());
                    }
                }
            }
            PatternKind::At { pattern, .. } => self.collect_enum_variant_patterns(pattern, covered),
            PatternKind::Or(items) => {
                for item in items {
                    self.collect_enum_variant_patterns(item, covered);
                }
            }
            _ => {}
        }
    }

    fn remember_callable_signature_for_pattern(
        &mut self,
        pattern: &Pattern,
        signature: &crate::hir::HirType,
    ) {
        use crate::ast::PatternKind;

        match &pattern.kind {
            PatternKind::Identifier(name) => {
                self.callable_signatures_by_local
                    .insert(name.clone(), signature.clone());
            }
            PatternKind::At { name, pattern } => {
                self.callable_signatures_by_local
                    .insert(name.clone(), signature.clone());
                self.remember_callable_signature_for_pattern(pattern, signature);
            }
            PatternKind::Or(alternatives) => {
                for alternative in alternatives {
                    self.remember_callable_signature_for_pattern(alternative, signature);
                }
            }
            _ => {}
        }
    }

    fn emit_pattern_binding(
        &mut self,
        name: &str,
        value_type: &Type,
        value: &str,
        is_object: bool,
        out: &mut String,
    ) -> Result<(), FusionError> {
        let native = if is_object {
            LlType::Ptr
        } else {
            self.native_type_for_fusion_type(value_type)
        };
        let stored_value = if is_object {
            value.to_string()
        } else {
            let loaded = self.temp();
            writeln!(out, "  {} = load {}, ptr {}", loaded, native.text(), value).unwrap();
            loaded
        };
        let slot = format!("%local_{}_{}", sanitize_symbol(name), self.next_temp);
        self.next_temp += 1;
        writeln!(out, "  {} = alloca {}, align 8", slot, native.text()).unwrap();
        writeln!(
            out,
            "  store {} {}, ptr {}",
            native.text(),
            stored_value,
            slot
        )
        .unwrap();
        self.locals.insert(name.to_string(), (native, slot));
        if let Type::Struct(type_name) | Type::Enum(type_name) = value_type {
            if let Some(identity) = self.nominal_identity_for_type_name(type_name) {
                self.nominal_types_by_local
                    .insert(name.to_string(), identity);
            }
        }
        if let Type::Tuple(items) = value_type {
            self.tuple_types.insert(name.to_string(), items.clone());
        }
        if let Type::Array(element) = value_type {
            self.array_types
                .insert(name.to_string(), (**element).clone());
        }
        if matches!(value_type, Type::Function(_, _)) {
            if let Some(signature) = self.hir_type_from_fusion_type(value_type) {
                self.callable_signatures_by_local
                    .insert(name.to_string(), signature);
            } else {
                self.callable_signatures_by_local.remove(name);
            }
        } else {
            self.callable_signatures_by_local.remove(name);
        }
        Ok(())
    }

    fn emit_if(
        &mut self,
        condition: &Expression,
        body: &[Statement],
        else_body: Option<&[Statement]>,
        out: &mut String,
    ) -> Result<(), FusionError> {
        let c = self.emit_expr(condition, out)?;
        let then_b = self.block("then");
        let else_b = self.block("else");
        let end_b = self.block("endif");
        writeln!(out, "  br i1 {}, label %{}, label %{}", c, then_b, else_b).unwrap();
        writeln!(out, "{}:", then_b).unwrap();
        self.emit_statements(body, out)?;
        let then_terminates = Self::output_ends_in_terminator(out);
        if !then_terminates {
            writeln!(out, "  br label %{}", end_b).unwrap();
        }
        writeln!(out, "{}:", else_b).unwrap();
        if let Some(other) = else_body {
            self.emit_statements(other, out)?;
        }
        let else_terminates = Self::output_ends_in_terminator(out);
        if !else_terminates {
            writeln!(out, "  br label %{}", end_b).unwrap();
        }
        writeln!(out, "{}:", end_b).unwrap();
        if then_terminates && else_terminates {
            writeln!(out, "  unreachable").unwrap();
        }
        Ok(())
    }

    fn emit_while(
        &mut self,
        condition: &Expression,
        body: &[Statement],
        out: &mut String,
    ) -> Result<(), FusionError> {
        let cond_b = self.block("while.cond");
        let body_b = self.block("while.body");
        let end_b = self.block("while.end");
        writeln!(out, "  br label %{}", cond_b).unwrap();
        writeln!(out, "{}:", cond_b).unwrap();
        let c = self.emit_expr(condition, out)?;
        writeln!(out, "  br i1 {}, label %{}, label %{}", c, body_b, end_b).unwrap();
        writeln!(out, "{}:", body_b).unwrap();
        self.loop_targets.push(LoopTargets {
            break_label: end_b.clone(),
            continue_label: cond_b.clone(),
        });
        let body_result = self.emit_statements(body, out);
        self.loop_targets.pop();
        body_result?;
        if !Self::output_ends_in_terminator(out) {
            writeln!(out, "  br label %{}", cond_b).unwrap();
        }
        writeln!(out, "{}:", end_b).unwrap();
        Ok(())
    }

    fn emit_for(
        &mut self,
        variable: &str,
        start: &Expression,
        end: &Expression,
        body: &[Statement],
        out: &mut String,
    ) -> Result<(), FusionError> {
        let startv = self.emit_expr(start, out)?;
        let endv = self.emit_expr(end, out)?;
        let slot_id = self.next_temp;
        self.next_temp += 1;
        let slot = format!("%local_{}_{}", sanitize_symbol(variable), slot_id);
        writeln!(out, "  {} = alloca i64, align 8", slot).unwrap();
        writeln!(out, "  store i64 {}, ptr {}", startv, slot).unwrap();
        let previous_local = self
            .locals
            .insert(variable.to_string(), (LlType::I64, slot.clone()));
        let previous_nominal = self.nominal_types_by_local.remove(variable);
        let previous_tuple = self.tuple_types.remove(variable);
        let previous_array = self.array_types.remove(variable);
        let cond_b = self.block("for.cond");
        let body_b = self.block("for.body");
        let step_b = self.block("for.step");
        let end_b = self.block("for.end");
        writeln!(out, "  br label %{}", cond_b).unwrap();
        writeln!(out, "{}:", cond_b).unwrap();
        let cur = self.temp();
        writeln!(out, "  {} = load i64, ptr {}", cur, slot).unwrap();
        let cmp = self.temp();
        writeln!(out, "  {} = icmp slt i64 {}, {}", cmp, cur, endv).unwrap();
        writeln!(out, "  br i1 {}, label %{}, label %{}", cmp, body_b, end_b).unwrap();
        writeln!(out, "{}:", body_b).unwrap();
        self.loop_targets.push(LoopTargets {
            break_label: end_b.clone(),
            continue_label: step_b.clone(),
        });
        let body_result = self.emit_statements(body, out);
        self.loop_targets.pop();
        body_result?;
        if !Self::output_ends_in_terminator(out) {
            writeln!(out, "  br label %{}", step_b).unwrap();
        }
        writeln!(out, "{}:", step_b).unwrap();
        let cur2 = self.temp();
        writeln!(out, "  {} = load i64, ptr {}", cur2, slot).unwrap();
        let inc = self.temp();
        writeln!(out, "  {} = add i64 {}, 1", inc, cur2).unwrap();
        writeln!(out, "  store i64 {}, ptr {}", inc, slot).unwrap();
        writeln!(out, "  br label %{}", cond_b).unwrap();
        writeln!(out, "{}:", end_b).unwrap();
        self.locals.remove(variable);
        if let Some(previous) = previous_local {
            self.locals.insert(variable.to_string(), previous);
        }
        if let Some(previous) = previous_nominal {
            self.nominal_types_by_local
                .insert(variable.to_string(), previous);
        }
        if let Some(previous) = previous_tuple {
            self.tuple_types.insert(variable.to_string(), previous);
        }
        if let Some(previous) = previous_array {
            self.array_types.insert(variable.to_string(), previous);
        }
        Ok(())
    }

    fn emit_for_each(
        &mut self,
        variable: &str,
        iterable: &Expression,
        body: &[Statement],
        out: &mut String,
    ) -> Result<(), FusionError> {
        let element_type = match self.fusion_type_of_expr(iterable) {
            Type::Array(element) => *element,
            _ => {
                return Err(self.unsupported(
                    "native for-each currently requires an array with a known element type",
                ))
            }
        };
        let collection = self.emit_expr(iterable, out)?;
        let length = self.temp();
        writeln!(
            out,
            "  {} = call i64 @fusion_tuple_len(ptr {})",
            length, collection
        )
        .unwrap();
        let slot_id = self.next_temp;
        self.next_temp += 1;
        let index_slot = format!("%foreach_index_{}", slot_id);
        writeln!(out, "  {} = alloca i64, align 8", index_slot).unwrap();
        writeln!(out, "  store i64 0, ptr {}", index_slot).unwrap();
        let variable_slot = format!("%local_{}_{}", sanitize_symbol(variable), slot_id);
        let native_element_type = self.native_type_for_fusion_type(&element_type);
        writeln!(
            out,
            "  {} = alloca {}, align 8",
            variable_slot,
            native_element_type.text()
        )
        .unwrap();
        let cond_b = self.block("foreach.cond");
        let body_b = self.block("foreach.body");
        let step_b = self.block("foreach.step");
        let end_b = self.block("foreach.end");
        writeln!(out, "  br label %{}", cond_b).unwrap();
        writeln!(out, "{}:", cond_b).unwrap();
        let index = self.temp();
        writeln!(out, "  {} = load i64, ptr {}", index, index_slot).unwrap();
        let in_bounds = self.temp();
        writeln!(out, "  {} = icmp slt i64 {}, {}", in_bounds, index, length).unwrap();
        writeln!(
            out,
            "  br i1 {}, label %{}, label %{}",
            in_bounds, body_b, end_b
        )
        .unwrap();
        writeln!(out, "{}:", body_b).unwrap();
        let element_ptr = self.temp();
        writeln!(
            out,
            "  {} = getelementptr inbounds i64, ptr {}, i64 {}",
            element_ptr, collection, index
        )
        .unwrap();
        let encoded = self.temp();
        writeln!(out, "  {} = load i64, ptr {}", encoded, element_ptr).unwrap();
        let decoded = match native_element_type {
            LlType::I64 => encoded,
            LlType::I1 => {
                let v = self.temp();
                writeln!(out, "  {} = trunc i64 {} to i1", v, encoded).unwrap();
                v
            }
            LlType::F64 => {
                let v = self.temp();
                writeln!(out, "  {} = bitcast i64 {} to double", v, encoded).unwrap();
                v
            }
            LlType::Ptr => {
                let v = self.temp();
                writeln!(out, "  {} = inttoptr i64 {} to ptr", v, encoded).unwrap();
                v
            }
            LlType::Callable => {
                let pair_storage = self.temp();
                writeln!(out, "  {} = inttoptr i64 {} to ptr", pair_storage, encoded).unwrap();
                let callable = self.temp();
                writeln!(out, "  {} = load %FusionCallable, ptr {}, align 8", callable, pair_storage).unwrap();
                callable
            }
            LlType::Void => return Err(self.unsupported("cannot iterate over void values")),
        };
        writeln!(
            out,
            "  store {} {}, ptr {}",
            native_element_type.text(),
            decoded,
            variable_slot
        )
        .unwrap();
        let previous_local = self
            .locals
            .insert(variable.to_string(), (native_element_type, variable_slot));
        let previous_nominal = self.nominal_types_by_local.remove(variable);
        let previous_tuple = self.tuple_types.remove(variable);
        let previous_array = self.array_types.remove(variable);
        let previous_callable = self.callable_signatures_by_local.remove(variable);
        if native_element_type == LlType::Callable {
            if let Some(signature) = self.hir_type_from_fusion_type(&element_type) {
                if matches!(signature, crate::hir::HirType::Function { .. }) {
                    self.callable_signatures_by_local.insert(variable.to_string(), signature);
                }
            }
        }
        match &element_type {
            Type::Tuple(items) => {
                self.tuple_types.insert(variable.to_string(), items.clone());
            }
            Type::Array(inner) => {
                self.array_types
                    .insert(variable.to_string(), (**inner).clone());
            }
            _ => {}
        }
        self.loop_targets.push(LoopTargets {
            break_label: end_b.clone(),
            continue_label: step_b.clone(),
        });
        let body_result = self.emit_statements(body, out);
        self.loop_targets.pop();
        body_result?;
        if !Self::output_ends_in_terminator(out) {
            writeln!(out, "  br label %{}", step_b).unwrap();
        }
        writeln!(out, "{}:", step_b).unwrap();
        let current = self.temp();
        writeln!(out, "  {} = load i64, ptr {}", current, index_slot).unwrap();
        let next = self.temp();
        writeln!(out, "  {} = add i64 {}, 1", next, current).unwrap();
        writeln!(out, "  store i64 {}, ptr {}", next, index_slot).unwrap();
        writeln!(out, "  br label %{}", cond_b).unwrap();
        writeln!(out, "{}:", end_b).unwrap();
        self.locals.remove(variable);
        if let Some(previous) = previous_local {
            self.locals.insert(variable.to_string(), previous);
        }
        if let Some(previous) = previous_nominal {
            self.nominal_types_by_local
                .insert(variable.to_string(), previous);
        }
        if let Some(previous) = previous_tuple {
            self.tuple_types.insert(variable.to_string(), previous);
        }
        if let Some(previous) = previous_array {
            self.array_types.insert(variable.to_string(), previous);
        }
        if let Some(previous) = previous_callable {
            self.callable_signatures_by_local.insert(variable.to_string(), previous);
        }
        Ok(())
    }

    /// Construct a native callable pair for a resolved ordinary Fusion function.
    /// The generated adapter implements the canonical hidden-environment ABI and
    /// forwards to the declaration's existing direct-call ABI.
    fn emit_native_callable_value(
        &mut self,
        reference: &crate::hir::HirResolvedFunctionReference,
        out: &mut String,
    ) -> Result<String, FusionError> {
        if reference.declaration.kind != crate::hir::HirDefinitionKind::Function
            || !reference.declaration.scope.is_empty()
        {
            return Err(self.unsupported(
                "native function values currently require a top-level Fusion function",
            ));
        }
        if !reference.generic_parameters.is_empty() || reference.is_async {
            return Err(self.unsupported(
                "generic and async native function values are not yet supported by callable adapters",
            ));
        }
        let target_symbol = self
            .function_symbol_for_id(&reference.declaration)
            .map(str::to_string)
            .ok_or_else(|| self.unsupported("resolved function value has no registered native symbol"))?;
        let signature = self
            .functions
            .get(&target_symbol)
            .cloned()
            .ok_or_else(|| self.unsupported(format!(
                "resolved function value '{}' has no collected LLVM signature",
                reference.declaration.name
            )))?;
        let crate::hir::HirType::Function { parameters, return_type } = &reference.signature else {
            return Err(self.unsupported("resolved function reference has no function signature"));
        };
        let signature_matches = parameters.len() == signature.params.len()
            && parameters.iter().zip(&signature.params).all(|(hir, llvm)| {
                hir_scalar_llvm_type(hir)
                    .map(|expected| expected == *llvm)
                    .unwrap_or(matches!(hir, crate::hir::HirType::Unknown))
            })
            && match return_type.as_ref() {
                crate::hir::HirType::Unknown | crate::hir::HirType::Void => true,
                known => hir_scalar_llvm_type(known) == Some(signature.ret),
            };
        if !signature_matches {
            return Err(self.unsupported(
                "resolved function-value signature does not match the collected native ABI",
            ));
        }

        // The adapter belongs to the module containing the function-value
        // occurrence, not necessarily the module defining the target. This
        // keeps package extraction from dropping a cross-module adapter.
        let adapter_symbol = crate::module_system::mangle_function(
            &reference.module,
            &format!(
                "__callable_adapter_{}_{}",
                reference.declaration.module, reference.declaration.name
            ),
        );
        if self.emitted_callable_adapters.insert(adapter_symbol.clone()) {
            let mut definition = String::new();
            write!(definition, "define {} @{}(ptr %env", signature.ret.text(), sanitize_symbol(&adapter_symbol)).unwrap();
            for (index, parameter_type) in signature.params.iter().enumerate() {
                write!(definition, ", {} %arg{}", parameter_type.text(), index).unwrap();
            }
            definition.push_str(") {\nentry:\n");
            let arguments = signature.params.iter().enumerate()
                .map(|(index, ty)| format!("{} %arg{}", ty.text(), index))
                .collect::<Vec<_>>().join(", ");
            if signature.ret == LlType::Void {
                writeln!(definition, "  call void @{}({})\n  ret void\n}}", sanitize_symbol(&target_symbol), arguments).unwrap();
            } else {
                writeln!(definition, "  %result = call {} @{}({})\n  ret {} %result\n}}", signature.ret.text(), sanitize_symbol(&target_symbol), arguments, signature.ret.text()).unwrap();
            }
            self.module.push_str(&definition);
            self.module.push('\n');
        }

        let entry = self.temp();
        writeln!(out, "  {} = insertvalue %FusionCallable zeroinitializer, ptr @{}, 0", entry, sanitize_symbol(&adapter_symbol)).unwrap();
        let callable = self.temp();
        writeln!(out, "  {} = insertvalue %FusionCallable {}, ptr null, 1", callable, entry).unwrap();
        Ok(callable)
    }

    /// Emit a native closure as the canonical `{ entry, environment }` pair.
    ///
    /// The parser lifts each closure into a private function whose trailing
    /// parameters are the by-value captures. The adapter restores those values
    /// from a heap-lived environment and forwards them to that lifted function.
    /// This slice supports scalar captures, callable pairs, and aggregate
    /// handles represented by the native backend as pointers. Pointer-backed
    /// aggregates are captured as handles; this does not deep-clone their
    /// referenced storage.
    fn emit_native_closure_value(
        &mut self,
        closure_name: &str,
        captures: &[String],
        span: crate::span::Span,
        out: &mut String,
    ) -> Result<String, FusionError> {
        let module_name = self.current_module.clone().unwrap_or_else(|| "crate".into());
        let mangled_target = crate::module_system::mangle_function(&module_name, closure_name);
        let target_symbol = if self.functions.contains_key(&mangled_target) {
            mangled_target
        } else if self.functions.contains_key(closure_name) {
            closure_name.to_string()
        } else {
            return Err(self.unsupported(format!(
                "lifted closure function '{}' has no collected native signature",
                closure_name
            )));
        };
        let mut target_signature = self.functions.get(&target_symbol).cloned().unwrap();
        if captures.len() > target_signature.params.len() {
            return Err(self.unsupported(format!(
                "closure '{}' has more captures than lifted-function parameters",
                closure_name
            )));
        }
        let source_arity = target_signature.params.len() - captures.len();

        // The parser currently marks synthetic capture parameters as `unknown`.
        // Their real native types are available at the closure creation site,
        // where the captured locals are still in scope. Specialize the lifted
        // function's trailing ABI parameters before its later hoisted emission.
        let mut captured_slots = Vec::with_capacity(captures.len());
        let mut capture_layout = Vec::with_capacity(captures.len());
        let mut environment_size = 0usize;
        for (index, capture) in captures.iter().enumerate() {
            let (capture_type, slot) = self.locals.get(capture).cloned().ok_or_else(|| {
                self.unsupported(format!(
                    "closure '{}' captures '{}' which has no native local slot",
                    closure_name, capture
                ))
            })?;
            let (size, alignment) = match capture_type {
                LlType::I1 => (1usize, 1usize),
                LlType::I64 | LlType::F64 | LlType::Ptr => (8usize, 8usize),
                // %FusionCallable is { ptr, ptr }: two pointer-sized fields
                // with pointer alignment under the native target ABI.
                LlType::Callable => (16usize, 8usize),
                LlType::Void => {
                    return Err(self.unsupported(format!(
                        "native closure capture '{}' has void type",
                        capture
                    )))
                }
            };
            environment_size = (environment_size + alignment - 1) & !(alignment - 1);
            let offset = environment_size;
            environment_size += size;
            target_signature.params[source_arity + index] = capture_type;
            captured_slots.push((capture_type, slot));
            capture_layout.push((capture_type, offset));
        }
        self.functions.insert(target_symbol.clone(), target_signature.clone());

        let adapter_symbol = crate::module_system::mangle_function(
            &module_name,
            &format!("__closure_adapter_{}_{}_{}", closure_name, span.start, span.end),
        );
        if self.emitted_callable_adapters.insert(adapter_symbol.clone()) {
            let mut definition = String::new();
            write!(
                definition,
                "define {} @{}(ptr %env",
                target_signature.ret.text(),
                sanitize_symbol(&adapter_symbol)
            )
            .unwrap();
            for (index, parameter_type) in target_signature.params[..source_arity].iter().enumerate() {
                write!(definition, ", {} %arg{}", parameter_type.text(), index).unwrap();
            }
            definition.push_str(") {\nentry:\n");
            let mut arguments = target_signature.params[..source_arity]
                .iter()
                .enumerate()
                .map(|(index, ty)| format!("{} %arg{}", ty.text(), index))
                .collect::<Vec<_>>();
            for (index, (capture_type, offset)) in capture_layout.iter().enumerate() {
                writeln!(
                    definition,
                    "  %capture_slot{} = getelementptr inbounds i8, ptr %env, i64 {}",
                    index, offset
                )
                .unwrap();
                writeln!(
                    definition,
                    "  %capture{} = load {}, ptr %capture_slot{}, align {}",
                    index,
                    capture_type.text(),
                    index,
                    match capture_type { LlType::I1 => 1, _ => 8 }
                )
                .unwrap();
                arguments.push(format!("{} %capture{}", capture_type.text(), index));
            }
            let arguments = arguments.join(", ");
            if target_signature.ret == LlType::Void {
                writeln!(
                    definition,
                    "  call void @{}({})\n  ret void\n}}",
                    sanitize_symbol(&target_symbol),
                    arguments
                )
                .unwrap();
            } else {
                writeln!(
                    definition,
                    "  %result = call {} @{}({})\n  ret {} %result\n}}",
                    target_signature.ret.text(),
                    sanitize_symbol(&target_symbol),
                    arguments,
                    target_signature.ret.text()
                )
                .unwrap();
            }
            self.module.push_str(&definition);
            self.module.push('\n');

            let callable_capture_offsets = capture_layout
                .iter()
                .filter_map(|(capture_type, offset)| {
                    (*capture_type == LlType::Callable).then_some(*offset)
                })
                .collect::<Vec<_>>();
            if !callable_capture_offsets.is_empty() {
                let drop_symbol = format!("{}_drop", sanitize_symbol(&adapter_symbol));
                let mut drop_definition = format!("define void @{}(ptr %env) {{\nentry:\n", drop_symbol);
                for (index, offset) in callable_capture_offsets.iter().enumerate() {
                    writeln!(drop_definition, "  %drop_slot{} = getelementptr inbounds i8, ptr %env, i64 {}", index, offset).unwrap();
                    writeln!(drop_definition, "  %drop_callable{} = load %FusionCallable, ptr %drop_slot{}, align 8", index, index).unwrap();
                    writeln!(drop_definition, "  call void @fusion_callable_release(%FusionCallable %drop_callable{})", index).unwrap();
                }
                drop_definition.push_str("  ret void\n}\n");
                self.module.push_str(&drop_definition);
                self.module.push('\n');
            }
        }

        let environment = if captures.is_empty() {
            "null".to_string()
        } else {
            let environment = self.temp();
            writeln!(
                out,
                "  {} = call ptr @fusion_closure_env_alloc(i64 {})",
                environment, environment_size
            )
            .unwrap();
            if capture_layout.iter().any(|(capture_type, _)| *capture_type == LlType::Callable) {
                let destructor_slot = self.temp();
                writeln!(out, "  {} = getelementptr inbounds i8, ptr {}, i64 -8", destructor_slot, environment).unwrap();
                writeln!(out, "  store ptr @{}_drop, ptr {}, align 8", sanitize_symbol(&adapter_symbol), destructor_slot).unwrap();
            }
            for ((capture_type, slot), (_, offset)) in
                captured_slots.iter().zip(capture_layout.iter())
            {
                let value = self.temp();
                writeln!(
                    out,
                    "  {} = load {}, ptr {}",
                    value,
                    capture_type.text(),
                    slot
                )
                .unwrap();
                let destination = self.temp();
                writeln!(
                    out,
                    "  {} = getelementptr inbounds i8, ptr {}, i64 {}",
                    destination, environment, offset
                )
                .unwrap();
                if *capture_type == LlType::Callable {
                    writeln!(
                        out,
                        "  call void @fusion_callable_retain(%FusionCallable {})",
                        value
                    )
                    .unwrap();
                }
                writeln!(
                    out,
                    "  store {} {}, ptr {}, align {}",
                    capture_type.text(),
                    value,
                    destination,
                    match capture_type { LlType::I1 => 1, _ => 8 }
                )
                .unwrap();
            }
            environment
        };
        let entry = self.temp();
        writeln!(
            out,
            "  {} = insertvalue %FusionCallable zeroinitializer, ptr @{}, 0",
            entry,
            sanitize_symbol(&adapter_symbol)
        )
        .unwrap();
        let callable = self.temp();
        writeln!(
            out,
            "  {} = insertvalue %FusionCallable {}, ptr {}, 1",
            callable, entry, environment
        )
        .unwrap();
        Ok(callable)
    }

    fn emit_expr(&mut self, e: &Expression, out: &mut String) -> Result<String, FusionError> {
        match e {
            Expression::Number { value, .. } => Ok(value.to_string()),
            Expression::WideNumber { .. } => Err(self.unsupported(
                "integer literals above i64::MAX need exact-width native lowering (u64 above i64::MAX, i128, u128), which is not implemented yet; use the interpreter",
            )),
            Expression::Float { value, .. } => Ok(format!("{:.17e}", value)),
            Expression::Boolean { value, .. } => Ok(if *value {
                "true".into()
            } else {
                "false".into()
            }),
            Expression::String { value, .. } => Ok(self.string_ptr(value)),
            Expression::Tuple { elements, .. } | Expression::Array { elements, .. } => {
                // Tuples and arrays retain their established packed i64 slot layout.
                // Callable values are boxed as complete %FusionCallable pairs in tracked
                // heap storage; the collection slot stores only the box pointer. Arrays
                // remain homogeneous, so every element must have the same native type.
                let is_array = matches!(e, Expression::Array { .. });
                let tuple_ptr = self.temp();
                writeln!(out, "  {} = call ptr @fusion_tuple_new(i64 {})", tuple_ptr, elements.len()).unwrap();
                let mut array_element_type: Option<LlType> = None;
                let mut callable_indices = Vec::new();
                let mut aggregate_indices = Vec::new();
                for (index, element) in elements.iter().enumerate() {
                    let value = self.emit_expr(element, out)?;
                    let element_type = self.expr_type(element);
                    if is_array {
                        if let Some(previous) = array_element_type {
                            if previous != element_type {
                                return Err(self.unsupported("heterogeneous native arrays are unsupported"));
                            }
                        } else {
                            array_element_type = Some(element_type);
                        }
                    }
                    let encoded = match element_type {
                        LlType::I64 => value,
                        LlType::I1 => {
                            let widened = self.temp();
                            writeln!(out, "  {} = zext i1 {} to i64", widened, value).unwrap();
                            widened
                        }
                        LlType::F64 => {
                            let bits = self.temp();
                            writeln!(out, "  {} = bitcast double {} to i64", bits, value).unwrap();
                            bits
                        }
                        LlType::Ptr => {
                            // Nominal aggregates stored in a container are owned by it:
                            // copies retain, fresh constructor/call results transfer.
                            let element_fusion_type = self.fusion_type_of_expr(element);
                            if self.nominal_identity_for_expression(element).is_some()
                                || self.nominal_identity_for_field_type(&element_fusion_type).is_some()
                            {
                                aggregate_indices.push(index);
                                self.emit_aggregate_retain_for_ast_copy(element, &element_fusion_type, &value, out);
                            }
                            let bits = self.temp();
                            writeln!(out, "  {} = ptrtoint ptr {} to i64", bits, value).unwrap();
                            bits
                        }
                        LlType::Callable => {
                            callable_indices.push(index);
                            self.emit_callable_retain_for_ast_copy(element, &value, out);
                            let pair_storage = self.temp();
                            writeln!(out, "  {} = call ptr @fusion_heap_alloc(i64 16)", pair_storage).unwrap();
                            writeln!(out, "  store %FusionCallable {}, ptr {}, align 8", value, pair_storage).unwrap();
                            let bits = self.temp();
                            writeln!(out, "  {} = ptrtoint ptr {} to i64", bits, pair_storage).unwrap();
                            bits
                        }
                        LlType::Void => return Err(self.unsupported("void value cannot be stored in a tuple or array")),
                    };
                    let slot_ptr = self.temp();
                    writeln!(out, "  {} = getelementptr inbounds i64, ptr {}, i64 {}", slot_ptr, tuple_ptr, index).unwrap();
                    writeln!(out, "  store i64 {}, ptr {}, align 8", encoded, slot_ptr).unwrap();
                }
                self.emit_tuple_callable_destructor(&callable_indices, &aggregate_indices, &tuple_ptr, out);
                Ok(tuple_ptr)
            }
            Expression::StructConstructor { name, fields, .. } => {
                let identity = self.nominal_identity_for_type_name(name).ok_or_else(|| {
                    self.unsupported(format!("struct constructor '{}' has no HIR declaration identity", name))
                })?;
                let llvm_name = self.llvm_type_name_by_id(&identity).ok_or_else(|| {
                    self.unsupported(format!("LLVM layout missing for struct {}::{}", identity.module, identity.name))
                })?.to_string();
                let layout = self.struct_layouts_by_id.get(&identity).cloned().ok_or_else(|| {
                    self.unsupported(format!("struct layout missing for {}::{}", identity.module, identity.name))
                })?;
                if fields.len() != layout.fields.len() {
                    return Err(self.unsupported(format!("struct constructor '{}' supplies {} fields but the declaration requires {}", name, fields.len(), layout.fields.len())));
                }
                let destructor = Self::aggregate_destructor_symbol(&identity);
                let value_ptr = self.emit_heap_allocation_for_named_type_with_destructor(
                    &llvm_name,
                    &format!("@{}", destructor),
                    out,
                );
                let mut initialized_fields = HashSet::new();
                for (field_name, field_value) in fields {
                    if !initialized_fields.insert(field_name.as_str()) {
                        return Err(self.unsupported(format!("struct constructor '{}' initializes field '{}' more than once", name, field_name)));
                    }
                    let (field_id, _) = self.struct_field_by_owner_and_name(&identity, field_name)
                        .ok_or_else(|| self.unsupported(format!("unknown field '{}' on {}::{}", field_name, identity.module, identity.name)))?;
                    let index = self.struct_field_index_by_id(&field_id).ok_or_else(|| self.unsupported("HIR field identity has no LLVM index"))?;
                    let field_type = layout.fields.get(index).map(|(_, ty)| ty.clone()).ok_or_else(|| self.unsupported("HIR field index is outside struct layout"))?;
                    let emitted = self.emit_expr(field_value, out)?;
                    let native = self.native_type_for_fusion_type(&field_type);
                    if native == LlType::Callable {
                        self.emit_callable_retain_for_ast_copy(field_value, &emitted, out);
                    } else {
                        self.emit_aggregate_retain_for_ast_copy(
                            field_value,
                            &field_type,
                            &emitted,
                            out,
                        );
                    }
                    let address = self.temp();
                    writeln!(out, "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}", address, llvm_name, value_ptr, index).unwrap();
                    writeln!(out, "  store {} {}, ptr {}", native.text(), emitted, address).unwrap();
                }
                Ok(value_ptr)
            }
            Expression::EnumConstructor { enum_name, variant, arguments, .. } => {
                let enum_identity = self.nominal_identity_for_type_name(enum_name).ok_or_else(|| {
                    self.unsupported(format!("enum constructor '{}' has no HIR declaration identity", enum_name))
                })?;
                let enum_llvm_name = self.llvm_type_name_by_id(&enum_identity).ok_or_else(|| self.unsupported("LLVM enum layout is missing"))?.to_string();
                let variant_identity = self.enum_variant_definition_ids.get(&(enum_name.clone(), variant.clone())).cloned()
                    .ok_or_else(|| self.unsupported(format!("enum variant '{}::{}' has no HIR identity", enum_name, variant)))?;
                let discriminant = self.enum_variant_discriminant_by_id(&variant_identity).ok_or_else(|| self.unsupported("enum variant has no discriminant"))?;
                let payload_types = self.enum_payloads_by_id.get(&variant_identity).cloned()
                    .ok_or_else(|| self.unsupported(format!("enum payload layout missing for '{}::{}'", enum_name, variant)))?;
                if payload_types.len() != arguments.len() {
                    return Err(self.unsupported(format!("enum variant '{}::{}' expects {} payload values", enum_name, variant, payload_types.len())));
                }
                let payload_ptr = if arguments.is_empty() {
                    "null".to_string()
                } else {
                    let payload_name = self.enum_variant_layout_names_by_id.get(&variant_identity).cloned().ok_or_else(|| self.unsupported("enum payload LLVM layout is missing"))?;
                    let ptr = self.emit_heap_allocation_for_named_type(&payload_name, out);
                    for (index, (argument, payload_type)) in arguments.iter().zip(payload_types.iter()).enumerate() {
                        let emitted = self.emit_expr(argument, out)?;
                        let native = self.native_type_for_fusion_type(payload_type);
                        if native == LlType::Callable {
                            self.emit_callable_retain_for_ast_copy(argument, &emitted, out);
                        } else {
                            self.emit_aggregate_retain_for_ast_copy(argument, payload_type, &emitted, out);
                        }
                        let address = self.temp();
                        writeln!(out, "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}", address, payload_name, ptr, index).unwrap();
                        writeln!(out, "  store {} {}, ptr {}", native.text(), emitted, address).unwrap();
                    }
                    ptr
                };
                let enum_destructor = Self::aggregate_destructor_symbol(&enum_identity);
                let enum_ptr = self.emit_heap_allocation_for_named_type_with_destructor(
                    &enum_llvm_name,
                    &format!("@{}", enum_destructor),
                    out,
                );
                let tag_ptr = self.temp();
                writeln!(out, "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 0", tag_ptr, enum_llvm_name, enum_ptr).unwrap();
                writeln!(out, "  store i32 {}, ptr {}", discriminant, tag_ptr).unwrap();
                let data_ptr = self.temp();
                writeln!(out, "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 1", data_ptr, enum_llvm_name, enum_ptr).unwrap();
                writeln!(out, "  store ptr {}, ptr {}", payload_ptr, data_ptr).unwrap();
                Ok(enum_ptr)
            }
            Expression::Property { object, name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                if let Some(reference) = self.function_value_references.get(&key).cloned() {
                    return self.emit_native_callable_value(&reference, out);
                }
                let (address, native_type, _) = self.emit_struct_field_address(object, name, out)?;
                let value = self.temp();
                writeln!(out, "  {} = load {}, ptr {}", value, native_type.text(), address).unwrap();
                Ok(value)
            }
            Expression::Index { array, index, .. } => {
                let is_array = matches!(array.as_ref(), Expression::Array { .. })
                    || matches!(self.fusion_type_of_expr(array), Type::Array(_));
                let element_type = match index.as_ref() {
                    Expression::Number { value, .. } if *value >= 0 => self.tuple_element_type(array, *value as usize),
                    _ if is_array => match self.fusion_type_of_expr(array) { Type::Array(element) => Some(*element), _ => None },
                    _ => None,
                }.ok_or_else(|| self.unsupported("tuple index is out of bounds or array element type is unknown"))?;
                let native_element_type = self.native_type_for_fusion_type(&element_type);
                let collection = self.emit_expr(array, out)?;
                let index_value = match index.as_ref() {
                    Expression::Number { value, .. } if *value >= 0 => value.to_string(),
                    _ if is_array => self.emit_expr(index, out)?,
                    _ => return Err(self.unsupported("native tuple indexing requires a literal index; arrays accept dynamic integer indexes")),
                };
                if is_array {
                    let length = self.temp();
                    writeln!(out, "  {} = call i64 @fusion_tuple_len(ptr {})", length, collection).unwrap();
                    let valid = self.temp();
                    writeln!(out, "  {} = icmp ult i64 {}, {}", valid, index_value, length).unwrap();
                    let good = self.block("index.valid");
                    let bad = self.block("index.oob");
                    writeln!(out, "  br i1 {}, label %{}, label %{}", valid, good, bad).unwrap();
                    writeln!(out, "{}:", bad).unwrap();
                    writeln!(out, "  call void @llvm.trap()").unwrap();
                    writeln!(out, "  unreachable").unwrap();
                    writeln!(out, "{}:", good).unwrap();
                }
                let slot = self.temp();
                writeln!(out, "  {} = getelementptr inbounds i64, ptr {}, i64 {}", slot, collection, index_value).unwrap();
                let encoded = self.temp();
                writeln!(out, "  {} = load i64, ptr {}, align 8", encoded, slot).unwrap();
                match native_element_type {
                    LlType::I64 => Ok(encoded),
                    LlType::I1 => { let value = self.temp(); writeln!(out, "  {} = trunc i64 {} to i1", value, encoded).unwrap(); Ok(value) }
                    LlType::F64 => { let value = self.temp(); writeln!(out, "  {} = bitcast i64 {} to double", value, encoded).unwrap(); Ok(value) }
                    LlType::Ptr => { let value = self.temp(); writeln!(out, "  {} = inttoptr i64 {} to ptr", value, encoded).unwrap(); Ok(value) }
                    LlType::Callable => {
                        let pair_storage = self.temp();
                        writeln!(out, "  {} = inttoptr i64 {} to ptr", pair_storage, encoded).unwrap();
                        let callable = self.temp();
                        writeln!(out, "  {} = load %FusionCallable, ptr {}, align 8", callable, pair_storage).unwrap();
                        Ok(callable)
                    }
                    LlType::Void => Err(self.unsupported("cannot index a collection element of type void")),
                }
            }
            Expression::Closure { name, captures, span } => {
                self.emit_native_closure_value(name, captures, *span, out)
            },
            Expression::Identifier { name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                if let Some(reference) = self.function_value_references.get(&key).cloned() {
                    return self.emit_native_callable_value(&reference, out);
                }
                if let Some((ty, symbol)) = self.global_constants.get(name).cloned() {
                    let value = self.temp();
                    writeln!(out, "  {} = load {}, ptr @{}", value, ty.text(), symbol).unwrap();
                    return Ok(value);
                }
                if self.static_mut_globals.contains(name) {
                    return Err(self.unsupported(format!("`static mut` '{}' is not supported by the native backend yet; mutable globals currently run only in the interpreter", name)));
                }
                if self.unsupported_global_constants.contains(name) {
                    return Err(self.unsupported(format!("package constant '{}' has a non-literal initializer and cannot yet be emitted as a cross-package global", name)));
                }
                let (ty, slot) = self.locals.get(name).cloned()
                    .ok_or_else(|| self.unsupported(format!("unknown local '{}'", name)))?;
                let t = self.temp();
                writeln!(out, "  {} = load {}, ptr {}", t, ty.text(), slot).unwrap();
                Ok(t)
            }
            Expression::Binary {
                left,
                operator,
                right,
                ..
            } => {
                let l = self.emit_expr(left, out)?;
                let r = self.emit_expr(right, out)?;
                let ty = self.expr_type(left);
                if matches!(ty, LlType::I64) {
                    match operator {
                        Operator::Plus => {
                            return Ok(self.emit_checked_i64_arithmetic("sadd", &l, &r, out))
                        }
                        Operator::Minus => {
                            return Ok(self.emit_checked_i64_arithmetic("ssub", &l, &r, out))
                        }
                        Operator::Multiply => {
                            return Ok(self.emit_checked_i64_arithmetic("smul", &l, &r, out))
                        }
                        Operator::Divide => {
                            return Ok(self.emit_checked_i64_division(&l, &r, out))
                        }
                        _ => {}
                    }
                }
                let t = self.temp();
                match (operator, ty) {
                    (Operator::Plus, LlType::I64) => {
                        writeln!(out, "  {} = add i64 {}, {}", t, l, r)
                    }
                    (Operator::Minus, LlType::I64) => {
                        writeln!(out, "  {} = sub i64 {}, {}", t, l, r)
                    }
                    (Operator::Multiply, LlType::I64) => {
                        writeln!(out, "  {} = mul i64 {}, {}", t, l, r)
                    }
                    (Operator::Divide, LlType::I64) => {
                        writeln!(out, "  {} = sdiv i64 {}, {}", t, l, r)
                    }
                    (Operator::Plus, LlType::F64) => {
                        writeln!(out, "  {} = fadd double {}, {}", t, l, r)
                    }
                    (Operator::Minus, LlType::F64) => {
                        writeln!(out, "  {} = fsub double {}, {}", t, l, r)
                    }
                    (Operator::Multiply, LlType::F64) => {
                        writeln!(out, "  {} = fmul double {}, {}", t, l, r)
                    }
                    (Operator::Divide, LlType::F64) => {
                        writeln!(out, "  {} = fdiv double {}, {}", t, l, r)
                    }
                    (Operator::Equal, LlType::I64) => {
                        writeln!(out, "  {} = icmp eq i64 {}, {}", t, l, r)
                    }
                    (Operator::NotEqual, LlType::I64) => {
                        writeln!(out, "  {} = icmp ne i64 {}, {}", t, l, r)
                    }
                    (Operator::Less, LlType::I64) => {
                        writeln!(out, "  {} = icmp slt i64 {}, {}", t, l, r)
                    }
                    (Operator::LessEqual, LlType::I64) => {
                        writeln!(out, "  {} = icmp sle i64 {}, {}", t, l, r)
                    }
                    (Operator::Greater, LlType::I64) => {
                        writeln!(out, "  {} = icmp sgt i64 {}, {}", t, l, r)
                    }
                    (Operator::GreaterEqual, LlType::I64) => {
                        writeln!(out, "  {} = icmp sge i64 {}, {}", t, l, r)
                    }
                    (Operator::And, LlType::I1) => writeln!(out, "  {} = and i1 {}, {}", t, l, r),
                    (Operator::Or, LlType::I1) => writeln!(out, "  {} = or i1 {}, {}", t, l, r),
                    (Operator::Equal, LlType::F64) => {
                        writeln!(out, "  {} = fcmp oeq double {}, {}", t, l, r)
                    }
                    (Operator::NotEqual, LlType::F64) => {
                        writeln!(out, "  {} = fcmp one double {}, {}", t, l, r)
                    }
                    (Operator::Less, LlType::F64) => {
                        writeln!(out, "  {} = fcmp olt double {}, {}", t, l, r)
                    }
                    (Operator::LessEqual, LlType::F64) => {
                        writeln!(out, "  {} = fcmp ole double {}, {}", t, l, r)
                    }
                    (Operator::Greater, LlType::F64) => {
                        writeln!(out, "  {} = fcmp ogt double {}, {}", t, l, r)
                    }
                    (Operator::GreaterEqual, LlType::F64) => {
                        writeln!(out, "  {} = fcmp oge double {}, {}", t, l, r)
                    }
                    _ => return Err(self.unsupported("invalid LLVM binary operation")),
                }
                .map_err(|e| self.unsupported(e.to_string()))?;
                Ok(t)
            }
            Expression::Conversion { .. } => {
                return Err(
                    self.unsupported("type conversions are not yet lowered by the LLVM backend")
                );
            }
            Expression::Unary {
                operator,
                expression,
                ..
            } => {
                let x = self.emit_expr(expression, out)?;
                let ty = self.expr_type(expression);
                if matches!(ty, LlType::I64) && matches!(operator, UnaryOperator::Negate) {
                    return Ok(self.emit_checked_i64_arithmetic("ssub", "0", &x, out));
                }
                let t = self.temp();
                match (operator, ty) {
                    (UnaryOperator::Negate, LlType::I64) => {
                        writeln!(out, "  {} = sub i64 0, {}", t, x)
                    }
                    (UnaryOperator::Negate, LlType::F64) => {
                        writeln!(out, "  {} = fneg double {}", t, x)
                    }
                    (UnaryOperator::Not, LlType::I1) => {
                        writeln!(out, "  {} = xor i1 {}, true", t, x)
                    }
                    _ => return Err(self.unsupported("invalid unary operation")),
                }
                .map_err(|e| self.unsupported(e.to_string()))?;
                Ok(t)
            }
            Expression::MethodCall { object, arguments, span, .. } => {
                let target_symbol = self.method_call_targets.get(&(self.current_module.clone().unwrap_or_default(), span.start, span.end)).cloned()
                    .ok_or_else(|| self.unsupported("method call has no resolved HIR target; compile through emit_project"))?;
                let sig = self.functions.get(&target_symbol).cloned().ok_or_else(||
                    self.unsupported(format!("resolved method target '{}' has no emitted ABI", target_symbol)))?;
                if sig.params.len() != arguments.len() + 1 {
                    return Err(self.unsupported(format!("method '{}' ABI expects {} total parameters (receiver plus arguments), got {}", target_symbol, sig.params.len(), arguments.len() + 1)));
                }
                let receiver = self.emit_expr(object, out)?;
                let mut args = vec![format!("{} {}", sig.params[0].text(), receiver)];
                for (index, argument) in arguments.iter().enumerate() {
                    let value = self.emit_expr(argument, out)?;
                    args.push(format!("{} {}", sig.params[index + 1].text(), value));
                }
                if sig.ret == LlType::Void {
                    writeln!(out, "  call void @{}({})", sanitize_symbol(&target_symbol), args.join(", ")).unwrap();
                    Ok("0".into())
                } else {
                    let result = self.temp();
                    writeln!(out, "  {} = call {} @{}({})", result, sig.ret.text(), sanitize_symbol(&target_symbol), args.join(", ")).unwrap();
                    Ok(result)
                }
            }
            Expression::Call {
                name, arguments, span, ..
            } => {
                if self.locals.get(name).map(|(ty, _)| *ty) == Some(LlType::Callable) {
                    self.emit_indirect_callable_call(name, arguments, out)
                } else if self.foreign_functions.contains_key(name) {
                    self.emit_foreign_call(name, arguments, out)
                } else if name == "print" {
                    if arguments.len() != 1 {
                        return Err(self.unsupported("print currently takes exactly one argument"));
                    }
                    let e = &arguments[0];
                    let v = self.emit_expr(e, out);
                    let ty = self.expr_type(e);
                    match ty {
                        LlType::I64 => {
                            let fmt = self.string_ptr("%ld\n");
                            let f = self.temp();
                            writeln!(
                                out,
                                "  {} = call i32 (ptr, ...) @printf(ptr {}, i64 {})",
                                f,
                                fmt,
                                v.unwrap()
                            )
                            .unwrap();
                        }
                        LlType::F64 => {
                            let fmt = self.string_ptr("%f\n");
                            let f = self.temp();
                            writeln!(
                                out,
                                "  {} = call i32 (ptr, ...) @printf(ptr {}, double {})",
                                f,
                                fmt,
                                v.unwrap()
                            )
                            .unwrap();
                        }
                        LlType::I1 => {
                            let truep = self.string_ptr("true\n");
                            let falsep = self.string_ptr("false\n");
                            let sel = self.temp();
                            writeln!(
                                out,
                                "  {} = select i1 {}, ptr {}, ptr {}",
                                sel,
                                v.unwrap(),
                                truep,
                                falsep
                            )
                            .unwrap();
                            let f = self.temp();
                            writeln!(out, "  {} = call i32 @puts(ptr {})", f, sel).unwrap();
                        }
                        LlType::Ptr => {
                            let f = self.temp();
                            writeln!(out, "  {} = call i32 @puts(ptr {})", f, v.unwrap()).unwrap();
                        }
                        LlType::Callable => return Err(self.unsupported("printing callable values is not supported")),
                        LlType::Void => return Err(self.unsupported("cannot print void")),
                    }
                    Ok("0".into())
                } else {
                    // Project calls are selected by their resolved HIR call-site
                    // identity. The compatibility-name lookup remains only for
                    // standalone programs and unresolved legacy intrinsics.
                    let target_symbol = self.function_call_targets
                        .get(&(self.current_module.clone().unwrap_or_default(), span.start, span.end)).cloned()
                        .unwrap_or_else(|| self.resolved_backend_function_symbol(name));
                    let sig = self.functions.get(&target_symbol).or_else(|| self.functions.get(name)).cloned().ok_or_else(|| {
                        self.unsupported(format!("unknown function '{}' (resolved target '{}')", name, target_symbol))
                    })?;
                    if sig.params.len() != arguments.len() {
                        return Err(self.unsupported(format!(
                            "function '{}' expects {} arguments",
                            name,
                            sig.params.len()
                        )));
                    }
                    let mut args = Vec::new();
                    for (i, a) in arguments.iter().enumerate() {
                        let v = self.emit_expr(a, out)?;
                        args.push(format!("{} {}", sig.params[i].text(), v));
                    }
                    if sig.ret == LlType::Void {
                        writeln!(
                            out,
                            "  call void @{}({})",
                            sanitize_symbol(&target_symbol),
                            args.join(", ")
                        )
                        .unwrap();
                        Ok("0".into())
                    } else {
                        let t = self.temp();
                        writeln!(
                            out,
                            "  {} = call {} @{}({})",
                            t,
                            sig.ret.text(),
                            sanitize_symbol(&target_symbol),
                            args.join(", ")
                        )
                        .unwrap();
                        Ok(t)
                    }
                }
            }
            _ => Err(self.unsupported("expression is not yet lowered by the LLVM backend")),
        }
    }

    fn tuple_element_type(&self, tuple: &Expression, index: usize) -> Option<Type> {
        match tuple {
            Expression::Tuple { elements, .. } => {
                elements.get(index).map(|e| self.fusion_type_of_expr(e))
            }
            Expression::Array { elements, .. } => {
                elements.first().map(|e| self.fusion_type_of_expr(e))
            }
            Expression::Identifier { name, .. } => self
                .tuple_types
                .get(name)
                .and_then(|items| items.get(index))
                .cloned()
                .or_else(|| self.array_types.get(name).cloned()),
            Expression::Index {
                array,
                index: inner_index,
                ..
            } => {
                let Expression::Number { value, .. } = inner_index.as_ref() else {
                    return None;
                };
                if *value < 0 {
                    return None;
                }
                match self.tuple_element_type(array, *value as usize)? {
                    Type::Tuple(items) => items.get(index).cloned(),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn fusion_type_of_expr(&self, e: &Expression) -> Type {
        match e {
            Expression::Tuple { elements, .. } => Type::Tuple(
                elements
                    .iter()
                    .map(|e| self.fusion_type_of_expr(e))
                    .collect(),
            ),
            Expression::Array { elements, .. } => Type::Array(Box::new(
                elements
                    .first()
                    .map(|e| self.fusion_type_of_expr(e))
                    .unwrap_or(Type::Unknown),
            )),
            Expression::Number { .. } => Type::Num,
            Expression::Float { .. } => Type::Float,
            Expression::Boolean { .. } => Type::Bool,
            Expression::String { .. } => Type::String,
            Expression::Closure { .. } => Type::Unknown,
            Expression::Identifier { name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                if let Some(reference) = self.function_value_references.get(&key) {
                    return fusion_type_from_hir_type(&reference.signature);
                }
                if let Some(items) = self.tuple_types.get(name) {
                    return Type::Tuple(items.clone());
                }
                if let Some(element) = self.array_types.get(name) {
                    return Type::Array(Box::new(element.clone()));
                }
                match self.locals.get(name).map(|entry| entry.0) {
                    Some(LlType::I64) => Type::Num,
                    Some(LlType::I1) => Type::Bool,
                    Some(LlType::F64) => Type::Float,
                    Some(LlType::Ptr) => Type::String,
                    Some(LlType::Callable) => self
                        .callable_signatures_by_local
                        .get(name)
                        .map(fusion_type_from_hir_type)
                        .unwrap_or(Type::Unknown),
                    _ => Type::Unknown,
                }
            }
            Expression::Property { object, name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                self.function_value_references
                    .get(&key)
                    .map(|reference| fusion_type_from_hir_type(&reference.signature))
                    .or_else(|| {
                        self.callable_signature_for_struct_field(object, name)
                            .map(|signature| fusion_type_from_hir_type(&signature))
                    })
                    .unwrap_or(Type::Unknown)
            }
            Expression::Call { name, span, .. } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                self.callable_return_signatures_by_callsite
                    .get(&key)
                    .map(fusion_type_from_hir_type)
                    .or_else(|| {
                        self.callable_signatures_by_local.get(name).and_then(|signature| {
                            match signature {
                                crate::hir::HirType::Function { return_type, .. }
                                    if matches!(return_type.as_ref(), crate::hir::HirType::Function { .. }) =>
                                {
                                    Some(fusion_type_from_hir_type(return_type))
                                }
                                _ => None,
                            }
                        })
                    })
                    .unwrap_or(Type::Unknown)
            }
            Expression::Index { array, index, .. } => {
                if let Expression::Number { value, .. } = index.as_ref() {
                    if *value >= 0 {
                        if let Some(ty) = self.tuple_element_type(array, *value as usize) {
                            return ty;
                        }
                    }
                }
                if let Type::Array(element) = self.fusion_type_of_expr(array) {
                    return *element;
                }
                Type::Unknown
            }
            _ => Type::Unknown,
        }
    }

    fn native_type_for_fusion_type(&self, ty: &Type) -> LlType {
        match ty {
            Type::Num => LlType::I64,
            Type::Float => LlType::F64,
            Type::Generic(name) if matches!(name.as_str(), "f32" | "f64") => LlType::F64,
            Type::Generic(name) if name == "*opaque" => LlType::Ptr,
            Type::Generic(_) => LlType::I64,
            Type::Bool => LlType::I1,
            Type::String | Type::Tuple(_) | Type::Array(_) | Type::Struct(_) | Type::Enum(_) => {
                LlType::Ptr
            }
            Type::Function(_, _) => LlType::Callable,
            Type::Void => LlType::Void,
            _ => LlType::I64,
        }
    }

    fn expr_type(&self, e: &Expression) -> LlType {
        match e {
            Expression::Number { .. } => LlType::I64,
            Expression::Float { .. } => LlType::F64,
            Expression::Boolean { .. } => LlType::I1,
            Expression::String { .. } => LlType::Ptr,
            Expression::Binary { left, operator, .. } => match operator {
                Operator::Equal
                | Operator::NotEqual
                | Operator::Less
                | Operator::LessEqual
                | Operator::Greater
                | Operator::GreaterEqual
                | Operator::And
                | Operator::Or => LlType::I1,
                _ => self.expr_type(left),
            },
            Expression::Conversion { target_type, .. } => self.llvm_type_name(target_type),
            Expression::Unary {
                operator,
                expression,
                ..
            } => match operator {
                UnaryOperator::Not => LlType::I1,
                _ => self.expr_type(expression),
            },
            Expression::Closure { .. } => LlType::Callable,
            Expression::Identifier { name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                if self.function_value_references.contains_key(&key) {
                    return LlType::Callable;
                }
                self.locals
                .get(name)
                .map(|x| x.0)
                .or_else(|| self.global_constants.get(name).map(|entry| entry.0))
                .unwrap_or(LlType::I64)
            },
            Expression::Index { array, index, .. } => {
                if let Expression::Number { value, .. } = index.as_ref() {
                    if *value >= 0 {
                        if let Some(ty) = self.tuple_element_type(array, *value as usize) {
                            return self.native_type_for_fusion_type(&ty);
                        }
                    }
                }
                if matches!(self.fusion_type_of_expr(array), Type::Array(_)) {
                    if let Type::Array(element) = self.fusion_type_of_expr(array) {
                        return self.native_type_for_fusion_type(&element);
                    }
                }
                LlType::I64
            }
            Expression::Tuple { .. }
            | Expression::Array { .. }
            | Expression::StructConstructor { .. }
            | Expression::EnumConstructor { .. } => LlType::Ptr,
            Expression::Property { object, name, span } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                if self.function_value_references.contains_key(&key)
                    || self.callable_signature_for_struct_field(object, name).is_some()
                {
                    LlType::Callable
                } else {
                    self.nominal_identity_for_expression(object)
                        .and_then(|owner| self.struct_field_by_owner_and_name(&owner, name))
                        .map(|(_, field_type)| self.native_type_for_fusion_type(&field_type))
                        .unwrap_or(LlType::I64)
                }
            },
            Expression::Call { name, span, .. } => {
                let key = (self.current_module.clone().unwrap_or_default(), span.start, span.end);
                self.callable_return_signatures_by_callsite
                    .get(&key)
                    .and_then(hir_scalar_llvm_type)
                    .or_else(|| {
                        self.callable_signatures_by_local
                            .get(name)
                            .and_then(|signature| match signature {
                                crate::hir::HirType::Function { return_type, .. } => {
                                    hir_scalar_llvm_type(return_type)
                                }
                                _ => None,
                            })
                    })
                    .or_else(|| self.function_call_targets.get(&key)
                        .and_then(|symbol| self.functions.get(symbol))
                        .map(|signature| signature.ret))
                    .or_else(|| self.functions.get(name).map(|signature| signature.ret))
                    .unwrap_or(LlType::I64)
            },
            Expression::MethodCall { span, .. } => self
                .method_call_targets
                .get(&(
                    self.current_module.clone().unwrap_or_default(),
                    span.start,
                    span.end,
                ))
                .and_then(|symbol| self.functions.get(symbol))
                .map(|signature| signature.ret)
                .unwrap_or(LlType::I64),
            _ => LlType::I64,
        }
    }

    fn zero_for(&self, t: LlType) -> String {
        match t {
            LlType::I64 => "0".into(),
            LlType::I1 => "false".into(),
            LlType::F64 => "0.0".into(),
            LlType::Ptr => "null".into(),
            LlType::Callable => "zeroinitializer".into(),
            LlType::Void => "0".into(),
        }
    }
}

fn hir_method_backend_symbol(identity: &crate::hir::HirDefinitionId) -> String {
    fn encode(component: &str) -> String {
        let hex = component
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join("");
        format!("{}x{}", component.len(), hex)
    }
    let scopes = identity
        .scope
        .iter()
        .map(|scope| encode(scope))
        .collect::<Vec<_>>()
        .join("_");
    format!(
        "__fusion_method_m{}_c{}_{}_n{}",
        encode(&identity.module),
        identity.scope.len(),
        scopes,
        encode(&identity.name)
    )
}

/// Canonical logical backend symbol for a top-level Fusion function.
/// Keep this unprefixed: `sanitize_symbol` adds the single `_F` prefix when
/// emitting the symbol into LLVM IR, matching package extraction conventions.
fn hir_function_backend_symbol(identity: &crate::hir::HirDefinitionId) -> String {
    // HIR's `name` field can be a compatibility/mangled spelling. The
    // declaration identity retains the original source module and function name.
    // Keep the result unprefixed: `sanitize_symbol` adds the single `_F` prefix.
    crate::module_system::mangle_function(&identity.module, &identity.name)
}

fn hir_callable_type_from_type_expr(
    expression: &crate::type_expr::TypeExpr,
) -> Option<crate::hir::HirType> {
    use crate::hir::HirType;
    use crate::type_expr::TypeExpr;

    fn convert(expression: &TypeExpr) -> Option<HirType> {
        match expression {
            TypeExpr::Function { params, ret } => Some(HirType::Function {
                parameters: params.iter().map(convert).collect::<Option<Vec<_>>>()?,
                return_type: Box::new(convert(ret)?),
            }),
            TypeExpr::Named { name, args } if args.is_empty() => match name.as_str() {
                "num" | "int" | "i64" => Some(HirType::Num),
                "bool" => Some(HirType::Bool),
                "float" | "f64" | "f32" => Some(HirType::Float),
                "string" | "str" => Some(HirType::String),
                "void" => Some(HirType::Void),
                _ => None,
            },
            TypeExpr::Array(inner) => Some(HirType::Array(Box::new(convert(inner)?))),
            TypeExpr::Tuple(items) => Some(HirType::Tuple(
                items.iter().map(convert).collect::<Option<Vec<_>>>()?,
            )),
            TypeExpr::Reference { mutable, inner } => Some(HirType::Reference {
                mutable: *mutable,
                inner: Box::new(convert(inner)?),
            }),
            _ => None,
        }
    }

    match expression {
        TypeExpr::Function { .. } => convert(expression),
        _ => None,
    }
}

fn fusion_type_from_hir_type(ty: &crate::hir::HirType) -> Type {
    use crate::hir::HirType;

    match ty {
        HirType::Num => Type::Num,
        HirType::Float => Type::Float,
        HirType::Bool => Type::Bool,
        HirType::String => Type::String,
        HirType::Void => Type::Void,
        HirType::Array(element) => Type::Array(Box::new(fusion_type_from_hir_type(element))),
        HirType::Tuple(elements) => Type::Tuple(
            elements.iter().map(fusion_type_from_hir_type).collect(),
        ),
        HirType::Function { parameters, return_type } => Type::Function(
            parameters.iter().map(fusion_type_from_hir_type).collect(),
            Box::new(fusion_type_from_hir_type(return_type)),
        ),
        HirType::Reference { .. } | HirType::File | HirType::TcpStream => {
            Type::Generic("*opaque".into())
        }
        HirType::Nominal(identity) => Type::Struct(identity.name.clone()),
        HirType::Generic(name) => Type::Generic(name.clone()),
        _ => Type::Unknown,
    }
}

fn hir_scalar_llvm_type(ty: &crate::hir::HirType) -> Option<LlType> {
    match ty {
        crate::hir::HirType::Num => Some(LlType::I64),
        crate::hir::HirType::Bool => Some(LlType::I1),
        crate::hir::HirType::Float => Some(LlType::F64),
        crate::hir::HirType::String
        | crate::hir::HirType::Nominal(_)
        | crate::hir::HirType::Array(_)
        | crate::hir::HirType::Tuple(_) => Some(LlType::Ptr),
        crate::hir::HirType::Applied { constructor, .. } => hir_scalar_llvm_type(constructor),
        crate::hir::HirType::Function { .. } => Some(LlType::Callable),
        crate::hir::HirType::Void => Some(LlType::Void),
        _ => None,
    }
}

fn hir_expr_scalar_type(
    expression: &crate::hir::HirExpression,
    path: &[u32],
    refs: &[crate::hir::HirLocalReference],
    calls: &[crate::hir::HirCallReference],
    slots: &HashMap<crate::hir::HirLocalId, (LlType, String)>,
) -> Option<LlType> {
    match expression {
        crate::hir::HirExpression::Number(_) => Some(LlType::I64),
        crate::hir::HirExpression::Boolean(_) => Some(LlType::I1),
        crate::hir::HirExpression::Float(_) => Some(LlType::F64),
        crate::hir::HirExpression::String(_)
        | crate::hir::HirExpression::Array(_)
        | crate::hir::HirExpression::Tuple(_) => Some(LlType::Ptr),
        crate::hir::HirExpression::Identifier { .. } => refs
            .iter()
            .find(|r| r.path == path)
            .and_then(|r| slots.get(&r.local).map(|(ty, _)| *ty)),
        crate::hir::HirExpression::Call { .. } | crate::hir::HirExpression::MethodCall { .. } => {
            calls
                .iter()
                .find(|call| call.path == path)
                .and_then(|call| hir_scalar_llvm_type(&call.call.return_hir_type))
        }
        _ => None,
    }
}

fn sanitize_symbol(s: &str) -> String {
    let mut out = String::from("_F");
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    out
}

fn llvm_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match *b {
            b'\\' => out.push_str("\\5C"),
            b'"' => out.push_str("\\22"),
            b'\n' => out.push_str("\\0A"),
            b'\r' => out.push_str("\\0D"),
            b'\t' => out.push_str("\\09"),
            0x20..=0x7e => out.push(*b as char),
            b => write!(&mut out, "\\{:02X}", b).unwrap(),
        }
    }
    out
}

#[cfg(test)]
mod hir_layout_tests {
    use super::*;
    use crate::hir::{HirDefinitionId, HirDefinitionKind};

    #[test]
    fn bdwgc_heap_runtime_uses_scanned_allocations_without_aggregate_arena_roots() {
        let runtime = r#"@fusion_tuple_head = global ptr null
@fusion_heap_head = global ptr null

define ptr @fusion_heap_alloc(i64 %bytes) {
entry:
  %total = add i64 %bytes, 16
  %raw = call ptr @malloc(i64 %total)
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %old_head = load ptr, ptr @fusion_heap_head
  %old_int = ptrtoint ptr %old_head to i64
  store i64 %old_int, ptr %next_slot, align 8
  store ptr %raw, ptr @fusion_heap_head
  %data = getelementptr inbounds i8, ptr %raw, i64 16
  ret ptr %data
}

define void @fusion_heap_cleanup() {
entry:
  call void @free(ptr null)
  ret void
}

define ptr @fusion_tuple_new(i64 %count) {
entry:
  %slots = add i64 %count, 3
  %bytes = mul i64 %slots, 8
  %raw = call ptr @malloc(i64 %bytes)
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %old_head = load ptr, ptr @fusion_tuple_head
  %old_int = ptrtoint ptr %old_head to i64
  store i64 %old_int, ptr %next_slot, align 8
  store ptr %raw, ptr @fusion_tuple_head
  %count_slot = getelementptr inbounds i64, ptr %raw, i64 0
  store i64 %count, ptr %count_slot, align 8
  %destructor_slot = getelementptr inbounds i64, ptr %raw, i64 2
  store ptr null, ptr %destructor_slot, align 8
  %data = getelementptr inbounds i64, ptr %raw, i64 3
  ret ptr %data
}

define void @fusion_tuple_cleanup() {
entry:
  %raw = call ptr @malloc(i64 8)
  call void @free(ptr %raw)
  ret void
}"#;
        let configured = configure_native_heap_runtime(runtime, true);
        assert!(configured.contains("call ptr @fusion_mem_alloc(i64 %total)"));
        assert!(configured.contains("%data = getelementptr inbounds i8, ptr %raw, i64 16"));
        assert!(!configured.contains("@fusion_heap_head"));
        assert!(!configured.contains("store ptr %raw, ptr @fusion_heap_head"));
        assert!(configured.contains("define void @fusion_heap_cleanup() {\nentry:\n  ; Aggregate and closure allocations are no longer rooted"));
        assert!(!configured.contains("@fusion_tuple_head"));
        assert!(!configured.contains("store ptr %raw, ptr @fusion_tuple_head"));
        assert!(configured.contains("call ptr @fusion_mem_alloc(i64 %bytes)"));
        assert!(
    !configured.contains("call void @fusion_mem_free(ptr %raw)"),
    "BDWGC tuple storage must not be explicitly freed"
);
assert!(
    configured.contains(
        "call void @fusion_mem_register_finalizer(ptr %raw, ptr @fusion_tuple_gc_finalizer)"
    ),
    "BDWGC tuple allocations must register their finalizer"
);
        assert!(configured.contains("call void @fusion_mem_register_finalizer(ptr %raw, ptr @fusion_tuple_gc_finalizer)"));
        assert!(configured.contains("@fusion_heap_gc_finalizer(ptr %base, ptr %client_data)"));
        assert!(configured.contains("@fusion_tuple_gc_finalizer(ptr %base, ptr %client_data)"));
        assert!(configured.contains("atomicrmw xchg ptr %destructor_slot, ptr null acq_rel"));
        assert!(configured.contains("define void @fusion_tuple_cleanup() {\nentry:\n  ; Tuple/array storage and its destructor are owned by BDWGC finalization.\n  ret void"));
    }

    #[test]
    fn bdwgc_runtime_uses_tracing_lifetime_for_callables_and_aggregates() {
        let runtime = r#"@fusion_heap_head = global ptr null
@fusion_tuple_head = global ptr null

define ptr @fusion_heap_alloc(i64 %bytes) {
entry:
  %total = add i64 %bytes, 16
  %raw = call ptr @malloc(i64 %total)
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %old_head = load ptr, ptr @fusion_heap_head
  %old_int = ptrtoint ptr %old_head to i64
  store i64 %old_int, ptr %next_slot, align 8
  store ptr %raw, ptr @fusion_heap_head
  %data = getelementptr inbounds i8, ptr %raw, i64 16
  ret ptr %data
}

define void @fusion_heap_cleanup() {
entry:
  ret void
}

define ptr @fusion_tuple_new(i64 %count) {
entry:
  %slots = add i64 %count, 3
  %bytes = mul i64 %slots, 8
  %raw = call ptr @malloc(i64 %bytes)
  %next_slot = getelementptr inbounds i64, ptr %raw, i64 1
  %old_head = load ptr, ptr @fusion_tuple_head
  %old_int = ptrtoint ptr %old_head to i64
  store i64 %old_int, ptr %next_slot, align 8
  store ptr %raw, ptr @fusion_tuple_head
  %count_slot = getelementptr inbounds i64, ptr %raw, i64 0
  store i64 %count, ptr %count_slot, align 8
  %destructor_slot = getelementptr inbounds i64, ptr %raw, i64 2
  store ptr null, ptr %destructor_slot, align 8
  %data = getelementptr inbounds i64, ptr %raw, i64 3
  ret ptr %data
}

define void @fusion_tuple_cleanup() {
entry:
  ret void
}

define void @fusion_closure_env_retain(ptr %environment) {
entry:
  %header = getelementptr inbounds i8, ptr %environment, i64 -16
  %previous = atomicrmw add ptr %header, i64 1 acq_rel
  ret void
}

define void @fusion_closure_env_release(ptr %environment) {
entry:
  %header = getelementptr inbounds i8, ptr %environment, i64 -16
  %previous = atomicrmw sub ptr %header, i64 1 acq_rel
  ret void
}

define void @fusion_callable_retain(%FusionCallable %callable) {
entry:
  ret void
}

define void @fusion_callable_release(%FusionCallable %callable) {
entry:
  ret void
}

define void @fusion_aggregate_retain(ptr %aggregate) {
entry:
  %header = getelementptr inbounds i8, ptr %aggregate, i64 -16
  %previous = atomicrmw add ptr %header, i64 1 acq_rel
  ret void
}

define void @fusion_aggregate_release(ptr %aggregate) {
entry:
  %header = getelementptr inbounds i8, ptr %aggregate, i64 -16
  %previous = atomicrmw sub ptr %header, i64 1 acq_rel
  ret void
}"#;

        let configured = configure_native_heap_runtime(runtime, true);
        for signature in [
            "define void @fusion_closure_env_retain(ptr %environment)",
            "define void @fusion_closure_env_release(ptr %environment)",
            "define void @fusion_callable_retain(%FusionCallable %callable)",
            "define void @fusion_callable_release(%FusionCallable %callable)",
            "define void @fusion_aggregate_retain(ptr %aggregate)",
            "define void @fusion_aggregate_release(ptr %aggregate)",
        ] {
            let start = configured.find(signature).expect("ownership function should remain defined");
            let body_end = configured[start..].find("\n}").expect("function should close") + start;
            let body = &configured[start..body_end];
            assert!(body.contains("ret void"), "{} should have a no-op body", signature);
            assert!(!body.contains("atomicrmw"), "{} must not use refcounts in BDWGC mode", signature);
        }
    }

    #[test]
    fn system_heap_runtime_does_not_reference_bdwgc_finalizers() {
        let runtime = r#"define ptr @fusion_heap_alloc(i64 %bytes) {
entry:
  ret ptr null
}

define ptr @fusion_closure_env_alloc(i64 %bytes) {
entry:
  call void @fusion_mem_register_finalizer(ptr %allocation, ptr @fusion_heap_gc_finalizer)
  ret ptr null
}

define ptr @fusion_aggregate_alloc(i64 %bytes, ptr %destructor) {
entry:
  call void @fusion_mem_register_finalizer(ptr %header, ptr @fusion_heap_gc_finalizer)
  ret ptr null
}"#;
        let configured = configure_native_heap_runtime(runtime, false);
        assert!(!configured.contains("fusion_mem_register_finalizer"));
        assert!(!configured.contains("fusion_heap_gc_finalizer"));
        assert!(configured.contains("define ptr @fusion_heap_alloc"));
    }

    #[test]
    fn struct_destructor_releases_callable_fields() {
        let mut backend = LLVMBackend::new();
        let identity = HirDefinitionId::new("callbacks", "CallbackBox", HirDefinitionKind::Struct);
        backend.type_definition_ids.insert("callbacks_CallbackBox".into(), identity.clone());
        backend.llvm_type_names_by_id.insert(identity.clone(), "%fusion.struct.callback_box".into());
        backend.struct_layouts_by_id.insert(
            identity,
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![(
                    "callback".into(),
                    Type::Function(vec![Type::Num], Box::new(Type::Num)),
                )],
            },
        );

        backend.emit_preamble();
        assert!(backend.module.contains(
            "define void @fusion_drop_struct_Fcallbacks_CallbackBox(ptr %aggregate)"
        ));
        assert!(backend.module.contains("load %FusionCallable, ptr %field_addr_0"));
        assert!(backend.module.contains(
            "call void @fusion_callable_release(%FusionCallable %field_value_0)"
        ));
    }

    #[test]
    fn struct_destructor_releases_nested_aggregate_fields() {
        let mut backend = LLVMBackend::new();
        let inner = HirDefinitionId::new("model", "Inner", HirDefinitionKind::Struct);
        let outer = HirDefinitionId::new("model", "Outer", HirDefinitionKind::Struct);
        backend.type_definition_ids.insert("model_Inner".into(), inner.clone());
        backend.type_definition_ids.insert("model_Outer".into(), outer.clone());
        backend.llvm_type_names_by_id.insert(inner.clone(), "%fusion.struct.inner".into());
        backend.llvm_type_names_by_id.insert(outer.clone(), "%fusion.struct.outer".into());
        backend.struct_layouts_by_id.insert(
            inner,
            StructDefinition { generic_parameters: Vec::new(), fields: vec![("value".into(), Type::Num)] },
        );
        backend.struct_layouts_by_id.insert(
            outer,
            StructDefinition { generic_parameters: Vec::new(), fields: vec![("child".into(), Type::Struct("Inner".into()))] },
        );

        backend.emit_preamble();
        let destructor = "define void @fusion_drop_struct_Fmodel_Outer(ptr %aggregate)";
        assert!(backend.module.contains(destructor));
        assert!(backend.module.contains("call void @fusion_aggregate_release(ptr %field_value_0)"));
    }

    #[test]
    fn struct_constructor_retains_copied_nested_aggregate_fields() {
        let mut backend = LLVMBackend::new();
        let inner = HirDefinitionId::new("model", "Inner", HirDefinitionKind::Struct);
        let outer = HirDefinitionId::new("model", "Outer", HirDefinitionKind::Struct);
        backend.type_definition_ids.insert("model_Inner".into(), inner.clone());
        backend.type_definition_ids.insert("model_Outer".into(), outer.clone());
        backend.llvm_type_names_by_id.insert(inner.clone(), "%fusion.struct.inner".into());
        backend.llvm_type_names_by_id.insert(outer.clone(), "%fusion.struct.outer".into());
        backend.struct_layouts_by_id.insert(
            inner.clone(),
            StructDefinition { generic_parameters: Vec::new(), fields: vec![("value".into(), Type::Num)] },
        );
        backend.struct_layouts_by_id.insert(
            outer.clone(),
            StructDefinition { generic_parameters: Vec::new(), fields: vec![("child".into(), Type::Struct("Inner".into()))] },
        );
        backend.locals.insert("child".into(), (LlType::Ptr, "%child.slot".into()));
        backend.nominal_types_by_local.insert("child".into(), inner);
        backend.struct_field_definition_ids.insert(
            ("model_Outer".into(), "child".into()),
            HirDefinitionId::scoped("model", ["Outer".into()], "child", HirDefinitionKind::Field),
        );
        backend.struct_field_indices_by_id.insert(
            HirDefinitionId::scoped("model", ["Outer".into()], "child", HirDefinitionKind::Field),
            0,
        );

        let constructor = Expression::StructConstructor {
            name: "model_Outer".into(),
            fields: vec![(
                "child".into(),
                Expression::Identifier {
                    name: "child".into(),
                    span: crate::span::Span::new(1, 6),
                },
            )],
            span: crate::span::Span::new(0, 10),
        };
        let mut ir = String::new();
        backend.emit_expr(&constructor, &mut ir).expect("struct should lower");
        assert!(ir.contains("call void @fusion_aggregate_retain(ptr "));
        assert!(ir.contains("ptr @fusion_drop_struct_Fmodel_Outer"));
    }

    #[test]
    fn closure_environments_register_gc_finalizers() {
    let source = "main:\n    print(42)\n";
    let mut lexer = crate::lexer::Lexer::new(source, crate::lexer::BlockMode::Unknown);
    let tokens = lexer.tokenize().expect("source should lex");
    let mut parser = crate::parser::Parser::new(tokens);
    let program = parser.parse().expect("source should parse");
    let ir = LLVMBackend::new()
        .with_bdwgc(true)
        .emit_program(&program)
        .expect("program should lower");

    assert!(ir.contains("define ptr @fusion_closure_env_alloc(i64 %bytes)"));
    assert!(ir.contains("store atomic i64 1, ptr %allocation release, align 8"));
    assert!(ir.contains("%allocation_bytes = add i64 %bytes, 16"));

    // The environment registers the shared heap finalizer. Its destructor
    // slot is installed after allocation and read when collection occurs.
    assert!(ir.contains(
        "call void @fusion_mem_register_finalizer(ptr %allocation, ptr @fusion_heap_gc_finalizer)"
    ));
    assert!(ir.contains("define void @fusion_heap_gc_finalizer(ptr %base, ptr %client_data)"));
    assert!(ir.contains(
        "%destructor = atomicrmw xchg ptr %destructor_slot, ptr null acq_rel"
    ));
    assert!(ir.contains("call void %destructor(ptr %payload)"));

    assert!(ir.contains("define void @fusion_closure_env_retain(ptr %environment)"));
    assert!(ir.contains("define void @fusion_closure_env_release(ptr %environment)"));
    assert!(ir.contains("define void @fusion_callable_retain(%FusionCallable %callable)"));
    assert!(ir.contains("define void @fusion_callable_release(%FusionCallable %callable)"));

    assert!(ir.contains("define ptr @fusion_aggregate_alloc(i64 %bytes, ptr %destructor)"));
    assert!(ir.contains("define void @fusion_aggregate_retain(ptr %aggregate)"));
    assert!(ir.contains("define void @fusion_aggregate_release(ptr %aggregate)"));

    assert!(ir.contains("call void @fusion_tuple_cleanup()"));
    assert!(ir.contains("call void @fusion_heap_cleanup()"));
}

    #[test]
    fn emitted_module_declares_the_native_callable_pair() {
        let source = "main:\n    print(42)\n";
        let mut lexer = crate::lexer::Lexer::new(source, crate::lexer::BlockMode::Unknown);
        let tokens = lexer.tokenize().expect("source should lex");
        let mut parser = crate::parser::Parser::new(tokens);
        let program = parser.parse().expect("source should parse");
        let ir = LLVMBackend::new().emit_program(&program).expect("program should lower");
        assert!(ir.contains("%FusionCallable = type { ptr, ptr }"));
    }

    #[test]
    fn callable_local_copies_emit_retain_but_fresh_values_are_transferred() {
        let signature = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(crate::hir::HirType::Num),
        };
        let mut backend = LLVMBackend::new();
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        backend
            .callable_signatures_by_local
            .insert("callback".into(), signature);
        let copy = Expression::Identifier {
            name: "callback".into(),
            span: crate::span::Span::new(1, 9),
        };
        let mut output = String::new();
        backend.emit_callable_retain_for_ast_copy(&copy, "%loaded", &mut output);
        assert!(output.contains(
            "call void @fusion_callable_retain(%FusionCallable %loaded)"
        ));

        let fresh = Expression::Closure {
            name: "__lambda_fresh".into(),
            captures: vec![],
            span: crate::span::Span::new(10, 30),
        };
        let mut fresh_output = String::new();
        backend.emit_callable_retain_for_ast_copy(&fresh, "%fresh", &mut fresh_output);
        assert!(!fresh_output.contains("fusion_callable_retain"));
    }

    #[test]
    fn callable_reassignment_and_return_emit_retain_for_copied_values() {
        let signature = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(crate::hir::HirType::Num),
        };
        let mut backend = LLVMBackend::new();
        backend.locals.insert(
            "source".into(),
            (LlType::Callable, "%source.slot".into()),
        );
        backend.locals.insert(
            "destination".into(),
            (LlType::Callable, "%destination.slot".into()),
        );
        backend.callable_signatures_by_local.insert("source".into(), signature.clone());
        backend.callable_signatures_by_local.insert("destination".into(), signature);
        let source = Expression::Identifier {
            name: "source".into(),
            span: crate::span::Span::new(1, 7),
        };
        let assignment = Statement::Assignment {
            target: Expression::Identifier {
                name: "destination".into(),
                span: crate::span::Span::new(10, 21),
            },
            value: source.clone(),
            span: crate::span::Span::new(10, 28),
        };
        let mut assignment_ir = String::new();
        backend
            .emit_statement(&assignment, &mut assignment_ir)
            .expect("callable reassignment should lower");
        assert!(assignment_ir.contains("call void @fusion_callable_retain(%FusionCallable"));
        assert!(assignment_ir.contains("store %FusionCallable"));

        backend.current_ret = LlType::Callable;
        let return_statement = Statement::Return {
            value: Some(source),
            span: crate::span::Span::new(30, 40),
        };
        let mut return_ir = String::new();
        backend
            .emit_statement(&return_statement, &mut return_ir)
            .expect("callable return should lower");
        assert!(return_ir.contains("call void @fusion_callable_retain(%FusionCallable"));
        assert!(return_ir.contains("ret %FusionCallable"));
    }

    #[test]
    fn callable_container_storage_and_nested_closure_capture_emit_retain() {
        let signature = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(crate::hir::HirType::Num),
        };
        let mut backend = LLVMBackend::new();
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        backend.callable_signatures_by_local.insert("callback".into(), signature);
        let copied_callback = Expression::Identifier {
            name: "callback".into(),
            span: crate::span::Span::new(1, 9),
        };
        let tuple = Expression::Tuple {
            elements: vec![copied_callback],
            span: crate::span::Span::new(0, 12),
        };
        let mut tuple_ir = String::new();
        backend
            .emit_expr(&tuple, &mut tuple_ir)
            .expect("tuple storage should lower");
        assert!(tuple_ir.contains("call void @fusion_callable_retain(%FusionCallable"));

        let lifted = crate::module_system::mangle_function("crate", "__lambda_nested");
        backend.functions.insert(
            lifted,
            FunctionSig { params: vec![LlType::I64, LlType::Callable], ret: LlType::I64 },
        );
        let nested = Expression::Closure {
            name: "__lambda_nested".into(),
            captures: vec!["callback".into()],
            span: crate::span::Span::new(20, 50),
        };
        let mut closure_ir = String::new();
        backend
            .emit_expr(&nested, &mut closure_ir)
            .expect("nested closure capture should lower");
        assert!(closure_ir.contains("call void @fusion_callable_retain(%FusionCallable"));
    }

    #[test]
    fn hir_callable_local_copies_emit_retain() {
        let expression = crate::hir::HirExpression::Identifier {
            name: "callback".into(),
            span: Some(crate::span::Span::new(1, 9)),
        };
        let backend = LLVMBackend::new();
        let mut output = String::new();
        backend.emit_callable_retain_for_hir_copy(
            &expression,
            LlType::Callable,
            "%loaded",
            &mut output,
        );
        assert!(output.contains(
            "call void @fusion_callable_retain(%FusionCallable %loaded)"
        ));
    }

    #[test]
    fn hir_aggregate_copies_retain_and_release_on_last_use_and_return() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference,
            HirStatement as S, HirTerminator as T, HirType,
        };
        let aggregate_type = HirType::Nominal(HirDefinitionId::new(
            "ownership", "Node", HirDefinitionKind::Struct,
        ));
        let source = HirLocalId(0);
        let copied = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let copied_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "aggregate_copy".into(), owner: None,
            entry: 0, exit: 1,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: aggregate_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: copied, name: "copied".into(), ty: aggregate_type.clone(), declaration_span: copied_span, parameter: false },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![HirBodyOperation {
                        statement: S::VariableDeclaration {
                            name: "copied".into(), declared_type: None,
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: copied_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: source }],
                        call_references: vec![],
                    }],
                    terminator: T::Goto(1),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1, operations: vec![], terminator: T::Return(None),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![], terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "aggregate_copy", &[aggregate_type], &HirType::Num)
            .expect("nominal aggregate ownership should lower");
        assert!(ir.contains("call void @fusion_aggregate_retain(ptr"));
        assert!(ir.contains("call void @fusion_aggregate_release(ptr"));
        assert!(ir.contains("%hir_aggregate_owned_1"));
        let edge = ir.find("br label %hir_bb_1").expect("goto should be emitted");
        let release = ir.find("call void @fusion_aggregate_release(ptr")
            .expect("last-use edge should release the copied aggregate");
        assert!(release < edge, "aggregate release must precede its dead CFG edge: {ir}");
    }

    #[test]
    fn hir_aggregate_reassignment_and_return_preserve_reference_ownership() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference,
            HirStatement as S, HirTerminator as T, HirType,
        };
        let aggregate_type = HirType::Nominal(HirDefinitionId::new(
            "ownership", "Node", HirDefinitionKind::Struct,
        ));
        let source = HirLocalId(0);
        let target = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let target_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "aggregate_reassign_return".into(), owner: None,
            entry: 0, exit: 0,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: aggregate_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: target, name: "target".into(), ty: aggregate_type.clone(), declaration_span: target_span, parameter: false },
            ],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![
                    HirBodyOperation {
                        statement: S::VariableDeclaration {
                            name: "target".into(), declared_type: None,
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: target_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: source }],
                        call_references: vec![],
                    },
                    HirBodyOperation {
                        statement: S::Assignment {
                            target: E::Identifier { name: "target".into(), span: Some(target_span) },
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: target_span,
                        },
                        expression_types: vec![],
                        local_references: vec![
                            HirLocalReference { path: vec![0], local: target },
                            HirLocalReference { path: vec![1], local: source },
                        ],
                        call_references: vec![],
                    },
                ],
                terminator: T::Return(Some(E::Identifier {
                    name: "target".into(), span: Some(target_span),
                })),
                terminator_expression_types: vec![],
                terminator_local_references: vec![HirLocalReference { path: vec![0], local: target }],
                terminator_call_references: vec![],
            }],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "aggregate_reassign_return", &[aggregate_type.clone()], &aggregate_type)
            .expect("aggregate reassignment and return should lower");
        assert!(ir.matches("call void @fusion_aggregate_retain(ptr").count() >= 3,
            "declaration, reassignment, and returned copy each need a retain: {ir}");
        assert!(ir.matches("call void @fusion_aggregate_release(ptr").count() >= 2,
            "reassignment and function cleanup must release owned references: {ir}");
        assert!(ir.contains("ret ptr"));
    }

    #[test]
    fn hir_aggregate_parameters_remain_borrowed_when_copied_and_returned() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference,
            HirStatement as S, HirTerminator as T, HirType,
        };
        let aggregate_type = HirType::Nominal(HirDefinitionId::new(
            "ownership", "Node", HirDefinitionKind::Struct,
        ));
        let source = HirLocalId(0);
        let copied = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let copied_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "borrowed_aggregate_copy_return".into(), owner: None,
            entry: 0, exit: 0,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: aggregate_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: copied, name: "copied".into(), ty: aggregate_type.clone(), declaration_span: copied_span, parameter: false },
            ],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![HirBodyOperation {
                    statement: S::VariableDeclaration {
                        name: "copied".into(), declared_type: None,
                        value: E::Identifier { name: "source".into(), span: Some(source_span) },
                        span: copied_span,
                    },
                    expression_types: vec![],
                    local_references: vec![HirLocalReference { path: vec![0], local: source }],
                    call_references: vec![],
                }],
                terminator: T::Return(Some(E::Identifier { name: "source".into(), span: Some(source_span) })),
                terminator_expression_types: vec![],
                terminator_local_references: vec![HirLocalReference { path: vec![0], local: source }],
                terminator_call_references: vec![],
            }],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "borrowed_aggregate_copy_return", &[aggregate_type.clone()], &aggregate_type)
            .expect("borrowed aggregate parameter should be copied and returned safely");
        let parameter_flag = "%hir_aggregate_owned_0";
        let parameter_stores: Vec<&str> = ir.lines()
            .filter(|line| line.contains("store i1") && line.contains(parameter_flag))
            .collect();
        assert!(!parameter_stores.is_empty(), "parameter ownership flag should be initialized: {ir}");
        assert!(parameter_stores.iter().all(|line| line.contains("store i1 false")),
            "borrowed aggregate parameter must never become owned: {ir}");
        assert!(ir.contains("call void @fusion_aggregate_retain(ptr"),
            "copy and return of the borrowed parameter must retain references: {ir}");
        assert!(ir.contains("ret ptr"), "aggregate result should be returned: {ir}");
    }

    #[test]
    fn hir_aggregate_branch_keeps_value_alive_on_the_successor_that_uses_it() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference,
            HirStatement as S, HirTerminator as T, HirType, HirTypedExpression,
        };
        let aggregate_type = HirType::Nominal(HirDefinitionId::new(
            "ownership", "Node", HirDefinitionKind::Struct,
        ));
        let source = HirLocalId(0);
        let owned = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let owned_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "aggregate_branch_liveness".into(), owner: None,
            entry: 0, exit: 2,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: aggregate_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: owned, name: "owned".into(), ty: aggregate_type.clone(), declaration_span: owned_span, parameter: false },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![HirBodyOperation {
                        statement: S::VariableDeclaration {
                            name: "owned".into(), declared_type: None,
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: owned_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: source }],
                        call_references: vec![],
                    }],
                    terminator: T::Branch { condition: E::Boolean(true), then_block: 1, else_block: 2 },
                    terminator_expression_types: vec![HirTypedExpression { path: vec![0], ty: HirType::Bool }],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![HirBodyOperation {
                        statement: S::Expression {
                            expression: E::Identifier { name: "owned".into(), span: Some(owned_span) },
                            span: owned_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: owned }],
                        call_references: vec![],
                    }],
                    terminator: T::Return(None),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2, operations: vec![], terminator: T::Return(None),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![], terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "aggregate_branch_liveness", &[aggregate_type], &HirType::Num)
            .expect("aggregate branch liveness should lower");
        let branch = ir.find("br i1 true, label %hir_bb_1, label %hir_bb_2")
            .expect("conditional branch should be emitted");
        // The emitter may generate a guarded release for the borrowed source
        // parameter before the branch. Its ownership flag is initialized false,
        // so that release is a runtime no-op. The owned copy must remain live
        // until the successor that uses it has executed.
        let before_branch = &ir[..branch];
        assert!(!before_branch.contains("load ptr, ptr %hir_local_1"),
            "the owned copy must not be released before its successor use: {ir}");
        let owned_copy_load = ir[branch..]
            .find("load ptr, ptr %hir_local_1")
            .map(|offset| branch + offset)
            .expect("successor should access the owned aggregate copy");
        let then_block_end = ir.find("hir_bb_2:")
            .expect("second successor block should be emitted");
        let then_block = &ir[branch..then_block_end];
        let owned_slot_release_load = then_block
            .rfind("load ptr, ptr %hir_local_1")
            .map(|offset| branch + offset)
            .expect("using successor cleanup should load the owned aggregate slot");
        let successor_release = ir[owned_slot_release_load..]
            .find("call void @fusion_aggregate_release(ptr")
            .map(|offset| owned_slot_release_load + offset)
            .expect("owned aggregate should be released after its successor use");
        assert!(branch < owned_copy_load && owned_copy_load < owned_slot_release_load
                && owned_slot_release_load < successor_release,
            "owned aggregate must remain live through the using successor: {ir}");
        assert!(ir.matches("call void @fusion_aggregate_release(ptr").count() >= 2,
            "each returning branch must contain guarded cleanup for its owned aggregate: {ir}");
    }

    #[test]
    fn hir_array_literal_retains_aggregate_copies_and_registers_release() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference,
            HirStatement as S, HirTerminator as T, HirType,
        };
        let node = HirType::Nominal(HirDefinitionId::new("containers", "Node", HirDefinitionKind::Struct));
        let source = HirLocalId(0);
        let items = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let items_span = crate::span::Span::new(10, 15);
        let body = HirBody {
            module: "containers".into(), name: "wrap".into(), owner: None,
            entry: 0, exit: 0,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: node.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: items, name: "items".into(), ty: HirType::Array(Box::new(node.clone())), declaration_span: items_span, parameter: false },
            ],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![HirBodyOperation {
                    statement: S::VariableDeclaration {
                        name: "items".into(), declared_type: None,
                        value: E::Array(vec![E::Identifier { name: "source".into(), span: Some(source_span) }]),
                        span: items_span,
                    },
                    expression_types: vec![],
                    local_references: vec![HirLocalReference { path: vec![0, 0], local: source }],
                    call_references: vec![],
                }],
                terminator: T::Return(None),
                terminator_expression_types: vec![],
                terminator_local_references: vec![],
                terminator_call_references: vec![],
            }],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "wrap", &[node], &HirType::Num)
            .expect("array of aggregate copies should lower");
        let retain = ir.find("call void @fusion_aggregate_retain(ptr")
            .expect("storing an aggregate copy in an array must retain it");
        let encode = ir.find(" = ptrtoint ptr ").expect("the element pointer should be encoded into the slot");
        assert!(retain < encode, "the array's reference must exist before the element is stored: {ir}");
        assert!(ir.contains("store ptr @_Ffusion_tuple_drop_"),
            "an array owning aggregates needs a destructor: {ir}");
        assert!(backend.module.contains("define void @_Ffusion_tuple_drop_"));
        assert!(backend.module.contains("call void @fusion_aggregate_release(ptr %aggregate_element0)"),
            "the destructor must release each owned aggregate element exactly once");
    }

    #[test]
    fn hir_array_literal_of_strings_has_no_aggregate_ownership() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirExpression as E,
            HirLocalId, HirStatement as S, HirTerminator as T, HirType,
        };
        let items = HirLocalId(0);
        let items_span = crate::span::Span::new(0, 5);
        let body = HirBody {
            module: "containers".into(), name: "words".into(), owner: None,
            entry: 0, exit: 0,
            locals: vec![HirBodyLocal { id: items, name: "items".into(), ty: HirType::Array(Box::new(HirType::String)), declaration_span: items_span, parameter: false }],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![HirBodyOperation {
                    statement: S::VariableDeclaration {
                        name: "items".into(), declared_type: None,
                        value: E::Array(vec![E::String("a".into()), E::String("b".into())]),
                        span: items_span,
                    },
                    expression_types: vec![], local_references: vec![], call_references: vec![],
                }],
                terminator: T::Return(None),
                terminator_expression_types: vec![],
                terminator_local_references: vec![],
                terminator_call_references: vec![],
            }],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "words", &[], &HirType::Num)
            .expect("string array should lower");
        // Strings are plain pointers, not refcounted aggregates, so they must
        // never be retained or released as owned references.
        assert!(!ir.contains("call void @fusion_aggregate_retain(ptr"), "{ir}");
        assert!(!ir.contains("store ptr @_Ffusion_tuple_drop_"), "{ir}");
        assert!(!backend.module.contains("define void @_Ffusion_tuple_drop_"));
    }

    #[test]
    fn hir_foreach_over_aggregates_binds_an_owned_reference() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirDefinitionId, HirDefinitionKind,
            HirExpression as E, HirLocalId, HirLocalReference, HirTerminator as T, HirType,
            HirTypedExpression,
        };
        let node = HirType::Nominal(HirDefinitionId::new("containers", "Node", HirDefinitionKind::Struct));
        let nodes_type = HirType::Array(Box::new(node.clone()));
        let nodes = HirLocalId(0);
        let item = HirLocalId(1);
        let body = HirBody {
            module: "containers".into(), name: "visit".into(), owner: None,
            entry: 0, exit: 2,
            locals: vec![
                HirBodyLocal { id: nodes, name: "nodes".into(), ty: nodes_type.clone(), declaration_span: crate::span::Span::new(0, 1), parameter: true },
                HirBodyLocal { id: item, name: "item".into(), ty: node.clone(), declaration_span: crate::span::Span::new(2, 3), parameter: false },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0, operations: vec![],
                    terminator: T::ForEach {
                        variable: "item".into(), local: item,
                        iterable: E::Identifier { name: "nodes".into(), span: None },
                        body: 1, exit: 2,
                    },
                    terminator_expression_types: vec![HirTypedExpression { path: vec![0], ty: nodes_type.clone() }],
                    terminator_local_references: vec![HirLocalReference { path: vec![0], local: nodes }],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1, operations: vec![],
                    terminator: T::Return(Some(E::Number(1))),
                    terminator_expression_types: vec![], terminator_local_references: vec![], terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2, operations: vec![],
                    terminator: T::Return(Some(E::Number(0))),
                    terminator_expression_types: vec![], terminator_local_references: vec![], terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "visit", &[nodes_type], &HirType::Num)
            .expect("foreach over aggregates should lower");
        let body_start = ir.find("hir_bb_1:").expect("loop body block should be emitted");
        let body_ir = &ir[body_start..];
        let retain = body_ir.find("call void @fusion_aggregate_retain(ptr")
            .expect("the loop variable must take its own reference to the element");
        let release_old = body_ir.find("call void @fusion_aggregate_release(ptr")
            .expect("rebinding must release the previous iteration's reference");
        let owned = body_ir.find("store i1 true, ptr %hir_aggregate_owned_1")
            .expect("the loop variable must be marked owned once it holds a reference");
        assert!(retain < release_old && release_old < owned,
            "retain, then release the old value, then mark owned: {ir}");
    }

    #[test]
    fn hir_match_binding_of_aggregate_takes_its_own_reference() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirCallReference, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference,
            HirMatchTarget, HirPattern as P, HirPatternBinding, HirTerminator as T, HirType,
        };
        let node = HirType::Nominal(HirDefinitionId::new("patterns", "Node", HirDefinitionKind::Struct));
        let input = HirLocalId(0);
        let bound = HirLocalId(1);
        let body = HirBody {
            module: "patterns".into(), name: "bind_node".into(), owner: None,
            entry: 0, exit: 2,
            locals: vec![
                HirBodyLocal { id: input, name: "input".into(), ty: node.clone(), declaration_span: crate::span::Span::new(0, 1), parameter: true },
                HirBodyLocal { id: bound, name: "node".into(), ty: node.clone(), declaration_span: crate::span::Span::new(2, 3), parameter: false },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0, operations: vec![],
                    terminator: T::Match {
                        value: E::Identifier { name: "input".into(), span: None },
                        arms: vec![HirMatchTarget {
                            pattern: P::Identifier("node".into()),
                            bindings: vec![HirPatternBinding { name: "node".into(), local: bound, path: vec![] }],
                            guard: None,
                            guard_expression_types: vec![],
                            guard_local_references: vec![],
                            guard_call_references: Vec::<HirCallReference>::new(),
                            block: 1,
                        }],
                        fallback: 2,
                    },
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![HirLocalReference { path: vec![0], local: input }],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1, operations: vec![],
                    terminator: T::Return(Some(E::Number(1))),
                    terminator_expression_types: vec![], terminator_local_references: vec![], terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2, operations: vec![],
                    terminator: T::Return(Some(E::Number(0))),
                    terminator_expression_types: vec![], terminator_local_references: vec![], terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "bind_node", &[node], &HirType::Num)
            .expect("aggregate match binding should lower");
        let arm = ir.find("hir_match_arm_0_0:").expect("match arm should be emitted");
        let arm_ir = &ir[arm..];
        let retain = arm_ir.find("call void @fusion_aggregate_retain(ptr")
            .expect("the binding must retain the scrutinee it keeps");
        let release_old = arm_ir.find("call void @fusion_aggregate_release(ptr")
            .expect("rebinding must release a previously owned value");
        let owned = arm_ir.find("store i1 true, ptr %hir_aggregate_owned_1")
            .expect("the binding must be marked owned");
        assert!(retain < release_old && release_old < owned,
            "retain, then release the old value, then mark owned: {ir}");
    }

    #[test]
    fn hir_match_guard_failure_releases_binding_and_preserves_fresh_scrutinee() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirCallKind, HirCallReference,
            HirDefinitionId, HirDefinitionKind, HirExpression as E, HirLocalId,
            HirMatchTarget, HirPattern as P, HirPatternBinding, HirResolvedCall,
            HirTerminator as T, HirType,
        };

        let node_id = HirDefinitionId::new("patterns", "Node", HirDefinitionKind::Struct);
        let factory_id = HirDefinitionId::new("patterns", "make_node", HirDefinitionKind::Function);
        let node_type = HirType::Nominal(node_id.clone());
        let bound = HirLocalId(0);
        let body = HirBody {
            module: "patterns".into(),
            name: "guarded_fresh_node".into(),
            owner: None,
            entry: 0,
            exit: 2,
            locals: vec![HirBodyLocal {
                id: bound,
                name: "node".into(),
                ty: node_type.clone(),
                declaration_span: crate::span::Span::new(0, 1),
                parameter: false,
            }],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![],
                    terminator: T::Match {
                        value: E::Call {
                            name: "make_node".into(),
                            arguments: vec![],
                            generic_arguments: vec![],
                            span: crate::span::Span::new(2, 12),
                        },
                        arms: vec![HirMatchTarget {
                            pattern: P::Identifier("node".into()),
                            bindings: vec![HirPatternBinding {
                                name: "node".into(),
                                local: bound,
                                path: vec![],
                            }],
                            guard: Some(E::Boolean(false)),
                            guard_expression_types: vec![],
                            guard_local_references: vec![],
                            guard_call_references: vec![],
                            block: 1,
                        }],
                        fallback: 2,
                    },
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![HirCallReference {
                        path: vec![0],
                        call: HirResolvedCall {
                            module: "patterns".into(),
                            span: crate::span::Span::new(2, 12),
                            kind: HirCallKind::Function,
                            declaration: factory_id.clone(),
                            receiver_type: None,
                            parameter_types: vec![],
                            argument_types: vec![],
                            return_type: Some(node_id),
                            generic_parameters: vec![],
                            explicit_generic_arguments: vec![],
                            is_async: false,
                            receiver_hir_type: None,
                            parameter_hir_types: vec![],
                            argument_hir_types: vec![],
                            return_hir_type: node_type.clone(),
                        },
                    }],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![],
                    terminator: T::Return(Some(E::Number(1))),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2,
                    operations: vec![],
                    terminator: T::Return(Some(E::Number(0))),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
            ],
        };

        let mut backend = LLVMBackend::new();
        backend.function_symbols_by_id.insert(factory_id, "make_node".into());
        backend.functions.insert(
            "make_node".into(),
            FunctionSig { params: vec![], ret: LlType::Ptr },
        );
        let ir = backend
            .emit_hir_body(&body, "guarded_fresh_node", &[], &HirType::Num)
            .expect("fresh aggregate match with a guard should lower");

        let scrutinee = ir
            .lines()
            .find(|line| line.contains(" = call ptr @_Fmake_node("))
            .and_then(|line| line.split(" = ").next())
            .expect("factory call should produce the fresh scrutinee")
            .trim()
            .to_string();
        let retain = ir
            .find(&format!("call void @fusion_aggregate_retain(ptr {})", scrutinee))
            .unwrap_or_else(|| {
    panic!(
        "the arm binding must retain its own reference for scrutinee {}:\n{}",
        scrutinee, ir
    )
});
        let guard_fail = ir
            .find("hir_match_guard_fail_0_0:")
            .expect("guard failure cleanup block should be emitted");
        let guard_fail_end = ir[guard_fail..]
            .find("hir_match_guard_pass_0_0:")
            .map(|offset| guard_fail + offset)
            .expect("guard pass block should follow guard failure cleanup");
        let failed_arm = &ir[guard_fail..guard_fail_end];
        assert!(
            failed_arm.contains("load ptr, ptr %hir_local_0")
                && failed_arm.contains("call void @fusion_aggregate_release(ptr"),
            "a failed guard must release the arm binding's retained reference: {ir}"
        );
        let guard_pass = &ir[guard_fail_end..];
        let fallback = ir
            .find("hir_match_fallback_0:")
            .expect("fallback block should be emitted");
        assert!(
            guard_pass[..fallback - guard_fail_end]
                .contains(&format!("call void @fusion_aggregate_release(ptr {})", scrutinee)),
            "a successful arm must release the original fresh scrutinee after binding retention: {ir}"
        );
        assert!(
            ir[fallback..].contains(&format!("call void @fusion_aggregate_release(ptr {})", scrutinee)),
            "if every arm fails, fallback must release the original fresh scrutinee: {ir}"
        );
        assert!(retain < guard_fail, "binding retention must happen before guard evaluation: {ir}");
    }

    #[test]
    fn hir_aggregate_self_assignment_retains_before_releasing_previous_value() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference,
            HirStatement as S, HirTerminator as T, HirType,
        };
        let aggregate_type = HirType::Nominal(HirDefinitionId::new(
            "ownership", "Node", HirDefinitionKind::Struct,
        ));
        let source = HirLocalId(0);
        let owned = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let owned_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "aggregate_self_assignment".into(), owner: None,
            entry: 0, exit: 0,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: aggregate_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: owned, name: "owned".into(), ty: aggregate_type.clone(), declaration_span: owned_span, parameter: false },
            ],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![
                    HirBodyOperation {
                        statement: S::VariableDeclaration {
                            name: "owned".into(), declared_type: None,
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: owned_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: source }],
                        call_references: vec![],
                    },
                    HirBodyOperation {
                        statement: S::Assignment {
                            target: E::Identifier { name: "owned".into(), span: Some(owned_span) },
                            value: E::Identifier { name: "owned".into(), span: Some(owned_span) },
                            span: owned_span,
                        },
                        expression_types: vec![],
                        local_references: vec![
                            HirLocalReference { path: vec![0], local: owned },
                            HirLocalReference { path: vec![1], local: owned },
                        ],
                        call_references: vec![],
                    },
                ],
                terminator: T::Return(None),
                terminator_expression_types: vec![],
                terminator_local_references: vec![],
                terminator_call_references: vec![],
            }],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "aggregate_self_assignment", &[aggregate_type], &HirType::Num)
            .expect("aggregate self-assignment should lower");
        let retain_positions: Vec<usize> = ir.match_indices("call void @fusion_aggregate_retain(ptr")
            .map(|(position, _)| position)
            .collect();
        let release = ir.find("call void @fusion_aggregate_release(ptr")
            .expect("self-assignment must release the previous owned reference");
        assert!(retain_positions.len() >= 2,
            "declaration and self-assignment must each retain their copied value: {ir}");
        assert!(retain_positions[1] < release,
            "the self-assignment retain must precede release of the old slot value: {ir}");
    }

    #[test]
    fn hir_callable_locals_are_released_on_goto_when_successors_do_not_use_them() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirExpression as E,
            HirLocalId, HirLocalReference, HirStatement as S, HirTerminator as T, HirType,
        };
        let callback_type = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let source = HirLocalId(0);
        let owned = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let owned_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "release_at_goto".into(), owner: None,
            entry: 0, exit: 1,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: callback_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: owned, name: "owned".into(), ty: callback_type.clone(), declaration_span: owned_span, parameter: false },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![HirBodyOperation {
                        statement: S::VariableDeclaration {
                            name: "owned".into(), declared_type: None,
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: owned_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: source }],
                        call_references: vec![],
                    }],
                    terminator: T::Goto(1),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1, operations: vec![], terminator: T::Return(None),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![], terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "release_at_goto", &[callback_type], &HirType::Num)
            .expect("CFG-edge callable cleanup should lower");
        let edge = ir.find("br label %hir_bb_1").expect("goto edge should be emitted");
        let release = ir.find("call void @fusion_callable_release(%FusionCallable")
            .expect("dead callable should be released before leaving its block");
        assert!(release < edge, "release must precede the goto edge: {ir}");
    }

    #[test]
    fn hir_callable_locals_are_released_on_break_and_continue_edges() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirExpression as E,
            HirLocalId, HirLocalReference, HirStatement as S, HirTerminator as T, HirType,
        };
        let callback_type = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let source_span = crate::span::Span::new(1, 7);
        let owned_span = crate::span::Span::new(10, 18);
        for (symbol, terminator) in [
            ("release_on_break", T::Break(Some(1))),
            ("release_on_continue", T::Continue(Some(1))),
        ] {
            let source = HirLocalId(0);
            let owned = HirLocalId(1);
            let body = HirBody {
                module: "ownership".into(), name: symbol.into(), owner: None,
                entry: 0, exit: 1,
                locals: vec![
                    HirBodyLocal { id: source, name: "source".into(), ty: callback_type.clone(), declaration_span: source_span, parameter: true },
                    HirBodyLocal { id: owned, name: "owned".into(), ty: callback_type.clone(), declaration_span: owned_span, parameter: false },
                ],
                blocks: vec![
                    HirBasicBlock {
                        id: 0,
                        operations: vec![HirBodyOperation {
                            statement: S::VariableDeclaration {
                                name: "owned".into(), declared_type: None,
                                value: E::Identifier { name: "source".into(), span: Some(source_span) },
                                span: owned_span,
                            },
                            expression_types: vec![],
                            local_references: vec![HirLocalReference { path: vec![0], local: source }],
                            call_references: vec![],
                        }],
                        terminator,
                        terminator_expression_types: vec![],
                        terminator_local_references: vec![],
                        terminator_call_references: vec![],
                    },
                    HirBasicBlock {
                        id: 1, operations: vec![], terminator: T::Return(None),
                        terminator_expression_types: vec![],
                        terminator_local_references: vec![], terminator_call_references: vec![],
                    },
                ],
            };
            let mut backend = LLVMBackend::new();
            let ir = backend.emit_hir_body(&body, symbol, &[callback_type.clone()], &HirType::Num)
                .expect("loop-control callable cleanup should lower");
            let edge = ir.find("br label %hir_bb_1").expect("loop-control edge should be emitted");
            let release = ir.find("call void @fusion_callable_release(%FusionCallable")
                .expect("dead callable should be released before loop-control edge");
            assert!(release < edge, "release must precede {symbol} edge: {ir}");
        }
    }

    #[test]
    fn hir_callable_locals_remain_owned_when_a_successor_uses_them() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirExpression as E,
            HirLocalId, HirLocalReference, HirStatement as S, HirTerminator as T, HirType,
        };
        let callback_type = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let source = HirLocalId(0);
        let owned = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let owned_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "keep_for_successor".into(), owner: None,
            entry: 0, exit: 1,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: callback_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: owned, name: "owned".into(), ty: callback_type.clone(), declaration_span: owned_span, parameter: false },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![HirBodyOperation {
                        statement: S::VariableDeclaration {
                            name: "owned".into(), declared_type: None,
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: owned_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: source }],
                        call_references: vec![],
                    }],
                    terminator: T::Goto(1),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![HirBodyOperation {
                        statement: S::Expression { expression: E::Identifier { name: "owned".into(), span: Some(owned_span) }, span: owned_span },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: owned }],
                        call_references: vec![],
                    }],
                    terminator: T::Return(None),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![], terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "keep_for_successor", &[callback_type], &HirType::Num)
            .expect("successor callable use should lower");
        let edge = ir.find("br label %hir_bb_1").expect("goto edge should be emitted");
        let successor = ir.find("hir_bb_1:").expect("successor block should be emitted");
        let owned_flag_load = "load i1, ptr %hir_callable_owned_1";
        // The declaration itself loads this flag to release a previous value
        // before overwriting the slot. That is not the predecessor-edge cleanup,
        // which only starts once the new value has been marked owned.
        let ownership_store = ir
            .find("store i1 true, ptr %hir_callable_owned_1")
            .expect("the declaration should mark the new callable local as owned");
        assert!(ownership_store < edge, "ownership must be established before the goto edge: {ir}");
        assert!(!ir[ownership_store..edge].contains(owned_flag_load),
            "the callable local used by the successor must not be released on the predecessor edge: {ir}");
        assert!(ir[successor..].contains(owned_flag_load),
            "the callable local should be considered for release after its successor's final use: {ir}");
    }

    #[test]
    fn hir_callable_parameters_are_borrowed_and_never_marked_owned() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirExpression as E,
            HirLocalId, HirLocalReference, HirStatement as S, HirTerminator as T, HirType,
        };
        let callback_type = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let source = HirLocalId(0);
        let owned = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let owned_span = crate::span::Span::new(10, 18);
        let body = HirBody {
            module: "ownership".into(), name: "keep_for_successor".into(), owner: None,
            entry: 0, exit: 1,
            locals: vec![
                HirBodyLocal { id: source, name: "source".into(), ty: callback_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: owned, name: "owned".into(), ty: callback_type.clone(), declaration_span: owned_span, parameter: false },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![HirBodyOperation {
                        statement: S::VariableDeclaration {
                            name: "owned".into(), declared_type: None,
                            value: E::Identifier { name: "source".into(), span: Some(source_span) },
                            span: owned_span,
                        },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: source }],
                        call_references: vec![],
                    }],
                    terminator: T::Goto(1),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![HirBodyOperation {
                        statement: S::Expression { expression: E::Identifier { name: "owned".into(), span: Some(owned_span) }, span: owned_span },
                        expression_types: vec![],
                        local_references: vec![HirLocalReference { path: vec![0], local: owned }],
                        call_references: vec![],
                    }],
                    terminator: T::Return(None),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![], terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "keep_for_successor", &[callback_type], &HirType::Num)
            .expect("parameter callable use should lower");
        // `source` is HIR local 0 and a parameter: the caller keeps ownership of
        // it, so the callee must never set its ownership flag. The release-if-owned
        // cleanup emitted for it is then a runtime no-op and cannot free the
        // caller's value.
        let parameter_flag = "%hir_callable_owned_0";
        let flag_stores: Vec<&str> = ir
            .lines()
            .filter(|line| line.contains("store i1") && line.contains(parameter_flag))
            .collect();
        assert!(!flag_stores.is_empty(), "the parameter's ownership flag should be initialised: {ir}");
        assert!(
            flag_stores.iter().all(|line| line.contains("store i1 false")),
            "a borrowed callable parameter must never be marked owned: {ir}"
        );
        // The value the callee creates from it (`owned`, local 1) is retained and
        // does become owned, which confirms the check above is not vacuous.
        assert!(ir.contains("call void @fusion_callable_retain(%FusionCallable"));
        assert!(ir.contains("store i1 true, ptr %hir_callable_owned_1"), "{ir}");
    }

    #[test]
    fn hir_callable_reassignment_releases_old_owned_value_and_return_cleans_locals() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirExpression as E,
            HirLocalId, HirLocalReference, HirStatement as S, HirTerminator as T, HirType,
        };
        let callback_type = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let source_id = HirLocalId(0);
        let destination_id = HirLocalId(1);
        let span = crate::span::Span::new(1, 8);
        let body = HirBody {
            module: "ownership".into(),
            name: "replace_callback".into(),
            owner: None,
            entry: 0,
            exit: 0,
            locals: vec![
                HirBodyLocal { id: source_id, name: "source".into(), ty: callback_type.clone(), declaration_span: span, parameter: true },
                HirBodyLocal { id: destination_id, name: "destination".into(), ty: callback_type.clone(), declaration_span: crate::span::Span::new(10, 21), parameter: false },
            ],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![HirBodyOperation {
                    statement: S::Assignment {
                        target: E::Identifier { name: "destination".into(), span: Some(span) },
                        value: E::Identifier { name: "source".into(), span: Some(span) },
                        span,
                    },
                    expression_types: vec![],
                    local_references: vec![
                        HirLocalReference { path: vec![0], local: destination_id },
                        HirLocalReference { path: vec![1], local: source_id },
                    ],
                    call_references: vec![],
                }],
                terminator: T::Return(None),
                terminator_expression_types: vec![],
                terminator_local_references: vec![],
                terminator_call_references: vec![],
            }],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "replace_callback", &[callback_type], &HirType::Num)
            .expect("callable reassignment and function-scope cleanup should lower");
        assert!(ir.contains("call void @fusion_callable_retain(%FusionCallable"));
        assert!(ir.contains("call void @fusion_callable_release(%FusionCallable"));
        assert!(ir.contains("store i1 true, ptr %hir_callable_owned_1"));
        assert!(ir.contains("store i1 false, ptr %hir_callable_owned_1"));
    }

    #[test]
    fn hir_return_of_owned_callable_retains_result_then_releases_local() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirBodyOperation, HirExpression as E,
            HirLocalId, HirLocalReference, HirStatement as S, HirTerminator as T, HirType,
        };
        let callback_type = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let source_id = HirLocalId(0);
        let owned_id = HirLocalId(1);
        let source_span = crate::span::Span::new(1, 7);
        let owned_span = crate::span::Span::new(10, 20);
        let body = HirBody {
            module: "ownership".into(), name: "return_callback".into(), owner: None,
            entry: 0, exit: 0,
            locals: vec![
                HirBodyLocal { id: source_id, name: "source".into(), ty: callback_type.clone(), declaration_span: source_span, parameter: true },
                HirBodyLocal { id: owned_id, name: "owned".into(), ty: callback_type.clone(), declaration_span: owned_span, parameter: false },
            ],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![HirBodyOperation {
                    statement: S::VariableDeclaration {
                        name: "owned".into(), declared_type: None,
                        value: E::Identifier { name: "source".into(), span: Some(source_span) },
                        span: owned_span,
                    },
                    expression_types: vec![],
                    local_references: vec![HirLocalReference { path: vec![0], local: source_id }],
                    call_references: vec![],
                }],
                terminator: T::Return(Some(E::Identifier { name: "owned".into(), span: Some(owned_span) })),
                terminator_expression_types: vec![],
                terminator_local_references: vec![HirLocalReference { path: vec![0], local: owned_id }],
                terminator_call_references: vec![],
            }],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend.emit_hir_body(&body, "return_callback", &[callback_type.clone()], &callback_type)
            .expect("owned callable return should lower");
        let return_retain = ir.rfind("call void @fusion_callable_retain(%FusionCallable").expect("return should retain");
        let local_release = ir.rfind("call void @fusion_callable_release(%FusionCallable").expect("scope exit should release local");
        let return_instruction = ir.rfind("ret %FusionCallable").expect("callable should be returned");
        assert!(return_retain < local_release && local_release < return_instruction);
    }

    #[test]
    fn callable_tuple_storage_registers_cleanup_for_boxed_callable_pairs() {
        let mut backend = LLVMBackend::new();
        backend.locals.insert("callback".into(), (LlType::Callable, "%callback.slot".into()));
        backend.callable_signatures_by_local.insert("callback".into(), crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(crate::hir::HirType::Num),
        });
        let tuple = Expression::Tuple {
            elements: vec![Expression::Identifier { name: "callback".into(), span: crate::span::Span::new(1, 9) }],
            span: crate::span::Span::new(0, 10),
        };
        let mut body = String::new();
        backend.emit_expr(&tuple, &mut body).expect("callable tuple should lower");
        assert!(backend.module.contains("define void @_Ffusion_tuple_drop_"));
        assert!(backend.module.contains("call void @fusion_callable_release(%FusionCallable %callable0)"));
        assert!(body.contains("store ptr @_Ffusion_tuple_drop_"));
    }

    #[test]
    fn aggregate_release_uses_single_claim_destructor_finalization() {
    let source = "main:\n    print(1)\n";
    let mut lexer = crate::lexer::Lexer::new(source, crate::lexer::BlockMode::Unknown);
    let tokens = lexer.tokenize().expect("source should lex");
    let mut parser = crate::parser::Parser::new(tokens);
    let program = parser.parse().expect("source should parse");
    let ir = LLVMBackend::new()
        .with_bdwgc(true)
        .emit_program(&program)
        .expect("program should lower");

    // The finalizer atomically claims the destructor slot. Only the
    // invocation that receives a non-null destructor can execute it.
    assert!(ir.contains("define void @fusion_heap_gc_finalizer(ptr %base, ptr %client_data)"));
    assert!(ir.contains(
        "%destructor = atomicrmw xchg ptr %destructor_slot, ptr null acq_rel"
    ));
    assert!(ir.contains("%has_destructor = icmp ne ptr %destructor, null"));
    assert!(ir.contains("br i1 %has_destructor, label %run_destructor, label %exit"));
    assert!(ir.contains("call void %destructor(ptr %payload)"));
}

    #[test]
    fn native_closure_environment_destructor_releases_captured_callable_pairs() {
        let mut backend = LLVMBackend::new();
        backend.current_module = Some("app".into());
        let lifted = crate::module_system::mangle_function("app", "__lambda_with_callable");
        backend.functions.insert(
            lifted,
            FunctionSig { params: vec![LlType::I64, LlType::Callable], ret: LlType::I64 },
        );
        backend.locals.insert("callback".into(), (LlType::Callable, "%callback.slot".into()));
        let closure = Expression::Closure {
            name: "__lambda_with_callable".into(),
            captures: vec!["callback".into()],
            span: crate::span::Span::new(1, 30),
        };
        let mut body = String::new();
        backend.emit_expr(&closure, &mut body).expect("closure should lower");
        let ir = format!("{}{}", backend.module, body);
        assert!(ir.lines().any(|line| line.starts_with("define void @") && line.contains("_drop(ptr %env)")));
        assert!(ir.contains("call void @fusion_callable_release(%FusionCallable %drop_callable0)"));
        assert!(body.contains("store ptr @") && body.contains("_drop"));
    }

    #[test]
    fn native_closure_value_builds_heap_environment_and_capture_adapter() {
        let mut backend = LLVMBackend::new();
        backend.current_module = Some("app".into());
        let lifted = crate::module_system::mangle_function("app", "__lambda_0");
        backend.functions.insert(
            lifted.clone(),
            FunctionSig {
                params: vec![LlType::I64, LlType::I64],
                ret: LlType::I64,
            },
        );
        backend
            .locals
            .insert("factor".into(), (LlType::I64, "%factor.slot".into()));
        let expression = Expression::Closure {
            name: "__lambda_0".into(),
            captures: vec!["factor".into()],
            span: crate::span::Span::new(10, 50),
        };
        let mut body = String::new();
        let value = backend
            .emit_expr(&expression, &mut body)
            .expect("native closure should lower");

        assert!(body.contains("call ptr @fusion_closure_env_alloc(i64 8)"));
        assert!(body.contains("load i64, ptr %factor.slot"));
        assert!(body.contains("store i64"));
        assert!(body.contains("insertvalue %FusionCallable"));
        assert!(body.contains("ptr %t"));
        assert!(backend.module.contains("define i64 @"));
        assert!(backend.module.contains("(ptr %env, i64 %arg0)"));
        assert!(backend.module.contains("load i64, ptr %capture_slot0"));
        assert!(backend.module.contains(&format!("@{}(", sanitize_symbol(&lifted))));
        assert!(value.starts_with("%t"));
    }

    #[test]
    fn native_closure_supports_bool_float_and_pointer_captures_with_aligned_environment() {
        let mut backend = LLVMBackend::new();
        backend.current_module = Some("app".into());
        let lifted = crate::module_system::mangle_function("app", "__lambda_typed");
        backend.functions.insert(
            lifted.clone(),
            FunctionSig {
                params: vec![LlType::I64, LlType::I64, LlType::I64, LlType::I64],
                ret: LlType::I64,
            },
        );
        backend.locals.insert("flag".into(), (LlType::I1, "%flag.slot".into()));
        backend.locals.insert("ratio".into(), (LlType::F64, "%ratio.slot".into()));
        backend.locals.insert("label".into(), (LlType::Ptr, "%label.slot".into()));
        let expression = Expression::Closure {
            name: "__lambda_typed".into(),
            captures: vec!["flag".into(), "ratio".into(), "label".into()],
            span: crate::span::Span::new(100, 160),
        };
        let mut body = String::new();
        backend.emit_expr(&expression, &mut body).expect("typed captures should lower");

        assert!(body.contains("call ptr @fusion_closure_env_alloc(i64 24)"));
        assert!(body.contains("load i1, ptr %flag.slot"));
        assert!(body.contains("load double, ptr %ratio.slot"));
        assert!(body.contains("load ptr, ptr %label.slot"));
        assert!(body.contains("getelementptr inbounds i8"));
        assert!(body.contains("store i1"));
        assert!(body.contains("store double"));
        assert!(body.contains("store ptr"));
        let specialized = backend.functions.get(&lifted).unwrap();
        assert_eq!(specialized.params, vec![LlType::I64, LlType::I1, LlType::F64, LlType::Ptr]);
        assert!(backend.module.contains("load i1, ptr %capture_slot0, align 1"));
        assert!(backend.module.contains("load double, ptr %capture_slot1, align 8"));
        assert!(backend.module.contains("load ptr, ptr %capture_slot2, align 8"));
    }

    #[test]
    fn native_closure_supports_callable_pairs_and_pointer_backed_aggregate_captures() {
        let mut backend = LLVMBackend::new();
        backend.current_module = Some("app".into());
        let lifted = crate::module_system::mangle_function("app", "__lambda_pair_and_tuple");
        backend.functions.insert(
            lifted.clone(),
            FunctionSig {
                params: vec![LlType::I64, LlType::I64, LlType::I64, LlType::I64],
                ret: LlType::I64,
            },
        );
        backend.locals.insert("flag".into(), (LlType::I1, "%flag.slot".into()));
        backend.locals.insert("callback".into(), (LlType::Callable, "%callback.slot".into()));
        // Tuples, arrays, structs, and enums currently use pointer-backed
        // native storage, so their captured value is an opaque pointer handle.
        backend.locals.insert("tuple_value".into(), (LlType::Ptr, "%tuple.slot".into()));
        let expression = Expression::Closure {
            name: "__lambda_pair_and_tuple".into(),
            captures: vec!["flag".into(), "callback".into(), "tuple_value".into()],
            span: crate::span::Span::new(170, 230),
        };
        let mut body = String::new();
        backend.emit_expr(&expression, &mut body)
            .expect("callable and pointer-backed aggregate captures should lower");

        // Layout: bool at 0, callable pair at 8..24, aggregate handle at 24.
        assert!(body.contains("call ptr @fusion_closure_env_alloc(i64 32)"));
        assert!(body.contains("load i1, ptr %flag.slot"));
        assert!(body.contains("load %FusionCallable, ptr %callback.slot"));
        assert!(body.contains("call void @fusion_callable_retain(%FusionCallable %t"));
        assert!(body.contains("load ptr, ptr %tuple.slot"));
        assert!(body.contains("store %FusionCallable"));
        assert!(body.contains("store ptr"));
        assert!(backend.module.contains("getelementptr inbounds i8, ptr %env, i64 8"));
        assert!(backend.module.contains("load %FusionCallable, ptr %capture_slot1, align 8"));
        assert!(backend.module.contains("load ptr, ptr %capture_slot2, align 8"));
        assert_eq!(
            backend.functions.get(&lifted).unwrap().params,
            vec![LlType::I64, LlType::I1, LlType::Callable, LlType::Ptr]
        );
    }

    #[test]
    fn resolved_function_value_builds_hidden_environment_adapter_and_null_pair() {
        let identity = HirDefinitionId::new("math", "add", HirDefinitionKind::Function);
        let reference = crate::hir::HirResolvedFunctionReference {
            module: "app".into(),
            span: crate::span::Span::new(12, 15),
            declaration: identity.clone(),
            generic_parameters: vec![],
            signature: crate::hir::HirType::Function {
                parameters: vec![crate::hir::HirType::Num, crate::hir::HirType::Num],
                return_type: Box::new(crate::hir::HirType::Num),
            },
            is_async: false,
        };
        let target = hir_function_backend_symbol(&identity);
        let adapter = crate::module_system::mangle_function(
            "app",
            "__callable_adapter_math_add",
        );
        let mut backend = LLVMBackend::new();
        backend.register_hir_function_symbol(identity, target.clone());
        backend.functions.insert(
            target.clone(),
            FunctionSig { params: vec![LlType::I64, LlType::I64], ret: LlType::I64 },
        );
        let mut body = String::new();
        let value = backend.emit_native_callable_value(&reference, &mut body).unwrap();

        assert!(backend.module.contains(&format!(
            "define i64 @{}(ptr %env, i64 %arg0, i64 %arg1)",
            sanitize_symbol(&adapter)
        )));
        assert!(backend.module.contains(&format!(
            "call i64 @{}(i64 %arg0, i64 %arg1)",
            sanitize_symbol(&target)
        )));
        assert!(body.contains(&format!(
            "insertvalue %FusionCallable zeroinitializer, ptr @{}, 0",
            sanitize_symbol(&adapter)
        )));
        assert!(body.contains("insertvalue %FusionCallable %t0, ptr null, 1"));
        assert!(body.contains(&format!("{} = insertvalue %FusionCallable", value)));
    }

    #[test]
    fn indirect_call_loads_callable_pair_and_passes_hidden_environment() {
        let mut backend = LLVMBackend::new();
        backend.locals.insert("callback".into(), (LlType::Callable, "%callback.slot".into()));
        backend.callable_signatures_by_local.insert(
            "callback".into(),
            crate::hir::HirType::Function {
                parameters: vec![crate::hir::HirType::Num],
                return_type: Box::new(crate::hir::HirType::Num),
            },
        );
        let expression = Expression::Call {
            name: "callback".into(),
            arguments: vec![Expression::Number {
                value: 7,
                span: crate::span::Span::new(20, 21),
            }],
            generic_arguments: vec![],
            span: crate::span::Span::new(11, 23),
        };
        let mut body = String::new();
        let result = backend.emit_expr(&expression, &mut body).expect("indirect call should lower");

        assert!(body.contains("load %FusionCallable, ptr %callback.slot"));
        assert!(body.contains("extractvalue %FusionCallable"));
        assert!(body.contains("call i64 %t"));
        assert!(body.contains("ptr %t"));
        assert!(body.contains("i64 7"));
        assert!(body.contains(&format!("{} = call i64", result)));
    }

    #[test]
    fn callable_parameter_signature_enables_indirect_invocation() {
        use crate::hir::{HirBody, HirBodyLocal, HirLocalId, HirType};

        let signature = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let body = HirBody {
            module: "app".into(),
            name: "apply".into(),
            owner: None,
            entry: 0,
            exit: 1,
            locals: vec![HirBodyLocal {
                id: HirLocalId(0),
                name: "callback".into(),
                ty: signature.clone(),
                declaration_span: crate::span::Span::new(8, 16),
                parameter: true,
            }],
            blocks: vec![],
        };

        let mut backend = LLVMBackend::new();
        backend.remember_callable_parameter_signatures(&body);
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        let expression = Expression::Call {
            name: "callback".into(),
            arguments: vec![Expression::Number {
                value: 9,
                span: crate::span::Span::new(20, 21),
            }],
            generic_arguments: vec![],
            span: crate::span::Span::new(11, 23),
        };
        let mut output = String::new();
        backend
            .emit_expr(&expression, &mut output)
            .expect("callable parameter should lower as an indirect call");

        assert_eq!(backend.callable_signatures_by_local.get("callback"), Some(&signature));
        assert!(output.contains("load %FusionCallable, ptr %callback.slot"));
        assert!(output.contains("call i64 %t"));
        assert!(output.contains("ptr %t"));
        assert!(output.contains("i64 9"));
    }

    #[test]
    fn indirect_call_can_return_callable_and_preserve_its_signature() {
        let inner_signature = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(crate::hir::HirType::Num),
        };
        let outer_signature = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(inner_signature.clone()),
        };
        let mut backend = LLVMBackend::new();
        backend.locals.insert(
            "factory".into(),
            (LlType::Callable, "%factory.slot".into()),
        );
        backend.callable_signatures_by_local
            .insert("factory".into(), outer_signature);

        let call = Expression::Call {
            name: "factory".into(),
            arguments: vec![Expression::Number {
                value: 5,
                span: crate::span::Span::new(20, 21),
            }],
            generic_arguments: vec![],
            span: crate::span::Span::new(10, 22),
        };
        let mut output = String::new();
        let returned = backend
            .emit_expr(&call, &mut output)
            .expect("callable-returning indirect call should lower");

        assert!(output.contains("load %FusionCallable, ptr %factory.slot"));
        assert!(output.contains("call %FusionCallable %t"));
        assert!(output.contains("ptr %t"));
        assert!(output.contains(&format!("{} = call %FusionCallable", returned)));

        backend.remember_callable_signature_for_local("next", &call);
        assert_eq!(
            backend.callable_signatures_by_local.get("next"),
            Some(&inner_signature),
            "the returned callable must retain its nested signature",
        );
    }

    #[test]
    fn direct_callsite_metadata_preserves_callable_return_signature() {
        let signature = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::String],
            return_type: Box::new(crate::hir::HirType::Bool),
        };
        let span = crate::span::Span::new(30, 42);
        let mut backend = LLVMBackend::new();
        backend.current_module = Some("app".into());
        backend.callable_return_signatures_by_callsite.insert(
            ("app".into(), span.start, span.end),
            signature.clone(),
        );
        let call = Expression::Call {
            name: "make_predicate".into(),
            arguments: vec![],
            generic_arguments: vec![],
            span,
        };
        backend.remember_callable_signature_for_local("predicate", &call);
        assert_eq!(
            backend.callable_signatures_by_local.get("predicate"),
            Some(&signature),
        );
        assert_eq!(backend.expr_type(&call), LlType::Callable);
    }

    #[test]
    fn callable_assignment_refreshes_signature_from_resolved_function_reference() {
        use crate::hir::{HirDefinitionId, HirDefinitionKind, HirType};

        let identity = HirDefinitionId::new("math", "scale", HirDefinitionKind::Function);
        let signature = HirType::Function {
            parameters: vec![HirType::Num, HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let reference_span = crate::span::Span::new(30, 35);
        let reference = crate::hir::HirResolvedFunctionReference {
            module: "app".into(),
            span: reference_span,
            declaration: identity.clone(),
            generic_parameters: vec![],
            signature: signature.clone(),
            is_async: false,
        };
        let target = hir_function_backend_symbol(&identity);
        let mut backend = LLVMBackend::new();
        backend.current_module = Some("app".into());
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        backend.register_hir_function_symbol(identity, target.clone());
        backend.functions.insert(
            target,
            FunctionSig { params: vec![LlType::I64, LlType::I64], ret: LlType::I64 },
        );
        backend.function_value_references.insert(
            ("app".into(), reference_span.start, reference_span.end),
            reference,
        );
        backend.callable_signatures_by_local.insert(
            "callback".into(),
            HirType::Function {
                parameters: vec![HirType::String],
                return_type: Box::new(HirType::Bool),
            },
        );

        let statement = Statement::Assignment {
            target: Expression::Identifier {
                name: "callback".into(),
                span: crate::span::Span::new(10, 18),
            },
            value: Expression::Identifier {
                name: "scale".into(),
                span: reference_span,
            },
            span: crate::span::Span::new(10, 35),
        };
        let mut output = String::new();
        backend.emit_statement(&statement, &mut output).unwrap();

        assert_eq!(backend.callable_signatures_by_local.get("callback"), Some(&signature));
        assert!(output.contains("store %FusionCallable"));
    }

    #[test]
    fn inferred_callable_assignment_records_signature_for_indirect_call() {
        use crate::hir::{HirDefinitionId, HirDefinitionKind, HirType};

        let identity = HirDefinitionId::new("math", "negate", HirDefinitionKind::Function);
        let signature = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let reference_span = crate::span::Span::new(20, 26);
        let reference = crate::hir::HirResolvedFunctionReference {
            module: "app".into(),
            span: reference_span,
            declaration: identity.clone(),
            generic_parameters: vec![],
            signature: signature.clone(),
            is_async: false,
        };
        let target = hir_function_backend_symbol(&identity);
        let mut backend = LLVMBackend::new();
        backend.current_module = Some("app".into());
        backend.register_hir_function_symbol(identity, target.clone());
        backend.functions.insert(
            target,
            FunctionSig { params: vec![LlType::I64], ret: LlType::I64 },
        );
        backend.function_value_references.insert(
            ("app".into(), reference_span.start, reference_span.end),
            reference,
        );

        let statement = Statement::Assignment {
            target: Expression::Identifier {
                name: "callback".into(),
                span: crate::span::Span::new(1, 9),
            },
            value: Expression::Identifier {
                name: "negate".into(),
                span: reference_span,
            },
            span: crate::span::Span::new(1, 26),
        };
        let mut output = String::new();
        backend.emit_statement(&statement, &mut output).unwrap();

        assert_eq!(backend.locals.get("callback").map(|entry| entry.0), Some(LlType::Callable));
        assert_eq!(backend.callable_signatures_by_local.get("callback"), Some(&signature));

        let call = Expression::Call {
            name: "callback".into(),
            arguments: vec![Expression::Number {
                value: 4,
                span: crate::span::Span::new(40, 41),
            }],
            generic_arguments: vec![],
            span: crate::span::Span::new(30, 42),
        };
        let mut call_output = String::new();
        backend.emit_expr(&call, &mut call_output).unwrap();
        assert!(call_output.contains("call i64 %t"));
    }

    #[test]
    fn tuple_storage_boxes_callable_pairs_and_indexing_restores_them() {
        use crate::hir::HirType;

        let signature = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        let mut backend = LLVMBackend::new();
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        backend
            .callable_signatures_by_local
            .insert("callback".into(), signature.clone());

        let tuple = Expression::Tuple {
            elements: vec![
                Expression::Identifier {
                    name: "callback".into(),
                    span: crate::span::Span::new(1, 9),
                },
                Expression::Number {
                    value: 42,
                    span: crate::span::Span::new(11, 13),
                },
            ],
            span: crate::span::Span::new(0, 14),
        };
        let bind_tuple = Statement::Assignment {
            target: Expression::Identifier {
                name: "pair".into(),
                span: crate::span::Span::new(20, 24),
            },
            value: tuple,
            span: crate::span::Span::new(20, 38),
        };
        let mut output = String::new();
        backend
            .emit_statement(&bind_tuple, &mut output)
            .expect("tuple containing a callable should lower");

        assert!(output.contains("call ptr @fusion_heap_alloc(i64 16)"));
        assert!(output.contains("store %FusionCallable"));
        assert!(output.contains("ptrtoint ptr"));
        assert_eq!(
            backend.tuple_types.get("pair").and_then(|items| items.first()),
            Some(&Type::Function(vec![Type::Num], Box::new(Type::Num)))
        );

        let selected = Statement::Assignment {
            target: Expression::Identifier {
                name: "selected".into(),
                span: crate::span::Span::new(40, 48),
            },
            value: Expression::Index {
                array: Box::new(Expression::Identifier {
                    name: "pair".into(),
                    span: crate::span::Span::new(51, 55),
                }),
                index: Box::new(Expression::Number {
                    value: 0,
                    span: crate::span::Span::new(56, 57),
                }),
                span: crate::span::Span::new(51, 58),
            },
            span: crate::span::Span::new(40, 58),
        };
        backend
            .emit_statement(&selected, &mut output)
            .expect("callable tuple element should be retrievable");
        assert!(output.contains("inttoptr i64"));
        assert!(output.contains("load %FusionCallable"));
        assert_eq!(backend.locals.get("selected").map(|entry| entry.0), Some(LlType::Callable));
        assert_eq!(backend.callable_signatures_by_local.get("selected"), Some(&signature));

        let call = Expression::Call {
            name: "selected".into(),
            arguments: vec![Expression::Number {
                value: 7,
                span: crate::span::Span::new(60, 61),
            }],
            generic_arguments: vec![],
            span: crate::span::Span::new(59, 62),
        };
        backend
            .emit_expr(&call, &mut output)
            .expect("retrieved tuple callable should support indirect invocation");
        assert!(output.contains("call i64 %t"));
    }

    #[test]
    fn tuple_type_inference_retains_callable_local_signature() {
        use crate::hir::HirType;

        let mut backend = LLVMBackend::new();
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        backend.callable_signatures_by_local.insert(
            "callback".into(),
            HirType::Function {
                parameters: vec![HirType::String],
                return_type: Box::new(HirType::Bool),
            },
        );
        let tuple = Expression::Tuple {
            elements: vec![Expression::Identifier {
                name: "callback".into(),
                span: crate::span::Span::new(1, 9),
            }],
            span: crate::span::Span::new(0, 10),
        };

        assert_eq!(
            backend.fusion_type_of_expr(&tuple),
            Type::Tuple(vec![Type::Function(
                vec![Type::String],
                Box::new(Type::Bool),
            )])
        );
    }

    #[test]
    fn indirect_call_rejects_argument_count_mismatch() {
        let mut backend = LLVMBackend::new();
        backend.locals.insert("callback".into(), (LlType::Callable, "%callback.slot".into()));
        backend.callable_signatures_by_local.insert(
            "callback".into(),
            crate::hir::HirType::Function {
                parameters: vec![crate::hir::HirType::Num],
                return_type: Box::new(crate::hir::HirType::Num),
            },
        );
        let expression = Expression::Call {
            name: "callback".into(),
            arguments: vec![],
            generic_arguments: vec![],
            span: crate::span::Span::new(11, 20),
        };
        let mut body = String::new();
        let error = backend.emit_expr(&expression, &mut body).expect_err("wrong arity should fail");
        assert!(error.to_string().contains("expects 1 arguments"));
    }

    #[test]
    fn callable_return_type_annotations_preserve_nested_function_signatures() {
        let annotation = crate::type_expr::TypeExpr::parse("fn(string) -> fn(num) -> bool")
            .expect("function type annotation should parse");
        let actual = hir_callable_type_from_type_expr(&annotation);
        assert_eq!(
            actual,
            Some(crate::hir::HirType::Function {
                parameters: vec![crate::hir::HirType::String],
                return_type: Box::new(crate::hir::HirType::Function {
                    parameters: vec![crate::hir::HirType::Num],
                    return_type: Box::new(crate::hir::HirType::Bool),
                }),
            }),
        );
    }

    #[test]
    fn function_types_use_the_native_callable_aggregate() {
        let backend = LLVMBackend::new();
        let function_type = Type::Function(vec![Type::Num], Box::new(Type::Num));

        assert_eq!(backend.llvm_storage_type(&function_type), "%FusionCallable");
        assert_eq!(
            backend.native_type_for_fusion_type(&function_type).text(),
            "%FusionCallable"
        );
        assert_eq!(
            backend.zero_for(LlType::Callable),
            "zeroinitializer"
        );
    }

    #[test]
    fn hir_function_types_use_the_native_callable_aggregate() {
        let function_type = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(crate::hir::HirType::Num),
        };
        assert_eq!(hir_scalar_llvm_type(&function_type), Some(LlType::Callable));
    }

    #[test]
    fn emits_c_abi_declaration_and_width_converting_call() {
        let source = "extern \"C\" {\n    fn fusion_helper(value: i32) -> i32;\n}\nmain:\n    print(fusion_helper(21))\n";
        let mut lexer = crate::lexer::Lexer::new(source, crate::lexer::BlockMode::Unknown);
        let tokens = lexer.tokenize().expect("source should lex");
        let mut parser = crate::parser::Parser::new(tokens);
        let program = parser.parse().expect("source should parse");
        let ir = LLVMBackend::new().emit_program(&program).expect("foreign call should lower");
        assert!(ir.contains("declare ccc i32 @fusion_helper(i32)"));
        assert!(ir.contains("trunc i64 21 to i32"));
        assert!(ir.contains("call ccc i32 @fusion_helper(i32"));
        assert!(ir.contains("sext i32"));
    }

    #[test]
    fn emits_c_abi_float_pointer_and_void_signatures() {
        let source = "extern \"C\" {\n    fn consume(value: f32, handle: *opaque);\n    fn get_handle() -> *opaque;\n    fn get_unsigned() -> u32;\n    fn get_float() -> f32;\n}\nmain:\n    consume(1.5, get_handle())\n    print(get_unsigned())\n    print(get_float())\n";
        let mut lexer = crate::lexer::Lexer::new(source, crate::lexer::BlockMode::Unknown);
        let tokens = lexer.tokenize().expect("source should lex");
        let mut parser = crate::parser::Parser::new(tokens);
        let program = parser.parse().expect("source should parse");
        let ir = LLVMBackend::new().emit_program(&program).expect("foreign calls should lower");
        assert!(ir.contains("declare ccc void @consume(float, ptr)"));
        assert!(ir.contains("declare ccc ptr @get_handle()"));
        assert!(ir.contains("declare ccc i32 @get_unsigned()"));
        assert!(ir.contains("declare ccc float @get_float()"));
        assert!(ir.contains("fptrunc double 1.50000000000000000e0 to float"));
        assert!(ir.contains("call ccc void @consume(float"));
        assert!(ir.contains("zext i32"));
        assert!(ir.contains("fpext float"));
    }

    #[test]
    fn llvm_emits_named_struct_and_enum_layouts_from_hir_ids() {
        let mut backend = LLVMBackend::new();
        let point = HirDefinitionId::new("geometry", "Point", HirDefinitionKind::Struct);
        let color = HirDefinitionId::new("graphics", "Color", HirDefinitionKind::Enum);
        let red = HirDefinitionId::scoped(
            "graphics",
            ["Color".into()],
            "Red",
            HirDefinitionKind::Variant,
        );
        let x =
            HirDefinitionId::scoped("geometry", ["Point".into()], "x", HirDefinitionKind::Field);
        backend
            .llvm_type_names_by_id
            .insert(point.clone(), "%fusion.struct.0".into());
        backend
            .llvm_type_names_by_id
            .insert(color.clone(), "%fusion.enum.0".into());
        backend.struct_layouts_by_id.insert(
            point,
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![("x".into(), Type::Num), ("label".into(), Type::String)],
            },
        );
        backend
            .enum_payloads_by_id
            .insert(red.clone(), vec![Type::Num, Type::Bool]);
        backend
            .enum_variant_layout_names_by_id
            .insert(red, "%fusion.variant.0".into());
        backend.struct_field_indices_by_id.insert(x.clone(), 0);
        backend
            .struct_field_definition_ids
            .insert(("geometry_Point".into(), "x".into()), x);
        backend.enum_variant_discriminants_by_id.insert(
            HirDefinitionId::scoped(
                "graphics",
                ["Color".into()],
                "Red",
                HirDefinitionKind::Variant,
            ),
            0,
        );
        backend.type_definition_ids.insert(
            "geometry_Point".into(),
            HirDefinitionId::new("geometry", "Point", HirDefinitionKind::Struct),
        );
        backend.enum_variant_definition_ids.insert(
            ("graphics_Color".into(), "Red".into()),
            HirDefinitionId::scoped(
                "graphics",
                ["Color".into()],
                "Red",
                HirDefinitionKind::Variant,
            ),
        );

        backend.emit_preamble();
        assert!(backend
            .module
            .contains("%fusion.struct.0 = type { i64, ptr }"));
        assert!(backend
            .module
            .contains("%fusion.enum.0 = type { i32, ptr }"));
        assert!(backend
            .module
            .contains("%fusion.variant.0 = type { i64, i1 }"));
        assert!(backend
            .module
            .contains("fusion.field-index geometry::Point::x = 0"));
        assert!(backend
            .module
            .contains("fusion.variant-discriminant graphics::Color::Red = 0"));
        assert_eq!(
            backend.llvm_type_name_for_symbol("geometry_Point"),
            Some("%fusion.struct.0")
        );
        assert_eq!(
            backend.struct_field_index_for_symbol("geometry_Point", "x"),
            Some(0)
        );
        assert_eq!(
            backend.enum_variant_discriminant_for_symbol("graphics_Color", "Red"),
            Some(0)
        );
    }

    #[test]
    fn struct_constructor_and_field_read_emit_hir_keyed_gep_operations() {
        let mut backend = LLVMBackend::new();
        let point = HirDefinitionId::new("geometry", "Point", HirDefinitionKind::Struct);
        let x =
            HirDefinitionId::scoped("geometry", ["Point".into()], "x", HirDefinitionKind::Field);
        backend
            .type_definition_ids
            .insert("geometry_Point".into(), point.clone());
        backend
            .llvm_type_names_by_id
            .insert(point.clone(), "%fusion.struct.0".into());
        backend.struct_layouts_by_id.insert(
            point.clone(),
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![("x".into(), Type::Num)],
            },
        );
        backend
            .struct_field_definition_ids
            .insert(("geometry_Point".into(), "x".into()), x.clone());
        backend.struct_field_indices_by_id.insert(x, 0);

        let constructor = Expression::StructConstructor {
            name: "geometry_Point".into(),
            fields: vec![(
                "x".into(),
                Expression::Number {
                    value: 7,
                    span: crate::span::Span::new(0, 0),
                },
            )],
            span: crate::span::Span::new(0, 0),
        };
        let mut constructor_ir = String::new();
        let value = backend
            .emit_expr(&constructor, &mut constructor_ir)
            .unwrap();
        assert!(constructor_ir.contains("call ptr @fusion_aggregate_alloc(i64"));
        assert!(constructor_ir.contains("ptr @fusion_drop_struct_Fgeometry_Point"));
        assert!(constructor_ir.contains("getelementptr inbounds %fusion.struct.0"));
        assert!(constructor_ir.contains("store i64 7"));

        backend
            .locals
            .insert("point".into(), (LlType::Ptr, "%point.slot".into()));
        backend.nominal_types_by_local.insert("point".into(), point);
        let property = Expression::Property {
            object: Box::new(Expression::Identifier {
                name: "point".into(),
                span: crate::span::Span::new(0, 0),
            }),
            name: "x".into(),
            span: crate::span::Span::new(0, 0),
        };
        let mut property_ir = String::new();
        backend.emit_expr(&property, &mut property_ir).unwrap();
        assert!(property_ir.contains("getelementptr inbounds %fusion.struct.0"));
        assert!(property_ir.contains("load i64"));
        assert!(value.starts_with("%t"));
    }

    #[test]
    fn enum_constructor_emits_hir_variant_tag_and_payload_layout() {
        let mut backend = LLVMBackend::new();
        let result = HirDefinitionId::new("network", "Result", HirDefinitionKind::Enum);
        let ok = HirDefinitionId::scoped(
            "network",
            ["Result".into()],
            "Ok",
            HirDefinitionKind::Variant,
        );
        backend
            .type_definition_ids
            .insert("network_Result".into(), result.clone());
        backend
            .llvm_type_names_by_id
            .insert(result, "%fusion.enum.0".into());
        backend
            .enum_variant_definition_ids
            .insert(("network_Result".into(), "Ok".into()), ok.clone());
        backend
            .enum_variant_layout_names_by_id
            .insert(ok.clone(), "%fusion.variant.0".into());
        backend
            .enum_variant_discriminants_by_id
            .insert(ok.clone(), 1);
        backend.enum_payloads_by_id.insert(ok, vec![Type::Num]);

        let expression = Expression::EnumConstructor {
            enum_name: "network_Result".into(),
            variant: "Ok".into(),
            arguments: vec![Expression::Number {
                value: 42,
                span: crate::span::Span::new(0, 0),
            }],
            span: crate::span::Span::new(0, 0),
        };
        let mut ir = String::new();
        backend.emit_expr(&expression, &mut ir).unwrap();
        assert!(ir.contains("getelementptr inbounds %fusion.variant.0"));
        assert!(ir.contains("store i64 42"));
        assert!(ir.contains("store i32 1"));
        assert!(ir.contains("store ptr"));
    }

    #[test]
    fn deeply_nested_struct_enum_aggregate_destruction_is_recursive() {
        let mut backend = LLVMBackend::new();
        let leaf = HirDefinitionId::new("model", "Leaf", HirDefinitionKind::Struct);
        let boxed = HirDefinitionId::new("model", "Boxed", HirDefinitionKind::Enum);
        let middle = HirDefinitionId::new("model", "Middle", HirDefinitionKind::Struct);
        let outer = HirDefinitionId::new("model", "Outer", HirDefinitionKind::Struct);
        let item = HirDefinitionId::scoped(
            "model",
            ["Boxed".into()],
            "Item",
            HirDefinitionKind::Variant,
        );

        for (name, identity) in [
            ("Leaf", leaf.clone()),
            ("Boxed", boxed.clone()),
            ("Middle", middle.clone()),
            ("Outer", outer.clone()),
        ] {
            backend
                .type_definition_ids
                .insert(format!("model_{}", name), identity);
        }

        backend
            .llvm_type_names_by_id
            .insert(leaf.clone(), "%fusion.struct.leaf".into());
        backend
            .llvm_type_names_by_id
            .insert(boxed.clone(), "%fusion.enum.boxed".into());
        backend
            .llvm_type_names_by_id
            .insert(middle.clone(), "%fusion.struct.middle".into());
        backend
            .llvm_type_names_by_id
            .insert(outer.clone(), "%fusion.struct.outer".into());

        backend.struct_layouts_by_id.insert(
            leaf,
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![(
                    "callback".into(),
                    Type::Function(vec![Type::Num], Box::new(Type::Num)),
                )],
            },
        );
        backend.struct_layouts_by_id.insert(
            middle,
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![("boxed".into(), Type::Enum("Boxed".into()))],
            },
        );
        backend.struct_layouts_by_id.insert(
            outer,
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![("middle".into(), Type::Struct("Middle".into()))],
            },
        );

        backend
            .enum_variant_definition_ids
            .insert(("model_Boxed".into(), "Item".into()), item.clone());
        backend
            .enum_variant_discriminants_by_id
            .insert(item.clone(), 7);
        backend
            .enum_variant_layout_names_by_id
            .insert(item.clone(), "%fusion.variant.boxed_item".into());
        backend
            .enum_payloads_by_id
            .insert(item, vec![Type::Struct("Leaf".into())]);

        backend.emit_struct_destructor_definitions();
        let ir = &backend.module;

        // The leaf owns a callable and releases it when its own final
        // aggregate reference is destroyed.
        assert!(ir.contains(
            "define void @fusion_drop_struct_Fmodel_Leaf(ptr %aggregate)"
        ));
        assert!(ir.contains(
            "call void @fusion_callable_release(%FusionCallable %field_value_0)"
        ));

        // The enum releases only its active payload's nested aggregate.
        assert!(ir.contains(
            "define void @fusion_drop_enum_Fmodel_Boxed(ptr %aggregate)"
        ));
        assert!(ir.contains(
            "call void @fusion_aggregate_release(ptr %payload_aggregate_7_0)"
        ));

        // The middle and outer structs continue the same recursive release
        // chain through the aggregate runtime's type-specific destructor slot.
        assert!(ir.contains(
            "define void @fusion_drop_struct_Fmodel_Middle(ptr %aggregate)"
        ));
        assert!(ir.contains(
            "call void @fusion_aggregate_release(ptr %field_value_0)"
        ));
        assert!(ir.contains(
            "define void @fusion_drop_struct_Fmodel_Outer(ptr %aggregate)"
        ));
    }

    #[test]
    fn enum_destructor_dispatches_to_active_variant_and_releases_callable_payload() {
        let mut backend = LLVMBackend::new();
        let enum_id = HirDefinitionId::new("model", "Event", HirDefinitionKind::Enum);
        let callback_variant = HirDefinitionId::scoped(
            "model", ["Event".into()], "Callback", HirDefinitionKind::Variant,
        );
        let number_variant = HirDefinitionId::scoped(
            "model", ["Event".into()], "Number", HirDefinitionKind::Variant,
        );
        backend.type_definition_ids.insert("model_Event".into(), enum_id.clone());
        backend.llvm_type_names_by_id.insert(enum_id.clone(), "%fusion.enum.event".into());
        backend.enum_variant_definition_ids.insert(("model_Event".into(), "Callback".into()), callback_variant.clone());
        backend.enum_variant_definition_ids.insert(("model_Event".into(), "Number".into()), number_variant.clone());
        backend.enum_variant_discriminants_by_id.insert(callback_variant.clone(), 0);
        backend.enum_variant_discriminants_by_id.insert(number_variant.clone(), 1);
        backend.enum_variant_layout_names_by_id.insert(callback_variant.clone(), "%fusion.variant.event_callback".into());
        backend.enum_variant_layout_names_by_id.insert(number_variant.clone(), "%fusion.variant.event_number".into());
        backend.enum_payloads_by_id.insert(callback_variant, vec![Type::Function(vec![Type::Num], Box::new(Type::Num))]);
        backend.enum_payloads_by_id.insert(number_variant, vec![Type::Num]);

        backend.emit_struct_destructor_definitions();
        let ir = &backend.module;
        assert!(ir.contains("define void @fusion_drop_enum_Fmodel_Event(ptr %aggregate)"));
        assert!(ir.contains("switch i32 %tag"));
        assert!(ir.contains("call void @fusion_callable_release(%FusionCallable %payload_callable_0_0)"));
        assert!(ir.contains("variant_1:"));
    }

    #[test]
    fn enum_destructor_releases_nested_aggregate_payload_fields() {
        let mut backend = LLVMBackend::new();
        let inner = HirDefinitionId::new("model", "Inner", HirDefinitionKind::Struct);
        let enum_id = HirDefinitionId::new("model", "Envelope", HirDefinitionKind::Enum);
        let variant = HirDefinitionId::scoped(
            "model", ["Envelope".into()], "Item", HirDefinitionKind::Variant,
        );
        backend.type_definition_ids.insert("model_Inner".into(), inner.clone());
        backend.type_definition_ids.insert("model_Envelope".into(), enum_id.clone());
        backend.llvm_type_names_by_id.insert(inner.clone(), "%fusion.struct.inner".into());
        backend.llvm_type_names_by_id.insert(enum_id, "%fusion.enum.envelope".into());
        backend.struct_layouts_by_id.insert(inner, StructDefinition {
            generic_parameters: Vec::new(), fields: vec![("value".into(), Type::Num)],
        });
        backend.enum_variant_definition_ids.insert(("model_Envelope".into(), "Item".into()), variant.clone());
        backend.enum_variant_discriminants_by_id.insert(variant.clone(), 0);
        backend.enum_variant_layout_names_by_id.insert(variant.clone(), "%fusion.variant.envelope_item".into());
        backend.enum_payloads_by_id.insert(variant, vec![Type::Struct("Inner".into())]);

        backend.emit_struct_destructor_definitions();
        assert!(backend.module.contains("call void @fusion_aggregate_release(ptr %payload_aggregate_0_0)"));
    }

    #[test]
    fn enum_constructor_installs_destructor_and_retains_copied_aggregate_payload() {
        let mut backend = LLVMBackend::new();
        let inner = HirDefinitionId::new("model", "Inner", HirDefinitionKind::Struct);
        let enum_id = HirDefinitionId::new("model", "Envelope", HirDefinitionKind::Enum);
        let variant = HirDefinitionId::scoped(
            "model", ["Envelope".into()], "Item", HirDefinitionKind::Variant,
        );
        backend.type_definition_ids.insert("model_Inner".into(), inner.clone());
        backend.type_definition_ids.insert("model_Envelope".into(), enum_id.clone());
        backend.llvm_type_names_by_id.insert(inner.clone(), "%fusion.struct.inner".into());
        backend.llvm_type_names_by_id.insert(enum_id, "%fusion.enum.envelope".into());
        backend.enum_variant_definition_ids.insert(("model_Envelope".into(), "Item".into()), variant.clone());
        backend.enum_variant_discriminants_by_id.insert(variant.clone(), 0);
        backend.enum_variant_layout_names_by_id.insert(variant.clone(), "%fusion.variant.envelope_item".into());
        backend.enum_payloads_by_id.insert(variant, vec![Type::Struct("Inner".into())]);
        backend.locals.insert("child".into(), (LlType::Ptr, "%child.slot".into()));
        backend.nominal_types_by_local.insert("child".into(), inner);

        let expression = Expression::EnumConstructor {
            enum_name: "model_Envelope".into(),
            variant: "Item".into(),
            arguments: vec![Expression::Identifier {
                name: "child".into(),
                span: crate::span::Span::new(1, 6),
            }],
            span: crate::span::Span::new(0, 10),
        };
        let mut ir = String::new();
        backend.emit_expr(&expression, &mut ir).expect("enum constructor should lower");
        assert!(ir.contains("call void @fusion_aggregate_retain(ptr "));
        assert!(ir.contains("ptr @fusion_drop_enum_Fmodel_Envelope"));
    }

    #[test]
    fn enum_match_uses_hir_variant_discriminants_and_extracts_payload_bindings() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::hir::{HirDefinitionId, HirDefinitionKind};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let result = HirDefinitionId::new("network", "Result", HirDefinitionKind::Enum);
        let ok = HirDefinitionId::scoped(
            "network",
            ["Result".into()],
            "Ok",
            HirDefinitionKind::Variant,
        );
        let err = HirDefinitionId::scoped(
            "network",
            ["Result".into()],
            "Err",
            HirDefinitionKind::Variant,
        );
        backend
            .type_definition_ids
            .insert("network_Result".into(), result.clone());
        backend
            .llvm_type_names_by_id
            .insert(result.clone(), "%fusion.enum.0".into());
        backend
            .enum_variant_definition_ids
            .insert(("network_Result".into(), "Ok".into()), ok.clone());
        backend
            .enum_variant_definition_ids
            .insert(("network_Result".into(), "Err".into()), err.clone());
        backend
            .enum_variant_layout_names_by_id
            .insert(ok.clone(), "%fusion.variant.0".into());
        backend
            .enum_variant_layout_names_by_id
            .insert(err.clone(), "%fusion.variant.1".into());
        backend
            .enum_variant_discriminants_by_id
            .insert(ok.clone(), 0);
        backend
            .enum_variant_discriminants_by_id
            .insert(err.clone(), 1);
        backend.enum_payloads_by_id.insert(ok, vec![Type::Num]);
        backend.enum_payloads_by_id.insert(err, vec![Type::String]);
        backend
            .locals
            .insert("result".into(), (LlType::Ptr, "%result.slot".into()));
        backend
            .nominal_types_by_local
            .insert("result".into(), result);

        let span = Span::new(0, 0);
        let match_statement = Statement::Match {
            expression: Expression::Identifier {
                name: "result".into(),
                span,
            },
            arms: vec![
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Variant {
                            name: "network_Result::Ok".into(),
                            bindings: vec![Pattern {
                                kind: PatternKind::Identifier("value".into()),
                                span,
                            }],
                        },
                        span,
                    },
                    guard: None,
                    body: vec![Statement::Expression {
                        expression: Expression::Identifier {
                            name: "value".into(),
                            span,
                        },
                        span,
                    }],
                    span,
                },
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Variant {
                            name: "network_Result::Err".into(),
                            bindings: vec![Pattern {
                                kind: PatternKind::Wildcard,
                                span,
                            }],
                        },
                        span,
                    },
                    guard: None,
                    body: vec![Statement::Expression {
                        expression: Expression::Number { value: 0, span },
                        span,
                    }],
                    span,
                },
            ],
            span,
        };
        let mut ir = String::new();
        backend.emit_statement(&match_statement, &mut ir).unwrap();
        assert!(ir.contains("load i32"));
        assert!(ir.contains("icmp eq i32"));
        assert!(ir.contains("getelementptr inbounds %fusion.variant.0"));
        assert!(ir.contains("load i64"));
        assert!(ir.contains("br i1"));
        assert!(ir.contains("match.end"));
        assert!(
            !backend.locals.contains_key("value"),
            "match bindings must not escape the arm scope"
        );
    }

    #[test]
    fn enum_match_rejects_variant_from_a_different_hir_enum() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::hir::{HirDefinitionId, HirDefinitionKind};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let actual = HirDefinitionId::new("network", "Result", HirDefinitionKind::Enum);
        let foreign = HirDefinitionId::new("storage", "Result", HirDefinitionKind::Enum);
        let foreign_variant = HirDefinitionId::scoped(
            "storage",
            ["Result".into()],
            "Ok",
            HirDefinitionKind::Variant,
        );
        backend
            .type_definition_ids
            .insert("network_Result".into(), actual.clone());
        backend
            .type_definition_ids
            .insert("storage_Result".into(), foreign.clone());
        backend
            .llvm_type_names_by_id
            .insert(actual.clone(), "%fusion.enum.0".into());
        backend
            .enum_variant_definition_ids
            .insert(("storage_Result".into(), "Ok".into()), foreign_variant);
        backend
            .locals
            .insert("value".into(), (LlType::Ptr, "%value.slot".into()));
        backend
            .nominal_types_by_local
            .insert("value".into(), actual);
        let span = Span::new(0, 0);
        let statement = Statement::Match {
            expression: Expression::Identifier {
                name: "value".into(),
                span,
            },
            arms: vec![MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Variant {
                        name: "storage_Result::Ok".into(),
                        bindings: vec![],
                    },
                    span,
                },
                guard: None,
                body: vec![],
                span,
            }],
            span,
        };
        let error = backend
            .emit_statement(&statement, &mut String::new())
            .unwrap_err();
        assert!(
            error.to_string().contains("different") || error.to_string().contains("resolves to")
        );
    }

    #[test]
    fn nested_enum_payload_patterns_dispatch_by_nested_hir_identity() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::hir::{HirDefinitionId, HirDefinitionKind};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let outer = HirDefinitionId::new("app", "Event", HirDefinitionKind::Enum);
        let inner = HirDefinitionId::new("state", "State", HirDefinitionKind::Enum);
        let outer_variant = HirDefinitionId::scoped(
            "app",
            ["Event".into()],
            "Nested",
            HirDefinitionKind::Variant,
        );
        let ready = HirDefinitionId::scoped(
            "state",
            ["State".into()],
            "Ready",
            HirDefinitionKind::Variant,
        );
        backend
            .type_definition_ids
            .insert("app_Event".into(), outer.clone());
        backend
            .type_definition_ids
            .insert("state_State".into(), inner.clone());
        backend
            .llvm_type_names_by_id
            .insert(outer.clone(), "%fusion.event".into());
        backend
            .llvm_type_names_by_id
            .insert(inner.clone(), "%fusion.state".into());
        backend
            .enum_variant_definition_ids
            .insert(("app_Event".into(), "Nested".into()), outer_variant.clone());
        backend
            .enum_variant_definition_ids
            .insert(("state_State".into(), "Ready".into()), ready.clone());
        backend
            .enum_variant_layout_names_by_id
            .insert(outer_variant.clone(), "%fusion.event.nested".into());
        backend
            .enum_variant_layout_names_by_id
            .insert(ready.clone(), "%fusion.state.ready".into());
        backend
            .enum_variant_discriminants_by_id
            .insert(outer_variant.clone(), 2);
        backend
            .enum_variant_discriminants_by_id
            .insert(ready.clone(), 1);
        backend
            .enum_payloads_by_id
            .insert(outer_variant, vec![Type::Enum("state_State".into())]);
        backend.enum_payloads_by_id.insert(ready, vec![Type::Num]);
        backend
            .locals
            .insert("event".into(), (LlType::Ptr, "%event.slot".into()));
        backend.nominal_types_by_local.insert("event".into(), outer);

        let span = Span::new(0, 0);
        let pattern = Pattern {
            kind: PatternKind::Variant {
                name: "app_Event::Nested".into(),
                bindings: vec![Pattern {
                    kind: PatternKind::Variant {
                        name: "state_State::Ready".into(),
                        bindings: vec![Pattern {
                            kind: PatternKind::Identifier("code".into()),
                            span,
                        }],
                    },
                    span,
                }],
            },
            span,
        };
        let statement = Statement::Match {
            expression: Expression::Identifier {
                name: "event".into(),
                span,
            },
            arms: vec![MatchArm {
                pattern,
                guard: None,
                body: vec![],
                span,
            }],
            span,
        };
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("%fusion.event.nested"));
        assert!(ir.contains("%fusion.state.ready"));
        assert!(
            ir.matches("icmp eq i32").count() >= 2,
            "both enum levels need discriminant checks"
        );
        assert!(ir.contains("load i64"));
        assert!(
            !backend.locals.contains_key("code"),
            "nested payload bindings must not escape the arm"
        );
    }

    #[test]
    fn struct_patterns_in_match_arms_use_hir_field_indices() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::hir::{HirDefinitionId, HirDefinitionKind};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let point = HirDefinitionId::new("geometry", "Point", HirDefinitionKind::Struct);
        let x =
            HirDefinitionId::scoped("geometry", ["Point".into()], "x", HirDefinitionKind::Field);
        let y =
            HirDefinitionId::scoped("geometry", ["Point".into()], "y", HirDefinitionKind::Field);
        backend
            .type_definition_ids
            .insert("geometry_Point".into(), point.clone());
        backend
            .llvm_type_names_by_id
            .insert(point.clone(), "%fusion.point".into());
        backend.struct_layouts_by_id.insert(
            point.clone(),
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![("x".into(), Type::Num), ("y".into(), Type::Num)],
            },
        );
        backend
            .struct_field_definition_ids
            .insert(("geometry_Point".into(), "x".into()), x.clone());
        backend
            .struct_field_definition_ids
            .insert(("geometry_Point".into(), "y".into()), y.clone());
        backend.struct_field_indices_by_id.insert(x, 0);
        backend.struct_field_indices_by_id.insert(y, 1);
        backend
            .locals
            .insert("point".into(), (LlType::Ptr, "%point.slot".into()));
        backend.nominal_types_by_local.insert("point".into(), point);

        let span = Span::new(0, 0);
        let statement = Statement::Match {
            expression: Expression::Identifier {
                name: "point".into(),
                span,
            },
            arms: vec![MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Struct {
                        name: "geometry_Point".into(),
                        fields: vec![(
                            "x".into(),
                            Pattern {
                                kind: PatternKind::Identifier("x_value".into()),
                                span,
                            },
                        )],
                        has_rest: true,
                    },
                    span,
                },
                guard: None,
                body: vec![],
                span,
            }],
            span,
        };
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("getelementptr inbounds %fusion.point"));
        assert!(ir.contains("load i64"));
        assert!(
            !backend.locals.contains_key("x_value"),
            "struct pattern bindings must not escape the arm"
        );
    }

    #[test]
    fn nested_struct_patterns_can_match_fields_inside_enum_payloads() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::hir::{HirDefinitionId, HirDefinitionKind};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let event = HirDefinitionId::new("app", "Event", HirDefinitionKind::Enum);
        let address = HirDefinitionId::new("geo", "Address", HirDefinitionKind::Struct);
        let located = HirDefinitionId::scoped(
            "app",
            ["Event".into()],
            "Located",
            HirDefinitionKind::Variant,
        );
        let city =
            HirDefinitionId::scoped("geo", ["Address".into()], "city", HirDefinitionKind::Field);
        backend
            .type_definition_ids
            .insert("app_Event".into(), event.clone());
        backend
            .type_definition_ids
            .insert("geo_Address".into(), address.clone());
        backend
            .llvm_type_names_by_id
            .insert(event.clone(), "%fusion.event".into());
        backend
            .llvm_type_names_by_id
            .insert(address.clone(), "%fusion.address".into());
        backend
            .enum_variant_definition_ids
            .insert(("app_Event".into(), "Located".into()), located.clone());
        backend
            .enum_variant_layout_names_by_id
            .insert(located.clone(), "%fusion.event.located".into());
        backend
            .enum_variant_discriminants_by_id
            .insert(located.clone(), 0);
        backend
            .enum_payloads_by_id
            .insert(located, vec![Type::Struct("geo_Address".into())]);
        backend.struct_layouts_by_id.insert(
            address,
            StructDefinition {
                generic_parameters: Vec::new(),
                fields: vec![("city".into(), Type::String)],
            },
        );
        backend
            .struct_field_definition_ids
            .insert(("geo_Address".into(), "city".into()), city.clone());
        backend.struct_field_indices_by_id.insert(city, 0);
        backend
            .locals
            .insert("event".into(), (LlType::Ptr, "%event.slot".into()));
        backend.nominal_types_by_local.insert("event".into(), event);

        let span = Span::new(0, 0);
        let pattern = Pattern {
            kind: PatternKind::Variant {
                name: "app_Event::Located".into(),
                bindings: vec![Pattern {
                    kind: PatternKind::Struct {
                        name: "geo_Address".into(),
                        fields: vec![(
                            "city".into(),
                            Pattern {
                                kind: PatternKind::Identifier("city_name".into()),
                                span,
                            },
                        )],
                        has_rest: false,
                    },
                    span,
                }],
            },
            span,
        };
        let statement = Statement::Match {
            expression: Expression::Identifier {
                name: "event".into(),
                span,
            },
            arms: vec![MatchArm {
                pattern,
                guard: None,
                body: vec![],
                span,
            }],
            span,
        };
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("%fusion.event.located"));
        assert!(ir.contains("getelementptr inbounds %fusion.address"));
        assert!(ir.contains("load ptr"));
        assert!(ir.contains("load ptr"));
        assert!(!backend.locals.contains_key("city_name"));
    }

    #[test]
    fn scalar_boolean_or_pattern_lowers_to_alternative_tests() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::span::Span;
        let mut backend = LLVMBackend::new();
        backend
            .locals
            .insert("flag".into(), (LlType::I1, "%flag.slot".into()));
        let span = Span::new(0, 0);
        let statement = Statement::Match {
            expression: Expression::Identifier {
                name: "flag".into(),
                span,
            },
            arms: vec![MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Or(vec![
                        Pattern {
                            kind: PatternKind::Boolean(true),
                            span,
                        },
                        Pattern {
                            kind: PatternKind::Boolean(false),
                            span,
                        },
                    ]),
                    span,
                },
                guard: None,
                body: vec![],
                span,
            }],
            span,
        };
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.matches("icmp eq i1").count() == 2);
        assert!(ir.contains("pattern.or.next"));
        assert!(
            ir.contains("unreachable"),
            "exhaustive boolean or-pattern must terminate unmatched flow"
        );
    }

    #[test]
    fn integer_range_pattern_emits_both_bounds() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::span::Span;
        let mut backend = LLVMBackend::new();
        let span = Span::new(0, 0);
        let statement = Statement::Match {
            expression: Expression::Number { value: 4, span },
            arms: vec![
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Range {
                            start: 1,
                            end: 5,
                            inclusive: false,
                        },
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Wildcard,
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
            ],
            span,
        };
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("icmp sge i64"));
        assert!(ir.contains("icmp slt i64"));
    }

    #[test]
    fn tuple_patterns_decode_each_element_using_its_static_type() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::span::Span;
        let mut backend = LLVMBackend::new();
        let span = Span::new(0, 0);
        let statement = Statement::Match {
            expression: Expression::Tuple {
                elements: vec![
                    Expression::Number { value: 7, span },
                    Expression::Boolean { value: true, span },
                ],
                span,
            },
            arms: vec![
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Tuple(vec![
                            Pattern {
                                kind: PatternKind::Number(7),
                                span,
                            },
                            Pattern {
                                kind: PatternKind::Boolean(true),
                                span,
                            },
                        ]),
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Wildcard,
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
            ],
            span,
        };
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("getelementptr inbounds i64"));
        assert!(ir.contains("trunc i64"));
        assert!(ir.contains("icmp eq i64"));
        assert!(ir.contains("icmp eq i1"));
    }

    #[test]
    fn callable_tuple_pattern_binding_preserves_signature_for_indirect_call() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::hir::HirType;
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let span = Span::new(0, 0);
        let signature = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        backend
            .callable_signatures_by_local
            .insert("callback".into(), signature.clone());

        let statement = Statement::Match {
            expression: Expression::Tuple {
                elements: vec![
                    Expression::Identifier {
                        name: "callback".into(),
                        span,
                    },
                    Expression::Number { value: 9, span },
                ],
                span,
            },
            arms: vec![
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Tuple(vec![
                            Pattern {
                                kind: PatternKind::Identifier("picked".into()),
                                span,
                            },
                            Pattern {
                                kind: PatternKind::Wildcard,
                                span,
                            },
                        ]),
                        span,
                    },
                    guard: None,
                    body: vec![Statement::Expression {
                        expression: Expression::Call {
                            name: "picked".into(),
                            arguments: vec![Expression::Number { value: 5, span }],
                            generic_arguments: vec![],
                            span,
                        },
                        span,
                    }],
                    span,
                },
            ],
            span,
        };

        let mut ir = String::new();
        backend
            .emit_statement(&statement, &mut ir)
            .expect("callable tuple destructuring should lower and invoke the binding");

        assert!(ir.contains("inttoptr i64"));
        assert!(ir.contains("load %FusionCallable"));
        assert!(ir.contains("store %FusionCallable"));
        assert!(ir.contains("call i64 %t"));
        assert_eq!(
            backend.callable_signatures_by_local.get("picked"),
            None,
            "match-arm callable metadata must not escape its lexical arm"
        );
    }

    #[test]
    fn struct_function_field_layout_uses_fusion_callable_aggregate() {
        let backend = LLVMBackend::new();
        let annotation = crate::ast::TypeAnnotation::parse("fn(num) -> num").unwrap();
        let field_type = backend.type_from_annotation(&annotation);

        assert!(matches!(field_type, Type::Function(_, _)));
        assert_eq!(backend.native_type_for_fusion_type(&field_type), LlType::Callable);
        assert_eq!(backend.llvm_storage_type(&field_type), "%FusionCallable");
    }

    #[test]
    fn struct_callable_field_signature_is_retained_for_property_indirect_call() {
        use crate::hir::{HirDefinitionId, HirDefinitionKind, HirType};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let span = Span::new(0, 0);
        let owner = HirDefinitionId::new("app", "Callbacks", HirDefinitionKind::Struct);
        let field = HirDefinitionId::new("app", "callback", HirDefinitionKind::Field);
        let signature = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        backend.type_definition_ids.insert("Callbacks".into(), owner.clone());
        backend.struct_field_definition_ids.insert(
            ("Callbacks".into(), "callback".into()),
            field.clone(),
        );
        backend.struct_field_indices_by_id.insert(field.clone(), 0);
        backend.llvm_type_names_by_id.insert(owner.clone(), "%Callbacks".into());
        backend.struct_layouts_by_id.insert(
            owner.clone(),
            StructDefinition {
                generic_parameters: vec![],
                fields: vec![(
                    "callback".into(),
                    Type::Function(vec![Type::Num], Box::new(Type::Num)),
                )],
            },
        );
        backend.callable_signatures_by_field.insert(field, signature.clone());
        backend.nominal_types_by_local.insert("holder".into(), owner);
        backend.locals.insert("holder".into(), (LlType::Ptr, "%holder.slot".into()));
        backend.locals.insert("cb".into(), (LlType::Callable, "%cb.slot".into()));
        backend.locals.insert("source_cb".into(), (LlType::Callable, "%source_cb.slot".into()));
        backend
            .callable_signatures_by_local
            .insert("source_cb".into(), signature.clone());

        let constructor = Expression::StructConstructor {
            name: "Callbacks".into(),
            fields: vec![(
                "callback".into(),
                Expression::Identifier {
                    name: "source_cb".into(),
                    span,
                },
            )],
            span,
        };
        let mut constructor_ir = String::new();
        backend.emit_expr(&constructor, &mut constructor_ir).unwrap();
        assert!(constructor_ir.contains("store %FusionCallable"));

        let property = Expression::Property {
            object: Box::new(Expression::Identifier {
                name: "holder".into(),
                span,
            }),
            name: "callback".into(),
            span,
        };
        backend.remember_callable_signature_for_local("cb", &property);
        assert_eq!(backend.callable_signatures_by_local.get("cb"), Some(&signature));

        let mut ir = String::new();
        let loaded = backend.emit_expr(&property, &mut ir).unwrap();
        writeln!(ir, "  store %FusionCallable {}, ptr %cb.slot", loaded).unwrap();
        let result = backend
            .emit_indirect_callable_call(
                "cb",
                &[Expression::Number { value: 17, span }],
                &mut ir,
            )
            .unwrap();

        assert!(ir.contains("getelementptr inbounds %Callbacks"));
        assert!(ir.contains("load %FusionCallable"));
        assert!(ir.contains("call i64 %t"));
        assert!(!result.is_empty());

        let assignment = Statement::Assignment {
            target: property.clone(),
            value: Expression::Identifier {
                name: "source_cb".into(),
                span,
            },
            span,
        };
        let mut assignment_ir = String::new();
        backend.emit_statement(&assignment, &mut assignment_ir).unwrap();
        assert!(assignment_ir.contains("store %FusionCallable"));
    }

    #[test]
    fn hir_project_registration_records_callable_struct_field_signatures() {
        use crate::hir::{
            HirDefinitionId, HirDefinitionKind, HirModule, HirProject, HirStatement,
            HirStructField, HirType,
        };
        use crate::span::Span;

        let span = Span::new(0, 0);
        let owner = HirDefinitionId::new("app", "Callbacks", HirDefinitionKind::Struct);
        let field = HirDefinitionId::new("app", "callback", HirDefinitionKind::Field);
        let project = HirProject {
            entry_module: "app".into(),
            modules: vec![HirModule {
                name: "app".into(),
                path: "app.fus".into(),
                imports: vec![],
                public_symbols: vec![],
                local_public_symbols: vec![],
                private_symbols: vec![],
                statements: vec![HirStatement::Struct {
                    identity: Some(owner),
                    name: "Callbacks".into(),
                    generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
                    fields: vec![HirStructField {
                        identity: Some(field.clone()),
                        name: "callback".into(),
                        type_name: crate::hir::HirTypeAnnotation::parse("fn(num) -> num"),
                        span,
                    }],
                    derives: vec![],
                    span,
                }],
            }],
            resolved_calls: vec![],
            resolved_function_references: vec![],
            resolved_local_types: vec![],
            bodies: vec![],
        };

        let mut backend = LLVMBackend::new();
        backend.register_hir_project_functions(&project);
        assert_eq!(
            backend.callable_signatures_by_field.get(&field),
            Some(&HirType::Function {
                parameters: vec![HirType::Num],
                return_type: Box::new(HirType::Num),
            })
        );
    }

    #[test]
    fn return_in_both_if_branches_produces_terminated_merge_block() {
        use crate::ast::Statement;
        use crate::span::Span;
        let mut backend = LLVMBackend::new();
        let span = Span::new(0, 0);
        let ret = || Statement::Return {
            value: Some(Expression::Number { value: 1, span }),
            span,
        };
        let mut ir = String::new();
        backend.current_ret = LlType::I64;
        backend
            .emit_if(
                &Expression::Boolean { value: true, span },
                &[ret()],
                Some(&[ret()]),
                &mut ir,
            )
            .unwrap();
        assert!(ir.contains("then"));
        assert!(ir.contains("else"));
        assert!(ir.contains("endif"));
        assert!(ir.contains("unreachable"));
        assert!(
            !ir.contains("br label %endif"),
            "both terminating branches must not branch into the merge"
        );
    }

    #[test]
    fn float_and_string_literal_patterns_use_typed_comparisons() {
        use crate::ast::{MatchArm, Pattern, PatternKind};
        use crate::span::Span;
        let span = Span::new(0, 0);
        let mut backend = LLVMBackend::new();
        let float_statement = Statement::Match {
            expression: Expression::Float { value: 2.5, span },
            arms: vec![
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Float(2.5),
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Wildcard,
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
            ],
            span,
        };
        let mut float_ir = String::new();
        backend
            .emit_statement(&float_statement, &mut float_ir)
            .unwrap();
        assert!(float_ir.contains("fcmp oeq double"));

        let string_statement = Statement::Match {
            expression: Expression::String {
                value: "ready".into(),
                span,
            },
            arms: vec![
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::String("ready".into()),
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Wildcard,
                        span,
                    },
                    guard: None,
                    body: vec![],
                    span,
                },
            ],
            span,
        };
        let mut string_ir = String::new();
        backend
            .emit_statement(&string_statement, &mut string_ir)
            .unwrap();
        assert!(string_ir.contains("call i32 @strcmp(ptr"));
    }

    #[test]
    fn while_break_and_continue_branch_to_nearest_loop_targets() {
        let span = crate::span::Span::new(0, 0);
        let statement = Statement::While {
            condition: Expression::Boolean { value: true, span },
            body: vec![Statement::If {
                condition: Expression::Boolean { value: true, span },
                body: vec![Statement::Continue { span }],
                else_body: Some(vec![Statement::Break { span }]),
                span,
            }],
            span,
        };
        let mut backend = LLVMBackend::new();
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("br label %while.cond."));
        assert!(ir.contains("br label %while.end."));
        assert!(ir.contains("unreachable"));
    }

    #[test]
    fn for_continue_runs_increment_and_break_skips_it() {
        let span = crate::span::Span::new(0, 0);
        let statement = Statement::For {
            variable: "i".into(),
            start: Expression::Number { value: 0, span },
            end: Expression::Number { value: 4, span },
            body: vec![Statement::If {
                condition: Expression::Boolean { value: true, span },
                body: vec![Statement::Continue { span }],
                else_body: Some(vec![Statement::Break { span }]),
                span,
            }],
            span,
        };
        let mut backend = LLVMBackend::new();
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("for.step."));
        assert!(ir.contains("br label %for.step."));
        assert!(ir.contains("br label %for.end."));
        assert!(ir.contains("add i64"));
    }

    #[test]
    fn foreach_continue_uses_step_block_and_break_exits_loop() {
        let span = crate::span::Span::new(0, 0);
        let statement = Statement::ForEach {
            variable: "item".into(),
            iterable: Expression::Array {
                elements: vec![
                    Expression::Number { value: 1, span },
                    Expression::Number { value: 2, span },
                ],
                span,
            },
            body: vec![Statement::If {
                condition: Expression::Boolean { value: true, span },
                body: vec![Statement::Continue { span }],
                else_body: Some(vec![Statement::Break { span }]),
                span,
            }],
            span,
        };
        let mut backend = LLVMBackend::new();
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        assert!(ir.contains("foreach.step."));
        assert!(ir.contains("br label %foreach.step."));
        assert!(ir.contains("br label %foreach.end."));
    }

    #[test]
    fn break_and_continue_outside_loops_are_diagnostics() {
        let span = crate::span::Span::new(0, 0);
        let mut backend = LLVMBackend::new();
        let error = backend
            .emit_statement(&Statement::Break { span }, &mut String::new())
            .unwrap_err();
        assert!(error.to_string().contains("break used outside a loop"));
        let error = backend
            .emit_statement(&Statement::Continue { span }, &mut String::new())
            .unwrap_err();
        assert!(error.to_string().contains("continue used outside a loop"));
    }

    #[test]
    fn nested_loops_use_innermost_break_target() {
        let span = crate::span::Span::new(0, 0);
        let statement = Statement::While {
            condition: Expression::Boolean { value: true, span },
            body: vec![Statement::While {
                condition: Expression::Boolean { value: true, span },
                body: vec![Statement::Break { span }],
                span,
            }],
            span,
        };
        let mut backend = LLVMBackend::new();
        let mut ir = String::new();
        backend.emit_statement(&statement, &mut ir).unwrap();
        let inner_end = ir.find("while.end.5:").unwrap();
        let branch = ir[..inner_end].rfind("br label %while.end.5").unwrap();
        assert!(branch < inner_end);
        assert!(ir.contains("while.end.2:"));
    }

    #[test]
    fn llvm_method_call_emission_uses_resolved_hir_target_and_receiver_abi() {
        let mut backend = LLVMBackend::new();
        let span = crate::span::Span::new(10, 20);
        let target = "__fusion_method_test_Point_read".to_string();
        backend
            .method_call_targets
            .insert((String::new(), span.start, span.end), target.clone());
        backend.functions.insert(
            target.clone(),
            FunctionSig {
                params: vec![LlType::Ptr, LlType::I64],
                ret: LlType::I64,
            },
        );
        backend
            .locals
            .insert("point".into(), (LlType::Ptr, "%point_slot".into()));
        let call = Expression::MethodCall {
            object: Box::new(Expression::Identifier {
                name: "point".into(),
                span,
            }),
            method: "read".into(),
            arguments: vec![Expression::Number { value: 7, span }],
            generic_arguments: vec![],
            span,
        };
        let mut ir = String::new();
        let result = backend.emit_expr(&call, &mut ir).unwrap();
        assert!(ir.contains("call i64 @"));
        assert!(ir.contains("ptr "));
        assert!(ir.contains("i64 7"));
        assert!(backend.functions.contains_key(&target));
        assert!(result.starts_with("%t"));
    }

    #[test]
    fn llvm_project_call_emission_prefers_hir_call_site_target_over_legacy_name() {
        let mut backend = LLVMBackend::new();
        let span = crate::span::Span::new(31, 42);
        backend.function_call_targets.insert(
            (String::new(), span.start, span.end),
            "module_scoped_target".into(),
        );
        backend.functions.insert(
            "module_scoped_target".into(),
            FunctionSig {
                params: vec![],
                ret: LlType::I64,
            },
        );
        let call = Expression::Call {
            name: "legacy_or_ambiguous_name".into(),
            arguments: vec![],
            generic_arguments: vec![],
            span,
        };
        let mut ir = String::new();
        backend.emit_expr(&call, &mut ir).unwrap();
        assert!(ir.contains("@_Fmodule_scoped_target("));
        assert!(!ir.contains("legacy_or_ambiguous_name"));
    }

    #[test]
    fn llvm_call_emission_uses_registered_hir_function_identity() {
        let mut backend = LLVMBackend::new();
        let identity = crate::hir::HirDefinitionId::new(
            "math",
            "sum",
            crate::hir::HirDefinitionKind::Function,
        );
        backend.register_hir_call_target(identity.clone(), "legacy_sum", "math_sum");
        backend.functions.insert(
            "math_sum".into(),
            FunctionSig {
                params: vec![],
                ret: LlType::I64,
            },
        );
        let call = Expression::Call {
            name: "legacy_sum".into(),
            arguments: vec![],
            generic_arguments: vec![],
            span: crate::span::Span::new(1, 2),
        };
        let mut ir = String::new();
        backend.emit_expr(&call, &mut ir).unwrap();
        assert!(ir.contains("@_Fmath_sum("));
        assert!(!ir.contains("@_Flegacy_sum("));
        assert_eq!(backend.function_symbol_for_id(&identity), Some("math_sum"));
    }

    #[test]
    fn direct_hir_emitter_lowers_counted_loop_control_flow() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirExpression as E, HirLocalId,
            HirLocalReference, HirTerminator as T, HirType,
        };
        let loop_local = HirLocalId(0);
        let body = HirBody {
            module: "loops".into(),
            name: "sum".into(),
            owner: None,
            entry: 0,
            exit: 2,
            locals: vec![HirBodyLocal {
                id: loop_local,
                name: "i".into(),
                ty: HirType::Num,
                declaration_span: crate::span::Span::new(0, 1),
                parameter: false,
            }],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![],
                    terminator: T::For {
                        variable: "i".into(),
                        local: loop_local,
                        start: E::Number(0),
                        end: E::Number(3),
                        body: 1,
                        exit: 2,
                    },
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![],
                    terminator: T::Goto(0),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2,
                    operations: vec![],
                    terminator: T::Return(Some(E::Identifier { name: "i".into(), span: None })),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![HirLocalReference {
                        path: vec![0],
                        local: loop_local,
                    }],
                    terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend
            .emit_hir_body(&body, "loop_sum", &[], &HirType::Num)
            .unwrap();
        assert!(ir.contains("icmp slt i64"));
        assert!(ir.contains("hir_for_step_0:"));
        assert!(ir.contains("add i64"));
        assert!(ir.contains("br label %hir_for_step_0"));
    }

    #[test]
    fn direct_hir_emitter_lowers_scalar_match_dispatch() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirExpression as E, HirMatchTarget, HirPattern as P,
            HirTerminator as T, HirType,
        };
        let body = HirBody {
            module: "matches".into(),
            name: "classify".into(),
            owner: None,
            entry: 0,
            exit: 3,
            locals: vec![],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![],
                    terminator: T::Match {
                        value: E::Number(2),
                        arms: vec![
                            HirMatchTarget {
                                pattern: P::Number(1),
                                bindings: vec![],
                                guard: None,
                                guard_expression_types: vec![],
                                guard_local_references: vec![],
                                guard_call_references: vec![],
                                block: 1,
                            },
                            HirMatchTarget {
                                pattern: P::Wildcard,
                                bindings: vec![],
                                guard: None,
                                guard_expression_types: vec![],
                                guard_local_references: vec![],
                                guard_call_references: vec![],
                                block: 2,
                            },
                        ],
                        fallback: 3,
                    },
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![],
                    terminator: T::Return(Some(E::Number(10))),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2,
                    operations: vec![],
                    terminator: T::Return(Some(E::Number(20))),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 3,
                    operations: vec![],
                    terminator: T::Return(Some(E::Number(0))),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend
            .emit_hir_body(&body, "classify", &[], &HirType::Num)
            .unwrap();
        assert!(ir.contains("icmp eq i64 2, 1"));
        assert!(ir.contains("hir_match_arm_0_0:"));
        assert!(ir.contains("hir_match_fallback_0:"));
    }

    #[test]
    fn direct_hir_emitter_lowers_array_foreach_and_binds_each_element() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirExpression as E, HirLocalId,
            HirLocalReference, HirTerminator as T, HirType, HirTypedExpression,
        };
        let values = HirLocalId(0);
        let item = HirLocalId(1);
        let body = HirBody {
            module: "collections".into(),
            name: "first_or_zero".into(),
            owner: None,
            entry: 0,
            exit: 2,
            locals: vec![
                HirBodyLocal {
                    id: values,
                    name: "values".into(),
                    ty: HirType::Array(Box::new(HirType::Num)),
                    declaration_span: crate::span::Span::new(0, 1),
                    parameter: true,
                },
                HirBodyLocal {
                    id: item,
                    name: "item".into(),
                    ty: HirType::Num,
                    declaration_span: crate::span::Span::new(2, 3),
                    parameter: false,
                },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![],
                    terminator: T::ForEach {
                        variable: "item".into(),
                        local: item,
                        iterable: E::Identifier { name: "values".into(), span: None },
                        body: 1,
                        exit: 2,
                    },
                    terminator_expression_types: vec![HirTypedExpression {
                        path: vec![0],
                        ty: HirType::Array(Box::new(HirType::Num)),
                    }],
                    terminator_local_references: vec![HirLocalReference {
                        path: vec![0],
                        local: values,
                    }],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![],
                    terminator: T::Return(Some(E::Identifier { name: "item".into(), span: None })),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![HirLocalReference {
                        path: vec![0],
                        local: item,
                    }],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2,
                    operations: vec![],
                    terminator: T::Return(Some(E::Number(0))),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend
            .emit_hir_body(
                &body,
                "first_or_zero",
                &[HirType::Array(Box::new(HirType::Num))],
                &HirType::Num,
            )
            .unwrap();
        assert!(ir.contains("call i64 @fusion_tuple_len(ptr"));
        assert!(ir.contains("hir_foreach_cond_0:"));
        assert!(ir.contains("hir_foreach_step_0:"));
        assert!(ir.contains("store i64"));
        // The body terminates with `return`, so it must not branch to the
        // increment block after its return terminator.
        assert!(ir.contains("ret i64"));
    }

    #[test]
    fn direct_hir_match_binds_identifier_before_guard_evaluation() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirCallReference, HirExpression as E, HirLocalId,
            HirLocalReference, HirMatchTarget, HirPattern as P, HirPatternBinding,
            HirTerminator as T, HirType,
        };
        let input = HirLocalId(0);
        let bound = HirLocalId(1);
        let guard = E::Binary {
            left: Box::new(E::Identifier { name: "captured".into(), span: None }),
            operator: crate::hir::HirOperator::Greater,
            right: Box::new(E::Number(0)),
        };
        let body = HirBody {
            module: "patterns".into(),
            name: "positive_or_zero".into(),
            owner: None,
            entry: 0,
            exit: 2,
            locals: vec![
                HirBodyLocal {
                    id: input,
                    name: "input".into(),
                    ty: HirType::Num,
                    declaration_span: crate::span::Span::new(0, 1),
                    parameter: true,
                },
                HirBodyLocal {
                    id: bound,
                    name: "captured".into(),
                    ty: HirType::Num,
                    declaration_span: crate::span::Span::new(2, 3),
                    parameter: false,
                },
            ],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![],
                    terminator: T::Match {
                        value: E::Identifier { name: "input".into(), span: None },
                        arms: vec![HirMatchTarget {
                            pattern: P::Identifier("captured".into()),
                            bindings: vec![HirPatternBinding {
                                name: "captured".into(),
                                local: bound,
                                path: vec![],
                            }],
                            guard: Some(guard),
                            guard_expression_types: vec![],
                            guard_local_references: vec![HirLocalReference {
                                path: vec![0, 0],
                                local: bound,
                            }],
                            guard_call_references: Vec::<HirCallReference>::new(),
                            block: 1,
                        }],
                        fallback: 2,
                    },
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![HirLocalReference {
                        path: vec![0],
                        local: input,
                    }],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![],
                    terminator: T::Return(Some(E::Identifier { name: "captured".into(), span: None })),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![HirLocalReference {
                        path: vec![0],
                        local: bound,
                    }],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2,
                    operations: vec![],
                    terminator: T::Return(Some(E::Number(0))),
                    terminator_expression_types: vec![],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend
            .emit_hir_body(&body, "positive_or_zero", &[HirType::Num], &HirType::Num)
            .unwrap();
        let binding_store = ir.find("store i64 %t").unwrap();
        let guard_load = ir.find("load i64, ptr %hir_local_1").unwrap();
        assert!(
            binding_store < guard_load,
            "pattern binding must be stored before guard evaluation"
        );
    }

    #[test]
    fn direct_hir_body_emission_uses_local_ids_and_explicit_branch_blocks() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirExpression, HirLocalId, HirLocalReference,
            HirTerminator, HirType, HirTypedExpression,
        };
        let local = HirLocalId(0);
        let body = HirBody {
            module: "math".into(),
            name: "increment".into(),
            owner: None,
            entry: 0,
            exit: 1,
            locals: vec![HirBodyLocal {
                id: local,
                name: "value".into(),
                ty: HirType::Num,
                declaration_span: crate::span::Span::new(0, 1),
                parameter: true,
            }],
            blocks: vec![
                HirBasicBlock {
                    id: 0,
                    operations: vec![],
                    terminator: HirTerminator::Branch {
                        condition: HirExpression::Boolean(true),
                        then_block: 1,
                        else_block: 2,
                    },
                    terminator_expression_types: vec![HirTypedExpression {
                        path: vec![0],
                        ty: HirType::Bool,
                    }],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 1,
                    operations: vec![],
                    terminator: HirTerminator::Return(Some(HirExpression::Binary {
                        left: Box::new(HirExpression::Identifier { name: "value".into(), span: None }),
                        operator: crate::hir::HirOperator::Plus,
                        right: Box::new(HirExpression::Number(1)),
                    })),
                    terminator_expression_types: vec![HirTypedExpression {
                        path: vec![0],
                        ty: HirType::Num,
                    }],
                    terminator_local_references: vec![HirLocalReference {
                        path: vec![0, 0],
                        local,
                    }],
                    terminator_call_references: vec![],
                },
                HirBasicBlock {
                    id: 2,
                    operations: vec![],
                    terminator: HirTerminator::Return(Some(HirExpression::Number(0))),
                    terminator_expression_types: vec![HirTypedExpression {
                        path: vec![0],
                        ty: HirType::Num,
                    }],
                    terminator_local_references: vec![],
                    terminator_call_references: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let ir = backend
            .emit_hir_body(&body, "math_increment", &[HirType::Num], &HirType::Num)
            .unwrap();
        assert!(ir.contains("%hir_local_0 = alloca i64"));
        assert!(ir.contains("load i64, ptr %hir_local_0"));
        // `value + 1` is overflow-checked: an intrinsic call plus a trap block, not a bare `add`.
        assert!(ir.contains("call { i64, i1 } @llvm.sadd.with.overflow.i64(i64 "));
        assert!(ir.contains("call void @llvm.trap()"));
        assert!(ir.contains("ret i64"));
        assert!(ir.contains("br i1 true, label %hir_bb_1, label %hir_bb_2"));
    }

    #[test]
    fn direct_hir_function_calls_use_resolved_declaration_identity() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirCallKind, HirCallReference, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference, HirResolvedCall,
            HirTerminator as T, HirType,
        };
        let local = HirLocalId(0);
        let declaration = HirDefinitionId::new("math", "double", HirDefinitionKind::Function);
        let call = HirResolvedCall {
            module: "app".into(),
            span: crate::span::Span::new(10, 20),
            kind: HirCallKind::Function,
            declaration: declaration.clone(),
            receiver_type: None,
            parameter_types: vec![None],
            argument_types: vec![None],
            return_type: None,
            generic_parameters: vec![],
            explicit_generic_arguments: vec![],
            is_async: false,
            receiver_hir_type: None,
            parameter_hir_types: vec![HirType::Num],
            argument_hir_types: vec![HirType::Num],
            return_hir_type: HirType::Num,
        };
        let expression = E::Call {
            name: "possibly_ambiguous_double".into(),
            arguments: vec![E::Identifier { name: "value".into(), span: None }],
            generic_arguments: vec![],
            span: call.span,
        };
        let body = HirBody {
            module: "app".into(),
            name: "caller".into(),
            owner: None,
            entry: 0,
            exit: 1,
            locals: vec![HirBodyLocal {
                id: local,
                name: "value".into(),
                ty: HirType::Num,
                declaration_span: crate::span::Span::new(0, 1),
                parameter: true,
            }],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![],
                terminator: T::Return(Some(expression)),
                terminator_expression_types: vec![],
                terminator_local_references: vec![HirLocalReference {
                    path: vec![0, 0],
                    local,
                }],
                terminator_call_references: vec![HirCallReference {
                    path: vec![0],
                    call,
                }],
            }],
        };
        let mut backend = LLVMBackend::new();
        backend.register_hir_function_symbol(declaration, "math_double");
        backend.functions.insert(
            "math_double".into(),
            FunctionSig {
                params: vec![LlType::I64],
                ret: LlType::I64,
            },
        );
        let ir = backend
            .emit_hir_body(&body, "caller", &[HirType::Num], &HirType::Num)
            .unwrap();
        assert!(ir.contains("call i64 @_Fmath_double(i64"));
        assert!(ir.contains("ret i64 %t"));
    }

    #[test]
    fn direct_hir_method_calls_pass_receiver_before_user_arguments() {
        use crate::hir::{
            HirBasicBlock, HirBody, HirBodyLocal, HirCallKind, HirCallReference, HirDefinitionId,
            HirDefinitionKind, HirExpression as E, HirLocalId, HirLocalReference, HirResolvedCall,
            HirTerminator as T, HirType,
        };
        let receiver_local = HirLocalId(0);
        let receiver_id = HirDefinitionId::new("geometry", "Point", HirDefinitionKind::Struct);
        let method_id = HirDefinitionId::scoped(
            "geometry",
            ["inherent".to_string(), "Point".to_string()],
            "shift",
            HirDefinitionKind::Method,
        );
        let call = HirResolvedCall {
            module: "app".into(),
            span: crate::span::Span::new(30, 44),
            kind: HirCallKind::Method,
            declaration: method_id.clone(),
            receiver_type: Some(receiver_id.clone()),
            parameter_types: vec![None],
            argument_types: vec![None],
            return_type: None,
            generic_parameters: vec![],
            explicit_generic_arguments: vec![],
            is_async: false,
            receiver_hir_type: Some(HirType::Nominal(receiver_id.clone())),
            parameter_hir_types: vec![HirType::Num],
            argument_hir_types: vec![HirType::Num],
            return_hir_type: HirType::Num,
        };
        let expression = E::MethodCall {
            object: Box::new(E::Identifier { name: "point".into(), span: None }),
            method: "shift".into(),
            arguments: vec![E::Number(2)],
            generic_arguments: vec![],
            span: call.span,
        };
        let body = HirBody {
            module: "app".into(),
            name: "caller".into(),
            owner: None,
            entry: 0,
            exit: 1,
            locals: vec![HirBodyLocal {
                id: receiver_local,
                name: "point".into(),
                ty: HirType::Nominal(receiver_id.clone()),
                declaration_span: crate::span::Span::new(0, 1),
                parameter: true,
            }],
            blocks: vec![HirBasicBlock {
                id: 0,
                operations: vec![],
                terminator: T::Return(Some(expression)),
                terminator_expression_types: vec![],
                terminator_local_references: vec![HirLocalReference {
                    path: vec![0, 0],
                    local: receiver_local,
                }],
                terminator_call_references: vec![HirCallReference {
                    path: vec![0],
                    call,
                }],
            }],
        };
        let symbol = hir_method_backend_symbol(&method_id);
        let mut backend = LLVMBackend::new();
        backend.register_hir_function_symbol(method_id, symbol.clone());
        backend.functions.insert(
            symbol.clone(),
            FunctionSig {
                params: vec![LlType::Ptr, LlType::I64],
                ret: LlType::I64,
            },
        );
        let ir = backend
            .emit_hir_body(
                &body,
                "caller",
                &[HirType::Nominal(receiver_id)],
                &HirType::Num,
            )
            .unwrap();
        assert!(ir.contains(&format!("call i64 @{}(ptr", sanitize_symbol(&symbol))));
        assert!(ir.contains(", i64 2)"));
    }

    #[test]
    fn project_function_registration_tracks_module_scoped_declaration_identity() {
        use crate::hir::{
            HirDefinitionId, HirDefinitionKind, HirFunction, HirModule, HirProject, HirStatement,
        };

        let span = crate::span::Span::new(0, 0);
        let first_id =
            HirDefinitionId::new("geometry", "area", HirDefinitionKind::Function);
        let second_id =
            HirDefinitionId::new("physics", "area", HirDefinitionKind::Function);
        let make_module = |name: &str, identity: crate::hir::HirDefinitionId| {
            let compatibility_name =
                crate::module_system::mangle_function(&identity.module, &identity.name);
            HirModule {
            name: name.into(),
            path: format!("{name}.fusion"),
            imports: vec![],
            public_symbols: vec![],
            local_public_symbols: vec![],
            private_symbols: vec![],
            statements: vec![HirStatement::Function(HirFunction {
                identity: Some(identity),
                name: compatibility_name,
                generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
                parameters: vec![],
                return_type: None,
                is_async: false,
                body: vec![],
                span,
            })],
            }
        };
        let project = HirProject {
            entry_module: "geometry".into(),
            modules: vec![
                make_module("geometry", first_id.clone()),
                make_module("physics", second_id.clone()),
            ],
            resolved_calls: vec![],
            resolved_function_references: vec![],
            resolved_local_types: vec![],
            bodies: vec![],
        };

        let mut backend = LLVMBackend::new();
        backend.register_hir_project_functions(&project);

        let first_symbol = backend.function_symbol_for_id(&first_id).unwrap();
        let second_symbol = backend.function_symbol_for_id(&second_id).unwrap();
        assert_ne!(first_symbol, second_symbol);
        assert_eq!(
            backend
                .function_identities_by_module_name
                .get(&(
                    "geometry".into(),
                    crate::module_system::mangle_function("geometry", "area"),
                )),
            Some(&first_id)
        );
        assert_eq!(
            backend
                .function_identities_by_module_name
                .get(&(
                    "physics".into(),
                    crate::module_system::mangle_function("physics", "area"),
                )),
            Some(&second_id)
        );
    }

    #[test]
    fn llvm_function_definition_uses_identity_selected_backend_symbol() {
        let span = crate::span::Span::new(0, 0);
        let identity = crate::hir::HirDefinitionId::new(
            "geometry",
            "area",
            crate::hir::HirDefinitionKind::Function,
        );
        let symbol = hir_function_backend_symbol(&identity);
        let statement = Statement::Function {
            name: "area".into(),
            generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
            parameters: vec![],
            return_type: None,
            body: vec![],
            is_async: false,
            foreign_abi: None,
            link_name: None,
            span,
        };
        let mut backend = LLVMBackend::new();
        backend.functions.insert(
            symbol.clone(),
            FunctionSig {
                params: vec![],
                ret: LlType::I64,
            },
        );

        backend
            .emit_function(&statement, "area", &symbol, Some(&identity))
            .unwrap();

        assert!(backend.module.contains(&format!(
            "define i64 @{}(",
            sanitize_symbol(&symbol)
        )));
        assert!(!backend.module.contains("define i64 @_Farea("));
    }


    #[test]
    fn project_function_signatures_are_registered_per_module_identity() {
        let span = crate::span::Span::new(0, 0);
        let geometry_id = crate::hir::HirDefinitionId::new(
            "geometry",
            "measure",
            crate::hir::HirDefinitionKind::Function,
        );
        let physics_id = crate::hir::HirDefinitionId::new(
            "physics",
            "measure",
            crate::hir::HirDefinitionKind::Function,
        );
        let function = |return_type: &str| Statement::Function {
            name: "measure".into(),
            generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
            parameters: vec![],
            return_type: Some(crate::ast::TypeAnnotation::parse(return_type).unwrap()),
            body: vec![],
            is_async: false,
            foreign_abi: None,
            link_name: None,
            span,
        };
        let program = Program {
            statements: vec![function("num"), function("bool")],
            span,
            modules: vec![
                crate::ast::ModuleInfo {
                    name: "geometry".into(),
                    path: "geometry.fusion".into(),
                    statement_start: 0,
                    statement_end: 1,
                    imports: vec![],
                    public_symbols: vec![],
                    private_symbols: vec![],
                },
                crate::ast::ModuleInfo {
                    name: "physics".into(),
                    path: "physics.fusion".into(),
                    statement_start: 1,
                    statement_end: 2,
                    imports: vec![],
                    public_symbols: vec![],
                    private_symbols: vec![],
                },
            ],
        };
        let mut backend = LLVMBackend::new();
        let hir_project = crate::hir::HirProject {
            entry_module: "geometry".into(),
            modules: vec![
                crate::hir::HirModule {
                    name: "geometry".into(),
                    path: "geometry.fusion".into(),
                    imports: vec![],
                    public_symbols: vec![],
                    local_public_symbols: vec![],
                    private_symbols: vec![],
                    statements: vec![crate::hir::HirStatement::Function(
                        crate::hir::HirFunction {
                            identity: Some(geometry_id.clone()),
                            name: "measure".into(),
                            generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
                            parameters: vec![],
                            return_type: None,
                            is_async: false,
                            body: vec![],
                            span,
                        },
                    )],
                },
                crate::hir::HirModule {
                    name: "physics".into(),
                    path: "physics.fusion".into(),
                    imports: vec![],
                    public_symbols: vec![],
                    local_public_symbols: vec![],
                    private_symbols: vec![],
                    statements: vec![crate::hir::HirStatement::Function(
                        crate::hir::HirFunction {
                            identity: Some(physics_id.clone()),
                            name: "measure".into(),
                            generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
                            parameters: vec![],
                            return_type: None,
                            is_async: false,
                            body: vec![],
                            span,
                        },
                    )],
                },
            ],
            resolved_calls: vec![],
            resolved_function_references: vec![],
            resolved_local_types: vec![],
            bodies: vec![],
        };
        backend.register_hir_project_functions(&hir_project);
        backend.collect_declarations(&program).unwrap();

        let geometry_symbol = backend.function_symbol_for_id(&geometry_id).unwrap();
        let physics_symbol = backend.function_symbol_for_id(&physics_id).unwrap();
        assert_eq!(
            backend.functions.get(geometry_symbol).unwrap().ret,
            LlType::I64
        );
        assert_eq!(
            backend.functions.get(physics_symbol).unwrap().ret,
            LlType::I1
        );
    }


    #[test]
    fn enum_callable_payload_constructor_stores_complete_callable_pair() {
        use crate::hir::{HirDefinitionId, HirDefinitionKind, HirType};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let enum_id = HirDefinitionId::new("callbacks", "Handler", HirDefinitionKind::Enum);
        let variant_id = HirDefinitionId::scoped(
            "callbacks",
            ["Handler".into()],
            "Apply",
            HirDefinitionKind::Variant,
        );
        backend
            .type_definition_ids
            .insert("callbacks_Handler".into(), enum_id.clone());
        backend
            .llvm_type_names_by_id
            .insert(enum_id, "%fusion.enum.handler".into());
        backend
            .enum_variant_definition_ids
            .insert(("callbacks_Handler".into(), "Apply".into()), variant_id.clone());
        backend
            .enum_variant_layout_names_by_id
            .insert(variant_id.clone(), "%fusion.variant.handler.apply".into());
        backend
            .enum_variant_discriminants_by_id
            .insert(variant_id.clone(), 0);
        backend.enum_payloads_by_id.insert(
            variant_id.clone(),
            vec![Type::Function(vec![Type::Num], Box::new(Type::Num))],
        );
        let signature = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        backend
            .callable_signatures_by_variant_payload
            .insert((variant_id, 0), signature.clone());
        backend.locals.insert(
            "callback".into(),
            (LlType::Callable, "%callback.slot".into()),
        );
        backend
            .callable_signatures_by_local
            .insert("callback".into(), signature);
        backend.emit_preamble();
        assert!(backend
            .module
            .contains("%fusion.variant.handler.apply = type { %FusionCallable }"));

        let expression = Expression::EnumConstructor {
            enum_name: "callbacks_Handler".into(),
            variant: "Apply".into(),
            arguments: vec![Expression::Identifier {
                name: "callback".into(),
                span: Span::new(0, 8),
            }],
            span: Span::new(0, 18),
        };
        let mut ir = String::new();
        backend.emit_expr(&expression, &mut ir).unwrap();
        assert!(ir.contains("store %FusionCallable"));
        assert!(ir.contains("store i32 0"));
        assert!(ir.contains("store ptr"));
    }

    #[test]
    fn enum_callable_payload_pattern_binding_restores_signature_for_indirect_call() {
        use crate::ast::{Pattern, PatternKind};
        use crate::hir::{HirDefinitionId, HirDefinitionKind, HirType};
        use crate::span::Span;

        let mut backend = LLVMBackend::new();
        let enum_id = HirDefinitionId::new("callbacks", "Handler", HirDefinitionKind::Enum);
        let variant_id = HirDefinitionId::scoped(
            "callbacks",
            ["Handler".into()],
            "Apply",
            HirDefinitionKind::Variant,
        );
        backend
            .type_definition_ids
            .insert("callbacks_Handler".into(), enum_id);
        backend
            .llvm_type_names_by_id
            .insert(
                HirDefinitionId::new("callbacks", "Handler", HirDefinitionKind::Enum),
                "%fusion.enum.handler".into(),
            );
        backend
            .enum_variant_definition_ids
            .insert(("callbacks_Handler".into(), "Apply".into()), variant_id.clone());
        backend
            .enum_variant_layout_names_by_id
            .insert(variant_id.clone(), "%fusion.variant.handler.apply".into());
        backend
            .enum_variant_discriminants_by_id
            .insert(variant_id.clone(), 0);
        backend.enum_payloads_by_id.insert(
            variant_id.clone(),
            vec![Type::Function(vec![Type::Num], Box::new(Type::Num))],
        );
        let signature = HirType::Function {
            parameters: vec![HirType::Num],
            return_type: Box::new(HirType::Num),
        };
        backend
            .callable_signatures_by_variant_payload
            .insert((variant_id, 0), signature.clone());

        let pattern = Pattern {
            kind: PatternKind::Variant {
                name: "callbacks_Handler::Apply".into(),
                bindings: vec![Pattern {
                    kind: PatternKind::Identifier("callback".into()),
                    span: Span::new(10, 18),
                }],
            },
            span: Span::new(0, 19),
        };
        let mut ir = String::new();
        backend
            .emit_hir_pattern_test(
                &pattern,
                &Type::Enum("callbacks_Handler".into()),
                "%handler.value",
                true,
                "pattern.ok",
                "pattern.fail",
                &mut ir,
            )
            .unwrap();

        assert!(ir.contains("load %FusionCallable"));
        assert_eq!(
            backend.callable_signatures_by_local.get("callback"),
            Some(&signature)
        );
        assert_eq!(backend.locals.get("callback").map(|entry| entry.0), Some(LlType::Callable));
        backend
            .emit_indirect_callable_call(
                "callback",
                &[Expression::Number {
                    value: 9,
                    span: Span::new(20, 21),
                }],
                &mut ir,
            )
            .unwrap();
        assert!(ir.contains("call i64"));
    }

    #[test]
    fn hir_project_registration_records_enum_callable_payload_signatures() {
        use crate::hir::{
            HirDefinitionId, HirDefinitionKind, HirEnumVariant, HirModule, HirProject,
            HirStatement, HirType, HirTypeAnnotation,
        };
        use crate::span::Span;

        let variant_id = HirDefinitionId::scoped(
            "callbacks",
            ["Handler".into()],
            "Apply",
            HirDefinitionKind::Variant,
        );
        let span = Span::new(0, 10);
        let project = HirProject {
            entry_module: "callbacks".into(),
            modules: vec![HirModule {
                name: "callbacks".into(),
                path: "callbacks.fusion".into(),
                imports: vec![],
                public_symbols: vec![],
                local_public_symbols: vec![],
                private_symbols: vec![],
                statements: vec![HirStatement::Enum {
                    identity: Some(HirDefinitionId::new(
                        "callbacks",
                        "Handler",
                        HirDefinitionKind::Enum,
                    )),
                    name: "Handler".into(),
                    generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
                    variants: vec![HirEnumVariant {
                        identity: Some(variant_id.clone()),
                        name: "Apply".into(),
                        fields: vec![HirTypeAnnotation::parse("fn(num) -> num")],
                        span,
                    }],
                    span,
                }],
            }],
            resolved_calls: vec![],
            resolved_function_references: vec![],
            resolved_local_types: vec![],
            bodies: vec![],
        };

        let mut backend = LLVMBackend::new();
        backend.register_hir_project_functions(&project);
        assert_eq!(
            backend
                .callable_signatures_by_variant_payload
                .get(&(variant_id, 0)),
            Some(&HirType::Function {
                parameters: vec![HirType::Num],
                return_type: Box::new(HirType::Num),
            })
        );
    }


    #[test]
    fn callable_array_storage_and_indexing_preserve_both_callable_pointers() {
        let signature = crate::hir::HirType::Function {
            parameters: vec![crate::hir::HirType::Num],
            return_type: Box::new(crate::hir::HirType::Num),
        };
        let mut backend = LLVMBackend::new();
        backend.locals.insert("first".into(), (LlType::Callable, "%first.slot".into()));
        backend.locals.insert("second".into(), (LlType::Callable, "%second.slot".into()));
        backend.callable_signatures_by_local.insert("first".into(), signature.clone());
        backend.callable_signatures_by_local.insert("second".into(), signature.clone());

        let array_literal = Expression::Array {
            elements: vec![
                Expression::Identifier { name: "first".into(), span: crate::span::Span::new(1, 6) },
                Expression::Identifier { name: "second".into(), span: crate::span::Span::new(8, 14) },
            ],
            span: crate::span::Span::new(0, 15),
        };
        let mut construction = String::new();
        let _array_value = backend.emit_expr(&array_literal, &mut construction)
            .expect("homogeneous callable array should lower");
        assert_eq!(construction.matches("call ptr @fusion_heap_alloc(i64 16)").count(), 2);
        assert!(construction.contains("store %FusionCallable"));
        assert!(construction.contains("ptrtoint ptr"));

        backend.locals.insert("callbacks".into(), (LlType::Ptr, "%callbacks.slot".into()));
        backend.locals.insert("index".into(), (LlType::I64, "%index.slot".into()));
        backend.array_types.insert(
            "callbacks".into(),
            Type::Function(vec![Type::Num], Box::new(Type::Num)),
        );
        let index_expression = Expression::Index {
            array: Box::new(Expression::Identifier {
                name: "callbacks".into(),
                span: crate::span::Span::new(20, 29),
            }),
            index: Box::new(Expression::Identifier {
                name: "index".into(),
                span: crate::span::Span::new(30, 35),
            }),
            span: crate::span::Span::new(20, 32),
        };
        let mut indexing = String::new();
        let indexed = backend.emit_expr(&index_expression, &mut indexing)
            .expect("callable array indexing should restore the pair");
        assert!(indexing.contains("inttoptr i64"));
        assert!(indexing.contains("load %FusionCallable"));
        assert_eq!(backend.expr_type(&index_expression), LlType::Callable);
        backend.remember_callable_signature_for_local("selected", &index_expression);
        assert_eq!(backend.callable_signatures_by_local.get("selected"), Some(&signature));
        assert!(indexed.starts_with("%t"));

        backend.locals.insert("selected".into(), (LlType::Callable, "%selected.slot".into()));
        let mut invocation = String::new();
        backend.emit_indirect_callable_call(
            "selected",
            &[Expression::Number { value: 42, span: crate::span::Span::new(40, 42) }],
            &mut invocation,
        ).expect("indexed callable should remain indirectly callable");
        assert!(invocation.contains("load %FusionCallable, ptr %selected.slot"));
        assert!(invocation.contains("ptr %t"));
        assert!(invocation.contains("i64 42"));
    }

    #[test]
    fn callable_array_foreach_binding_preserves_signature_inside_loop_scope() {
        let mut backend = LLVMBackend::new();
        let outer_signature = crate::hir::HirType::Function {
            parameters: vec![],
            return_type: Box::new(crate::hir::HirType::Num),
        };
        backend.locals.insert("callback".into(), (LlType::Callable, "%outer.callback.slot".into()));
        backend.callable_signatures_by_local.insert("callback".into(), outer_signature.clone());
        backend.locals.insert("callbacks".into(), (LlType::Ptr, "%callbacks.slot".into()));
        backend.array_types.insert(
            "callbacks".into(),
            Type::Function(vec![Type::Num], Box::new(Type::Num)),
        );
        let iterable = Expression::Identifier {
            name: "callbacks".into(),
            span: crate::span::Span::new(0, 9),
        };
        let call = Expression::Call {
            name: "callback".into(),
            arguments: vec![Expression::Number { value: 7, span: crate::span::Span::new(20, 21) }],
            generic_arguments: vec![],
            span: crate::span::Span::new(10, 22),
        };
        let body = vec![Statement::Call { expression: call, span: crate::span::Span::new(10, 22) }];
        let mut output = String::new();
        backend.emit_for_each("callback", &iterable, &body, &mut output)
            .expect("foreach should bind and invoke callable elements");
        assert!(output.contains("load %FusionCallable"));
        assert!(output.contains("call i64 %t"));
        assert!(output.contains("ptr %t"));
        assert_eq!(backend.callable_signatures_by_local.get("callback"), Some(&outer_signature));
        assert_eq!(backend.locals.get("callback").map(|entry| entry.1.as_str()), Some("%outer.callback.slot"));
    }


    #[test]
    fn hir_callable_arrays_box_complete_callable_pairs() {
        use crate::hir::{HirExpression, HirLocalId, HirLocalReference};
        let expression = HirExpression::Array(vec![
            HirExpression::Identifier { name: "first".into(), span: None },
            HirExpression::Identifier { name: "second".into(), span: None },
        ]);
        let refs = vec![
            HirLocalReference { path: vec![0], local: HirLocalId(1) },
            HirLocalReference { path: vec![1], local: HirLocalId(2) },
        ];
        let slots = HashMap::from([
            (HirLocalId(1), (LlType::Callable, "%first.slot".into())),
            (HirLocalId(2), (LlType::Callable, "%second.slot".into())),
        ]);
        let mut backend = LLVMBackend::new();
        let mut output = String::new();
        backend.emit_hir_scalar_expr(&expression, &[], &refs, &[], &slots, &mut output)
            .expect("HIR arrays should box callable pairs");
        assert_eq!(output.matches("call ptr @fusion_heap_alloc(i64 16)").count(), 2);
        assert_eq!(output.matches("store %FusionCallable").count(), 2);
        assert_eq!(output.matches("ptrtoint ptr").count(), 2);
    }

}
