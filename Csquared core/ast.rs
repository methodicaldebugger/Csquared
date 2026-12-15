// contents of ast.rs

/*
AST — represents the program as a tree
AST stands for Abstract Syntax Tree.

It is a data structure, not necessarily a separate processing stage.
The parser usually constructs it.
It understands operator precendece, multiplication has precedence over addition.
Real ASTs often also contain source locations, which help produce useful error messages.
*/

use crate::span::Span;
use crate::type_expr::TypeExpr;

#[derive(Debug, Clone)]
pub struct Program {
    pub statements: Vec<Statement>,
    pub span: Span,
    /// Project module metadata retained alongside the compatibility flattened AST.
    /// Ranges refer to `statements[start..end]`; standalone source has no module entries.
    pub modules: Vec<ModuleInfo>,
}

/// A source type annotation stored as a structured syntax tree.
///
/// `spelling` is only a cached canonical display form for legacy boundaries (HIR,
/// interpreter diagnostics and foreign adapters). Parsing and semantic type resolution
/// use `expression`; it is never reparsed to recover the AST type structure.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeAnnotation {
    pub(crate) expression: TypeExpr,
    spelling: String,
}

impl TypeAnnotation {
    pub fn new(expression: TypeExpr) -> Self {
        let spelling = expression.to_string();
        Self { expression, spelling }
    }

    pub fn parse(source: &str) -> Result<Self, crate::type_expr::TypeParseError> {
        TypeExpr::parse(source).map(Self::new)
    }

    pub fn expression(&self) -> &TypeExpr { &self.expression }

    /// Return the outer nominal constructor for an impl target such as
    /// `Container<Option<T>>`. Non-nominal targets are rejected by semantic checking.
    pub fn nominal_name(&self) -> Option<&str> {
        match &self.expression {
            TypeExpr::Named { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &str { &self.spelling }

    /// Rewrite complete type-name tokens recursively, preserving all type structure.
    pub fn rewrite_names(&mut self, names: &std::collections::HashMap<String, String>) {
        fn rewrite(expr: &mut TypeExpr, names: &std::collections::HashMap<String, String>) {
            match expr {
                TypeExpr::Named { name, args } => {
                    if let Some(replacement) = names.get(name) { *name = replacement.clone(); }
                    for arg in args { rewrite(arg, names); }
                }
                TypeExpr::Array(inner) | TypeExpr::Reference { inner, .. } => rewrite(inner, names),
                TypeExpr::Tuple(items) => for item in items { rewrite(item, names); },
                TypeExpr::Function { params, ret } => {
                    for param in params { rewrite(param, names); }
                    rewrite(ret, names);
                }
                TypeExpr::OpaquePointer => {}
            }
        }
        rewrite(&mut self.expression, names);
        self.spelling = self.expression.to_string();
    }
}

impl std::ops::Deref for TypeAnnotation {
    type Target = str;
    fn deref(&self) -> &Self::Target { self.as_str() }
}
impl std::fmt::Display for TypeAnnotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) }
}
impl PartialEq<str> for TypeAnnotation {
    fn eq(&self, other: &str) -> bool { self.as_str() == other }
}
impl PartialEq<&str> for TypeAnnotation {
    fn eq(&self, other: &&str) -> bool { self.as_str() == *other }
}
impl From<&str> for TypeAnnotation {
    fn from(value: &str) -> Self {
        Self::parse(value).unwrap_or_else(|_| Self::new(TypeExpr::named(value)))
    }
}
impl From<String> for TypeAnnotation {
    fn from(value: String) -> Self { Self::from(value.as_str()) }
}

#[derive(Debug, Clone)]
pub struct ModuleImportInfo {
    pub path: String,
    pub alias: Option<String>,
    /// Empty means the whole module is imported; otherwise these are selective imports.
    pub selected: Vec<String>,
    pub re_exported: bool,
}

