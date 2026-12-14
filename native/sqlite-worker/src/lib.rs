//! SQLite connections on native threads for the Ortres server.
//!
//! Each `SqliteWorker` stands in for one `node:worker_threads` worker running the inline script in
//! `packages/shared/src/nodeSqliteClient.ts`: it takes the same request messages and answers with
//! the same replies, so the TypeScript side keeps its transaction and retry logic. A worker thread
//! costs a V8 isolate (~14 MB); a native thread costs its stack and SQLite's page cache.
//!
//! Values follow `node:sqlite`: JS numbers bind as REAL, booleans as INTEGER, and an INTEGER read
//! outside the safe range fails unless the request asked for BigInts.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use napi::bindgen_prelude::*;
use napi::sys;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, JsValue, Unknown, check_status};
use napi_derive::napi;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, InterruptHandle, OpenFlags, ffi};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const NOT_WAL: &str = "ERR_SQLITE_NOT_WAL";

#[derive(Clone)]
struct Failure {
    message: String,
    code: Option<String>,
    errcode: Option<i32>,
    errstr: Option<String>,
}

impl Failure {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            errcode: None,
            errstr: None,
        }
    }

    fn coded(code: &str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: Some(code.to_owned()),
            errcode: None,
            errstr: None,
        }
    }

    fn sqlite(error: rusqlite::Error) -> Self {
        match error {
            rusqlite::Error::SqliteFailure(failure, message) => {
                let errcode = failure.extended_code;
                let errstr = errstr(errcode);
                Self {
                    message: message.unwrap_or_else(|| errstr.clone()),
                    code: Some("ERR_SQLITE_ERROR".to_owned()),
                    errcode: Some(errcode),
                    errstr: Some(errstr),
                }
            }
            // rusqlite appends the SQL and offset to a prepare error; node:sqlite reports SQLite's message alone.
            rusqlite::Error::SqlInputError { error, msg, .. } => {
                let errstr = errstr(error.extended_code);
                Self {
                    message: msg,
                    code: Some("ERR_SQLITE_ERROR".to_owned()),
                    errcode: Some(error.extended_code),
                    errstr: Some(errstr),
                }
            }
            rusqlite::Error::Empty => Self::coded(
                "ERR_INVALID_ARG_VALUE",
                "The SQL query contains no statements.",
            ),
            other => Self::coded("ERR_SQLITE_ERROR", other.to_string()),
        }
    }
}

fn errstr(code: i32) -> String {
    // SAFETY: sqlite3_errstr returns a static, NUL-terminated string for any code.
    unsafe { std::ffi::CStr::from_ptr(ffi::sqlite3_errstr(code)) }
        .to_string_lossy()
        .into_owned()
}

