use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use libc::c_char;
use log::debug;
#[cfg(debug_assertions)]
use log::warn;
use rusqlite::{Connection, OpenFlags};
use tokio::io::unix::AsyncFd;

use common::logcfg::log_level;
use common::lazy::Lazy;

const SYSTEM_UID: libc::uid_t = 1000;
const PARASITIC_PACKAGE: &str = "com.android.shell";

/// 管理器包名。换载荷之后必须两个都认：
///   * `org.matrix.vector.manager` —— JingMatrix/Vector 2.2（当前载荷）；
///   * `org.lsposed.manager`        —— LSPosed 7954（上一版）。
///
/// 这个常量决定 `check_process()` 的返回值，而它在 `loader/userspace/src/loader.rs:1209`
/// 直接决定「注不注入」：写错 = 管理器进程被 `filtered out` = 界面永远显示"未激活"。
const MANAGER_PACKAGES: [&str; 2] = ["org.matrix.vector.manager", "org.lsposed.manager"];

const PER_USER_RANGE: libc::uid_t = 100000;

const DATABASE: &str = "/data/adb/lspd/config/modules_config.db";

const SQL_LEGACY: &str = "
SELECT DISTINCT s.app_pkg_name, s.user_id
FROM scope s
INNER JOIN modules m ON s.mid = m.mid
WHERE m.enabled = 1
";

const SQL_V22: &str = "
SELECT DISTINCT s.app_pkg_name, s.user_id
FROM scope s
INNER JOIN modules_state m
  ON s.module_pkg_name = m.module_pkg_name AND s.user_id = m.user_id
WHERE m.enabled = 1
";

fn has_modules_state_table(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='modules_state' LIMIT 1",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

#[derive(Debug, Eq, PartialEq, Hash)]
struct ScopeInfo {
    pkg: String,
    user: libc::uid_t
}

struct ScopeMonitor {
    database: String,
    conn: Option<Connection>
}

impl ScopeMonitor {
    fn new(database: &str) -> Self {
        Self {
            database: database.into(),
            conn: None
        }
    }

    fn read_scope(&mut self) -> Result<Vec<ScopeInfo>> {
        let res = try {
            if self.conn.is_none() {
                let conn = Connection::open_with_flags(
                    &self.database,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
                )?;
                let _ = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
                self.conn.replace(conn);
            }

            let conn = self.conn.as_ref().unwrap();

            let sql = if has_modules_state_table(conn) {
                SQL_V22
            } else {
                SQL_LEGACY
            };
            let mut cursor = conn.prepare(sql)?;
            let scope = cursor.query_map([], |row| {
                Ok(ScopeInfo { pkg: row.get(0)?, user: row.get(1)? })
            })?;

            scope.flatten().collect()
        };

        #[cfg(debug_assertions)]
        if let Err(err) = &res {
            warn!("failed to load database: {err}");
        }

        res
    }
}

static INIT_LOGGER: Lazy<()> = Lazy::new(|| {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log_level())
            .with_tag("ZLoader-LSPosed")
    );
}) ;

static G_SCOPE: Lazy<Mutex<HashSet<ScopeInfo>>> = Lazy::new(|| {
    let mut set = HashSet::new();
    if let Ok(scope) = ScopeMonitor::new(DATABASE).read_scope() {
        set.extend(scope);
    }
    Mutex::new(set)
});

/// 在首次 check_process 之前同步装载一次作用域，避免首批 fork 看不到 DB 里的包。
pub fn init_scope() {
    let _ = &*G_SCOPE;
}

fn refresh_scope() {
    match ScopeMonitor::new(DATABASE).read_scope() {
        Ok(scope) => {
            let mut lock = G_SCOPE.lock().unwrap_or_else(|e| e.into_inner());
            lock.clear();
            lock.extend(scope);
            debug!("scope refreshed: {} entries", lock.len());
        }
        Err(err) => debug!("scope refresh skipped: {err}"),
    }
}