#[derive(Debug, Clone)]
pub struct ModuleInfo {
    pub name: String,
    pub path: String,
    pub statement_start: usize,
    pub statement_end: usize,
    pub imports: Vec<ModuleImportInfo>,
    pub public_symbols: Vec<String>,
    pub private_symbols: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub name: String,
    pub name_span: Span,
    pub type_name: Option<TypeAnnotation>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct VariableDeclaration {
    pub name: String,
    pub name_span: Span,
    pub declared_type: Option<TypeAnnotation>,
    pub value: Option<Expression>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StructField {
    pub name: String,
    pub name_span: Span,
    pub type_name: TypeAnnotation,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: String,
    pub name_span: Span,
    pub fields: Vec<TypeAnnotation>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TraitMethod {
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeAnnotation>,
    /// Body of a default method; `None` for a required method. Default bodies are copied into
    /// each implementing `impl` block by `trait_defaults::expand_trait_defaults`.
    pub default_body: Option<Vec<Statement>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expression>,
    pub body: Vec<Statement>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum PatternKind {
    Wildcard,
    Identifier(String),
    Number(i64),
    Float(f64),
    String(String),
    Boolean(bool),
    Variant {
        name: String,
        bindings: Vec<Pattern>,
    },
    Tuple(Vec<Pattern>),
    Struct {
        name: String,
        fields: Vec<(String, Pattern)>,
        has_rest: bool,
    },
    At {
        name: String,
        pattern: Box<Pattern>,
    },
    Or(Vec<Pattern>),
    Range {
        start: i64,
        end: i64,
        inclusive: bool,
    },
}

/// How a module-level declaration is stored.
///
/// * `Const`: compile-time constant, immutable.
/// * `Static`: module-level storage, initialised once, immutable afterwards.
/// * `StaticMut`: module-level storage that may be assigned after initialisation. Other
///   modules reach it only through the qualified module path (`config.request_count`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageClass {
    Const,
    Static,
    StaticMut,
}

impl StorageClass {
    pub fn is_mutable(self) -> bool {
        matches!(self, StorageClass::StaticMut)
    }

    /// The source spelling, used in diagnostics.
    pub fn keyword(self) -> &'static str {
        match self {
            StorageClass::Const => "const",
            StorageClass::Static => "static",
            StorageClass::StaticMut => "static mut",
        }
    }
}

/// The kind of a generic parameter. Only type parameters exist today; the enum leaves room for
/// const generics without another change to the declaration shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenericParameterKind {
    Type,
}

/// Where a generic parameter in a declaration's list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenericParameterOrigin {
    /// Written between `<` and `>` on the declaration that owns it.
    Declared,
    /// Introduced by the enclosing `impl` and appended to a method's list by the parser. Method
    /// lists therefore mix a method's own parameters with the impl's; this tells them apart.
    ImplInherited,
    /// Inferred from bare names in an impl target (`impl Boxed<Item>`) without an explicit
    /// `impl<Item>` parameter list.
    ImplTargetInferred,
}

/// Structured metadata for one generic parameter of a function, struct, enum or impl.
///
/// The declaration's `generic_parameters: Vec<String>` remains the authoritative ordered list of
/// names; `generic_parameter_metadata` enriches it with kind, origin, source span and bounds.
/// Consumers that need metadata for a declaration that was synthesised or rewritten (and so may
/// carry a stale or empty metadata list) should call `GenericParameter::from_names`, which
/// re-derives a complete list from the names.
/// A trait bound on a generic parameter: the `Printable` in `T: Printable` or `where T: Printable`.
/// Bounds are parsed into metadata, resolved through the module graph, and enforced at resolved
/// call sites (C1.2b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericBound {
    pub trait_name: String,
    /// Type arguments supplied to a generic trait bound, e.g. `Iterator<Item>`.
    /// Kept as syntax-level type expressions until generic trait declarations are resolved.
    pub arguments: Vec<crate::type_expr::TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericParameter {
    pub name: String,
    /// Position in the owning declaration's `generic_parameters` list.
    pub index: usize,
    pub kind: GenericParameterKind,
    pub origin: GenericParameterOrigin,
    /// Source span of the parameter name, or of the owning declaration when synthesised.
    pub span: Span,
    /// Trait bounds from `<T: A + B>` and `where T: C`, in source order without duplicates.
    pub bounds: Vec<GenericBound>,
}

