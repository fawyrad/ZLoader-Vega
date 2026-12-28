# ZLoader-Vega

[![License: MITNC (MIT + Not Claude)](https://img.shields.io/badge/License-MITNC%20%28MIT%20%2B%20Not%20Claude%29-blue.svg)](LICENSE)

[简体中文](README.md) | English

**Current version: `v0.6.4-129` (versionCode=604)**

ZLoader-Vega is an **eBPF-based Zygote process injection and compatibility
framework**. It tracks Zygote descendants through `sched_process_exec` /
`task_newtask` and loads payloads during the target process's specialize stage.
It is **not a Zygisk implementation**, but provides a clean-room
**Zygisk Next Native Module API (ZN API v3/v4)** layer for native modules listed
in `zn_modules.txt` and standard third-party Zygisk modules.

It can run standalone without Vector-ZD / LSPosed. When an XP framework is
installed, the primary module is detected in priority order
`vector_zd → zygisk_vector → zygisk_lsposed → lsposed → jingmatrix_lsposed`
and recorded in `primary_framework.id`.

## ⚠️ Recommendation

**Starting from `v0.6.4-129`, disable the built-in "Umount Modules" option in your Root Manager (KernelSU / SukiSU / FinaSU, etc.) and let ZLoader take full control of global umounting.** The global umount chain, non-standard `debugfs`/`tracefs` isolation and exclude-list decoupling are finalized in this release; disabling the manager's own umount avoids double-umount timing conflicts and unexpected errors. Manage the policy in ZLoader WebUI (*Tools → Umount Configuration*).

## Features

- **Zero kernel modification**: no LKM, no persistent Zygote hook, no `/proc` hiding. `sched_process_exec` / `task_newtask` only discover the target and apply a one-shot `SIGSTOP`; userspace always ends with `SIGCONT`.
- **Controlled payload directory**: `/dev/.zloader/lsposed` is `0711`, `1000:0`, `u:object_r:system_file:s0` and cannot be listed by untrusted apps; **`sepolicy.rule` keeps zero active rules**.
- **Anonymized Unix sockets**: scope sync, companion broker and legacy fallback sockets are rebound to neutral paths `/dev/.d/s`, `/dev/.d/b`, `/dev/.d/c`; `/proc/net/unix` no longer shows `zloader` / `lsposed` / `scope.sock` / `companion` / `/data/adb` plaintext strings.
- **Zero-touch isolated processes**: `isolatedProcess` / `app_zygote` (UID 90000–99999) pass before `mmap`/`memfd`/`ptrace`; native ZN modules are injected via `memfd` + `ZLB_BOOT_CFG` pre-init.
- **Event-driven, zero idle wakeups**: debugfs checks moved from 15-second polling to event-driven inspection plus `epoll`/`inotify`; added `probe_runtime_env` cross-kernel tiering (GKI 5.x / 6.x / fallback) and `audit_sepolicy_clean`.
- **Zygisk Next compatibility layer**: third-party Zygisk modules and ZN native modules share one host (ZN API v3/v4); runs standalone without Vector-ZD / LSPosed.
- **Tri-state silent umount**: `off / custom / global`, default `off`; global covers UID 10000–89999 with `umount_exclude.list` exceptions; split manifests (20 resident + 3 install-time) verified at install and runtime.
- **Operations & diagnostics**: 50-entry event ring (`recent_events.jsonl`), Scope Dry-Run (`--dry-run <uid> <pkg>`), per-module hot toggle, one-tap debugfs cleanup / breaker reset, single-file JSON config backup and atomic restore.
- **WebUI**: Fluent / Glasmio / Material / MIUIX themes, four-language parity, Health Check Center, live event stream and unified Umount Configuration card.

## Supported environment

- **Android**: Android 12–17; Android 12–16 has been tested.
- **Architecture**: ARM64 (arm64-v8a) / ARM32 (armeabi-v7a).
- **Kernel**: GKI 5.10–6.x with BTF and eBPF permissions.
- **Root**: KernelSU / SukiSU / FinaSU / APatch / Magisk, or pure temporary root.
- **XP framework**: optional; Vector-ZD, Vector 2.2, and LSPosed 2.2.

| Device / platform | SoC and system | Status |
|---|---|---|
| realme RMX5060 | MT6989 / Android 16 / GKI 6.1 | Tested |
| Redmi K Pad | MT6991 / Android 16 / GKI 6.6 | Tested |
| Generic device | Android 12–17 / GKI 5.10–6.x | Supported when requirements are met |

## Installation and usage

1. Flash `ZLoader-Vega-v0.6.4-129-d53c7-release.zip` in KernelSU / SukiSU / FinaSU / APatch / Magisk. After reboot, `post-fs-data.sh` deploys the payload and starts the daemon.
2. Disable the "Umount Modules" option in your Root Manager; let ZLoader handle umounting (see the recommendation above).
3. Open the module WebUI and select apps by package name or UID in "Scope"; when nothing is selected the default stays `off`.
4. In *Tools → Umount Configuration*, choose the umount mode: `custom` handles only `umount.list`; `global` covers UID 10000–89999 with an optional exclude list; system and isolated processes are always excluded.

## Building from source

```bash
cd zloader
ZL_CARGO_BIN=/path/to/cargo bash scripts/build_linux.sh all release
ZL_CARGO_BIN=/path/to/cargo bash scripts/build_armv7_linux.sh
cd ..
cargo run --manifest-path zloader/Cargo.toml -p xbuild --offline -- pack --src-root . --base-zip /path/to/ZLoader-Vega-ZLD-100.zip --variant debug
```

The build requires the Android NDK, Rust nightly, and `bpf-linker`.

## License

Original ZLoader-Vega code is licensed under the **MITNC (MIT + Not Claude)**
license only. See the root [`LICENSE`](LICENSE) for the full terms. The
`third_party/aya` directory is kept isolated as an independent third-party
dependency under its own license and is not covered by the main project
license.

## Acknowledgements

Thanks to [Mufanc/z-loader](https://github.com/Mufanc/z-loader) for the original project and foundational design.
