# ZLoader-Vega

[![License: MITNC (MIT + Not Claude)](https://img.shields.io/badge/License-MITNC%20%28MIT%20%2B%20Not%20Claude%29-blue.svg)](LICENSE)

简体中文 | [English](README_EN.md)

**当前版本：`v0.6.4-129`（versionCode=604）**

ZLoader-Vega 是一套基于 **eBPF 的 Zygote 进程注入与兼容框架**。它通过
`sched_process_exec` / `task_newtask` 跟踪 Zygote 派生进程，在目标进程
specialize 阶段完成载荷装载；本身不是 Zygisk 实现，但提供
**Zygisk Next Native Module API（ZN API v3/v4）洁净室兼容层**，可加载
`zn_modules.txt` 清单中的原生模块与标准第三方 Zygisk 模块。

支持不安装 Vector-ZD / LSPosed 独立刷入运行；安装 XP 框架时按
`vector_zd → zygisk_vector → zygisk_lsposed → lsposed → jingmatrix_lsposed`
自动识别主框架并写入 `primary_framework.id`。

## ⚠️ 使用建议

**从 `v0.6.4-129` 开始，建议在 Root 管理器（KernelSU / SukiSU / FinaSU 等）中关闭自带的「默认卸载模块（Umount Modules）」功能，交由 ZLoader 全权接管全局卸载。** 本版本已完成全局卸载链路、非标 `debugfs`/`tracefs` 隔离与排除名单解耦；关闭管理器自带卸载可避免双重卸载引发的时序冲突与不必要异常，卸载策略统一在 ZLoader WebUI「工具 → 卸载配置」中管理。

## 核心特性

- **零内核修改的 eBPF 注入**：不使用 LKM、不常驻 Hook Zygote、不隐藏 `/proc`；`sched_process_exec` / `task_newtask` 只负责发现与一次性 `SIGSTOP`，用户态完成注入后必定 `SIGCONT`。
- **受控载荷目录**：`/dev/.zloader/lsposed` 统一 `0711`、`1000:0`、`u:object_r:system_file:s0`，普通 App 无法遍历；**`sepolicy.rule` 始终 0 条有效规则**。
- **Unix 套接字去特征**：scope 同步、companion broker 与 legacy 回退套接字改绑中性路径 `/dev/.d/s`、`/dev/.d/b`、`/dev/.d/c`，`/proc/net/unix` 中不再出现 `zloader` / `lsposed` / `scope.sock` / `companion` / `/data/adb` 明文特征。
- **隔离进程零接触**：`isolatedProcess` / `app_zygote`（UID 90000–99999）在 `mmap`/`memfd`/`ptrace` 前直接放行；native ZN 模块由 `memfd` + `ZLB_BOOT_CFG` 预初始化注入。
- **事件驱动零空转**：debugfs 巡检由 15 秒周期轮询改为事件驱动 + `epoll`/`inotify`；新增 `probe_runtime_env` 跨内核分级（GKI 5.x / 6.x / fallback）与 `audit_sepolicy_clean`。
- **Zygisk Next 兼容层**：宿主第三方 Zygisk 模块 + ZN 原生模块双通道（ZN API v3/v4）；无 Vector-ZD / LSPosed 可独立运行。
- **三态无痕 Umount**：`off / custom / global`，默认 `off`；全局覆盖 UID 10000–89999，`umount_exclude.list` 勾选例外；双清单（20 常驻 + 3 安装期）安装期与运行期校验。
- **运维与诊断**：50 条容量事件环 `recent_events.jsonl`、Scope Dry-Run（`--dry-run <uid> <pkg>`）、单模块热启停、一键清理 debugfs / 清熔断、单文件 JSON 配置备份与原子恢复。
- **WebUI**：Fluent / Glasmio / Material / MIUIX 四套主题、四语言同步、健康体检中心、实时事件流与卸载配置合并卡。

## 支持环境

- **Android**：Android 12–17；Android 12–16 实测验证。
- **架构**：ARM64（arm64-v8a）/ ARM32（armeabi-v7a）。
- **内核**：GKI 5.10–6.x，具备 BTF 与 eBPF 权限。
- **Root**：KernelSU / SukiSU / FinaSU / APatch / Magisk，或纯临时 Root。
- **XP 框架**：可选；Vector-ZD、Vector 2.2、LSPosed 2.2。

| 设备 / 平台 | 芯片与系统 | 状态 |
|---|---|---|
| realme RMX5060 | MT6989 / Android 16 / GKI 6.1 | 实测通过 |
| Redmi K Pad | MT6991 / Android 16 / GKI 6.6 | 实测通过 |
| 通用设备 | Android 12–17 / GKI 5.10–6.x | 满足条件后支持 |

## 安装与使用

1. 在 KernelSU / SukiSU / FinaSU / APatch / Magisk 中刷入 `ZLoader-Vega-v0.6.4-129-d53c7-release.zip`，重启后由 `post-fs-data.sh` 部署载荷并启动守护进程。
2. 在 Root 管理器中关闭自带的「默认卸载模块（Umount Modules）」，卸载统一由 ZLoader 接管（见上方使用建议）。
3. 打开模块 WebUI，在「作用域」中按包名或 UID 选择应用；未选择时保持默认 `off`。
4. 在「工具 → 卸载配置」选择卸载模式：`custom` 仅处理 `umount.list`，`global` 覆盖 UID 10000–89999 并支持例外名单；系统进程与孤立进程始终排除。

## 从源码构建

```bash
cd zloader
ZL_CARGO_BIN=/path/to/cargo bash scripts/build_linux.sh all release
ZL_CARGO_BIN=/path/to/cargo bash scripts/build_armv7_linux.sh
cd ..
cargo run --manifest-path zloader/Cargo.toml -p xbuild --offline -- pack --src-root . --base-zip /path/to/ZLoader-Vega-ZLD-100.zip --variant debug
```

构建需要 Android NDK、Rust nightly 与 `bpf-linker`。

## 协议

本项目自研核心采用 **MITNC (MIT + Not Claude)** 单一协议，完整条款见根目录
[`LICENSE`](LICENSE)。`third_party/aya` 目录保持原样隔离，作为独立第三方依赖
适用其自身的许可，不纳入本项目主协议。

## 致谢

感谢 [Mufanc/z-loader](https://github.com/Mufanc/z-loader) 提供的原始项目与基础思路。
