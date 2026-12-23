# hydro-workbench

[English](README.md) | 简体中文

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

面向给排水管网水力建模与校核的桌面工作台。核心采用 Rust 编写，桌面端基于 Tauri v2 + Vue 3 + MapLibre GL，水力求解通过独立子进程静态链接原生 C 引擎 [EPANET 2.2](https://github.com/OpenWaterAnalytics/EPANET) 与 [SWMM 5.2.4](https://github.com/USEPA/Stormwater-Management-Model)。

> **当前状态**：早期开发阶段（`0.1.0`），目前主要针对 Windows x64（MSVC）环境开发与验证。

## 已实现功能

- **无损 `.inp` 读写与定点修改**：保留原文件注释、格式与未建模节，所有参数修改通过结构化 Patch DSL 预览、冻结并生成新工况，不覆盖原模型。
- **隔离式原生求解**：每次求解在独立短生命周期 Worker 进程与独占工作目录中执行，Windows 下通过 Job Object 绑定进程树确保超时或异常时彻底清理；支持 EPANET DDA / 派生 PDA 对照及 SWMM 连续性误差核验。
- **四轴结果评价与 Word 导出**：分别记录执行状态、数值健康、工程合规与数据充分性，支持基于 `.docx` 母版填充生成可编辑计算书。
- **单写者主服务与 MCP / REST 网关**：`hydro-server` 负责 SQLite（WAL）持久化、崩溃恢复与事件序列，提供按项目隔离的令牌鉴权、人工审批流及 `hydro-mcp-stdio` 本地代理。
- **桌面工作台**：基于 Tauri v2 与 MapLibre GL 展示管网拓扑、节点/管段属性、工况对比与报告导出。

## 目录结构

```text
.
├── crates/
│   ├── hydro-domain/   # 领域模型、无损 .inp 解析与写回、Patch DSL、管材/单位换算、规则评价与造价估算
│   ├── hydro-host/     # 主服务 (hydro-server)、SQLite(WAL) 仓储、任务调度、Word 计算书生成、REST/MCP 网关与 stdio 代理
│   └── hydro-worker/   # 独立求解器进程，静态编译并调用 EPANET 2.2 / SWMM 5.2.4 C API 与上游 Output API
├── apps/
│   └── desktop/        # Tauri v2 桌面端与 MapLibre GL / ECharts 前端
├── native/             # 锁定版本的 EPANET / SWMM 上游源码、可审计补丁及 SHA-256 构建清单
├── templates/          # Word (.docx) 计算书母版、规则基线与参考单价配置
└── fixtures/           # EPANET / SWMM 基准模型与边界/异常回归算例
```

## 环境要求

- **操作系统**：Windows x64
- **Rust**：支持 Edition 2024 的 Rust 工具链（`cargo`、`rustc`、`rustfmt`、`clippy`）
- **C/C++ 编译链**：Visual Studio 2019 / 2022（含 MSVC C++ 工具集与 Windows SDK）及 CMake >= 3.15
- **前端（构建桌面端时需要）**：Node.js 与 `pnpm`
- **Git**：`hydro-worker` 构建脚本在 `OUT_DIR` 中使用 `git apply --no-index` 对上游 C 源码打补丁

> 注意：请将仓库克隆到**纯 ASCII 路径**（不含中文与空格），避免 MSVC/CMake 与窄字符文件接口出现路径编码问题。`.gitattributes` 已对 `.inp` 及 `native/` 上游源码关闭换行符转换，以保证构建期 SHA-256 校验通过。

## 构建与测试

在仓库根目录执行：

```powershell
# 构建主服务、求解器 Worker 与桌面端后端
cargo build --locked -p hydro-host -p hydro-worker -p hydro-desktop

# 代码格式与静态检查
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings

# 运行工作区测试（构建脚本会编译 EPANET / SWMM 静态库）
cargo test --locked --workspace --no-fail-fast
```

前端类型检查与打包（`apps/desktop` 目录）：

```powershell
cd apps/desktop
pnpm install
pnpm build
```

## 延伸文档

- [主服务、REST 接口与 MCP 接入说明](crates/hydro-host/GATEWAY.md)
- [EPANET 2.2 / SWMM 5.2.4 原生构建与求解口径](native/README.md)
- [测试夹具说明](fixtures/README.md)
- [报告母版与规则配置说明](templates/README.md)

## 许可与第三方声明

本项目采用 [Apache License 2.0](LICENSE) 开源许可，分发时请一并保留 [NOTICE](NOTICE)。

本仓库在 `native/` 目录中包含并静态链接以下第三方上游源码，分发时须保留其原始声明：

- **EPANET 2.2**：MIT License，见 [native/epanet/upstream/LICENSE](native/epanet/upstream/LICENSE) 与 [AUTHORS](native/epanet/upstream/AUTHORS)。
- **SWMM 5.2.4**：Public Domain（USEPA），见 [native/swmm/upstream/README.md](native/swmm/upstream/README.md)。
