//! Lightweight read-only SQLite wrapper backed by Windows' built-in `winsqlite3.dll`.

use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_NULL: c_int = 5;

const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_URI: c_int = 0x0000_0040;
const SQLITE_OPEN_NOMUTEX: c_int = 0x0000_8000;

#[repr(C)]
struct Sqlite3 {
    _private: [u8; 0],
}

#[repr(C)]
struct Sqlite3Stmt {
    _private: [u8; 0],
}

type FnOpenV2 =
    unsafe extern "system" fn(*const c_char, *mut *mut Sqlite3, c_int, *const c_char) -> c_int;
type FnCloseV2 = unsafe extern "system" fn(*mut Sqlite3) -> c_int;
type FnBusyTimeout = unsafe extern "system" fn(*mut Sqlite3, c_int) -> c_int;
type FnPrepareV2 = unsafe extern "system" fn(
    *mut Sqlite3,
    *const c_char,
    c_int,
    *mut *mut Sqlite3Stmt,
    *mut *const c_char,
) -> c_int;
type FnStep = unsafe extern "system" fn(*mut Sqlite3Stmt) -> c_int;
type FnFinalize = unsafe extern "system" fn(*mut Sqlite3Stmt) -> c_int;
type FnColumnType = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> c_int;
type FnColumnText = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> *const u8;
type FnColumnBytes = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> c_int;
type FnColumnInt64 = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> i64;
type FnColumnDouble = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> c_double;
type FnErrmsg = unsafe extern "system" fn(*mut Sqlite3) -> *const c_char;

struct SqliteApi {
    open_v2: FnOpenV2,
    close_v2: FnCloseV2,
    busy_timeout: FnBusyTimeout,
    prepare_v2: FnPrepareV2,
    step: FnStep,
    finalize: FnFinalize,
    column_type: FnColumnType,
    column_text: FnColumnText,
    column_bytes: FnColumnBytes,
    column_int64: FnColumnInt64,
    column_double: FnColumnDouble,
    errmsg: FnErrmsg,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *const c_void;
}

#[cfg(windows)]
fn load_symbol<T>(module: *mut c_void, name: &[u8]) -> Result<T, String> {
    let ptr = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
    if ptr.is_null() {
        let label = String::from_utf8_lossy(name);
        return Err(format!("winsqlite3 缺少导出符号 {label}"));
    }
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

fn api() -> Result<&'static SqliteApi, String> {
    static API: OnceLock<Result<SqliteApi, String>> = OnceLock::new();
    API.get_or_init(|| {
        #[cfg(windows)]
        {
            let dll: Vec<u16> = "winsqlite3.dll\0".encode_utf16().collect();
            let module = unsafe { LoadLibraryW(dll.as_ptr()) };
            if module.is_null() {
                return Err("系统未找到 winsqlite3.dll".to_owned());
            }
            Ok(SqliteApi {
                open_v2: load_symbol(module, b"sqlite3_open_v2\0")?,
                close_v2: load_symbol(module, b"sqlite3_close_v2\0")?,
                busy_timeout: load_symbol(module, b"sqlite3_busy_timeout\0")?,
                prepare_v2: load_symbol(module, b"sqlite3_prepare_v2\0")?,
                step: load_symbol(module, b"sqlite3_step\0")?,
                finalize: load_symbol(module, b"sqlite3_finalize\0")?,
                column_type: load_symbol(module, b"sqlite3_column_type\0")?,
                column_text: load_symbol(module, b"sqlite3_column_text\0")?,
                column_bytes: load_symbol(module, b"sqlite3_column_bytes\0")?,
                column_int64: load_symbol(module, b"sqlite3_column_int64\0")?,
                column_double: load_symbol(module, b"sqlite3_column_double\0")?,
                errmsg: load_symbol(module, b"sqlite3_errmsg\0")?,
            })
        }
        #[cfg(not(windows))]
        {
            Err("当前平台不支持 winsqlite3".to_owned())
        }
    })
    .as_ref()
    .map_err(Clone::clone)
}

pub struct SqliteDb {
    api: &'static SqliteApi,
    handle: *mut Sqlite3,
}

impl SqliteDb {
    pub fn open_readonly(path: &Path) -> Result<Self, String> {
        if !path.is_file() {
            return Err(format!("数据库不存在: {}", path.display()));
        }
        let uri = path_to_sqlite_uri(path, false);
        Self::open_uri(&uri).or_else(|_| {
            // Fallback to immutable mode if the database directory is read-only.
            let immutable_uri = path_to_sqlite_uri(path, true);
            Self::open_uri(&immutable_uri)
        })
    }