enum Param {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

struct Params {
    named: Vec<(String, Param)>,
    positional: Vec<Param>,
    // node:sqlite rejects a value while binding, after the statement was prepared.
    invalid: Option<Failure>,
}

struct Request {
    id: f64,
    sql: String,
    params: Params,
    cached: bool,
    values: bool,
    raw: bool,
    safe_integers: bool,
    savepoints: Vec<String>,
}

enum Job {
    Run(Request),
    Close,
}

enum Cell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

enum Reply {
    Ready,
    Unavailable(Failure),
    Rows {
        id: f64,
        columns: Arc<[String]>,
        rows: Vec<Vec<Cell>>,
        values: bool,
        safe_integers: bool,
    },
    Run {
        id: f64,
        changes: i64,
        last_insert_rowid: i64,
        safe_integers: bool,
    },
    Failed {
        id: f64,
        operation: &'static str,
        failure: Failure,
    },
    Exit {
        code: i32,
    },
}

fn set<V: ToNapiValue>(env: &Env, object: &mut Object, key: &str, value: V) -> Result<()> {
    let _ = env;
    object.set_named_property(key, value)
}

fn integer_value(env: &Env, value: i64, safe_integers: bool) -> Result<sys::napi_value> {
    // SAFETY: env is the live environment of the current JS callback.
    unsafe {
        if safe_integers {
            BigInt::to_napi_value(env.raw(), BigInt::from(value))
        } else {
            f64::to_napi_value(env.raw(), value as f64)
        }
    }
}

fn cell_value(env: &Env, cell: Cell, safe_integers: bool) -> Result<sys::napi_value> {
    // SAFETY: env is the live environment of the current JS callback.
    unsafe {
        match cell {
            Cell::Null => Null::to_napi_value(env.raw(), Null),
            Cell::Integer(value) => integer_value(env, value, safe_integers),
            Cell::Real(value) => f64::to_napi_value(env.raw(), value),
            Cell::Text(value) => String::to_napi_value(env.raw(), value),
            Cell::Blob(value) => Uint8Array::to_napi_value(env.raw(), Uint8Array::new(value)),
        }
    }
}

/// Defines an own data property, as node:sqlite's rows have: a column named `__proto__` stays a column.
fn define(env: sys::napi_env, object: &Object, key: &str, value: sys::napi_value) -> Result<()> {
    let mut key_value = std::ptr::null_mut();
    // SAFETY: env is the live environment of the current callback; the length bounds the key.
    unsafe {
        check_status!(sys::napi_create_string_utf8(
            env,
            key.as_ptr().cast(),
            key.len() as isize,
            &mut key_value
        ))?;
        let descriptor = sys::napi_property_descriptor {
            utf8name: std::ptr::null(),
            name: key_value,
            method: None,
            getter: None,
            setter: None,
            value,
            attributes: sys::PropertyAttributes::writable
                | sys::PropertyAttributes::enumerable
                | sys::PropertyAttributes::configurable,
            data: std::ptr::null_mut(),
        };
        check_status!(sys::napi_define_properties(
            env,
            object.raw(),
            1,
            &descriptor
        ))
    }
}

fn failure_object(env: &Env, failure: Failure, operation: Option<&str>) -> Result<Object<'static>> {
    let mut object = Object::new(env)?;
    if let Some(operation) = operation {
        set(env, &mut object, "operation", operation)?;
    }
    set(env, &mut object, "message", failure.message)?;
    if let Some(code) = failure.code {
        set(env, &mut object, "code", code)?;
    }
    if let Some(errcode) = failure.errcode {
        set(env, &mut object, "errcode", errcode)?;
    }
    if let Some(errstr) = failure.errstr {
        set(env, &mut object, "errstr", errstr)?;
    }
    Ok(object)
}

impl ToNapiValue for Reply {
    unsafe fn to_napi_value(raw_env: sys::napi_env, reply: Self) -> Result<sys::napi_value> {
        let env = Env::from_raw(raw_env);
        let mut object = Object::new(&env)?;
        match reply {
            Reply::Ready => set(&env, &mut object, "type", "ready")?,
            Reply::Exit { code } => {
                set(&env, &mut object, "type", "exit")?;
                set(&env, &mut object, "code", code)?;
            }
            Reply::Unavailable(failure) => {
                object = failure_object(&env, failure, None)?;
                set(&env, &mut object, "type", "unavailable")?;
            }
            Reply::Failed {
                id,
                operation,
                failure,
            } => {
                set(&env, &mut object, "id", id)?;
                set(
                    &env,
                    &mut object,
                    "error",
                    failure_object(&env, failure, Some(operation))?,
                )?;
            }
            Reply::Run {
                id,
                changes,
                last_insert_rowid,
                safe_integers,
            } => {
                let mut result = Object::new(&env)?;
                // SAFETY: values created in this callback's environment.
                unsafe {
                    let changes = integer_value(&env, changes, safe_integers)?;
                    let rowid = integer_value(&env, last_insert_rowid, safe_integers)?;
                    result.set_named_property(
                        "changes",
                        Unknown::from_raw_unchecked(raw_env, changes),
                    )?;
                    result.set_named_property(
                        "lastInsertRowid",
                        Unknown::from_raw_unchecked(raw_env, rowid),
                    )?;
                }
                set(&env, &mut object, "id", id)?;
                set(&env, &mut object, "rows", result)?;
            }
            Reply::Rows {
                id,
                columns,
                rows,
                values,
                safe_integers,
            } => {
                let mut array = env.create_array(rows.len() as u32)?;
                for (index, row) in rows.into_iter().enumerate() {
                    if values {
                        let mut cells = env.create_array(row.len() as u32)?;
                        for (column, cell) in row.into_iter().enumerate() {
                            let value = cell_value(&env, cell, safe_integers)?;
                            // SAFETY: value was created in this callback's environment.
                            cells.set(column as u32, unsafe {
                                Unknown::from_raw_unchecked(raw_env, value)
                            })?;
                        }
                        array.set(index as u32, cells)?;
                    } else {
                        let record = Object::new(&env)?;
                        for (column, cell) in row.into_iter().enumerate() {
                            let value = cell_value(&env, cell, safe_integers)?;
                            // SAFETY: value was created in this callback's environment.
                            define(raw_env, &record, &columns[column], value)?;
                        }
                        array.set(index as u32, record)?;
                    }
                }
                set(&env, &mut object, "id", id)?;
                set(&env, &mut object, "rows", array)?;
            }
        }
        // SAFETY: object belongs to this callback's environment.
        unsafe { Object::to_napi_value(raw_env, object) }
    }
}

