# Module-level storage: `const`, `static`, `static mut`

```
const APP_NAME = "Fusion"
static VERSION = 1

static mut request_count = 0

fn record_request():
    request_count += 1
```

| Keyword      | Meaning                                         | Assignable | Interpreter | Native (LLVM) |
|--------------|-------------------------------------------------|------------|-------------|---------------|
| `const`      | compile-time constant                           | no         | yes         | literals only |
| `static`     | module storage, initialised once                | no         | yes         | literals only |
| `static mut` | module storage that functions may assign        | yes        | yes         | rejected      |

All three are one AST node (`Statement::ConstDeclaration`) with a `storage: StorageClass`
field, so name resolution, module mangling and `pub` export work unchanged.

## Rules implemented

* `static` and `mut` are contextual keywords (like `extern`); a variable called `static` still works.
* `static` declarations are only allowed at module level and must be initialised.
* The type checker treats `const` and `static` as immutable bindings and `static mut` as mutable.
* A `static mut` is reached from other modules only through the qualified path
  (`config.request_count`). `from config import request_count` is a compile error for a
  `static mut`; immutable `const`/`static` may still be imported by name.
* `x += e`, `-=`, `*=`, `/=` are desugared by the parser to `x = x op e` (the target is
  evaluated twice).

## Tasks

`task_spawn`, `spawn`, `pool_spawn` and `parallel_map` run functions in a fresh interpreter. These
interpreters now evaluate the immutable module-level declarations (`const`, `static`) in source
order before the task function runs, so tasks can read them. Output printed by an initializer is
discarded. `static mut` is deliberately **not** shared: a task that reads or assigns one fails with
a clear "not available here" error instead of an unknown-variable error or a silently created
local. Shared mutable state across tasks needs an explicit synchronised cell (not implemented).

## Not implemented yet (known gaps)

1. **Shared mutable state across tasks** (see above).
2. **`const` is not checked for compile-time evaluability**, and `static` initialisers may be
   arbitrary expressions in the interpreter.
3. **Writes from another module** through the qualified path (`config.request_count = 0`) are
   currently allowed. The ownership rule "only the declaring module writes" is not enforced.
4. **Native backend**: `static mut` is rejected with a diagnostic when read or assigned.
   Lowering needs a mutable LLVM `global`, load/store emission and a thread-safety decision.
5. `fusion doc` does not list `static` declarations.