    fn open_uri(uri: &str) -> Result<Self, String> {
        let api = api()?;
        let c_uri = CString::new(uri).map_err(|_| "数据库路径包含无效空字节".to_owned())?;
        let mut handle: *mut Sqlite3 = ptr::null_mut();
        let rc = unsafe {
            (api.open_v2)(
                c_uri.as_ptr(),
                &mut handle,
                SQLITE_OPEN_READONLY | SQLITE_OPEN_URI | SQLITE_OPEN_NOMUTEX,
                ptr::null(),
            )
        };
        if rc != SQLITE_OK || handle.is_null() {
            let msg = if !handle.is_null() {
                let err = unsafe { CStr::from_ptr((api.errmsg)(handle)) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { (api.close_v2)(handle) };
                err
            } else {
                format!("SQLite 打开失败 ({rc})")
            };
            return Err(msg);
        }
        unsafe {
            (api.busy_timeout)(handle, 250);
        }
        Ok(Self { api, handle })
    }

    pub fn query<T, F>(&self, sql: &str, mut map_row: F) -> Result<Vec<T>, String>
    where
        F: FnMut(&Row<'_>) -> T,
    {
        let c_sql = CString::new(sql).map_err(|_| "SQL 语句包含无效空字节".to_owned())?;
        let mut stmt: *mut Sqlite3Stmt = ptr::null_mut();
        let rc = unsafe {
            (self.api.prepare_v2)(self.handle, c_sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        };
        if rc != SQLITE_OK || stmt.is_null() {
            return Err(self.last_error());
        }
        let guard = StmtGuard {
            api: self.api,
            stmt,
        };
        let mut rows = Vec::new();
        loop {
            let step_rc = unsafe { (self.api.step)(guard.stmt) };
            match step_rc {
                SQLITE_ROW => {
                    let row = Row {
                        api: self.api,
                        stmt: guard.stmt,
                    };
                    rows.push(map_row(&row));
                }
                SQLITE_DONE => break,
                _ => return Err(self.last_error()),
            }
        }
        Ok(rows)
    }

    fn last_error(&self) -> String {
        unsafe { CStr::from_ptr((self.api.errmsg)(self.handle)) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for SqliteDb {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.api.close_v2)(self.handle);
            }
        }
    }
}

struct StmtGuard {
    api: &'static SqliteApi,
    stmt: *mut Sqlite3Stmt,
}

impl Drop for StmtGuard {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            unsafe {
                (self.api.finalize)(self.stmt);
            }
        }
    }
}

pub struct Row<'a> {
    api: &'a SqliteApi,
    stmt: *mut Sqlite3Stmt,
}

impl Row<'_> {
    pub fn opt_text(&self, col: i32) -> Option<String> {
        let ty = unsafe { (self.api.column_type)(self.stmt, col) };
        if ty == SQLITE_NULL {
            return None;
        }
        let ptr = unsafe { (self.api.column_text)(self.stmt, col) };
        if ptr.is_null() {
            return Some(String::new());
        }
        let len = unsafe { (self.api.column_bytes)(self.stmt, col) }.max(0) as usize;
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some(String::from_utf8_lossy(slice).into_owned())
    }

    pub fn text(&self, col: i32) -> String {
        self.opt_text(col).unwrap_or_default()
    }

    pub fn opt_i64(&self, col: i32) -> Option<i64> {
        let ty = unsafe { (self.api.column_type)(self.stmt, col) };
        if ty == SQLITE_NULL {
            return None;
        }
        Some(unsafe { (self.api.column_int64)(self.stmt, col) })
    }

    pub fn i64(&self, col: i32) -> i64 {
        self.opt_i64(col).unwrap_or(0)
    }

    pub fn opt_f64(&self, col: i32) -> Option<f64> {
        let ty = unsafe { (self.api.column_type)(self.stmt, col) };
        if ty == SQLITE_NULL {
            return None;
        }
        Some(unsafe { (self.api.column_double)(self.stmt, col) })
    }
}

fn path_to_sqlite_uri(path: &Path, immutable: bool) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 24);
    encoded.push_str("file:///");
    for ch in raw.trim_start_matches('/').chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            ' ' => encoded.push_str("%20"),
            _ => encoded.push(ch),
        }
    }
    encoded.push_str("?mode=ro");
    if immutable {
        encoded.push_str("&immutable=1");
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_windows_path_to_sqlite_uri() {
        let uri = path_to_sqlite_uri(Path::new(r"C:\Users\my user\a#b\test.db"), false);
        assert_eq!(uri, "file:///C:/Users/my%20user/a%23b/test.db?mode=ro");
    }

    #[cfg(windows)]
    #[test]
    fn loads_winsqlite3_and_runs_query() {
        let db = SqliteDb::open_uri("file::memory:?mode=memory").unwrap();
        let values = db
            .query("SELECT 42, 'orbit', NULL, 3.5", |row| {
                (row.i64(0), row.text(1), row.opt_text(2), row.opt_f64(3))
            })
            .unwrap();
        assert_eq!(values, vec![(42, "orbit".to_owned(), None, Some(3.5))]);
    }
}