type Listener = Arc<ThreadsafeFunction<Reply, (), Reply, Status, false>>;

fn check(status: sys::napi_status) -> Option<()> {
    (status == sys::Status::napi_ok).then_some(())
}

/// Reads the bytes of an ArrayBuffer or any view of one, as node:sqlite binds them; None for other values.
fn bytes_of(env: sys::napi_env, value: sys::napi_value) -> Option<Vec<u8>> {
    let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut length = 0usize;
    let mut flag = false;
    // SAFETY: env and value come from the current JS call; out-pointers are valid locals.
    unsafe {
        check(sys::napi_is_typedarray(env, value, &mut flag))?;
        if flag {
            let mut kind = 0;
            let mut elements = 0usize;
            let mut buffer = std::ptr::null_mut();
            let mut offset = 0usize;
            check(sys::napi_get_typedarray_info(
                env,
                value,
                &mut kind,
                &mut elements,
                &mut data,
                &mut buffer,
                &mut offset,
            ))?;
            let mut buffer_data: *mut std::ffi::c_void = std::ptr::null_mut();
            let mut buffer_length = 0usize;
            check(sys::napi_get_arraybuffer_info(
                env,
                buffer,
                &mut buffer_data,
                &mut buffer_length,
            ))?;
            let width = match kind {
                sys::TypedarrayType::int16_array | sys::TypedarrayType::uint16_array => 2,
                sys::TypedarrayType::int32_array
                | sys::TypedarrayType::uint32_array
                | sys::TypedarrayType::float32_array => 4,
                sys::TypedarrayType::float64_array
                | sys::TypedarrayType::bigint64_array
                | sys::TypedarrayType::biguint64_array => 8,
                _ => 1,
            };
            length = elements * width;
        } else {
            check(sys::napi_is_dataview(env, value, &mut flag))?;
            if flag {
                let mut buffer = std::ptr::null_mut();
                let mut offset = 0usize;
                check(sys::napi_get_dataview_info(
                    env,
                    value,
                    &mut length,
                    &mut data,
                    &mut buffer,
                    &mut offset,
                ))?;
            } else {
                check(sys::napi_is_arraybuffer(env, value, &mut flag))?;
                if !flag {
                    return None;
                }
                check(sys::napi_get_arraybuffer_info(
                    env,
                    value,
                    &mut data,
                    &mut length,
                ))?;
            }
        }
        if length == 0 || data.is_null() {
            return Some(Vec::new());
        }
        Some(std::slice::from_raw_parts(data as *const u8, length).to_vec())
    }
}

fn bind_value(
    env: sys::napi_env,
    value: sys::napi_value,
    position: usize,
) -> std::result::Result<Param, Failure> {
    let unbindable = || {
        Failure::coded(
            "ERR_INVALID_ARG_TYPE",
            format!("Provided value cannot be bound to SQLite parameter {position}."),
        )
    };
    let mut kind = sys::ValueType::napi_undefined;
    // SAFETY: env and value come from the current JS call.
    unsafe {
        check(sys::napi_typeof(env, value, &mut kind)).ok_or_else(unbindable)?;
        match kind {
            sys::ValueType::napi_null => Ok(Param::Null),
            sys::ValueType::napi_number => {
                let mut number = 0f64;
                check(sys::napi_get_value_double(env, value, &mut number))
                    .ok_or_else(unbindable)?;
                Ok(Param::Real(number))
            }
            sys::ValueType::napi_boolean => {
                let mut flag = false;
                check(sys::napi_get_value_bool(env, value, &mut flag)).ok_or_else(unbindable)?;
                Ok(Param::Integer(i64::from(flag)))
            }
            sys::ValueType::napi_string => String::from_napi_value(env, value)
                .map(Param::Text)
                .map_err(|_| unbindable()),
            sys::ValueType::napi_bigint => {
                let mut number = 0i64;
                let mut lossless = false;
                check(sys::napi_get_value_bigint_int64(
                    env,
                    value,
                    &mut number,
                    &mut lossless,
                ))
                .ok_or_else(unbindable)?;
                if lossless {
                    Ok(Param::Integer(number))
                } else {
                    Err(Failure::coded(
                        "ERR_INVALID_ARG_VALUE",
                        "BigInt value is too large to bind.",
                    ))
                }
            }
            sys::ValueType::napi_object => {
                bytes_of(env, value).map(Param::Blob).ok_or_else(unbindable)
            }
            _ => Err(unbindable()),
        }
    }
}