/// v0.5.9-R2：把 LSPosed DB 监听从独立线程搬到 current_thread 运行时。
/// 主线程用 AsyncFd 等 inotify fd，事件到达后防抖 800ms 再同步读一次 SQLite；
/// 不再常驻 `io-scope`，也不再让 zloader 稳态多一条线程。
pub async fn scope_monitor_loop() -> Result<()> {
    let dir = Path::new(DATABASE)
        .parent()
        .context("DATABASE has no parent")?;
    let cdir = CString::new(dir.to_string_lossy().as_bytes())?;
    let raw_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if raw_fd < 0 {
        bail!("inotify_init1: {}", std::io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let wd = unsafe {
        libc::inotify_add_watch(
            fd.as_raw_fd(),
            cdir.as_ptr(),
            libc::IN_MODIFY | libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE,
        )
    };
    if wd < 0 {
        bail!("inotify_add_watch {}: {}", dir.display(), std::io::Error::last_os_error());
    }
    let async_fd = AsyncFd::new(fd)?;
    let mut buf = [0u8; 4096];
    loop {
        let mut guard = async_fd.readable().await?;
        let n = unsafe {
            libc::read(
                guard.get_ref().as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
            )
        };
        guard.clear_ready();
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                continue;
            }
            bail!("inotify read: {err}");
        }
        if n == 0 {
            continue;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        refresh_scope();
    }
}

/// v0.6.4-121：Android 隔离进程（99000..99999）与 app_zygote 派生隔离区间
/// （90000..98999）统一归类。此判定必须在任何 mmap / memfd / ptrace 之前执行，
/// 命中即零接触放行，避免给非目标进程留下注入痕迹。
pub fn is_isolated_or_app_zygote(uid: u32) -> bool {
    const FIRST_ISOLATED_UID: u32 = 99_000;
    const LAST_ISOLATED_UID: u32 = 99_999;
    const FIRST_APP_ZYGOTE_ISOLATED_UID: u32 = 90_000;
    let app_id = uid % PER_USER_RANGE;
    let _ = FIRST_ISOLATED_UID;
    (FIRST_APP_ZYGOTE_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&app_id)
}

fn whitelist_match(uid: u32, pkg: &str) -> bool {
    let user = uid / PER_USER_RANGE;
    let lock = G_SCOPE.lock().unwrap_or_else(|e| e.into_inner());
    lock.contains(&ScopeInfo { pkg: pkg.into(), user })
}

/// v0.6.4-121 零接触前置过滤：在 mmap / memfd / ptrace 之前决定是否进入注入。
///
/// * system_server（uid 1000）与 LSPosed 管理器 / shell 寄生模式保持既有兼容；
/// * uid < 10000 的其他系统服务拒绝；
/// * isolatedProcess / app_zygote 的 UID 区间无条件拒绝；
/// * 其余普通 App 只有命中内存作用域哈希表才允许继续。
pub fn zloader_should_inject(uid: u32, pkg: Option<&str>) -> bool {
    if uid == SYSTEM_UID {
        return true;
    }
    if is_isolated_or_app_zygote(uid) {
        return false;
    }
    if let Some(p) = pkg {
        if (p == PARASITIC_PACKAGE && uid == 2000) || MANAGER_PACKAGES.contains(&p) {
            return true;
        }
    }
    if uid < 10_000 {
        return false;
    }
    match pkg {
        Some(p) if !p.is_empty() => whitelist_match(uid, p),
        _ => false,
    }
}

#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "C" fn check_process(uid: libc::uid_t, pkg: *const c_char, _name: *const c_char) -> bool {
    let _ = &*INIT_LOGGER;
    let _ = &*G_SCOPE;

    if uid == SYSTEM_UID {
        return true;
    }
    let pkg_text = if pkg.is_null() {
        None
    } else {
        // 非 UTF-8 包名（理论上只有畸形包）绝不能 panic —— 目标 App 正在
        // 这个进程里 fork，一次 panic 就是它启动即崩。判不了就不注入。
        match (unsafe { CStr::from_ptr(pkg) }).to_str() {
            Ok(v) => Some(v),
            Err(_) => return false,
        }
    };
    if is_isolated_or_app_zygote(uid) {
        crate::monitor::note_isolated_skip_event(
            0, uid, pkg_text.unwrap_or(""), "isolated_or_app_zygote_zero_touch",
        );
        return false;
    }
    zloader_should_inject(uid, pkg_text)
}

// ---------------- v0.6.4-123：Scope Dry-Run ----------------

