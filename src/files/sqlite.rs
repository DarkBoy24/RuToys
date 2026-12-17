//! SQLite fallback file index backed by the in-box `winsqlite3.dll`.
//!
//! No external crate is required: the few SQLite C functions needed are declared directly.
//! All SQL executed here is fixed and uses bound parameters; user input is never
//! interpolated into SQL text. The index is stored in WAL mode so queries can run while a
//! background scan is committing.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::files::config::{FileIndexConfig, path_key};
use crate::search::cancellation::CancellationToken;
use crate::search::query::normalize;
use crate::search::ranking;
use crate::utils::local_app_dir;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;
const SQLITE_BUSY_TIMEOUT_MS: c_int = 2_000;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS file_entries (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    name_lower TEXT NOT NULL COLLATE NOCASE,
    parent TEXT NOT NULL,
    is_dir INTEGER NOT NULL,
    size INTEGER NOT NULL,
    modified INTEGER NOT NULL,
    ext TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_file_entries_name_lower ON file_entries(name_lower);
CREATE INDEX IF NOT EXISTS idx_file_entries_parent ON file_entries(parent);
PRAGMA user_version = 1;
"#;

#[repr(C)]
struct sqlite3 {
    _private: [u8; 0],
}

#[repr(C)]
struct sqlite3_stmt {
    _private: [u8; 0],
}

type SqliteDestructor = Option<unsafe extern "C" fn(*mut c_void)>;

#[link(name = "winsqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        pp_db: *mut *mut sqlite3,
        flags: c_int,
        z_vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut sqlite3) -> c_int;
    fn sqlite3_busy_timeout(db: *mut sqlite3, ms: c_int) -> c_int;
    fn sqlite3_exec(
        db: *mut sqlite3,
        sql: *const c_char,
        callback: Option<
            unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int,
        >,
        arg: *mut c_void,
        errmsg: *mut *mut c_char,
    ) -> c_int;
    fn sqlite3_free(ptr: *mut c_void);
    fn sqlite3_prepare_v2(
        db: *mut sqlite3,
        z_sql: *const c_char,
        n_byte: c_int,
        pp_stmt: *mut *mut sqlite3_stmt,
        pz_tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut sqlite3_stmt,
        index: c_int,
        text: *const c_char,
        n: c_int,
        destructor: SqliteDestructor,
    ) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut sqlite3_stmt, index: c_int, value: i64) -> c_int;
    fn sqlite3_step(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_reset(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_finalize(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_column_text(stmt: *mut sqlite3_stmt, col: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: *mut sqlite3_stmt, col: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut sqlite3_stmt, col: c_int) -> i64;
    fn sqlite3_errmsg(db: *mut sqlite3) -> *const c_char;
}

fn sqlite_transient() -> SqliteDestructor {
    // SQLITE_TRANSIENT is defined as ((sqlite3_destructor_type)-1).
    unsafe { std::mem::transmute::<isize, SqliteDestructor>(-1) }
}

struct Connection {
    db: *mut sqlite3,
}

impl Connection {
    fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create index directory: {err}"))?;
        }
        let path_text = path
            .to_str()
            .ok_or_else(|| "index path is not valid UTF-8".to_string())?;
        let c_path = CString::new(path_text).map_err(|_| "index path contains NUL".to_string())?;
        let mut db: *mut sqlite3 = std::ptr::null_mut();
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX;
        let rc = unsafe { sqlite3_open_v2(c_path.as_ptr(), &raw mut db, flags, std::ptr::null()) };
        if rc != SQLITE_OK || db.is_null() {
            let message = if db.is_null() {
                format!("sqlite3_open_v2 failed with code {rc}")
            } else {
                let msg = unsafe { error_from_db(db) };
                unsafe {
                    let _ = sqlite3_close(db);
                }
                msg
            };
            return Err(message);
        }
        let conn = Self { db };
        unsafe {
            let _ = sqlite3_busy_timeout(conn.db, SQLITE_BUSY_TIMEOUT_MS);
        }
        conn.exec("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        conn.exec(SCHEMA_SQL)?;
        Ok(conn)
    }

    fn exec(&self, sql: &str) -> Result<(), String> {
        let c_sql = CString::new(sql).map_err(|_| "SQL contains NUL".to_string())?;
        let mut errmsg: *mut c_char = std::ptr::null_mut();
        let rc = unsafe {
            sqlite3_exec(
                self.db,
                c_sql.as_ptr(),
                None,
                std::ptr::null_mut(),
                &raw mut errmsg,
            )
        };
        if rc == SQLITE_OK {
            Ok(())
        } else {
            let message = if errmsg.is_null() {
                unsafe { error_from_db(self.db) }
            } else {
                let text = unsafe { CStr::from_ptr(errmsg) }
                    .to_string_lossy()
                    .into_owned();
                unsafe {
                    sqlite3_free(errmsg.cast());
                }
                text
            };
            Err(format!("sqlite error ({rc}): {message}"))
        }
    }

    fn prepare<'a>(&'a self, sql: &str) -> Result<Statement<'a>, String> {
        let c_sql = CString::new(sql).map_err(|_| "SQL contains NUL".to_string())?;
        let mut stmt: *mut sqlite3_stmt = std::ptr::null_mut();
        let rc = unsafe {
            sqlite3_prepare_v2(
                self.db,
                c_sql.as_ptr(),
                -1,
                &raw mut stmt,
                std::ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK || stmt.is_null() {
            let message = unsafe { error_from_db(self.db) };
            if !stmt.is_null() {
                unsafe {
                    let _ = sqlite3_finalize(stmt);
                }
            }
            return Err(format!("sqlite prepare error ({rc}): {message}"));
        }
        Ok(Statement {
            stmt,
            _marker: std::marker::PhantomData,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.db.is_null() {
            unsafe {
                let _ = sqlite3_close(self.db);
            }
            self.db = std::ptr::null_mut();
        }
    }
}

unsafe fn error_from_db(db: *mut sqlite3) -> String {
    unsafe {
        let ptr = sqlite3_errmsg(db);
        if ptr.is_null() {
            "unknown sqlite error".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

struct Statement<'a> {
    stmt: *mut sqlite3_stmt,
    _marker: std::marker::PhantomData<&'a Connection>,
}

impl Statement<'_> {
    fn bind_text(&mut self, index: i32, value: &str) -> Result<(), String> {
        let bytes = value.as_bytes();
        let len = c_int::try_from(bytes.len()).unwrap_or(c_int::MAX);
        let rc = unsafe {
            sqlite3_bind_text(
                self.stmt,
                index,
                bytes.as_ptr().cast::<c_char>(),
                len,
                sqlite_transient(),
            )
        };
        if rc == SQLITE_OK {
            Ok(())
        } else {
            Err(format!("sqlite bind_text error ({rc})"))
        }
    }

    fn bind_i64(&mut self, index: i32, value: i64) -> Result<(), String> {
        let rc = unsafe { sqlite3_bind_int64(self.stmt, index, value) };
        if rc == SQLITE_OK {
            Ok(())
        } else {
            Err(format!("sqlite bind_int64 error ({rc})"))
        }
    }

    /// Returns true when a row is available, false when the statement is done.
    fn step(&mut self) -> Result<bool, String> {
        let rc = unsafe { sqlite3_step(self.stmt) };
        match rc {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            other => Err(format!("sqlite step error ({other})")),
        }
    }

    fn reset(&mut self) -> Result<(), String> {
        let rc = unsafe { sqlite3_reset(self.stmt) };
        if rc == SQLITE_OK {
            Ok(())
        } else {
            Err(format!("sqlite reset error ({rc})"))
        }
    }

    fn column_text(&self, col: i32) -> String {
        unsafe {
            let ptr = sqlite3_column_text(self.stmt, col);
            if ptr.is_null() {
                return String::new();
            }
            let len = sqlite3_column_bytes(self.stmt, col).max(0) as usize;
            let bytes = std::slice::from_raw_parts(ptr, len);
            String::from_utf8_lossy(bytes).into_owned()
        }
    }

    fn column_i64(&self, col: i32) -> i64 {
        unsafe { sqlite3_column_int64(self.stmt, col) }
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            unsafe {
                let _ = sqlite3_finalize(self.stmt);
            }
            self.stmt = std::ptr::null_mut();
        }
    }
}

/// One file or directory match returned by the SQLite fallback index.
#[derive(Debug, Clone, PartialEq)]
pub struct FileHit {
    pub path: PathBuf,
    pub name: String,
    pub parent: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    pub score: f32,
}

/// Per-scan counters returned by [`FileIndex::reindex`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexReport {
    pub scanned: usize,
    pub upserted: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub skipped: usize,
    pub truncated: bool,
}

/// Stored index statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexStats {
    pub files: u64,
    pub dirs: u64,
    pub db_size_bytes: u64,
}

/// Why an index scan did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexError {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("indexing cancelled"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for IndexError {}

/// Persistent SQLite fallback index. Cheap to clone; each operation opens its own connection
/// so scans and searches can overlap safely (WAL mode).
#[derive(Debug, Clone)]
pub struct FileIndex {
    db_path: PathBuf,
}

impl FileIndex {
    pub fn new(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    pub fn default_path() -> PathBuf {
        local_app_dir().join("rutoys.db")
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Rebuilds/updates entries under the configured roots incrementally.
    ///
    /// Entries whose modification time and size are unchanged are left untouched. Entries
    /// under the configured roots that no longer exist are removed. The scan is bounded by
    /// `max_entries`, never follows reparse points (symlinks/junctions), and stops promptly
    /// when `cancel` is triggered (leaving the previous index snapshot intact).
    pub fn reindex(
        &self,
        config: &FileIndexConfig,
        cancel: &CancellationToken,
    ) -> Result<IndexReport, IndexError> {
        if cancel.is_cancelled() {
            return Err(IndexError::Cancelled);
        }
        if config.roots.is_empty() {
            return Ok(IndexReport::default());
        }
        let conn = Connection::open(&self.db_path).map_err(IndexError::Failed)?;
        let existing = load_existing_metadata(&conn).map_err(IndexError::Failed)?;
        conn.exec("BEGIN IMMEDIATE").map_err(IndexError::Failed)?;

        let result = self.scan_into(&conn, config, cancel, &existing);
        match result {
            Ok(report) => {
                conn.exec("COMMIT").map_err(IndexError::Failed)?;
                Ok(report)
            }
            Err(err) => {
                let _ = conn.exec("ROLLBACK");
                Err(err)
            }
        }
    }

    fn scan_into(
        &self,
        conn: &Connection,
        config: &FileIndexConfig,
        cancel: &CancellationToken,
        existing: &HashMap<String, ExistingMeta>,
    ) -> Result<IndexReport, IndexError> {
        let mut report = IndexReport::default();
        let mut seen: HashSet<String> = HashSet::new();
        let mut visited_dirs: HashSet<String> = HashSet::new();
        let root_keys: Vec<String> = config
            .roots
            .iter()
            .filter_map(|root| path_key(root))
            .collect();

        // Prepare statements once for the whole scan.
        let mut insert_stmt = conn
            .prepare(
                "INSERT INTO file_entries \
             (path, path_key, name, name_lower, parent, is_dir, size, modified, ext) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT(path_key) DO UPDATE SET \
             path=excluded.path, name=excluded.name, name_lower=excluded.name_lower, \
             parent=excluded.parent, is_dir=excluded.is_dir, size=excluded.size, \
             modified=excluded.modified, ext=excluded.ext",
            )
            .map_err(IndexError::Failed)?;

        for root in &config.roots {
            let root_meta = match fs::symlink_metadata(root) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            if !root_meta.is_dir() {
                continue;
            }
            if let Some(key) = path_key(root) {
                visited_dirs.insert(key);
            }
            let mut stack: Vec<(PathBuf, usize)> = vec![(root.clone(), 0)];
            while let Some((dir, depth)) = stack.pop() {
                if cancel.is_cancelled() {
                    return Err(IndexError::Cancelled);
                }
                let read_dir = match fs::read_dir(&dir) {
                    Ok(iter) => iter,
                    Err(_) => continue,
                };
                let mut children: Vec<fs::DirEntry> = read_dir.filter_map(Result::ok).collect();
                children.sort_by_key(|entry| entry.file_name());
                for entry in children {
                    if cancel.is_cancelled() {
                        return Err(IndexError::Cancelled);
                    }
                    if report.scanned >= config.max_entries {
                        report.truncated = true;
                        break;
                    }
                    let path = entry.path();
                    let Ok(meta) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    // Never follow symlinks, junctions or other reparse points.
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        report.skipped += 1;
                        continue;
                    }
                    let is_dir = meta.is_dir();
                    if !is_dir && !meta.is_file() {
                        report.skipped += 1;
                        continue;
                    }
                    if is_dir {
                        if config.is_excluded_dir(&path) {
                            report.skipped += 1;
                            continue;
                        }
                        // Canonical-path loop protection for directory trees that alias
                        // each other without a reparse point.
                        if let Some(dir_key) = path_key(&path) {
                            if !visited_dirs.insert(dir_key) {
                                report.skipped += 1;
                                continue;
                            }
                        }
                    } else if config.is_excluded_extension(&path) {
                        report.skipped += 1;
                        continue;
                    }
                    let Some(name) = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string)
                    else {
                        report.skipped += 1;
                        continue;
                    };
                    let Some(key) = path_key(&path) else {
                        report.skipped += 1;
                        continue;
                    };
                    let size = if is_dir { 0 } else { meta.len() as i64 };
                    // Directory timestamps change whenever a child is added or removed; child
                    // entries are tracked individually, so directories stay stable in the index.
                    let modified = if is_dir { 0 } else { unix_modified(&meta) };
                    report.scanned += 1;
                    seen.insert(key.clone());

                    let unchanged = existing.get(&key).is_some_and(|old| {
                        old.modified == modified && old.size == size && old.is_dir == is_dir
                    });
                    if unchanged {
                        report.unchanged += 1;
                    } else {
                        let parent = path
                            .parent()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let name_lower = normalize(&name);
                        let ext = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.to_ascii_lowercase())
                            .unwrap_or_default();
                        let path_text = path.to_string_lossy();
                        write_entry(
                            &mut insert_stmt,
                            &path_text,
                            &key,
                            &name,
                            &name_lower,
                            &parent,
                            is_dir,
                            size,
                            modified,
                            &ext,
                        )
                        .map_err(IndexError::Failed)?;
                        report.upserted += 1;
                    }
                    // Schedule descent for subdirectories within max_depth.
                    if is_dir && depth < config.max_depth {
                        stack.push((path, depth + 1));
                    }
                }
                if report.truncated {
                    break;
                }
            }
            if report.truncated {
                break;
            }
        }

        // Remove stale entries under configured roots.
        if !report.truncated {
            let mut delete_stmt = conn
                .prepare("DELETE FROM file_entries WHERE path_key = ?1")
                .map_err(IndexError::Failed)?;
            for key in existing.keys() {
                if seen.contains(key) {
                    continue;
                }
                if root_keys.iter().any(|root| key_under_root(key, root)) {
                    delete_stmt.bind_text(1, key).map_err(IndexError::Failed)?;
                    let _ = delete_stmt.step().map_err(IndexError::Failed)?;
                    delete_stmt.reset().map_err(IndexError::Failed)?;
                    report.removed += 1;
                }
            }
        }

        Ok(report)
    }

    /// Queries the SQLite fallback index with bound parameters.
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<Vec<FileHit>, IndexError> {
        if limit == 0 || cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let normalized = normalize(query);
        let tokens: Vec<&str> = normalized.split_whitespace().collect();
        let Some(first_token) = tokens.first() else {
            return Ok(Vec::new());
        };
        if !self.db_path.exists() {
            return Ok(Vec::new());
        }
        let conn = Connection::open(&self.db_path).map_err(IndexError::Failed)?;

        let mut candidates: Vec<FileHit> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let candidate_cap = (limit * 24).clamp(64, 400);

        // Fast path: indexed prefix lookup on the first token.
        let prefix_pattern = format!("{}%", escape_like(first_token));
        collect_candidates(
            &conn,
            "SELECT path, name, parent, is_dir, size, modified FROM file_entries \
             WHERE name_lower LIKE ?1 ESCAPE '\\' ORDER BY modified DESC LIMIT ?2",
            &prefix_pattern,
            candidate_cap,
            cancel,
            &mut candidates,
            &mut seen,
        )?;

        // Widen with a substring scan only if the prefix pass did not fill the candidate pool.
        if candidates.len() < candidate_cap {
            let contains_pattern = format!("%{}%", escape_like(first_token));
            collect_candidates(
                &conn,
                "SELECT path, name, parent, is_dir, size, modified FROM file_entries \
                 WHERE name_lower LIKE ?1 ESCAPE '\\' ORDER BY modified DESC LIMIT ?2",
                &contains_pattern,
                candidate_cap,
                cancel,
                &mut candidates,
                &mut seen,
            )?;
        }

        let mut scored: Vec<FileHit> = Vec::new();
        for hit in candidates {
            if cancel.is_cancelled() {
                return Ok(Vec::new());
            }
            let name_norm = normalize(&hit.name);
            let name_score = ranking::best_score(&normalized, &name_norm);
            let score = match name_score {
                Some(score) => score,
                None => {
                    let path_norm = normalize(&hit.path.to_string_lossy());
                    match ranking::best_score(&normalized, &path_norm) {
                        Some(score) => score * 0.78,
                        None => continue,
                    }
                }
            };
            // Require every token to appear somewhere in name or path for precision.
            let parent_norm = normalize(&hit.parent.to_string_lossy());
            let combined = format!("{name_norm} {parent_norm}");
            if tokens.iter().any(|token| {
                !combined.contains(token) && ranking::fuzzy_score(token, &name_norm).is_none()
            }) {
                continue;
            }
            let mut hit = hit;
            hit.score = score.clamp(0.0, 1.0);
            scored.push(hit);
        }

        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.modified.cmp(&a.modified))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.path.cmp(&b.path))
        });
        scored.truncate(limit);
        Ok(scored)
    }

    /// Returns current row counts and on-disk database size.
    pub fn stats(&self) -> Result<IndexStats, IndexError> {
        if !self.db_path.exists() {
            return Ok(IndexStats::default());
        }
        let conn = Connection::open(&self.db_path).map_err(IndexError::Failed)?;
        let mut stmt = conn
            .prepare("SELECT is_dir, COUNT(*) FROM file_entries GROUP BY is_dir")
            .map_err(IndexError::Failed)?;
        let mut stats = IndexStats::default();
        while stmt.step().map_err(IndexError::Failed)? {
            let is_dir = stmt.column_i64(0) != 0;
            let count = stmt.column_i64(1).max(0) as u64;
            if is_dir {
                stats.dirs = count;
            } else {
                stats.files = count;
            }
        }
        stats.db_size_bytes = fs::metadata(&self.db_path).map(|m| m.len()).unwrap_or(0);
        Ok(stats)
    }
}