fn is_plain_object(env: sys::napi_env, value: sys::napi_value) -> bool {
    let mut kind = sys::ValueType::napi_undefined;
    // SAFETY: env and value come from the current JS call.
    let object = unsafe { sys::napi_typeof(env, value, &mut kind) } == sys::Status::napi_ok
        && kind == sys::ValueType::napi_object;
    object && bytes_of(env, value).is_none()
}

fn read_params(params: &Object) -> Result<Params> {
    let env = params.value().env;
    let mut result = Params {
        named: Vec::new(),
        positional: Vec::new(),
        invalid: None,
    };
    let length = params.get_array_length()?;
    for index in 0..length {
        let value: Unknown = params.get_element(index)?;
        let raw = value.raw();
        if index == 0 && is_plain_object(env, raw) {
            // SAFETY: raw is an object of the current JS call.
            let object = unsafe { Object::from_napi_value(env, raw) }?;
            let keys = object.get_property_names()?;
            for key_index in 0..keys.get_array_length()? {
                let key: String = keys.get_element(key_index)?;
                let named: Unknown = object.get_named_property(&key)?;
                match bind_value(env, named.raw(), result.named.len() + 1) {
                    Ok(param) => result.named.push((key, param)),
                    Err(failure) => {
                        result.invalid.get_or_insert(failure);
                    }
                }
            }
            continue;
        }
        match bind_value(env, raw, index as usize + 1) {
            Ok(param) => result.positional.push(param),
            Err(failure) => {
                result.invalid.get_or_insert(failure);
            }
        }
    }
    Ok(result)
}

fn sql_value(param: &Param) -> rusqlite::types::ToSqlOutput<'_> {
    use rusqlite::types::{ToSqlOutput, Value, ValueRef};
    match param {
        Param::Null => ToSqlOutput::Owned(Value::Null),
        Param::Integer(value) => ToSqlOutput::Owned(Value::Integer(*value)),
        Param::Real(value) => ToSqlOutput::Owned(Value::Real(*value)),
        Param::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes())),
        Param::Blob(value) => ToSqlOutput::Borrowed(ValueRef::Blob(value)),
    }
}

fn bind(statement: &mut rusqlite::Statement, params: &Params) -> std::result::Result<(), Failure> {
    statement.clear_bindings();
    for (key, param) in &params.named {
        let index = if key.starts_with(['$', ':', '@', '?']) {
            statement.parameter_index(key).ok().flatten()
        } else {
            [':', '$', '@'].iter().find_map(|prefix| {
                statement
                    .parameter_index(&format!("{prefix}{key}"))
                    .ok()
                    .flatten()
            })
        };
        let Some(index) = index else {
            return Err(Failure::coded(
                "ERR_INVALID_STATE",
                format!("Unknown named parameter '{key}'"),
            ));
        };
        statement
            .raw_bind_parameter(index, sql_value(param))
            .map_err(Failure::sqlite)?;
    }
    let mut anonymous = 1;
    for param in &params.positional {
        // `?NNN` parameters are named "?NNN" but bind positionally, as node:sqlite treats them.
        while anonymous <= statement.parameter_count()
            && statement
                .parameter_name(anonymous)
                .is_some_and(|name| !name.starts_with('?'))
        {
            anonymous += 1;
        }
        statement
            .raw_bind_parameter(anonymous, sql_value(param))
            .map_err(range_failure)?;
        anonymous += 1;
    }
    Ok(())
}

fn range_failure(error: rusqlite::Error) -> Failure {
    match error {
        rusqlite::Error::InvalidParameterCount(..) | rusqlite::Error::InvalidColumnIndex(_) => {
            let errstr = errstr(ffi::SQLITE_RANGE);
            Failure {
                message: errstr.clone(),
                code: Some("ERR_SQLITE_ERROR".to_owned()),
                errcode: Some(ffi::SQLITE_RANGE),
                errstr: Some(errstr),
            }
        }
        other => Failure::sqlite(other),
    }
}