#[derive(Clone, Debug, Default)]
pub struct ScopeTable {
    /// (module_id, scope entries). `None` 表示模块没有作用域文件 → 全应用生效。
    pub modules: Vec<(String, Option<Vec<String>>)>,
    pub allow_entries: Vec<String>,
    pub umount_mode: String,
    pub umount_entries: Vec<String>,
    pub umount_uids: Vec<u32>,
    pub umount_excluded_uids: Vec<u32>,
}

fn scope_entries_from_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !out.iter().any(|x| x == line) {
            out.push(line.to_string());
        }
    }
    out
}

fn scope_entry_list_matches(entries: &[String], uid: u32, pkg: &str) -> bool {
    let mut saw_explicit_none = false;
    for e in entries {
        let t = e.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t == "*" {
            return true;
        }
        if t == "@none" {
            saw_explicit_none = true;
            continue;
        }
        if t == "system_server" || t == "uid:1000" {
            if uid == 1000 {
                return true;
            }
            continue;
        }
        if let Some(n) = t.strip_prefix("uid:") {
            if n.parse::<u32>().ok() == Some(uid) {
                return true;
            }
            continue;
        }
        if !pkg.is_empty() && t == pkg {
            return true;
        }
    }
    let _ = saw_explicit_none;
    false
}

fn valid_scope_module_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && id != ".."
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn read_umount_entries_file(path: &Path) -> Vec<String> {
    scope_entries_from_text(&std::fs::read_to_string(path).unwrap_or_default())
}