#[derive(Debug, Clone, Copy)]
struct ExistingMeta {
    modified: i64,
    size: i64,
    is_dir: bool,
}

fn load_existing_metadata(conn: &Connection) -> Result<HashMap<String, ExistingMeta>, String> {
    let mut stmt = conn.prepare("SELECT path_key, modified, size, is_dir FROM file_entries")?;
    let mut map = HashMap::new();
    while stmt.step()? {
        let key = stmt.column_text(0);
        let meta = ExistingMeta {
            modified: stmt.column_i64(1),
            size: stmt.column_i64(2),
            is_dir: stmt.column_i64(3) != 0,
        };
        map.insert(key, meta);
    }
    Ok(map)
}

#[allow(clippy::too_many_arguments)]
fn write_entry(
    stmt: &mut Statement<'_>,
    path: &str,
    path_key: &str,
    name: &str,
    name_lower: &str,
    parent: &str,
    is_dir: bool,
    size: i64,
    modified: i64,
    ext: &str,
) -> Result<(), String> {
    stmt.bind_text(1, path)?;
    stmt.bind_text(2, path_key)?;
    stmt.bind_text(3, name)?;
    stmt.bind_text(4, name_lower)?;
    stmt.bind_text(5, parent)?;
    stmt.bind_i64(6, i64::from(is_dir))?;
    stmt.bind_i64(7, size)?;
    stmt.bind_i64(8, modified)?;
    stmt.bind_text(9, ext)?;
    let _ = stmt.step()?;
    stmt.reset()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_candidates(
    conn: &Connection,
    sql: &str,
    pattern: &str,
    limit: usize,
    cancel: &CancellationToken,
    out: &mut Vec<FileHit>,
    seen: &mut HashSet<String>,
) -> Result<(), IndexError> {
    let mut stmt = conn.prepare(sql).map_err(IndexError::Failed)?;
    stmt.bind_text(1, pattern).map_err(IndexError::Failed)?;
    stmt.bind_i64(2, limit as i64).map_err(IndexError::Failed)?;
    while stmt.step().map_err(IndexError::Failed)? {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let path = PathBuf::from(stmt.column_text(0));
        let key = path.to_string_lossy().to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let name = stmt.column_text(1);
        let parent = PathBuf::from(stmt.column_text(2));
        let is_dir = stmt.column_i64(3) != 0;
        let size = stmt.column_i64(4).max(0) as u64;
        let modified = stmt.column_i64(5);
        out.push(FileHit {
            path,
            name,
            parent,
            is_dir,
            size,
            modified,
            score: 0.0,
        });
    }
    Ok(())
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for ch in input.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn unix_modified(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
        })
}