fn read_cell(value: ValueRef, safe_integers: bool) -> std::result::Result<Cell, Failure> {
    Ok(match value {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(value) => {
            if !safe_integers && !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value) {
                return Err(Failure::coded(
                    "ERR_OUT_OF_RANGE",
                    format!("Value is too large to be represented as a JavaScript number: {value}"),
                ));
            }
            Cell::Integer(value)
        }
        ValueRef::Real(value) => Cell::Real(value),
        ValueRef::Text(bytes) => Cell::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Cell::Blob(bytes.to_vec()),
    })
}

struct Stop {
    terminated: AtomicBool,
    interrupt: Mutex<Option<InterruptHandle>>,
}

struct Options {
    filename: String,
    read_only: bool,
    require_wal: bool,
    prepare_cache_size: usize,
}

fn open_failure(error: rusqlite::Error, filename: &str) -> Failure {
    let mut failure = Failure::sqlite(error);
    // rusqlite appends the path to SQLite's message; node:sqlite reports the message alone.
    if let Some(message) = failure.message.strip_suffix(&format!(": {filename}")) {
        failure.message = message.to_owned();
    }
    failure
}

fn open(options: &Options) -> std::result::Result<Connection, Failure> {
    let flags = if options.read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(&options.filename, flags)
        .map_err(|error| open_failure(error, &options.filename))?;
    // node:sqlite's defaults: foreign keys on, double-quoted string literals off, recursive triggers on.
    connection
        .set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DQS_DML, false)
        .map_err(Failure::sqlite)?;
    connection
        .set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)
        .map_err(Failure::sqlite)?;
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON; \
             PRAGMA busy_timeout = 5000; PRAGMA temp_store = MEMORY; \
             PRAGMA cache_size = -32000; PRAGMA mmap_size = 268435456;",
        )
        .map_err(Failure::sqlite)?;
    // Reads the header, so a file that is not a database fails here rather than on first use.
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .map_err(Failure::sqlite)?;
    let mode = mode.to_lowercase();
    // Without WAL a reader's shared lock blocks the writer's commits, so refuse.
    if options.require_wal && mode != "wal" {
        return Err(Failure::coded(
            NOT_WAL,
            format!("database uses journal_mode {mode}, not wal"),
        ));
    }
    connection.set_prepared_statement_cache_capacity(options.prepare_cache_size);
    Ok(connection)
}

fn run(connection: &Connection, request: Request) -> Reply {
    let Request {
        id,
        sql,
        params,
        cached,
        values,
        raw,
        safe_integers,
        savepoints,
    } = request;
    let failed = |operation, failure| Reply::Failed {
        id,
        operation,
        failure,
    };
    for savepoint in &savepoints {
        if let Err(error) = connection.execute_batch(savepoint) {
            return failed("execute", Failure::sqlite(error));
        }
    }
    if cached {
        let mut statement = match connection.prepare_cached(&sql) {
            Ok(statement) => statement,
            Err(rusqlite::Error::MultipleStatement) => {
                return run_first(connection, &sql, &params, id, values, raw, safe_integers);
            }
            Err(error) => return failed("prepare", Failure::sqlite(error)),
        };
        match execute(
            connection,
            &mut statement,
            &params,
            id,
            values,
            raw,
            safe_integers,
        ) {
            Ok(reply) => reply,
            Err(failure) => {
                // A failed statement can report its previous error when reused, so drop it from the cache.
                statement.discard();
                failed("execute", failure)
            }
        }
    } else {
        let mut statement = match connection.prepare(&sql) {
            Ok(statement) => statement,
            Err(rusqlite::Error::MultipleStatement) => {
                return run_first(connection, &sql, &params, id, values, raw, safe_integers);
            }
            Err(error) => return failed("prepare", Failure::sqlite(error)),
        };
        execute(
            connection,
            &mut statement,
            &params,
            id,
            values,
            raw,
            safe_integers,
        )
        .unwrap_or_else(|failure| failed("execute", failure))
    }
}