impl GenericParameter {
    pub fn type_parameter(
        name: impl Into<String>,
        index: usize,
        origin: GenericParameterOrigin,
        span: Span,
    ) -> Self {
        GenericParameter {
            name: name.into(),
            index,
            kind: GenericParameterKind::Type,
            origin,
            span,
            bounds: Vec::new(),
        }
    }

    /// Adds a bound unless the same trait is already bound.
    pub fn add_bound(&mut self, bound: GenericBound) {
        if !self.bounds.iter().any(|existing| existing.trait_name == bound.trait_name && existing.arguments == bound.arguments) {
            self.bounds.push(bound);
        }
    }

    /// Builds a complete, name-consistent metadata list. A parameter present in `recorded` (matched
    /// by name) keeps its recorded origin and span and takes its position from `names`; any other
    /// name becomes a `Declared` type parameter at `fallback_span`. The result always has exactly
    /// one entry per name, in order, so it can never disagree with `names`.
    pub fn from_names(
        names: &[String],
        recorded: &[GenericParameter],
        fallback_span: Span,
    ) -> Vec<GenericParameter> {
        names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                match recorded.iter().find(|parameter| &parameter.name == name) {
                    Some(parameter) => {
                        let mut parameter = parameter.clone();
                        parameter.index = index;
                        parameter
                    }
                    None => GenericParameter::type_parameter(
                        name.clone(),
                        index,
                        GenericParameterOrigin::Declared,
                        fallback_span,
                    ),
                }
            })
            .collect()
    }

    /// Names of the parameters a method declares itself, excluding the ones its `impl` supplied
    /// (call sites bind explicit generic arguments to these only). Recorded origin decides for
    /// every name the metadata covers; a name the metadata does not cover (a synthesised or
    /// rewritten declaration) falls back to "not one of the impl's names".
    pub fn own_names(
        names: &[String],
        metadata: &[GenericParameter],
        impl_names: &[String],
    ) -> Vec<String> {
        names
            .iter()
            .filter(|name| match metadata.iter().find(|parameter| &parameter.name == *name) {
                Some(parameter) => parameter.origin == GenericParameterOrigin::Declared,
                None => !impl_names.contains(name),
            })
            .cloned()
            .collect()
    }

    /// Whether the parameter is the owning declaration's own, as opposed to one an `impl` supplied.
    pub fn is_own(&self) -> bool {
        self.origin == GenericParameterOrigin::Declared
    }
}

#[derive(Debug, Clone)]
pub enum Statement {
    VariableDeclarations {
        declarations: Vec<VariableDeclaration>,
        span: Span,
    },

    /// A module-level `const`, `static` or `static mut` declaration. The three share one node
    /// because they share name resolution, module mangling and export rules; `storage` carries
    /// the only difference (see `StorageClass`).
    ConstDeclaration {
        name: String,
        name_span: Span,
        declared_type: Option<TypeAnnotation>,
        value: Expression,
        storage: StorageClass,
        span: Span,
    },

    Assignment {
        target: Expression,
        value: Expression,
        span: Span,
    },

    Function {
        name: String,
        generic_parameters: Vec<String>,
        /// Structured metadata parallel to `generic_parameters`; see `GenericParameter`.
        generic_parameter_metadata: Vec<GenericParameter>,
        parameters: Vec<Parameter>,
        return_type: Option<TypeAnnotation>,
        body: Vec<Statement>,
        is_async: bool,
        /// Present for a declaration supplied by a foreign ABI rather than a Fusion body.
        foreign_abi: Option<String>,
        /// Native linker symbol; defaults to the source-level function name.
        link_name: Option<String>,
        span: Span,
    },