fn key_under_root(key: &str, root_key: &str) -> bool {
    let trimmed = if root_key.len() > 3 {
        root_key.trim_end_matches('\\')
    } else {
        root_key
    };
    let mut prefix = trimmed.to_string();
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    key.starts_with(&prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "rutoys_files_sqlite_{label}_{}_{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(fs::canonicalize(&dir).unwrap())
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_index(dir: &TempDir) -> FileIndex {
        FileIndex::new(dir.0.join("rutoys.db"))
    }

    #[test]
    fn indexes_incrementally_and_removes_deleted_entries() {
        let dir = TempDir::new("incremental");
        let root = dir.0.join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("Report Final.pdf"), b"hello").unwrap();
        fs::write(root.join("sub").join("budget.xlsx"), b"123456").unwrap();
        fs::write(root.join("notes.tmp"), b"skip me").unwrap();

        let index = test_index(&dir);
        let mut config = FileIndexConfig::for_roots(vec![root.clone()]);
        config.excluded_extensions = vec!["tmp".to_string()];
        let cancel = CancellationToken::new();

        let report = index.reindex(&config, &cancel).unwrap();
        assert_eq!(
            report.scanned, 3,
            "sub, Report Final.pdf and sub/budget.xlsx"
        );
        assert_eq!(report.upserted, 3);
        assert_eq!(report.unchanged, 0);
        assert_eq!(report.removed, 0);
        assert_eq!(report.skipped, 1, "notes.tmp is excluded");
        assert!(!report.truncated);

        let stats = index.stats().unwrap();
        assert_eq!(stats.files, 2);
        assert_eq!(stats.dirs, 1);

        // Second scan without changes: nothing rewritten.
        let report = index.reindex(&config, &cancel).unwrap();
        assert_eq!(report.upserted, 0);
        assert_eq!(report.unchanged, 3);
        assert_eq!(report.removed, 0);

        // Modify one file, delete another.
        fs::write(root.join("Report Final.pdf"), b"hello world, longer").unwrap();
        fs::remove_file(root.join("sub").join("budget.xlsx")).unwrap();
        let report = index.reindex(&config, &cancel).unwrap();
        assert_eq!(report.upserted, 1);
        assert_eq!(report.removed, 1);
        assert_eq!(report.unchanged, 1);

        // Search matches file name case-insensitively and by prefix.
        let hits = index.search("report", 8, &cancel).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "Report Final.pdf");
        assert!(hits[0].score > 0.75);
        assert!(index.search("budget", 8, &cancel).unwrap().is_empty());
        assert!(index.search("   ", 8, &cancel).unwrap().is_empty());
    }

    #[test]
    fn respects_depth_entry_caps_and_cancellation() {
        let dir = TempDir::new("caps");
        let root = dir.0.join("root");
        fs::create_dir_all(root.join("a").join("b").join("c")).unwrap();
        fs::write(root.join("top.txt"), b"1").unwrap();
        fs::write(root.join("a").join("mid.txt"), b"1").unwrap();
        fs::write(root.join("a").join("b").join("deep.txt"), b"1").unwrap();
        fs::write(root.join("a").join("b").join("c").join("deeper.txt"), b"1").unwrap();

        let index = test_index(&dir);
        let cancel = CancellationToken::new();
        let mut config = FileIndexConfig::for_roots(vec![root.clone()]);
        config.max_depth = 1;
        config.max_entries = 100;
        index.reindex(&config, &cancel).unwrap();
        let hits = index.search("deep", 8, &cancel).unwrap();
        assert!(hits.is_empty(), "max_depth=1 must not descend into a/b");

        config.max_depth = 5;
        config.max_entries = 2;
        let report = index.reindex(&config, &cancel).unwrap();
        assert!(report.truncated);
        assert_eq!(report.scanned, 2);
        // Truncated scans do not remove existing rows outside the partial scan.
        let stats = index.stats().unwrap();
        assert!(stats.files + stats.dirs >= 2);

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert_eq!(
            index.reindex(&config, &cancelled),
            Err(IndexError::Cancelled)
        );
        assert!(index.search("deep", 8, &cancelled).unwrap().is_empty());
    }

    #[test]
    fn skips_excluded_subtrees_and_handles_unicode_names() {
        let dir = TempDir::new("excluded");
        let root = dir.0.join("root");
        fs::create_dir_all(root.join("skip").join("inner")).unwrap();
        fs::write(root.join("skip").join("inner").join("hidden.txt"), b"x").unwrap();
        fs::write(root.join("Café résumé.txt"), b"x").unwrap();

        let index = test_index(&dir);
        let mut config = FileIndexConfig::for_roots(vec![root.clone()]);
        config.excluded_dirs = vec![root.join("skip")];
        let cancel = CancellationToken::new();
        index.reindex(&config, &cancel).unwrap();

        assert!(index.search("hidden", 8, &cancel).unwrap().is_empty());
        let hits = index.search("café", 8, &cancel).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "Café résumé.txt");
    }
}
