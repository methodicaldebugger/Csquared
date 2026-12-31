//contents of interpreter.rs

/*
Interpreter — executes the program
An interpreter evaluates the program's instructions or syntax
and produces behavior directly,
rather than necessarily compiling the program to machine code first.

For example:
let x = 10 + 20;
print(x);


The interpreter might:
1. Evaluate 10 to the integer value 10.
2. Evaluate 20 to the integer value 20.
3. Add the two values to get 30.
4. Store 30 in the variable x.
5. Evaluate print(x) and display 30.
Output:
30

An interpreter can evaluate the AST directly, evaluate HIR, or execute bytecode
 generated from an intermediate representation. There isn't one mandatory architecture.
*/

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::ast::*;
use crate::environment::Environment;
use crate::types::{EnumDefinition, EnumVariantDefinition, StructDefinition, Type};
use crate::value::Value;
use crate::wide_int::{IntKind, WideInt};

#[derive(Debug)]
enum Flow {
    Normal,
    Break,
    Continue,
    Return(Value),
}

pub struct Interpreter {
    enums: HashMap<String, EnumDefinition>,
    enums_by_id: HashMap<crate::hir::HirDefinitionId, EnumDefinition>,
    environment: Environment,
    functions: HashMap<String, Function>,
    /// Snapshot environments for evaluated anonymous closures, keyed by private closure symbol.
    closure_captures: HashMap<String, Vec<Value>>,
    next_closure_id: u64,
    structs: HashMap<String, StructDefinition>,
    structs_by_id: HashMap<crate::hir::HirDefinitionId, StructDefinition>,
    /// Stable source declaration identities for internal nominal type symbols.
    type_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    methods: HashMap<(String, String), Function>,
    /// All disjoint specialized implementations for a nominal receiver and method.
    specialized_methods: HashMap<(String, String), Vec<SpecializedMethod>>,
    /// Method dispatch indexed by the receiver's stable HIR nominal identity.
    methods_by_type_id: HashMap<(crate::hir::HirDefinitionId, String), Function>,
    specialized_methods_by_type_id:
        HashMap<(crate::hir::HirDefinitionId, String), Vec<SpecializedMethod>>,
    method_definition_ids: HashMap<(String, String), crate::hir::HirDefinitionId>,
    trait_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    constant_definition_ids: HashMap<String, crate::hir::HirDefinitionId>,
    struct_field_definition_ids:
        HashMap<(crate::hir::HirDefinitionId, String), crate::hir::HirDefinitionId>,
    enum_variant_definition_ids:
        HashMap<(crate::hir::HirDefinitionId, String), crate::hir::HirDefinitionId>,
    loop_depth: usize,
    /// Number of user-function invocations currently on the interpreter's (Rust) stack.
    call_depth: usize,
    max_call_depth: usize,
    /// Symbols of the user functions currently executing, innermost last.
    call_stack: Vec<String>,
    output: Vec<String>,
    program: Option<std::sync::Arc<Program>>,
    concurrent_async: bool,
    /// Names of `static mut` declarations in the registered program. They are initialised only
    /// by the main interpreter, so a task (which runs in an isolated interpreter) that touches
    /// one gets a clear error instead of an "unknown variable" or a silently created local.
    static_mut_names: HashSet<String>,
}

/// Stack reserved for a thread that runs the interpreter. The interpreter is a recursive tree
/// walker, so Fusion recursion consumes host stack; the default main-thread stack (1 MiB on
/// Windows, 8 MiB on Linux) would be exhausted after a few thousand nested Fusion calls and abort
/// the whole process without a diagnostic. The memory is reserved, not committed.
pub const INTERPRETER_STACK_BYTES: usize = 512 * 1024 * 1024;

/// Maximum nested Fusion function calls before the interpreter stops with a clear error instead
/// of overflowing the host stack. This budgets roughly 50 KiB of host stack per Fusion call
/// inside `INTERPRETER_STACK_BYTES`, which is generous even for unoptimised builds.
pub const MAX_CALL_DEPTH: usize = 10_000;

/// Run `work` on a thread with `INTERPRETER_STACK_BYTES` of stack and return its result.
///
/// Panics inside `work` are propagated unchanged, so error behaviour is the same as running
/// `work` directly. If the thread cannot be created (for example under a tight address-space
/// limit), `work` runs on the current thread instead.
pub fn run_with_large_stack<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    let slot = std::sync::Mutex::new(Some(work));
    std::thread::scope(|scope| {
        let spawned = std::thread::Builder::new()
            .stack_size(INTERPRETER_STACK_BYTES)
            .spawn_scoped(scope, || {
                let work = slot
                    .lock()
                    .expect("interpreter work slot poisoned")
                    .take()
                    .expect("interpreter work already taken");
                work()
            });
        match spawned {
            Ok(handle) => match handle.join() {
                Ok(result) => result,
                Err(payload) => std::panic::resume_unwind(payload),
            },
            Err(_) => {
                let work = slot
                    .lock()
                    .expect("interpreter work slot poisoned")
                    .take()
                    .expect("interpreter work already taken");
                work()
            }
        }
    })
}

#[derive(Debug, Clone)]
pub struct Function {
    pub parameters: Vec<Parameter>,
    pub return_type: Option<String>,
    pub body: Vec<Statement>,
    pub generic_parameters: Vec<String>,
    pub is_async: bool,
}

#[derive(Debug, Clone)]
struct SpecializedMethod {
    target_pattern: Type,
    /// Explicit method-argument patterns distinguish different instantiations
    /// of the same generic trait for one receiver type.
    parameter_patterns: Vec<Type>,
    function: Function,
}

