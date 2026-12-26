//contents of type_checker.rs

/*
Type checker — verifies that operations are type-correct
The type checker determines whether the program uses values in ways allowed
by the language's type rules.

For example:
let x = 10 + 20;

If both integers support addition, this is valid.

The type checker may also need to:
- Resolve variable names and their types.
- Check function arguments and return values.
- Verify that conditions are booleans.
- Check generic types and type constraints.
- Report incompatible types.
*/

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::errors::FusionError;
use crate::span::Span;
use crate::type_expr::TypeExpr;
use crate::types::{EnumDefinition, EnumVariantDefinition, StructDefinition, Type};
use crate::wide_int::{IntKind, WideInt};

#[derive(Debug, Clone)]
pub struct VariableInfo {
    pub ty: Type,
    pub mutable: bool,
}

#[derive(Debug, Clone)]
pub struct FunctionType {
    pub parameters: Vec<Type>,
    pub return_type: Type,
    pub generic_parameters: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct MethodImplCandidate {
    pub target_pattern: Type,
    /// Trait arguments distinguish implementations of the same generic trait
    /// for the same receiver. Inherent methods have no trait arguments.
    pub trait_argument_patterns: Vec<Type>,
    pub is_trait_impl: bool,
    pub signature: FunctionType,
    pub impl_generic_parameters: Vec<String>,
    /// The method's own generic parameters (declared on the method, not supplied by the impl),
    /// taken from the declaration's generic-parameter metadata.
    pub own_generic_parameters: Vec<String>,
}

/// A trait implementation indexed by both its target type and its applied trait arguments.
/// The combined pattern is used for coherence checks, so `Convert<string>` and
/// `Convert<number>` are distinct implementations while overlapping generic patterns conflict.
#[derive(Debug, Clone)]
pub struct TraitImplCandidate {
    pub target_pattern: Type,
    pub trait_argument_patterns: Vec<Type>,
    pub impl_generic_parameters: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TypeEnvironment {
    pub scopes: Vec<HashMap<String, VariableInfo>>,
    pub functions: HashMap<String, FunctionType>,
    /// Foreign declarations retained with their validated C ABI signatures.
    pub foreign_functions: HashSet<String>,
    pub foreign_signatures: HashMap<String, crate::foreign::ForeignFunctionDecl>,
    pub structs: HashMap<String, StructDefinition>,
    pub enums: HashMap<String, EnumDefinition>,
    /// Authoritative project definitions indexed by stable HIR declaration ID.
    pub structs_by_id: HashMap<crate::hir::HirDefinitionId, StructDefinition>,
    pub enums_by_id: HashMap<crate::hir::HirDefinitionId, EnumDefinition>,
    pub methods: HashMap<(String, String), FunctionType>,
    /// Generic parameter names from each impl target, keyed by receiver symbol and method.
    /// This preserves renamed impl parameters (for example `impl Stack<Item>`) so
    /// they can be mapped to the receiver's concrete type arguments at call sites.
    pub method_impl_generic_parameters: HashMap<(String, String), Vec<String>>,
    /// Method-owned generic names, sourced from C1.1 parameter-origin metadata.
    pub method_own_generic_parameters: HashMap<(String, String), Vec<String>>,
    /// Structured semantic target pattern for each impl method, e.g.
    /// `Container<Option<T>>`; call sites unify this against the concrete receiver.
    pub method_impl_target_types: HashMap<(String, String), Type>,
    /// All non-overlapping specialized implementations for each nominal method.
    pub method_impl_candidates: HashMap<(String, String), Vec<MethodImplCandidate>>,
    /// Project method signatures keyed by the receiver's stable declaration ID.
    /// The string-keyed map above remains a compatibility path for standalone programs.
    pub methods_by_id: HashMap<(crate::hir::HirDefinitionId, String), FunctionType>,
    /// Selected method declaration identity per lowered receiver symbol/name.
    /// Inherent methods win over trait-provided methods, matching HIR resolution.
    pub method_definition_ids: HashMap<(String, String), crate::hir::HirDefinitionId>,
    pub traits: HashMap<String, Vec<TraitMethod>>,
    /// Generic parameters declared by each trait, in declaration order.
    pub trait_generic_parameters: HashMap<String, Vec<String>>,
    /// Trait impl coherence candidates, keyed by trait symbol.
    pub trait_impl_candidates: HashMap<String, Vec<TraitImplCandidate>>,
    /// Project trait declarations keyed by stable HIR identity.
    pub traits_by_id: HashMap<crate::hir::HirDefinitionId, Vec<TraitMethod>>,
    pub trait_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    /// Traits requested by `#[derive(...)]`; their generated methods share the ordinary method-signature table.
    pub derived_traits: HashMap<String, HashSet<String>>,
    /// Authoritative source identities for project nominal types. The string keys
    /// are compatibility-AST symbols only; equality is decided by these HIR IDs.
    pub nominal_type_ids: HashMap<String, crate::hir::HirDefinitionId>,
}

#[derive(Debug, Clone)]
struct FunctionContext {
    declared_return_type: Option<Type>,
    inferred_return_type: Option<Type>,
    has_return: bool,
}

pub struct TypeChecker {
    pub environment: TypeEnvironment,
    current_function: Option<FunctionContext>,
    /// Symbol of the function whose body is being checked; function values resolve relative to it.
    current_function_symbol: Option<String>,
    /// Generic type variables visible at the current source function body.
    current_generic_parameters: Vec<String>,
    loop_depth: usize,
}

fn foreign_integer_literal_value(expression: &Expression) -> Option<i128> {
    match expression {
        Expression::Number { value, .. } => Some(*value as i128),
        Expression::WideNumber { value, .. } => i128::try_from(*value).ok(),
        Expression::Unary {
            operator: UnaryOperator::Negate,
            expression,
            ..
        } => foreign_integer_literal_value(expression)?.checked_neg(),
        _ => None,
    }
}

impl TypeChecker {
    pub fn new() -> Self {
        let mut functions = HashMap::new();

        functions.insert(
            "input".to_string(),
            FunctionType {
                parameters: Vec::new(),
                return_type: Type::String,
                generic_parameters: Vec::new(),
            },
        );
        functions.insert(
            "open".to_string(),
            FunctionType {
                parameters: vec![Type::String],
                return_type: Type::File,
                generic_parameters: Vec::new(),
            },
        );
        functions.insert(
            "print".to_string(),
            FunctionType {
                parameters: vec![Type::Unknown],
                return_type: Type::Void,
                generic_parameters: Vec::new(),
            },
        );
        functions.insert(
            "array".to_string(),
            FunctionType {
                parameters: vec![],
                return_type: Type::Array(Box::new(Type::Unknown)),
                generic_parameters: Vec::new(),
            },
        );
        functions.insert(
            "hashmap".to_string(),
            FunctionType {
                parameters: vec![],
                return_type: Type::HashMap(Box::new(Type::Unknown), Box::new(Type::Unknown)),
                generic_parameters: Vec::new(),
            },
        );
        functions.insert(
            "iterator".to_string(),
            FunctionType {
                parameters: vec![Type::Array(Box::new(Type::Unknown))],
                return_type: Type::Iterator(Box::new(Type::Unknown)),
                generic_parameters: Vec::new(),
            },
        );
        let mut builtins: Vec<(&str, Vec<Type>, Type)> = vec![
            ("args", vec![], Type::Array(Box::new(Type::String))),
            ("read_file", vec![Type::String], Type::String),
            ("write_file", vec![Type::String, Type::String], Type::Void),
            ("file_exists", vec![Type::String], Type::Bool),
            ("remove_file", vec![Type::String], Type::Void),
            ("create_dir", vec![Type::String], Type::Void),
            (
                "list_dir",
                vec![Type::String],
                Type::Array(Box::new(Type::String)),
            ),
            ("sleep_ms", vec![Type::Num], Type::Void),
            ("now_ms", vec![], Type::Num),
            ("unix_time", vec![], Type::Num),
            ("date_utc", vec![Type::Num], Type::String),
            ("random_int", vec![Type::Num, Type::Num], Type::Num),
            ("random_float", vec![], Type::Float),
            (
                "process_run",
                vec![Type::String, Type::Array(Box::new(Type::String))],
                Type::Num,
            ),
            ("system", vec![], Type::String),
            ("cwd", vec![], Type::String),
            (
                "env_get",
                vec![Type::String],
                Type::Option(Box::new(Type::String)),
            ),
            (
                "tcp_connect",
                vec![Type::String, Type::Num],
                Type::TcpStream,
            ),
            ("serialize", vec![Type::Unknown], Type::String),
            ("__fusion_derive_debug", vec![Type::Unknown], Type::String),
            (
                "__fusion_derive_eq",
                vec![Type::Unknown, Type::Unknown],
                Type::Bool,
            ),
            ("deserialize", vec![Type::String], Type::Unknown),
            (
                "format",
                vec![Type::String, Type::Array(Box::new(Type::Unknown))],
                Type::String,
            ),
            ("hex_encode", vec![Type::String], Type::String),
            ("hex_decode", vec![Type::String], Type::String),
            ("base64_encode", vec![Type::String], Type::String),
            ("base64_decode", vec![Type::String], Type::String),
            ("log_debug", vec![Type::Unknown], Type::Void),
            ("log_info", vec![Type::Unknown], Type::Void),
            ("log_warn", vec![Type::Unknown], Type::Void),
            ("log_error", vec![Type::Unknown], Type::Void),
        ];
        builtins.extend(crate::stdlib_ext::signatures());
        for (name, parameters, return_type) in builtins {
            functions.insert(
                name.into(),
                FunctionType {
                    parameters,
                    return_type,
                    generic_parameters: Vec::new(),
                },
            );
        }

        Self {
            environment: TypeEnvironment {
                scopes: vec![HashMap::new()],
                functions,
                foreign_functions: HashSet::new(),
                foreign_signatures: HashMap::new(),
                structs: HashMap::new(),
                enums: HashMap::new(),
                structs_by_id: HashMap::new(),
                enums_by_id: HashMap::new(),
                methods: HashMap::new(),
                method_impl_generic_parameters: HashMap::new(),
                method_own_generic_parameters: HashMap::new(),
                method_impl_target_types: HashMap::new(),
                method_impl_candidates: HashMap::new(),
                methods_by_id: HashMap::new(),
                method_definition_ids: HashMap::new(),
                traits: HashMap::new(),
                trait_generic_parameters: HashMap::new(),
                trait_impl_candidates: HashMap::new(),
                traits_by_id: HashMap::new(),
                trait_definition_ids: HashMap::new(),
                derived_traits: HashMap::new(),
                nominal_type_ids: HashMap::new(),
            },
            current_function: None,
            current_function_symbol: None,
            current_generic_parameters: Vec::new(),
            loop_depth: 0,
        }
    }

    // ---------------------------------------------------------------------
    // Scope management
    // ---------------------------------------------------------------------

    fn push_scope(&mut self) {
        self.environment.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        if self.environment.scopes.len() > 1 {
            self.environment.scopes.pop();
        }
    }

    fn declare_variable(
        &mut self,
        name: String,
        ty: Type,
        mutable: bool,
        span: Span,
    ) -> Result<(), FusionError> {
        let scope = self
            .environment
            .scopes
            .last_mut()
            .expect("type checker always has a root scope");

        if scope.contains_key(&name) {
            return Err(FusionError::Syntax {
                message: format!("Variable '{}' is already declared in this scope", name),
                span,
            });
        }

        scope.insert(name, VariableInfo { ty, mutable });

        Ok(())
    }

    fn lookup_variable(&self, name: &str) -> Option<&VariableInfo> {
        for scope in self.environment.scopes.iter().rev() {
            if let Some(info) = scope.get(name) {
                return Some(info);
            }
        }

        None
    }

    fn set_variable_type(&mut self, name: &str, ty: Type) {
        for scope in self.environment.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(name) {
                info.ty = ty;
                return;
            }
        }
    }

    /// The type of a `match` expression's result: the arms' value types unified. `Unknown` (for
    /// example from a `?`) adopts the other arm's type, `Option`/`Array`/`Result` unify their
    /// element types, and otherwise one arm type must be assignable to the other. `None` means
    /// the arms disagree.
    fn unify_match_arm_types(&self, current: &Type, arm: &Type) -> Option<Type> {
        if *current == Type::Unknown {
            return Some(arm.clone());
        }
        if *arm == Type::Unknown || current == arm {
            return Some(current.clone());
        }
        match (current, arm) {
            (Type::Option(a), Type::Option(b)) => self
                .unify_match_arm_types(a, b)
                .map(|inner| Type::Option(Box::new(inner))),
            (Type::Array(a), Type::Array(b)) => self
                .unify_match_arm_types(a, b)
                .map(|inner| Type::Array(Box::new(inner))),
            (Type::Result(ok_a, err_a), Type::Result(ok_b, err_b)) => {
                let ok = self.unify_match_arm_types(ok_a, ok_b)?;
                let err = self.unify_match_arm_types(err_a, err_b)?;
                Some(Type::Result(Box::new(ok), Box::new(err)))
            }
            _ => {
                if self.types_compatible(current, arm) {
                    Some(current.clone())
                } else if self.types_compatible(arm, current) {
                    Some(arm.clone())
                } else {
                    None
                }
            }
        }
    }

    /// Refine an inferred HashMap local after its first concrete insertion.
    /// Empty `hashmap()` values begin as `HashMap<Unknown, Unknown>`; the
    /// first insertion supplies the structural key/value types, including
    /// nested function signatures.
    fn refine_hashmap_local_type(
        &mut self,
        object: &Expression,
        key_type: &Type,
        value_type: &Type,
    ) {
        let Expression::Identifier { name, .. } = object else {
            return;
        };

        for scope in self.environment.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(name) {
                if let Type::HashMap(key, value) = &mut info.ty {
                    if **key == Type::Unknown && *key_type != Type::Unknown {
                        **key = key_type.clone();
                    }
                    if **value == Type::Unknown && *value_type != Type::Unknown {
                        **value = value_type.clone();
                    }
                }
                return;
            }
        }
    }

    // ---------------------------------------------------------------------
    // Error helpers
    // ---------------------------------------------------------------------

    fn unknown_variable(&self, name: &str, span: Span) -> FusionError {
        FusionError::UnknownVariable {
            name: name.to_string(),
            suggestion: None,
            span,
        }
    }

    fn type_mismatch(
        &self,
        expected: impl Into<String>,
        found: impl Into<String>,
        span: Span,
    ) -> FusionError {
        FusionError::TypeMismatch {
            expected: expected.into(),
            found: found.into(),
            span,
        }
    }

    fn invalid_operation(
        &self,
        left: impl Into<String>,
        operator: impl Into<String>,
        right: impl Into<String>,
        span: Span,
    ) -> FusionError {
        FusionError::InvalidOperation {
            left: left.into(),
            operator: operator.into(),
            right: right.into(),
            span,
        }
    }

    // ---------------------------------------------------------------------
    // Type utilities
    // ---------------------------------------------------------------------

    fn struct_definition(&self, symbol: &str) -> Option<&StructDefinition> {
        self.environment
            .nominal_type_ids
            .get(symbol)
            .and_then(|identity| self.environment.structs_by_id.get(identity))
            .or_else(|| self.environment.structs.get(symbol))
    }

    fn enum_definition(&self, symbol: &str) -> Option<&EnumDefinition> {
        self.environment
            .nominal_type_ids
            .get(symbol)
            .and_then(|identity| self.environment.enums_by_id.get(identity))
            .or_else(|| self.environment.enums.get(symbol))
    }

    fn method_signature(&self, receiver_symbol: &str, method_name: &str) -> Option<&FunctionType> {
        if let Some(identity) = self.environment.nominal_type_ids.get(receiver_symbol) {
            // Project code must not fall back to a flat method-name table: a
            // missing identity-keyed entry is a genuine unresolved method.
            return self
                .environment
                .methods_by_id
                .get(&(identity.clone(), method_name.to_string()));
        }
        self.environment
            .methods
            .get(&(receiver_symbol.to_string(), method_name.to_string()))
    }

    fn trait_methods(&self, trait_symbol: &str) -> Option<&Vec<TraitMethod>> {
        if let Some(identity) = self.environment.trait_definition_ids.get(trait_symbol) {
            return self.environment.traits_by_id.get(identity);
        }
        self.environment.traits.get(trait_symbol)
    }

    fn has_struct_definition(&self, symbol: &str) -> bool {
        self.struct_definition(symbol).is_some()
    }

    fn has_enum_definition(&self, symbol: &str) -> bool {
        self.enum_definition(symbol).is_some()
    }

