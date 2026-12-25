# Csquared `defer` Semantics

**Status:** Language design decision  
**Scope:** Language-level semantics shared by the interpreter and native backend  
**Related:** [`memory-architecture.md`](memory-architecture.md), [`Consolidated-Memory-Runtime-Contract.md`](Consolidated-Memory-Runtime-Contract.md)

## 1. Purpose

`defer` provides deterministic, lexical-scope cleanup. It is independent of tracing garbage collection. It is intended for resources whose release timing matters, including files, sockets, locks, and foreign handles.

A GC finalizer is not a substitute for `defer`: collection is nondeterministic, finalizer order is unspecified, and finalizers must not execute arbitrary Csquared code.

## 2. Registration and capture

1. A `defer` statement registers its expression with the innermost active lexical scope.
2. Registration does not execute the expression.
3. The expression is evaluated when that scope exits, not when it is registered.
4. Consequently, names in the expression are resolved using the scope's live bindings at execution time; values are not implicitly snapshotted at registration.
5. A deferred expression is registered only when control reaches its `defer` statement. A statement in an unentered branch or after an earlier control transfer is not registered.
6. Each registration is a distinct action, including when execution reaches the same `defer` statement more than once in a loop iteration.

If eager capture is needed, the programmer must explicitly copy or bind the value before registering the deferred expression.

## 3. Execution order and exactly-once rule

1. Deferred expressions in one scope execute in last-in, first-out (LIFO) order.
2. Each registered expression is attempted exactly once.
3. An inner scope completes its cleanup before control proceeds to cleanup of its enclosing scope.
4. Deferred expressions execute while that scope's local bindings are still alive and accessible.
5. A cleanup action is marked as attempted before it is invoked, so a panic during the action cannot cause it to be invoked again during unwinding.

For example:

```rust
defer first();
defer second();
// On scope exit: second(), then first().
```

## 4. Scope exits that run cleanup

Cleanup runs on every exit from a scope after one or more actions have been registered:

- normal fallthrough;
- `return`;
- `break`;
- `continue`;
- error propagation using `?`, where supported;
- panic/unwind.

For a transfer that exits multiple nested scopes, each exited scope is cleaned up from innermost to outermost. A `break` or `continue` cleans up scopes exited by that transfer, but does not clean up scopes that remain active at its target.

A `?` that returns early from a function cleans up all scopes it exits. A `?` handled within the current scope does not exit that scope and therefore does not trigger that scope's cleanup.

## 5. Cleanup failures and panic policy

A cleanup failure means that evaluating a deferred expression raises the language's panic/failure mechanism.

### Ordinary exit

On an ordinary exit with no panic already active:

1. Run every deferred action in LIFO order even if an earlier action fails.
2. Retain the first cleanup failure encountered in execution order.
3. After all actions have been attempted, propagate that first failure.
4. Later cleanup failures do not replace the first failure. They may be attached as diagnostic context if the runtime supports suppressed failures, but suppression is not required for conformance.

### Exit during an existing panic/unwind

When a panic is already being unwound:

1. Continue attempting every remaining deferred action in LIFO order.
2. If any deferred action also fails, preserve the original panic as the primary failure.
3. After all actions in the affected cleanup sequence have been attempted, terminate the process with a fatal double-panic/double-failure outcome. The runtime must not replace the original panic with a cleanup panic or begin recursive unwinding.

This deliberately chooses a fatal policy rather than multi-error aggregation during an active unwind. It avoids silently skipping cleanup while avoiding an underspecified nested-panic state.

A cleanup failure during an ordinary exit initiates normal propagation only after the current scope's remaining actions have been attempted. Enclosing scopes then perform their own cleanup under the active-unwind rule.

## 6. Backend requirements

The interpreter and native backend must implement the same observable rules.

- The interpreter must drain a scope's deferred-action stack even when an action fails, retaining the first failure.
- Native code generation must route every applicable outgoing control-flow edge through cleanup blocks (cleanup CFG).
- Cleanup blocks must preserve the original return value, error result, or panic payload while executing cleanup.
- Cleanup blocks must not run an action twice when control-flow paths merge.
- Nested scopes must be cleaned in inner-to-outer order.
- Native `break`, `continue`, `return`, `?`, and panic/unwind paths must be covered by conformance tests.

A backend that does not implement a required exit path must reject the affected construct clearly; it must not silently omit cleanup.

## 7. Conformance cases

At minimum, interpreter/native tests must cover:

1. LIFO order in one scope.
2. Inner-before-outer order.
3. Normal fallthrough.
4. `return`, `break`, and `continue`.
5. `?` propagation from nested scopes.
6. Conditional registration and repeated registration in a loop.
7. Deferred expressions observing the binding's value at exit, not an eager snapshot.
8. One cleanup failure while later actions still run.
9. First cleanup failure wins on ordinary exit.
10. Cleanup failure during an existing panic causes fatal termination only after remaining actions are attempted.
11. Exactly-once execution across nested/control-flow edges.

## 8. Implementation status

This document specifies the language contract; it does not assert that every backend path is implemented. The interpreter currently drains deferred expressions in LIFO order on ordinary `Flow` scope exits. Native lowering still requires cleanup-CFG support, and panic/failure handling must be checked against this contract before claiming full conformance.