fn split_top_level_type_list(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    for (index, ch) in input.char_indices() {
        match ch {
            '(' | '<' => depth += 1,
            ')' | '>' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(input[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    let last = input[start..].trim();
    if !last.is_empty() {
        parts.push(last);
    }
    parts
}

impl Interpreter {
    pub fn new() -> Self {
        Self {
            enums: HashMap::new(),
            enums_by_id: HashMap::new(),
            environment: Environment::new(),
            functions: HashMap::new(),
            closure_captures: HashMap::new(),
            static_mut_names: HashSet::new(),
            next_closure_id: 0,
            structs: HashMap::new(),
            structs_by_id: HashMap::new(),
            type_definition_ids: HashMap::new(),
            methods: HashMap::new(),
            specialized_methods: HashMap::new(),
            methods_by_type_id: HashMap::new(),
            specialized_methods_by_type_id: HashMap::new(),
            method_definition_ids: HashMap::new(),
            trait_definition_ids: HashMap::new(),
            constant_definition_ids: HashMap::new(),
            struct_field_definition_ids: HashMap::new(),
            enum_variant_definition_ids: HashMap::new(),
            loop_depth: 0,
            call_depth: 0,
            max_call_depth: MAX_CALL_DEPTH,
            call_stack: Vec::new(),
            output: Vec::new(),
            program: None,
            concurrent_async: false,
        }
    }

    pub fn output(&self) -> &[String] {
        &self.output
    }

    /// Limit nested Fusion calls for this interpreter. Use a value that fits the stack of the
    /// thread the interpreter runs on (see `MAX_CALL_DEPTH` for the default, which assumes
    /// `INTERPRETER_STACK_BYTES`).
    pub fn set_max_call_depth(&mut self, depth: usize) {
        self.max_call_depth = depth;
    }

    // =========================================================================
    // Type helpers
    // =========================================================================

    fn type_from_name_with_generics(&self, name: &str, generic_parameters: &[String]) -> Type {
        use crate::type_expr::TypeExpr as X;
        fn lower(interpreter: &Interpreter, expression: &X, generics: &[String]) -> Type {
            match expression {
                X::Named { name, args } if args.is_empty() && generics.iter().any(|g| g == name) => {
                    Type::Generic(name.clone())
                }
                X::Named { name, args } => {
                    let lowered = args.iter().map(|arg| lower(interpreter, arg, generics)).collect::<Vec<_>>();
                    match (name.as_str(), lowered.as_slice()) {
                        ("Array", [inner]) => Type::Array(Box::new(inner.clone())),
                        ("Iterator", [inner]) => Type::Iterator(Box::new(inner.clone())),
                        ("Option", [inner]) => Type::Option(Box::new(inner.clone())),
                        ("Task", [inner]) => Type::Task(Box::new(inner.clone())),
                        ("Result", [ok, err]) => Type::Result(Box::new(ok.clone()), Box::new(err.clone())),
                        ("HashMap", [key, value]) => Type::HashMap(Box::new(key.clone()), Box::new(value.clone())),
                        (_, []) => interpreter.type_from_name(name),
                        _ => {
                            let constructor = if interpreter.enums.contains_key(name) {
                                Type::Enum(name.clone())
                            } else {
                                Type::Struct(name.clone())
                            };
                            Type::Applied(Box::new(constructor), lowered)
                        },
                    }
                }
                X::Array(inner) => Type::Array(Box::new(lower(interpreter, inner, generics))),
                X::Tuple(items) => Type::Tuple(items.iter().map(|item| lower(interpreter, item, generics)).collect()),
                X::Function { params, ret } => Type::Function(
                    params.iter().map(|param| lower(interpreter, param, generics)).collect(),
                    Box::new(lower(interpreter, ret, generics)),
                ),
                // References are syntax-only in this stage. Preserve their spelling as an
                // opaque nominal marker rather than accidentally treating the inner generic
                // parameter as a concrete user-defined struct.
                X::Reference { .. } | X::OpaquePointer => Type::Struct(expression.to_string()),
            }
        }
        match crate::type_expr::TypeExpr::parse(name) {
            Ok(expression) => lower(self, &expression, generic_parameters),
            Err(_) => self.type_from_name(name),
        }
    }

    /// Merge two observations of a runtime type. Unknown information can be
    /// refined by a later concrete observation, including inside nested types.
    /// Conflicting observations deliberately become Unknown rather than letting
    /// the first element of a collection dictate an incorrect generic argument.
    fn merge_runtime_types(left: &Type, right: &Type) -> Type {
        if matches!(left, Type::Unknown) { return right.clone(); }
        if matches!(right, Type::Unknown) { return left.clone(); }
        match (left, right) {
            (Type::Array(a), Type::Array(b)) => Type::Array(Box::new(Self::merge_runtime_types(a, b))),
            (Type::Iterator(a), Type::Iterator(b)) => Type::Iterator(Box::new(Self::merge_runtime_types(a, b))),
            (Type::Option(a), Type::Option(b)) => Type::Option(Box::new(Self::merge_runtime_types(a, b))),
            (Type::Task(a), Type::Task(b)) => Type::Task(Box::new(Self::merge_runtime_types(a, b))),
            (Type::Tuple(a), Type::Tuple(b)) if a.len() == b.len() => Type::Tuple(
                a.iter().zip(b).map(|(a, b)| Self::merge_runtime_types(a, b)).collect()
            ),
            (Type::HashMap(ak, av), Type::HashMap(bk, bv)) => Type::HashMap(
                Box::new(Self::merge_runtime_types(ak, bk)),
                Box::new(Self::merge_runtime_types(av, bv)),
            ),
            (Type::Result(ao, ae), Type::Result(bo, be)) => Type::Result(
                Box::new(Self::merge_runtime_types(ao, bo)),
                Box::new(Self::merge_runtime_types(ae, be)),
            ),
            (Type::Applied(ac, aa), Type::Applied(bc, ba)) if aa.len() == ba.len() => {
                Type::Applied(
                    Box::new(Self::merge_runtime_types(ac, bc)),
                    aa.iter().zip(ba).map(|(a, b)| Self::merge_runtime_types(a, b)).collect(),
                )
            }
            (Type::Function(ap, ar), Type::Function(bp, br)) if ap.len() == bp.len() => Type::Function(
                ap.iter().zip(bp).map(|(a, b)| Self::merge_runtime_types(a, b)).collect(),
                Box::new(Self::merge_runtime_types(ar, br)),
            ),
            _ if left == right => left.clone(),
            _ => Type::Unknown,
        }
    }

    /// Reconstruct the most precise runtime type available for a value.
    /// Generic arguments are carried by user-defined nominal values so dispatch
    /// can distinguish applications such as `Container<Option<num>>`.
    fn runtime_type_of_value(&self, value: &Value) -> Type {
        match value {
            Value::Number(_) | Value::Wide(_) => Type::Num,
            Value::Float(_) => Type::Float,
            Value::Boolean(_) => Type::Bool,
            Value::String(_) => Type::String,
            Value::Array(values) => Type::Array(Box::new(
                values.iter().map(|value| self.runtime_type_of_value(value))
                    .reduce(|left, right| Self::merge_runtime_types(&left, &right))
                    .unwrap_or(Type::Unknown),
            )),
            Value::Tuple(values) => Type::Tuple(
                values.iter().map(|value| self.runtime_type_of_value(value)).collect(),
            ),
            Value::HashMap(entries) => {
                let (key, value) = entries.iter().map(|(key, value)| (
                    self.runtime_type_of_value(key), self.runtime_type_of_value(value),
                )).reduce(|(left_key, left_value), (right_key, right_value)| (
                    Self::merge_runtime_types(&left_key, &right_key),
                    Self::merge_runtime_types(&left_value, &right_value),
                )).unwrap_or((Type::Unknown, Type::Unknown));
                Type::HashMap(Box::new(key), Box::new(value))
            }
            Value::Iterator(values) => Type::Iterator(Box::new(
                values.iter().map(|value| self.runtime_type_of_value(value))
                    .reduce(|left, right| Self::merge_runtime_types(&left, &right))
                    .unwrap_or(Type::Unknown),
            )),
            Value::Struct { name, type_arguments, .. } => {
                if type_arguments.is_empty() {
                    Type::Struct(name.clone())
                } else {
                    Type::Applied(Box::new(Type::Struct(name.clone())), type_arguments.clone())
                }
            }
            Value::Enum {
                enum_name,
                variant,
                type_arguments,
                values,
            } if enum_name == "Result" => {
                if type_arguments.len() == 2 {
                    Type::Result(
                        Box::new(type_arguments[0].clone()),
                        Box::new(type_arguments[1].clone()),
                    )
                } else {
                    let payload_type = values.first()
                        .map(|value| self.runtime_type_of_value(value))
                        .unwrap_or(Type::Unknown);
                    match variant.as_str() {
                        "Ok" => Type::Result(Box::new(payload_type), Box::new(Type::Unknown)),
                        "Err" => Type::Result(Box::new(Type::Unknown), Box::new(payload_type)),
                        _ => Type::Enum(enum_name.clone()),
                    }
                }
            }
            Value::Enum { enum_name, type_arguments, .. } => {
                if type_arguments.is_empty() {
                    Type::Enum(enum_name.clone())
                } else {
                    Type::Applied(Box::new(Type::Enum(enum_name.clone())), type_arguments.clone())
                }
            }
            Value::Option(Some(value)) => {
                Type::Option(Box::new(self.runtime_type_of_value(value)))
            }
            Value::Option(None) => Type::Option(Box::new(Type::Unknown)),
            Value::File(_) => Type::File,
            Value::TcpStream(_) => Type::TcpStream,
            Value::Task(value) => Type::Task(Box::new(self.runtime_type_of_value(value))),
            Value::Function(_) | Value::Builtin(_) | Value::None => Type::Unknown,
        }
    }

    fn runtime_type_compatible(expected: &Type, actual: &Type) -> bool {
        if matches!(expected, Type::Unknown | Type::Generic(_))
            || matches!(actual, Type::Unknown)
        {
            return true;
        }
        match (expected, actual) {
            (Type::Array(a), Type::Array(b))
            | (Type::Iterator(a), Type::Iterator(b))
            | (Type::Option(a), Type::Option(b))
            | (Type::Task(a), Type::Task(b)) => Self::runtime_type_compatible(a, b),
            (Type::Tuple(a), Type::Tuple(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b).all(|(a, b)| Self::runtime_type_compatible(a, b))
            }
            (Type::HashMap(ak, av), Type::HashMap(bk, bv)) => {
                Self::runtime_type_compatible(ak, bk)
                    && Self::runtime_type_compatible(av, bv)
            }
            (Type::Result(ao, ae), Type::Result(bo, be)) => {
                Self::runtime_type_compatible(ao, bo)
                    && Self::runtime_type_compatible(ae, be)
            }
            (Type::Applied(ac, aa), Type::Applied(bc, ba)) => {
                Self::runtime_type_compatible(ac, bc)
                    && aa.len() == ba.len()
                    && aa.iter().zip(ba).all(|(a, b)| Self::runtime_type_compatible(a, b))
            }
            (Type::Struct(a), Type::Struct(b)) | (Type::Enum(a), Type::Enum(b)) => a == b,
            (Type::Applied(ac, _), other) | (other, Type::Applied(ac, _)) => {
                Self::runtime_type_compatible(ac, other)
            }
            _ => expected == actual,
        }
    }

    fn unify_runtime_generic_pattern(
        pattern: &Type,
        actual: &Type,
        substitutions: &mut HashMap<String, Type>,
    ) -> bool {
        match pattern {
            Type::Generic(name) => {
                if let Some(previous) = substitutions.get(name).cloned() {
                    if matches!(&previous, Type::Unknown) && !matches!(actual, Type::Unknown) {
                        substitutions.insert(name.clone(), actual.clone());
                        true
                    } else if matches!(actual, Type::Unknown) {
                        true
                    } else {
                        Self::runtime_type_compatible(&previous, actual)
                            && Self::runtime_type_compatible(actual, &previous)
                    }
                } else {
                    substitutions.insert(name.clone(), actual.clone());
                    true
                }
            }
            Type::Array(inner) => match actual {
                Type::Array(actual) => Self::unify_runtime_generic_pattern(inner, actual, substitutions),
                _ => false,
            },
            Type::Tuple(items) => match actual {
                Type::Tuple(actual) if items.len() == actual.len() => items.iter()
                    .zip(actual)
                    .all(|(pattern, actual)| Self::unify_runtime_generic_pattern(pattern, actual, substitutions)),
                _ => false,
            },
            Type::Iterator(inner) => match actual {
                Type::Iterator(actual) => Self::unify_runtime_generic_pattern(inner, actual, substitutions),
                _ => false,
            },
            Type::Option(inner) => match actual {
                Type::Option(actual) => Self::unify_runtime_generic_pattern(inner, actual, substitutions),
                _ => false,
            },
            Type::Task(inner) => match actual {
                Type::Task(actual) => Self::unify_runtime_generic_pattern(inner, actual, substitutions),
                _ => false,
            },
            Type::HashMap(key, value) => match actual {
                Type::HashMap(actual_key, actual_value) =>
                    Self::unify_runtime_generic_pattern(key, actual_key, substitutions)
                    && Self::unify_runtime_generic_pattern(value, actual_value, substitutions),
                _ => false,
            },
            Type::Result(ok, err) => match actual {
                Type::Result(actual_ok, actual_err) =>
                    Self::unify_runtime_generic_pattern(ok, actual_ok, substitutions)
                    && Self::unify_runtime_generic_pattern(err, actual_err, substitutions),
                _ => false,
            },
            Type::Applied(constructor, arguments) => match actual {
                Type::Applied(actual_constructor, actual_arguments)
                    if arguments.len() == actual_arguments.len() =>
                {
                    Self::unify_runtime_generic_pattern(constructor, actual_constructor, substitutions)
                        && arguments.iter().zip(actual_arguments).all(|(pattern, actual)|
                            Self::unify_runtime_generic_pattern(pattern, actual, substitutions))
                }
                _ => false,
            },
            // Function signatures can themselves be specialized impl targets.
            // Recurse through parameters and the return type so repeated generic
            // variables are bound consistently, just as they are by static
            // impl-target matching. A compatibility-only check here would miss
            // substitutions and could accept fn(num) -> string for fn(T) -> T.
            Type::Function(parameters, result) => match actual {
                Type::Function(actual_parameters, actual_result)
                    if parameters.len() == actual_parameters.len() =>
                {
                    parameters.iter().zip(actual_parameters).all(|(pattern, actual)|
                        Self::unify_runtime_generic_pattern(pattern, actual, substitutions))
                        && Self::unify_runtime_generic_pattern(result, actual_result, substitutions)
                }
                _ => false,
            },
            _ => Self::runtime_type_compatible(pattern, actual),
        }
    }

    /// Resolve a method against the receiver's complete runtime type. `None`
    /// means this nominal method has no specialized candidates and the legacy
    /// nominal dispatch table may be used. `Some(Err(..))` means candidates
    /// exist but runtime metadata does not identify exactly one implementation.
    fn resolve_specialized_method(
        &self,
        receiver_name: &str,
        method: &str,
        receiver: &Value,
        arguments: &[Value],
    ) -> Option<Result<Function, String>> {
        let candidates = if let Some(type_id) = self.type_definition_ids.get(receiver_name) {
            self.specialized_methods_by_type_id
                .get(&(type_id.clone(), method.to_string()))
        } else {
            self.specialized_methods
                .get(&(receiver_name.to_string(), method.to_string()))
        }?;
        let actual = self.runtime_type_of_value(receiver);
        let matching: Vec<&SpecializedMethod> = candidates
            .iter()
            .filter(|candidate| {
                if candidate.parameter_patterns.len() != arguments.len() {
                    return false;
                }
                let mut substitutions = HashMap::new();
                if !Self::unify_runtime_generic_pattern(
                    &candidate.target_pattern,
                    &actual,
                    &mut substitutions,
                ) {
                    return false;
                }
                candidate.parameter_patterns.iter().zip(arguments).all(|(pattern, value)| {
                    let argument_type = self.runtime_type_of_value(value);
                    Self::unify_runtime_generic_pattern(pattern, &argument_type, &mut substitutions)
                })
            })
            .collect();
        match matching.as_slice() {
            [candidate] => Some(Ok(candidate.function.clone())),
            [] => Some(Err(format!(
                "No specialized implementation of '{}.{}' matches runtime receiver type '{}'",
                receiver_name, method, actual.name()
            ))),
            _ => Some(Err(format!(
                "Ambiguous specialized dispatch for '{}.{}' on runtime receiver type '{}'",
                receiver_name, method, actual.name()
            ))),
        }
    }

    fn infer_runtime_type_arguments(
        &self,
        generic_parameters: &[String],
        patterns: &[Type],
        values: &[Value],
    ) -> Vec<Type> {
        let mut substitutions = HashMap::new();
        for (pattern, value) in patterns.iter().zip(values) {
            let actual = self.runtime_type_of_value(value);
            let _ = Self::unify_runtime_generic_pattern(pattern, &actual, &mut substitutions);
        }
        generic_parameters.iter()
            .map(|parameter| substitutions.get(parameter).cloned().unwrap_or(Type::Unknown))
            .collect()
    }

    fn type_from_name(&self, name: &str) -> Type {
        match name {
            "num" => Type::Num,
            "float" => Type::Float,
            "i8" | "i16" | "i32" | "i64" | "i128" | "u8" | "u16" | "u32" | "u64" | "u128"
            | "isize" | "usize" | "f32" | "f64" => Type::Generic(name.to_string()),
            "bool" => Type::Bool,
            "string" => Type::String,
            "File" => Type::File,
            "TcpStream" => Type::TcpStream,
            other if other.starts_with("fn(") => {
                match crate::type_expr::TypeExpr::parse(other) {
                    Ok(crate::type_expr::TypeExpr::Function { params, ret }) => Type::Function(
                        params
                            .iter()
                            .map(|param| self.type_from_name(&param.to_string()))
                            .collect(),
                        Box::new(self.type_from_name(&ret.to_string())),
                    ),
                    _ => Type::Struct(other.to_string()),
                }
            }
            other if other.starts_with('(') && other.ends_with(')') => Type::Tuple(
                split_top_level_type_list(&other[1..other.len() - 1])
                    .iter()
                    .map(|part| self.type_from_name(part))
                    .collect(),
            ),
            other if other.ends_with("[]") => {
                Type::Array(Box::new(self.type_from_name(&other[..other.len() - 2])))
            }
            other if other.starts_with("Array<") && other.ends_with('>') => {
                Type::Array(Box::new(self.type_from_name(&other[6..other.len() - 1])))
            }
            other if other.starts_with("Iterator<") && other.ends_with('>') => {
                Type::Iterator(Box::new(self.type_from_name(&other[9..other.len() - 1])))
            }
            other if other.starts_with("Option<") && other.ends_with('>') => {
                Type::Option(Box::new(self.type_from_name(&other[7..other.len() - 1])))
            }
            other if other.starts_with("Result<") && other.ends_with('>') => {
                match crate::type_expr::TypeExpr::parse(other) {
                    Ok(crate::type_expr::TypeExpr::Named { args, .. }) if args.len() == 2 => {
                        Type::Result(
                            Box::new(self.type_from_name(&args[0].to_string())),
                            Box::new(self.type_from_name(&args[1].to_string())),
                        )
                    }
                    _ => Type::Struct(other.to_string()),
                }
            }
            other => Type::Struct(other.to_string()),
        }
    }

    fn value_matches_type(&self, value: &Value, expected: &str) -> bool {
        match expected {
            // `&T` is a read-only borrow: the value is checked against `T`.
            borrowed if borrowed.starts_with('&') => {
                let inner = borrowed[1..].trim_start();
                let inner = inner.strip_prefix("mut ").unwrap_or(inner);
                self.value_matches_type(value, inner)
            }
            // The dynamically-typed escape hatch. Erased generic parameters are spelled
            // `unknown` (see `TypeExpr::erase_generics`), so every value matches.
            "unknown" => true,
            // Function types are matched before the `T[]` rule: `fn(num) -> num[]` returns an array.
            other if other.starts_with("fn(") => matches!(value, Value::Function(_) | Value::Builtin(_)),
            "num" => matches!(value, Value::Number(_)),
            "float" => matches!(value, Value::Float(_)),
            "bool" => matches!(value, Value::Boolean(_)),
            "string" => matches!(value, Value::String(_)),
            "File" => matches!(value, Value::File(_)),
            "TcpStream" => matches!(value, Value::TcpStream(_)),
            integer if IntKind::from_name(integer).is_some() => {
                fixed_integer_accepts(integer, value)
            }
            "f32" | "f64" => matches!(value, Value::Float(_)),
            other if other.starts_with('(') && other.ends_with(')') => {
                let parts = split_top_level_type_list(&other[1..other.len() - 1]);
                match value {
                    Value::Tuple(values) if values.len() == parts.len() => values
                        .iter()
                        .zip(parts)
                        .all(|(v, t)| self.value_matches_type(v, t)),
                    _ => false,
                }
            }

            // T[] syntax
            other if other.ends_with("[]") => {
                let inner = &other[..other.len() - 2];

                match value {
                    Value::Array(elements) => elements
                        .iter()
                        .all(|element| self.value_matches_type(element, inner)),
                    _ => false,
                }
            }

            // Array<T> syntax
            other if other.starts_with("Array<") && other.ends_with('>') => {
                let inner = &other[6..other.len() - 1];

                match value {
                    Value::Array(elements) => elements
                        .iter()
                        .all(|element| self.value_matches_type(element, inner)),
                    _ => false,
                }
            }

            other if other.starts_with("Iterator<") && other.ends_with('>') => {
                matches!(value, Value::Iterator(_))
            }

            other if other.starts_with("HashMap<") && other.ends_with('>') => {
                matches!(value, Value::HashMap(_))
            }

            other if other.starts_with("Task<") && other.ends_with('>') => {
                matches!(value, Value::Task(_))
            }

            other if other.starts_with("Option<") && other.ends_with('>') => {
                let inner = &other[7..other.len() - 1];

                match value {
                    Value::Option(Some(v)) => self.value_matches_type(v, inner),
                    Value::Option(None) => true,
                    _ => false,
                }
            }

            other if other.starts_with("Result<") && other.ends_with('>') => {
                let args = match crate::type_expr::TypeExpr::parse(other) {
                    Ok(crate::type_expr::TypeExpr::Named { args, .. }) if args.len() == 2 => args,
                    _ => return false,
                };
                match value {
                    Value::Enum {
                        enum_name,
                        variant,
                        values,
                        ..
                    } if enum_name == "Result" && values.len() == 1 => match variant.as_str() {
                        "Ok" => self.value_matches_type(&values[0], &args[0].to_string()),
                        "Err" => self.value_matches_type(&values[0], &args[1].to_string()),
                        _ => false,
                    },
                    _ => false,
                }
            }

            type_name => {
                // Generic user-defined applications are represented by their canonical
                // spelling in annotations (for example `Pair<num, string>`), while runtime
                // Struct/Enum values still carry only the nominal constructor name. Compare
                // that constructor here; generic argument validation belongs to static
                // checking until runtime values retain type arguments themselves.
                let nominal_name = match crate::type_expr::TypeExpr::parse(type_name) {
                    Ok(crate::type_expr::TypeExpr::Named { name, .. }) => name,
                    _ => type_name.to_string(),
                };
                match value {
                    Value::Struct { name, .. } => {
                        self.nominal_type_symbols_match(&nominal_name, name)
                    }
                    Value::Enum { enum_name, .. } => {
                        self.nominal_type_symbols_match(&nominal_name, enum_name)
                    }
                    _ => false,
                }
            }
        }
    }

    fn check_value_type(&self, context: &str, expected: Option<&str>, value: &Value) {
        let Some(expected) = expected else {
            return;
        };

        if !self.value_matches_type(value, expected) {
            panic!("{}: expected {}, got {:?}", context, expected, value);
        }
    }

    // =========================================================================
    // Scope / defer handling
    // =========================================================================

    fn exit_scope(&mut self) {
        let deferred = self.environment.take_deferred();
        let mut first_failure: Option<Box<dyn std::any::Any + Send>> = None;

        // LIFO defer semantics. A deferred action that fails does not stop the remaining ones:
        // every action is attempted, and the first failure is re-raised once the scope is closed.
        for expression in deferred.into_iter().rev() {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.evaluate(&expression);
            }));
            if let Err(payload) = outcome {
                if first_failure.is_none() {
                    first_failure = Some(payload);
                }
            }
        }

        self.environment.pop_scope();

        if let Some(payload) = first_failure {
            std::panic::resume_unwind(payload);
        }
    }

    /// Runs `body`. If it panics, the deferred actions of every scope the panic is unwinding
    /// through are executed (innermost scope first, each scope last-in-first-out) before the
    /// panic continues, and the interpreter's scope, call and loop bookkeeping is restored. A
    /// deferred action that fails while the program is already unwinding is fatal: the remaining
    /// actions still run, then the process aborts.
    fn with_unwind_cleanup<R>(&mut self, body: impl FnOnce(&mut Self) -> R) -> R {
        let scope_depth = self.environment.depth();
        let call_depth = self.call_depth;
        let call_stack_len = self.call_stack.len();
        let loop_depth = self.loop_depth;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(self)));
        match outcome {
            Ok(value) => value,
            Err(payload) => {
                self.run_deferred_during_unwind(scope_depth);
                self.call_depth = call_depth;
                self.call_stack.truncate(call_stack_len);
                self.loop_depth = loop_depth;
                std::panic::resume_unwind(payload)
            }
        }
    }

    fn run_deferred_during_unwind(&mut self, scope_depth: usize) {
        let mut failed_while_unwinding = false;
        while self.environment.depth() > scope_depth {
            let deferred = self.environment.take_deferred();
            for expression in deferred.into_iter().rev() {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.evaluate(&expression);
                }));
                if outcome.is_err() {
                    failed_while_unwinding = true;
                }
            }
            self.environment.pop_scope();
        }
        if failed_while_unwinding {
            eprintln!(
                "fatal: a deferred action panicked while the program was already unwinding from a panic"
            );
            std::process::abort();
        }
    }

    fn execute_scoped_block(&mut self, statements: &[Statement]) -> Flow {
        self.environment.push_scope();

        let mut flow = Flow::Normal;

        for statement in statements {
            flow = self.execute_statement(statement);

            if !matches!(flow, Flow::Normal) {
                break;
            }
        }

        self.exit_scope();

        flow
    }

    // =========================================================================
    // Property assignment
    // =========================================================================

    /// `xs[i] = value`, `grid[i][j] = value`, `p.items[i] = value`: reads the container, replaces
    /// the element and stores the container back into its own place, so the update reaches the
    /// owning variable at any nesting depth.
    fn assign_index(&mut self, target: &Expression, value: Value) {
        let Expression::Index { array, index, .. } = target else {
            panic!("Invalid assignment target");
        };
        let index_value = self.evaluate(index);
        // A map held in a variable is updated in place (O(1)) instead of copied and stored back.
        if let Expression::Identifier { name, .. } = &**array {
            if let Some(Value::HashMap(map)) = self.environment.get_mut(name) {
                map.insert(index_value, value);
                return;
            }
        }
        let container = self.evaluate(array);
        let updated = match (container, index_value) {
            (Value::Array(mut items), Value::Number(position)) => {
                if position < 0 || position as usize >= items.len() {
                    panic!(
                        "array index {} is out of bounds for length {}",
                        position,
                        items.len()
                    );
                }
                items[position as usize] = value;
                Value::Array(items)
            }
            (Value::Array(_), other) => panic!("array index must be a number, got {}", other),
            (Value::HashMap(mut entries), key) => {
                entries.insert(key, value);
                Value::HashMap(entries)
            }
            (other, _) => panic!("Cannot assign to an element of {}", other),
        };
        self.store_place(array, updated);
    }

    /// Stores `value` into the place `target`: a variable, a field or an element.
    fn store_place(&mut self, target: &Expression, value: Value) {
        match target {
            Expression::Identifier { name, .. } => {
                if let Err(error) = self.environment.assign(name, value) {
                    panic!("{}", error);
                }
            }
            Expression::Property { object, name, .. } => self.assign_property(object, name, value),
            Expression::Index { .. } => self.assign_index(target, value),
            _ => panic!("Invalid assignment target"),
        }
    }

    fn assign_property(&mut self, object: &Expression, name: &str, value: Value) {
        match object {
            Expression::Identifier {
                name: variable_name,
                ..
            } => {
                let object_value =
                    self.environment
                        .get(variable_name)
                        .cloned()
                        .unwrap_or_else(|| {
                            panic!("Runtime error: unknown variable '{}'", variable_name)
                        });

                match object_value {
                    Value::Struct {
                        name: struct_name,
                        type_arguments,
                        mut fields,
                    } => {
                        self.validate_struct_field_identity(&struct_name, name);
                        if !fields.contains_key(name) {
                            panic!("Unknown field '{}' on struct '{}'", name, struct_name);
                        }

                        fields.insert(name.to_string(), value);

                        if let Err(error) = self.environment.assign(
                            variable_name,
                            Value::Struct {
                                name: struct_name,
                                type_arguments,
                                fields,
                            },
                        ) {
                            panic!("{}", error);
                        }
                    }

                    _ => {
                        panic!("Property assignment requires a struct");
                    }
                }
            }

            Expression::Property {
                object: parent,
                name: parent_field,
                ..
            } => {
                let object_value = self.evaluate(object);

                match object_value {
                    Value::Struct {
                        name: struct_name,
                        type_arguments,
                        mut fields,
                    } => {
                        self.validate_struct_field_identity(&struct_name, parent_field);
                        if !fields.contains_key(parent_field) {
                            panic!(
                                "Unknown field '{}' on struct '{}'",
                                parent_field, struct_name
                            );
                        }

                        fields.insert(parent_field.to_string(), value);

                        self.assign_property(
                            parent,
                            parent_field,
                            Value::Struct {
                                name: struct_name,
                                type_arguments,
                                fields,
                            },
                        );
                    }

                    _ => {
                        panic!("Property assignment requires a struct");
                    }
                }
            }

            // A field of a struct stored in an array element: `shapes[0].width = 5`.
            Expression::Index { .. } => match self.evaluate(object) {
                Value::Struct {
                    name: struct_name,
                    type_arguments,
                    mut fields,
                } => {
                    self.validate_struct_field_identity(&struct_name, name);
                    if !fields.contains_key(name) {
                        panic!("Unknown field '{}' on struct '{}'", name, struct_name);
                    }
                    fields.insert(name.to_string(), value);
                    self.assign_index(
                        object,
                        Value::Struct {
                            name: struct_name,
                            type_arguments,
                            fields,
                        },
                    );
                }
                _ => panic!("Property assignment requires a struct"),
            },

            _ => {
                panic!("Invalid property assignment target");
            }
        }
    }

    // =========================================================================
    // Function handling
    // =========================================================================

    fn type_expr_contains_generic_parameter(
        expression: &crate::type_expr::TypeExpr,
        generic_parameters: &[String],
    ) -> bool {
        use crate::type_expr::TypeExpr as X;

        match expression {
            X::Named { name, args } => {
                (args.is_empty() && generic_parameters.iter().any(|generic| generic == name))
                    || args.iter().any(|arg| {
                        Self::type_expr_contains_generic_parameter(arg, generic_parameters)
                    })
            }
            X::Array(inner) | X::Reference { inner, .. } => {
                Self::type_expr_contains_generic_parameter(inner, generic_parameters)
            }
            X::Tuple(items) => items.iter().any(|item| {
                Self::type_expr_contains_generic_parameter(item, generic_parameters)
            }),
            X::Function { params, ret } => {
                params.iter().any(|param| {
                    Self::type_expr_contains_generic_parameter(param, generic_parameters)
                }) || Self::type_expr_contains_generic_parameter(ret, generic_parameters)
            }
            X::OpaquePointer => false,
        }
    }

    /// Shared by parameter and return validation: true when the type annotation
    /// is, or contains anywhere inside it, one of the in-scope generic parameters.
    fn annotation_mentions_generic_parameter(
        annotation: &str,
        generic_parameters: &[String],
    ) -> bool {
        if generic_parameters.is_empty() {
            return false;
        }
        match crate::type_expr::TypeExpr::parse(annotation) {
            Ok(expression) => {
                Self::type_expr_contains_generic_parameter(&expression, generic_parameters)
            }
            Err(_) => generic_parameters.iter().any(|name| name == annotation),
        }
    }

    fn check_parameter_type(
        &self,
        function_name: &str,
        parameter: &Parameter,
        value: &Value,
        generic_parameters: &[String],
    ) {
        let Some(expected) = &parameter.type_name else {
            return;
        };

        // Generic types are compile-time only; skip runtime validation for any
        // annotation that mentions a generic parameter (U, U[], (num, U), Option<U>).
        if Self::annotation_mentions_generic_parameter(expected, generic_parameters) {
            return;
        }

        let valid = self.value_matches_type(value, expected);

        if !valid {
            panic!(
                "Function '{}' parameter '{}' expects {}, got {:?}",
                function_name, parameter.name, expected, value
            );
        }
    }

    fn call_function(
        &mut self,
        name: &str,
        arguments: &[Expression],
        _generic_arguments: &[crate::ast::TypeAnnotation],
    ) -> Value {
        match name {
            "input" => {
                if !arguments.is_empty() {
                    panic!("input() expects no arguments");
                }
                let mut input = String::new();
                io::stdin()
                    .read_line(&mut input)
                    .expect("failed to read input");
                return Value::String(input.trim_end_matches(&['\r', '\n'][..]).to_string());
            }
            "open" => {
                if arguments.len() != 1 {
                    panic!("open() expects one path argument");
                }
                let path = self.evaluate(&arguments[0]);
                let Value::String(path) = path else {
                    panic!("open() expects a string path");
                };
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .open(&path)
                    .unwrap_or_else(|e| panic!("cannot open '{}': {}", path, e));
                return Value::File(Rc::new(RefCell::new(Some(file))));
            }
            "array" => {
                return Value::Array(arguments.iter().map(|a| self.evaluate(a)).collect());
            }
            "hashmap" => {
                if arguments.len() % 2 != 0 {
                    panic!("hashmap() expects an even number of key/value arguments");
                }
                let mut entries = crate::value::ValueMap::new();
                let values: Vec<Value> = arguments.iter().map(|a| self.evaluate(a)).collect();
                for pair in values.chunks(2) {
                    entries.insert(pair[0].clone(), pair[1].clone());
                }
                return Value::HashMap(entries);
            }
            "iterator" => {
                if arguments.len() != 1 {
                    panic!("iterator() expects one array argument");
                }
                match self.evaluate(&arguments[0]) {
                    Value::Array(values) => return Value::Iterator(values),
                    Value::Iterator(values) => return Value::Iterator(values),
                    _ => panic!("iterator() expects an array or iterator"),
                }
            }
            "args" => {
                if !arguments.is_empty() {
                    panic!("args() expects no arguments");
                }
                return Value::Array(env::args().map(Value::String).collect());
            }
            "read_file" => {
                if arguments.len() != 1 {
                    panic!("read_file() expects one path");
                }
                let Value::String(path) = self.evaluate(&arguments[0]) else {
                    panic!("read_file() expects string path");
                };
                return Value::String(
                    std::fs::read_to_string(&path)
                        .unwrap_or_else(|e| panic!("read_file '{}': {}", path, e)),
                );
            }
            "write_file" => {
                if arguments.len() != 2 {
                    panic!("write_file() expects path and contents");
                }
                let Value::String(path) = self.evaluate(&arguments[0]) else {
                    panic!("write_file() expects string path");
                };
                let Value::String(data) = self.evaluate(&arguments[1]) else {
                    panic!("write_file() expects string contents");
                };
                std::fs::write(&path, data)
                    .unwrap_or_else(|e| panic!("write_file '{}': {}", path, e));
                return Value::None;
            }
            "file_exists" => {
                if arguments.len() != 1 {
                    panic!("file_exists() expects one path");
                }
                let Value::String(path) = self.evaluate(&arguments[0]) else {
                    panic!("file_exists() expects string path");
                };
                return Value::Boolean(Path::new(&path).exists());
            }
            "remove_file" => {
                if arguments.len() != 1 {
                    panic!("remove_file() expects one path");
                }
                let Value::String(path) = self.evaluate(&arguments[0]) else {
                    panic!("remove_file() expects string path");
                };
                std::fs::remove_file(&path)
                    .unwrap_or_else(|e| panic!("remove_file '{}': {}", path, e));
                return Value::None;
            }
            "create_dir" => {
                if arguments.len() != 1 {
                    panic!("create_dir() expects one path");
                }
                let Value::String(path) = self.evaluate(&arguments[0]) else {
                    panic!("create_dir() expects string path");
                };
                std::fs::create_dir_all(&path)
                    .unwrap_or_else(|e| panic!("create_dir '{}': {}", path, e));
                return Value::None;
            }
            "list_dir" => {
                if arguments.len() != 1 {
                    panic!("list_dir() expects one path");
                }
                let Value::String(path) = self.evaluate(&arguments[0]) else {
                    panic!("list_dir() expects string path");
                };
                let mut out = Vec::new();
                for entry in std::fs::read_dir(&path)
                    .unwrap_or_else(|e| panic!("list_dir '{}': {}", path, e))
                {
                    let e = entry.unwrap();
                    out.push(Value::String(e.file_name().to_string_lossy().into_owned()));
                }
                return Value::Array(out);
            }
            "sleep_ms" => {
                let ms = match self.evaluate(
                    arguments
                        .get(0)
                        .unwrap_or_else(|| panic!("sleep_ms() expects milliseconds")),
                ) {
                    Value::Number(ms) => ms,
                    other => panic!("sleep_ms() expects a number of milliseconds, got {}", other),
                };
                if arguments.len() != 1 {
                    panic!("sleep_ms() expects one argument");
                }
                std::thread::sleep(Duration::from_millis(ms.max(0) as u64));
                return Value::None;
            }
            "now_ms" => {
                if !arguments.is_empty() {
                    panic!("now_ms() expects no arguments");
                }
                return Value::Number(
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_millis() as i64,
                );
            }
            "unix_time" => {
                if !arguments.is_empty() {
                    panic!("unix_time() expects no arguments");
                }
                return Value::Number(
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_secs() as i64,
                );
            }
            "date_utc" => {
                if arguments.len() != 1 {
                    panic!("date_utc() expects unix seconds");
                }
                let Value::Number(secs) = self.evaluate(&arguments[0]) else {
                    panic!("date_utc() expects num");
                };
                return Value::String(format_utc_date(secs));
            }
            "random_int" => {
                if arguments.len() != 2 {
                    panic!("random_int() expects min and max");
                }
                let Value::Number(a) = self.evaluate(&arguments[0]) else {
                    panic!("random_int() expects numbers");
                };
                let Value::Number(b) = self.evaluate(&arguments[1]) else {
                    panic!("random_int() expects numbers");
                };
                return Value::Number(random_int(a, b));
            }
            "random_float" => {
                if !arguments.is_empty() {
                    panic!("random_float() expects no arguments");
                }
                return Value::Float(random_float());
            }
            "process_run" => {
                if arguments.len() != 2 {
                    panic!("process_run() expects program and args array");
                }
                let Value::String(program) = self.evaluate(&arguments[0]) else {
                    panic!("process_run() expects program string");
                };
                let Value::Array(args) = self.evaluate(&arguments[1]) else {
                    panic!("process_run() expects string array");
                };
                let mut cmd = Command::new(program);
                for arg in args {
                    let Value::String(a) = arg else {
                        panic!("process_run() args must be strings");
                    };
                    cmd.arg(a);
                }
                let status = cmd
                    .status()
                    .unwrap_or_else(|e| panic!("process_run: {}", e));
                return Value::Number(status.code().unwrap_or(-1) as i64);
            }
            "system" => {
                if !arguments.is_empty() {
                    panic!("system() expects no arguments");
                }
                return Value::String(env::consts::OS.to_string());
            }
            "tcp_connect" => {
                if arguments.len() != 2 {
                    panic!("tcp_connect() expects host and port");
                }
                let Value::String(host) = self.evaluate(&arguments[0]) else {
                    panic!("tcp_connect() host must be string");
                };
                let Value::Number(port) = self.evaluate(&arguments[1]) else {
                    panic!("tcp_connect() port must be num");
                };
                let stream = TcpStream::connect((host.as_str(), port as u16))
                    .unwrap_or_else(|e| panic!("tcp_connect: {}", e));
                return Value::TcpStream(Rc::new(RefCell::new(Some(stream))));
            }
            "serialize" => {
                if arguments.len() != 1 {
                    panic!("serialize() expects one value");
                }
                return Value::String(serialize_value(&self.evaluate(&arguments[0])));
            }
            "deserialize" => {
                if arguments.len() != 1 {
                    panic!("deserialize() expects one string");
                }

                let Value::String(serialized) = self.evaluate(&arguments[0]) else {
                    panic!("deserialize() expects string");
                };

                return parse_serialized(&serialized)
                    .unwrap_or_else(|| panic!("deserialize() could not parse serialized value"));
            }
            "format" => {
                if arguments.len() != 2 {
                    panic!("format() expects template and values array");
                }
                let Value::String(mut template) = self.evaluate(&arguments[0]) else {
                    panic!("format() template must be string");
                };
                let Value::Array(values) = self.evaluate(&arguments[1]) else {
                    panic!("format() values must be array");
                };
                for (i, v) in values.iter().enumerate() {
                    template = template.replace(&format!("{{{}}}", i), &v.to_string());
                }
                return Value::String(template);
            }
            "hex_encode" => {
                if arguments.len() != 1 {
                    panic!("hex_encode() expects string");
                }
                let Value::String(s) = self.evaluate(&arguments[0]) else {
                    panic!("hex_encode() expects string");
                };
                return Value::String(s.as_bytes().iter().map(|b| format!("{:02x}", b)).collect());
            }
            "hex_decode" => {
                if arguments.len() != 1 {
                    panic!("hex_decode() expects string");
                }
                let Value::String(s) = self.evaluate(&arguments[0]) else {
                    panic!("hex_decode() expects string");
                };
                return Value::String(hex_decode(&s));
            }
            "base64_encode" => {
                if arguments.len() != 1 {
                    panic!("base64_encode() expects string");
                }
                let Value::String(s) = self.evaluate(&arguments[0]) else {
                    panic!("base64_encode() expects string");
                };
                return Value::String(base64_encode(s.as_bytes()));
            }
            "base64_decode" => {
                if arguments.len() != 1 {
                    panic!("base64_decode() expects string");
                }
                let Value::String(s) = self.evaluate(&arguments[0]) else {
                    panic!("base64_decode() expects string");
                };
                return Value::String(base64_decode(&s));
            }
            "log_debug" | "log_info" | "log_warn" | "log_error" => {
                if arguments.len() != 1 {
                    panic!("log_*() expects one message");
                }
                let value = self.evaluate(&arguments[0]);
                self.output
                    .push(format!("[{}] {}", &name[4..].to_uppercase(), value));
                return Value::None;
            }
            "print" => {
                for argument in arguments {
                    let value = self.evaluate(argument);
                    self.output.push(format!("{}", value));
                }
                return Value::None;
            }
            other => {
                if !self.functions.contains_key(other) && crate::stdlib_ext::is_builtin(other) {
                    let values: Vec<Value> = arguments
                        .iter()
                        .map(|argument| self.evaluate(argument))
                        .collect();
                    return crate::stdlib_ext::call(self, other, values);
                }
            }
        }

        // A variable holding a function value can be called like a function.
        if !self.functions.contains_key(name) {
            if let Some(function_value @ (Value::Function(_) | Value::Builtin(_))) =
                self.environment.get(name).cloned()
            {
                let values: Vec<Value> = arguments
                    .iter()
                    .map(|argument| self.evaluate(argument))
                    .collect();
                return self.call_function_value(&function_value, values);
            }
        }

        let function = self
            .functions
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("Unknown function '{}'", name));
        let values: Vec<Value> = arguments
            .iter()
            .map(|argument| self.evaluate(argument))
            .collect();
        self.invoke_function(name, &function, values)
    }

    fn invoke_function(&mut self, name: &str, function: &Function, values: Vec<Value>) -> Value {
        // A panic inside the call runs the deferred actions of the scopes it unwinds through.
        self.with_unwind_cleanup(|this| this.invoke_function_inner(name, function, values))
    }

    fn invoke_function_inner(
        &mut self,
        name: &str,
        function: &Function,
        values: Vec<Value>,
    ) -> Value {
        if values.len() != function.parameters.len() {
            panic!(
                "Function '{}' expects {} arguments, got {}",
                name,
                function.parameters.len(),
                values.len()
            );
        }
        for (parameter, value) in function.parameters.iter().zip(values.iter()) {
            self.check_parameter_type(name, parameter, value, &function.generic_parameters);
        }
        // Optional async scheduling: preserve eager semantics by default. When enabled,
        // copy arguments across the task boundary and execute the async function on the pool.
        if function.is_async && self.concurrent_async {
            if let Some(program) = self.program.clone() {
                let copied: Result<Vec<_>, _> = values
                    .iter()
                    .map(crate::stdlib_ext::value_to_data)
                    .collect();
                if let Ok(args) = copied {
                    let id = crate::conc_ext::pool_spawn(program, name.to_string(), args);
                    let mut fields = std::collections::HashMap::new();
                    fields.insert("id".to_string(), Value::Number(id));
                    return Value::Task(Box::new(Value::Struct {
                        name: "__PendingTask".to_string(),
                        type_arguments: Vec::new(),
                        fields,
                    }));
                }
            }
        }
        if self.call_depth >= self.max_call_depth {
            panic!(
                "Maximum call depth ({}) exceeded while calling '{}'; check for unbounded recursion",
                self.max_call_depth, name
            );
        }
        self.call_depth += 1;
        self.call_stack.push(name.to_string());
        let previous_loop_depth = self.loop_depth;
        self.loop_depth = 0;
        self.environment.push_scope();
        for (parameter, value) in function.parameters.iter().zip(values.into_iter()) {
            self.environment
                .declare(parameter.name.clone(), value, true);
        }
        let mut flow = Flow::Normal;
        for statement in &function.body {
            flow = self.execute_statement(statement);
            if !matches!(flow, Flow::Normal) {
                break;
            }
        }
        let returned_value = match flow {
            Flow::Return(value) => value,
            Flow::Normal => {
                if function.return_type.is_some() {
                    self.exit_scope();
                    self.loop_depth = previous_loop_depth;
                    panic!("Function '{}' expected a return value", name);
                }
                Value::None
            }
            Flow::Break => {
                self.exit_scope();
                self.loop_depth = previous_loop_depth;
                panic!("break escaped function '{}'", name);
            }
            Flow::Continue => {
                self.exit_scope();
                self.loop_depth = previous_loop_depth;
                panic!("continue escaped function '{}'", name);
            }
        };
        self.exit_scope();
        self.loop_depth = previous_loop_depth;
        self.call_depth -= 1;
        self.call_stack.pop();

        // The declared return type of an async function is its
        // source-level result type (e.g. `num`), while the runtime
        // value returned by calling it is `Task<num>`.
        self.check_return_type(
            name,
            &function.return_type,
            &returned_value,
            &function.generic_parameters,
        );

        if function.is_async {
            Value::Task(Box::new(returned_value))
        } else {
            returned_value
        }
    }

    // =========================================================================
    // Program execution
    // =========================================================================

    /// Registers declarations and runs top-level statements (including `main`).
    pub fn execute(&mut self, program: &Program) {
        self.attach_program(std::sync::Arc::new(program.clone()));
        self.register_declarations(program);
        self.with_unwind_cleanup(|this| this.run_top_level(program));
    }

    /// Remembers the program so builtins such as `task_spawn` can start new interpreters.
    pub fn attach_program(&mut self, program: std::sync::Arc<Program>) {
        self.program = Some(program);
    }

    /// Opt in to scheduling async functions on the work-stealing pool. Disabled by default.
    pub fn set_concurrent_async(&mut self, enabled: bool) {
        self.concurrent_async = enabled;
    }

    pub fn program_arc(&self) -> Option<std::sync::Arc<Program>> {
        self.program.clone()
    }

    /// Maps a user-facing function name to the registered symbol. Module lowering renames every
    /// function to an internal symbol, so names given as strings (to `task_spawn`, `parallel_map`
    /// or the test runner) are looked up as written, then as a function of the entry module
    /// (`name`), then as `module.name`.
    fn resolve_function_symbol(&self, name: &str) -> Option<String> {
        if self.functions.contains_key(name) {
            return Some(name.to_string());
        }
        let (module, local) = match name.rsplit_once('.') {
            Some((module, local)) => (module, local),
            None => ("crate", name),
        };
        let symbol = crate::module_system::mangle_function(module, local);
        if self.functions.contains_key(&symbol) {
            Some(symbol)
        } else {
            None
        }
    }

    pub fn has_function(&self, name: &str) -> bool {
        self.resolve_function_symbol(name).is_some()
    }

    /// Returns the stable HIR identity associated with a lowered nominal type symbol.
    /// Standalone, single-file programs without project metadata return `None`.
    pub fn type_definition_id(&self, backend_symbol: &str) -> Option<&crate::hir::HirDefinitionId> {
        self.type_definition_ids.get(backend_symbol)
    }

    /// Resolves the stable nominal identity carried by a runtime struct or enum
    /// value. Runtime values retain collision-free backend symbols for display
    /// and compatibility; this lookup restores their source-level HIR identity.
    pub fn value_type_definition_id(&self, value: &Value) -> Option<&crate::hir::HirDefinitionId> {
        let symbol = match value {
            Value::Struct { name, .. } => name,
            Value::Enum { enum_name, .. } => enum_name,
            _ => return None,
        };
        self.type_definition_ids.get(symbol)
    }

    /// Returns the stable method declaration identity selected for a lowered
    /// receiver symbol and method name, when project metadata is available.
    pub fn method_definition_id(
        &self,
        receiver_symbol: &str,
        method: &str,
    ) -> Option<&crate::hir::HirDefinitionId> {
        self.method_definition_ids
            .get(&(receiver_symbol.to_string(), method.to_string()))
    }

    pub fn constant_definition_id(
        &self,
        backend_symbol: &str,
    ) -> Option<&crate::hir::HirDefinitionId> {
        self.constant_definition_ids.get(backend_symbol)
    }

    pub fn trait_definition_id(
        &self,
        backend_symbol: &str,
    ) -> Option<&crate::hir::HirDefinitionId> {
        self.trait_definition_ids.get(backend_symbol)
    }

    pub fn struct_field_definition_id(
        &self,
        receiver_symbol: &str,
        field: &str,
    ) -> Option<&crate::hir::HirDefinitionId> {
        let type_id = self.type_definition_ids.get(receiver_symbol)?;
        self.struct_field_definition_ids
            .get(&(type_id.clone(), field.to_string()))
    }

    pub fn enum_variant_hir_definition_id(
        &self,
        enum_symbol: &str,
        variant: &str,
    ) -> Option<&crate::hir::HirDefinitionId> {
        let type_id = self.type_definition_ids.get(enum_symbol)?;
        self.enum_variant_definition_ids
            .get(&(type_id.clone(), variant.to_string()))
    }

    /// Resolve an enum variant through its owning enum's HIR identity. Variant
    /// names are only meaningful inside that enum's namespace.
    pub fn enum_variant_definition_id(
        &self,
        enum_symbol: &str,
        variant: &str,
    ) -> Option<(crate::hir::HirDefinitionId, String)> {
        let program = self.program.as_deref()?;
        crate::module_system::backend_enum_variant_definition_id(program, enum_symbol, variant)
    }

    fn nominal_type_symbols_match(&self, expected: &str, actual: &str) -> bool {
        match (
            self.type_definition_ids.get(expected),
            self.type_definition_ids.get(actual),
        ) {
            (Some(expected_id), Some(actual_id)) => expected_id == actual_id,
            // Preserve standalone-source behavior and compatibility for values
            // that do not have project module metadata.
            _ => expected == actual,
        }
    }

    fn validate_struct_field_identity(&self, struct_symbol: &str, field_name: &str) {
        if let Some(type_id) = self.type_definition_ids.get(struct_symbol) {
            if !self
                .struct_field_definition_ids
                .contains_key(&(type_id.clone(), field_name.to_string()))
            {
                panic!(
                    "HIR field resolution failed for '{}.{}'",
                    struct_symbol, field_name
                );
            }
        }
    }

    /// Calls a registered top-level function by name with already-evaluated arguments.
    /// The symbol of the user function `name` refers to when used as a value inside the
    /// function that is currently executing (see `function_values`).
    fn resolve_function_value(&self, name: &str) -> Option<String> {
        crate::function_values::function_value_candidates(
            self.call_stack.last().map(String::as_str),
            name,
        )
        .into_iter()
        .find(|candidate| self.functions.contains_key(candidate))
    }

    /// Call a function value with already-evaluated arguments.
    pub fn call_function_value(&mut self, function: &Value, arguments: Vec<Value>) -> Value {
        match function {
            Value::Builtin(name) => {
                if crate::stdlib_ext::is_builtin(name) {
                    crate::stdlib_ext::call(self, name, arguments)
                } else {
                    panic!("Unknown builtin function value {}", name)
                }
            }
            Value::Function(symbol) => {
                if let Some(captures) = self.closure_captures.get(symbol).cloned() {
                    let function_symbol = symbol
                        .split("#closure")
                        .next()
                        .unwrap_or(symbol)
                        .to_string();
                    let declaration = self
                        .functions
                        .get(&function_symbol)
                        .cloned()
                        .unwrap_or_else(|| {
                            panic!("Unknown closure function '{}'", function_symbol)
                        });
                    let source_arity = declaration.parameters.len().saturating_sub(captures.len());
                    if source_arity != arguments.len() {
                        panic!(
                            "Function '{}' expects {} arguments, got {}",
                            crate::function_values::display_name(&function_symbol),
                            source_arity,
                            arguments.len()
                        );
                    }
                    let mut all_arguments = arguments;
                    all_arguments.extend(captures);
                    return self.invoke_function(&function_symbol, &declaration, all_arguments);
                }
                let declaration = self
                    .functions
                    .get(symbol)
                    .cloned()
                    .unwrap_or_else(|| panic!("Unknown function '{}'", symbol));
                if declaration.parameters.len() != arguments.len() {
                    panic!(
                        "Function '{}' expects {} arguments, got {}",
                        crate::function_values::display_name(symbol),
                        declaration.parameters.len(),
                        arguments.len()
                    );
                }
                self.invoke_function(symbol, &declaration, arguments)
            }
            other => panic!("Expected a function value, found {}", other),
        }
    }

    pub fn call_function_by_name(&mut self, name: &str, values: Vec<Value>) -> Value {
        if self.program.as_deref().is_some_and(|program| {
            program.statements.iter().any(|statement| {
                matches!(
                    statement,
                    Statement::Function {
                        name: declared_name,
                        foreign_abi: Some(_),
                        ..
                    } if declared_name == name
                )
            })
        }) {
            panic!(
                "Foreign function '{}' cannot be called by the interpreter; interpreter FFI is not implemented",
                name
            );
        }
        let symbol = self
            .resolve_function_symbol(name)
            .unwrap_or_else(|| panic!("Unknown function '{}'", name));
        let function = self
            .functions
            .get(&symbol)
            .cloned()
            .unwrap_or_else(|| panic!("Unknown function '{}'", name));
        self.invoke_function(&symbol, &function, values)
    }

    /// Takes the lines printed so far, leaving the buffer empty.
    pub fn take_output(&mut self) -> Vec<String> {
        std::mem::take(&mut self.output)
    }

    /// Appends lines printed by another interpreter (for example a joined task).
    pub fn push_output(&mut self, lines: Vec<String>) {
        self.output.extend(lines);
    }

    /// Registers structs, enums, functions and impl methods without running any statements.
    /// Evaluates the immutable module-level declarations (`const` and `static`) in source order.
    /// Tasks run in a fresh interpreter that never executes module-level statements, so without
    /// this a task function could not read any module-level constant. `static mut` is left
    /// uninitialised on purpose: mutable module storage is not shared across tasks. Output
    /// printed by an initializer is discarded so a task does not repeat it.
    pub fn initialize_task_constants(&mut self, program: &Program) {
        for statement in &program.statements {
            if let Statement::ConstDeclaration { storage, .. } = statement {
                if *storage != StorageClass::StaticMut {
                    let _ = self.execute_statement(statement);
                }
            }
        }
        self.output.clear();
    }

    fn static_mut_unavailable(name: &str) -> String {
        format!(
            "`static mut` '{}' is not available here: tasks run in isolated interpreters and cannot access mutable module-level storage (or it was used before its declaration ran)",
            name
        )
    }

    pub fn register_declarations(&mut self, program: &Program) {
        self.type_definition_ids = crate::module_system::backend_type_definition_ids(program);
        self.method_definition_ids = crate::module_system::backend_method_definition_ids(program);
        self.trait_definition_ids = crate::module_system::backend_trait_definition_ids(program);
        self.constant_definition_ids =
            crate::module_system::backend_constant_definition_ids(program);
        self.static_mut_names = program
            .statements
            .iter()
            .filter_map(|statement| match statement {
                Statement::ConstDeclaration {
                    name,
                    storage: StorageClass::StaticMut,
                    ..
                } => Some(name.clone()),
                _ => None,
            })
            .collect();
        self.struct_field_definition_ids.clear();
        self.enum_variant_definition_ids.clear();
        self.structs_by_id.clear();
        self.enums_by_id.clear();
        self.methods_by_type_id.clear();
        self.specialized_methods.clear();
        self.specialized_methods_by_type_id.clear();
        // ---------------------------------------------------------------------
        // Pass 1: register structs
        // ---------------------------------------------------------------------

        // ---------------------------------------------------------------------
        // Pass 1: register structs
        // ---------------------------------------------------------------------

        for statement in &program.statements {
            if let Statement::Struct { name, generic_parameters, fields, .. } = statement {
                if self.structs.contains_key(name) {
                    panic!("Duplicate struct '{}'", name);
                }

                let mut field_list = Vec::new();
                for field in fields {
                    if field_list
                        .iter()
                        .any(|(field_name, _)| field_name == &field.name)
                    {
                        panic!("Duplicate field '{}' in struct '{}'", field.name, name);
                    }
                    field_list.push((field.name.clone(), self.type_from_name_with_generics(field.type_name.as_str(), generic_parameters)));
                }
                let struct_definition = StructDefinition { generic_parameters: generic_parameters.clone(), fields: field_list };
                self.structs.insert(name.clone(), struct_definition.clone());
                if let Some(type_id) = self.type_definition_ids.get(name).cloned() {
                    self.structs_by_id
                        .insert(type_id.clone(), struct_definition);
                    for field in fields {
                        let field_id = crate::hir::HirDefinitionId::scoped(
                            type_id.module.clone(),
                            [type_id.name.clone()],
                            field.name.clone(),
                            crate::hir::HirDefinitionKind::Field,
                        );
                        self.struct_field_definition_ids
                            .insert((type_id.clone(), field.name.clone()), field_id);
                    }
                }
            }
        }

        // ---------------------------------------------------------------------
        // Pass 2: register enums
        // ---------------------------------------------------------------------

        for statement in &program.statements {
            if let Statement::Enum { name, generic_parameters, variants, .. } = statement {
                if self.enums.contains_key(name) {
                    panic!("Duplicate enum '{}'", name);
                }

                let mut variant_map = HashMap::new();

                for variant in variants {
                    if variant_map.contains_key(&variant.name) {
                        panic!("Duplicate variant '{}' in enum '{}'", variant.name, name);
                    }

                    let fields = variant
                        .fields
                        .iter()
                        .map(|field| self.type_from_name_with_generics(field, generic_parameters))
                        .collect();

                    variant_map.insert(variant.name.clone(), EnumVariantDefinition { fields });
                }

                let enum_definition = EnumDefinition {
                    generic_parameters: generic_parameters.clone(),
                    variants: variant_map,
                };
                self.enums.insert(name.clone(), enum_definition.clone());
                if let Some(type_id) = self.type_definition_ids.get(name).cloned() {
                    self.enums_by_id.insert(type_id.clone(), enum_definition);
                    for variant in variants {
                        let variant_id = crate::hir::HirDefinitionId::scoped(
                            type_id.module.clone(),
                            [type_id.name.clone()],
                            variant.name.clone(),
                            crate::hir::HirDefinitionKind::Variant,
                        );
                        self.enum_variant_definition_ids
                            .insert((type_id.clone(), variant.name.clone()), variant_id);
                    }
                }
            }
        }

        // ---------------------------------------------------------------------
        // Pass 3: register functions
        // ---------------------------------------------------------------------

        for statement in &program.statements {
            if let Statement::Function {
                name,
                parameters,
                return_type,
                body,
                generic_parameters,
                is_async,
                foreign_abi,
                ..
            } = statement
            {
                if foreign_abi.is_some() {
                    continue;
                }
                if self.functions.contains_key(name) {
                    panic!("Duplicate function '{}'", name);
                }

                self.functions.insert(
                    name.clone(),
                    Function {
                        parameters: parameters.clone(),
                        return_type: return_type.as_deref().map(str::to_owned),
                        body: body.clone(),
                        generic_parameters: generic_parameters.clone(),
                        is_async: *is_async,
                    },
                );
            }
        }

        // ---------------------------------------------------------------------
        // Pass 4: register impl methods
        // ---------------------------------------------------------------------
        let mut method_dispatch_priorities: HashMap<(crate::hir::HirDefinitionId, String), bool> =
            HashMap::new();
        for statement in &program.statements {
            if let Statement::Impl {
                trait_name,
                generic_parameters: impl_generic_parameters,
                type_name,
                methods,
                ..
            } = statement
            {
                let receiver_name = type_name.nominal_name().unwrap_or(type_name.as_str());
                let target_pattern = self.type_from_name_with_generics(
                    type_name.as_str(),
                    impl_generic_parameters,
                );
                for method in methods {
                    if let Statement::Function {
                        name,
                        parameters,
                        return_type,
                        body,
                        generic_parameters,
                        is_async,
                        ..
                    } = method
                    {
                        // The parser merges impl-level parameters into each method's
                        // generic scope. Keep the impl target pattern separately so
                        // runtime dispatch can distinguish disjoint specializations.
                        let function = Function {
                            parameters: parameters.clone(),
                            return_type: return_type.as_deref().map(str::to_owned),
                            body: body.clone(),
                            generic_parameters: generic_parameters.clone(),
                            is_async: *is_async,
                        };
                        let parameter_patterns: Vec<Type> = parameters
                            .iter()
                            .skip(1)
                            .map(|parameter| {
                                parameter.type_name.as_deref()
                                    .map(|name| self.type_from_name_with_generics(name, generic_parameters))
                                    .unwrap_or(Type::Unknown)
                            })
                            .collect();
                        let is_inherent = trait_name.is_none();
                        let mut register_candidate = true;
                        if let Some(type_id) = self.type_definition_ids.get(receiver_name).cloned() {
                            let key = (type_id.clone(), name.clone());
                            match method_dispatch_priorities.get(&key).copied() {
                                Some(true) if !is_inherent => register_candidate = false,
                                Some(false) if is_inherent => {
                                    self.specialized_methods_by_type_id.remove(&key);
                                    method_dispatch_priorities.insert(key.clone(), true);
                                }
                                Some(_) => {}
                                None => {
                                    method_dispatch_priorities.insert(key.clone(), is_inherent);
                                }
                            }
                            if register_candidate {
                                self.specialized_methods_by_type_id
                                    .entry(key.clone())
                                    .or_default()
                                    .push(SpecializedMethod {
                                        target_pattern: target_pattern.clone(),
                                        parameter_patterns: parameter_patterns.clone(),
                                        function: function.clone(),
                                    });
                                // Compatibility fallback for code paths which still use
                                // nominal-only method lookup.
                                self.methods_by_type_id.insert(key, function.clone());
                            }
                        } else if register_candidate {
                            self.specialized_methods
                                .entry((receiver_name.to_string(), name.clone()))
                                .or_default()
                                .push(SpecializedMethod {
                                    target_pattern: target_pattern.clone(),
                                    parameter_patterns: parameter_patterns.clone(),
                                    function: function.clone(),
                                });
                        }
                        if register_candidate {
                            self.methods.insert(
                                (receiver_name.to_string(), name.clone()),
                                function,
                            );
                        }
                    }
                }
            }
        }
    }

    fn run_top_level(&mut self, program: &Program) {
        // ---------------------------------------------------------------------
        // Execute top-level statements
        // ---------------------------------------------------------------------

        for statement in &program.statements {
            match statement {
                // Declarations are already registered.
                Statement::Function { .. }
                | Statement::Struct { .. }
                | Statement::Enum { .. }
                | Statement::Trait { .. }
                | Statement::Impl { .. }
                | Statement::Import { .. } => {}

                _ => match self.execute_statement(statement) {
                    Flow::Normal => {}

                    Flow::Return(_) => {
                        panic!("return outside function");
                    }

                    Flow::Break => {
                        panic!("break outside loop");
                    }

                    Flow::Continue => {
                        panic!("continue outside loop");
                    }
                },
            }
        }
    }

    // =========================================================================
    // Statement execution
    // =========================================================================

    fn execute_statement(&mut self, statement: &Statement) -> Flow {
        match statement {
            // -----------------------------------------------------------------
            // Variable declarations
            // -----------------------------------------------------------------
            Statement::VariableDeclarations { declarations, .. } => {
                for declaration in declarations {
                    if let Some(expression) = &declaration.value {
                        let value = self.evaluate(expression);

                        self.check_value_type(
                            &format!("Variable '{}' type error", declaration.name),
                            declaration.declared_type.as_deref(),
                            &value,
                        );

                        self.environment
                            .declare(declaration.name.clone(), value, true);
                    }
                }

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Constant declaration
            // -----------------------------------------------------------------
            Statement::ConstDeclaration {
                name,
                declared_type,
                value,
                storage,
                ..
            } => {
                let result = self.evaluate(value);

                let label = if *storage == StorageClass::Const {
                    "Constant"
                } else {
                    "Static"
                };
                self.check_value_type(
                    &format!("{} '{}' type error", label, name),
                    declared_type.as_deref(),
                    &result,
                );

                // `const` and `static` are immutable after this point; only `static mut`
                // may be assigned (by any function, since module-level bindings live in the
                // outermost scope).
                self.environment
                    .declare(name.clone(), result, storage.is_mutable());

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Assignment
            // -----------------------------------------------------------------
            Statement::Assignment { target, value, .. } => {
                let result = self.evaluate(value);

                match target {
                    Expression::Identifier { name, .. } => {
                        if self.environment.get(name).is_some() {
                            if let Err(error) = self.environment.assign(name, result) {
                                panic!("{}", error);
                            }
                        } else if self.static_mut_names.contains(name) {
                            panic!("{}", Self::static_mut_unavailable(name));
                        } else {
                            // Preserve the existing language behavior:
                            // assigning an unknown name creates a variable.
                            self.environment.declare(name.clone(), result, true);
                        }
                    }

                    Expression::Property { object, name, .. } => {
                        self.assign_property(object, name, result);
                    }

                    Expression::Index { .. } => {
                        self.assign_index(target, result);
                    }

                    _ => {
                        panic!("Invalid assignment target");
                    }
                }

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Expression statement
            // -----------------------------------------------------------------
            Statement::Expression { expression, .. } => {
                self.evaluate(expression);
                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Call statement
            // -----------------------------------------------------------------
            Statement::Call { expression, .. } => {
                self.evaluate(expression);
                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Defer
            // -----------------------------------------------------------------
            Statement::Defer { expression, .. } => {
                self.environment.add_defer(expression.clone());
                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Return
            // -----------------------------------------------------------------
            Statement::Return { value, .. } => {
                let result = match value {
                    Some(expr) => self.evaluate(expr),
                    None => Value::None,
                };

                Flow::Return(result)
            }

            // -----------------------------------------------------------------
            // Break
            // -----------------------------------------------------------------
            Statement::Break { .. } => {
                if self.loop_depth == 0 {
                    panic!("break outside loop");
                }

                Flow::Break
            }

            // -----------------------------------------------------------------
            // Continue
            // -----------------------------------------------------------------
            Statement::Continue { .. } => {
                if self.loop_depth == 0 {
                    panic!("continue outside loop");
                }

                Flow::Continue
            }

            // -----------------------------------------------------------------
            // Main
            // -----------------------------------------------------------------
            Statement::Main { body, .. } => {
                let previous_loop_depth = self.loop_depth;
                self.loop_depth = 0;

                let flow = self.execute_scoped_block(body);

                self.loop_depth = previous_loop_depth;

                match flow {
                    Flow::Normal => Flow::Normal,

                    Flow::Return(_) => {
                        panic!("return outside function");
                    }

                    Flow::Break => {
                        panic!("break outside loop");
                    }

                    Flow::Continue => {
                        panic!("continue outside loop");
                    }
                }
            }

            // -----------------------------------------------------------------
            // If
            // -----------------------------------------------------------------
            Statement::If {
                condition,
                body,
                else_body,
                ..
            } => {
                let value = self.evaluate(condition);

                match value {
                    Value::Boolean(true) => self.execute_scoped_block(body),

                    Value::Boolean(false) => match else_body {
                        Some(statements) => self.execute_scoped_block(statements),

                        None => Flow::Normal,
                    },

                    _ => {
                        panic!("If condition must be boolean");
                    }
                }
            }

            // -----------------------------------------------------------------
            // While
            // -----------------------------------------------------------------
            Statement::While {
                condition, body, ..
            } => {
                self.environment.push_scope();
                self.loop_depth += 1;

                loop {
                    let condition_value = self.evaluate(condition);

                    match condition_value {
                        Value::Boolean(true) => {}

                        Value::Boolean(false) => {
                            break;
                        }

                        _ => {
                            self.loop_depth -= 1;
                            self.exit_scope();

                            panic!("While condition must be boolean");
                        }
                    }

                    // Every iteration receives a fresh scope.
                    self.environment.push_scope();

                    let mut flow = Flow::Normal;

                    for statement in body {
                        flow = self.execute_statement(statement);

                        if !matches!(flow, Flow::Normal) {
                            break;
                        }
                    }

                    // Iteration defers execute before control leaves
                    // this iteration.
                    self.exit_scope();

                    match flow {
                        Flow::Normal => {}

                        Flow::Continue => {
                            continue;
                        }

                        Flow::Break => {
                            self.loop_depth -= 1;
                            self.exit_scope();
                            return Flow::Normal;
                        }

                        Flow::Return(value) => {
                            self.loop_depth -= 1;
                            self.exit_scope();
                            return Flow::Return(value);
                        }
                    }
                }

                self.loop_depth -= 1;
                self.exit_scope();

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // For
            // -----------------------------------------------------------------
            Statement::For {
                variable,
                start,
                end,
                body,
                ..
            } => {
                let start_value = self.evaluate(start);
                let end_value = self.evaluate(end);

                let start_number = match start_value {
                    Value::Number(value) => value,
                    _ => {
                        panic!("For loop start must be an integer");
                    }
                };

                let end_number = match end_value {
                    Value::Number(value) => value,
                    _ => {
                        panic!("For loop end must be an integer");
                    }
                };

                self.environment.push_scope();
                self.loop_depth += 1;

                for i in start_number..end_number {
                    // Fresh scope per iteration.
                    self.environment.push_scope();

                    self.environment.set(variable.clone(), Value::Number(i));

                    let mut flow = Flow::Normal;

                    for statement in body {
                        flow = self.execute_statement(statement);

                        if !matches!(flow, Flow::Normal) {
                            break;
                        }
                    }

                    // Iteration defers execute here.
                    self.exit_scope();

                    match flow {
                        Flow::Normal => {}

                        Flow::Continue => {
                            continue;
                        }

                        Flow::Break => {
                            self.loop_depth -= 1;
                            self.exit_scope();
                            return Flow::Normal;
                        }

                        Flow::Return(value) => {
                            self.loop_depth -= 1;
                            self.exit_scope();
                            return Flow::Return(value);
                        }
                    }
                }

                self.loop_depth -= 1;
                self.exit_scope();

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // ForEach
            // -----------------------------------------------------------------
            Statement::ForEach {
                variable,
                iterable,
                body,
                ..
            } => {
                let iterable_value = self.evaluate(iterable);

                let values = match iterable_value {
                    Value::Array(values) | Value::Iterator(values) => values,
                    Value::HashMap(entries) => entries
                        .into_iter()
                        .map(|(k, v)| Value::Tuple(vec![k, v]))
                        .collect(),
                    _ => {
                        panic!("ForEach iterable must be an array, iterator, or hash map");
                    }
                };

                self.environment.push_scope();
                self.loop_depth += 1;

                for value in values {
                    // Fresh scope per iteration.
                    self.environment.push_scope();

                    self.environment.declare(variable.clone(), value, true);

                    let mut flow = Flow::Normal;

                    for statement in body {
                        flow = self.execute_statement(statement);

                        if !matches!(flow, Flow::Normal) {
                            break;
                        }
                    }

                    // Iteration defers execute before control leaves
                    // this iteration.
                    self.exit_scope();

                    match flow {
                        Flow::Normal => {}

                        Flow::Continue => {
                            continue;
                        }

                        Flow::Break => {
                            self.loop_depth -= 1;
                            self.exit_scope();
                            return Flow::Normal;
                        }

                        Flow::Return(value) => {
                            self.loop_depth -= 1;
                            self.exit_scope();
                            return Flow::Return(value);
                        }
                    }
                }

                self.loop_depth -= 1;
                self.exit_scope();

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Match
            // -----------------------------------------------------------------
            Statement::Match {
                expression, arms, ..
            } => {
                let value = self.evaluate(expression);

                for arm in arms {
                    if let Some(bindings) = self.pattern_matches(&arm.pattern, &value) {
                        self.environment.push_scope();
                        for (name, binding_value) in bindings {
                            self.environment.declare(name, binding_value, true);
                        }
                        let guard_passes = arm
                            .guard
                            .as_ref()
                            .map(|g| matches!(self.evaluate(g), Value::Boolean(true)))
                            .unwrap_or(true);
                        if !guard_passes {
                            self.exit_scope();
                            continue;
                        }
                        let flow = self.execute_statement_list(&arm.body);

                        self.exit_scope();

                        return flow;
                    }
                }

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Function declaration
            // -----------------------------------------------------------------
            Statement::Function {
                name,
                parameters,
                return_type,
                body,
                generic_parameters,
                is_async,
                ..
            } => {
                self.functions.insert(
                    name.clone(),
                    Function {
                        parameters: parameters.clone(),
                        return_type: return_type.as_deref().map(str::to_owned),
                        body: body.clone(),
                        generic_parameters: generic_parameters.clone(),
                        is_async: *is_async,
                    },
                );

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Struct declaration
            // -----------------------------------------------------------------
            Statement::Struct { .. } => Flow::Normal,

            // -----------------------------------------------------------------
            // Enum declaration
            // -----------------------------------------------------------------
            Statement::Enum { name, generic_parameters, variants, .. } => {
                let mut variant_map = HashMap::new();

                for variant in variants {
                    let fields = variant
                        .fields
                        .iter()
                        .map(|field| self.type_from_name(field))
                        .collect();

                    variant_map.insert(variant.name.clone(), EnumVariantDefinition { fields });
                }

                self.enums.insert(
                    name.clone(),
                    EnumDefinition {
                        generic_parameters: generic_parameters.clone(),
                        variants: variant_map,
                    },
                );

                Flow::Normal
            }

            // -----------------------------------------------------------------
            // Trait / impl
            // -----------------------------------------------------------------
            Statement::Trait { .. } => Flow::Normal,

            Statement::Impl { .. } => Flow::Normal,
            Statement::Import { .. } => Flow::Normal,
        }
    }

    fn execute_statement_list(&mut self, statements: &[Statement]) -> Flow {
        for statement in statements {
            let flow = self.execute_statement(statement);

            if !matches!(flow, Flow::Normal) {
                return flow;
            }
        }

        Flow::Normal
    }

    // =========================================================================
    // Pattern matching
    // =========================================================================

    fn pattern_matches(&self, pattern: &Pattern, value: &Value) -> Option<Vec<(String, Value)>> {
        match (&pattern.kind, value) {
            // -----------------------------------------------------------------
            // Wildcard
            // -----------------------------------------------------------------
            (PatternKind::Wildcard, _) => Some(Vec::new()),

            // -----------------------------------------------------------------
            // Identifier binding
            // -----------------------------------------------------------------
            (PatternKind::Identifier(name), value) => Some(vec![(name.clone(), value.clone())]),

            // -----------------------------------------------------------------
            // Number
            // -----------------------------------------------------------------
            (PatternKind::Number(expected), Value::Number(actual)) if expected == actual => {
                Some(Vec::new())
            }

            // -----------------------------------------------------------------
            // Float
            // -----------------------------------------------------------------
            (PatternKind::Float(expected), Value::Float(actual)) if expected == actual => {
                Some(Vec::new())
            }

            // -----------------------------------------------------------------
            // String
            // -----------------------------------------------------------------
            (PatternKind::String(expected), Value::String(actual)) if expected == actual => {
                Some(Vec::new())
            }

            // -----------------------------------------------------------------
            // Boolean
            // -----------------------------------------------------------------
            (PatternKind::Boolean(expected), Value::Boolean(actual)) if expected == actual => {
                Some(Vec::new())
            }

            // -----------------------------------------------------------------
            // Built-in Option variants (`Some(x)` / `None`). Result values are ordinary
            // `Value::Enum`s named `Result`, so the enum arm below matches `Ok` / `Err`.
            // -----------------------------------------------------------------
            (PatternKind::Variant { name, bindings }, Value::Option(option)) => {
                match (name.as_str(), option) {
                    ("Option::Some", Some(inner)) if bindings.len() == 1 => {
                        self.pattern_matches(&bindings[0], inner)
                    }
                    ("Option::None", None) if bindings.is_empty() => Some(Vec::new()),
                    _ => None,
                }
            }

            // -----------------------------------------------------------------
            // Enum variant
            // -----------------------------------------------------------------
            (
                PatternKind::Variant { name, bindings },
                Value::Enum {
                    enum_name,
                    variant,
                    values,
                    ..
                },
            ) => {
                let expected_name = format!("{}::{}", enum_name, variant);
                let identity_matches =
                    if let Some((expected_enum, expected_variant)) = name.split_once("::") {
                        if let (Some(expected_id), Some(actual_id)) = (
                            self.type_definition_ids.get(expected_enum),
                            self.type_definition_ids.get(enum_name),
                        ) {
                            expected_id == actual_id
                                && expected_variant == variant
                                && self
                                    .enum_variant_definition_ids
                                    .contains_key(&(actual_id.clone(), variant.clone()))
                        } else {
                            name == &expected_name
                        }
                    } else {
                        false
                    };
                if !identity_matches {
                    return None;
                }

                if bindings.len() != values.len() {
                    return None;
                }

                let mut all = Vec::new();
                for (nested_pattern, nested_value) in bindings.iter().zip(values) {
                    all.extend(self.pattern_matches(nested_pattern, nested_value)?);
                }
                Some(all)
            }

            (PatternKind::Tuple(patterns), Value::Tuple(values))
                if patterns.len() == values.len() =>
            {
                let mut all = Vec::new();
                for (p, v) in patterns.iter().zip(values) {
                    all.extend(self.pattern_matches(p, v)?);
                }
                Some(all)
            }
            (
                PatternKind::Struct { name, fields, .. },
                Value::Struct {
                    name: actual_name,
                    fields: actual_fields,
                    ..
                },
            ) => {
                let same_type = match (
                    self.type_definition_ids.get(name),
                    self.type_definition_ids.get(actual_name),
                ) {
                    (Some(expected), Some(actual)) => expected == actual,
                    _ => name == actual_name,
                };
                if !same_type {
                    return None;
                }
                let type_id = self.type_definition_ids.get(actual_name);
                let mut all = Vec::new();
                for (field_name, nested) in fields {
                    if let Some(type_id) = type_id {
                        if !self
                            .struct_field_definition_ids
                            .contains_key(&(type_id.clone(), field_name.clone()))
                        {
                            return None;
                        }
                    }
                    let field_value = actual_fields.get(field_name)?;
                    all.extend(self.pattern_matches(nested, field_value)?);
                }
                Some(all)
            }
            (
                PatternKind::At {
                    name,
                    pattern: nested,
                },
                value,
            ) => {
                let mut all = vec![(name.clone(), value.clone())];
                all.extend(self.pattern_matches(nested, value)?);
                Some(all)
            }
            (PatternKind::Or(patterns), value) => {
                patterns.iter().find_map(|p| self.pattern_matches(p, value))
            }
            (
                PatternKind::Range {
                    start,
                    end,
                    inclusive,
                },
                Value::Number(value),
            ) if *value >= *start
                && ((*inclusive && *value <= *end) || (!*inclusive && *value < *end)) =>
            {
                Some(Vec::new())
            }
            _ => None,
        }
    }

    // =========================================================================
    // Expression evaluation
    // =========================================================================

    fn evaluate(&mut self, expr: &Expression) -> Value {
        match expr {
            // -----------------------------------------------------------------
            // Literals
            // -----------------------------------------------------------------
            Expression::Number { value, .. } => Value::Number(*value),

            Expression::WideNumber { value, .. } => Value::from_wide(WideInt::from_u128(*value)),

            Expression::Float { value, .. } => Value::Float(*value),

            Expression::Boolean { value, .. } => Value::Boolean(*value),

            Expression::String { value, .. } => Value::String(value.clone()),

            // -----------------------------------------------------------------
            // Identifier
            // -----------------------------------------------------------------
            Expression::Identifier { name, .. } => match self.environment.get(name) {
                Some(value) => value.clone(),
                None => match self.resolve_function_value(name) {
                    Some(symbol) => Value::Function(symbol),
                    None if crate::stdlib_ext::is_builtin(name) => Value::Builtin(name.clone()),
                    None if self.static_mut_names.contains(name) => {
                        panic!("{}", Self::static_mut_unavailable(name))
                    }
                    None => panic!("Runtime error: unknown variable '{}'", name),
                },
            },

            Expression::Closure { name, captures, .. } => {
                let Some(symbol) = self.resolve_function_value(name) else {
                    panic!("Runtime error: closure function '{}' was not registered", name);
                };
                let captured_values: Vec<Value> = captures
                    .iter()
                    .map(|capture| {
                        if let Some(value) = self.environment.get(capture) {
                            value.clone()
                        } else if let Some(function_symbol) = self.resolve_function_value(capture) {
                            Value::Function(function_symbol)
                        } else if crate::stdlib_ext::is_builtin(capture) {
                            Value::Builtin(capture.clone())
                        } else if self.structs.contains_key(capture) || self.enums.contains_key(capture) {
                            // Constructor names are captured syntactically but resolved by the
                            // normal constructor path before local function-value lookup.
                            Value::None
                        } else {
                            panic!("Runtime error: cannot capture unknown name '{}'", capture)
                        }
                    })
                    .collect();
                let closure_id = format!("{}#closure{}", symbol, self.next_closure_id);
                self.next_closure_id += 1;
                self.closure_captures.insert(closure_id.clone(), captured_values);
                Value::Function(closure_id)
            }

            // -----------------------------------------------------------------
            // Array
            // -----------------------------------------------------------------
            Expression::Tuple { elements, .. } => {
                Value::Tuple(elements.iter().map(|e| self.evaluate(e)).collect())
            }

            Expression::Array { elements, .. } => {
                let values = elements
                    .iter()
                    .map(|element| self.evaluate(element))
                    .collect();

                Value::Array(values)
            }

            // -----------------------------------------------------------------
            // Indexing
            // -----------------------------------------------------------------
            Expression::Index { array, index, .. } => {
                // `map[key]` on a variable looks the key up in place, without copying the map.
                if let Expression::Identifier { name, .. } = &**array {
                    if matches!(self.environment.get(name), Some(Value::HashMap(_))) {
                        let key = self.evaluate(index);
                        if let Some(Value::HashMap(map)) = self.environment.get(name) {
                            return map
                                .get(&key)
                                .cloned()
                                .unwrap_or_else(|| panic!("key not found in map: {}", key));
                        }
                    }
                }
                let array_value = self.evaluate(array);
                let index_value = self.evaluate(index);
                if let Value::Struct { name, .. } = &array_value {
                    let type_name = name.clone();
                    let function = match self.type_definition_ids.get(&type_name) {
                        Some(id) => self
                            .methods_by_type_id
                            .get(&(id.clone(), "index".to_string()))
                            .cloned(),
                        None => self
                            .methods
                            .get(&(type_name.clone(), "index".to_string()))
                            .cloned(),
                    };
                    if let Some(function) = function {
                        return self.invoke_function(
                            &format!("{}.index", type_name),
                            &function,
                            vec![array_value, index_value],
                        );
                    }
                }

                match (array_value, index_value) {
                    (Value::Array(values), Value::Number(index)) => {
                        if index < 0 {
                            panic!("Array index out of bounds");
                        }

                        values
                            .get(index as usize)
                            .cloned()
                            .unwrap_or_else(|| panic!("Array index out of bounds"))
                    }
                    (Value::HashMap(entries), key) => entries
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| panic!("key not found in map: {}", key)),
                    (Value::Tuple(values), Value::Number(index)) => {
                        if index < 0 {
                            panic!("Tuple index out of bounds");
                        }
                        values
                            .get(index as usize)
                            .cloned()
                            .unwrap_or_else(|| panic!("Tuple index out of bounds"))
                    }

                    _ => {
                        panic!(
                            "Invalid array indexing: index must be a number and target must be an array"
                        );
                    }
                }
            }

            // -----------------------------------------------------------------
            // Property access
            // -----------------------------------------------------------------
            Expression::Property { object, name, .. } => {
                let value = self.evaluate(object);

                match value {
                    Value::Struct {
                        name: struct_symbol,
                        fields,
                        ..
                    } => {
                        self.validate_struct_field_identity(&struct_symbol, name);
                        fields
                            .get(name)
                            .cloned()
                            .unwrap_or_else(|| panic!("Unknown field '{}'", name))
                    }

                    _ => {
                        panic!("Property access requires a struct");
                    }
                }
            }

            // -----------------------------------------------------------------
            // Method calls
            // -----------------------------------------------------------------
            Expression::MethodCall {
                object,
                method,
                arguments,
                ..
            } => self.evaluate_method_call(object, method, arguments),

            // -----------------------------------------------------------------
            // Await
            // -----------------------------------------------------------------
            // Async runtime semantics are not implemented yet.
            //
            // For the 0.2 interpreter, await simply evaluates the wrapped
            // expression and returns its value. The real Task<T> runtime
            // behavior will be introduced with async/await support.
            Expression::Await { expression, .. } => match self.evaluate(expression) {
                Value::Task(value) => match *value {
                    Value::Struct { name, fields, .. } if name == "__PendingTask" => {
                        let id = match fields.get("id") {
                            Some(Value::Number(id)) => *id,
                            _ => panic!("await: corrupt pending task"),
                        };
                        let (data, lines) =
                            crate::conc_ext::join(id).unwrap_or_else(|e| panic!("await: {}", e));
                        self.push_output(lines);
                        crate::stdlib_ext::data_to_value(data)
                    }
                    other => other,
                },
                other => panic!("await expects Task<T>, got {}", other),
            },

            // -----------------------------------------------------------------
            // Function calls
            // -----------------------------------------------------------------
            Expression::Call {
                name, arguments, ..
            } => {
                if name == "__fusion_derive_debug" {
                    if arguments.len() != 1 {
                        panic!("internal derive debug helper expects one argument");
                    }
                    return Value::String(format!("{:?}", self.evaluate(&arguments[0])));
                }
                if name == "__fusion_derive_eq" {
                    if arguments.len() != 2 {
                        panic!("internal derive equality helper expects two arguments");
                    }
                    let left = self.evaluate(&arguments[0]);
                    let right = self.evaluate(&arguments[1]);
                    return Value::Boolean(values_equal(&left, &right));
                }
                // Struct constructor: project programs use the HIR-keyed table;
                // the string-keyed map remains only for standalone source execution.
                let struct_definition = match self.type_definition_ids.get(name) {
                    Some(id) => self.structs_by_id.get(id).cloned(),
                    None => self.structs.get(name).cloned(),
                };
                if let Some(struct_definition) = struct_definition {
                    if arguments.len() != struct_definition.fields.len() {
                        panic!(
                            "Struct '{}' expects {} arguments, got {}",
                            name,
                            struct_definition.fields.len(),
                            arguments.len()
                        );
                    }

                    let mut fields = HashMap::new();

                    for ((field_name, expected_type), argument) in
                        struct_definition.fields.iter().zip(arguments.iter())
                    {
                        self.validate_struct_field_identity(name, field_name);
                        let value = self.evaluate(argument);

                        if !self.value_matches_type_value(&value, expected_type) {
                            panic!(
                                "Invalid value for field '{}.{}': expected {:?}, got {:?}",
                                name, field_name, expected_type, value
                            );
                        }

                        fields.insert(field_name.clone(), value);
                    }

                    let field_patterns: Vec<Type> = struct_definition.fields.iter()
                        .map(|(_, ty)| ty.clone())
                        .collect();
                    let field_values: Vec<Value> = struct_definition.fields.iter()
                        .filter_map(|(field_name, _)| fields.get(field_name).cloned())
                        .collect();
                    let type_arguments = self.infer_runtime_type_arguments(
                        &struct_definition.generic_parameters,
                        &field_patterns,
                        &field_values,
                    );
                    return Value::Struct {
                        name: name.clone(),
                        type_arguments,
                        fields,
                    };
                }

                self.call_function(name, arguments, &[])
            }

            // -----------------------------------------------------------------
            // Struct constructor
            // -----------------------------------------------------------------
            Expression::StructConstructor { name, fields, .. } => {
                let definition = match self.type_definition_ids.get(name) {
                    Some(id) => self.structs_by_id.get(id).cloned(),
                    None => self.structs.get(name).cloned(),
                };

                if definition.is_none() {
                    panic!("Unknown struct '{}'", name);
                }

                let definition = definition.unwrap();

                let mut result = HashMap::new();

                for (field_name, expression) in fields {
                    self.validate_struct_field_identity(name, field_name);
                    let expected_type = definition
                        .fields
                        .iter()
                        .find(|(name, _)| name == field_name)
                        .map(|(_, ty)| ty);

                    let Some(expected_type) = expected_type else {
                        panic!("Unknown field '{}' on struct '{}'", field_name, name);
                    };

                    let value = self.evaluate(expression);

                    if !self.value_matches_type_value(&value, expected_type) {
                        panic!(
                            "Invalid value for field '{}.{}': expected {:?}, got {:?}",
                            name, field_name, expected_type, value
                        );
                    }

                    result.insert(field_name.clone(), value);
                }

                // Require all declared fields.
                // Require all declared fields.
                for (field_name, _) in &definition.fields {
                    if !result.contains_key(field_name) {
                        panic!(
                            "Missing field '{}' in struct constructor '{}'",
                            field_name, name
                        );
                    }
                }

                let field_patterns: Vec<Type> = definition.fields.iter()
                    .map(|(_, ty)| ty.clone())
                    .collect();
                let field_values: Vec<Value> = definition.fields.iter()
                    .filter_map(|(field_name, _)| result.get(field_name).cloned())
                    .collect();
                let type_arguments = self.infer_runtime_type_arguments(
                    &definition.generic_parameters,
                    &field_patterns,
                    &field_values,
                );

                Value::Struct {
                    name: name.clone(),
                    type_arguments,
                    fields: result,
                }
            }

            // -----------------------------------------------------------------
            // Enum constructor
            // -----------------------------------------------------------------
            Expression::EnumConstructor {
                enum_name,
                variant,
                arguments,
                ..
            } => {
                let enum_definition = match self.type_definition_ids.get(enum_name) {
                    Some(id) => self.enums_by_id.get(id).cloned(),
                    None => self.enums.get(enum_name).cloned(),
                };

                let Some(enum_definition) = enum_definition else {
                    panic!("Unknown enum '{}'", enum_name);
                };

                let variant_definition = enum_definition.variants.get(variant).cloned();

                let Some(variant_definition) = variant_definition else {
                    panic!("Unknown variant '{}::{}'", enum_name, variant);
                };
                if self.type_definition_ids.contains_key(enum_name)
                    && self
                        .enum_variant_hir_definition_id(enum_name, variant)
                        .is_none()
                {
                    panic!(
                        "enum variant '{}::{}' has no matching HIR declaration identity",
                        enum_name, variant
                    );
                }

                if arguments.len() != variant_definition.fields.len() {
                    panic!(
                        "Enum variant '{}::{}' expects {} arguments, got {}",
                        enum_name,
                        variant,
                        variant_definition.fields.len(),
                        arguments.len()
                    );
                }

                let mut values = Vec::new();

                for (argument, expected_type) in
                    arguments.iter().zip(variant_definition.fields.iter())
                {
                    let value = self.evaluate(argument);

                    if !self.value_matches_type_value(&value, expected_type) {
                        panic!(
                            "Invalid value in enum variant '{}::{}': expected {:?}, got {:?}",
                            enum_name, variant, expected_type, value
                        );
                    }

                    values.push(value);
                }

                let type_arguments = self.infer_runtime_type_arguments(
                    &enum_definition.generic_parameters,
                    &variant_definition.fields,
                    &values,
                );

                Value::Enum {
                    enum_name: enum_name.clone(),
                    variant: variant.clone(),
                    type_arguments,
                    values,
                }
            }

            // -----------------------------------------------------------------
            // Type conversion
            // -----------------------------------------------------------------
            Expression::Conversion {
                kind,
                expression,
                target_type,
                ..
            } => {
                let value = self.evaluate(expression);
                self.convert_value(value, kind, target_type)
            }

            // -----------------------------------------------------------------
            // Binary expression
            // -----------------------------------------------------------------
            Expression::Binary {
                left,
                operator,
                right,
                ..
            } => {
                let left_value = self.evaluate(left);

                let right_value = self.evaluate(right);

                self.evaluate_binary(left_value, operator, right_value)
            }

            // -----------------------------------------------------------------
            // Unary expression
            // -----------------------------------------------------------------
            Expression::Unary {
                operator,
                expression,
                ..
            } => {
                let value = self.evaluate(expression);

                match operator {
                    UnaryOperator::Negate => match value {
                        Value::Number(value) => match value.checked_neg() {
                            Some(negated) => Value::Number(negated),
                            None => Value::from_wide(
                                WideInt::from_i64(value)
                                    .checked_neg()
                                    .expect("the negation of an i64 always fits the wide range"),
                            ),
                        },

                        Value::Wide(value) => Value::from_wide(
                            value
                                .checked_neg()
                                .unwrap_or_else(|| panic!("Integer overflow in negation")),
                        ),

                        Value::Float(value) => Value::Float(-value),

                        _ => {
                            panic!("Unary '-' requires a numeric value");
                        }
                    },

                    UnaryOperator::Deref => match &value {
                        Value::Struct { name, .. } => {
                            let type_name = name.clone();
                            let function = match self.type_definition_ids.get(&type_name) {
                                Some(id) => self
                                    .methods_by_type_id
                                    .get(&(id.clone(), "deref".to_string()))
                                    .cloned(),
                                None => self
                                    .methods
                                    .get(&(type_name.clone(), "deref".to_string()))
                                    .cloned(),
                            }
                            .unwrap_or_else(|| {
                                panic!("Type '{}' does not implement Deref", type_name)
                            });
                            self.invoke_function(
                                &format!("{}.deref", type_name),
                                &function,
                                vec![value],
                            )
                        }
                        _ => panic!("Deref requires a type implementing deref()"),
                    },
                    UnaryOperator::Not => match value {
                        Value::Boolean(value) => Value::Boolean(!value),

                        _ => {
                            panic!("Unary 'not' requires a boolean value");
                        }
                    },
                }
            }
        }
    }

    // =========================================================================
    // Value / Type compatibility
    // =========================================================================

    fn value_matches_type_value(&self, value: &Value, expected: &Type) -> bool {
        match expected {
            Type::Unknown => true,
            Type::Num => matches!(value, Value::Number(_)),
            Type::Float => matches!(value, Value::Float(_)),
            Type::Bool => matches!(value, Value::Boolean(_)),
            Type::String => matches!(value, Value::String(_)),
            Type::Tuple(types) => match value {
                Value::Tuple(values) if values.len() == types.len() => values
                    .iter()
                    .zip(types)
                    .all(|(v, t)| self.value_matches_type_value(v, t)),
                _ => false,
            },
            Type::Generic(name) if IntKind::from_name(name).is_some() => {
                fixed_integer_accepts(name, value)
            }
            Type::Generic(name) if matches!(name.as_str(), "f32" | "f64") => {
                matches!(value, Value::Float(_))
            }
            Type::Generic(name) if name != "*opaque" => true,
            Type::File => matches!(value, Value::File(_)),
            Type::Array(inner) => match value {
                Value::Array(values) => values
                    .iter()
                    .all(|v| self.value_matches_type_value(v, inner)),
                _ => false,
            },
            Type::Iterator(inner) => match value {
                Value::Iterator(values) => values
                    .iter()
                    .all(|v| self.value_matches_type_value(v, inner)),
                _ => false,
            },
            Type::HashMap(_, _) => matches!(value, Value::HashMap(_)),
            Type::Option(inner) => match value {
                Value::Option(Some(v)) => self.value_matches_type_value(v, inner),
                Value::Option(None) => true,
                _ => false,
            },

            Type::Function(_, _) => matches!(value, Value::Function(_) | Value::Builtin(_)),

            // Applied nominal values retain their inferred generic arguments.
            // Unknown arguments remain permissive for legacy values produced by
            // builtins or deserialization paths that do not carry type metadata.
            Type::Applied(_, _) => {
                let actual = self.runtime_type_of_value(value);
                Self::runtime_type_compatible(expected, &actual)
            },

            Type::Result(ok, err) => match value {
                Value::Enum {
                    enum_name,
                    variant,
                    values,
                    ..
                } if enum_name == "Result" && values.len() == 1 => match variant.as_str() {
                    "Ok" => self.value_matches_type_value(&values[0], ok),
                    "Err" => self.value_matches_type_value(&values[0], err),
                    _ => false,
                },
                _ => false,
            },

            // Generic type parameters are currently erased to the internal
            // `Struct("unknown")` placeholder inside generic declarations.
            // Treat that placeholder as unconstrained at runtime; concrete
            // argument compatibility is checked by the type checker.
            Type::Struct(expected_name) if expected_name == "unknown" => true,

            Type::Enum(expected_name) => match value {
                Value::Enum { enum_name, .. } => {
                    self.nominal_type_symbols_match(expected_name, enum_name)
                }
                _ => false,
            },

            Type::Struct(expected_name) => {
                // `Type::Struct` is also the compatibility representation for user-defined
                // generic applications. Runtime values currently retain only the nominal
                // constructor, so compare the outer type name and leave argument checking to
                // the static type checker.
                let nominal_name = match crate::type_expr::TypeExpr::parse(expected_name) {
                    Ok(crate::type_expr::TypeExpr::Named { name, .. }) => name,
                    _ => expected_name.clone(),
                };
                match value {
                    Value::Struct { name, .. } => {
                        self.nominal_type_symbols_match(&nominal_name, name)
                    }
                    _ => false,
                }
            }

            _ => false,
        }
    }

    // =========================================================================
    // Method calls
    // =========================================================================

    fn convert_value(&mut self, value: Value, kind: &ConversionKind, target: &str) -> Value {
        let explicit = |value: Value, target: &str| -> Result<Value, String> {
            match (value, target) {
                (Value::Number(v), "float" | "f64") => Ok(Value::Float(v as f64)),
                (Value::Number(v), "f32") => Ok(Value::Float((v as f32) as f64)),
                (Value::Wide(w), "float" | "f64") => Ok(Value::Float(w.to_f64())),
                (Value::Wide(w), "f32") => Ok(Value::Float(w.to_f32() as f64)),
                (Value::Float(v), "f32") => Ok(Value::Float((v as f32) as f64)),
                (Value::Float(v), "f64") => Ok(Value::Float(v)),
                (Value::Float(v), "num") => Ok(Value::Number(v as i64)),
                (Value::Float(v), t) if IntKind::from_name(t).is_some() => {
                    let kind = IntKind::from_name(t).expect("checked by the guard");
                    let wide = WideInt::from_f64(v)
                        .ok_or_else(|| format!("value cannot be represented by {}", t))?;
                    if kind.contains(wide) {
                        Ok(Value::from_wide(wide))
                    } else {
                        Err(format!("value is outside the range of {}", t))
                    }
                }
                (integer @ (Value::Number(_) | Value::Wide(_)), t)
                    if IntKind::from_name(t).is_some() =>
                {
                    let kind = IntKind::from_name(t).expect("checked by the guard");
                    let wide = integer
                        .as_wide()
                        .expect("number and wide values are integers");
                    if kind.contains(wide) {
                        Ok(integer)
                    } else {
                        Err(format!("value is outside the range of {}", t))
                    }
                }
                (Value::Number(v), "string") => Ok(Value::String(v.to_string())),
                (Value::Wide(w), "string") => Ok(Value::String(w.to_string())),
                (Value::Float(v), "string") => Ok(Value::String(v.to_string())),
                (Value::Boolean(v), "string") => Ok(Value::String(v.to_string())),
                (Value::String(v), "num") => v
                    .parse::<i64>()
                    .map(Value::Number)
                    .map_err(|e| e.to_string()),
                (Value::String(v), t) if IntKind::from_name(t).is_some() => {
                    let kind = IntKind::from_name(t).expect("checked by the guard");
                    let wide = WideInt::parse(&v)
                        .ok_or_else(|| format!("invalid integer literal '{}'", v))?;
                    if kind.contains(wide) {
                        Ok(Value::from_wide(wide))
                    } else {
                        Err(format!("value is outside the range of {}", t))
                    }
                }
                (Value::String(v), "float") => v
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|e| e.to_string()),
                (Value::String(v), "bool") => match v.as_str() {
                    "true" => Ok(Value::Boolean(true)),
                    "false" => Ok(Value::Boolean(false)),
                    _ => Err("expected 'true' or 'false'".into()),
                },
                (Value::Boolean(v), "num") => Ok(Value::Number(if v { 1 } else { 0 })),
                (Value::Number(v), "bool") => Ok(Value::Boolean(v != 0)),
                (Value::Wide(_), "bool") => Ok(Value::Boolean(true)),
                (Value::Float(v), "bool") => Ok(Value::Boolean(v != 0.0)),
                (v, t) if self.value_matches_type(&v, t) => Ok(v),
                (_, t) => Err(format!("cannot convert to {}", t)),
            }
        };
        match kind {
            ConversionKind::As => {
                explicit(value, target).unwrap_or_else(|e| panic!("invalid 'as' conversion: {}", e))
            }
            ConversionKind::Try => {
                let function = format!("try_{}", target);
                if self.functions.contains_key(&function) {
                    let saved = value.clone();
                    self.environment.push_scope();
                    self.environment
                        .declare("__conversion_value".into(), saved, true);
                    let result = self.call_function(
                        &function,
                        &[Expression::Identifier {
                            name: "__conversion_value".into(),
                            span: crate::span::Span::point(0),
                        }],
                        &[],
                    );
                    self.environment.pop_scope();
                    result
                } else {
                    Value::Option(explicit(value, target).ok().map(Box::new))
                }
            }
            ConversionKind::From => {
                let function = format!("from_{}", target);
                if self.functions.contains_key(&function) {
                    let saved = value.clone();
                    self.environment.push_scope();
                    self.environment
                        .declare("__conversion_value".into(), saved, true);
                    let result = self.call_function(
                        &function,
                        &[Expression::Identifier {
                            name: "__conversion_value".into(),
                            span: crate::span::Span::point(0),
                        }],
                        &[],
                    );
                    self.environment.pop_scope();
                    return result;
                }
                explicit(value, target)
                    .unwrap_or_else(|e| panic!("invalid 'from' conversion: {}", e))
            }
        }
    }

    /// Evaluates the bound arguments of `slice(a, b)`, `slice_from(a)` or `slice_to(b)` and
    /// validates them against `len`.
    fn evaluate_slice_bounds(
        &mut self,
        method: &str,
        len: usize,
        arguments: &[Expression],
    ) -> (usize, usize) {
        let expected = if method == "slice" { 2 } else { 1 };
        if arguments.len() != expected {
            panic!("{}() expects {} bound(s)", method, expected);
        }
        let mut bounds = Vec::new();
        for argument in arguments {
            match self.evaluate(argument) {
                Value::Number(number) => bounds.push(number),
                other => panic!("{}() expects numeric bounds, got {}", method, other),
            }
        }
        let (start, end) = match method {
            "slice" => (Some(bounds[0]), Some(bounds[1])),
            "slice_from" => (Some(bounds[0]), None),
            _ => (None, Some(bounds[0])),
        };
        crate::stdlib_ext::slice_bounds(len, start, end, method)
    }

    fn evaluate_method_call(
        &mut self,
        object: &Expression,
        method: &str,
        arguments: &[Expression],
    ) -> Value {
        // Common map operations on a variable run in place: evaluating the receiver would copy
        // the whole map for every call.
        if let Expression::Identifier { name, .. } = object {
            if matches!(self.environment.get(name), Some(Value::HashMap(_))) {
                if let Some(result) = self.evaluate_hashmap_method_in_place(name, method, arguments)
                {
                    return result;
                }
            }
        }

        let object_value = self.evaluate(object);

        match object_value.clone() {
            Value::TcpStream(stream) => match method {
                "send" => {
                    if arguments.len() != 1 {
                        panic!("send() expects one string");
                    }
                    let Value::String(text) = self.evaluate(&arguments[0]) else {
                        panic!("send() expects string");
                    };
                    let mut b = stream.borrow_mut();
                    let Some(s) = b.as_mut() else {
                        panic!("stream is closed");
                    };
                    s.write_all(text.as_bytes()).unwrap();
                    Value::None
                }
                "receive" => {
                    if !arguments.is_empty() {
                        panic!("receive() expects no arguments");
                    }
                    let mut b = stream.borrow_mut();
                    let Some(s) = b.as_mut() else {
                        panic!("stream is closed");
                    };
                    let mut buf = String::new();
                    s.read_to_string(&mut buf).unwrap();
                    Value::String(buf)
                }
                "close" => {
                    if !arguments.is_empty() {
                        panic!("close() expects no arguments");
                    }
                    stream.borrow_mut().take();
                    Value::None
                }
                _ => panic!("Unknown TcpStream method '{}'", method),
            },
            Value::File(file) => match method {
                "read" => {
                    if !arguments.is_empty() {
                        panic!("read() expects no arguments");
                    }
                    let mut borrowed = file.borrow_mut();
                    let Some(f) = borrowed.as_mut() else {
                        panic!("file is closed");
                    };
                    f.seek(std::io::SeekFrom::Start(0))
                        .expect("failed to seek file");
                    let mut text = String::new();
                    f.read_to_string(&mut text).expect("failed to read file");
                    Value::String(text)
                }
                "write" => {
                    if arguments.len() != 1 {
                        panic!("write() expects one argument");
                    }
                    let text = self.evaluate(&arguments[0]);
                    let Value::String(text) = text else {
                        panic!("write() expects a string");
                    };
                    let mut borrowed = file.borrow_mut();
                    let Some(f) = borrowed.as_mut() else {
                        panic!("file is closed");
                    };
                    f.write_all(text.as_bytes()).expect("failed to write file");
                    f.flush().expect("failed to write file");
                    Value::None
                }
                "close" => {
                    if !arguments.is_empty() {
                        panic!("close() expects no arguments");
                    }
                    file.borrow_mut().take();
                    Value::None
                }
                _ => panic!("Unknown File method '{}'", method),
            },
            Value::Option(_) => {
                let builtin = match method {
                    "is_some" => "option_is_some",
                    "is_none" => "option_is_none",
                    "unwrap" => "option_unwrap",
                    "expect" => "option_expect",
                    "unwrap_or" => "option_unwrap_or",
                    "unwrap_or_else" => "option_unwrap_or_else",
                    "ok_or" => "option_ok_or",
                    "map" => "option_map",
                    "and_then" => "option_and_then",
                    _ => panic!("Option has no method '{}'", method),
                };
                let mut evaluated = vec![object_value.clone()];
                for argument in arguments {
                    evaluated.push(self.evaluate(argument));
                }
                crate::stdlib_ext::call(self, builtin, evaluated)
            }
            Value::Enum { enum_name, .. } if enum_name == "Result" => {
                let builtin = match method {
                    "is_ok" => "result_is_ok",
                    "is_err" => "result_is_err",
                    "unwrap" => "result_unwrap",
                    "unwrap_err" => "result_unwrap_err",
                    "expect" => "result_expect",
                    "unwrap_or" => "result_unwrap_or",
                    "unwrap_or_else" => "result_unwrap_or_else",
                    "ok" => "result_ok",
                    "err" => "result_err",
                    "map" => "result_map",
                    "map_err" => "result_map_err",
                    "and_then" => "result_and_then",
                    _ => panic!("Result has no method '{}'", method),
                };
                let mut evaluated = vec![object_value.clone()];
                for argument in arguments {
                    evaluated.push(self.evaluate(argument));
                }
                crate::stdlib_ext::call(self, builtin, evaluated)
            }
            Value::Array(values) => self.evaluate_array_method(object, values, method, arguments),
            Value::Iterator(values) => self.evaluate_iterator_method(values, method, arguments),
            Value::HashMap(entries) => {
                self.evaluate_hashmap_method(object, entries, method, arguments)
            }
            Value::String(text) => self.evaluate_string_method(text, method, arguments),
            Value::Struct { name, .. }
            | Value::Enum {
                enum_name: name, ..
            } => {
                let evaluated_arguments: Vec<Value> =
                    arguments.iter().map(|argument| self.evaluate(argument)).collect();
                let specialized = self.resolve_specialized_method(
                    &name,
                    method,
                    &object_value,
                    &evaluated_arguments,
                );
                let function = match specialized {
                    Some(Ok(function)) => function,
                    Some(Err(message)) => panic!("{}", message),
                    None => match self.type_definition_ids.get(&name) {
                        Some(type_id) => self
                            .methods_by_type_id
                            .get(&(type_id.clone(), method.to_string()))
                            .cloned(),
                        None => self
                            .methods
                            .get(&(name.clone(), method.to_string()))
                            .cloned(),
                    }
                    .unwrap_or_else(|| panic!("Unknown method '{}.{}'", name, method)),
                };
                // A method's first declared parameter is its receiver, regardless
                // of its name (`self`, `person`, `value`, etc.). Zero-parameter
                // trait methods use an implicit receiver and therefore receive no
                // runtime argument. Dispatch itself has already used object_value.
                let has_receiver_parameter = !function.parameters.is_empty();
                let mut values = Vec::with_capacity(
                    arguments.len() + usize::from(has_receiver_parameter),
                );
                if has_receiver_parameter {
                    values.push(object_value);
                }
                values.extend(evaluated_arguments);
                self.invoke_function(&format!("{}.{}", name, method), &function, values)
            }
            _ => panic!("Type has no method '{}'", method),
        }
    }

    fn evaluate_array_method(
        &mut self,
        object: &Expression,
        values: Vec<Value>,
        method: &str,
        arguments: &[Expression],
    ) -> Value {
        match method {
            "add" | "push" => {
                if arguments.len() != 1 {
                    panic!("{}() expects one argument", method);
                }
                let value = self.evaluate(&arguments[0]);
                match object {
                    Expression::Identifier { name, .. } => {
                        let array = self
                            .environment
                            .get_mut(name)
                            .unwrap_or_else(|| panic!("Unknown array '{}'", name));
                        if let Value::Array(items) = array {
                            items.push(value);
                            Value::None
                        } else {
                            panic!("{}() requires an array", method)
                        }
                    }
                    _ => panic!("{}() requires an array variable", method),
                }
            }
            "remove_last" | "pop" => {
                if !arguments.is_empty() {
                    panic!("{}() expects no arguments", method);
                }
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                        Some(Value::Array(items)) => items.pop().unwrap_or(Value::None),
                        _ => panic!("{}() requires an array variable", method),
                    },
                    _ => panic!("{}() requires an array variable", method),
                }
            }
            "access" => {
                if arguments.len() != 1 {
                    panic!("access() expects one index");
                }
                let Value::Number(i) = self.evaluate(&arguments[0]) else {
                    panic!("access() expects a numeric index");
                };
                if i < 0 {
                    panic!("array index out of bounds");
                }
                values
                    .get(i as usize)
                    .cloned()
                    .unwrap_or_else(|| panic!("array index out of bounds"))
            }
            "modify" => {
                if arguments.len() != 2 {
                    panic!("modify() expects index and value");
                }
                let Value::Number(i) = self.evaluate(&arguments[0]) else {
                    panic!("modify() expects a numeric index");
                };
                let value = self.evaluate(&arguments[1]);
                if i < 0 {
                    panic!("array index out of bounds");
                }
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                        Some(Value::Array(items)) => {
                            let slot = items
                                .get_mut(i as usize)
                                .unwrap_or_else(|| panic!("array index out of bounds"));
                            *slot = value;
                            Value::None
                        }
                        _ => panic!("modify() requires an array variable"),
                    },
                    _ => panic!("modify() requires an array variable"),
                }
            }
            "get_length" | "length" => {
                if !arguments.is_empty() {
                    panic!("{}() expects no arguments", method)
                };
                Value::Number(values.len() as i64)
            }
            "is_empty" => {
                if !arguments.is_empty() {
                    panic!("is_empty() expects no arguments")
                }
                Value::Boolean(values.is_empty())
            }
            "first" => {
                if !arguments.is_empty() {
                    panic!("first() expects no arguments")
                }
                Value::Option(values.first().cloned().map(Box::new))
            }
            "last" => {
                if !arguments.is_empty() {
                    panic!("last() expects no arguments")
                }
                Value::Option(values.last().cloned().map(Box::new))
            }
            "capacity" => {
                if !arguments.is_empty() {
                    panic!("capacity() expects no arguments")
                }
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get(name) {
                        Some(Value::Array(items)) => Value::Number(items.capacity() as i64),
                        _ => panic!("capacity() requires an array variable"),
                    },
                    _ => panic!("capacity() requires an array variable"),
                }
            }
            "truncate" => {
                if arguments.len() != 1 {
                    panic!("truncate() expects a length")
                }
                let Value::Number(n) = self.evaluate(&arguments[0]) else {
                    panic!("truncate() expects a number")
                };
                if n < 0 {
                    panic!("truncate() length cannot be negative")
                }
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                        Some(Value::Array(items)) => {
                            items.truncate(n as usize);
                            Value::None
                        }
                        _ => panic!("truncate() requires an array variable"),
                    },
                    _ => panic!("truncate() requires an array variable"),
                }
            }
            "dedup" => {
                if !arguments.is_empty() {
                    panic!("dedup() expects no arguments")
                }
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                        Some(Value::Array(items)) => {
                            items.dedup();
                            Value::None
                        }
                        _ => panic!("dedup() requires an array variable"),
                    },
                    _ => panic!("dedup() requires an array variable"),
                }
            }
            "extend" => {
                if arguments.len() != 1 {
                    panic!("extend() expects an array or iterator")
                }
                let other = match self.evaluate(&arguments[0]) {
                    Value::Array(v) | Value::Iterator(v) => v,
                    _ => panic!("extend() expects an array or iterator"),
                };
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                        Some(Value::Array(items)) => {
                            items.extend(other);
                            Value::None
                        }
                        _ => panic!("extend() requires an array variable"),
                    },
                    _ => panic!("extend() requires an array variable"),
                }
            }
            "clear" => {
                if !arguments.is_empty() {
                    panic!("clear() expects no arguments")
                };
                match object {
                    Expression::Identifier { name, .. } => {
                        if let Some(Value::Array(items)) = self.environment.get_mut(name) {
                            items.clear();
                            Value::None
                        } else {
                            panic!("clear() requires an array variable")
                        }
                    }
                    _ => panic!("clear() requires an array variable"),
                }
            }
            "insert_at_index" => {
                if arguments.len() != 2 {
                    panic!("insert_at_index() expects index and value")
                };
                let Value::Number(i) = self.evaluate(&arguments[0]) else {
                    panic!("index must be num")
                };
                let value = self.evaluate(&arguments[1]);
                if i < 0 {
                    panic!("index out of bounds")
                };
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                        Some(Value::Array(items)) => {
                            if i as usize > items.len() {
                                panic!("index out of bounds")
                            };
                            items.insert(i as usize, value);
                            Value::None
                        }
                        _ => panic!("insert_at_index() requires array"),
                    },
                    _ => panic!("insert_at_index() requires array"),
                }
            }
            "remove_at_index" => {
                if arguments.len() != 1 {
                    panic!("remove_at_index() expects index")
                };
                let Value::Number(i) = self.evaluate(&arguments[0]) else {
                    panic!("index must be num")
                };
                if i < 0 {
                    panic!("index out of bounds")
                };
                match object {
                    Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                        Some(Value::Array(items)) => items.remove(i as usize),
                        _ => panic!("remove_at_index() requires array"),
                    },
                    _ => panic!("remove_at_index() requires array"),
                }
            }
            "contains" => {
                if arguments.len() != 1 {
                    panic!("contains() expects one argument")
                };
                let v = self.evaluate(&arguments[0]);
                Value::Boolean(values.iter().any(|x| x == &v))
            }
            "sort" => {
                if !arguments.is_empty() {
                    panic!("sort() expects no arguments")
                };
                match object {
                    Expression::Identifier { name, .. } => {
                        if let Some(Value::Array(items)) = self.environment.get_mut(name) {
                            items.sort_by(|a, b| a.to_string().cmp(&b.to_string()));
                            Value::None
                        } else {
                            panic!("sort() requires array")
                        }
                    }
                    _ => panic!("sort() requires array"),
                }
            }
            "reverse" => {
                if !arguments.is_empty() {
                    panic!("reverse() expects no arguments")
                };
                match object {
                    Expression::Identifier { name, .. } => {
                        if let Some(Value::Array(items)) = self.environment.get_mut(name) {
                            items.reverse();
                            Value::None
                        } else {
                            panic!("reverse() requires array")
                        }
                    }
                    _ => panic!("reverse() requires array"),
                }
            }
            "slice" | "slice_from" | "slice_to" => {
                let (start, end) = self.evaluate_slice_bounds(method, values.len(), arguments);
                Value::Array(values[start..end].to_vec())
            }
            "concat" => {
                if arguments.len() != 1 {
                    panic!("concat() expects one array")
                }
                let mut joined = values;
                match self.evaluate(&arguments[0]) {
                    Value::Array(other) | Value::Iterator(other) => joined.extend(other),
                    _ => panic!("concat() expects an array"),
                }
                Value::Array(joined)
            }
            "index_of" => {
                if arguments.len() != 1 {
                    panic!("index_of() expects one value")
                }
                let needle = self.evaluate(&arguments[0]);
                Value::Option(
                    values
                        .iter()
                        .position(|item| values_equal(item, &needle))
                        .map(|index| Box::new(Value::Number(index as i64))),
                )
            }
            "join" => {
                if arguments.len() != 1 {
                    panic!("join() expects one separator string")
                }
                let Value::String(separator) = self.evaluate(&arguments[0]) else {
                    panic!("join() expects a string separator")
                };
                let parts: Vec<String> = values
                    .iter()
                    .map(|item| match item {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .collect();
                Value::String(parts.join(&separator))
            }
            "iterate" => Value::Iterator(values),
            "map" | "filter" | "enumerate" | "collect" | "find" | "any" | "all" | "fold"
            | "reduce" | "count" | "take" | "skip" | "zip" | "flatten" => {
                self.evaluate_iterator_method(values, method, arguments)
            }
            _ => panic!("Unknown array method '{}'", method),
        }
    }

    fn callback_name(arguments: &[Expression], index: usize) -> String {
        match arguments.get(index) {
            Some(Expression::Identifier { name, .. }) => name.clone(),
            _ => panic!("callback must be a function name"),
        }
    }

    fn evaluate_iterator_method(
        &mut self,
        values: Vec<Value>,
        method: &str,
        arguments: &[Expression],
    ) -> Value {
        match method {
            "map" => {
                if arguments.len() != 1 {
                    panic!("map() expects one callback")
                };
                let name = Self::callback_name(arguments, 0);
                let f = self
                    .functions
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| panic!("Unknown callback '{}'", name));
                Value::Iterator(
                    values
                        .into_iter()
                        .map(|v| self.invoke_function(&name, &f, vec![v]))
                        .collect(),
                )
            }
            "filter" => {
                if arguments.len() != 1 {
                    panic!("filter() expects one callback")
                };
                let name = Self::callback_name(arguments, 0);
                let f = self
                    .functions
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| panic!("Unknown callback '{}'", name));
                Value::Iterator(
                    values
                        .into_iter()
                        .filter(|v| {
                            matches!(
                                self.invoke_function(&name, &f, vec![v.clone()]),
                                Value::Boolean(true)
                            )
                        })
                        .collect(),
                )
            }
            "enumerate" => Value::Iterator(
                values
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| Value::Array(vec![Value::Number(i as i64), v]))
                    .collect(),
            ),
            "collect" => Value::Array(values),
            "find" => {
                if arguments.len() != 1 {
                    panic!("find() expects one callback")
                };
                let name = Self::callback_name(arguments, 0);
                let f = self
                    .functions
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| panic!("Unknown callback '{}'", name));
                Value::Option(
                    values
                        .into_iter()
                        .find(|v| {
                            matches!(
                                self.invoke_function(&name, &f, vec![v.clone()]),
                                Value::Boolean(true)
                            )
                        })
                        .map(Box::new),
                )
            }
            "any" | "all" => {
                if arguments.len() != 1 {
                    panic!("{}() expects one callback", method)
                };
                let name = Self::callback_name(arguments, 0);
                let f = self
                    .functions
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| panic!("Unknown callback '{}'", name));
                let mut iter = values.into_iter().map(|v| {
                    matches!(
                        self.invoke_function(&name, &f, vec![v]),
                        Value::Boolean(true)
                    )
                });
                Value::Boolean(if method == "any" {
                    iter.any(|x| x)
                } else {
                    iter.all(|x| x)
                })
            }
            "fold" => {
                if arguments.len() != 2 {
                    panic!("fold() expects initial value and callback")
                };
                let mut acc = self.evaluate(&arguments[0]);
                let name = Self::callback_name(arguments, 1);
                let f = self
                    .functions
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| panic!("Unknown callback '{}'", name));
                for v in values {
                    acc = self.invoke_function(&name, &f, vec![acc, v]);
                }
                acc
            }
            "reduce" => {
                if arguments.len() != 1 {
                    panic!("reduce() expects one callback")
                };
                let name = Self::callback_name(arguments, 0);
                let f = self
                    .functions
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| panic!("Unknown callback '{}'", name));
                let mut iter = values.into_iter();
                match iter.next() {
                    None => Value::Option(None),
                    Some(first) => {
                        let acc = iter.fold(first, |acc, v| {
                            self.invoke_function(&name, &f, vec![acc, v])
                        });
                        Value::Option(Some(Box::new(acc)))
                    }
                }
            }
            "count" => {
                if !arguments.is_empty() {
                    panic!("count() expects no arguments")
                }
                Value::Number(values.len() as i64)
            }
            "take" | "skip" => {
                if arguments.len() != 1 {
                    panic!("{}() expects a count", method)
                }
                let Value::Number(n) = self.evaluate(&arguments[0]) else {
                    panic!("{}() expects a numeric count", method)
                };
                let n = n.max(0) as usize;
                let result = if method == "take" {
                    values.into_iter().take(n).collect()
                } else {
                    values.into_iter().skip(n).collect()
                };
                Value::Iterator(result)
            }
            "zip" => {
                if arguments.len() != 1 {
                    panic!("zip() expects one array or iterator")
                }
                let other = match self.evaluate(&arguments[0]) {
                    Value::Array(v) | Value::Iterator(v) => v,
                    _ => panic!("zip() expects an array or iterator"),
                };
                Value::Iterator(
                    values
                        .into_iter()
                        .zip(other)
                        .map(|(a, b)| Value::Array(vec![a, b]))
                        .collect(),
                )
            }
            "flatten" => {
                if !arguments.is_empty() {
                    panic!("flatten() expects no arguments")
                }
                let mut result = Vec::new();
                for value in values {
                    match value {
                        Value::Array(items) | Value::Iterator(items) => result.extend(items),
                        other => result.push(other),
                    }
                }
                Value::Iterator(result)
            }
            _ => panic!("Unknown iterator method '{}'", method),
        }
    }

    /// `insert`, `get`, `remove`, `contains_key`, `length`, `count`, `is_empty` and `clear` on a map
    /// stored in variable `name`, without copying it. Returns `None` for any other method, which
    /// takes the general path.
    fn evaluate_hashmap_method_in_place(
        &mut self,
        name: &str,
        method: &str,
        arguments: &[Expression],
    ) -> Option<Value> {
        let expected = match method {
            "insert" => 2,
            "get" | "remove" | "contains_key" => 1,
            "get_length" | "length" | "count" | "is_empty" | "clear" => 0,
            _ => return None,
        };
        if arguments.len() != expected {
            panic!("{}() expects {} argument(s)", method, expected);
        }
        let evaluated: Vec<Value> = arguments.iter().map(|a| self.evaluate(a)).collect();
        let Some(Value::HashMap(map)) = self.environment.get_mut(name) else {
            return None;
        };
        Some(match method {
            "insert" => {
                let mut items = evaluated.into_iter();
                let key = items.next().expect("a key");
                let value = items.next().expect("a value");
                map.insert(key, value);
                Value::None
            }
            "get" => Value::Option(map.get(&evaluated[0]).map(|found| Box::new(found.clone()))),
            "remove" => Value::Option(map.remove(&evaluated[0]).map(Box::new)),
            "contains_key" => Value::Boolean(map.contains_key(&evaluated[0])),
            "clear" => {
                map.clear();
                Value::None
            }
            "is_empty" => Value::Boolean(map.is_empty()),
            _ => Value::Number(map.len() as i64),
        })
    }

    fn evaluate_hashmap_method(
        &mut self,
        object: &Expression,
        mut entries: crate::value::ValueMap,
        method: &str,
        arguments: &[Expression],
    ) -> Value {
        match method {
            "insert" => {
                if arguments.len() != 2 {
                    panic!("insert() expects key and value")
                };
                let k = self.evaluate(&arguments[0]);
                let v = self.evaluate(&arguments[1]);
                entries.insert(k, v);
                self.replace_hashmap(object, entries);
                Value::None
            }
            "get" => {
                if arguments.len() != 1 {
                    panic!("get() expects key")
                };
                let k = self.evaluate(&arguments[0]);
                Value::Option(entries.get(&k).map(|v| Box::new(v.clone())))
            }
            "remove" => {
                if arguments.len() != 1 {
                    panic!("remove() expects key")
                };
                let k = self.evaluate(&arguments[0]);
                let out = entries.remove(&k);
                self.replace_hashmap(object, entries);
                out.map_or(Value::Option(None), |v| Value::Option(Some(Box::new(v))))
            }
            "contains_key" => {
                if arguments.len() != 1 {
                    panic!("contains_key() expects key")
                };
                let k = self.evaluate(&arguments[0]);
                Value::Boolean(entries.contains_key(&k))
            }
            "get_length" | "length" => Value::Number(entries.len() as i64),
            "count" => {
                if !arguments.is_empty() {
                    panic!("count() expects no arguments")
                };
                Value::Number(entries.len() as i64)
            }
            "is_empty" => {
                if !arguments.is_empty() {
                    panic!("is_empty() expects no arguments")
                };
                Value::Boolean(entries.is_empty())
            }
            "clear" => {
                self.replace_hashmap(object, crate::value::ValueMap::new());
                Value::None
            }
            "keys" => Value::Array(entries.into_iter().map(|(k, _)| k).collect()),
            "values" => Value::Array(entries.into_iter().map(|(_, v)| v).collect()),
            "iterate" => Value::Iterator(
                entries
                    .into_iter()
                    .map(|(k, v)| Value::Tuple(vec![k, v]))
                    .collect(),
            ),
            _ => panic!("Unknown hash map method '{}'", method),
        }
    }

    fn replace_hashmap(&mut self, object: &Expression, entries: crate::value::ValueMap) {
        match object {
            Expression::Identifier { name, .. } => match self.environment.get_mut(name) {
                Some(slot) => *slot = Value::HashMap(entries),
                None => panic!("Unknown hash map variable '{}'", name),
            },
            _ => panic!("hash map mutation requires a variable"),
        }
    }

    fn evaluate_string_method(
        &mut self,
        text: String,
        method: &str,
        arguments: &[Expression],
    ) -> Value {
        match method {
            "create" => Value::String(text),
            "concatenate" => {
                if arguments.len() != 1 {
                    panic!("concatenate() expects one argument")
                };
                let v = self.evaluate(&arguments[0]);
                let Value::String(v) = v else {
                    panic!("concatenate() expects string")
                };
                Value::String(text + &v)
            }
            "substring" => {
                if arguments.len() != 2 {
                    panic!("substring() expects start and end")
                };
                let Value::Number(a) = self.evaluate(&arguments[0]) else {
                    panic!("start must be num")
                };
                let Value::Number(b) = self.evaluate(&arguments[1]) else {
                    panic!("end must be num")
                };
                if a < 0 || b < a {
                    panic!("invalid substring range")
                };
                Value::String(
                    text.chars()
                        .skip(a as usize)
                        .take((b - a) as usize)
                        .collect(),
                )
            }
            "find" => {
                if arguments.len() != 1 {
                    panic!("find() expects one string")
                };
                let Value::String(q) = self.evaluate(&arguments[0]) else {
                    panic!("find() expects string")
                };
                Value::Option(text.find(&q).map(|i| Box::new(Value::Number(i as i64))))
            }
            "replace" => {
                if arguments.len() != 2 {
                    panic!("replace() expects two strings")
                };
                let Value::String(a) = self.evaluate(&arguments[0]) else {
                    panic!("replace() expects strings")
                };
                let Value::String(b) = self.evaluate(&arguments[1]) else {
                    panic!("replace() expects strings")
                };
                Value::String(text.replace(&a, &b))
            }
            "split" => {
                if arguments.len() != 1 {
                    panic!("split() expects separator")
                };
                let Value::String(sep) = self.evaluate(&arguments[0]) else {
                    panic!("split() expects string")
                };
                Value::Array(
                    text.split(&sep)
                        .map(|s| Value::String(s.to_string()))
                        .collect(),
                )
            }
            "trim" => Value::String(text.trim().to_string()),
            "to_uppercase" => Value::String(text.to_uppercase()),
            "to_lowercase" => Value::String(text.to_lowercase()),
            "starts_with" => {
                let Value::String(q) = self.evaluate(&arguments[0]) else {
                    panic!("starts_with() expects string")
                };
                Value::Boolean(text.starts_with(&q))
            }
            "ends_with" => {
                let Value::String(q) = self.evaluate(&arguments[0]) else {
                    panic!("ends_with() expects string")
                };
                Value::Boolean(text.ends_with(&q))
            }
            "contains" => {
                let Value::String(q) = self.evaluate(&arguments[0]) else {
                    panic!("contains() expects string")
                };
                Value::Boolean(text.contains(&q))
            }
            "length" | "get_length" => Value::Number(text.chars().count() as i64),
            "is_empty" => Value::Boolean(text.is_empty()),
            "chars" => Value::Array(
                text.chars()
                    .map(|character| Value::String(character.to_string()))
                    .collect(),
            ),
            "repeat" => {
                if arguments.len() != 1 {
                    panic!("repeat() expects one count")
                }
                match self.evaluate(&arguments[0]) {
                    Value::Number(count) if count >= 0 => Value::String(text.repeat(count as usize)),
                    Value::Number(count) => panic!("repeat() count must not be negative (got {})", count),
                    other => panic!("repeat() expects a numeric count, got {}", other),
                }
            }
            "slice" | "slice_from" | "slice_to" => {
                let characters: Vec<char> = text.chars().collect();
                let (start, end) = self.evaluate_slice_bounds(method, characters.len(), arguments);
                Value::String(characters[start..end].iter().collect())
            }
            "iterate" => {
                Value::Iterator(text.chars().map(|c| Value::String(c.to_string())).collect())
            }
            _ => panic!("Unknown string method '{}'", method),
        }
    }

    // =========================================================================
    // Return type checking
    // =========================================================================

    fn check_return_type(
        &self,
        function_name: &str,
        return_type: &Option<String>,
        value: &Value,
        generic_parameters: &[String],
    ) {
        let Some(expected) = return_type else {
            return;
        };

        // Generic return types are compile-time information. This covers nested
        // uses such as `U[]`, `(num, U)` and `Option<U>`, not just bare `U`.
        if Self::annotation_mentions_generic_parameter(expected, generic_parameters) {
            return;
        }

        // Use the same compatibility rules for returns as for arguments and
        // assignments. This also handles arrays such as `num[]`, including
        // validation of each element, as well as structs, enums, and options.
        let valid = self.value_matches_type(value, expected);

        if !valid {
            panic!(
                "Function '{}' return type error: expected {}, got {:?}",
                function_name, expected, value
            );
        }
    }

    // =========================================================================
    // Binary operations
    // =========================================================================

    fn evaluate_binary(&mut self, left: Value, operator: &Operator, right: Value) -> Value {
        let method_name = match operator {
            Operator::Plus => Some("add"),
            Operator::Minus => Some("sub"),
            Operator::Multiply => Some("mul"),
            Operator::Divide => Some("div"),
            Operator::Equal => Some("eq"),
            Operator::NotEqual => Some("ne"),
            Operator::Less => Some("lt"),
            Operator::LessEqual => Some("le"),
            Operator::Greater => Some("gt"),
            Operator::GreaterEqual => Some("ge"),
            Operator::And | Operator::Or => None,
        };
        if let (
            Value::Struct { name, .. }
            | Value::Enum {
                enum_name: name, ..
            },
            Some(method),
        ) = (&left, method_name)
        {
            let type_name = name.clone();
            let type_id = self.type_definition_ids.get(&type_name);
            let by_identity = |name: &str| match type_id {
                Some(id) => self
                    .methods_by_type_id
                    .get(&(id.clone(), name.to_string()))
                    .cloned(),
                None => self
                    .methods
                    .get(&(type_name.clone(), name.to_string()))
                    .cloned(),
            };
            let selected = by_identity(method).map(|f| (method, f)).or_else(|| {
                if matches!(operator, Operator::NotEqual) {
                    by_identity("eq").map(|f| ("eq", f))
                } else {
                    None
                }
            });
            if let Some((selected_method, function)) = selected {
                let result = self.invoke_function(
                    &format!("{}.{}", type_name, selected_method),
                    &function,
                    vec![left, right],
                );
                if matches!(operator, Operator::NotEqual) && selected_method == "eq" {
                    return match result {
                        Value::Boolean(value) => Value::Boolean(!value),
                        other => panic!("PartialEq::eq must return bool, got {}", other),
                    };
                }
                return result;
            }
        }
        match (left, right) {
            // -----------------------------------------------------------------
            // Numbers
            // -----------------------------------------------------------------
            (Value::Number(a), Value::Number(b)) => match operator {
                Operator::Plus => match a.checked_add(b) {
                    Some(sum) => Value::Number(sum),
                    None => wide_binary(WideInt::from_i64(a), operator, WideInt::from_i64(b)),
                },

                Operator::Minus => match a.checked_sub(b) {
                    Some(difference) => Value::Number(difference),
                    None => wide_binary(WideInt::from_i64(a), operator, WideInt::from_i64(b)),
                },

                Operator::Multiply => match a.checked_mul(b) {
                    Some(product) => Value::Number(product),
                    None => wide_binary(WideInt::from_i64(a), operator, WideInt::from_i64(b)),
                },

                Operator::Divide => {
                    if b == 0 {
                        panic!("Division by zero");
                    }

                    match a.checked_div(b) {
                        Some(quotient) => Value::Number(quotient),
                        None => wide_binary(WideInt::from_i64(a), operator, WideInt::from_i64(b)),
                    }
                }

                Operator::Equal => Value::Boolean(a == b),

                Operator::NotEqual => Value::Boolean(a != b),

                Operator::Greater => Value::Boolean(a > b),

                Operator::Less => Value::Boolean(a < b),

                Operator::GreaterEqual => Value::Boolean(a >= b),

                Operator::LessEqual => Value::Boolean(a <= b),

                Operator::And | Operator::Or => {
                    panic!("Logical operators require boolean operands");
                }
            },

            // -----------------------------------------------------------------
            // Wide integers (at least one operand is outside the i64 range)
            // -----------------------------------------------------------------
            (
                left @ (Value::Number(_) | Value::Wide(_)),
                right @ (Value::Number(_) | Value::Wide(_)),
            ) => {
                let a = left.as_wide().expect("integer operand");
                let b = right.as_wide().expect("integer operand");
                wide_binary(a, operator, b)
            }

            // -----------------------------------------------------------------
            // Floats
            // -----------------------------------------------------------------
            (Value::Float(a), Value::Float(b)) => match operator {
                Operator::Plus => Value::Float(a + b),

                Operator::Minus => Value::Float(a - b),

                Operator::Multiply => Value::Float(a * b),

                Operator::Divide => {
                    if b == 0.0 {
                        panic!("Division by zero");
                    }

                    Value::Float(a / b)
                }

                Operator::Equal => Value::Boolean(a == b),

                Operator::NotEqual => Value::Boolean(a != b),

                Operator::Greater => Value::Boolean(a > b),

                Operator::Less => Value::Boolean(a < b),

                Operator::GreaterEqual => Value::Boolean(a >= b),

                Operator::LessEqual => Value::Boolean(a <= b),

                Operator::And | Operator::Or => {
                    panic!("Logical operators require boolean operands");
                }
            },

            // -----------------------------------------------------------------
            // Booleans
            // -----------------------------------------------------------------
            (Value::Boolean(a), Value::Boolean(b)) => match operator {
                Operator::And => Value::Boolean(a && b),

                Operator::Or => Value::Boolean(a || b),

                Operator::Equal => Value::Boolean(a == b),

                Operator::NotEqual => Value::Boolean(a != b),

                _ => {
                    panic!("Invalid boolean operation");
                }
            },

            // -----------------------------------------------------------------
            // Strings
            // -----------------------------------------------------------------
            (Value::String(a), Value::String(b)) => match operator {
                Operator::Plus => Value::String(format!("{}{}", a, b)),

                Operator::Equal => Value::Boolean(a == b),

                Operator::NotEqual => Value::Boolean(a != b),

                _ => {
                    panic!("Invalid string operation");
                }
            },

            // -----------------------------------------------------------------
            // Everything else
            // -----------------------------------------------------------------
            _ => {
                panic!("Invalid operation between incompatible values");
            }
        }
    }
}

