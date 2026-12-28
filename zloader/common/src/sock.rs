//! v0.6.4-129 P1：Unix 套接字去特征化后的统一路径与受控目录加固。
//!
//! `/proc/net/unix` 会直接展示监听套接字的绑定路径；这里统一把具名 socket
//! 放到无特征隐藏目录 `/dev/.d` 下，使用中性短名 `/dev/.d/s`（scope）、
//! `/dev/.d/b`（companion broker）、`/dev/.d/c`（legacy companion 回退）。
//! 目录保持 0711 owner 1000:0 + system_file 标签：普通 App 不能列举，已知路径
//! 的授权主体可穿越；socket 本身继续由 0660 root:root + SO_PEERCRED（scope）
//! 或 0600 root:root（broker）把守。

use std::ffi::CString;
use std::os::unix::fs::PermissionsExt;

pub const SOCK_DIR: &str = "/dev/.d";
/// scope 同步套接字（原 `/dev/.zloader/lsposed/scope.sock`）。
pub const SCOPE_SOCK: &str = "/dev/.d/s";
/// root-only companion broker 套接字（原 `/data/adb/zloader-vector/companion_broker.sock`）。
pub const COMPANION_BROKER_SOCK: &str = "/dev/.d/b";
/// legacy companion.sock 回退（仅 legacy_sock.flag 时启用）。
pub const COMPANION_LEGACY_SOCK: &str = "/dev/.d/c";
/// 兼容旧版外部 vectord/lspd 的只读符号链接（不产生监听 socket，不出现在 /proc/net/unix）。
pub const LEGACY_SCOPE_LINK: &str = "/dev/.zloader/lsposed/scope.sock";
pub const LEGACY_COMPANION_LINK: &str = "/dev/.zloader/lsposed/companion.sock";
pub const SYSTEM_FILE_CONTEXT: &str = "u:object_r:system_file:s0";

/// 给路径写 `u:object_r:system_file:s0`（best-effort；宿主/非 SELinux 上静默忽略）。
pub fn set_system_file_context(path: &str) {
    let Ok(c_path) = CString::new(path.as_bytes()) else { return };
    let attr = b"security.selinux\0";
    let ctx = b"u:object_r:system_file:s0\0";
    unsafe {
        libc::lsetxattr(
            c_path.as_ptr(),
            attr.as_ptr() as *const libc::c_char,
            ctx.as_ptr() as *const libc::c_void,
            ctx.len(),
            0,
        );
    }
}

/// 创建/加固 `/dev/.d`：0711 owner 1000:0，标签 system_file，防列举但允许穿越。
pub fn ensure_neutral_dir(dir: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711))?;
    let cp = CString::new(dir.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "dir contains NUL"))?;
    let rc = unsafe { libc::chown(cp.as_ptr(), 1000, 0) };
    if rc != 0 && unsafe { libc::geteuid() } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    set_system_file_context(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_socket_paths_have_no_sensitive_keywords() {
        for p in [SCOPE_SOCK, COMPANION_BROKER_SOCK, COMPANION_LEGACY_SOCK] {
            let low = p.to_ascii_lowercase();
            for bad in ["zloader", "lsposed", "scope.sock", "companion", "/data/adb"] {
                assert!(!low.contains(bad), "socket path {p} leaks keyword {bad}");
            }
            assert!(p.starts_with("/dev/.d/"));
        }
        assert_eq!(SCOPE_SOCK, "/dev/.d/s");
        assert_eq!(COMPANION_BROKER_SOCK, "/dev/.d/b");
        assert_eq!(COMPANION_LEGACY_SOCK, "/dev/.d/c");
    }
}