/// node:sqlite prepares only the first statement of a string and ignores the rest.
fn run_first(
    connection: &Connection,
    sql: &str,
    params: &Params,
    id: f64,
    values: bool,
    raw: bool,
    safe_integers: bool,
) -> Reply {
    use fallible_iterator::FallibleIterator;
    let mut batch = rusqlite::Batch::new(connection, sql);
    match batch.next() {
        Ok(Some(mut statement)) => execute(
            connection,
            &mut statement,
            params,
            id,
            values,
            raw,
            safe_integers,
        )
        .unwrap_or_else(|failure| Reply::Failed {
            id,
            operation: "execute",
            failure,
        }),
        Ok(None) => Reply::Rows {
            id,
            columns: Arc::from([]),
            rows: Vec::new(),
            values,
            safe_integers,
        },
        Err(error) => Reply::Failed {
            id,
            operation: "prepare",
            failure: Failure::sqlite(error),
        },
    }
}

fn execute(
    connection: &Connection,
    statement: &mut rusqlite::Statement,
    params: &Params,
    id: f64,
    values: bool,
    raw: bool,
    safe_integers: bool,
) -> std::result::Result<Reply, Failure> {
    bind(statement, params)?;
    if let Some(failure) = &params.invalid {
        return Err(failure.clone());
    }
    let column_count = statement.column_count();
    if column_count > 0 {
        let columns: Arc<[String]> = statement.column_names().map(str::to_owned).collect();
        let mut rows = Vec::new();
        let mut cursor = statement.raw_query();
        while let Some(row) = cursor.next().map_err(Failure::sqlite)? {
            let mut cells = Vec::with_capacity(column_count);
            for column in 0..column_count {
                cells.push(read_cell(
                    row.get_ref(column).map_err(Failure::sqlite)?,
                    safe_integers,
                )?);
            }
            rows.push(cells);
        }
        return Ok(Reply::Rows {
            id,
            columns,
            rows,
            values,
            safe_integers,
        });
    }
    statement.raw_execute().map_err(Failure::sqlite)?;
    if !raw {
        return Ok(Reply::Rows {
            id,
            columns: Arc::from([]),
            rows: Vec::new(),
            values,
            safe_integers,
        });
    }
    Ok(Reply::Run {
        id,
        changes: connection.changes() as i64,
        last_insert_rowid: connection.last_insert_rowid(),
        safe_integers,
    })
}

fn serve(options: Options, jobs: mpsc::Receiver<Job>, listener: Listener, stop: Arc<Stop>) {
    let send = |reply: Reply| {
        listener.call(reply, ThreadsafeFunctionCallMode::Blocking);
    };
    let connection = match open(&options) {
        Ok(connection) => {
            *stop
                .interrupt
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) =
                Some(connection.get_interrupt_handle());
            send(Reply::Ready);
            Some(connection)
        }
        Err(failure) => {
            send(Reply::Unavailable(failure));
            None
        }
    };
    let mut code = 1;
    while let Ok(job) = jobs.recv() {
        // Requests queued before terminate() must not run, as a terminated worker runs nothing more.
        if stop.terminated.load(Ordering::Acquire) {
            break;
        }
        match job {
            Job::Close => {
                // Closing lets SQLite checkpoint and remove the WAL, which dropping the thread would skip.
                if let Some(connection) = connection {
                    let _ = connection.close();
                }
                code = 0;
                break;
            }
            Job::Run(request) => {
                let reply = match &connection {
                    Some(connection) => run(connection, request),
                    None => Reply::Failed {
                        id: request.id,
                        operation: "open",
                        failure: Failure::plain("database connection is unavailable"),
                    },
                };
                send(reply);
            }
        }
    }
    send(Reply::Exit { code });
}

#[napi(object)]
pub struct WorkerOptions {
    pub filename: String,
    pub read_only: bool,
    pub require_wal: bool,
    pub prepare_cache_size: u32,
}

/// One SQLite connection on its own thread, answering the worker protocol of `nodeSqliteClient.ts`.
#[napi]
pub struct SqliteWorker {
    jobs: Option<mpsc::Sender<Job>>,
    listener: Listener,
    stop: Arc<Stop>,
}