    fn types_compatible(&self, expected: &Type, found: &Type) -> bool {
        // For project nominal types, compare declaration identity before looking
        // at compatibility-AST spellings. This is the semantic authority; the
        // mangled names are retained only for legacy declaration/body lookup.
        match (expected, found) {
            (Type::Struct(expected_name), Type::Struct(found_name))
            | (Type::Enum(expected_name), Type::Enum(found_name)) => {
                match (
                    self.environment.nominal_type_ids.get(expected_name),
                    self.environment.nominal_type_ids.get(found_name),
                ) {
                    (Some(expected_id), Some(found_id)) => return expected_id == found_id,
                    _ => {}
                }
            }
            (Type::Applied(expected_constructor, expected_arguments),
             Type::Applied(found_constructor, found_arguments)) => {
                if expected_arguments.len() != found_arguments.len()
                    || !self.types_compatible(expected_constructor, found_constructor)
                {
                    return false;
                }
                return expected_arguments.iter().zip(found_arguments)
                    .all(|(expected, found)| self.types_compatible(expected, found));
            }
            // Until constructor expressions infer their generic arguments (Stage 1C.3),
            // allow their nominal result to satisfy an applied expected type. Two applied
            // types are still compared argument-by-argument above.
            (Type::Applied(expected_constructor, _), found_constructor)
                if matches!(found_constructor, Type::Struct(_) | Type::Enum(_)) =>
            {
                return self.types_compatible(expected_constructor, found_constructor);
            }
            (expected_constructor, Type::Applied(found_constructor, _))
                if matches!(expected_constructor, Type::Struct(_) | Type::Enum(_)) =>
            {
                return self.types_compatible(expected_constructor, found_constructor);
            }
            _ => {}
        }

        if expected == found {
            return true;
        }

        match (expected, found) {
            // Unknown can stand for any concrete type.
            (Type::Unknown, _) | (_, Type::Unknown) => true,
            // Fixed-width numeric annotations share the interpreter's integer / float
            // runtime representation, but retain their declared type for checking.
            (Type::Num, Type::Generic(name)) | (Type::Generic(name), Type::Num)
                if Self::is_fixed_integer_name(name) =>
            {
                true
            }
            (Type::Float, Type::Generic(name)) | (Type::Generic(name), Type::Float)
                if matches!(name.as_str(), "f32" | "f64") =>
            {
                true
            }
            (Type::Generic(a), Type::Generic(b))
                if (Self::is_fixed_integer_name(a) && Self::is_fixed_integer_name(b))
                    || (matches!(a.as_str(), "f32" | "f64")
                        && matches!(b.as_str(), "f32" | "f64")) =>
            {
                true
            }

            // Array element types must be compatible.
            (Type::Tuple(a), Type::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| self.types_compatible(x, y))
            }
            (Type::Array(expected_inner), Type::Array(found_inner)) => {
                self.types_compatible(expected_inner, found_inner)
            }

            // Iterator element types must be compatible.
            (Type::Iterator(expected_inner), Type::Iterator(found_inner)) => {
                self.types_compatible(expected_inner, found_inner)
            }

            // Hash map key/value types must both be compatible.
            (
                Type::HashMap(expected_key, expected_value),
                Type::HashMap(found_key, found_value),
            ) => {
                self.types_compatible(expected_key, found_key)
                    && self.types_compatible(expected_value, found_value)
            }

            // Option element types must be compatible.
            (Type::Option(expected_inner), Type::Option(found_inner)) => {
                self.types_compatible(expected_inner, found_inner)
            }

            // Result<T, E>.
            (Type::Result(expected_ok, expected_err), Type::Result(found_ok, found_err)) => {
                self.types_compatible(expected_ok, found_ok)
                    && self.types_compatible(expected_err, found_err)
            }

            // Task<T>.
            (Type::Task(expected_inner), Type::Task(found_inner)) => {
                self.types_compatible(expected_inner, found_inner)
            }
            (
                Type::Function(expected_parameters, expected_return),
                Type::Function(found_parameters, found_return),
            ) => {
                if expected_parameters.len() != found_parameters.len() {
                    return false;
                }
                let mut substitutions = HashMap::new();
                for (expected, found) in expected_parameters.iter().zip(found_parameters) {
                    if !Self::unify_function_value_type(found, expected, &mut substitutions) {
                        return false;
                    }
                }
                let specialized_return = self.substitute_generic_type(found_return, &substitutions);
                self.types_compatible(expected_return, &specialized_return)
                    && expected_parameters.iter().zip(found_parameters).all(|(expected, found)| {
                        let specialized_found = self.substitute_generic_type(found, &substitutions);
                        self.types_compatible(expected, &specialized_found)
                    })
            }

            _ => false,
        }
    }

    fn numeric_type(&self, ty: &Type) -> bool {
        matches!(ty, Type::Num | Type::Float | Type::Unknown)
            || matches!(ty, Type::Generic(name) if Self::is_fixed_integer_name(name) || matches!(name.as_str(), "f32" | "f64"))
    }

    fn is_fixed_integer_name(name: &str) -> bool {
        matches!(
            name,
            "i8" | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "isize"
                | "usize"
        )
    }

    fn integer_type(ty: &Type) -> bool {
        matches!(ty, Type::Num | Type::Unknown)
            || matches!(ty, Type::Generic(name) if Self::is_fixed_integer_name(name))
    }

    fn float_type(ty: &Type) -> bool {
        match ty {
            Type::Float => true,
            Type::Generic(name) => matches!(name.as_str(), "f32" | "f64"),
            _ => false,
        }
    }

    /// Convert a written type to a semantic `Type`.
    ///
    /// All type spellings go through `TypeExpr`, so there is exactly one place that knows the
    /// type grammar and exactly one place (`convert_type_expr`) that gives it meaning.
    #[cfg(test)]
    fn convert_type(&self, name: &str, span: Span) -> Result<Type, FusionError> {
        self.convert_type_spelling(name, &[], false, span)
    }

    /// Like `convert_type`, additionally resolving the enclosing declaration's generic
    /// parameters and `Self` (the latter stays unchecked, as before).
    #[cfg(test)]
    fn convert_type_with_generics(
        &self,
        name: &str,
        generic_parameters: &[String],
        span: Span,
    ) -> Result<Type, FusionError> {
        self.convert_type_spelling(name, generic_parameters, true, span)
    }

    #[cfg(test)]
    fn convert_type_spelling(
        &self,
        name: &str,
        generic_parameters: &[String],
        allow_self: bool,
        span: Span,
    ) -> Result<Type, FusionError> {
        // String conversion remains only at non-AST compatibility boundaries (for example,
        // HIR metadata and explicit conversion expressions). AST annotations use the direct
        // TypeAnnotation conversion helpers below.
        match TypeExpr::parse(name) {
            Ok(expr) => self.convert_type_expr(&expr, generic_parameters, allow_self, span),
            Err(error) => Err(FusionError::Syntax {
                message: format!("Invalid type '{}': {}", name, error),
                span,
            }),
        }
    }

    fn convert_annotation(
        &self,
        annotation: &TypeAnnotation,
        span: Span,
    ) -> Result<Type, FusionError> {
        self.convert_type_expr(&annotation.expression, &[], false, span)
    }

    fn convert_annotation_with_generics(
        &self,
        annotation: &TypeAnnotation,
        generic_parameters: &[String],
        span: Span,
    ) -> Result<Type, FusionError> {
        self.convert_type_expr(&annotation.expression, generic_parameters, true, span)
    }

    fn convert_type_expr(
        &self,
        expr: &TypeExpr,
        generic_parameters: &[String],
        allow_self: bool,
        span: Span,
    ) -> Result<Type, FusionError> {
        match expr {
            TypeExpr::OpaquePointer => Ok(Type::Generic("*opaque".to_string())),
            // `&T` is a read-only borrow and checks as `T`. Mutable references need aliasing
            // semantics (mutation visible to the owner) and are rejected until they exist.
            TypeExpr::Reference { mutable, inner } => {
                if *mutable {
                    Err(FusionError::Syntax {
                        message: "Mutable references (`&mut T`) are only supported as function parameters; use `&T` for a read-only borrow".into(),
                        span,
                    })
                } else {
                    self.convert_type_expr(inner, generic_parameters, allow_self, span)
                }
            }
            TypeExpr::Array(inner) => Ok(Type::Array(Box::new(self.convert_type_expr(
                inner,
                generic_parameters,
                allow_self,
                span,
            )?))),
            TypeExpr::Tuple(items) => {
                if items.len() < 2 {
                    return Err(FusionError::Syntax {
                        message: "Tuple types require at least two elements".into(),
                        span,
                    });
                }
                let mut converted = Vec::with_capacity(items.len());
                for item in items {
                    converted.push(self.convert_type_expr(
                        item,
                        generic_parameters,
                        allow_self,
                        span,
                    )?);
                }
                Ok(Type::Tuple(converted))
            }
            TypeExpr::Function { params, ret } => {
                let mut converted = Vec::with_capacity(params.len());
                for param in params {
                    converted.push(self.convert_type_expr(
                        param,
                        generic_parameters,
                        allow_self,
                        span,
                    )?);
                }
                Ok(Type::Function(
                    converted,
                    Box::new(self.convert_type_expr(ret, generic_parameters, allow_self, span)?),
                ))
            }
            TypeExpr::Named { name, args } => {
                self.convert_named_type(expr, name, args, generic_parameters, allow_self, span)
            }
        }
    }

    fn convert_named_type(
        &self,
        expr: &TypeExpr,
        name: &str,
        args: &[TypeExpr],
        generic_parameters: &[String],
        allow_self: bool,
        span: Span,
    ) -> Result<Type, FusionError> {
        if args.is_empty() {
            if allow_self && name == "Self" {
                return Ok(Type::Unknown);
            }
            if generic_parameters.iter().any(|parameter| parameter == name) {
                return Ok(Type::Generic(name.to_string()));
            }
            return match name {
                "num" => Ok(Type::Num),
                "float" => Ok(Type::Float),
                "i8" | "i16" | "i32" | "i64" | "i128" | "u8" | "u16" | "u32" | "u64" | "u128"
                | "isize" | "usize" | "f32" | "f64" => Ok(Type::Generic(name.to_string())),
                "bool" => Ok(Type::Bool),
                "string" => Ok(Type::String),
                "void" => Ok(Type::Void),
                "File" => Ok(Type::File),
                "TcpStream" => Ok(Type::TcpStream),
                "unknown" => Ok(Type::Unknown),
                _ if self.environment.structs.contains_key(name) => {
                    let definition = &self.environment.structs[name];
                    if !definition.generic_parameters.is_empty() {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Generic struct '{}' requires {} type arguments",
                                name, definition.generic_parameters.len()
                            ),
                            span,
                        });
                    }
                    Ok(Type::Struct(name.to_string()))
                }
                _ if self.environment.enums.contains_key(name) => {
                    let definition = &self.environment.enums[name];
                    if !definition.generic_parameters.is_empty() {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Generic enum '{}' requires {} type arguments",
                                name, definition.generic_parameters.len()
                            ),
                            span,
                        });
                    }
                    Ok(Type::Enum(name.to_string()))
                }
                _ => Err(FusionError::Syntax {
                    message: format!("Unknown type '{}'", name),
                    span,
                }),
            };
        }

        let convert_arg = |arg: &TypeExpr| -> Result<Type, FusionError> {
            self.convert_type_expr(arg, generic_parameters, allow_self, span)
        };

        match (name, args.len()) {
            ("Array", 1) => Ok(Type::Array(Box::new(convert_arg(&args[0])?))),
            ("Iterator", 1) => Ok(Type::Iterator(Box::new(convert_arg(&args[0])?))),
            ("Option", 1) => Ok(Type::Option(Box::new(convert_arg(&args[0])?))),
            ("Task", 1) => Ok(Type::Task(Box::new(convert_arg(&args[0])?))),
            ("HashMap", 2) => Ok(Type::HashMap(
                Box::new(convert_arg(&args[0])?),
                Box::new(convert_arg(&args[1])?),
            )),
            ("Result", 2) => Ok(Type::Result(
                Box::new(convert_arg(&args[0])?),
                Box::new(convert_arg(&args[1])?),
            )),
            ("HashMap", _) => Err(FusionError::Syntax {
                message: "HashMap requires two type arguments".into(),
                span,
            }),
            ("Result", _) => Err(FusionError::Syntax {
                message: "Result requires two type arguments".into(),
                span,
            }),
            ("Array" | "Iterator" | "Option" | "Task", _) => Err(FusionError::Syntax {
                message: format!("{} requires one type argument", name),
                span,
            }),
            _ if self.environment.structs.contains_key(name) => {
                let definition = &self.environment.structs[name];
                if args.len() != definition.generic_parameters.len() {
                    return Err(FusionError::Syntax {
                        message: format!(
                            "Generic struct '{}' expects {} type arguments, found {}",
                            name, definition.generic_parameters.len(), args.len()
                        ),
                        span,
                    });
                }
                let constructor = Type::Struct(name.to_string());
                if args.is_empty() { Ok(constructor) }
                else { Ok(Type::Applied(Box::new(constructor), args.iter().map(convert_arg).collect::<Result<Vec<_>, _>>()?)) }
            }
            _ if self.environment.enums.contains_key(name) => {
                let definition = &self.environment.enums[name];
                if args.len() != definition.generic_parameters.len() {
                    return Err(FusionError::Syntax {
                        message: format!(
                            "Generic enum '{}' expects {} type arguments, found {}",
                            name, definition.generic_parameters.len(), args.len()
                        ),
                        span,
                    });
                }
                let constructor = Type::Enum(name.to_string());
                if args.is_empty() { Ok(constructor) }
                else { Ok(Type::Applied(Box::new(constructor), args.iter().map(convert_arg).collect::<Result<Vec<_>, _>>()?)) }
            }
            _ => Err(FusionError::Syntax {
                message: format!("Unknown type '{}'", expr),
                span,
            }),
        }
    }

    fn nominal_type_and_substitutions(&self, ty: &Type) -> Option<(String, HashMap<String, Type>)> {
        let (name, arguments) = match ty {
            Type::Struct(name) | Type::Enum(name) => (name.as_str(), &[][..]),
            Type::Applied(constructor, arguments) => match constructor.as_ref() {
                Type::Struct(name) | Type::Enum(name) => (name.as_str(), arguments.as_slice()),
                _ => return None,
            },
            _ => return None,
        };
        // Resolve through the identity-aware accessors so project declarations use
        // the same authoritative registry as field and method lookup.
        let parameters = self.struct_definition(name)
            .map(|definition| definition.generic_parameters.as_slice())
            .or_else(|| self.enum_definition(name).map(|definition| definition.generic_parameters.as_slice()))?;
        if !arguments.is_empty() && arguments.len() != parameters.len() {
            return None;
        }
        let substitutions = parameters.iter().zip(arguments.iter())
            .map(|(parameter, argument)| (parameter.clone(), argument.clone()))
            .collect();
        Some((name.to_string(), substitutions))
    }

    fn substitute_generic_type(&self, ty: &Type, substitutions: &HashMap<String, Type>) -> Type {
        match ty {
            Type::Generic(name) => substitutions
                .get(name)
                .cloned()
                .unwrap_or_else(|| ty.clone()),

            Type::Array(inner) => {
                Type::Array(Box::new(self.substitute_generic_type(inner, substitutions)))
            }

            // Tuple members can themselves contain generic parameters. Keep
            // substitution recursive here just as it is for arrays and nominal
            // applications; otherwise a field like `(T, Option<T>)` leaks `T`
            // into property access and method argument checking.
            Type::Tuple(items) => Type::Tuple(
                items
                    .iter()
                    .map(|item| self.substitute_generic_type(item, substitutions))
                    .collect(),
            ),

            Type::Iterator(inner) => {
                Type::Iterator(Box::new(self.substitute_generic_type(inner, substitutions)))
            }

            Type::HashMap(key, value) => Type::HashMap(
                Box::new(self.substitute_generic_type(key, substitutions)),
                Box::new(self.substitute_generic_type(value, substitutions)),
            ),

            Type::Option(inner) => {
                Type::Option(Box::new(self.substitute_generic_type(inner, substitutions)))
            }

            Type::Result(ok, error) => Type::Result(
                Box::new(self.substitute_generic_type(ok, substitutions)),
                Box::new(self.substitute_generic_type(error, substitutions)),
            ),

            Type::Task(inner) => {
                Type::Task(Box::new(self.substitute_generic_type(inner, substitutions)))
            }

            Type::Function(parameters, return_type) => Type::Function(
                parameters
                    .iter()
                    .map(|parameter| self.substitute_generic_type(parameter, substitutions))
                    .collect(),
                Box::new(self.substitute_generic_type(return_type, substitutions)),
            ),

            Type::Applied(constructor, arguments) => Type::Applied(
                Box::new(self.substitute_generic_type(constructor, substitutions)),
                arguments.iter().map(|argument| self.substitute_generic_type(argument, substitutions)).collect(),
            ),

            _ => ty.clone(),
        }
    }

    // ---------------------------------------------------------------------
    // Operator checking
    // ---------------------------------------------------------------------

    fn operator_name(operator: Operator) -> &'static str {
        match operator {
            Operator::Plus => "+",
            Operator::Minus => "-",
            Operator::Multiply => "*",
            Operator::Divide => "/",
            Operator::Equal => "==",
            Operator::NotEqual => "!=",
            Operator::Less => "<",
            Operator::LessEqual => "<=",
            Operator::Greater => ">",
            Operator::GreaterEqual => ">=",
            Operator::And => "<and>",
            Operator::Or => "<or>",
        }
    }

    fn unary_operator_name(operator: UnaryOperator) -> &'static str {
        match operator {
            UnaryOperator::Negate => "-",
            UnaryOperator::Not => "<not>",
            UnaryOperator::Deref => "*",
        }
    }

    fn check_binary_operator(
        &self,
        left: Type,
        operator: Operator,
        right: Type,
        span: Span,
    ) -> Result<Type, FusionError> {
        use Operator::*;

        let overload_name = match operator {
            Plus => Some("add"),
            Minus => Some("sub"),
            Multiply => Some("mul"),
            Divide => Some("div"),
            Equal => Some("eq"),
            NotEqual => Some("ne"),
            Less => Some("lt"),
            LessEqual => Some("le"),
            Greater => Some("gt"),
            GreaterEqual => Some("ge"),
            And | Or => None,
        };
        if let (Type::Struct(type_name), Some(method_name)) = (&left, overload_name) {
            let signature = self.method_signature(type_name, method_name).or_else(|| {
                if matches!(operator, NotEqual) {
                    self.method_signature(type_name, "eq")
                } else {
                    None
                }
            });
            if let Some(signature) = signature {
                if signature.parameters.len() != 2 {
                    return Err(FusionError::Syntax {
                        message: format!(
                            "operator method '{}.{}' must take self and one operand",
                            type_name, method_name
                        ),
                        span,
                    });
                }
                if !self.types_compatible(&signature.parameters[1], &right) {
                    return Err(self.type_mismatch(
                        signature.parameters[1].name(),
                        right.name(),
                        span,
                    ));
                }
                return Ok(signature.return_type.clone());
            }
        }

        match operator {
            Plus => {
                if left == Type::String && right == Type::String {
                    return Ok(Type::String);
                }

                if self.numeric_type(&left) && self.numeric_type(&right) {
                    if Self::float_type(&left) || Self::float_type(&right) {
                        return Ok(Type::Float);
                    }

                    return Ok(Type::Num);
                }

                Err(self.invalid_operation(
                    left.name(),
                    Self::operator_name(operator),
                    right.name(),
                    span,
                ))
            }

            Minus | Multiply | Divide => {
                if !self.numeric_type(&left) || !self.numeric_type(&right) {
                    return Err(self.invalid_operation(
                        left.name(),
                        Self::operator_name(operator),
                        right.name(),
                        span,
                    ));
                }

                if Self::float_type(&left) || Self::float_type(&right) {
                    Ok(Type::Float)
                } else {
                    Ok(Type::Num)
                }
            }

            Equal | NotEqual => {
                if self.types_compatible(&left, &right) {
                    Ok(Type::Bool)
                } else {
                    Err(self.invalid_operation(
                        left.name(),
                        Self::operator_name(operator),
                        right.name(),
                        span,
                    ))
                }
            }

            Less | LessEqual | Greater | GreaterEqual => {
                if self.numeric_type(&left) && self.numeric_type(&right) {
                    Ok(Type::Bool)
                } else {
                    Err(self.invalid_operation(
                        left.name(),
                        Self::operator_name(operator),
                        right.name(),
                        span,
                    ))
                }
            }

            And | Or => {
                if matches!(left, Type::Bool | Type::Unknown)
                    && matches!(right, Type::Bool | Type::Unknown)
                {
                    Ok(Type::Bool)
                } else {
                    Err(self.invalid_operation(
                        left.name(),
                        Self::operator_name(operator),
                        right.name(),
                        span,
                    ))
                }
            }
        }
    }

    // ---------------------------------------------------------------------
    // Property checking
    // ---------------------------------------------------------------------

    fn property_type(
        &mut self,
        object: &Expression,
        property: &str,
        span: Span,
    ) -> Result<Type, FusionError> {
        let object_type = self.infer_expression(object)?;
        let Some((name, substitutions)) = self.nominal_type_and_substitutions(&object_type) else {
            return match object_type {
                Type::Unknown => Ok(Type::Unknown),
                other => Err(FusionError::Syntax {
                    message: format!("Type '{}' has no properties", other.name()),
                    span,
                }),
            };
        };
        let definition = self.struct_definition(&name)
            .ok_or_else(|| FusionError::Syntax {
                message: format!("Unknown struct '{}'", name), span,
            })?;
        definition.fields.iter()
            .find(|(field_name, _)| field_name == property)
            .map(|(_, field_type)| self.substitute_generic_type(field_type, &substitutions))
            .ok_or_else(|| FusionError::Syntax {
                message: format!("Struct '{}' has no property '{}'", name, property), span,
            })
    }

    fn property_mutable(
        &self,
        object: &Expression,
        property: &str,
        span: Span,
    ) -> Result<bool, FusionError> {
        match object {
            Expression::Identifier { name, .. } => {
                let variable = self
                    .lookup_variable(name)
                    .ok_or_else(|| self.unknown_variable(name, span))?;

                if !variable.mutable {
                    return Ok(false);
                }

                let object_type = &variable.ty;

                if let Some((struct_name, _)) = self.nominal_type_and_substitutions(object_type) {
                    let definition = self.struct_definition(&struct_name).ok_or_else(|| FusionError::Syntax {
                        message: format!("Unknown struct '{}'", struct_name), span,
                    })?;
                    if definition.fields.iter().any(|(name, _)| name == property) {
                        return Ok(true);
                    }
                    return Err(FusionError::Syntax {
                        message: format!("Struct '{}' has no property '{}'", struct_name, property), span,
                    });
                }
                match object_type {

                    Type::Unknown => Ok(true),

                    _ => Err(FusionError::Syntax {
                        message: format!("Type '{}' has no mutable properties", object_type.name()),
                        span,
                    }),
                }
            }

            // A field reached through another field or an array element
            // (`a.b.c = v`, `boxes[i].width = v`) is assignable when the variable at the root
            // of the place is mutable; `property_type` validates the field itself.
            Expression::Property { .. } | Expression::Index { .. } => {
                let mut root = object;
                while let Expression::Property { object: inner, .. }
                | Expression::Index { array: inner, .. } = root
                {
                    root = &**inner;
                }
                match root {
                    Expression::Identifier { name, .. } => {
                        let variable = self
                            .lookup_variable(name)
                            .ok_or_else(|| self.unknown_variable(name, span))?;
                        Ok(variable.mutable)
                    }
                    _ => Ok(false),
                }
            }

            _ => Ok(false),
        }
    }

    // ---------------------------------------------------------------------
    // Pattern checking
    // ---------------------------------------------------------------------

    const OPTION_VARIANTS: &'static [&'static str] = &["Some", "None"];
    const RESULT_VARIANTS: &'static [&'static str] = &["Ok", "Err"];

    /// The variants a `match` must cover for the built-in sum types, or `None` for other types.
    fn builtin_variant_names(ty: &Type) -> Option<&'static [&'static str]> {
        match ty {
            Type::Option(_) => Some(Self::OPTION_VARIANTS),
            Type::Result(_, _) => Some(Self::RESULT_VARIANTS),
            _ => None,
        }
    }

    fn check_builtin_variant_pattern(
        &self,
        name: &str,
        names: &[Pattern],
        expected: &Type,
        span: Span,
    ) -> Result<Vec<(String, Type)>, FusionError> {
        let (variant, payload): (&str, Option<&Type>) = match (expected, name) {
            (Type::Option(inner), "Option::Some") => ("Some", Some(inner.as_ref())),
            (Type::Option(_), "Option::None") => ("None", None),
            (Type::Result(ok, _), "Result::Ok") => ("Ok", Some(ok.as_ref())),
            (Type::Result(_, err), "Result::Err") => ("Err", Some(err.as_ref())),
            _ => {
                return Err(FusionError::Syntax {
                    message: format!(
                        "Pattern '{}' cannot match a value of type {}",
                        name,
                        expected.name()
                    ),
                    span,
                });
            }
        };
        let expected_bindings = usize::from(payload.is_some());
        if names.len() != expected_bindings {
            return Err(FusionError::Syntax {
                message: format!(
                    "Variant '{}' expects {} bindings, found {}",
                    variant,
                    expected_bindings,
                    names.len()
                ),
                span,
            });
        }
        match payload {
            Some(payload_type) => self.check_pattern(&names[0], payload_type),
            None => Ok(Vec::new()),
        }
    }

    fn check_pattern(
        &self,
        pattern: &Pattern,
        expected: &Type,
    ) -> Result<Vec<(String, Type)>, FusionError> {
        let mut bindings = Vec::new();

        match &pattern.kind {
            PatternKind::Wildcard => {}

            PatternKind::At {
                name,
                pattern: nested,
            } => {
                bindings.push((name.clone(), expected.clone()));
                bindings.extend(self.check_pattern(nested, expected)?);
            }
            PatternKind::Struct {
                name,
                fields,
                has_rest,
            } => match expected {
                Type::Struct(expected_name) if expected_name == name => {
                    let definition =
                        self.struct_definition(name)
                            .ok_or_else(|| FusionError::Syntax {
                                message: format!("Unknown struct '{}' in pattern", name),
                                span: pattern.span,
                            })?;
                    if !has_rest && fields.len() != definition.fields.len() {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Struct pattern '{}' must mention every field or include '..'",
                                name
                            ),
                            span: pattern.span,
                        });
                    }
                    let mut seen_fields = HashSet::new();
                    for (field_name, nested) in fields {
                        if !seen_fields.insert(field_name) {
                            return Err(FusionError::Syntax {
                                message: format!(
                                    "Duplicate field '{}' in struct pattern",
                                    field_name
                                ),
                                span: nested.span,
                            });
                        }
                        let (_, field_type) = definition
                            .fields
                            .iter()
                            .find(|(n, _)| n == field_name)
                            .ok_or_else(|| FusionError::Syntax {
                                message: format!("Struct '{}' has no field '{}'", name, field_name),
                                span: nested.span,
                            })?;
                        bindings.extend(self.check_pattern(nested, field_type)?);
                    }
                }
                Type::Applied(constructor, arguments)
                    if matches!(constructor.as_ref(), Type::Struct(expected_name) if expected_name == name) =>
                {
                    let definition = self.struct_definition(name).ok_or_else(|| FusionError::Syntax {
                        message: format!("Unknown struct '{}' in pattern", name), span: pattern.span,
                    })?;
                    let substitutions: HashMap<String, Type> = definition.generic_parameters.iter()
                        .cloned().zip(arguments.iter().cloned()).collect();
                    if !has_rest && fields.len() != definition.fields.len() {
                        return Err(FusionError::Syntax {
                            message: format!("Struct pattern '{}' must mention every field or include '..'", name),
                            span: pattern.span,
                        });
                    }
                    let mut seen_fields = HashSet::new();
                    for (field_name, nested) in fields {
                        if !seen_fields.insert(field_name) {
                            return Err(FusionError::Syntax { message: format!("Duplicate field '{}' in struct pattern", field_name), span: nested.span });
                        }
                        let (_, field_type) = definition.fields.iter().find(|(n, _)| n == field_name)
                            .ok_or_else(|| FusionError::Syntax { message: format!("Struct '{}' has no field '{}'", name, field_name), span: nested.span })?;
                        let specialized = self.substitute_generic_type(field_type, &substitutions);
                        bindings.extend(self.check_pattern(nested, &specialized)?);
                    }
                }
                Type::Unknown => {
                    for (_, nested) in fields {
                        bindings.extend(self.check_pattern(nested, &Type::Unknown)?);
                    }
                }
                other => return Err(self.type_mismatch(name, other.name(), pattern.span)),
            },
            PatternKind::Tuple(patterns) => match expected {
                Type::Tuple(types) if types.len() == patterns.len() => {
                    for (p, ty) in patterns.iter().zip(types) {
                        bindings.extend(self.check_pattern(p, ty)?);
                    }
                }
                Type::Unknown => {
                    for p in patterns {
                        bindings.extend(self.check_pattern(p, &Type::Unknown)?);
                    }
                }
                other => return Err(self.type_mismatch("tuple", other.name(), pattern.span)),
            },
            PatternKind::Or(alternatives) => {
                if let Some(first) = alternatives.first() {
                    bindings.extend(self.check_pattern(first, expected)?);
                }
                for alternative in alternatives.iter().skip(1) {
                    let other = self.check_pattern(alternative, expected)?;
                    let a: Vec<_> = bindings.iter().map(|(n, _)| n).collect();
                    let b: Vec<_> = other.iter().map(|(n, _)| n).collect();
                    let incompatible_types =
                        bindings
                            .iter()
                            .zip(&other)
                            .any(|((_, left_ty), (_, right_ty))| {
                                !self.types_compatible(left_ty, right_ty)
                            });
                    if a != b || incompatible_types {
                        return Err(FusionError::Syntax { message: "Every alternative in an or-pattern must bind the same names in the same order with compatible types".into(), span: alternative.span });
                    }
                }
            }
            PatternKind::Range { .. } => {
                if !Self::integer_type(expected) {
                    return Err(self.type_mismatch("integer", expected.name(), pattern.span));
                }
            }

            PatternKind::Identifier(name) => {
                bindings.push((name.clone(), expected.clone()));
            }

            PatternKind::Number(_) => {
                if !Self::integer_type(expected) {
                    return Err(self.type_mismatch("integer", expected.name(), pattern.span));
                }
            }

            PatternKind::Float(_) => {
                if !matches!(expected, Type::Float | Type::Unknown)
                    && !matches!(expected, Type::Generic(name) if matches!(name.as_str(), "f32" | "f64"))
                {
                    return Err(self.type_mismatch("float", expected.name(), pattern.span));
                }
            }

            PatternKind::String(_) => {
                if !matches!(expected, Type::String | Type::Unknown) {
                    return Err(self.type_mismatch("string", expected.name(), pattern.span));
                }
            }

            PatternKind::Boolean(_) => {
                if !matches!(expected, Type::Bool | Type::Unknown) {
                    return Err(self.type_mismatch("bool", expected.name(), pattern.span));
                }
            }

            PatternKind::Variant {
                name,
                bindings: names,
            } => {
                // `Some(x)` / `None` match an Option, `Ok(v)` / `Err(e)` match a Result.
                if matches!(expected, Type::Option(_) | Type::Result(_, _)) {
                    return self.check_builtin_variant_pattern(name, names, expected, pattern.span);
                }
                let (enum_name, enum_substitutions) = match expected {
                    Type::Enum(name) => (name.as_str(), HashMap::new()),
                    Type::Applied(constructor, arguments) => match constructor.as_ref() {
                        Type::Enum(name) => {
                            let definition = self.enum_definition(name).ok_or_else(|| FusionError::Syntax {
                                message: format!("Unknown enum '{}'", name), span: pattern.span,
                            })?;
                            (name.as_str(), definition.generic_parameters.iter().cloned().zip(arguments.iter().cloned()).collect())
                        }
                        _ => return Err(FusionError::TypeMismatch { expected: "enum".into(), found: expected.name(), span: pattern.span }),
                    },
                    Type::Unknown => {
                        for nested in names {
                            bindings.extend(self.check_pattern(nested, &Type::Unknown)?);
                        }
                        return Ok(bindings);
                    }
                    other => {
                        return Err(FusionError::TypeMismatch {
                            expected: "enum".to_string(),
                            found: other.name(),
                            span: pattern.span,
                        });
                    }
                };

                let definition =
                    self.enum_definition(enum_name)
                        .ok_or_else(|| FusionError::Syntax {
                            message: format!("Unknown enum '{}'", enum_name),
                            span: pattern.span,
                        })?;

                // Patterns may be written as `State::Ready(...)`. The AST keeps
                // the qualified spelling so the interpreter can compare it to
                // the runtime enum value, while the enum definition stores only
                // the variant name (`Ready`).
                let (qualified_enum, variant_name) = match name.split_once("::") {
                    Some((qualified_enum, variant_name)) => (Some(qualified_enum), variant_name),
                    None => (None, name.as_str()),
                };

                if let Some(qualified_enum) = qualified_enum {
                    if qualified_enum != enum_name {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Pattern enum '{}' does not match expected enum '{}'",
                                qualified_enum, enum_name
                            ),
                            span: pattern.span,
                        });
                    }
                }

                let variant =
                    definition
                        .variants
                        .get(variant_name)
                        .ok_or_else(|| FusionError::Syntax {
                            message: format!(
                                "Enum '{}' has no variant '{}'",
                                enum_name, variant_name
                            ),
                            span: pattern.span,
                        })?;

                if variant.fields.len() != names.len() {
                    return Err(FusionError::Syntax {
                        message: format!(
                            "Variant '{}' expects {} bindings, found {}",
                            variant_name,
                            variant.fields.len(),
                            names.len()
                        ),
                        span: pattern.span,
                    });
                }

                for (nested_pattern, field_type) in names.iter().zip(&variant.fields) {
                    let specialized = self.substitute_generic_type(field_type, &enum_substitutions);
                    bindings.extend(self.check_pattern(nested_pattern, &specialized)?);
                }
            }
        }

        let mut seen = HashSet::new();

        for (name, _) in &bindings {
            if !seen.insert(name.clone()) {
                return Err(FusionError::Syntax {
                    message: format!("Duplicate pattern binding '{}'", name),
                    span: pattern.span,
                });
            }
        }

        Ok(bindings)
    }

    // ---------------------------------------------------------------------
    // Expression inference
    // ---------------------------------------------------------------------

    pub fn infer_expression(&mut self, expression: &Expression) -> Result<Type, FusionError> {
        match expression {
            Expression::Number { .. } => Ok(Type::Num),

            // Literals above i64::MAX need a wider type. i128 can also hold the
            // negation of any literal up to 2^127; larger ones are u128.
            Expression::WideNumber { value, .. } => {
                let name = if *value <= i128::MAX as u128 {
                    "i128"
                } else {
                    "u128"
                };
                Ok(Type::Generic(name.to_string()))
            }

            Expression::Float { .. } => Ok(Type::Float),

            Expression::Boolean { .. } => Ok(Type::Bool),

            Expression::String { .. } => Ok(Type::String),

            Expression::Closure { name, captures, span } => self
                .function_value_type_with_hidden_parameters(name, captures.len())
                .ok_or_else(|| self.unknown_variable(name, *span)),

            Expression::Identifier { name, span } => match self.lookup_variable(name) {
                Some(info) => Ok(info.ty.clone()),
                None => self
                    .function_value_type(name)
                    .ok_or_else(|| self.unknown_variable(name, *span)),
            },

            Expression::Tuple { elements, .. } => {
                let mut types = Vec::new();
                for element in elements {
                    types.push(self.infer_expression(element)?);
                }
                if types.len() < 2 {
                    return Err(FusionError::Syntax {
                        message: "Tuple expressions require at least two elements".into(),
                        span: expression.span(),
                    });
                }
                Ok(Type::Tuple(types))
            }

            Expression::Array { elements, span } => {
                if elements.is_empty() {
                    return Ok(Type::Array(Box::new(Type::Unknown)));
                }

                let first_type = self.infer_expression(&elements[0])?;

                for element in &elements[1..] {
                    let element_type = self.infer_expression(element)?;

                    if !self.types_compatible(&first_type, &element_type) {
                        return Err(self.type_mismatch(
                            first_type.name(),
                            element_type.name(),
                            element.span(),
                        ));
                    }
                }

                let _ = span;

                Ok(Type::Array(Box::new(first_type)))
            }

            Expression::Index { array, index, span } => {
                let array_type = self.infer_expression(array)?;
                let index_type = self.infer_expression(index)?;

                // Hash maps are indexed by key: `scores["ann"]` (a missing key panics).
                if let Type::HashMap(key_type, value_type) = &array_type {
                    if !self.types_compatible(key_type, &index_type) {
                        return Err(self.type_mismatch(
                            key_type.name(),
                            index_type.name(),
                            index.span(),
                        ));
                    }
                    return Ok((**value_type).clone());
                }

                if !Self::integer_type(&index_type) {
                    return Err(self.type_mismatch("integer", index_type.name(), index.span()));
                }

                match array_type {
                    Type::Array(inner) => Ok(*inner),

                    Type::Iterator(inner) => Ok(*inner),

                    Type::Tuple(items) => {
                        let Expression::Number { value, .. } = index.as_ref() else {
                            return Err(FusionError::Syntax { message: "Tuple indices must be integer literals because tuple elements may have different types".into(), span: *span });
                        };
                        if *value < 0 || (*value as usize) >= items.len() {
                            return Err(FusionError::Syntax {
                                message: format!(
                                    "Tuple index {} is out of bounds for a tuple of length {}",
                                    value,
                                    items.len()
                                ),
                                span: *span,
                            });
                        }
                        Ok(items[*value as usize].clone())
                    }

                    Type::Struct(type_name) => {
                        let signature =
                            self.method_signature(&type_name, "index").ok_or_else(|| {
                                FusionError::Syntax {
                                    message: format!(
                                        "Type '{}' does not implement Index",
                                        type_name
                                    ),
                                    span: *span,
                                }
                            })?;
                        if signature.parameters.len() != 2
                            || !self.types_compatible(&signature.parameters[1], &index_type)
                        {
                            return Err(self.type_mismatch(
                                signature
                                    .parameters
                                    .get(1)
                                    .map(Type::name)
                                    .unwrap_or_else(|| "index argument".into()),
                                index_type.name(),
                                index.span(),
                            ));
                        }
                        Ok(signature.return_type.clone())
                    }
                    Type::Unknown => Ok(Type::Unknown),

                    other => Err(FusionError::Syntax {
                        message: format!("Cannot index value of type '{}'", other.name()),
                        span: *span,
                    }),
                }
            }

            Expression::Property { object, name, span } => self.property_type(object, name, *span),

            Expression::Await { expression, span } => {
                let awaited = self.infer_expression(expression)?;

                match awaited {
                    Type::Task(inner) => Ok(*inner),
                    Type::Unknown => Ok(Type::Unknown),

                    other => Err(FusionError::TypeMismatch {
                        expected: "Task<T>".to_string(),
                        found: other.name(),
                        span: *span,
                    }),
                }
            }

            Expression::Unary {
                operator,
                expression,
                span,
            } => {
                let operand = self.infer_expression(expression)?;

                match operator {
                    UnaryOperator::Negate => {
                        if self.numeric_type(&operand) {
                            Ok(operand)
                        } else {
                            Err(self.invalid_operation(
                                Self::unary_operator_name(*operator),
                                "",
                                operand.name(),
                                *span,
                            ))
                        }
                    }

                    UnaryOperator::Deref => match operand {
                        Type::Struct(type_name) => self
                            .method_signature(&type_name, "deref")
                            .map(|signature| signature.return_type.clone())
                            .ok_or_else(|| FusionError::Syntax {
                                message: format!("Type '{}' does not implement Deref", type_name),
                                span: *span,
                            }),
                        Type::Unknown => Ok(Type::Unknown),
                        other => Err(FusionError::Syntax {
                            message: format!("Cannot dereference value of type '{}'", other.name()),
                            span: *span,
                        }),
                    },
                    UnaryOperator::Not => {
                        if matches!(operand, Type::Bool | Type::Unknown) {
                            Ok(Type::Bool)
                        } else {
                            Err(self.invalid_operation(
                                Self::unary_operator_name(*operator),
                                "",
                                operand.name(),
                                *span,
                            ))
                        }
                    }
                }
            }

            Expression::Conversion {
                kind,
                expression,
                target_type,
                span,
            } => {
                let source = self.infer_expression(expression)?;
                let target = self.convert_annotation(target_type, *span)?;
                let primitive_conversion = match (&source, &target) {
                    (Type::Num, Type::Float)
                    | (Type::Float, Type::Num)
                    | (Type::Num, Type::String)
                    | (Type::Float, Type::String)
                    | (Type::Bool, Type::String)
                    | (Type::String, Type::Num)
                    | (Type::String, Type::Float)
                    | (Type::String, Type::Bool)
                    | (Type::Bool, Type::Num)
                    | (Type::Num, Type::Bool)
                    | (Type::Float, Type::Bool)
                    | (Type::Num, Type::Num)
                    | (Type::Float, Type::Float)
                    | (Type::Bool, Type::Bool)
                    | (Type::String, Type::String) => true,
                    (source, target) if self.numeric_type(source) && self.numeric_type(target) => {
                        true
                    }
                    (Type::String, target) if self.numeric_type(target) => true,
                    (source, Type::String) if self.numeric_type(source) => true,
                    (Type::Unknown, Type::Num | Type::Float | Type::Bool | Type::String) => true,
                    _ => false,
                };

                match kind {
                    ConversionKind::As => {
                        if primitive_conversion {
                            Ok(target)
                        } else {
                            Err(FusionError::TypeMismatch {
                                expected: target.name(),
                                found: source.name(),
                                span: *span,
                            })
                        }
                    }
                    ConversionKind::From => {
                        let function_name = format!("from_{}", target.name());
                        if self.environment.functions.contains_key(&function_name)
                            || primitive_conversion
                        {
                            Ok(target)
                        } else {
                            Err(FusionError::Syntax {
                                message: format!(
                                    "no conversion from {} to {}",
                                    source.name(),
                                    target.name()
                                ),
                                span: *span,
                            })
                        }
                    }
                    ConversionKind::Try => {
                        let function_name = format!("try_{}", target.name());
                        if primitive_conversion
                            || self.environment.functions.contains_key(&function_name)
                        {
                            Ok(Type::Option(Box::new(target)))
                        } else {
                            Err(FusionError::TypeMismatch {
                                expected: target.name(),
                                found: source.name(),
                                span: *span,
                            })
                        }
                    }
                }
            }

            Expression::Binary {
                left,
                operator,
                right,
                span,
            } => {
                let left_type = self.infer_expression(left)?;
                let right_type = self.infer_expression(right)?;

                self.check_binary_operator(left_type, *operator, right_type, *span)
            }

            Expression::Call {
                name,
                arguments,
                generic_arguments,
                span,
            } => self.infer_call(name, arguments, generic_arguments, *span),

            Expression::MethodCall {
                object,
                method,
                arguments,
                generic_arguments,
                span,
            } => self.infer_method_call(object, method, arguments, generic_arguments, *span),

            Expression::StructConstructor { name, fields, span } => {
                self.infer_struct_constructor(name, fields, *span)
            }

            Expression::EnumConstructor {
                enum_name,
                variant,
                arguments,
                span,
            } => self.infer_enum_constructor(enum_name, variant, arguments, *span),
        }
    }

    fn validate_foreign_argument(
        &mut self,
        function_name: &str,
        index: usize,
        abi_type: &crate::foreign::ForeignAbiType,
        argument: &Expression,
    ) -> Result<(), FusionError> {
        use crate::foreign::ForeignAbiType as Abi;

        let argument_span = argument.span();
        let invalid = |expected: &str, found: &str| FusionError::Syntax {
            message: format!(
                "Foreign argument {} to '{}' requires {}; found {}. Pass a value explicitly declared with the exact ABI type; implicit numeric conversions are not allowed.",
                index + 1, function_name, expected, found
            ),
            span: argument_span,
        };

        // Integer literals are checked against the exact ABI range before LLVM
        // lowering. Non-literal values must carry the exact fixed-width type;
        // the general Fusion `num` type is deliberately not width-safe.
        if let Some((bits, signed)) = match abi_type {
            Abi::I8 => Some((8, true)),
            Abi::U8 => Some((8, false)),
            Abi::I16 => Some((16, true)),
            Abi::U16 => Some((16, false)),
            Abi::I32 => Some((32, true)),
            Abi::U32 => Some((32, false)),
            Abi::I64 => Some((64, true)),
            Abi::U64 => Some((64, false)),
            _ => None,
        } {
            if let Some(value) = foreign_integer_literal_value(argument) {
                let in_range = if signed {
                    let min = -(1i128 << (bits - 1));
                    let max = (1i128 << (bits - 1)) - 1;
                    value >= min && value <= max
                } else {
                    value >= 0 && (value as u128) <= ((1u128 << bits) - 1)
                };
                if !in_range {
                    return Err(invalid(
                        &format!("an integer in the {}-bit {} range", bits, if signed { "signed" } else { "unsigned" }),
                        &value.to_string(),
                    ));
                }
                return Ok(());
            }

            let found = self.infer_expression(argument)?;
            let expected_name = match abi_type {
                Abi::I8 => "i8", Abi::U8 => "u8",
                Abi::I16 => "i16", Abi::U16 => "u16",
                Abi::I32 => "i32", Abi::U32 => "u32",
                Abi::I64 => "i64", Abi::U64 => "u64",
                _ => unreachable!(),
            };
            if found == Type::Generic(expected_name.to_string()) {
                return Ok(());
            }
            return Err(invalid(expected_name, &found.name()));
        }

        match abi_type {
            Abi::F32 | Abi::F64 => {
                if let Expression::Float { value, .. } = argument {
                    let valid = value.is_finite()
                        && (*abi_type != Abi::F32
                            || (value.abs() <= f32::MAX as f64
                                && (*value == 0.0 || value.abs() >= f32::from_bits(1) as f64)));
                    if valid {
                        return Ok(());
                    }
                    return Err(invalid(
                        if *abi_type == Abi::F32 { "a finite f32 value" } else { "a finite f64 value" },
                        &value.to_string(),
                    ));
                }
                let found = self.infer_expression(argument)?;
                let expected_name = if *abi_type == Abi::F32 { "f32" } else { "f64" };
                if found == Type::Generic(expected_name.to_string()) {
                    Ok(())
                } else {
                    Err(invalid(expected_name, &found.name()))
                }
            }
            Abi::OpaquePointer => {
                let found = self.infer_expression(argument)?;
                if found == Type::Generic("*opaque".to_string()) {
                    Ok(())
                } else {
                    Err(invalid("*opaque", &found.name()))
                }
            }
            Abi::Void => Err(invalid("a non-void C ABI value", "void")),
            _ => unreachable!("integer ABI types are handled above"),
        }
    }

    /// The type of `name` used as a function value: a user function visible from the function
    /// being checked (see `function_values`). Generic parameters remain polymorphic in the
    /// function signature and are inferred when the function value is called. Standard-library
    /// builtins use the same signature table as ordinary declarations.
    fn function_value_type(&self, name: &str) -> Option<Type> {
        self.function_value_type_with_hidden_parameters(name, 0)
    }

    fn is_core_direct_call_builtin(name: &str) -> bool {
        matches!(
            name,
            "input" | "open" | "print" | "array" | "hashmap" | "iterator" | "args"
                | "read_file" | "write_file" | "file_exists" | "remove_file" | "create_dir"
                | "list_dir" | "sleep_ms" | "now_ms" | "unix_time" | "date_utc"
                | "random_int" | "random_float" | "process_run" | "system" | "cwd"
                | "env_get" | "tcp_connect" | "serialize" | "__fusion_derive_debug"
                | "__fusion_derive_eq" | "deserialize" | "format" | "hex_encode"
                | "hex_decode" | "base64_encode" | "base64_decode" | "log_debug"
                | "log_info" | "log_warn" | "log_error"
        )
    }

    fn function_value_type_with_hidden_parameters(
        &self,
        name: &str,
        hidden_parameters: usize,
    ) -> Option<Type> {
        let candidates = crate::function_values::function_value_candidates(
            self.current_function_symbol.as_deref(),
            name,
        );
        for candidate in candidates {
            if Self::is_core_direct_call_builtin(&candidate)
                && !crate::stdlib_ext::is_builtin(&candidate)
            {
                continue;
            }
            if let Some(function) = self.environment.functions.get(&candidate) {
                // Builtins are values only when they have a standard-library runtime
                // implementation. Core syntax-like operations (print/open/etc.) remain
                // direct-call-only until they receive callable runtime descriptors.
                if crate::stdlib_ext::is_builtin(&candidate) {
                    return Some(Type::Function(
                        function.parameters.clone(),
                        Box::new(function.return_type.clone()),
                    ));
                }
                if hidden_parameters > function.parameters.len() {
                    return None;
                }
                return Some(Type::Function(
                    function.parameters[..function.parameters.len() - hidden_parameters].to_vec(),
                    Box::new(function.return_type.clone()),
                ));
            }
        }
        None
    }

    /// Strict structural matching for impl-target selection. Unlike generic
    /// argument inference, concrete mismatches must fail here: a `num` target
    /// must never match an `Option<num>` receiver.
    fn match_impl_target_pattern(
        pattern: &Type,
        actual: &Type,
        substitutions: &mut HashMap<String, Type>,
    ) -> bool {
        if matches!(pattern, Type::Unknown) || matches!(actual, Type::Unknown) {
            if let Type::Generic(name) = pattern {
                substitutions.entry(name.clone()).or_insert(Type::Unknown);
            }
            return true;
        }
        match pattern {
            Type::Generic(name) => {
                match substitutions.get(name).cloned() {
                    Some(Type::Unknown) if !matches!(actual, Type::Unknown) => {
                        substitutions.insert(name.clone(), actual.clone());
                        true
                    }
                    Some(_previous) if matches!(actual, Type::Unknown) => true,
                    Some(previous) => previous == *actual,
                    None => {
                        substitutions.insert(name.clone(), actual.clone());
                        true
                    }
                }
            }
            Type::Array(inner) => matches!(actual, Type::Array(found)
                if Self::match_impl_target_pattern(inner, found, substitutions)),
            Type::Iterator(inner) => matches!(actual, Type::Iterator(found)
                if Self::match_impl_target_pattern(inner, found, substitutions)),
            Type::Option(inner) => matches!(actual, Type::Option(found)
                if Self::match_impl_target_pattern(inner, found, substitutions)),
            Type::Task(inner) => matches!(actual, Type::Task(found)
                if Self::match_impl_target_pattern(inner, found, substitutions)),
            Type::Tuple(items) => match actual {
                Type::Tuple(found) if items.len() == found.len() => items.iter()
                    .zip(found)
                    .all(|(left, right)| Self::match_impl_target_pattern(left, right, substitutions)),
                _ => false,
            },
            Type::HashMap(key, value) => match actual {
                Type::HashMap(found_key, found_value) =>
                    Self::match_impl_target_pattern(key, found_key, substitutions)
                    && Self::match_impl_target_pattern(value, found_value, substitutions),
                _ => false,
            },
            Type::Result(ok, error) => match actual {
                Type::Result(found_ok, found_error) =>
                    Self::match_impl_target_pattern(ok, found_ok, substitutions)
                    && Self::match_impl_target_pattern(error, found_error, substitutions),
                _ => false,
            },
            Type::Applied(constructor, arguments) => match actual {
                Type::Applied(found_constructor, found_arguments)
                    if arguments.len() == found_arguments.len() =>
                {
                    Self::match_impl_target_pattern(constructor, found_constructor, substitutions)
                        && arguments.iter().zip(found_arguments).all(|(left, right)| {
                            Self::match_impl_target_pattern(left, right, substitutions)
                        })
                }
                _ => false,
            },
            Type::Function(parameters, result) => match actual {
                Type::Function(found_parameters, found_result)
                    if parameters.len() == found_parameters.len() =>
                {
                    parameters.iter().zip(found_parameters).all(|(left, right)| {
                        Self::match_impl_target_pattern(left, right, substitutions)
                    }) && Self::match_impl_target_pattern(result, found_result, substitutions)
                }
                _ => false,
            },
            _ => pattern == actual,
        }
    }

    fn unify_function_value_type(
        expected: &Type,
        found: &Type,
        substitutions: &mut HashMap<String, Type>,
    ) -> bool {
        // Unknown is an absence of type information, not a concrete generic
        // argument. In composite values such as `(T, Option<T>)`, inference may
        // learn `T = num` from the first tuple member while `Some(...)` still has
        // `Option<unknown>` at the second. The unknown member must not overwrite
        // or contradict the concrete substitution already learned.
        if matches!(expected, Type::Unknown) || matches!(found, Type::Unknown) {
            return true;
        }

        match expected {
            Type::Generic(name) => match substitutions.get(name) {
                Some(existing) => existing == found,
                None => {
                    substitutions.insert(name.clone(), found.clone());
                    true
                }
            },
            Type::Array(inner) => match found {
                Type::Array(found_inner) => Self::unify_function_value_type(inner, found_inner, substitutions),
                _ => false,
            },
            Type::Iterator(inner) => match found {
                Type::Iterator(found_inner) => Self::unify_function_value_type(inner, found_inner, substitutions),
                _ => false,
            },
            Type::Option(inner) => match found {
                Type::Option(found_inner) => Self::unify_function_value_type(inner, found_inner, substitutions),
                _ => false,
            },
            Type::Task(inner) => match found {
                Type::Task(found_inner) => Self::unify_function_value_type(inner, found_inner, substitutions),
                _ => false,
            },
            Type::HashMap(key, value) => match found {
                Type::HashMap(found_key, found_value) => {
                    Self::unify_function_value_type(key, found_key, substitutions)
                        && Self::unify_function_value_type(value, found_value, substitutions)
                }
                _ => false,
            },
            Type::Result(ok, error) => match found {
                Type::Result(found_ok, found_error) => {
                    Self::unify_function_value_type(ok, found_ok, substitutions)
                        && Self::unify_function_value_type(error, found_error, substitutions)
                }
                _ => false,
            },
            Type::Applied(constructor, arguments) => match found {
                Type::Applied(found_constructor, found_arguments) => {
                    arguments.len() == found_arguments.len()
                        && Self::unify_function_value_type(constructor, found_constructor, substitutions)
                        && arguments.iter().zip(found_arguments).all(|(expected, found)| {
                            Self::unify_function_value_type(expected, found, substitutions)
                        })
                }
                _ => false,
            },
            Type::Tuple(items) => match found {
                Type::Tuple(found_items) if items.len() == found_items.len() => items
                    .iter()
                    .zip(found_items)
                    .all(|(a, b)| Self::unify_function_value_type(a, b, substitutions)),
                _ => false,
            },
            Type::Function(parameters, result) => match found {
                Type::Function(found_parameters, found_result)
                    if parameters.len() == found_parameters.len() => {
                        parameters
                            .iter()
                            .zip(found_parameters)
                            .all(|(a, b)| Self::unify_function_value_type(a, b, substitutions))
                            && Self::unify_function_value_type(result, found_result, substitutions)
                    }
                _ => false,
            },
            _ => true,
        }
    }

    fn check_function_value_call(
        &mut self,
        name: &str,
        parameters: &[Type],
        return_type: &Type,
        arguments: &[Expression],
        span: Span,
    ) -> Result<Type, FusionError> {
        if arguments.len() != parameters.len() {
            return Err(FusionError::Syntax {
                message: format!(
                    "Function value '{}' expects {} arguments, found {}",
                    name,
                    parameters.len(),
                    arguments.len()
                ),
                span,
            });
        }
        // Generic function values carry their generic variables in the function type.
        // Infer a consistent substitution from the actual arguments, then validate the
        // specialized signature and return its specialized result type.
        let mut substitutions = HashMap::new();
        let mut argument_types = Vec::with_capacity(arguments.len());
        for argument in arguments {
            argument_types.push(self.infer_expression(argument)?);
        }
        for ((parameter, argument_type), argument) in parameters
            .iter()
            .zip(argument_types.iter())
            .zip(arguments.iter())
        {
            if !Self::unify_function_value_type(parameter, argument_type, &mut substitutions)
                || !self.types_compatible(
                    &self.substitute_generic_type(parameter, &substitutions),
                    argument_type,
                )
            {
                return Err(self.type_mismatch(
                    self.substitute_generic_type(parameter, &substitutions).name(),
                    argument_type.name(),
                    argument.span(),
                ));
            }
        }
        Ok(self.substitute_generic_type(return_type, &substitutions))
    }

    fn infer_call(
        &mut self,
        name: &str,
        arguments: &[Expression],
        generic_arguments: &[TypeAnnotation],
        span: Span,
    ) -> Result<Type, FusionError> {
        // Foreign functions have already been validated and registered with their
        // ABI signatures during declaration checking. Type-check their arguments
        // through the same FunctionType path as ordinary functions; LLVM lowering
        // handles the foreign ABI and link_name separately.
        if let Some(struct_definition) = self.struct_definition(name).cloned() {
            if !generic_arguments.is_empty() {
                return Err(FusionError::Syntax {
                    message: format!("Struct '{}' does not accept generic arguments", name),
                    span,
                });
            }

            if arguments.len() != struct_definition.fields.len() {
                return Err(FusionError::Syntax {
                    message: format!(
                        "Struct '{}' expects {} arguments, found {}",
                        name,
                        struct_definition.fields.len(),
                        arguments.len()
                    ),
                    span,
                });
            }

            for ((field_name, field_type), argument) in
                struct_definition.fields.iter().zip(arguments)
            {
                let argument_type = self.infer_expression(argument)?;

                if !self.types_compatible(field_type, &argument_type) {
                    return Err(self.type_mismatch(
                        field_type.name(),
                        argument_type.name(),
                        argument.span(),
                    ));
                }

                let _ = field_name;
            }

            return Ok(Type::Struct(name.to_string()));
        }

        // Foreign calls use the retained ABI declaration rather than the
        // width-neutral compatibility rules used by ordinary Fusion numerics.
        if let Some(declaration) = self.environment.foreign_signatures.get(name).cloned() {
            if !generic_arguments.is_empty() {
                return Err(FusionError::Syntax {
                    message: format!("Foreign function '{}' does not accept generic arguments", name),
                    span,
                });
            }
            if arguments.len() != declaration.parameters.len() {
                return Err(FusionError::Syntax {
                    message: format!(
                        "Foreign function '{}' expects {} arguments, found {}",
                        name, declaration.parameters.len(), arguments.len()
                    ),
                    span,
                });
            }
            for (index, (abi_type, argument)) in declaration.parameters.iter().zip(arguments).enumerate() {
                self.validate_foreign_argument(name, index, abi_type, argument)?;
            }
        }

        // `?` desugars to `try_failed(temp)`: check the operand and the enclosing function here.
        if name == "try_failed" && arguments.len() == 1 {
            let operand = self.infer_expression(&arguments[0])?;
            let is_option = match &operand {
                Type::Option(_) => Some(true),
                Type::Result(_, _) => Some(false),
                Type::Unknown => None,
                other => {
                    return Err(FusionError::Syntax {
                        message: format!(
                            "The '?' operator needs an Option or a Result, found {}",
                            other.name()
                        ),
                        span,
                    });
                }
            };
            if let (Some(is_option), Some(context)) = (is_option, self.current_function.as_ref()) {
                if let Some(declared) = &context.declared_return_type {
                    // A function with `&mut` parameters returns `(result, ...)`; its result is the
                    // first element.
                    let result_type = match declared {
                        Type::Tuple(items) if !items.is_empty() => &items[0],
                        other => other,
                    };
                    let compatible = match result_type {
                        Type::Option(_) => is_option,
                        Type::Result(_, _) => !is_option,
                        Type::Unknown => true,
                        _ => false,
                    };
                    if !compatible {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "The '?' operator on {} needs the enclosing function to return {}, but it returns {}",
                                if is_option { "an Option" } else { "a Result" },
                                if is_option { "Option" } else { "Result" },
                                result_type.name()
                            ),
                            span,
                        });
                    }
                }
            }
            return Ok(Type::Bool);
        }

        // A `match` expression is rewritten into a statement before the statement that uses it; a
        // marker that survives was in a position that cannot be hoisted.
        if name == "__match" {
            return Err(FusionError::Syntax {
                message: "A match expression can be used in declarations, assignments, returns, expression statements and `if` conditions, but not in the right operand of `&&`/`||`, in a loop condition or in an `elif` condition".into(),
                span,
            });
        }

        // `&mut place` is rewritten into copy-in / copy-out around a call; a marker that survives
        // was used somewhere else.
        if name == "__mutborrow" {
            return Err(FusionError::Syntax {
                message: "Mutable borrow expressions (`&mut x`) can only be passed directly as an argument of a call, and not inside the right operand of `&&`/`||` or in a loop condition".into(),
                span,
            });
        }

        // `?` desugars at statement level; a marker that survives was used somewhere else.
        if name == "__try" {
            return Err(FusionError::Syntax {
                message: "The '?' operator cannot be used here: it works inside declarations, assignments, returns, expression statements and `if` conditions (also nested in their expressions), but not in the right operand of `&&`/`||`, in loop conditions or in `elif` conditions".into(),
                span,
            });
        }

        // A variable (for example a parameter) holding a function value can be called.
        if !self.environment.functions.contains_key(name) {
            let function_value_type = self.lookup_variable(name).map(|info| info.ty.clone());
            if let Some(Type::Function(parameters, return_type)) = function_value_type.clone() {
                return self.check_function_value_call(
                    name,
                    &parameters,
                    &return_type,
                    arguments,
                    span,
                );
            }
            if matches!(function_value_type, Some(Type::Unknown))
                && self.current_function_symbol.as_deref().is_some_and(|symbol| {
                    crate::function_values::display_name(symbol).starts_with("__lambda_")
                })
            {
                // The hidden capture parameter is intentionally dynamically typed in Stage 1.
                // Validate its arguments normally and defer callable arity/type checks to runtime.
                for argument in arguments {
                    self.infer_expression(argument)?;
                }
                return Ok(Type::Unknown);
            }
        }

        let function = self
            .environment
            .functions
            .get(name)
            .cloned()
            .ok_or_else(|| FusionError::Syntax {
                message: format!("Unknown function '{}'", name),
                span,
            })?;

        // Collection constructors use their parameter list only to describe
        // the resulting collection type; it is not a fixed-arity signature.
        // `hashmap` accepts key/value pairs and `array` accepts any number of
        // elements. Keep the hashmap pair invariant here as well as in HIR
        // call collection, otherwise the HIR-aware checker rejects valid calls.
        let variadic_builtin_arity_is_valid = match name {
            "hashmap" => arguments.len() % 2 == 0,
            "array" => true,
            _ => arguments.len() == function.parameters.len(),
        };
        if !variadic_builtin_arity_is_valid {
            let expected = match name {
                "hashmap" => "an even number of key/value arguments".to_string(),
                _ => function.parameters.len().to_string(),
            };
            return Err(FusionError::Syntax {
                message: format!(
                    "Function '{}' expects {}, found {}",
                    name,
                    expected,
                    arguments.len()
                ),
                span,
            });
        }

        // Unlike the empty constructor, a populated hashmap constructor can
        // infer both generic arguments immediately. This is important when a
        // value is a first-class function: its complete signature must survive
        // into `get`, `values`, and iteration.
        if name == "hashmap" {
            if !generic_arguments.is_empty() {
                return Err(FusionError::Syntax {
                    message: "Function 'hashmap' does not accept explicit generic arguments".into(),
                    span,
                });
            }
            let mut key_type = Type::Unknown;
            let mut value_type = Type::Unknown;
            for pair in arguments.chunks_exact(2) {
                let found_key = self.infer_expression(&pair[0])?;
                let found_value = self.infer_expression(&pair[1])?;
                if key_type == Type::Unknown {
                    key_type = found_key;
                } else if found_key != Type::Unknown
                    && !self.types_compatible(&key_type, &found_key)
                {
                    return Err(self.type_mismatch(
                        key_type.name(),
                        found_key.name(),
                        pair[0].span(),
                    ));
                }
                if value_type == Type::Unknown {
                    value_type = found_value;
                } else if found_value != Type::Unknown
                    && !self.types_compatible(&value_type, &found_value)
                {
                    return Err(self.type_mismatch(
                        value_type.name(),
                        found_value.name(),
                        pair[1].span(),
                    ));
                }
            }
            return Ok(Type::HashMap(Box::new(key_type), Box::new(value_type)));
        }

        // Generic arguments may be supplied explicitly, but ordinary calls should
        // infer them from the function's parameter types. In particular, a bounded
        // function such as `consume<T: Printable>(value: T)` must be callable as
        // `consume(value)`; the HIR bound validator checks the inferred substitution
        // against the trait implementation after this type-checking pass.
        if !generic_arguments.is_empty()
            && generic_arguments.len() != function.generic_parameters.len()
        {
            return Err(FusionError::Syntax {
                message: format!(
                    "Function '{}' expects {} explicit generic arguments, found {}",
                    name,
                    function.generic_parameters.len(),
                    generic_arguments.len()
                ),
                span,
            });
        }

        if function.generic_parameters.is_empty() && !generic_arguments.is_empty() {
            return Err(FusionError::Syntax {
                message: format!("Function '{}' does not accept generic arguments", name),
                span,
            });
        }

        let mut substitutions = HashMap::new();

        for (generic_name, generic_argument) in
            function.generic_parameters.iter().zip(generic_arguments)
        {
            let generic_type = self.convert_annotation_with_generics(
                generic_argument,
                &self.current_generic_parameters,
                span,
            )?;
            substitutions.insert(generic_name.clone(), generic_type);
        }

        let mut inferred_arguments = Vec::with_capacity(arguments.len());
        for argument in arguments {
            inferred_arguments.push(self.infer_expression(argument)?);
        }

        if generic_arguments.is_empty() && !function.generic_parameters.is_empty() {
            for (parameter_type, found) in function.parameters.iter().zip(&inferred_arguments) {
                if !Self::unify_function_value_type(parameter_type, found, &mut substitutions) {
                    let expected = self.substitute_generic_type(parameter_type, &substitutions);
                    return Err(self.type_mismatch(expected.name(), found.name(), span));
                }
            }
        }

        for ((parameter_type, found), argument) in function
            .parameters
            .iter()
            .zip(inferred_arguments.iter())
            .zip(arguments.iter())
        {
            let expected = self.substitute_generic_type(parameter_type, &substitutions);
            if !self.types_compatible(&expected, found) {
                return Err(self.type_mismatch(expected.name(), found.name(), argument.span()));
            }
        }

        Ok(self.substitute_generic_type(&function.return_type, &substitutions))
    }

    fn infer_method_call(
        &mut self,
        object: &Expression,
        method: &str,
        arguments: &[Expression],
        generic_arguments: &[TypeAnnotation],
        span: Span,
    ) -> Result<Type, FusionError> {
        let inferred_object_type = self.infer_expression(object)?;
        // Resolve applied struct *and enum* receivers through the same nominal
        // metadata path used by property access. Keep the applied receiver type
        // intact for the self-parameter check below; only the dispatch key is
        // reduced to its nominal constructor.
        let object_type = match &inferred_object_type {
            Type::Applied(constructor, _) => constructor.as_ref().clone(),
            other => other.clone(),
        };
        let receiver_substitutions = self
            .nominal_type_and_substitutions(&inferred_object_type)
            .map(|(_, substitutions)| substitutions)
            .unwrap_or_default();
        let check_callback = |checker: &mut Self, expr: &Expression| -> Result<(), FusionError> {
            match expr {
                Expression::Identifier { name, .. }
                    if checker.environment.functions.contains_key(name) =>
                {
                    Ok(())
                }
                _ => Err(FusionError::Syntax {
                    message: "expected a function name as callback".into(),
                    span: expr.span(),
                }),
            }
        };

        match object_type {
            Type::TcpStream => match method {
                "send" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "send expects one argument".into(),
                            span,
                        });
                    }
                    let argument_type = self.infer_expression(&arguments[0])?;
                    if !matches!(argument_type, Type::String | Type::Unknown) {
                        let found = argument_type.name();
                        let argument_span = arguments[0].span();
                        return Err(self.type_mismatch("string", found, argument_span));
                    }
                    Ok(Type::Void)
                }
                "receive" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "receive expects no arguments".into(),
                            span,
                        });
                    };
                    Ok(Type::String)
                }
                "close" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "close expects no arguments".into(),
                            span,
                        });
                    };
                    Ok(Type::Void)
                }
                _ => Err(FusionError::Syntax {
                    message: format!("Unknown TcpStream method '{}'", method),
                    span,
                }),
            },
            Type::File => match method {
                "read" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "read expects no arguments".into(),
                            span,
                        });
                    };
                    Ok(Type::String)
                }
                "write" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "write expects one argument".into(),
                            span,
                        });
                    };
                    let t = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&Type::String, &t) {
                        return Err(self.type_mismatch("string", t.name(), arguments[0].span()));
                    };
                    Ok(Type::Void)
                }
                "close" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "close expects no arguments".into(),
                            span,
                        });
                    };
                    Ok(Type::Void)
                }
                _ => Err(FusionError::Syntax {
                    message: format!("Unknown File method '{}'", method),
                    span,
                }),
            },
            Type::Array(inner) => match method {
                "add" | "push" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects one argument", method),
                            span,
                        });
                    };
                    let t = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&inner, &t) {
                        return Err(self.type_mismatch(
                            inner.name(),
                            t.name(),
                            arguments[0].span(),
                        ));
                    };
                    Ok(Type::Void)
                }
                "remove_last" | "pop" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects no arguments", method),
                            span,
                        });
                    };
                    Ok(Type::Option(inner))
                }
                "access" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "access expects an index".into(),
                            span,
                        });
                    };
                    let t = self.infer_expression(&arguments[0])?;
                    if !Self::integer_type(&t) {
                        return Err(self.type_mismatch("num", t.name(), arguments[0].span()));
                    };
                    Ok(*inner)
                }
                "modify" => {
                    if arguments.len() != 2 {
                        return Err(FusionError::Syntax {
                            message: "modify expects index and value".into(),
                            span,
                        });
                    };
                    let i = self.infer_expression(&arguments[0])?;
                    if !Self::integer_type(&i) {
                        return Err(self.type_mismatch("num", i.name(), arguments[0].span()));
                    };
                    let v = self.infer_expression(&arguments[1])?;
                    if !self.types_compatible(&inner, &v) {
                        return Err(self.type_mismatch(
                            inner.name(),
                            v.name(),
                            arguments[1].span(),
                        ));
                    };
                    Ok(Type::Void)
                }
                "get_length" | "length" => Ok(Type::Num),
                "capacity" | "count" => Ok(Type::Num),
                "is_empty" => Ok(Type::Bool),
                "slice" | "slice_from" | "slice_to" => {
                    let expected = if method == "slice" { 2 } else { 1 };
                    if arguments.len() != expected {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects {} bound(s)", method, expected),
                            span,
                        });
                    }
                    for argument in arguments {
                        let bound = self.infer_expression(argument)?;
                        if !Self::integer_type(&bound) {
                            return Err(self.type_mismatch("num", bound.name(), argument.span()));
                        }
                    }
                    Ok(Type::Array(inner.clone()))
                }
                "concat" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "concat expects one array".into(),
                            span,
                        });
                    }
                    let other = self.infer_expression(&arguments[0])?;
                    match &other {
                        Type::Array(item) if self.types_compatible(&inner, item) => {
                            Ok(Type::Array(inner.clone()))
                        }
                        Type::Unknown => Ok(Type::Array(inner.clone())),
                        _ => Err(self.type_mismatch(
                            Type::Array(inner.clone()).name(),
                            other.name(),
                            arguments[0].span(),
                        )),
                    }
                }
                "index_of" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "index_of expects one argument".into(),
                            span,
                        });
                    }
                    let needle = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&inner, &needle) {
                        return Err(self.type_mismatch(
                            inner.name(),
                            needle.name(),
                            arguments[0].span(),
                        ));
                    }
                    Ok(Type::Option(Box::new(Type::Num)))
                }
                "join" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "join expects one separator string".into(),
                            span,
                        });
                    }
                    let separator = self.infer_expression(&arguments[0])?;
                    if !matches!(separator, Type::String | Type::Unknown) {
                        return Err(self.type_mismatch(
                            "string",
                            separator.name(),
                            arguments[0].span(),
                        ));
                    }
                    Ok(Type::String)
                }
                "first" | "last" => Ok(Type::Option(inner.clone())),
                "dedup" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "dedup expects no arguments".into(),
                            span,
                        });
                    }
                    Ok(Type::Void)
                }
                "truncate" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "truncate expects a length".into(),
                            span,
                        });
                    }
                    let t = self.infer_expression(&arguments[0])?;
                    if !Self::integer_type(&t) {
                        return Err(self.type_mismatch("num", t.name(), arguments[0].span()));
                    }
                    Ok(Type::Void)
                }
                "extend" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "extend expects an array or iterator".into(),
                            span,
                        });
                    }
                    let t = self.infer_expression(&arguments[0])?;
                    match t {
                        Type::Array(other) | Type::Iterator(other)
                            if self.types_compatible(&inner, &other) =>
                        {
                            Ok(Type::Void)
                        }
                        Type::Unknown => Ok(Type::Void),
                        other => Err(self.type_mismatch(
                            "array or iterator",
                            other.name(),
                            arguments[0].span(),
                        )),
                    }
                }
                "clear" | "sort" | "reverse" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects no arguments", method),
                            span,
                        });
                    };
                    Ok(Type::Void)
                }
                "insert_at_index" => {
                    if arguments.len() != 2 {
                        return Err(FusionError::Syntax {
                            message: "insert_at_index expects index and value".into(),
                            span,
                        });
                    };
                    let i = self.infer_expression(&arguments[0])?;
                    let v = self.infer_expression(&arguments[1])?;
                    if !Self::integer_type(&i) {
                        return Err(self.type_mismatch("num", i.name(), arguments[0].span()));
                    };
                    if !self.types_compatible(&inner, &v) {
                        return Err(self.type_mismatch(
                            inner.name(),
                            v.name(),
                            arguments[1].span(),
                        ));
                    };
                    Ok(Type::Void)
                }
                "remove_at_index" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "remove_at_index expects index".into(),
                            span,
                        });
                    };
                    Ok(*inner)
                }
                "contains" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "contains expects one argument".into(),
                            span,
                        });
                    };
                    let t = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&inner, &t) {
                        return Err(self.type_mismatch(
                            inner.name(),
                            t.name(),
                            arguments[0].span(),
                        ));
                    };
                    Ok(Type::Bool)
                }
                "iterate" => Ok(Type::Iterator(inner)),
                "map" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "map expects callback".into(),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Iterator(Box::new(Type::Unknown)))
                }
                "filter" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "filter expects callback".into(),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Iterator(inner))
                }
                "enumerate" => Ok(Type::Iterator(Box::new(Type::Array(Box::new(
                    Type::Unknown,
                ))))),
                "collect" => Ok(Type::Array(inner)),
                "find" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "find expects callback".into(),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Option(inner))
                }
                "any" | "all" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects callback", method),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Bool)
                }
                "reduce" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "reduce expects callback".into(),
                            span,
                        });
                    }
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Option(inner))
                }
                "take" | "skip" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects a count", method),
                            span,
                        });
                    }
                    let count_ty = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&Type::Num, &count_ty) {
                        return Err(self.type_mismatch(
                            "num",
                            count_ty.name(),
                            arguments[0].span(),
                        ));
                    }
                    Ok(Type::Iterator(inner))
                }
                "zip" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "zip expects one array or iterator".into(),
                            span,
                        });
                    }
                    let _ = self.infer_expression(&arguments[0])?;
                    Ok(Type::Iterator(Box::new(Type::Array(Box::new(
                        Type::Unknown,
                    )))))
                }
                "flatten" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "flatten expects no arguments".into(),
                            span,
                        });
                    }
                    Ok(Type::Iterator(Box::new(Type::Unknown)))
                }
                "fold" => {
                    if arguments.len() != 2 {
                        return Err(FusionError::Syntax {
                            message: "fold expects initial value and callback".into(),
                            span,
                        });
                    };
                    let _ = self.infer_expression(&arguments[0])?;
                    check_callback(self, &arguments[1])?;
                    Ok(Type::Unknown)
                }
                _ => Err(FusionError::Syntax {
                    message: format!("Unknown array method '{}'", method),
                    span,
                }),
            },
            Type::Iterator(inner) => match method {
                "map" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "map expects callback".into(),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Iterator(Box::new(Type::Unknown)))
                }
                "filter" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "filter expects callback".into(),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Iterator(inner))
                }
                "enumerate" => Ok(Type::Iterator(Box::new(Type::Array(Box::new(
                    Type::Unknown,
                ))))),
                "collect" => Ok(Type::Array(inner)),
                "find" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "find expects callback".into(),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Option(inner))
                }
                "any" | "all" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects callback", method),
                            span,
                        });
                    };
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Bool)
                }
                "reduce" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "reduce expects callback".into(),
                            span,
                        });
                    }
                    check_callback(self, &arguments[0])?;
                    Ok(Type::Option(inner))
                }
                "count" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "count expects no arguments".into(),
                            span,
                        });
                    }
                    Ok(Type::Num)
                }
                "take" | "skip" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects a count", method),
                            span,
                        });
                    }
                    let count_ty = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&Type::Num, &count_ty) {
                        return Err(self.type_mismatch(
                            "num",
                            count_ty.name(),
                            arguments[0].span(),
                        ));
                    }
                    Ok(Type::Iterator(inner))
                }
                "zip" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "zip expects one array or iterator".into(),
                            span,
                        });
                    }
                    let _ = self.infer_expression(&arguments[0])?;
                    Ok(Type::Iterator(Box::new(Type::Array(Box::new(
                        Type::Unknown,
                    )))))
                }
                "flatten" => {
                    if !arguments.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "flatten expects no arguments".into(),
                            span,
                        });
                    }
                    Ok(Type::Iterator(Box::new(Type::Unknown)))
                }
                "fold" => {
                    if arguments.len() != 2 {
                        return Err(FusionError::Syntax {
                            message: "fold expects initial value and callback".into(),
                            span,
                        });
                    };
                    let _ = self.infer_expression(&arguments[0])?;
                    check_callback(self, &arguments[1])?;
                    Ok(Type::Unknown)
                }
                _ => Err(FusionError::Syntax {
                    message: format!("Unknown iterator method '{}'", method),
                    span,
                }),
            },
            Type::HashMap(key, value) => match method {
                "insert" => {
                    if arguments.len() != 2 {
                        return Err(FusionError::Syntax {
                            message: "insert expects key and value".into(),
                            span,
                        });
                    };
                    let k = self.infer_expression(&arguments[0])?;
                    let v = self.infer_expression(&arguments[1])?;
                    if !self.types_compatible(&key, &k) {
                        return Err(self.type_mismatch(key.name(), k.name(), arguments[0].span()));
                    };
                    if !self.types_compatible(&value, &v) {
                        return Err(self.type_mismatch(
                            value.name(),
                            v.name(),
                            arguments[1].span(),
                        ));
                    };
                    self.refine_hashmap_local_type(object, &k, &v);
                    Ok(Type::Void)
                }
                "get" | "remove" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects key", method),
                            span,
                        });
                    };
                    let k = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&key, &k) {
                        return Err(self.type_mismatch(key.name(), k.name(), arguments[0].span()));
                    };
                    Ok(Type::Option(value))
                }
                "contains_key" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "contains_key expects one key".into(),
                            span,
                        });
                    }
                    let found_key = self.infer_expression(&arguments[0])?;
                    if !self.types_compatible(&key, &found_key) {
                        return Err(self.type_mismatch(
                            key.name(),
                            found_key.name(),
                            arguments[0].span(),
                        ));
                    }
                    Ok(Type::Bool)
                }
                "clear" => Ok(Type::Void),
                "keys" => Ok(Type::Array(key)),
                "values" => Ok(Type::Array(value)),
                "iterate" => Ok(Type::Iterator(Box::new(Type::Tuple(vec![*key, *value])))),
                "get_length" | "length" => Ok(Type::Num),
                "count" => Ok(Type::Num),
                "is_empty" => Ok(Type::Bool),
                _ => Err(FusionError::Syntax {
                    message: format!("Unknown hash map method '{}'", method),
                    span,
                }),
            },
            Type::String => match method {
                "create" => Ok(Type::String),
                "concatenate" | "replace" => {
                    for a in arguments {
                        let t = self.infer_expression(a)?;
                        if !matches!(t, Type::String | Type::Unknown) {
                            return Err(self.type_mismatch("string", t.name(), a.span()));
                        }
                    }
                    Ok(Type::String)
                }
                "substring" => Ok(Type::String),
                "is_empty" => Ok(Type::Bool),
                "chars" => Ok(Type::Array(Box::new(Type::String))),
                "repeat" => {
                    if arguments.len() != 1 {
                        return Err(FusionError::Syntax {
                            message: "repeat expects one count".into(),
                            span,
                        });
                    }
                    let count = self.infer_expression(&arguments[0])?;
                    if !Self::integer_type(&count) {
                        return Err(self.type_mismatch("num", count.name(), arguments[0].span()));
                    }
                    Ok(Type::String)
                }
                "slice" | "slice_from" | "slice_to" => {
                    let expected = if method == "slice" { 2 } else { 1 };
                    if arguments.len() != expected {
                        return Err(FusionError::Syntax {
                            message: format!("{} expects {} bound(s)", method, expected),
                            span,
                        });
                    }
                    for argument in arguments {
                        let bound = self.infer_expression(argument)?;
                        if !Self::integer_type(&bound) {
                            return Err(self.type_mismatch("num", bound.name(), argument.span()));
                        }
                    }
                    Ok(Type::String)
                }
                "find" => Ok(Type::Option(Box::new(Type::Num))),
                "split" => Ok(Type::Array(Box::new(Type::String))),
                "trim" | "to_uppercase" | "to_lowercase" => Ok(Type::String),
                "starts_with" | "ends_with" | "contains" => Ok(Type::Bool),
                "length" => Ok(Type::Num),
                "iterate" => Ok(Type::Iterator(Box::new(Type::String))),
                _ => Err(FusionError::Syntax {
                    message: format!("Unknown string method '{}'", method),
                    span,
                }),
            },
            Type::Option(inner) => {
                let expected_arguments = match method {
                    "is_some" | "is_none" | "unwrap" => 0,
                    "expect" | "unwrap_or" | "unwrap_or_else" | "ok_or" | "map" | "and_then" => 1,
                    _ => {
                        return Err(FusionError::Syntax {
                            message: format!("Option has no method '{}'", method),
                            span,
                        });
                    }
                };
                if arguments.len() != expected_arguments {
                    return Err(FusionError::Syntax {
                        message: format!("{} expects {} argument(s)", method, expected_arguments),
                        span,
                    });
                }
                let mut argument_types = Vec::new();
                for argument in arguments {
                    argument_types.push(self.infer_expression(argument)?);
                }
                match method {
                    "is_some" | "is_none" => Ok(Type::Bool),
                    "unwrap" | "unwrap_or_else" => Ok(*inner),
                    "expect" => {
                        if !matches!(argument_types[0], Type::String | Type::Unknown) {
                            return Err(self.type_mismatch(
                                "string",
                                argument_types[0].name(),
                                arguments[0].span(),
                            ));
                        }
                        Ok(*inner)
                    }
                    "unwrap_or" => {
                        if !self.types_compatible(&inner, &argument_types[0]) {
                            return Err(self.type_mismatch(
                                inner.name(),
                                argument_types[0].name(),
                                arguments[0].span(),
                            ));
                        }
                        Ok(*inner)
                    }
                    "ok_or" => Ok(Type::Result(inner, Box::new(argument_types[0].clone()))),
                    _ => Ok(Type::Option(Box::new(Type::Unknown))),
                }
            }
            Type::Result(ok_type, err_type) => {
                let expected_arguments = match method {
                    "is_ok" | "is_err" | "unwrap" | "unwrap_err" | "ok" | "err" => 0,
                    "expect" | "unwrap_or" | "unwrap_or_else" | "map" | "map_err" | "and_then" => 1,
                    _ => {
                        return Err(FusionError::Syntax {
                            message: format!("Result has no method '{}'", method),
                            span,
                        });
                    }
                };
                if arguments.len() != expected_arguments {
                    return Err(FusionError::Syntax {
                        message: format!("{} expects {} argument(s)", method, expected_arguments),
                        span,
                    });
                }
                let mut argument_types = Vec::new();
                for argument in arguments {
                    argument_types.push(self.infer_expression(argument)?);
                }
                match method {
                    "is_ok" | "is_err" => Ok(Type::Bool),
                    "unwrap" | "unwrap_or_else" => Ok(*ok_type),
                    "unwrap_err" => Ok(*err_type),
                    "expect" => {
                        if !matches!(argument_types[0], Type::String | Type::Unknown) {
                            return Err(self.type_mismatch(
                                "string",
                                argument_types[0].name(),
                                arguments[0].span(),
                            ));
                        }
                        Ok(*ok_type)
                    }
                    "unwrap_or" => {
                        if !self.types_compatible(&ok_type, &argument_types[0]) {
                            return Err(self.type_mismatch(
                                ok_type.name(),
                                argument_types[0].name(),
                                arguments[0].span(),
                            ));
                        }
                        Ok(*ok_type)
                    }
                    "ok" => Ok(Type::Option(ok_type)),
                    "err" => Ok(Type::Option(err_type)),
                    "map_err" => Ok(Type::Result(ok_type, Box::new(Type::Unknown))),
                    _ => Ok(Type::Result(Box::new(Type::Unknown), err_type)),
                }
            }
            Type::Struct(type_name) | Type::Enum(type_name) | Type::Generic(type_name) => {
                // Select an implementation by unifying every candidate's complete
                // target pattern with the applied receiver type. Disjoint candidates
                // are safe because coherence validation has already rejected overlap.
                let candidate_key = (type_name.clone(), method.to_string());
                let receiver_parameters = self
                    .struct_definition(&type_name)
                    .map(|definition| definition.generic_parameters.clone())
                    .or_else(|| self.enum_definition(&type_name).map(|definition| definition.generic_parameters.clone()))
                    .unwrap_or_default();
                // Infer the explicit arguments once. When a type implements the
                // same generic trait for multiple argument lists, the receiver
                // alone no longer identifies the implementation; the method
                // signature (which contains the trait parameters) participates
                // in candidate selection as well.
                let inferred_argument_types = arguments
                    .iter()
                    .map(|argument| self.infer_expression(argument))
                    .collect::<Result<Vec<_>, _>>()?;
                let selected_candidate = if let Some(candidates) =
                    self.environment.method_impl_candidates.get(&candidate_key)
                {
                    let matching: Vec<_> = candidates.iter().filter_map(|candidate| {
                        if candidate.signature.parameters.len() != arguments.len() + 1 {
                            return None;
                        }
                        let mut substitutions = HashMap::new();
                        if !Self::match_impl_target_pattern(
                            &candidate.target_pattern,
                            &inferred_object_type,
                            &mut substitutions,
                        ) {
                            return None;
                        }
                        for (parameter, found) in candidate
                            .signature
                            .parameters
                            .iter()
                            .skip(1)
                            .zip(&inferred_argument_types)
                        {
                            let expected = self.substitute_generic_type(parameter, &substitutions);
                            if !Self::unify_function_value_type(&expected, found, &mut substitutions) {
                                return None;
                            }
                            let specialized = self.substitute_generic_type(parameter, &substitutions);
                            if !self.types_compatible(&specialized, found) {
                                return None;
                            }
                        }
                        Some((candidate.clone(), substitutions))
                    }).collect();
                    match matching.as_slice() {
                        [(candidate, substitutions)] => {
                            Some((candidate.clone(), substitutions.clone()))
                        }
                        [] => {
                            return Err(FusionError::Syntax {
                                message: format!(
                                    "No implementation of '{}.{}' accepts the receiver '{}' and supplied argument types",
                                    type_name, method, inferred_object_type.name()
                                ),
                                span,
                            });
                        }
                        _ => {
                            return Err(FusionError::Syntax {
                                message: format!(
                                    "Ambiguous implementations of '{}.{}' for receiver type '{}' and supplied argument types",
                                    type_name, method, inferred_object_type.name()
                                ),
                                span,
                            });
                        }
                    }
                } else {
                    None
                };

                let (signature, impl_parameters, own_parameters, mut substitutions) =
                    if let Some((candidate, substitutions)) = selected_candidate {
                        (
                            candidate.signature,
                            candidate.impl_generic_parameters,
                            Some(candidate.own_generic_parameters),
                            substitutions,
                        )
                    } else {
                        let signature = self.method_signature(&type_name, method).cloned()
                            .ok_or_else(|| FusionError::Syntax {
                                message: format!("Unknown method '{}' for type '{}'", method, type_name),
                                span,
                            })?;
                        let impl_parameters = self.environment
                            .method_impl_generic_parameters
                            .get(&candidate_key)
                            .cloned()
                            .unwrap_or_else(|| receiver_parameters.clone());
                        (signature, impl_parameters, None, HashMap::new())
                    };
                if signature.parameters.len() != arguments.len() + 1 {
                    return Err(FusionError::Syntax { message: format!("Method '{}.{}' expects {} explicit arguments", type_name, method, signature.parameters.len().saturating_sub(1)), span });
                }

                // Candidates carry the declaration's own parameters from the generic-parameter
                // metadata; the legacy nominal-only path still derives them by name.
                let method_parameters: Vec<String> = match own_parameters {
                    Some(own) => own,
                    None => self.environment
                        .method_own_generic_parameters
                        .get(&candidate_key)
                        .cloned()
                        .unwrap_or_else(|| signature.generic_parameters.clone()),
                };
                // Legacy methods without a candidate target still derive impl
                // substitutions from the nominal receiver's declared arguments.
                if substitutions.is_empty() {
                    for (declared_parameter, impl_parameter) in
                        receiver_parameters.iter().zip(impl_parameters.iter())
                    {
                        if let Some(concrete) = receiver_substitutions.get(declared_parameter) {
                            substitutions.insert(impl_parameter.clone(), concrete.clone());
                        }
                    }
                }

                if !generic_arguments.is_empty() {
                    if generic_arguments.len() != method_parameters.len() {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Method '{}.{}' expects {} explicit generic arguments, found {}",
                                type_name, method, method_parameters.len(), generic_arguments.len()
                            ),
                            span,
                        });
                    }
                    let visible_generics = self.current_generic_parameters.clone();
                    for (parameter, argument) in method_parameters.iter().zip(generic_arguments) {
                        let resolved = self.convert_annotation_with_generics(
                            argument,
                            &visible_generics,
                            span,
                        )?;
                        substitutions.insert(parameter.clone(), resolved);
                    }
                }

                let receiver_type = inferred_object_type.clone();
                if let Some(first) = signature.parameters.first() {
                    let specialized = self.substitute_generic_type(first, &substitutions);
                    if !self.types_compatible(&specialized, &receiver_type)
                        && !matches!(specialized, Type::Unknown | Type::Generic(_))
                    {
                        return Err(self.type_mismatch(specialized.name(), receiver_type.name(), span));
                    }
                }

                for ((parameter, argument), found) in signature
                    .parameters
                    .iter()
                    .skip(1)
                    .zip(arguments)
                    .zip(&inferred_argument_types)
                {
                    let expected = self.substitute_generic_type(parameter, &substitutions);
                    let found = found.clone();
                    // Infer method-level generic parameters recursively through
                    // arrays, tuples, functions and applied nominal types. Impl
                    // parameters are already bound by the receiver and therefore
                    // must agree with that binding rather than being rebound.
                    if !Self::unify_function_value_type(&expected, &found, &mut substitutions) {
                        return Err(self.type_mismatch(expected.name(), found.name(), argument.span()));
                    }
                    let specialized = self.substitute_generic_type(parameter, &substitutions);
                    if !self.types_compatible(&specialized, &found) {
                        return Err(self.type_mismatch(specialized.name(), found.name(), argument.span()));
                    }
                }

                for parameter in &method_parameters {
                    if !substitutions.contains_key(parameter) {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Cannot infer generic type argument '{}' for method '{}.{}'; provide it explicitly",
                                parameter, type_name, method
                            ),
                            span,
                        });
                    }
                }

                Ok(self.substitute_generic_type(&signature.return_type, &substitutions))
            }
            Type::Unknown => Ok(Type::Unknown),
            other => Err(FusionError::Syntax {
                message: format!("Type '{}' has no method '{}'", other.name(), method),
                span,
            }),
        }
    }

    fn infer_struct_constructor(
        &mut self,
        name: &str,
        fields: &[(String, Expression)],
        span: Span,
    ) -> Result<Type, FusionError> {
        let definition = self.environment.structs.get(name).cloned().ok_or_else(|| FusionError::Syntax {
            message: format!("Unknown struct '{}'", name), span,
        })?;
        if fields.len() != definition.fields.len() {
            return Err(FusionError::Syntax { message: format!("Struct '{}' expects {} fields, found {}", name, definition.fields.len(), fields.len()), span });
        }
        let mut supplied = HashSet::new();
        let mut substitutions = HashMap::new();
        for (field_name, expression) in fields {
            if !supplied.insert(field_name.clone()) {
                return Err(FusionError::Syntax { message: format!("Duplicate field '{}'", field_name), span });
            }
            let expected = definition.fields.iter().find(|(field, _)| field == field_name)
                .map(|(_, ty)| ty.clone()).ok_or_else(|| FusionError::Syntax {
                    message: format!("Struct '{}' has no field '{}'", name, field_name), span,
                })?;
            let found = self.infer_expression(expression)?;
            if !Self::unify_function_value_type(&expected, &found, &mut substitutions) {
                return Err(self.type_mismatch(expected.name(), found.name(), expression.span()));
            }
            let specialized = self.substitute_generic_type(&expected, &substitutions);
            if !self.types_compatible(&specialized, &found) {
                return Err(self.type_mismatch(specialized.name(), found.name(), expression.span()));
            }
        }
        for (field_name, _) in &definition.fields {
            if !supplied.contains(field_name) {
                return Err(FusionError::Syntax { message: format!("Missing field '{}' in struct '{}'", field_name, name), span });
            }
        }
        if definition.generic_parameters.is_empty() {
            Ok(Type::Struct(name.to_string()))
        } else {
            let arguments = definition.generic_parameters.iter().map(|parameter| substitutions.get(parameter).cloned().unwrap_or(Type::Unknown)).collect();
            Ok(Type::Applied(Box::new(Type::Struct(name.to_string())), arguments))
        }
    }

    fn infer_enum_constructor(
        &mut self,
        enum_name: &str,
        variant: &str,
        arguments: &[Expression],
        span: Span,
    ) -> Result<Type, FusionError> {
        let definition = self.enum_definition(enum_name).cloned().ok_or_else(|| FusionError::Syntax {
            message: format!("Unknown enum '{}'", enum_name), span,
        })?;
        let variant_definition = definition.variants.get(variant).cloned().ok_or_else(|| FusionError::Syntax {
            message: format!("Enum '{}' has no variant '{}'", enum_name, variant), span,
        })?;
        if arguments.len() != variant_definition.fields.len() {
            return Err(FusionError::Syntax { message: format!("Variant '{}' expects {} arguments, found {}", variant, variant_definition.fields.len(), arguments.len()), span });
        }
        let mut substitutions = HashMap::new();
        for (expected, argument) in variant_definition.fields.iter().zip(arguments) {
            let found = self.infer_expression(argument)?;
            if !Self::unify_function_value_type(expected, &found, &mut substitutions) {
                return Err(self.type_mismatch(expected.name(), found.name(), argument.span()));
            }
            let specialized = self.substitute_generic_type(expected, &substitutions);
            if !self.types_compatible(&specialized, &found) {
                return Err(self.type_mismatch(specialized.name(), found.name(), argument.span()));
            }
        }
        if definition.generic_parameters.is_empty() {
            Ok(Type::Enum(enum_name.to_string()))
        } else {
            let arguments = definition.generic_parameters.iter().map(|parameter| substitutions.get(parameter).cloned().unwrap_or(Type::Unknown)).collect();
            Ok(Type::Applied(Box::new(Type::Enum(enum_name.to_string())), arguments))
        }
    }

    // ---------------------------------------------------------------------
    // Assignment checking
    // ---------------------------------------------------------------------

    fn check_assignment(
        &mut self,
        target: &Expression,
        value: &Expression,
        span: Span,
    ) -> Result<(), FusionError> {
        let value_type = self.infer_expression(value)?;

        match target {
            Expression::Identifier {
                name,
                span: target_span,
            } => {
                if let Some(variable) = self.lookup_variable(name).cloned() {
                    if !variable.mutable {
                        return Err(FusionError::CannotAssignToConst {
                            name: name.clone(),
                            span: *target_span,
                        });
                    }

                    // `__match_N` holds the value of a `match` expression and is assigned once
                    // per arm: its type is the arms' types unified, not the first arm's alone.
                    if name.starts_with("__match_") {
                        return match self.unify_match_arm_types(&variable.ty, &value_type) {
                            Some(unified) => {
                                self.set_variable_type(name, unified);
                                Ok(())
                            }
                            None => Err(FusionError::Syntax {
                                message: format!(
                                    "The arms of a match expression have different types: {} and {}",
                                    variable.ty.name(),
                                    value_type.name()
                                ),
                                span: value.span(),
                            }),
                        };
                    }

                    if !self.types_compatible(&variable.ty, &value_type) {
                        return Err(self.type_mismatch(
                            variable.ty.name(),
                            value_type.name(),
                            value.span(),
                        ));
                    }

                    return Ok(());
                }

                // Assignment to an unknown identifier is Fusion's inferred
                // declaration form:
                //
                //     x = 10
                //
                // If x does not exist in the current scope, create it with the
                // type of the assigned expression.
                self.declare_variable(name.clone(), value_type, true, *target_span)
            }

            Expression::Property {
                object,
                name,
                span: property_span,
            } => {
                if !self.property_mutable(object, name, *property_span)? {
                    return Err(FusionError::CannotAssignToConst {
                        name: name.clone(),
                        span: *property_span,
                    });
                }

                let property_type = self.property_type(object, name, *property_span)?;

                if !self.types_compatible(&property_type, &value_type) {
                    return Err(self.type_mismatch(
                        property_type.name(),
                        value_type.name(),
                        value.span(),
                    ));
                }

                Ok(())
            }

            Expression::Index {
                array,
                index,
                span: index_span,
            } => {
                let array_type = self.infer_expression(array)?;
                let index_type = self.infer_expression(index)?;

                // `map[key] = value` inserts or replaces the entry.
                if let Type::HashMap(key_type, map_value_type) = &array_type {
                    if !self.types_compatible(key_type, &index_type) {
                        return Err(self.type_mismatch(
                            key_type.name(),
                            index_type.name(),
                            index.span(),
                        ));
                    }
                    if !self.types_compatible(map_value_type, &value_type) {
                        return Err(self.type_mismatch(
                            map_value_type.name(),
                            value_type.name(),
                            value.span(),
                        ));
                    }
                    return Ok(());
                }

                if !Self::integer_type(&index_type) {
                    return Err(self.type_mismatch("num", index_type.name(), index.span()));
                }

                let element_type = match array_type {
                    Type::Array(inner) => *inner,
                    Type::Unknown => Type::Unknown,

                    other => {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Cannot assign through value of type '{}'",
                                other.name()
                            ),
                            span: *index_span,
                        });
                    }
                };

                if !self.types_compatible(&element_type, &value_type) {
                    return Err(self.type_mismatch(
                        element_type.name(),
                        value_type.name(),
                        value.span(),
                    ));
                }

                Ok(())
            }

            _ => Err(FusionError::Syntax {
                message: "Invalid assignment target".to_string(),
                span,
            }),
        }
    }

    fn check_fixed_literal_range(
        &self,
        target: &Type,
        expression: &Expression,
        span: Span,
    ) -> Result<(), FusionError> {
        // (is_negative, magnitude) of an integer literal, if the expression is one.
        let literal: Option<(bool, u128)> = match expression {
            Expression::Number { value, .. } => Some((*value < 0, value.unsigned_abs() as u128)),
            Expression::WideNumber { value, .. } => Some((false, *value)),
            Expression::Unary {
                operator: UnaryOperator::Negate,
                expression,
                ..
            } => match expression.as_ref() {
                Expression::Number { value, .. } => {
                    Some((*value > 0, value.unsigned_abs() as u128))
                }
                Expression::WideNumber { value, .. } => Some((true, *value)),
                _ => None,
            },
            _ => None,
        };
        if let (Type::Generic(name), Some((negative, magnitude))) = (target, literal) {
            if let Some(kind) = IntKind::from_name(name) {
                let fits = match WideInt::new(negative, magnitude) {
                    Some(value) => kind.contains(value),
                    None => false,
                };
                if !fits {
                    let text = if negative {
                        format!("-{}", magnitude)
                    } else {
                        magnitude.to_string()
                    };
                    return Err(FusionError::Syntax {
                        message: format!(
                            "Integer literal {} is outside the range of {}",
                            text, name
                        ),
                        span,
                    });
                }
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------------
    // Statement checking
    // ---------------------------------------------------------------------

    fn check_statement(&mut self, statement: &Statement) -> Result<(), FusionError> {
        match statement {
            Statement::VariableDeclarations { declarations, .. } => {
                for declaration in declarations {
                    let declared_type = match &declaration.declared_type {
                        Some(type_name) => Some(self.convert_annotation(type_name, declaration.span)?),
                        None => None,
                    };

                    let value_type = match &declaration.value {
                        Some(value) => Some(self.infer_expression(value)?),
                        None => None,
                    };

                    let final_type = match (declared_type, value_type) {
                        (Some(declared), Some(found)) => {
                            if let Some(initializer) = &declaration.value {
                                self.check_fixed_literal_range(
                                    &declared,
                                    initializer,
                                    declaration.span,
                                )?;
                            }
                            if !self.types_compatible(&declared, &found) {
                                return Err(self.type_mismatch(
                                    declared.name(),
                                    found.name(),
                                    declaration.span,
                                ));
                            }

                            declared
                        }

                        (Some(declared), None) => declared,

                        (None, Some(found)) => found,

                        (None, None) => {
                            return Err(FusionError::Syntax {
                                message: format!(
                                    "Variable '{}' requires a type or initializer",
                                    declaration.name
                                ),
                                span: declaration.span,
                            });
                        }
                    };

                    self.declare_variable(
                        declaration.name.clone(),
                        final_type,
                        true,
                        declaration.span,
                    )?;
                }

                Ok(())
            }

            Statement::ConstDeclaration {
                name,
                declared_type,
                value,
                storage,
                span,
                ..
            } => {
                let value_type = self.infer_expression(value)?;

                let final_type = match declared_type {
                    Some(type_name) => {
                        let declared = self.convert_annotation(type_name, *span)?;
                        self.check_fixed_literal_range(&declared, value, *span)?;

                        if !self.types_compatible(&declared, &value_type) {
                            return Err(self.type_mismatch(
                                declared.name(),
                                value_type.name(),
                                value.span(),
                            ));
                        }

                        declared
                    }

                    None => value_type,
                };

                self.declare_variable(name.clone(), final_type, storage.is_mutable(), *span)
            }

            Statement::Assignment {
                target,
                value,
                span,
            } => self.check_assignment(target, value, *span),

            Statement::Function { .. } => Ok(()),

            Statement::Struct { .. } => Ok(()),

            Statement::Enum { .. } => Ok(()),

            Statement::Main { body, .. } => {
                self.push_scope();

                let result = self.check_block(body);

                self.pop_scope();

                result
            }

            Statement::Trait { .. } => Ok(()),

            Statement::Impl { .. } => Ok(()),

            Statement::Match {
                expression,
                arms,
                span,
            } => self.check_match(expression, arms, *span),

            Statement::Defer { expression, .. } => {
                self.infer_expression(expression)?;
                Ok(())
            }

            Statement::If {
                condition,
                body,
                else_body,
                ..
            } => {
                let condition_type = self.infer_expression(condition)?;

                if !matches!(condition_type, Type::Bool | Type::Unknown) {
                    return Err(self.type_mismatch(
                        "bool",
                        condition_type.name(),
                        condition.span(),
                    ));
                }

                self.push_scope();
                let body_result = self.check_block(body);
                self.pop_scope();
                body_result?;

                if let Some(else_body) = else_body {
                    self.push_scope();
                    let result = self.check_block(else_body);
                    self.pop_scope();
                    result?;
                }

                Ok(())
            }

            Statement::While {
                condition, body, ..
            } => {
                let condition_type = self.infer_expression(condition)?;

                if !matches!(condition_type, Type::Bool | Type::Unknown) {
                    return Err(self.type_mismatch(
                        "bool",
                        condition_type.name(),
                        condition.span(),
                    ));
                }

                self.push_scope();
                self.loop_depth += 1;

                let result = self.check_block(body);

                self.loop_depth -= 1;
                self.pop_scope();

                result
            }

            Statement::For {
                variable,
                start,
                end,
                body,
                span,
            } => {
                let start_type = self.infer_expression(start)?;
                let end_type = self.infer_expression(end)?;

                if !Self::integer_type(&start_type) {
                    return Err(self.type_mismatch("num", start_type.name(), start.span()));
                }

                if !Self::integer_type(&end_type) {
                    return Err(self.type_mismatch("num", end_type.name(), end.span()));
                }

                self.push_scope();

                let result = (|| {
                    self.declare_variable(variable.clone(), Type::Num, true, *span)?;

                    self.loop_depth += 1;

                    let result = self.check_block(body);

                    self.loop_depth -= 1;

                    result
                })();

                self.pop_scope();

                result
            }

            Statement::ForEach {
                variable,
                iterable,
                body,
                span,
            } => {
                let iterable_type = self.infer_expression(iterable)?;

                let element_type = match iterable_type {
                    Type::Array(inner) => *inner,

                    Type::Iterator(inner) => *inner,
                    Type::HashMap(key, value) => Type::Tuple(vec![*key, *value]),

                    Type::Unknown => Type::Unknown,

                    other => {
                        return Err(self.type_mismatch(
                            "array or iterator",
                            other.name(),
                            iterable.span(),
                        ));
                    }
                };

                self.push_scope();

                let result = (|| {
                    self.declare_variable(variable.clone(), element_type, true, *span)?;

                    self.loop_depth += 1;

                    let result = self.check_block(body);

                    self.loop_depth -= 1;

                    result
                })();

                self.pop_scope();

                result
            }

            Statement::Return { value, span } => self.check_return(value.as_ref(), *span),

            Statement::Break { span } => {
                if self.loop_depth == 0 {
                    return Err(FusionError::Syntax {
                        message: "'break' is only valid inside a loop".to_string(),
                        span: *span,
                    });
                }

                Ok(())
            }

            Statement::Continue { span } => {
                if self.loop_depth == 0 {
                    return Err(FusionError::Syntax {
                        message: "'continue' is only valid inside a loop".to_string(),
                        span: *span,
                    });
                }

                Ok(())
            }

            Statement::Expression { expression, .. } => {
                self.infer_expression(expression)?;
                Ok(())
            }

            Statement::Import { .. } => Ok(()),

            Statement::Call { expression, .. } => {
                self.infer_expression(expression)?;
                Ok(())
            }
        }
    }

    fn check_return(&mut self, value: Option<&Expression>, span: Span) -> Result<(), FusionError> {
        let context = self
            .current_function
            .as_ref()
            .ok_or_else(|| FusionError::Syntax {
                message: "'return' is only valid inside a function".to_string(),
                span,
            })?
            .clone();

        let value_type = match value {
            Some(expression) => self.infer_expression(expression)?,

            None => Type::Void,
        };

        if let Some(expected) = context.declared_return_type {
            if let Some(expression) = value {
                self.check_fixed_literal_range(&expected, expression, span)?;
            }
            if !self.types_compatible(&expected, &value_type) {
                return Err(self.type_mismatch(expected.name(), value_type.name(), span));
            }
        } else if let Some(existing) = self
            .current_function
            .as_ref()
            .and_then(|function| function.inferred_return_type.clone())
        {
            if !self.types_compatible(&existing, &value_type) {
                return Err(self.type_mismatch(existing.name(), value_type.name(), span));
            }
        } else if let Some(function) = self.current_function.as_mut() {
            function.inferred_return_type = Some(value_type);
        }

        if let Some(function) = self.current_function.as_mut() {
            function.has_return = true;
        }

        Ok(())
    }

    fn check_block(&mut self, statements: &[Statement]) -> Result<(), FusionError> {
        for statement in statements {
            self.check_statement(statement)?;
        }

        Ok(())
    }

    // ---------------------------------------------------------------------
    // Match checking
    // ---------------------------------------------------------------------

    fn pattern_is_irrefutable(pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Identifier(_) => true,
            PatternKind::At { pattern, .. } => Self::pattern_is_irrefutable(pattern),
            PatternKind::Tuple(items) => items.iter().all(Self::pattern_is_irrefutable),
            PatternKind::Struct { fields, .. } => fields
                .iter()
                .all(|(_, item)| Self::pattern_is_irrefutable(item)),
            PatternKind::Or(items) => items.iter().any(Self::pattern_is_irrefutable),
            _ => false,
        }
    }

    fn collect_variant_coverage(pattern: &Pattern, covered: &mut HashSet<String>) {
        match &pattern.kind {
            PatternKind::Variant { name, bindings }
                if bindings.iter().all(Self::pattern_is_irrefutable) =>
            {
                let variant = name.rsplit_once("::").map(|(_, v)| v).unwrap_or(name);
                covered.insert(variant.to_string());
            }
            PatternKind::At { pattern, .. } => Self::collect_variant_coverage(pattern, covered),
            PatternKind::Or(items) => {
                for item in items {
                    Self::collect_variant_coverage(item, covered);
                }
            }
            _ => {}
        }
    }

    fn collect_bool_coverage(pattern: &Pattern, covered: &mut HashSet<bool>) {
        match &pattern.kind {
            PatternKind::Boolean(value) => {
                covered.insert(*value);
            }
            PatternKind::At { pattern, .. } => Self::collect_bool_coverage(pattern, covered),
            PatternKind::Or(items) => {
                for item in items {
                    Self::collect_bool_coverage(item, covered);
                }
            }
            _ => {}
        }
    }

    fn collect_integer_ranges(pattern: &Pattern, ranges: &mut Vec<(i128, i128)>) {
        match &pattern.kind {
            PatternKind::Number(value) => ranges.push((*value as i128, *value as i128 + 1)),
            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                let exclusive_end = *end as i128 + if *inclusive { 1 } else { 0 };
                ranges.push((*start as i128, exclusive_end));
            }
            PatternKind::At { pattern, .. } => Self::collect_integer_ranges(pattern, ranges),
            PatternKind::Or(items) => {
                for item in items {
                    Self::collect_integer_ranges(item, ranges);
                }
            }
            _ => {}
        }
    }

    fn check_match(
        &mut self,
        expression: &Expression,
        arms: &[MatchArm],
        span: Span,
    ) -> Result<(), FusionError> {
        let expression_type = self.infer_expression(expression)?;
        let mut has_catch_all = false;
        let mut covered_variants = HashSet::new();
        let mut covered_booleans = HashSet::new();
        let mut seen_literals = HashSet::new();
        let mut integer_ranges: Vec<(i128, i128)> = Vec::new();

        for arm in arms {
            if has_catch_all {
                return Err(FusionError::Syntax {
                    message: "Unreachable match arm after an irrefutable pattern".to_string(),
                    span: arm.pattern.span,
                });
            }

            let bindings = self.check_pattern(&arm.pattern, &expression_type)?;
            if arm.guard.is_none() {
                if Self::pattern_is_irrefutable(&arm.pattern) {
                    has_catch_all = true;
                } else {
                    let mut arm_variants = HashSet::new();
                    Self::collect_variant_coverage(&arm.pattern, &mut arm_variants);
                    if arm_variants
                        .iter()
                        .any(|variant| covered_variants.contains(variant))
                    {
                        return Err(FusionError::Syntax {
                            message: "Duplicate or unreachable enum variant pattern".into(),
                            span: arm.pattern.span,
                        });
                    }
                    covered_variants.extend(arm_variants);
                    let mut bools_in_arm = HashSet::new();
                    Self::collect_bool_coverage(&arm.pattern, &mut bools_in_arm);
                    for value in bools_in_arm {
                        let key = format!("bool:{}", value);
                        if !seen_literals.insert(key) {
                            return Err(FusionError::Syntax {
                                message: "Duplicate boolean match pattern".into(),
                                span: arm.pattern.span,
                            });
                        }
                        covered_booleans.insert(value);
                    }

                    let mut arm_ranges = Vec::new();
                    Self::collect_integer_ranges(&arm.pattern, &mut arm_ranges);
                    for (start, end) in arm_ranges {
                        if start >= end {
                            return Err(FusionError::Syntax {
                                message: "Integer match range is empty or reversed".into(),
                                span: arm.pattern.span,
                            });
                        }
                        if integer_ranges
                            .iter()
                            .any(|(old_start, old_end)| start < *old_end && *old_start < end)
                        {
                            return Err(FusionError::Syntax {
                                message: "Overlapping integer match patterns are unreachable"
                                    .into(),
                                span: arm.pattern.span,
                            });
                        }
                        integer_ranges.push((start, end));
                    }

                    let mut literal_keys = Vec::new();
                    Self::collect_non_integer_literal_keys(&arm.pattern, &mut literal_keys);
                    for key in literal_keys {
                        if !seen_literals.insert(key.clone()) {
                            return Err(FusionError::Syntax {
                                message: format!("Duplicate match pattern '{}'", key),
                                span: arm.pattern.span,
                            });
                        }
                    }

                    // A fully covered finite domain makes every later unguarded
                    // arm unreachable. Nested payload constraints do not count
                    // as covering an entire enum variant.
                    let finite_domain_covered = match &expression_type {
                        Type::Bool => covered_booleans.len() == 2,
                        Type::Option(_) | Type::Result(_, _) => {
                            Self::builtin_variant_names(&expression_type)
                                .map(|required| {
                                    required
                                        .iter()
                                        .all(|variant| covered_variants.contains(*variant))
                                })
                                .unwrap_or(false)
                        }
                        Type::Enum(enum_name) => self
                            .enum_definition(enum_name)
                            .map(|definition| {
                                !definition.variants.is_empty()
                                    && definition.variants.keys().all(|name| covered_variants.contains(name))
                            })
                            .unwrap_or(false),
                        Type::Applied(constructor, _) if matches!(constructor.as_ref(), Type::Enum(_)) => {
                            let Type::Enum(enum_name) = constructor.as_ref() else { unreachable!() };
                            self.enum_definition(enum_name).map(|definition| {
                                !definition.variants.is_empty()
                                    && definition.variants.keys().all(|name| covered_variants.contains(name))
                            }).unwrap_or(false)
                        }
                        _ => false,
                    };
                    if finite_domain_covered {
                        has_catch_all = true;
                    }
                }
            }

            self.push_scope();
            let result = (|| {
                for (name, binding_type) in bindings {
                    self.declare_variable(name, binding_type, true, arm.pattern.span)?;
                }
                if let Some(guard) = &arm.guard {
                    let guard_type = self.infer_expression(guard)?;
                    if !matches!(guard_type, Type::Bool | Type::Unknown) {
                        return Err(self.type_mismatch("bool", guard_type.name(), guard.span()));
                    }
                }
                self.check_block(&arm.body)
            })();
            self.pop_scope();
            result?;
        }

        if has_catch_all {
            return Ok(());
        }
        let builtin_variants = Self::builtin_variant_names(&expression_type);
        match expression_type {
            Type::Enum(enum_name) => {
                let definition =
                    self.enum_definition(&enum_name)
                        .ok_or_else(|| FusionError::Syntax {
                            message: format!("Unknown enum '{}'", enum_name),
                            span,
                        })?;
                for variant_name in definition.variants.keys() {
                    if !covered_variants.contains(variant_name) {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Non-exhaustive match: missing variant '{}'",
                                variant_name
                            ),
                            span,
                        });
                    }
                }
            }
            Type::Applied(constructor, _) if matches!(constructor.as_ref(), Type::Enum(_)) => {
                let Type::Enum(enum_name) = *constructor else { unreachable!() };
                let definition = self.enum_definition(&enum_name).ok_or_else(|| FusionError::Syntax {
                    message: format!("Unknown enum '{}'", enum_name), span,
                })?;
                for variant_name in definition.variants.keys() {
                    if !covered_variants.contains(variant_name) {
                        return Err(FusionError::Syntax {
                            message: format!("Non-exhaustive match: missing variant '{}'", variant_name), span,
                        });
                    }
                }
            }
            Type::Bool => {
                if covered_booleans.len() != 2 {
                    return Err(FusionError::Syntax {
                        message: "Non-exhaustive boolean match".into(),
                        span,
                    });
                }
            }
            Type::Option(_) | Type::Result(_, _) => {
                if let Some(required) = builtin_variants {
                    for variant_name in required {
                        if !covered_variants.contains(*variant_name) {
                            return Err(FusionError::Syntax {
                                message: format!(
                                    "Non-exhaustive match: missing variant '{}'",
                                    variant_name
                                ),
                                span,
                            });
                        }
                    }
                }
            }
            Type::Unknown => {}
            _ => {
                return Err(FusionError::Syntax {
                    message: "Match over this type requires a wildcard or irrefutable arm".into(),
                    span,
                })
            }
        }
        Ok(())
    }

    fn collect_non_integer_literal_keys(pattern: &Pattern, keys: &mut Vec<String>) {
        match &pattern.kind {
            PatternKind::Float(value) => keys.push(format!("float:{:?}", value)),
            PatternKind::String(value) => keys.push(format!("string:{}", value)),
            PatternKind::At { pattern, .. } => {
                Self::collect_non_integer_literal_keys(pattern, keys)
            }
            PatternKind::Or(items) => {
                for item in items {
                    Self::collect_non_integer_literal_keys(item, keys);
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------------
    // Return analysis
    // ---------------------------------------------------------------------

    fn block_returns(&mut self, statements: &[Statement]) -> bool {
        for statement in statements {
            match statement {
                Statement::Return { .. } => return true,
                Statement::If {
                    body,
                    else_body: Some(else_body),
                    ..
                } => {
                    if self.block_returns(body) && self.block_returns(else_body) {
                        return true;
                    }
                }
                Statement::Match {
                    expression, arms, ..
                } => {
                    if arms.is_empty() || !arms.iter().all(|arm| self.block_returns(&arm.body)) {
                        continue;
                    }
                    let has_catch_all = arms.iter().any(|arm| {
                        arm.guard.is_none() && Self::pattern_is_irrefutable(&arm.pattern)
                    });
                    let expression_type =
                        self.infer_expression(expression).unwrap_or(Type::Unknown);
                    let exhaustive = if has_catch_all {
                        true
                    } else {
                        match expression_type {
                            Type::Bool => {
                                let mut covered = HashSet::new();
                                for arm in arms.iter().filter(|arm| arm.guard.is_none()) {
                                    Self::collect_bool_coverage(&arm.pattern, &mut covered);
                                }
                                covered.len() == 2
                            }
                            Type::Option(_) | Type::Result(_, _) => {
                                let mut covered = HashSet::new();
                                for arm in arms.iter().filter(|arm| arm.guard.is_none()) {
                                    Self::collect_variant_coverage(&arm.pattern, &mut covered);
                                }
                                Self::builtin_variant_names(&expression_type)
                                    .map(|required| {
                                        required
                                            .iter()
                                            .all(|variant| covered.contains(*variant))
                                    })
                                    .unwrap_or(false)
                            }
                            Type::Enum(ref name) => {
                                let mut covered = HashSet::new();
                                for arm in arms.iter().filter(|arm| arm.guard.is_none()) {
                                    Self::collect_variant_coverage(&arm.pattern, &mut covered);
                                }
                                self.enum_definition(name).map(|definition| {
                                    !definition.variants.is_empty()
                                        && definition.variants.keys().all(|variant| covered.contains(variant))
                                }).unwrap_or(false)
                            }
                            Type::Applied(ref constructor, _) if matches!(constructor.as_ref(), Type::Enum(_)) => {
                                let Type::Enum(name) = constructor.as_ref() else { unreachable!() };
                                let mut covered = HashSet::new();
                                for arm in arms.iter().filter(|arm| arm.guard.is_none()) {
                                    Self::collect_variant_coverage(&arm.pattern, &mut covered);
                                }
                                self.enum_definition(name).map(|definition| {
                                    !definition.variants.is_empty()
                                        && definition.variants.keys().all(|variant| covered.contains(variant))
                                }).unwrap_or(false)
                            }
                            _ => false,
                        }
                    };
                    if exhaustive {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    // ---------------------------------------------------------------------
    // Function checking
    // ---------------------------------------------------------------------

    fn check_function_body(
        &mut self,
        name: &str,
        generic_parameters: &[String],
        generic_parameter_metadata: &[GenericParameter],
        parameters: &[Parameter],
        return_type: Option<&TypeAnnotation>,
        body: &[Statement],
        is_async: bool,
        span: Span,
    ) -> Result<(), FusionError> {
        let mut generic_set = HashSet::new();

        for parameter in generic_parameters {
            if !generic_set.insert(parameter.clone()) {
                return Err(FusionError::Syntax {
                    message: format!("Duplicate generic parameter '{}'", parameter),
                    span,
                });
            }
        }

        let declared_return_type = match return_type {
            Some(type_name) => {
                Some(self.convert_annotation_with_generics(type_name, generic_parameters, span)?)
            }

            None => None,
        };

        let previous_function = self.current_function.take();
        let previous_function_symbol = self.current_function_symbol.replace(name.to_string());
        let previous_generic_parameters = std::mem::replace(
            &mut self.current_generic_parameters,
            generic_parameters.to_vec(),
        );

        self.current_function = Some(FunctionContext {
            declared_return_type,
            inferred_return_type: None,
            has_return: false,
        });

        self.push_scope();

        // Validate generic trait-bound applications before exposing their methods.
        // A bound such as `T: Convert<string>` must carry exactly the number of
        // arguments declared by Convert, and each argument must be a valid type
        // expression in the enclosing generic scope.
        for generic in GenericParameter::from_names(
            generic_parameters,
            generic_parameter_metadata,
            span,
        ) {
            for bound in &generic.bounds {
                let Some(declared_parameters) = self
                    .environment
                    .trait_generic_parameters
                    .get(&bound.trait_name)
                else {
                    return Err(FusionError::Syntax {
                        message: format!("Unknown trait '{}' in generic bound", bound.trait_name),
                        span,
                    });
                };

                if bound.arguments.len() != declared_parameters.len() {
                    return Err(FusionError::Syntax {
                        message: format!(
                            "Trait '{}' expects {} generic argument(s) in this bound, found {}",
                            bound.trait_name,
                            declared_parameters.len(),
                            bound.arguments.len()
                        ),
                        span,
                    });
                }

                for argument in &bound.arguments {
                    self.convert_annotation_with_generics(
                        &TypeAnnotation::new(argument.clone()),
                        generic_parameters,
                        span,
                    )?;
                }
            }
        }

        // Expose methods from each declared trait bound on its generic receiver.
        // These are temporary checker entries: the source remains generic and no
        // concrete implementation is selected until a call site supplies a type.
        let mut previous_bound_methods = Vec::new();
        for generic in GenericParameter::from_names(
            generic_parameters,
            generic_parameter_metadata,
            span,
        ) {
            for bound in &generic.bounds {
                let Some(methods) = self.trait_methods(&bound.trait_name).cloned() else {
                    continue;
                };
                // A generic trait's method signatures are written in terms of the trait's own
                // parameters (`Convert<T>`: `fn convert(value: T) -> T`). Put those parameters
                // in scope and substitute the bound's arguments, so `U: Convert<string>`
                // exposes `convert(value: string) -> string` on `U`.
                let trait_parameters = self
                    .environment
                    .trait_generic_parameters
                    .get(&bound.trait_name)
                    .cloned()
                    .unwrap_or_default();
                let mut trait_scope: Vec<String> = generic_parameters.to_vec();
                for trait_parameter in &trait_parameters {
                    if !trait_scope.contains(trait_parameter) {
                        trait_scope.push(trait_parameter.clone());
                    }
                }
                let mut trait_substitutions: HashMap<String, Type> = HashMap::new();
                for (trait_parameter, argument) in trait_parameters.iter().zip(&bound.arguments) {
                    let argument_type = self.convert_annotation_with_generics(
                        &TypeAnnotation::new(argument.clone()),
                        generic_parameters,
                        span,
                    )?;
                    trait_substitutions.insert(trait_parameter.clone(), argument_type);
                }
                for method in methods {
                    let mut method_parameters = Vec::new();
                    let has_receiver = method.parameters.first().is_some_and(|p| p.name == "self");
                    if has_receiver {
                        method_parameters.push(Type::Generic(generic.name.clone()));
                    } else {
                        method_parameters.push(Type::Generic(generic.name.clone()));
                    }
                    for parameter in method.parameters.iter().skip(if has_receiver { 1 } else { 0 }) {
                        method_parameters.push(match parameter.type_name.as_ref() {
                            Some(annotation) => {
                                let converted = self.convert_annotation_with_generics(
                                    annotation,
                                    &trait_scope,
                                    parameter.span,
                                )?;
                                self.substitute_generic_type(&converted, &trait_substitutions)
                            }
                            None => Type::Unknown,
                        });
                    }
                    let method_return = match method.return_type.as_ref() {
                        Some(name) => {
                            let converted = self.convert_annotation_with_generics(
                                name,
                                &trait_scope,
                                method.span,
                            )?;
                            self.substitute_generic_type(&converted, &trait_substitutions)
                        }
                        None => Type::Void,
                    };
                    let key = (generic.name.clone(), method.name.clone());
                    previous_bound_methods.push((key.clone(), self.environment.methods.get(&key).cloned()));
                    self.environment.methods.insert(key, FunctionType {
                        parameters: method_parameters,
                        return_type: method_return,
                        generic_parameters: Vec::new(),
                    });
                }
            }
        }

        let result = (|| {
            for parameter in parameters {
                let parameter_type = match &parameter.type_name {
                    Some(type_name) => self.convert_annotation_with_generics(
                        type_name,
                        generic_parameters,
                        parameter.span,
                    )?,

                    None => Type::Unknown,
                };

                self.declare_variable(
                    parameter.name.clone(),
                    parameter_type,
                    true,
                    parameter.span,
                )?;
            }

            self.check_block(body)?;

            let context = self
                .current_function
                .as_ref()
                .expect("function context exists")
                .clone();

            if context.declared_return_type.is_some()
                && context.declared_return_type != Some(Type::Void)
                && !self.block_returns(body)
            {
                return Err(FusionError::Syntax {
                    message: format!(
                        "Function '{}' may reach the end without returning a value",
                        name
                    ),
                    span,
                });
            }

            if context.declared_return_type.is_none()
                && context.has_return
                && !self.block_returns(body)
            {
                return Err(FusionError::Syntax {
                    message: format!("Function '{}' may reach the end without returning", name),
                    span,
                });
            }

            Ok(())
        })();

        // Capture the body-inferred return type before restoring the
        // enclosing function context.
        let inferred_return_type = self
            .current_function
            .as_ref()
            .and_then(|context| context.inferred_return_type.clone())
            .unwrap_or(Type::Void);

        self.pop_scope();
        for (key, previous) in previous_bound_methods.into_iter().rev() {
            if let Some(signature) = previous {
                self.environment.methods.insert(key, signature);
            } else {
                self.environment.methods.remove(&key);
            }
        }
        self.current_function = previous_function;
        self.current_function_symbol = previous_function_symbol;
        self.current_generic_parameters = previous_generic_parameters;

        if let Err(error) = result {
            return Err(error);
        }

        // Publish inferred return types for functions without an explicit
        // return annotation. The registration pass uses `Unknown` so forward
        // calls can still be resolved before the body is checked.
        if return_type.is_none() {
            let final_return_type = if is_async {
                Type::Task(Box::new(inferred_return_type))
            } else {
                inferred_return_type
            };

            if let Some(function) = self.environment.functions.get_mut(name) {
                function.return_type = final_return_type;
            }
        }

        Ok(())
    }

    fn validate_trait_method(
        &self,
        method: &TraitMethod,
        generic_parameters: &[String],
    ) -> Result<(), FusionError> {
        let mut names = HashSet::new();

        for parameter in &method.parameters {
            if !names.insert(parameter.name.clone()) {
                return Err(FusionError::Syntax {
                    message: format!("Duplicate parameter '{}'", parameter.name),
                    span: parameter.span,
                });
            }

            if let Some(type_name) = &parameter.type_name {
                self.convert_annotation_with_generics(type_name, generic_parameters, parameter.span)?;
            }
        }

        if let Some(return_type) = &method.return_type {
            self.convert_annotation_with_generics(return_type, generic_parameters, method.span)?;
        }

        Ok(())
    }

    fn check_impl_target_overlap(left: &Type, right: &Type) -> bool {
        fn resolve(ty: &Type, substitutions: &HashMap<String, Type>) -> Type {
            match ty {
                Type::Generic(name) => substitutions
                    .get(name)
                    .map(|bound| resolve(bound, substitutions))
                    .unwrap_or_else(|| ty.clone()),
                Type::Array(inner) => Type::Array(Box::new(resolve(inner, substitutions))),
                Type::Tuple(items) => Type::Tuple(
                    items.iter().map(|item| resolve(item, substitutions)).collect(),
                ),
                Type::Iterator(inner) => Type::Iterator(Box::new(resolve(inner, substitutions))),
                Type::HashMap(key, value) => Type::HashMap(
                    Box::new(resolve(key, substitutions)),
                    Box::new(resolve(value, substitutions)),
                ),
                Type::Option(inner) => Type::Option(Box::new(resolve(inner, substitutions))),
                Type::Result(ok, error) => Type::Result(
                    Box::new(resolve(ok, substitutions)),
                    Box::new(resolve(error, substitutions)),
                ),
                Type::Task(inner) => Type::Task(Box::new(resolve(inner, substitutions))),
                Type::Applied(constructor, arguments) => Type::Applied(
                    Box::new(resolve(constructor, substitutions)),
                    arguments.iter().map(|arg| resolve(arg, substitutions)).collect(),
                ),
                Type::Function(parameters, result) => Type::Function(
                    parameters.iter().map(|arg| resolve(arg, substitutions)).collect(),
                    Box::new(resolve(result, substitutions)),
                ),
                _ => ty.clone(),
            }
        }

        fn occurs(name: &str, ty: &Type, substitutions: &HashMap<String, Type>) -> bool {
            match &resolve(ty, substitutions) {
                Type::Generic(other) => other == name,
                Type::Array(inner)
                | Type::Iterator(inner)
                | Type::Option(inner)
                | Type::Task(inner) => occurs(name, inner, substitutions),
                Type::Tuple(items) => items.iter().any(|item| occurs(name, item, substitutions)),
                Type::HashMap(key, value) | Type::Result(key, value) => {
                    occurs(name, key, substitutions) || occurs(name, value, substitutions)
                }
                Type::Applied(constructor, arguments) => {
                    occurs(name, constructor, substitutions)
                        || arguments.iter().any(|arg| occurs(name, arg, substitutions))
                }
                Type::Function(parameters, result) => {
                    parameters.iter().any(|arg| occurs(name, arg, substitutions))
                        || occurs(name, result, substitutions)
                }
                _ => false,
            }
        }

        fn unify(left: &Type, right: &Type, substitutions: &mut HashMap<String, Type>) -> bool {
            let left = resolve(left, substitutions);
            let right = resolve(right, substitutions);
            if left == right {
                return true;
            }
            match (&left, &right) {
                (Type::Generic(name), other) | (other, Type::Generic(name)) => {
                    if occurs(name, other, substitutions) {
                        return false;
                    }
                    substitutions.insert(name.clone(), other.clone());
                    true
                }
                (Type::Array(a), Type::Array(b))
                | (Type::Iterator(a), Type::Iterator(b))
                | (Type::Option(a), Type::Option(b))
                | (Type::Task(a), Type::Task(b)) => unify(a, b, substitutions),
                (Type::Tuple(a), Type::Tuple(b)) => {
                    a.len() == b.len()
                        && a.iter().zip(b).all(|(a, b)| unify(a, b, substitutions))
                }
                (Type::HashMap(ak, av), Type::HashMap(bk, bv))
                | (Type::Result(ak, av), Type::Result(bk, bv)) => {
                    unify(ak, bk, substitutions) && unify(av, bv, substitutions)
                }
                (Type::Applied(ac, aa), Type::Applied(bc, ba)) => {
                    aa.len() == ba.len()
                        && unify(ac, bc, substitutions)
                        && aa.iter().zip(ba).all(|(a, b)| unify(a, b, substitutions))
                }
                (Type::Function(ap, ar), Type::Function(bp, br)) => {
                    ap.len() == bp.len()
                        && ap.iter().zip(bp).all(|(a, b)| unify(a, b, substitutions))
                        && unify(ar, br, substitutions)
                }
                (Type::Struct(a), Type::Struct(b)) | (Type::Enum(a), Type::Enum(b)) => a == b,
                _ => false,
            }
        }

        fn rename_variables(ty: &Type, prefix: &str) -> Type {
            match ty {
                Type::Generic(name) => Type::Generic(format!("{}{}", prefix, name)),
                Type::Array(inner) => Type::Array(Box::new(rename_variables(inner, prefix))),
                Type::Tuple(items) => Type::Tuple(
                    items.iter().map(|item| rename_variables(item, prefix)).collect(),
                ),
                Type::Iterator(inner) => Type::Iterator(Box::new(rename_variables(inner, prefix))),
                Type::HashMap(key, value) => Type::HashMap(
                    Box::new(rename_variables(key, prefix)),
                    Box::new(rename_variables(value, prefix)),
                ),
                Type::Option(inner) => Type::Option(Box::new(rename_variables(inner, prefix))),
                Type::Result(ok, error) => Type::Result(
                    Box::new(rename_variables(ok, prefix)),
                    Box::new(rename_variables(error, prefix)),
                ),
                Type::Task(inner) => Type::Task(Box::new(rename_variables(inner, prefix))),
                Type::Applied(constructor, arguments) => Type::Applied(
                    Box::new(rename_variables(constructor, prefix)),
                    arguments.iter().map(|arg| rename_variables(arg, prefix)).collect(),
                ),
                Type::Function(parameters, result) => Type::Function(
                    parameters.iter().map(|arg| rename_variables(arg, prefix)).collect(),
                    Box::new(rename_variables(result, prefix)),
                ),
                _ => ty.clone(),
            }
        }

        let left = rename_variables(left, "__impl_left::");
        let right = rename_variables(right, "__impl_right::");
        unify(&left, &right, &mut HashMap::new())
    }

    fn check_impl(
        &mut self,
        trait_name: Option<&String>,
        trait_arguments: &[TypeExpr],
        impl_generic_parameters: &[String],
        target_annotation: &TypeAnnotation,
        methods: &[Statement],
        span: Span,
    ) -> Result<(), FusionError> {
        let type_name = target_annotation.nominal_name().ok_or_else(|| FusionError::Syntax {
            message: format!("Impl target '{}' must be a nominal type application", target_annotation),
            span,
        })?;
        if !self.has_struct_definition(type_name) && !self.has_enum_definition(type_name) {
            return Err(FusionError::Syntax {
                message: format!("Cannot implement methods for unknown type '{}'", type_name),
                span,
            });
        }

        let target_pattern = self.convert_annotation_with_generics(
            target_annotation, impl_generic_parameters, span
        )?;
        let (resolved_target_name, _) = self.nominal_type_and_substitutions(&target_pattern)
            .ok_or_else(|| FusionError::Syntax {
                message: format!("Invalid impl target pattern '{}'", target_annotation),
                span,
            })?;
        if resolved_target_name != type_name {
            return Err(FusionError::Syntax {
                message: format!("Impl target '{}' does not resolve to '{}'", target_annotation, type_name),
                span,
            });
        }
        let trait_argument_patterns = if let Some(trait_symbol) = trait_name {
            let declared_parameters = self.environment.trait_generic_parameters
                .get(trait_symbol)
                .cloned()
                .unwrap_or_default();
            if trait_arguments.len() != declared_parameters.len() {
                return Err(FusionError::Syntax {
                    message: format!(
                        "Trait '{}' expects {} type argument(s), but implementation supplies {}",
                        trait_symbol, declared_parameters.len(), trait_arguments.len()
                    ),
                    span,
                });
            }
            trait_arguments.iter()
                .map(|argument| self.convert_type_expr(argument, impl_generic_parameters, true, span))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            if !trait_arguments.is_empty() {
                return Err(FusionError::Syntax {
                    message: "Inherent implementations cannot specify trait arguments".into(),
                    span,
                });
            }
            Vec::new()
        };

        // An impl parameter may occur in either the target or the trait arguments.
        for parameter in impl_generic_parameters {
            let used_in_target = target_annotation.expression().mentions(parameter);
            let used_in_trait_arguments = trait_arguments.iter().any(|arg| arg.mentions(parameter));
            if !used_in_target && !used_in_trait_arguments {
                return Err(FusionError::Syntax {
                    message: format!(
                        "Impl generic parameter '{}' is not used in the target or trait arguments",
                        parameter
                    ),
                    span,
                });
            }
        }
        let mut seen_impl_parameters = HashSet::new();
        for parameter in impl_generic_parameters {
            if !seen_impl_parameters.insert(parameter) {
                return Err(FusionError::Syntax {
                    message: format!("Duplicate impl generic parameter '{}'", parameter),
                    span,
                });
            }
        }
        if let Some(trait_name) = trait_name {
            if self.trait_methods(trait_name).is_none() {
                return Err(FusionError::Syntax {
                    message: format!("Unknown trait '{}'", trait_name),
                    span,
                });
            }

            // Compare the target and trait arguments together. This permits distinct
            // concrete applications of one generic trait, while rejecting duplicate
            // or overlapping generic implementations.
            let combined_pattern = Type::Tuple(
                std::iter::once(target_pattern.clone())
                    .chain(trait_argument_patterns.iter().cloned())
                    .collect(),
            );
            if let Some(existing) = self.environment.trait_impl_candidates.get(trait_name) {
                for candidate in existing {
                    let existing_combined = Type::Tuple(
                        std::iter::once(candidate.target_pattern.clone())
                            .chain(candidate.trait_argument_patterns.iter().cloned())
                            .collect(),
                    );
                    if Self::check_impl_target_overlap(&existing_combined, &combined_pattern) {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Overlapping implementations of trait '{}' for target '{}' with the supplied trait arguments",
                                trait_name, target_annotation
                            ),
                            span,
                        });
                    }
                }
            }
            self.environment.trait_impl_candidates
                .entry(trait_name.clone())
                .or_default()
                .push(TraitImplCandidate {
                    target_pattern: target_pattern.clone(),
                    trait_argument_patterns: trait_argument_patterns.clone(),
                    impl_generic_parameters: impl_generic_parameters.to_vec(),
                });
        }

        if let Some(trait_name) = trait_name {
            if let Some(required) = self.trait_methods(trait_name).cloned() {
                let trait_parameters = self.environment.trait_generic_parameters
                    .get(trait_name).cloned().unwrap_or_default();
                let trait_substitutions: HashMap<String, Type> = trait_parameters
                    .iter()
                    .cloned()
                    .zip(trait_argument_patterns.iter().cloned())
                    .collect();

                for required_method in required {
                    let found = methods.iter().find(|m| matches!(m, Statement::Function { name, .. } if name == &required_method.name));
                    let Some(Statement::Function {
                        generic_parameters: found_generics,
                        parameters: found_parameters,
                        return_type: found_return,
                        span: found_span,
                        ..
                    }) = found else {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Impl of trait '{}' for '{}' is missing method '{}'",
                                trait_name, type_name, required_method.name
                            ),
                            span,
                        });
                    };

                    // Trait declarations omit the concrete receiver type: `fn read()`
                    // is implemented as `fn read(self: ConcreteType)`. Exclude that
                    // implementation-only receiver when comparing the declared method
                    // parameters, but retain it in the stored implementation signature
                    // used by method dispatch.
                    let impl_signature_parameters = if found_parameters
                        .first()
                        .map(|parameter| parameter.name == "self")
                        .unwrap_or(false)
                        && !required_method.parameters
                            .first()
                            .map(|parameter| parameter.name == "self")
                            .unwrap_or(false)
                    {
                        &found_parameters[1..]
                    } else {
                        found_parameters.as_slice()
                    };

                    if impl_signature_parameters.len() != required_method.parameters.len() {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Method '{}' in implementation of trait '{}' has {} parameter(s), but the trait requires {}",
                                required_method.name, trait_name, impl_signature_parameters.len(), required_method.parameters.len()
                            ),
                            span: *found_span,
                        });
                    }

                    let mut impl_method_generics = impl_generic_parameters.to_vec();
                    impl_method_generics.extend(found_generics.iter().cloned());
                    let trait_method_generics = trait_parameters.clone();

                    for (trait_parameter, impl_parameter) in required_method.parameters.iter().zip(impl_signature_parameters.iter()) {
                        let expected = match &trait_parameter.type_name {
                            Some(annotation) => self.convert_annotation_with_generics(
                                annotation, &trait_method_generics, trait_parameter.span
                            )?,
                            None => Type::Unknown,
                        };
                        let expected = self.substitute_generic_type(&expected, &trait_substitutions);
                        let actual = match &impl_parameter.type_name {
                            Some(annotation) => self.convert_annotation_with_generics(
                                annotation, &impl_method_generics, impl_parameter.span
                            )?,
                            None => Type::Unknown,
                        };
                        if expected != Type::Unknown && actual != Type::Unknown
                            && !self.types_compatible(&expected, &actual)
                        {
                            return Err(FusionError::Syntax {
                                message: format!(
                                    "Method '{}' parameter '{}' has type '{}', but trait '{}' requires '{}' after generic substitution",
                                    required_method.name, impl_parameter.name, actual.name(), trait_name, expected.name()
                                ),
                                span: impl_parameter.span,
                            });
                        }
                    }

                    let expected_return = match &required_method.return_type {
                        Some(annotation) => self.convert_annotation_with_generics(
                            annotation, &trait_method_generics, required_method.span
                        )?,
                        None => Type::Void,
                    };
                    let expected_return = self.substitute_generic_type(&expected_return, &trait_substitutions);
                    let actual_return = match found_return {
                        Some(annotation) => self.convert_annotation_with_generics(
                            annotation, &impl_method_generics, *found_span
                        )?,
                        None => Type::Void,
                    };
                    if expected_return != Type::Unknown && actual_return != Type::Unknown
                        && !self.types_compatible(&expected_return, &actual_return)
                    {
                        return Err(FusionError::Syntax {
                            message: format!(
                                "Method '{}' returns '{}', but trait '{}' requires '{}' after generic substitution",
                                required_method.name, actual_return.name(), trait_name, expected_return.name()
                            ),
                            span: *found_span,
                        });
                    }
                }
            }
        }

        for method in methods {
            match method {
                Statement::Function {
                    name,
                    generic_parameters,
                    generic_parameter_metadata,
                    parameters,
                    return_type,
                    body,
                    is_async,
                    span,
                    ..
                } => {
                    let parameter_types = parameters
                        .iter()
                        .map(|p| match &p.type_name {
                            Some(t) => {
                                self.convert_annotation_with_generics(t, generic_parameters, p.span)
                            }
                            None => Ok(Type::Unknown),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let ret = match return_type {
                        Some(t) => self.convert_annotation_with_generics(t, generic_parameters, *span)?,
                        None => Type::Void,
                    };
                    let signature = FunctionType {
                        parameters: parameter_types,
                        return_type: if *is_async {
                            Type::Task(Box::new(ret))
                        } else {
                            ret
                        },
                        generic_parameters: generic_parameters.clone(),
                    };
                    self.environment
                        .methods
                        .insert((type_name.to_string(), name.clone()), signature.clone());
                    let mut is_selected_for_dispatch = true;
                    if let Some(receiver_id) =
                        self.environment.nominal_type_ids.get(type_name).cloned()
                    {
                        let preferred = self
                            .environment
                            .method_definition_ids
                            .get(&(type_name.to_string(), name.clone()));
                        let current_scope = match trait_name {
                            None => Some("inherent".to_string()),
                            Some(trait_symbol) => self
                                .environment
                                .trait_definition_ids
                                .get(trait_symbol)
                                .map(|id| format!("{}::{}", id.module, id.name)),
                        };
                        is_selected_for_dispatch = preferred
                            .map(|id| id.scope.first().cloned() == current_scope)
                            .unwrap_or(true);
                        if is_selected_for_dispatch {
                            self.environment
                                .methods_by_id
                                .insert((receiver_id, name.clone()), signature.clone());
                        }
                    }
                    if is_selected_for_dispatch {
                        let target_key = (type_name.to_string(), name.clone());
                        let own_generic_parameters = GenericParameter::own_names(
                            generic_parameters,
                            generic_parameter_metadata,
                            impl_generic_parameters,
                        );
                        self.environment.method_own_generic_parameters
                            .insert(target_key.clone(), own_generic_parameters.clone());
                        let existing_candidates = self.environment
                            .method_impl_candidates
                            .get(&target_key)
                            .cloned()
                            .unwrap_or_default();
                        for existing in &existing_candidates {
                            let duplicate = if existing.is_trait_impl && trait_name.is_some() {
                                existing.target_pattern == target_pattern
                                    && existing.trait_argument_patterns == trait_argument_patterns
                            } else {
                                existing.target_pattern == target_pattern
                            };
                            if duplicate {
                                return Err(FusionError::Syntax {
                                    message: format!(
                                        "Duplicate implementation of method '{}.{}' for target '{}'",
                                        type_name, name, target_pattern.name()
                                    ),
                                    span: *span,
                                });
                            }
                            // Generic trait implementations are distinct when
                            // their combined (receiver, trait arguments) patterns
                            // are disjoint. Inherent methods retain receiver-only
                            // coherence because they have no trait selection key.
                            let overlaps = if existing.is_trait_impl && trait_name.is_some() {
                                let existing_pattern = Type::Tuple(
                                    std::iter::once(existing.target_pattern.clone())
                                        .chain(existing.trait_argument_patterns.iter().cloned())
                                        .collect(),
                                );
                                let current_pattern = Type::Tuple(
                                    std::iter::once(target_pattern.clone())
                                        .chain(trait_argument_patterns.iter().cloned())
                                        .collect(),
                                );
                                Self::check_impl_target_overlap(&existing_pattern, &current_pattern)
                            } else {
                                Self::check_impl_target_overlap(
                                    &existing.target_pattern,
                                    &target_pattern,
                                )
                            };
                            if overlaps {
                                let message = if existing.is_trait_impl && trait_name.is_some() {
                                    format!(
                                        "Overlapping implementations of method '{}.{}' for target '{}' and the supplied trait arguments",
                                        type_name, name, target_pattern.name()
                                    )
                                } else {
                                    format!(
                                        "Overlapping generic impl targets for method '{}.{}': '{}' overlaps '{}'",
                                        type_name, name, existing.target_pattern.name(), target_pattern.name()
                                    )
                                };
                                return Err(FusionError::Syntax {
                                    message,
                                    span: *span,
                                });
                            }
                        }
                        self.environment.method_impl_candidates
                            .entry(target_key.clone())
                            .or_default()
                            .push(MethodImplCandidate {
                                target_pattern: target_pattern.clone(),
                                trait_argument_patterns: trait_argument_patterns.clone(),
                                is_trait_impl: trait_name.is_some(),
                                signature: signature.clone(),
                                impl_generic_parameters: impl_generic_parameters.to_vec(),
                                own_generic_parameters,
                            });
                        // Preserve the first-candidate compatibility metadata for
                        // HIR and older nominal-only method lookup paths. Actual
                        // generic method checking uses the candidate list below.
                        self.environment.method_impl_generic_parameters
                            .entry(target_key.clone())
                            .or_insert_with(|| impl_generic_parameters.to_vec());
                        self.environment.method_impl_target_types
                            .entry(target_key)
                            .or_insert_with(|| target_pattern.clone());
                    }
                    self.check_function_body(
                        name,
                        generic_parameters,
                        generic_parameter_metadata,
                        parameters,
                        return_type.as_ref(),
                        body,
                        *is_async,
                        *span,
                    )?;
                }

                _ => {
                    return Err(FusionError::Syntax {
                        message: "Impl blocks may only contain functions".to_string(),
                        span: method.span(),
                    });
                }
            }
        }

        Ok(())
    }

    // ---------------------------------------------------------------------
    // Program checking
    // ---------------------------------------------------------------------

    /// Check a flattened project program while making the HIR declaration index
    /// authoritative for nominal type equality. Every backend type symbol must
    /// map to an existing HIR registry entry of the same kind.
    pub fn check_with_hir(
        &mut self,
        program: &Program,
        identities: HashMap<String, crate::hir::HirDefinitionId>,
        registry: &crate::hir::HirTypeRegistry,
    ) -> Result<(), FusionError> {
        use crate::hir::HirDefinitionKind as Kind;

        for (symbol, identity) in &identities {
            let definition = registry.get(identity).ok_or_else(|| FusionError::Syntax {
                message: format!(
                    "internal HIR type identity for '{}' is missing from the project type registry ({}::{})",
                    symbol, identity.module, identity.name
                ),
                span: Span::default(),
            })?;
            let kind_matches = matches!(
                (&definition.shape, identity.kind),
                (crate::hir::HirTypeShape::Struct { .. }, Kind::Struct)
                    | (crate::hir::HirTypeShape::Enum { .. }, Kind::Enum)
            );
            if !kind_matches {
                return Err(FusionError::Syntax {
                    message: format!(
                        "HIR type identity kind mismatch for '{}::{}'",
                        identity.module, identity.name
                    ),
                    span: Span::default(),
                });
            }
        }

        // Do not silently fall back to string-only nominal comparison in a
        // project compilation if a declaration was omitted from the identity map.
        for statement in &program.statements {
            let declared = match statement {
                Statement::Struct { name, span, .. } => Some((name, Kind::Struct, *span)),
                Statement::Enum { name, span, .. } => Some((name, Kind::Enum, *span)),
                _ => None,
            };
            if let Some((name, expected_kind, span)) = declared {
                let identity = identities.get(name).ok_or_else(|| FusionError::Syntax {
                    message: format!("project type '{}' has no stable HIR identity", name),
                    span,
                })?;
                if identity.kind != expected_kind {
                    return Err(FusionError::Syntax {
                        message: format!(
                            "project type '{}' has an incorrect HIR identity kind",
                            name
                        ),
                        span,
                    });
                }
            }
        }

        self.environment.nominal_type_ids = identities;
        self.environment.trait_definition_ids =
            crate::module_system::backend_trait_definition_ids(program);
        self.environment.method_definition_ids =
            crate::module_system::backend_method_definition_ids(program);
        self.check(program)
    }

    pub fn check(&mut self, program: &Program) -> Result<(), FusionError> {
        // Pass 1: register struct names.
        for statement in &program.statements {
            if let Statement::Struct {
                name,
                generic_parameters,
                derives,
                span,
                ..
            } = statement
            {
                let mut requested = HashSet::new();
                for trait_name in derives {
                    if !matches!(trait_name.as_str(), "Debug" | "Clone" | "PartialEq") {
                        return Err(FusionError::Syntax {
                            message: format!("Unsupported derive '{}'; supported derives are Debug, Clone, and PartialEq", trait_name),
                            span: *span,
                        });
                    }
                    if !requested.insert(trait_name.clone()) {
                        return Err(FusionError::Syntax {
                            message: format!("Duplicate derive '{}'", trait_name),
                            span: *span,
                        });
                    }
                }
                self.environment
                    .derived_traits
                    .insert(name.clone(), requested);
                if self.environment.structs.contains_key(name) {
                    return Err(FusionError::Syntax {
                        message: format!("Duplicate struct '{}'", name),
                        span: *span,
                    });
                }

                self.environment
                    .structs
                    .insert(name.clone(), StructDefinition { generic_parameters: generic_parameters.clone(), fields: Vec::new() });
            }
        }

        // Pass 2: register enum names.
        for statement in &program.statements {
            if let Statement::Enum { name, generic_parameters, span, .. } = statement {
                if self.environment.enums.contains_key(name) {
                    return Err(FusionError::Syntax {
                        message: format!("Duplicate enum '{}'", name),
                        span: *span,
                    });
                }

                self.environment.enums.insert(
                    name.clone(),
                    EnumDefinition {
                        generic_parameters: generic_parameters.clone(),
                        variants: HashMap::new(),
                    },
                );
            }
        }

        // Pass 3: resolve struct fields.
        for statement in &program.statements {
            if let Statement::Struct {
                name, generic_parameters, fields, span, ..
            } = statement
            {
                let mut seen = HashSet::new();
                let mut resolved_fields = Vec::new();

                for field in fields {
                    if !seen.insert(field.name.clone()) {
                        return Err(FusionError::Syntax {
                            message: format!("Duplicate field '{}'", field.name),
                            span: field.span,
                        });
                    }

                    let field_type = self.convert_annotation_with_generics(&field.type_name, generic_parameters, field.span)?;

                    resolved_fields.push((field.name.clone(), field_type));
                }

                let definition =
                    self.environment
                        .structs
                        .get_mut(name)
                        .ok_or_else(|| FusionError::Syntax {
                            message: format!("Unknown struct '{}'", name),
                            span: *span,
                        })?;

                definition.fields = resolved_fields;
            }
        }

        // Pass 4: resolve enum variants.
        for statement in &program.statements {
            if let Statement::Enum {
                name,
                generic_parameters,
                variants,
                span,
                ..
            } = statement
            {
                let mut resolved_variants = HashMap::new();

                for variant in variants {
                    if resolved_variants.contains_key(&variant.name) {
                        return Err(FusionError::Syntax {
                            message: format!("Duplicate enum variant '{}'", variant.name),
                            span: variant.span,
                        });
                    }

                    let mut resolved_fields = Vec::new();

                    for field_type_name in &variant.fields {
                        resolved_fields.push(self.convert_annotation_with_generics(field_type_name, generic_parameters, variant.span)?);
                    }

                    resolved_variants.insert(
                        variant.name.clone(),
                        EnumVariantDefinition {
                            fields: resolved_fields,
                        },
                    );
                }

                let definition =
                    self.environment
                        .enums
                        .get_mut(name)
                        .ok_or_else(|| FusionError::Syntax {
                            message: format!("Unknown enum '{}'", name),
                            span: *span,
                        })?;

                definition.variants = resolved_variants;
            }
        }

        // Materialize the authoritative HIR-keyed declaration tables before
        // checking executable bodies. The string-keyed tables remain as a
        // compatibility bridge for standalone compilation and early declaration
        // registration, but project body lookups now prefer these identity maps.
        for (symbol, definition) in self.environment.structs.clone() {
            if let Some(identity) = self.environment.nominal_type_ids.get(&symbol) {
                self.environment
                    .structs_by_id
                    .insert(identity.clone(), definition);
            }
        }
        for (symbol, definition) in self.environment.enums.clone() {
            if let Some(identity) = self.environment.nominal_type_ids.get(&symbol) {
                self.environment
                    .enums_by_id
                    .insert(identity.clone(), definition);
            }
        }

        // Publish imported public type definitions under module aliases. Local
        // declarations keep their legacy unqualified names; qualified aliases
        // are exposed only across an import edge and only for public symbols.
        for importer in &program.modules {
            for import in &importer.imports {
                let target = program
                    .modules
                    .iter()
                    .find(|candidate| candidate.name == import.path)
                    .or_else(|| {
                        program.modules.iter().find(|candidate| {
                            candidate.name.ends_with(&format!(".{}", import.path))
                        })
                    });
                let Some(target) = target else {
                    continue;
                };
                let alias = import.alias.clone().unwrap_or_else(|| {
                    import
                        .path
                        .rsplit('.')
                        .next()
                        .unwrap_or(&import.path)
                        .to_string()
                });
                for statement in &program.statements[target.statement_start..target.statement_end] {
                    match statement {
                        Statement::Struct { name, .. }
                            if target.public_symbols.iter().any(|symbol| symbol == name) =>
                        {
                            if let Some(definition) = self.struct_definition(name).cloned() {
                                self.environment
                                    .structs
                                    .insert(format!("{}.{}", alias, name), definition);
                            }
                        }
                        Statement::Enum { name, .. }
                            if target.public_symbols.iter().any(|symbol| symbol == name) =>
                        {
                            if let Some(definition) = self.environment.enums.get(name).cloned() {
                                self.environment
                                    .enums
                                    .insert(format!("{}.{}", alias, name), definition);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // Register trait declarations before validating impl blocks.
        for statement in &program.statements {
            if let Statement::Trait {
                name,
                generic_parameters,
                methods,
                span,
                ..
            } = statement
            {
                if self.environment.traits.contains_key(name) {
                    return Err(FusionError::Syntax {
                        message: format!("Duplicate trait '{}'", name),
                        span: *span,
                    });
                }
                let mut seen_trait_parameters = HashSet::new();
                for parameter in generic_parameters {
                    if !seen_trait_parameters.insert(parameter) {
                        return Err(FusionError::Syntax {
                            message: format!("Duplicate generic parameter '{}' in trait '{}'", parameter, name),
                            span: *span,
                        });
                    }
                }
                for method in methods {
                    self.validate_trait_method(method, generic_parameters)?;
                }
                self.environment.trait_generic_parameters
                    .insert(name.clone(), generic_parameters.clone());
                self.environment
                    .traits
                    .insert(name.clone(), methods.clone());
                if let Some(identity) = self.environment.trait_definition_ids.get(name).cloned() {
                    self.environment
                        .traits_by_id
                        .insert(identity, methods.clone());
                }
            }
        }

        // Pass 5: register function signatures.
        for statement in &program.statements {
            if let Statement::Function {
                name,
                generic_parameters,
                parameters,
                return_type,
                is_async,
                foreign_abi,
                link_name,
                span,
                ..
            } = statement
            {
                if let Some(abi) = foreign_abi {
                    if !generic_parameters.is_empty() {
                        return Err(FusionError::Syntax {
                            message: "generic foreign functions are not supported by the C ABI subset".into(),
                            span: *span,
                        });
                    }
                    if *is_async {
                        return Err(FusionError::Syntax {
                            message: "async foreign functions are not supported by the C ABI subset".into(),
                            span: *span,
                        });
                    }
                    if abi != "C" {
                        return Err(FusionError::Syntax {
                            message: format!("Unsupported foreign ABI '{}'; only C is supported", abi),
                            span: *span,
                        });
                    }

                    let abi_parameters = parameters
                        .iter()
                        .enumerate()
                        .map(|(index, parameter)| {
                            let type_name = parameter.type_name.as_deref().ok_or_else(|| {
                                FusionError::Syntax {
                                    message: format!("Foreign parameter {} requires an explicit ABI type", index + 1),
                                    span: parameter.span,
                                }
                            })?;
                            crate::foreign::ForeignAbiType::from_type_name(type_name).ok_or_else(|| {
                                FusionError::Syntax {
                                    message: format!("Unsupported C ABI parameter type '{}' for '{}'", type_name, name),
                                    span: parameter.span,
                                }
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?;

                    let return_name = return_type.as_deref().unwrap_or("void");
                    let abi_return = crate::foreign::ForeignAbiType::from_type_name(return_name)
                        .ok_or_else(|| FusionError::Syntax {
                            message: format!("Unsupported C ABI return type '{}' for '{}'", return_name, name),
                            span: *span,
                        })?;

                    let declaration = crate::foreign::ForeignFunctionDecl {
                        source_name: name.clone(),
                        link_name: link_name.clone().unwrap_or_else(|| name.clone()),
                        parameters: abi_parameters.clone(),
                        return_type: abi_return.clone(),
                        calling_convention: crate::foreign::ForeignCallingConvention::C,
                        parameter_pointer_contracts: abi_parameters.iter().map(|ty| {
                            matches!(ty, crate::foreign::ForeignAbiType::OpaquePointer).then(|| crate::foreign::ForeignPointerContract {
                                ownership: crate::foreign::ForeignPointerOwnership::Unspecified,
                                nullable: false,
                                destructor: None,
                            })
                        }).collect(),
                        return_pointer_contract: matches!(&abi_return, crate::foreign::ForeignAbiType::OpaquePointer).then(|| crate::foreign::ForeignPointerContract {
                            ownership: crate::foreign::ForeignPointerOwnership::Unspecified,
                            nullable: false,
                            destructor: None,
                        }),
                    };
                    declaration.validate().map_err(|message| FusionError::Syntax {
                        message,
                        span: *span,
                    })?;
                    self.environment.foreign_signatures.insert(name.clone(), declaration.clone());
                    self.environment.foreign_functions.insert(name.clone());
                }

                if self.environment.functions.contains_key(name) {
                    return Err(FusionError::Syntax {
                        message: format!("Duplicate function '{}'", name),
                        span: *span,
                    });
                }

                let mut generic_set = HashSet::new();

                for generic in generic_parameters {
                    if !generic_set.insert(generic.clone()) {
                        return Err(FusionError::Syntax {
                            message: format!("Duplicate generic parameter '{}'", generic),
                            span: *span,
                        });
                    }
                }

                let mut parameter_types = Vec::new();
                let mut parameter_names = HashSet::new();

                for parameter in parameters {
                    if !parameter_names.insert(parameter.name.clone()) {
                        return Err(FusionError::Syntax {
                            message: format!("Duplicate parameter '{}'", parameter.name),
                            span: parameter.span,
                        });
                    }

                    let parameter_type = match &parameter.type_name {
                        Some(type_name) => self.convert_annotation_with_generics(
                            type_name,
                            generic_parameters,
                            parameter.span,
                        )?,

                        None => Type::Unknown,
                    };

                    parameter_types.push(parameter_type);
                }

                // An omitted return type is initially `Unknown`, not `Void`.
                // The body checker infers the actual return type from `return`
                // statements.  A function with no return statements is later
                // normalized to `Void`.
                let base_return_type = match return_type {
                    Some(type_name) if foreign_abi.is_some() && type_name.as_str() == "void" => Type::Void,
                    Some(type_name) => {
                        self.convert_annotation_with_generics(type_name, generic_parameters, *span)?
                    }
                    // An omitted foreign return annotation is the C `void` return,
                    // unlike an ordinary Fusion function whose return may be inferred.
                    None if foreign_abi.is_some() => Type::Void,
                    None => Type::Unknown,
                };

                let final_return_type = if *is_async {
                    Type::Task(Box::new(base_return_type))
                } else {
                    base_return_type
                };

                self.environment.functions.insert(
                    name.clone(),
                    FunctionType {
                        parameters: parameter_types,
                        return_type: final_return_type,
                        generic_parameters: generic_parameters.clone(),
                    },
                );
            }
        }

        // Pass 6: validate executable bodies and declarations.
        for statement in &program.statements {
            match statement {
                Statement::Function {
                    name,
                    generic_parameters,
                    generic_parameter_metadata,
                    parameters,
                    return_type,
                    body,
                    is_async,
                    foreign_abi,
                    span,
                    ..
                } => {
                    if foreign_abi.is_none() {
                        self.check_function_body(
                            name,
                            generic_parameters,
                            generic_parameter_metadata,
                            parameters,
                            return_type.as_ref(),
                            body,
                            *is_async,
                            *span,
                        )?;
                    }
                }

                Statement::Trait {
                    generic_parameters,
                    methods,
                    span,
                    ..
                } => {
                    // Trait methods are validated during trait registration as well;
                    // retain the declaration's generic scope here so parameters such
                    // as `T` are not mistaken for unknown nominal types.
                    for method in methods {
                        self.validate_trait_method(method, generic_parameters)?;
                    }

                    let _ = span;
                }

                Statement::Impl {
                    trait_name,
                    trait_arguments,
                    generic_parameters,
                    type_name,
                    methods,
                    span,
                    ..
                } => {
                    self.check_impl(
                        trait_name.as_ref(),
                        trait_arguments,
                        generic_parameters,
                        type_name,
                        methods,
                        *span,
                    )?;
                }

                Statement::Struct { .. } | Statement::Enum { .. } | Statement::Import { .. } => {}

                Statement::Main { body, .. } => {
                    self.push_scope();

                    let result = self.check_block(body);

                    self.pop_scope();

                    result?;
                }

                _ => {
                    self.check_statement(statement)?;
                }
            }
        }

        Ok(())
    }
}

impl Default for TypeChecker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod hir_nominal_identity_tests {
    use super::*;
    use crate::hir::{
        HirDefinitionId, HirDefinitionKind, HirTypeDefinition, HirTypeRegistry, HirTypeShape,
    };

    #[test]
    fn project_nominal_compatibility_uses_hir_identity_not_symbol_spelling() {
        let mut checker = TypeChecker::new();
        let geometry = HirDefinitionId::new("geometry", "Point", HirDefinitionKind::Struct);
        let graphics = HirDefinitionId::new("graphics", "Point", HirDefinitionKind::Struct);
        checker
            .environment
            .nominal_type_ids
            .insert("geometry_Point".into(), geometry.clone());
        checker
            .environment
            .nominal_type_ids
            .insert("graphics_Point".into(), graphics.clone());

        assert!(!checker.types_compatible(
            &Type::Struct("geometry_Point".into()),
            &Type::Struct("graphics_Point".into()),
        ));

        checker
            .environment
            .nominal_type_ids
            .insert("geometry_Point_alias".into(), geometry);
        assert!(checker.types_compatible(
            &Type::Struct("geometry_Point".into()),
            &Type::Struct("geometry_Point_alias".into()),
        ));
    }

    #[test]
    fn nested_nominal_compatibility_also_uses_hir_identity() {
        let mut checker = TypeChecker::new();
        checker.environment.nominal_type_ids.insert(
            "module_a_Item".into(),
            HirDefinitionId::new("module_a", "Item", HirDefinitionKind::Struct),
        );
        checker.environment.nominal_type_ids.insert(
            "module_b_Item".into(),
            HirDefinitionId::new("module_b", "Item", HirDefinitionKind::Struct),
        );

        assert!(!checker.types_compatible(
            &Type::Array(Box::new(Type::Struct("module_a_Item".into()))),
            &Type::Array(Box::new(Type::Struct("module_b_Item".into()))),
        ));
    }

    #[test]
    fn project_method_lookup_prefers_receiver_hir_identity() {
        let mut checker = TypeChecker::new();
        let geometry = HirDefinitionId::new("geometry", "Point", HirDefinitionKind::Struct);
        let graphics = HirDefinitionId::new("graphics", "Point", HirDefinitionKind::Struct);
        checker
            .environment
            .nominal_type_ids
            .insert("geometry_Point".into(), geometry.clone());
        checker
            .environment
            .nominal_type_ids
            .insert("graphics_Point".into(), graphics.clone());
        let geometry_sig = FunctionType {
            parameters: vec![Type::Struct("geometry_Point".into())],
            return_type: Type::Num,
            generic_parameters: Vec::new(),
        };
        let graphics_sig = FunctionType {
            parameters: vec![Type::Struct("graphics_Point".into())],
            return_type: Type::String,
            generic_parameters: Vec::new(),
        };
        checker.environment.methods.insert(
            ("geometry_Point".into(), "measure".into()),
            geometry_sig.clone(),
        );
        checker
            .environment
            .methods
            .insert(("graphics_Point".into(), "measure".into()), graphics_sig);
        checker
            .environment
            .methods_by_id
            .insert((geometry.clone(), "measure".into()), geometry_sig);

        assert_eq!(
            checker
                .method_signature("geometry_Point", "measure")
                .unwrap()
                .return_type,
            Type::Num
        );
        // A known project receiver must not fall back to the flat compatibility table.
        assert!(checker
            .method_signature("graphics_Point", "measure")
            .is_none());
    }

    #[test]
    fn project_trait_lookup_prefers_trait_hir_identity() {
        let mut checker = TypeChecker::new();
        let first = HirDefinitionId::new("collections", "Iterable", HirDefinitionKind::Trait);
        let second = HirDefinitionId::new("streams", "Iterable", HirDefinitionKind::Trait);
        checker
            .environment
            .trait_definition_ids
            .insert("collections_Iterable".into(), first.clone());
        checker
            .environment
            .trait_definition_ids
            .insert("streams_Iterable".into(), second.clone());
        checker
            .environment
            .traits
            .insert("collections_Iterable".into(), Vec::new());
        checker
            .environment
            .traits
            .insert("streams_Iterable".into(), Vec::new());
        checker.environment.traits_by_id.insert(
            first,
            vec![TraitMethod {
                name: "next".into(),
                parameters: Vec::new(),
                return_type: None,
                default_body: None,
                span: Span::default(),
            }],
        );
        checker.environment.traits_by_id.insert(second, Vec::new());

        assert_eq!(
            checker.trait_methods("collections_Iterable").unwrap().len(),
            1
        );
        assert!(checker
            .trait_methods("streams_Iterable")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn hir_aware_check_rejects_a_missing_registry_identity() {
        let mut checker = TypeChecker::new();
        let id = HirDefinitionId::new("models", "Point", HirDefinitionKind::Struct);
        let mut identities = HashMap::new();
        identities.insert("models_Point".into(), id);
        let registry = HirTypeRegistry::default();
        let program = Program {
            statements: Vec::new(),
            span: Span::default(),
            modules: Vec::new(),
        };

        assert!(checker
            .check_with_hir(&program, identities, &registry)
            .is_err());
    }

    #[test]
    fn hir_aware_check_accepts_registry_backed_identity() {
        let mut checker = TypeChecker::new();
        let id = HirDefinitionId::new("models", "Point", HirDefinitionKind::Struct);
        let mut identities = HashMap::new();
        identities.insert("models_Point".into(), id.clone());
        let mut registry = HirTypeRegistry::default();
        registry.insert(HirTypeDefinition {
            id,
            is_public: true,
            shape: HirTypeShape::Struct {
                fields: Vec::new(),
                derives: Vec::new(),
            },
        });
        let program = Program {
            statements: vec![Statement::Struct {
                name: "models_Point".into(),
                generic_parameters: vec![], generic_parameter_metadata: Vec::new(),
                fields: Vec::new(),
                derives: Vec::new(),
                span: Span::default(),
            }],
            span: Span::default(),
            modules: Vec::new(),
        };

        checker
            .check_with_hir(&program, identities, &registry)
            .unwrap();
        assert_eq!(checker.environment.nominal_type_ids.len(), 1);
        assert!(checker
            .environment
            .structs_by_id
            .contains_key(&HirDefinitionId::new(
                "models",
                "Point",
                HirDefinitionKind::Struct
            )));
    }

    #[test]
    fn boolean_or_pattern_can_prove_exhaustiveness() {
        let mut checker = TypeChecker::new();
        let span = Span::new(0, 0);
        let pattern = Pattern {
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
        };
        let arms = vec![MatchArm {
            pattern,
            guard: None,
            body: vec![],
            span,
        }];
        assert!(checker
            .check_match(&Expression::Boolean { value: true, span }, &arms, span)
            .is_ok());
    }

    #[test]
    fn overlapping_integer_ranges_are_rejected_as_unreachable() {
        let mut checker = TypeChecker::new();
        let span = Span::new(0, 0);
        let arms = vec![
            MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Range {
                        start: 1,
                        end: 5,
                        inclusive: true,
                    },
                    span,
                },
                guard: None,
                body: vec![],
                span,
            },
            MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Number(3),
                    span,
                },
                guard: None,
                body: vec![],
                span,
            },
        ];
        let error = checker
            .check_match(&Expression::Number { value: 3, span }, &arms, span)
            .unwrap_err();
        assert!(error.to_string().contains("Overlapping integer"));
    }

    #[test]
    fn enum_variant_with_refutable_payload_does_not_cover_the_whole_variant() {
        let mut checker = TypeChecker::new();
        let span = Span::new(0, 0);
        checker.environment.enums.insert(
            "Choice".into(),
            EnumDefinition {
                generic_parameters: Vec::new(),
                variants: HashMap::from([
                    (
                        "Some".into(),
                        EnumVariantDefinition {
                            fields: vec![Type::Num],
                        },
                    ),
                    ("None".into(), EnumVariantDefinition { fields: vec![] }),
                ]),
            },
        );
        checker
            .declare_variable("choice".into(), Type::Enum("Choice".into()), false, span)
            .unwrap();
        let arms = vec![
            MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Variant {
                        name: "Choice::Some".into(),
                        bindings: vec![Pattern {
                            kind: PatternKind::Number(1),
                            span,
                        }],
                    },
                    span,
                },
                guard: None,
                body: vec![],
                span,
            },
            MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Variant {
                        name: "Choice::None".into(),
                        bindings: vec![],
                    },
                    span,
                },
                guard: None,
                body: vec![],
                span,
            },
        ];
        let error = checker
            .check_match(
                &Expression::Identifier {
                    name: "choice".into(),
                    span,
                },
                &arms,
                span,
            )
            .unwrap_err();
        assert!(error.to_string().contains("Non-exhaustive match"));
    }

    #[test]
    fn arms_after_an_unconditional_wildcard_are_rejected() {
        let mut checker = TypeChecker::new();
        let span = Span::new(0, 0);
        let arms = vec![
            MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Wildcard,
                    span,
                },
                guard: None,
                body: vec![],
                span,
            },
            MatchArm {
                pattern: Pattern {
                    kind: PatternKind::Boolean(true),
                    span,
                },
                guard: None,
                body: vec![],
                span,
            },
        ];
        let error = checker
            .check_match(&Expression::Boolean { value: true, span }, &arms, span)
            .unwrap_err();
        assert!(error.to_string().contains("Unreachable match arm"));
    }

    #[test]
    fn match_with_guard_does_not_prove_function_return() {
        let mut checker = TypeChecker::new();
        let span = Span::new(0, 0);
        let return_stmt = || Statement::Return {
            value: Some(Expression::Number { value: 1, span }),
            span,
        };
        let statements = vec![Statement::Match {
            expression: Expression::Boolean { value: true, span },
            arms: vec![
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Boolean(true),
                        span,
                    },
                    guard: Some(Expression::Boolean { value: true, span }),
                    body: vec![return_stmt()],
                    span,
                },
                MatchArm {
                    pattern: Pattern {
                        kind: PatternKind::Boolean(false),
                        span,
                    },
                    guard: None,
                    body: vec![return_stmt()],
                    span,
                },
            ],
            span,
        }];
        assert!(!checker.block_returns(&statements));
    }
}


#[cfg(test)]
mod foreign_declaration_typecheck_tests {
    use super::*;
    use crate::lexer::{BlockMode, Lexer};
    use crate::parser::Parser;

    #[test]
    fn generic_struct_and_enum_declarations_retain_type_parameters() {
        let source = "struct Box<T>:\n    value: T\nenum Maybe<T>:\n    Some(T)\n    Nothing\nmain:\n    print(1)\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        let tokens = lexer.tokenize().expect("source should lex");
        let mut parser = Parser::new(tokens);
        let program = parser.parse().expect("source should parse");

        let mut checker = TypeChecker::new();
        checker.check(&program).expect("generic declarations should type-check");

        let structure = checker.environment.structs.get("Box").unwrap();
        assert_eq!(structure.generic_parameters, vec!["T"]);
        assert_eq!(structure.fields, vec![("value".into(), Type::Generic("T".into()))]);

        let enumeration = checker.environment.enums.get("Maybe").unwrap();
        assert_eq!(enumeration.generic_parameters, vec!["T"]);
        assert_eq!(enumeration.variants["Some"].fields, vec![Type::Generic("T".into())]);
    }

    #[test]
    fn user_defined_generic_applications_preserve_arguments_and_validate_arity() {
        let source = "struct Box<T>:\n    value: T\nenum Either<T, E>:\n    Left(T)\n    Right(E)\nstruct Marker:\n    marker: num\nmain:\n    print(1)\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        let tokens = lexer.tokenize().expect("source should lex");
        let mut parser = Parser::new(tokens);
        let program = parser.parse().expect("source should parse");
        let mut checker = TypeChecker::new();
        checker.check(&program).expect("generic declarations should type-check");

        let span = Span::default();
        let box_num = checker.convert_type_spelling("Box<num>", &[], false, span).unwrap();
        assert_eq!(box_num, Type::Applied(
            Box::new(Type::Struct("Box".into())),
            vec![Type::Num],
        ));
        let nested = checker.convert_type_spelling("Either<Box<string>, num[]>", &[], false, span).unwrap();
        assert_eq!(nested.name(), "Either<Box<string>, num[]>");
        let box_string = checker.convert_type_spelling("Box<string>", &[], false, span).unwrap();
        assert!(!checker.types_compatible(&box_num, &box_string));
        assert!(checker.types_compatible(&box_num, &Type::Struct("Box".into())));
        let substituted = checker.substitute_generic_type(
            &checker.convert_type_spelling("Either<T, Box<T>>", &["T".into()], false, span).unwrap(),
            &HashMap::from([("T".to_string(), Type::Num)]),
        );
        assert_eq!(substituted.name(), "Either<num, Box<num>>");

        let wrong_arity = checker.convert_type_spelling("Either<num>", &[], false, span);
        assert!(wrong_arity.is_err());
        let missing_arguments = checker.convert_type_spelling("Box", &[], false, span);
        assert!(missing_arguments.is_err());
        let unexpected_arguments = checker.convert_type_spelling("Marker<num>", &[], false, span);
        assert!(unexpected_arguments.is_err());
    }

    #[test]
    fn registers_a_valid_c_foreign_signature() {
        let source = "extern \"C\" {\n    fn fusion_helper(value: i32) -> i32;\n}\nmain:\n    print(1)\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        let tokens = lexer.tokenize().expect("source should lex");
        let mut parser = Parser::new(tokens);
        let program = parser.parse().expect("source should parse");

        let mut checker = TypeChecker::new();
        checker.check(&program).expect("foreign signature should type-check");

        let signature = checker.environment.functions.get("fusion_helper")
            .expect("foreign function should be registered");
        assert_eq!(signature.parameters, vec![Type::Generic("i32".into())]);
        assert_eq!(signature.return_type, Type::Generic("i32".into()));
    }

    #[test]
    fn rejects_void_foreign_parameters() {
        let source = "extern \"C\" {\n    fn invalid(value: void);\n}\nmain:\n    print(1)\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        let tokens = lexer.tokenize().expect("source should lex");
        let mut parser = Parser::new(tokens);
        let program = parser.parse().expect("source should parse");

        let mut checker = TypeChecker::new();
        assert!(checker.check(&program).is_err());
    }

    fn check_foreign_source(source: &str) -> Result<TypeEnvironment, String> {
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        let tokens = lexer.tokenize().map_err(|error| error.to_string())?;
        let mut parser = Parser::new(tokens);
        let program = parser.parse().map_err(|error| error.to_string())?;
        let mut checker = TypeChecker::new();
        checker.check(&program).map_err(|error| error.to_string())?;
        Ok(checker.environment)
    }

    #[test]
    fn accepts_every_supported_c_abi_parameter_type() {
        let source = "extern \"C\" {\n    fn all_types(a: i8, b: u8, c: i16, d: u16, e: i32, f: u32, g: i64, h: u64, i: f32, j: f64, k: *opaque);\n}\nmain:\n    print(1)\n";
        check_foreign_source(source).expect("all supported C ABI parameter types should be accepted");
    }

    #[test]
    fn accepts_supported_c_abi_return_types_and_void() {
        let source = "extern \"C\" {\n    fn returns_void();\n    fn returns_i8() -> i8;\n    fn returns_u64() -> u64;\n    fn returns_f32() -> f32;\n    fn returns_f64() -> f64;\n    fn returns_handle() -> *opaque;\n}\nmain:\n    print(1)\n";
        let environment = check_foreign_source(source).expect("supported C ABI return types should be accepted");
        assert_eq!(environment.functions.get("returns_void").unwrap().return_type, Type::Void);
    }

    #[test]
    fn checks_integer_literals_against_exact_foreign_abi_widths() {
        for (ty, value) in [
            ("i8", "127"),
            ("i8", "-128"),
            ("u8", "255"),
            ("i16", "32767"),
            ("u16", "65535"),
            ("i32", "2147483647"),
            ("u32", "4294967295"),
            ("i64", "9223372036854775807"),
            ("u64", "18446744073709551615"),
        ] {
            let source = format!(
                "extern \"C\" {{\n    fn take(value: {});\n}}\nmain:\n    take({})\n",
                ty, value
            );
            check_foreign_source(&source)
                .unwrap_or_else(|error| panic!("{}({}) should be accepted: {}", ty, value, error));
        }
    }

    #[test]
    fn rejects_out_of_range_foreign_integer_literals() {
        for (ty, value) in [
            ("i8", "128"),
            ("i8", "-129"),
            ("u8", "256"),
            ("u8", "-1"),
            ("i16", "32768"),
            ("u16", "65536"),
            ("i32", "2147483648"),
            ("u32", "4294967296"),
            ("i64", "9223372036854775808"),
        ] {
            let source = format!(
                "extern \"C\" {{\n    fn take(value: {});\n}}\nmain:\n    take({})\n",
                ty, value
            );
            assert!(
                check_foreign_source(&source).is_err(),
                "{}({}) must be rejected as out of range",
                ty,
                value
            );
        }
    }

    #[test]
    fn rejects_untyped_numeric_values_at_foreign_boundaries() {
        let source = "extern \"C\" {\n    fn take(value: i8);\n}\nmain:\n    let value = 12\n    take(value)\n";
        let result = check_foreign_source(source);
        assert!(
            result.is_err(),
            "width-neutral Fusion num values must not silently narrow to i8"
        );
    }

    #[test]
    fn rejects_types_outside_the_initial_c_abi_subset() {
        for ty in ["i128", "u128", "isize", "usize", "string", "bool", "MyStruct"] {
            let source = format!("extern \"C\" {{\n    fn invalid(value: {});\n}}\nmain:\n    print(1)\n", ty);
            assert!(check_foreign_source(&source).is_err(), "type {} must be rejected", ty);
        }
    }

    #[test]
    fn rejects_generic_and_async_foreign_functions() {
        for declaration in ["fn generic<T>(value: i32) -> i32;", "async fn asynchronous(value: i32) -> i32;"] {
            let source = format!("extern \"C\" {{\n    {}\n}}\nmain:\n    print(1)\n", declaration);
            assert!(check_foreign_source(&source).is_err(), "declaration must be rejected: {}", declaration);
        }
    }

    #[test]
fn accepts_foreign_invocation_for_native_call_lowering() {
    let source = "extern \"C\" {\n    fn fusion_helper(value: i32) -> i32;\n}\nmain:\n    print(fusion_helper(21))\n";

    let mut lexer = Lexer::new(source, BlockMode::Unknown);
    let tokens = lexer.tokenize().expect("source should lex");
    let mut parser = Parser::new(tokens);
    let program = parser.parse().expect("source should parse");

    let mut checker = TypeChecker::new();
    checker
        .check(&program)
        .expect("valid foreign function invocation should pass type checking");
}

}

#[cfg(test)]
mod type_expression_conversion_tests {
    use super::*;
    use crate::lexer::{BlockMode, Lexer};
    use crate::parser::Parser;

    fn span() -> Span {
        Span::new(0, 0)
    }

    fn convert(name: &str) -> Result<Type, String> {
        TypeChecker::new()
            .convert_type(name, span())
            .map_err(|error| error.to_string())
    }

    fn convert_generic(name: &str, generics: &[&str]) -> Result<Type, String> {
        let generics: Vec<String> = generics.iter().map(|g| g.to_string()).collect();
        TypeChecker::new()
            .convert_type_with_generics(name, &generics, span())
            .map_err(|error| error.to_string())
    }

    fn parse(source: &str) -> Result<Program, String> {
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        let tokens = lexer.tokenize().map_err(|error| error.to_string())?;
        Parser::new(tokens)
            .parse()
            .map_err(|error| error.to_string())
    }

    #[test]
    fn legacy_spellings_convert_exactly_as_before() {
        assert_eq!(convert("num"), Ok(Type::Num));
        assert_eq!(convert("num[]"), Ok(Type::Array(Box::new(Type::Num))));
        assert_eq!(convert("Array<num>"), Ok(Type::Array(Box::new(Type::Num))));
        assert_eq!(
            convert("Option<string>"),
            Ok(Type::Option(Box::new(Type::String)))
        );
        assert_eq!(
            convert("Result<num, string>"),
            Ok(Type::Result(Box::new(Type::Num), Box::new(Type::String)))
        );
        assert_eq!(
            convert("HashMap<string, num>"),
            Ok(Type::HashMap(Box::new(Type::String), Box::new(Type::Num)))
        );
        assert_eq!(
            convert("(num, string)"),
            Ok(Type::Tuple(vec![Type::Num, Type::String]))
        );
        assert_eq!(convert("i32"), Ok(Type::Generic("i32".into())));
        assert_eq!(convert("*opaque"), Ok(Type::Generic("*opaque".into())));
    }

    #[test]
    fn generics_and_arrays_now_nest_in_any_order() {
        assert_eq!(
            convert("Option<num>[]"),
            Ok(Type::Array(Box::new(Type::Option(Box::new(Type::Num)))))
        );
        assert_eq!(
            convert("num[][]"),
            Ok(Type::Array(Box::new(Type::Array(Box::new(Type::Num)))))
        );
        assert_eq!(
            convert("HashMap<string, num[]>[]"),
            Ok(Type::Array(Box::new(Type::HashMap(
                Box::new(Type::String),
                Box::new(Type::Array(Box::new(Type::Num)))
            ))))
        );
        assert_eq!(
            convert("(num, string)[]"),
            Ok(Type::Array(Box::new(Type::Tuple(vec![
                Type::Num,
                Type::String
            ]))))
        );
    }

    #[test]
    fn wrong_generic_arity_is_reported() {
        assert!(convert("HashMap<num>").unwrap_err().contains("HashMap requires two type arguments"));
        assert!(convert("Result<num>").unwrap_err().contains("Result requires two type arguments"));
        assert!(convert("Option<num, num>").unwrap_err().contains("Option requires one type argument"));
        assert!(convert("Widget<num>").unwrap_err().contains("Unknown type 'Widget<num>'"));
        assert!(convert("Widget").unwrap_err().contains("Unknown type 'Widget'"));
    }

    #[test]
    fn generic_parameters_resolve_at_any_depth_including_tuples() {
        assert_eq!(
            convert_generic("T[]", &["T"]),
            Ok(Type::Array(Box::new(Type::Generic("T".into()))))
        );
        assert_eq!(
            convert_generic("Option<T>[]", &["T"]),
            Ok(Type::Array(Box::new(Type::Option(Box::new(Type::Generic("T".into()))))))
        );
        // The old checker lost the generic scope inside tuples.
        assert_eq!(
            convert_generic("(T, num)", &["T"]),
            Ok(Type::Tuple(vec![Type::Generic("T".into()), Type::Num]))
        );
        assert!(convert("T").is_err());
    }

    #[test]
    fn self_is_only_accepted_where_generics_are_in_scope() {
        assert_eq!(convert_generic("Self", &[]), Ok(Type::Unknown));
        assert!(convert("Self").is_err());
    }

    #[test]
    fn function_types_parse_convert_and_check() {
        let program = parse("fn apply(f: fn(num) -> num, x: num) -> num:\n    return x\n\nmain:\n    print(1)\n")
            .expect("function type annotations should parse");
        match &program.statements[0] {
            Statement::Function { parameters, .. } => {
                assert_eq!(
                    parameters[0].type_name.as_deref(),
                    Some("fn(num) -> num")
                );
            }
            other => panic!("expected a function, found {other:?}"),
        }
        TypeChecker::new()
            .check(&program)
            .expect("a parameter of function type should type-check");
        assert_eq!(
            convert("fn(num) -> num"),
            Ok(Type::Function(vec![Type::Num], Box::new(Type::Num)))
        );
        assert_eq!(
            convert("fn(num, string) -> bool"),
            Ok(Type::Function(
                vec![Type::Num, Type::String],
                Box::new(Type::Bool)
            ))
        );
    }

    #[test]
    fn parser_accepts_nested_array_and_generic_annotations() {
        let program = parse(
            "fn grid(rows: num[][], tags: Option<string>[]) -> HashMap<string, num>[]:\n    return 0\n\nmain:\n    print(1)\n",
        )
        .expect("nested annotations should parse");
        match &program.statements[0] {
            Statement::Function {
                parameters,
                return_type,
                ..
            } => {
                assert_eq!(parameters[0].type_name.as_deref(), Some("num[][]"));
                assert_eq!(parameters[1].type_name.as_deref(), Some("Option<string>[]"));
                assert_eq!(return_type.as_deref(), Some("HashMap<string, num>[]"));
            }
            other => panic!("expected a function, found {other:?}"),
        }
    }

    #[test]
    fn malformed_annotations_are_syntax_errors() {
        assert!(parse("fn f(x: Option<num) -> num:\n    return 1\n").is_err());
        assert!(parse("fn f(x: num[) -> num:\n    return 1\n").is_err());
        assert!(parse("fn f(x: (num)) -> num:\n    return 1\n").is_err());
    }
    #[test]
    fn checker_converts_ast_type_annotations_without_reparsing_spellings() {
        let checker = TypeChecker::new();
        let span = Span::new(10, 20);
        let annotation = TypeAnnotation::new(TypeExpr::named("num"));
        assert_eq!(checker.convert_annotation(&annotation, span).unwrap(), Type::Num);
    }

}


#[cfg(test)]
mod specialized_dispatch_pattern_parity_tests {
    use super::*;

    fn cases() -> Vec<(&'static str, Type, Type, bool)> {
        vec![
            (
                "repeated generic tuple matches equal arguments",
                Type::Tuple(vec![Type::Generic("T".into()), Type::Generic("T".into())]),
                Type::Tuple(vec![Type::Num, Type::Num]),
                true,
            ),
            (
                "repeated generic tuple rejects unequal arguments",
                Type::Tuple(vec![Type::Generic("T".into()), Type::Generic("T".into())]),
                Type::Tuple(vec![Type::Num, Type::String]),
                false,
            ),
            (
                "unknown nested observation can be refined",
                Type::Tuple(vec![
                    Type::Generic("T".into()),
                    Type::Option(Box::new(Type::Generic("T".into()))),
                ]),
                Type::Tuple(vec![Type::Num, Type::Option(Box::new(Type::Unknown))]),
                true,
            ),
            (
                "nested array and option pattern matches",
                Type::Array(Box::new(Type::Option(Box::new(Type::Generic("T".into()))))),
                Type::Array(Box::new(Type::Option(Box::new(Type::String)))),
                true,
            ),
            (
                "map and result pattern matches repeated generic",
                Type::HashMap(
                    Box::new(Type::Generic("T".into())),
                    Box::new(Type::Result(
                        Box::new(Type::Generic("T".into())),
                        Box::new(Type::String),
                    )),
                ),
                Type::HashMap(
                    Box::new(Type::Num),
                    Box::new(Type::Result(Box::new(Type::Num), Box::new(Type::String))),
                ),
                true,
            ),
            (
                "map and result pattern rejects conflicting repeated generic",
                Type::HashMap(
                    Box::new(Type::Generic("T".into())),
                    Box::new(Type::Result(
                        Box::new(Type::Generic("T".into())),
                        Box::new(Type::String),
                    )),
                ),
                Type::HashMap(
                    Box::new(Type::Num),
                    Box::new(Type::Result(Box::new(Type::Bool), Box::new(Type::String))),
                ),
                false,
            ),
            (
                "function parameter and return share one generic",
                Type::Function(
                    vec![Type::Generic("T".into())],
                    Box::new(Type::Generic("T".into())),
                ),
                Type::Function(vec![Type::Num], Box::new(Type::Num)),
                true,
            ),
            (
                "function parameter and return reject inconsistent generic",
                Type::Function(
                    vec![Type::Generic("T".into())],
                    Box::new(Type::Generic("T".into())),
                ),
                Type::Function(vec![Type::Num], Box::new(Type::String)),
                false,
            ),
            (
                "applied nominal pattern checks constructor and arguments",
                Type::Applied(
                    Box::new(Type::Struct("Box".into())),
                    vec![Type::Generic("T".into())],
                ),
                Type::Applied(Box::new(Type::Struct("Box".into())), vec![Type::Num]),
                true,
            ),
            (
                "applied nominal pattern rejects a different constructor",
                Type::Applied(
                    Box::new(Type::Struct("Box".into())),
                    vec![Type::Generic("T".into())],
                ),
                Type::Applied(Box::new(Type::Struct("Crate".into())), vec![Type::Num]),
                false,
            ),
        ]
    }

    #[test]
    fn static_impl_pattern_matching_covers_dispatch_conformance_matrix() {
        for (label, pattern, actual, expected) in cases() {
            let mut substitutions = HashMap::new();
            let matched = TypeChecker::match_impl_target_pattern(
                &pattern,
                &actual,
                &mut substitutions,
            );
            assert_eq!(matched, expected, "static matcher: {label}");
        }
    }
}
