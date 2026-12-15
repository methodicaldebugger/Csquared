# C1.3b — Generic trait implementation validation (step 3)

This slice makes generic trait arguments participate in semantic validation of implementation headers.

It adds the following checks and metadata:

- The number of arguments on a trait implementation must match the generic parameter count declared by the trait.
- An implementation generic parameter may be used in either the implemented type pattern or the trait argument patterns.
- Trait implementation candidates retain both the target type pattern and the ordered trait argument patterns.
- Coherence checks compare the target and trait arguments together, rejecting duplicate or overlapping implementations while allowing non-overlapping applications.
- Generic parameters declared by a trait are available while validating that trait's method signatures.

This step does not yet perform trait-implementation selection at generic call sites, nor does it substitute trait parameters into required method signatures for full signature equivalence checking. Those are separate semantic steps.