#[napi]
// Reply is converted for JS by its ToNapiValue impl; callers never name it.
#[allow(private_interfaces)]
impl SqliteWorker {
    #[napi(constructor)]
    pub fn new(options: WorkerOptions, on_message: Function<Reply, ()>) -> Result<Self> {
        let listener: Listener = Arc::new(
            on_message
                .build_threadsafe_function()
                .callee_handled::<false>()
                .build()?,
        );
        let (jobs, receiver) = mpsc::channel();
        let stop = Arc::new(Stop {
            terminated: AtomicBool::new(false),
            interrupt: Mutex::new(None),
        });
        let options = Options {
            filename: options.filename,
            read_only: options.read_only,
            require_wal: options.require_wal,
            prepare_cache_size: options.prepare_cache_size as usize,
        };
        let thread_listener = listener.clone();
        let thread_stop = stop.clone();
        thread::Builder::new()
            .name("ortres-sqlite".to_owned())
            .spawn(move || {
                let exit_listener = thread_listener.clone();
                // A panic must still end in an exit reply, as a crashed Worker emits "exit", or
                // every pending request would wait forever.
                let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    serve(options, receiver, thread_listener, thread_stop)
                }));
                if served.is_err() {
                    exit_listener.call(
                        Reply::Exit { code: 1 },
                        ThreadsafeFunctionCallMode::Blocking,
                    );
                }
            })
            .map_err(|error| Error::from_reason(error.to_string()))?;
        Ok(Self {
            jobs: Some(jobs),
            listener,
            stop,
        })
    }

    /// Queues a request: `{ id, sql, params, cached, values, raw, safeIntegers, savepoints }`, or `{ type: "close" }`.
    #[napi]
    pub fn post_message(&self, message: Object) -> Result<()> {
        let Some(jobs) = &self.jobs else {
            return Ok(());
        };
        if message
            .get_named_property::<Option<String>>("type")?
            .as_deref()
            == Some("close")
        {
            let _ = jobs.send(Job::Close);
            return Ok(());
        }
        let params = message.get_named_property::<Object>("params")?;
        let request = Request {
            id: message.get_named_property("id")?,
            sql: message.get_named_property("sql")?,
            params: read_params(&params)?,
            cached: message.get_named_property("cached")?,
            values: message.get_named_property("values")?,
            raw: message.get_named_property("raw")?,
            safe_integers: message.get_named_property("safeIntegers")?,
            savepoints: message.get_named_property("savepoints")?,
        };
        let _ = jobs.send(Job::Run(request));
        Ok(())
    }

    /// Keeps the event loop alive while requests are pending, like `Worker.ref()`.
    #[napi(js_name = "ref")]
    pub fn refer(&self, env: Env) -> Result<()> {
        // SAFETY: the function is live while self holds the Arc; env is the calling environment.
        check_status!(unsafe { sys::napi_ref_threadsafe_function(env.raw(), self.listener.raw()) })
    }

    #[napi]
    pub fn unref(&self, env: Env) -> Result<()> {
        // SAFETY: the function is live while self holds the Arc; env is the calling environment.
        check_status!(unsafe {
            sys::napi_unref_threadsafe_function(env.raw(), self.listener.raw())
        })
    }

    /// Interrupts the running statement and stops the thread once it returns; an `exit` reply follows.
    #[napi]
    pub fn terminate(&mut self) {
        self.stop.terminated.store(true, Ordering::Release);
        if let Some(handle) = self
            .stop
            .interrupt
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
        {
            handle.interrupt();
        }
        self.jobs = None;
    }
}

#[napi(object)]
pub struct CheckpointOptions {
    pub filename: String,
    pub frames: u32,
    pub idle_ms: u32,
}

struct Checkpointer {
    connection: Connection,
}

struct WalState {
    log: i64,
    checkpointed: i64,
}