    Struct {
        name: String,
        /// Declared type parameters, retained for semantic generic substitution.
        generic_parameters: Vec<String>,
        generic_parameter_metadata: Vec<GenericParameter>,
        fields: Vec<StructField>,
        derives: Vec<String>,
        span: Span,
    },

    Enum {
        name: String,
        /// Declared type parameters, retained for semantic generic substitution.
        generic_parameters: Vec<String>,
        generic_parameter_metadata: Vec<GenericParameter>,
        variants: Vec<EnumVariant>,
        span: Span,
    },

    Main {
        body: Vec<Statement>,
        span: Span,
    },

    Import {
        path: String,
        alias: Option<String>,
        selected: Vec<String>,
        span: Span,
    },

    Trait {
        name: String,
        /// Type parameters declared by a generic trait, in declaration order.
        generic_parameters: Vec<String>,
        /// Structured metadata parallel to `generic_parameters`.
        generic_parameter_metadata: Vec<GenericParameter>,
        methods: Vec<TraitMethod>,
        span: Span,
    },

    Impl {
        trait_name: Option<String>,
        /// Generic arguments applied to the implemented trait, in source order.
        /// Empty for inherent impls and non-generic trait implementations.
        trait_arguments: Vec<crate::type_expr::TypeExpr>,
        /// Type parameters introduced by this impl target, in target argument order.
        /// These are distinct from method-level generic parameters.
        generic_parameters: Vec<String>,
        generic_parameter_metadata: Vec<GenericParameter>,
        type_name: TypeAnnotation,
        methods: Vec<Statement>,
        span: Span,
    },

    Match {
        expression: Expression,
        arms: Vec<MatchArm>,
        span: Span,
    },

    Defer {
        expression: Expression,
        span: Span,
    },

    If {
        condition: Expression,
        body: Vec<Statement>,
        else_body: Option<Vec<Statement>>,
        span: Span,
    },

    While {
        condition: Expression,
        body: Vec<Statement>,
        span: Span,
    },

    For {
        variable: String,
        start: Expression,
        end: Expression,
        body: Vec<Statement>,
        span: Span,
    },

    ForEach {
        variable: String,
        iterable: Expression,
        body: Vec<Statement>,
        span: Span,
    },

    Return {
        value: Option<Expression>,
        span: Span,
    },

    Break {
        span: Span,
    },

    Continue {
        span: Span,
    },

    Expression {
        expression: Expression,
        span: Span,
    },

