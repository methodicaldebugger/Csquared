# SQLite Support

`fusion-sqlite` bundles SQLite 3.53.4 and provides a Rust wrapper for database
operations. The default build uses stock SQLite and does not require a system
SQLite installation.

## Core API

- `Connection::open(path)` — open or create a database.
- `Connection::open_with_mode(path, OpenMode)` — read/write/create modes.
- `Connection::open_in_memory()` — private in-memory database.
- `Connection::open_shared_memory(name)` — named in-memory database shared by
  connections using the same name (while at least one connection remains open).
- `Connection::close()` — explicitly close a connection; `Drop` also closes it.
- `Connection::execute(sql)` — execute trusted SQL without row retrieval.
- `Connection::prepare(sql)` — create a prepared statement.
- `Statement::bind(index, value)` / `bind_all(values)` — bind parameters safely.
- `Statement::step()` / `fetch_row()` — fetch result rows.
- `Statement::column_value(index)` / `column_name(index)` — read columns.
- `Statement::reset()` — reset a statement and clear bindings.
- `Connection::changes()` / `last_insert_rowid()` — inspect write results.

Column indexes are zero-based; bind indexes are one-based. `Value` supports
`Null`, `Integer(i64)`, `Real(f64)`, `Text(String)`, and `Blob(Vec<u8>)`.

## Transactions

`Connection::transaction()` starts an immediate transaction. Call `commit()`
or `rollback()` explicitly. Dropping an active transaction attempts rollback,
including during early returns or error propagation.

```rust
let tx = db.transaction()?;
tx.execute("INSERT INTO logs(message) VALUES ('started')")?;
tx.commit()?;
```

## Concurrency, WAL and busy timeout

- `Connection::busy_timeout(milliseconds)` configures how long SQLite waits
  when a database is locked.
- `Connection::enable_wal()` requests WAL journal mode and verifies SQLite
  actually selected it. WAL is not available for in-memory databases.
- Multiple `Connection` values represent independent native connections.
  Use `open_shared_memory(name)` for shared named in-memory databases.
- SQLite's own locking and transaction rules still apply. This wrapper does
  not add a connection pool or serialize concurrent application work.

## Backup

`source.backup_to(&destination)` uses SQLite's online backup API to create a
consistent copy into an already-open destination connection. The caller is
responsible for choosing and closing the destination database.

## Migrations

`Connection::migrate(&[Migration { version, name, sql }])` creates the
`__fusion_schema_migrations` tracking table and applies migrations newer than
the current version, one transaction per migration. Versions must be positive,
strictly increasing, unique, and fit in a signed SQLite INTEGER. Each migration
is SQL text and can contain multiple statements. Do not edit an already-applied
migration; add a new version instead. Concurrent migration runners should be
serialized by the application.

## Errors and resource ownership

Errors preserve SQLite's extended result code and diagnostic message. Native
connection handles are closed on drop; prepared statements are finalized on
drop; active transactions are rolled back on drop. Statements borrow their
connection, so Rust prevents closing/dropping a connection while a statement
borrow is live. Bound text and blobs are copied by SQLite, and fetched values
are copied into owned Rust memory.

## Database encryption (SQLCipher integration)

The bundled source is **stock SQLite and does not encrypt database files**.
Encryption is an optional SQLCipher integration, not a feature enabled by the
default build. To enable it, provide a compatible SQLCipher amalgamation and
build with:

```sh
SQLCIPHER_AMALGAMATION=/path/to/sqlcipher/sqlite3.c cargo test --features sqlcipher
```

With that feature, `Connection::set_encryption_key(&[u8])` sets the key when
opening/creating an encrypted database, and `Connection::rekey(&[u8])` changes
an existing database key. Call `set_encryption_key` immediately after opening
and before preparing queries or accessing schema/data. SQLCipher distribution,
licensing, KDF/cipher configuration, key storage, rotation policy and secure
secret handling remain the application's responsibility. Never hard-code keys
or log them. The feature build expects the supplied SQLCipher source to export
the `sqlite3_key` and `sqlite3_rekey` APIs.

## Security notes

- Use prepared statements and parameter binding for untrusted values.
- Loadable SQLite extensions are disabled in the bundled build.
- `Connection::execute` accepts trusted SQL; it is not a substitute for
  parameterized statements.
- This wrapper is a Rust library layer. Registration with the CSquared runtime
  and conversion to/from CSquared values still require the CSquared plugin ABI.

## Build and test

```sh
cargo test
cargo build --release
```