impl Checkpointer {
    fn open(filename: &str) -> rusqlite::Result<Self> {
        let connection = Connection::open_with_flags(
            filename,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // macOS requires F_FULLFSYNC to flush the drive cache.
        connection
            .execute_batch("PRAGMA busy_timeout = 5000; PRAGMA checkpoint_fullfsync = ON;")?;
        Ok(Self { connection })
    }

    fn wal(&self, mode: &str) -> rusqlite::Result<WalState> {
        let mut statement = self
            .connection
            .prepare_cached(&format!("PRAGMA wal_checkpoint({mode})"))?;
        statement.query_row([], |row| {
            Ok(WalState {
                log: row.get(1)?,
                checkpointed: row.get(2)?,
            })
        })
    }
}

/// Mirrors `checkpointWorkerSource`: copies WAL frames into the database beside the writer's thread.
fn checkpoint(
    options: CheckpointOptions,
    jobs: mpsc::Receiver<()>,
    listener: Arc<ThreadsafeFunction<Checked, (), Checked, Status, false>>,
) {
    let mut checkpointer: Option<Checkpointer> = None;
    let mut idle: Option<std::time::Instant> = None;
    let idle_after = std::time::Duration::from_millis(u64::from(options.idle_ms));
    loop {
        let force = match idle {
            None => match jobs.recv() {
                Ok(()) => false,
                Err(_) => break,
            },
            Some(deadline) => match jobs
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                Ok(()) => false,
                Err(mpsc::RecvTimeoutError::Timeout) => true,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
        };
        idle = None;
        let outcome = (|| -> std::result::Result<WalState, Failure> {
            let current = match &checkpointer {
                Some(current) => current,
                None => checkpointer.insert(
                    Checkpointer::open(&options.filename)
                        .map_err(|error| open_failure(error, &options.filename))?,
                ),
            };
            let before = current.wal("NOOP").map_err(Failure::sqlite)?;
            let mut state = WalState {
                log: before.log,
                checkpointed: before.checkpointed,
            };
            if state.log - state.checkpointed >= i64::from(options.frames)
                || (force && state.log > state.checkpointed)
            {
                current.wal("PASSIVE").map_err(Failure::sqlite)?;
                state = current.wal("NOOP").map_err(Failure::sqlite)?;
            }
            // The WAL restarts only once every frame is checkpointed, so catch up when writes pause.
            // A reader pinning the WAL stops progress; the next write retries instead of a timer loop.
            let progressed = !force || state.checkpointed > before.checkpointed;
            if state.log > state.checkpointed && progressed {
                idle = Some(std::time::Instant::now() + idle_after);
            }
            Ok(state)
        })();
        let reply = match outcome {
            Ok(state) => Checked::State {
                log: state.log,
                checkpointed: state.checkpointed,
            },
            Err(failure) => Checked::Failed(failure.message),
        };
        listener.call(reply, ThreadsafeFunctionCallMode::Blocking);
    }
}

enum Checked {
    State { log: i64, checkpointed: i64 },
    Failed(String),
}

impl ToNapiValue for Checked {
    unsafe fn to_napi_value(raw_env: sys::napi_env, value: Self) -> Result<sys::napi_value> {
        let env = Env::from_raw(raw_env);
        let mut object = Object::new(&env)?;
        match value {
            Checked::State { log, checkpointed } => {
                object.set_named_property("type", "checked")?;
                object.set_named_property("log", log as f64)?;
                object.set_named_property("checkpointed", checkpointed as f64)?;
            }
            Checked::Failed(message) => {
                object.set_named_property("type", "failed")?;
                object.set_named_property("message", message)?;
            }
        }
        // SAFETY: object belongs to this callback's environment.
        unsafe { Object::to_napi_value(raw_env, object) }
    }
}

/// The WAL checkpointer on its own thread, answering the protocol of `checkpointWorkerSource`.
#[napi]
pub struct CheckpointWorker {
    jobs: Option<mpsc::Sender<()>>,
    listener: Arc<ThreadsafeFunction<Checked, (), Checked, Status, false>>,
}

#[napi]
#[allow(private_interfaces)]
impl CheckpointWorker {
    #[napi(constructor)]
    pub fn new(options: CheckpointOptions, on_message: Function<Checked, ()>) -> Result<Self> {
        let listener = Arc::new(
            on_message
                .build_threadsafe_function()
                .callee_handled::<false>()
                .build()?,
        );
        let (jobs, receiver) = mpsc::channel();
        let thread_listener = listener.clone();
        thread::Builder::new()
            .name("ortres-sqlite-checkpoint".to_owned())
            .spawn(move || checkpoint(options, receiver, thread_listener))
            .map_err(|error| Error::from_reason(error.to_string()))?;
        Ok(Self {
            jobs: Some(jobs),
            listener,
        })
    }

    /// Asks for a check after writes, like posting any message to the worker.
    #[napi]
    pub fn post_message(&self, _message: Unknown) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(());
        }
    }

    #[napi(js_name = "ref")]
    pub fn refer(&self, env: Env) -> Result<()> {
        // SAFETY: the function is live while self holds the Arc; env is the calling environment.
        check_status!(unsafe { sys::napi_ref_threadsafe_function(env.raw(), self.listener.raw()) })
    }

    #[napi]
    pub fn unref(&self, env: Env) -> Result<()> {
        // SAFETY: the function is live while self holds the Arc; env is the calling environment.
        check_status!(unsafe {
            sys::napi_unref_threadsafe_function(env.raw(), self.listener.raw())
        })
    }

    /// Stops the thread after the check it is running.
    #[napi]
    pub fn terminate(&mut self) {
        self.jobs = None;
    }
}