    Call {
        expression: Expression,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub enum Expression {
    Number {
        value: i64,
        span: Span,
    },

    /// Integer literal above `i64::MAX` (up to `u128::MAX`). Negative literals are
    /// written with unary minus, so the stored magnitude is never negative.
    WideNumber {
        value: u128,
        span: Span,
    },

    Float {
        value: f64,
        span: Span,
    },

    Boolean {
        value: bool,
        span: Span,
    },

    String {
        value: String,
        span: Span,
    },

    Array {
        elements: Vec<Expression>,
        span: Span,
    },

    Tuple {
        elements: Vec<Expression>,
        span: Span,
    },

    Identifier {
        name: String,
        span: Span,
    },

    /// A closure expression backed by a private hoisted function and a by-value capture list.
    Closure {
        name: String,
        captures: Vec<String>,
        span: Span,
    },

    Index {
        array: Box<Expression>,
        index: Box<Expression>,
        span: Span,
    },

    Property {
        object: Box<Expression>,
        name: String,
        span: Span,
    },

    MethodCall {
        object: Box<Expression>,
        method: String,
        arguments: Vec<Expression>,
        generic_arguments: Vec<TypeAnnotation>,
        span: Span,
    },

    Await {
        expression: Box<Expression>,
        span: Span,
    },

    Call {
        name: String,
        arguments: Vec<Expression>,
        generic_arguments: Vec<TypeAnnotation>,
        span: Span,
    },

    StructConstructor {
        name: String,
        fields: Vec<(String, Expression)>,
        span: Span,
    },

    EnumConstructor {
        enum_name: String,
        variant: String,
        arguments: Vec<Expression>,
        span: Span,
    },

    Binary {
        left: Box<Expression>,
        operator: Operator,
        right: Box<Expression>,
        span: Span,
    },

    Unary {
        operator: UnaryOperator,
        expression: Box<Expression>,
        span: Span,
    },

    Conversion {
        kind: ConversionKind,
        expression: Box<Expression>,
        target_type: TypeAnnotation,
        span: Span,
    },
}

impl Expression {
    pub fn span(&self) -> Span {
        match self {
            Expression::Number { span, .. }
            | Expression::WideNumber { span, .. }
            | Expression::Float { span, .. }
            | Expression::Boolean { span, .. }
            | Expression::String { span, .. }
            | Expression::Array { span, .. }
            | Expression::Tuple { span, .. }
            | Expression::Identifier { span, .. }
            | Expression::Closure { span, .. }
            | Expression::Index { span, .. }
            | Expression::Property { span, .. }
            | Expression::MethodCall { span, .. }
            | Expression::Await { span, .. }
            | Expression::Call { span, .. }
            | Expression::StructConstructor { span, .. }
            | Expression::EnumConstructor { span, .. }
            | Expression::Binary { span, .. }
            | Expression::Unary { span, .. }
            | Expression::Conversion { span, .. } => *span,
        }
    }
}

impl Statement {
    pub fn span(&self) -> Span {
        match self {
            Statement::VariableDeclarations { span, .. }
            | Statement::ConstDeclaration { span, .. }
            | Statement::Assignment { span, .. }
            | Statement::Function { span, .. }
            | Statement::Struct { span, .. }
            | Statement::Enum { span, .. }
            | Statement::Main { span, .. }
            | Statement::Import { span, .. }
            | Statement::Trait { span, .. }
            | Statement::Impl { span, .. }
            | Statement::Match { span, .. }
            | Statement::Defer { span, .. }
            | Statement::If { span, .. }
            | Statement::While { span, .. }
            | Statement::For { span, .. }
            | Statement::ForEach { span, .. }
            | Statement::Return { span, .. }
            | Statement::Break { span, .. }
            | Statement::Continue { span, .. }
            | Statement::Expression { span, .. }
            | Statement::Call { span, .. } => *span,
        }
    }
}

impl Pattern {
    pub fn span(&self) -> Span {
        self.span
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionKind {
    As,
    From,
    Try,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Operator {
    Plus,
    Minus,
    Multiply,
    Divide,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnaryOperator {
    Negate,
    Not,
    Deref,
}

#[cfg(test)]
mod structured_annotation_tests {
    use super::TypeAnnotation;
    use crate::type_expr::TypeExpr;
    use std::collections::HashMap;

    #[test]
    fn annotation_rewrites_nested_type_names_without_string_reparsing() {
        let expression = TypeExpr::parse(
            "fn(geo.Point[], Option<geo.Point>) -> &geo.Point",
        )
        .expect("type expression should parse");
        let mut annotation = TypeAnnotation::new(expression);
        let names = HashMap::from([("geo.Point".to_string(), "geometry.Point".to_string())]);

        annotation.rewrite_names(&names);

        assert_eq!(
            annotation.expression.to_string(),
            "fn(geometry.Point[], Option<geometry.Point>) -> &geometry.Point"
        );
        let canonical = annotation.expression.to_string();
        assert_eq!(annotation.as_str(), canonical.as_str());
    }
}