/// 从 `$VARDIR` 组装 Dry-Run 所需的只读作用域快照（不触碰 eBPF/内存策略页）。
pub fn load_scope_table(vd: &Path) -> ScopeTable {
    let mut table = ScopeTable::default();
    table.allow_entries = scope_entries_from_text(
        &std::fs::read_to_string(vd.join("allow.list")).unwrap_or_default(),
    );

    let mut enabled: Vec<String> = Vec::new();
    for raw in std::fs::read_to_string(vd.join("enabled_modules.list")).unwrap_or_default().lines() {
        let id = raw.trim();
        if !id.is_empty() && !id.starts_with('#') && valid_scope_module_id(id)
            && !enabled.iter().any(|x| x == id)
        {
            enabled.push(id.to_string());
        }
    }
    if enabled.is_empty() {
        // 无启用清单的轻量夹具/测试目录：退化为扫描 scopes 目录。
        if let Ok(rd) = std::fs::read_dir(vd.join("scopes")) {
            let mut names: Vec<String> = Vec::new();
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|s| s.to_str()) == Some("list") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        if valid_scope_module_id(stem) && !names.iter().any(|x| x == stem) {
                            names.push(stem.to_string());
                        }
                    }
                }
            }
            names.sort();
            enabled = names;
        }
    }
    for id in enabled {
        let mut entries: Option<Vec<String>> = None;
        for ext in ["list", "scope"] {
            let p = vd.join("scopes").join(format!("{id}.{ext}"));
            if let Ok(text) = std::fs::read_to_string(&p) {
                entries = Some(scope_entries_from_text(&text));
                break;
            }
        }
        table.modules.push((id, entries));
    }

    table.umount_mode = std::fs::read_to_string(vd.join("umount.mode"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mut umount_entries = read_umount_entries_file(&vd.join("umount_scope.list"));
    if umount_entries.is_empty() {
        umount_entries = read_umount_entries_file(Path::new("/data/adb/zloader/umount_scope.list"));
    }
    if umount_entries.is_empty() {
        umount_entries = read_umount_entries_file(&vd.join("umount_exclude.list"));
    }
    table.umount_entries = umount_entries.clone();
    let excluded_entries = read_umount_entries_file(&vd.join("umount_exclude.list"));

    let packages_text = if let Ok(v) = std::env::var("ZLOADER_PACKAGES_LIST") {
        std::fs::read_to_string(v.trim()).unwrap_or_default()
    } else {
        let local = vd.join("packages.list");
        if local.is_file() {
            std::fs::read_to_string(local).unwrap_or_default()
        } else {
            std::fs::read_to_string("/data/system/packages.list").unwrap_or_default()
        }
    };
    table.umount_uids = crate::umount::resolve_umount_uids(&umount_entries, &packages_text)
        .into_iter()
        .filter(|u| *u >= 0)
        .map(|u| u as u32)
        .collect();
    table.umount_excluded_uids = crate::umount::resolve_umount_uids(&excluded_entries, &packages_text)
        .into_iter()
        .filter(|u| *u >= 0)
        .map(|u| u as u32)
        .collect();
    table
}

impl ScopeTable {
    pub fn allow_matches(&self, uid: u32, pkg: &str) -> bool {
        scope_entry_list_matches(&self.allow_entries, uid, pkg)
    }

    pub fn matched_modules_for(&self, uid: u32, pkg: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (id, entries) in &self.modules {
            let matched = match entries {
                None => true,
                Some(list) => scope_entry_list_matches(list, uid, pkg),
            };
            if matched {
                out.push(id.clone());
            }
        }
        out
    }

    pub fn should_umount(&self, uid: u32, pkg: &str) -> bool {
        if !ebpf_common::is_umount_eligible_uid(uid) {
            return false;
        }
        match self.umount_mode.as_str() {
            "custom" | "whitelist" => {
                self.umount_uids.contains(&uid)
                    || (!pkg.is_empty() && self.umount_entries.iter().any(|e| e == pkg))
                    || self.umount_entries.iter().any(|e| e.as_str() == format!("uid:{uid}"))
            }
            "global" | "default" => !self.umount_excluded_uids.contains(&uid),
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DryRunResult {
    pub uid: u32,
    pub pkg: String,
    pub isolated: bool,
    pub should_inject: bool,
    pub will_inject: bool,
    pub will_umount: bool,
    pub matched_modules: Vec<String>,
    pub allow_matched: bool,
    pub system_uid_filtered: bool,
    pub reason: String,
}

fn dry_run_json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

impl DryRunResult {
    pub fn to_json(&self) -> String {
        let mods = self
            .matched_modules
            .iter()
            .map(|m| format!("\"{}\"", dry_run_json_escape(m)))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"ok\":true,\"uid\":{},\"pkg\":\"{}\",\"isolated\":{},\"should_inject\":{},\"will_inject\":{},\"will_umount\":{},\"matched_modules\":[{}],\"allow_matched\":{},\"system_uid_filtered\":{},\"reason\":\"{}\"}}",
            self.uid,
            dry_run_json_escape(&self.pkg),
            self.isolated,
            self.should_inject,
            self.will_inject,
            self.will_umount,
            mods,
            self.allow_matched,
            self.system_uid_filtered,
            dry_run_json_escape(&self.reason),
        )
    }
}

/// 复用线上 zloader_should_inject / is_isolated_or_app_zygote / 作用域匹配与卸载判定，
/// 对任意 (uid, pkg) 计算注入、跳过、卸载与隔离决策。
pub fn dry_run_process(uid: u32, pkg: &str, scope: &ScopeTable) -> DryRunResult {
    let isolated = is_isolated_or_app_zygote(uid);
    if isolated {
        return DryRunResult {
            uid,
            pkg: pkg.to_string(),
            isolated: true,
            should_inject: false,
            will_inject: false,
            will_umount: true,
            matched_modules: vec![],
            allow_matched: false,
            system_uid_filtered: false,
            reason: "isolated_or_app_zygote_zero_touch".to_string(),
        };
    }
    let system_uid_filtered = uid < 10_000 && uid != 1000;
    let matched_modules = if system_uid_filtered {
        vec![]
    } else {
        scope.matched_modules_for(uid, pkg)
    };
    let allow_matched = scope.allow_matches(uid, pkg);
    let pkg_opt = if pkg.is_empty() { None } else { Some(pkg) };
    let runtime_inject_ok = zloader_should_inject(uid, pkg_opt);
    let should_inject = !system_uid_filtered
        && (runtime_inject_ok || allow_matched)
        && !matched_modules.is_empty();
    let will_umount = !should_inject && scope.should_umount(uid, pkg);
    let reason = if should_inject {
        "scope_matched".to_string()
    } else if system_uid_filtered {
        "system_uid_filtered".to_string()
    } else {
        "not_in_scope".to_string()
    };
    DryRunResult {
        uid,
        pkg: pkg.to_string(),
        isolated: false,
        should_inject,
        will_inject: should_inject,
        will_umount,
        matched_modules,
        allow_matched,
        system_uid_filtered,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use super::*;
    use std::fs;

    fn temp_db(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zloader_filter_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir.join("modules_config.db")
    }

    fn sorted(mut scope: Vec<ScopeInfo>) -> Vec<(String, libc::uid_t)> {
        scope.sort_by(|a, b| (a.pkg.as_str(), a.user).cmp(&(b.pkg.as_str(), b.user)));
        scope.into_iter().map(|s| (s.pkg, s.user)).collect()
    }

    #[test]
    fn isolated_and_app_zygote_uid_ranges_are_zero_contact() {
        for uid in [90_000u32, 98_999, 99_000, 99_999, 1_090_000, 1_099_001] {
            assert!(is_isolated_or_app_zygote(uid), "uid={uid}");
            assert!(!zloader_should_inject(uid, Some("com.example.app")), "uid={uid}");
        }
        for uid in [89_999u32, 100_000, 100_001, 10_345, 1000, 2000, 1053] {
            assert!(!is_isolated_or_app_zygote(uid), "uid={uid}");
        }
        assert!(zloader_should_inject(1000, Some("system_server")));
        assert!(zloader_should_inject(2000, Some("com.android.shell")));
        assert!(!zloader_should_inject(1500, Some("com.vendor.service")));
        assert!(!zloader_should_inject(10500, Some("com.example.unscoped")));
        assert!(!zloader_should_inject(10500, None));
    }

    #[test]
    fn read_scope_supports_lsposed_v22_schema() {
        let db = temp_db("v22");
        {
            let conn = Connection::open(&db).expect("open v22 db");
            conn.execute_batch(
                "CREATE TABLE modules (
                     module_pkg_name text PRIMARY KEY NOT NULL,
                     apk_path text
                 );
                 CREATE TABLE modules_state (
                     module_pkg_name text NOT NULL,
                     user_id integer NOT NULL,
                     enabled BOOLEAN DEFAULT 0,
                     scope_request_blocked BOOLEAN DEFAULT 0,
                     PRIMARY KEY (module_pkg_name, user_id)
                 );
                 CREATE TABLE scope (
                     module_pkg_name text NOT NULL,
                     app_pkg_name text NOT NULL,
                     user_id integer NOT NULL,
                     PRIMARY KEY (module_pkg_name, app_pkg_name, user_id)
                 );
                 INSERT INTO modules VALUES ('com.example.enabled', '/data/app/enabled/base.apk');
                 INSERT INTO modules VALUES ('com.example.only0', '/data/app/only0/base.apk');
                 INSERT INTO modules VALUES ('com.example.disabled', '/data/app/disabled/base.apk');
                 INSERT INTO modules_state VALUES ('com.example.enabled', 0, 1, 0);
                 INSERT INTO modules_state VALUES ('com.example.enabled', 10, 1, 0);
                 INSERT INTO modules_state VALUES ('com.example.only0', 0, 1, 0);
                 INSERT INTO modules_state VALUES ('com.example.disabled', 0, 0, 0);
                 INSERT INTO scope VALUES ('com.example.enabled', 'com.example.app', 0);
                 INSERT INTO scope VALUES ('com.example.enabled', 'com.example.user10', 10);
                 INSERT INTO scope VALUES ('com.example.only0', 'com.example.mismatch', 10);
                 INSERT INTO scope VALUES ('com.example.disabled', 'com.example.disabledapp', 0);",
            )
            .expect("create v22 schema");
        }
        let mut monitor = ScopeMonitor::new(db.to_str().expect("db path"));
        let got = sorted(monitor.read_scope().expect("read v22 scope"));
        assert_eq!(
            got,
            vec![
                ("com.example.app".to_string(), 0),
                ("com.example.user10".to_string(), 10),
            ]
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }

    #[test]
    fn read_scope_supports_legacy_schema() {
        let db = temp_db("legacy");
        {
            let conn = Connection::open(&db).expect("open legacy db");
            conn.execute_batch(
                "CREATE TABLE modules (
                     mid INTEGER PRIMARY KEY,
                     module_pkg_name TEXT NOT NULL,
                     apk_path TEXT,
                     enabled INTEGER NOT NULL
                 );
                 CREATE TABLE scope (
                     mid INTEGER NOT NULL,
                     app_pkg_name TEXT NOT NULL,
                     user_id INTEGER NOT NULL
                 );
                 INSERT INTO modules VALUES (1, 'com.example.legacy.enabled', '/data/app/legacy/base.apk', 1);
                 INSERT INTO modules VALUES (2, 'com.example.legacy.disabled', '/data/app/legacy2/base.apk', 0);
                 INSERT INTO scope VALUES (1, 'com.example.legacy.app', 0);
                 INSERT INTO scope VALUES (1, 'com.example.legacy.other', 10);
                 INSERT INTO scope VALUES (2, 'com.example.legacy.disabledapp', 0);",
            )
            .expect("create legacy schema");
        }
        let mut monitor = ScopeMonitor::new(db.to_str().expect("db path"));
        let got = sorted(monitor.read_scope().expect("read legacy scope"));
        assert_eq!(
            got,
            vec![
                ("com.example.legacy.app".to_string(), 0),
                ("com.example.legacy.other".to_string(), 10),
            ]
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }
    #[test]
    fn scope_table_and_dry_run_cover_inject_umount_isolated_and_global() {
        let db = temp_db("dryrun122");
        let vd = db.parent().expect("temp vd").to_path_buf();
        fs::write(vd.join("allow.list"), "com.demo.app\n").unwrap();
        fs::write(vd.join("enabled_modules.list"), "mod_a\nmod_b\nmod_c\n").unwrap();
        fs::create_dir_all(vd.join("scopes")).unwrap();
        fs::write(vd.join("scopes/mod_a.list"), "com.demo.app\n").unwrap();
        fs::write(vd.join("scopes/mod_b.list"), "uid:10111\n").unwrap();
        fs::write(vd.join("scopes/mod_c.list"), "@none\n").unwrap();
        fs::write(vd.join("umount.mode"), "custom\n").unwrap();
        fs::write(vd.join("umount_scope.list"), "com.other\n").unwrap();
        fs::write(vd.join("packages.list"), "com.demo.app 10123 0 /data/user/0/com.demo.app\ncom.other 10124 0 /data/user/0/com.other\n").unwrap();

        let table = load_scope_table(&vd);
        assert!(table.allow_matches(10123, "com.demo.app"));
        assert_eq!(table.matched_modules_for(10123, "com.demo.app"), vec!["mod_a".to_string()]);
        assert!(table.matched_modules_for(10123, "com.unscoped").is_empty());

        let r = dry_run_process(10123, "com.demo.app", &table);
        assert!(r.should_inject && r.will_inject && !r.will_umount && !r.isolated, "{:?}", r);
        assert_eq!(r.matched_modules, vec!["mod_a".to_string()]);
        assert!(r.allow_matched);
        assert_eq!(r.reason, "scope_matched");
        let json = r.to_json();
        assert!(json.contains("\"will_inject\":true") && json.contains("\"should_inject\":true") && json.contains("\"reason\":\"scope_matched\""), "{json}");

        let r2 = dry_run_process(10124, "com.other", &table);
        assert!(!r2.should_inject && !r2.will_inject && r2.will_umount, "{:?}", r2);
        assert!(r2.matched_modules.is_empty());
        assert_eq!(r2.reason, "not_in_scope");

        let r3 = dry_run_process(99001, "com.demo.app", &table);
        assert!(r3.isolated && !r3.should_inject && !r3.will_inject && r3.will_umount, "{:?}", r3);
        assert_eq!(r3.reason, "isolated_or_app_zygote_zero_touch");

        let r4 = dry_run_process(1001, "com.android.phone", &table);
        assert!(r4.system_uid_filtered && !r4.should_inject && !r4.will_umount, "{:?}", r4);
        assert_eq!(r4.reason, "system_uid_filtered");

        let r5 = dry_run_process(10111, "com.whatever", &table);
        assert_eq!(r5.matched_modules, vec!["mod_b".to_string()]);
        assert!(!r5.allow_matched && !r5.should_inject && !r5.will_umount, "{:?}", r5);
        assert_eq!(r5.reason, "not_in_scope");

        fs::write(vd.join("umount.mode"), "global\n").unwrap();
        fs::write(vd.join("umount_exclude.list"), "com.demo.app\n").unwrap();
        let table2 = load_scope_table(&vd);
        let r6 = dry_run_process(10124, "com.other", &table2);
        assert!(r6.will_umount, "{:?}", r6);
        let r7 = dry_run_process(10123, "com.demo.app", &table2);
        assert!(r7.should_inject && !r7.will_umount, "{:?}", r7);
        let _ = fs::remove_dir_all(&vd);
    }

}