static RNG_STATE: AtomicU64 = AtomicU64::new(0x9E3779B97F4A7C15);
fn next_random_u64() -> u64 {
    let mut x = RNG_STATE.load(Ordering::Relaxed);
    if x == 0 {
        x = 1;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    RNG_STATE.store(x, Ordering::Relaxed);
    x
}
fn random_float() -> f64 {
    (next_random_u64() as f64) / (u64::MAX as f64)
}
fn random_int(a: i64, b: i64) -> i64 {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    if lo == hi {
        return lo;
    }
    lo + (next_random_u64() % ((hi - lo + 1) as u64)) as i64
}
fn format_utc_date(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 {
        z / 146097
    } else {
        (z - 146096) / 146097
    };
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}
fn serialize_value(v: &Value) -> String {
    match v {
        Value::Tuple(items) => {
            format!(
                "({})",
                items
                    .iter()
                    .map(serialize_value)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Value::Number(n) => n.to_string(),

        Value::Wide(n) => n.to_string(),

        Value::Float(x) => x.to_string(),

        Value::Boolean(b) => b.to_string(),

        Value::String(s) => {
            format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
        }

        Value::Array(a) => {
            format!(
                "[{}]",
                a.iter().map(serialize_value).collect::<Vec<_>>().join(", ")
            )
        }

        Value::HashMap(h) => {
            format!(
                "{{{}}}",
                h.iter()
                    .map(|(k, v)| { format!("{}:{}", serialize_value(k), serialize_value(v)) })
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }

        Value::Struct { name, fields, .. } => {
            format!(
                "{{\"__type\":\"{}\",{}}}",
                name,
                fields
                    .iter()
                    .map(|(k, v)| { format!("\"{}\":{}", k, serialize_value(v)) })
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }

        Value::Enum {
            enum_name,
            variant,
            values,
            ..
        } => {
            format!(
                "{{\"__enum\":\"{}\",\"variant\":\"{}\",\"values\":[{}]}}",
                enum_name,
                variant,
                values
                    .iter()
                    .map(serialize_value)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }

        Value::Option(Some(x)) => {
            format!("{{\"Some\":{}}}", serialize_value(x))
        }

        Value::Option(None) => "null".into(),

        Value::Task(x) => serialize_value(x),

        Value::File(_)
        | Value::TcpStream(_)
        | Value::Iterator(_)
        | Value::Function(_)
        | Value::Builtin(_)
        | Value::None => v.to_string(),
    }
}
fn parse_serialized(s: &str) -> Option<Value> {
    let s = s.trim();
    if s == "null" {
        return Some(Value::Option(None));
    }
    if s == "true" {
        return Some(Value::Boolean(true));
    }
    if s == "false" {
        return Some(Value::Boolean(false));
    }
    if let Ok(n) = s.parse::<i64>() {
        return Some(Value::Number(n));
    }
    if let Some(wide) = WideInt::parse(s) {
        return Some(Value::from_wide(wide));
    }
    if let Ok(f) = s.parse::<f64>() {
        if s.contains('.') {
            return Some(Value::Float(f));
        }
    }
    if s.starts_with('"') && s.ends_with('"') {
        return Some(Value::String(
            s[1..s.len() - 1]
                .replace("\\\"", "\"")
                .replace("\\\\", "\\"),
        ));
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        if inner.trim().is_empty() {
            return Some(Value::Array(Vec::new()));
        }
        let parts = split_serialized(inner);
        let mut vals = Vec::new();
        for p in parts {
            vals.push(parse_serialized(&p)?);
        }
        return Some(Value::Array(vals));
    }
    None
}
fn split_serialized(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0;
    let mut quoted = false;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if quoted {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                quoted = false;
            }
        } else {
            match c {
                '"' => quoted = true,
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(s[start..i].trim().to_string());
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    out.push(s[start..].trim().to_string());
    out
}
fn hex_decode(s: &str) -> String {
    let bytes: Vec<u8> = (0..s.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < data.len() {
        let a = data[i];
        let b = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let c = if i + 2 < data.len() { data[i + 2] } else { 0 };
        out.push(B64[(a >> 2) as usize] as char);
        out.push(B64[((a & 3) << 4 | b >> 4) as usize] as char);
        out.push(if i + 1 < data.len() {
            B64[((b & 15) << 2 | c >> 6) as usize] as char
        } else {
            '='
        });
        out.push(if i + 2 < data.len() {
            B64[(c & 63) as usize] as char
        } else {
            '='
        });
        i += 3;
    }
    out
}
fn base64_decode(s: &str) -> String {
    let mut vals = Vec::new();
    for ch in s.bytes() {
        if ch == b'=' {
            break;
        }
        if let Some(i) = B64.iter().position(|&x| x == ch) {
            vals.push(i as u8);
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < vals.len() {
        let a = vals[i];
        let b = vals[i + 1];
        out.push((a << 2) | (b >> 4));
        if i + 2 < vals.len() {
            let c = vals[i + 2];
            out.push((b << 4) | (c >> 2));
            if i + 3 < vals.len() {
                let d = vals[i + 3];
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Structural equality used by derived `PartialEq` for values that can occur in a struct.
fn values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::Wide(a), Value::Wide(b)) => a == b,
        (Value::Float(a), Value::Float(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Boolean(a), Value::Boolean(b)) => a == b,
        (Value::None, Value::None) => true,
        (Value::Tuple(a), Value::Tuple(b)) | (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| values_equal(x, y))
        }
        (
            Value::Struct {
                name: an,
                type_arguments: at,
                fields: af,
            },
            Value::Struct {
                name: bn,
                type_arguments: bt,
                fields: bf,
            },
        ) => {
            an == bn
                && at == bt
                && af.len() == bf.len()
                && af
                    .iter()
                    .all(|(key, value)| bf.get(key).is_some_and(|other| values_equal(value, other)))
        }
        (
            Value::Enum {
                enum_name: an,
                variant: av,
                type_arguments: at,
                values: ax,
            },
            Value::Enum {
                enum_name: bn,
                variant: bv,
                type_arguments: bt,
                values: bx,
            },
        ) => {
            an == bn
                && av == bv
                && at == bt
                && ax.len() == bx.len()
                && ax.iter().zip(bx).all(|(x, y)| values_equal(x, y))
        }
        (Value::Option(a), Value::Option(b)) => match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => values_equal(a, b),
            _ => false,
        },
        _ => false,
    }
}

/// True when `value` is an integer that fits the fixed-width integer type `name`.
fn fixed_integer_accepts(name: &str, value: &Value) -> bool {
    match (IntKind::from_name(name), value.as_wide()) {
        (Some(kind), Some(wide)) => kind.contains(wide),
        _ => false,
    }
}

/// Exact integer arithmetic and comparison over the full `i128::MIN ..= u128::MAX`
/// range. Used whenever an `i64` operation overflows or an operand is `Value::Wide`.
fn wide_binary(a: WideInt, operator: &Operator, b: WideInt) -> Value {
    match operator {
        Operator::Plus => Value::from_wide(
            a.checked_add(b)
                .unwrap_or_else(|| panic!("Integer overflow in addition: {} + {}", a, b)),
        ),
        Operator::Minus => Value::from_wide(
            a.checked_sub(b)
                .unwrap_or_else(|| panic!("Integer overflow in subtraction: {} - {}", a, b)),
        ),
        Operator::Multiply => Value::from_wide(
            a.checked_mul(b)
                .unwrap_or_else(|| panic!("Integer overflow in multiplication: {} * {}", a, b)),
        ),
        Operator::Divide => {
            if b.is_zero() {
                panic!("Division by zero");
            }
            Value::from_wide(
                a.checked_div(b)
                    .unwrap_or_else(|| panic!("Integer overflow in division: {} / {}", a, b)),
            )
        }
        Operator::Equal => Value::Boolean(a == b),
        Operator::NotEqual => Value::Boolean(a != b),
        Operator::Greater => Value::Boolean(a > b),
        Operator::Less => Value::Boolean(a < b),
        Operator::GreaterEqual => Value::Boolean(a >= b),
        Operator::LessEqual => Value::Boolean(a <= b),
        Operator::And | Operator::Or => panic!("Logical operators require boolean operands"),
    }
}

#[cfg(test)]
mod call_depth_tests {
    use super::*;

    fn run_source(source: &str) -> Vec<String> {
        let program = crate::compile_source(source).expect("program should compile");
        run_with_large_stack(|| {
            let mut interpreter = Interpreter::new();
            interpreter.execute(&program);
            interpreter.output().to_vec()
        })
    }

    const DEPTH: &str = "fn depth(n: num) -> num:\n    if n == 0:\n        return 0\n    return 1 + depth(n - 1)\n\nmain:\n    print(depth(5000))\n";

    #[test]
    fn deep_recursion_within_the_limit_succeeds() {
        assert_eq!(run_source(DEPTH), vec!["5000"]);
    }

    #[test]
    #[should_panic(expected = "Maximum call depth")]
    fn unbounded_recursion_stops_with_a_clear_error() {
        run_source("fn forever(n: num) -> num:\n    return forever(n + 1)\n\nmain:\n    print(forever(0))\n");
    }

    #[test]
    fn sequential_calls_do_not_accumulate_depth() {
        // More calls in total than the limit allows, but never nested.
        let source = "fn inc(n: num) -> num:\n    return n + 1\n\nmain:\n    total = 0\n    while total < 25000:\n        total = inc(total)\n    print(total)\n";
        assert!(25_000 > MAX_CALL_DEPTH);
        assert_eq!(run_source(source), vec!["25000"]);
    }

    #[test]
    #[should_panic(expected = "Maximum call depth (3)")]
    fn the_limit_is_configurable_per_interpreter() {
        let program = crate::compile_source(DEPTH).expect("program should compile");
        let mut interpreter = Interpreter::new();
        interpreter.set_max_call_depth(3);
        interpreter.execute(&program);
    }

    #[test]
    fn runtime_collection_types_merge_nested_unknowns_across_all_elements() {
        let interpreter = Interpreter::new();
        let array = Value::Array(vec![
            Value::Option(None),
            Value::Option(Some(Box::new(Value::String("known".to_string())))),
        ]);
        assert_eq!(
            interpreter.runtime_type_of_value(&array),
            Type::Array(Box::new(Type::Option(Box::new(Type::String))))
        );

        let map = Value::HashMap(vec![
            (Value::String("first".to_string()), Value::Option(None)),
            (Value::String("second".to_string()), Value::Option(Some(Box::new(Value::Number(9))))),
        ].into());
        assert_eq!(
            interpreter.runtime_type_of_value(&map),
            Type::HashMap(
                Box::new(Type::String),
                Box::new(Type::Option(Box::new(Type::Num))),
            )
        );

        let iterator = Value::Iterator(vec![
            Value::Option(None),
            Value::Option(Some(Box::new(Value::Boolean(true)))),
        ]);
        assert_eq!(
            interpreter.runtime_type_of_value(&iterator),
            Type::Iterator(Box::new(Type::Option(Box::new(Type::Bool))))
        );
    }

    #[test]
    fn conflicting_runtime_collection_observations_do_not_claim_a_concrete_type() {
        let interpreter = Interpreter::new();
        let array = Value::Array(vec![Value::Number(1), Value::String("two".to_string())]);
        assert_eq!(
            interpreter.runtime_type_of_value(&array),
            Type::Array(Box::new(Type::Unknown))
        );
    }

    #[test]
    fn runtime_values_preserve_applied_generic_type_arguments() {
        let interpreter = Interpreter::new();
        let value = Value::Struct {
            name: "Container".to_string(),
            type_arguments: vec![Type::Option(Box::new(Type::Num))],
            fields: HashMap::new(),
        };
        assert_eq!(
            interpreter.runtime_type_of_value(&value),
            Type::Applied(
                Box::new(Type::Struct("Container".to_string())),
                vec![Type::Option(Box::new(Type::Num))],
            )
        );

        let enum_value = Value::Enum {
            enum_name: "Maybe".to_string(),
            variant: "Just".to_string(),
            type_arguments: vec![Type::Option(Box::new(Type::String))],
            values: vec![Value::Option(Some(Box::new(Value::String("x".to_string()))))],
        };
        assert_eq!(
            interpreter.runtime_type_of_value(&enum_value),
            Type::Applied(
                Box::new(Type::Enum("Maybe".to_string())),
                vec![Type::Option(Box::new(Type::String))],
            )
        );

        let inferred = interpreter.infer_runtime_type_arguments(
            &["T".to_string()],
            &[Type::Generic("T".to_string())],
            &[Value::Option(Some(Box::new(Value::Number(7))))],
        );
        assert_eq!(inferred, vec![Type::Option(Box::new(Type::Num))]);
    }

    #[test]
    fn runtime_generic_inference_refines_unknown_nested_arguments() {
        let interpreter = Interpreter::new();
        let inferred = interpreter.infer_runtime_type_arguments(
            &["T".to_string()],
            &[
                Type::Option(Box::new(Type::Generic("T".to_string()))),
                Type::Option(Box::new(Type::Generic("T".to_string()))),
            ],
            &[
                Value::Option(None),
                Value::Option(Some(Box::new(Value::String("known".to_string())))),
            ],
        );
        assert_eq!(inferred, vec![Type::String]);
    }

    #[test]
    fn run_with_large_stack_returns_the_result() {
        assert_eq!(run_with_large_stack(|| 6 * 7), 42);
    }

    #[test]
    #[should_panic(expected = "boom")]
    fn run_with_large_stack_propagates_panics_unchanged() {
        run_with_large_stack(|| -> () { panic!("boom") });
    }
}


#[cfg(test)]
mod runtime_dispatch_pattern_parity_tests {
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
    fn runtime_impl_pattern_matching_covers_dispatch_conformance_matrix() {
        for (label, pattern, actual, expected) in cases() {
            let mut substitutions = HashMap::new();
            let matched = Interpreter::unify_runtime_generic_pattern(
                &pattern,
                &actual,
                &mut substitutions,
            );
            assert_eq!(matched, expected, "runtime matcher: {label}");
        }
    }
}
