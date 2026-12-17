# C1.3e — Multiple instantiations of one generic trait

A nominal type may implement the same generic trait more than once when the
combined implementation patterns are disjoint. For example, one type may
implement both `Convert<string>` and `Convert<num>`.

The implementation keeps coherence based on the complete pair:

- the implementation target pattern; and
- the ordered trait-argument patterns.

Overlapping combinations remain rejected. This includes a blanket
`impl<T> Convert<T> for X` overlapping a concrete `impl Convert<string> for X`.

Method lookup must not key an implementation solely by receiver type and method
name. The type checker now retains the trait-argument patterns on each method
candidate and uses the supplied method-argument types to select the matching
implementation. Runtime specialized dispatch applies the same rule, using the
receiver's runtime type and explicit argument values. If those inputs do not
identify exactly one candidate, dispatch reports an ambiguity or missing
implementation rather than relying on declaration order.

The HIR method identity remains the identity of the trait declaration and
method; multiple instantiations share that identity. Concrete implementation
selection is performed by the type-checker/runtime candidate tables.
