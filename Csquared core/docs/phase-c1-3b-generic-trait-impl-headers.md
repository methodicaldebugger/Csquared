# C1.3b — Generic trait implementation headers (step 2)

This slice allows trait implementation headers to apply type arguments to a trait, for example:

```fusion
trait Convert<T>:
    fn convert(self: Self, value: T) -> T

impl<U> Convert<Option<U>> for Boxed:
    fn convert(self: Boxed, value: Option<U>) -> Option<U>:
        return value
```

The AST stores the trait name separately from its ordered `TypeExpr` arguments. HIR carries the same arguments as structured type annotations. The parser and AST-to-HIR tests verify nested generic arguments and parameter preservation.

This step is deliberately limited to parsing and representation. It does not yet validate generic trait arity, substitute trait parameters into method signatures, or select implementations by matching trait arguments. Those semantic operations are the next slice.
