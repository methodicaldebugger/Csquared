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

## Not implemented yet (known gaps)

1. **Tasks do not see module-level values.** `task_spawn`/`spawn`/`pool_spawn` start a fresh
   interpreter that registers declarations but never runs module-level statements, so a
   spawned function cannot read any `const`/`static`/`static mut`. A plain assignment to an
   unknown name inside a task silently creates a local. A concurrency policy is needed before
   this is safe: either reject `static mut` reachable from async/task functions, or put
   `static mut` behind a lock/atomic cell shared by all interpreters.
2. **`const` is not checked for compile-time evaluability**, and `static` initialisers may be
   arbitrary expressions in the interpreter.
3. **Writes from another module** through the qualified path (`config.request_count = 0`) are
   currently allowed. The ownership rule "only the declaring module writes" is not enforced.
4. **Native backend**: `static mut` is rejected with a diagnostic when read or assigned.
   Lowering needs a mutable LLVM `global`, load/store emission and a thread-safety decision.
5. No compiler was available when this was written; nothing here has been built or run.
