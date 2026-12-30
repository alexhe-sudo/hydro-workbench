# EPANET 2.2 原生求解

## 构建与复核

在仓库根目录用 Windows x64 MSVC 运行 `cargo build --locked --offline -p hydro-worker`。首次离线构建前须已有 Cargo.lock 对应的 crate 缓存、Git、Visual Studio C++ 和 Windows SDK。构建脚本按 `CMAKE` 环境变量、PATH、vswhere 检索 VS2019/2022 内置 CMake 的顺序查找工具。使用 Visual Studio 生成器。CMake 最低版本 3.15，启用 CMP0091 的运行库选择机制。

[上游快照](https://github.com/OpenWaterAnalytics/EPANET/tree/4d8d82ddc260fce216af9321fc3d9a4646ac6827) 来自 v2.2。只存放构建相关文件和许可，保留上游字节及行尾。分发时保留 [LICENSE](epanet/upstream/LICENSE) 和 [AUTHORS](epanet/upstream/AUTHORS)。文件清单、SHA-256、补丁顺序及构建选项见 [build-manifest.json](epanet/build-manifest.json)。`build.rs` 只复制清单中的源文件，在 Cargo 的 `OUT_DIR` 下校验并用离线 `git apply --no-index` 打补丁。只有 Worker 链接两份静态库。

| 补丁 | 用途 |
| --- | --- |
| 01-static-msvc | 更新 CMake 最低版本，跳过命令行工具和旧全局 API，静态链接两库，统一 Release 和 /MD |
| 02-v22-accessors | 直接读取求解后的需水量、发射器流量和实际压力单位，给单点读取器增加 ENR 前缀，统一 ENR_open 失败时的句柄所有权 |
| 03-sandbox | 临时文件留在工作目录，拒绝外部 HYDRAULICS USE/SAVE 和 REPORT FILE |
| 04-failed-opens-and-short-reads | 清理部分打开的水力求解器和 Output 句柄，防止短读返回未初始化数组或标量 |

## 运行

正式入口为 `hydro_host::epanet::run_epanet(worker, root, source, pda, timeout)`。调用者指定可信的本机 ASCII 工作根目录和 Worker 可执行文件。源路径可含中文、空格和全角括号。每次运行保留独立子目录。宿主先挂起创建进程，再加入具有关停清理限制的 Job Object，最后恢复线程。超时后等待根进程退出并确认活动进程数归零。Job Object 负责进程树管理，不提供文件系统权限隔离。

用 `compare_epanet(worker, root, source, config, timeout)` 做 DDA 与派生 PDA 对照。两个工况各占一个进程，读取同一组输入字节。每个进程单独计时。两次都成功后，PDA 目录里的 `comparison.json` 按相同水力时刻汇总有效用户供水和缺口。水池事件可能使两组内部时间步不同，不对缺失时刻插值。

直接调试可在一个新的 ASCII 目录放置 `model.inp` 和 `request.json`，执行 `hydro-worker.exe solve <request.json 路径>`。原始 DDA 请求为 `{}`。PDA 请求示例为

```json
{"pda":{"minimum_pressure":0.0,"required_pressure":35.0,"pressure_exponent":0.5,"pressure_unit":"Meters"}}
```

压力单位须与求解器实际单位一致，可用 `Meters`、`Kpa` 或 `Psi`。PDA 必须传全参数，读回校验后才开始求解。原文件声明 PDA 时也要显式提供参数。为保留逐帧语义，仅接受 `STATISTIC NONE` 或默认值。本轮执行水力分析，不计算水质。

- `response.json` 记录执行状态与错误。强杀或原生崩溃时以宿主执行状态为准，不读取半成品。
- `manifest.json` 的运行版本来自 `EN_getversion`，旧头号 20012 仅标识输出格式。引擎静态链接，二进制哈希覆盖整个 Worker 可执行文件，模型哈希覆盖原始输入，均带 `blake3:` 前缀。
- `facts.json` 保留原模型单位和警告。压力取用水节点，速度取全部连接。极值索引从 1 起算，对应 `node_ids` 和 `link_ids`。逐步 `junctions` 与节点列表的用水节点前缀顺序一致，不含水库、水池。时刻为仿真开始后的秒数。
- `src/hydsolver.c` 收敛后把要求需水量存回 `DemandFlow`，把实际用户供水与发射器流量之和写入 `NodeDemand`。按 `src/epanet.c` 的 `EN_DEMAND` 减实际 `EmitterFlow` 得用户供水，再与独立读取的 `EN_DEMANDDEFICIT` 相加核对要求需水量。保留求解器输出精度和符号。
- `model.rpt`、`model.out` 为引擎输出。报告极值来自 ENR 帧，内部极值在每次 `EN_runH` 后采集。报告期从 0 起算，序列使用半开区间。v2.2 序列接口拒绝右端点等于总期数，末帧用上游单点读取器补齐。返回的所有 C 数组均在复制后由 `ENR_free` 释放。

# SWMM 5.2.4 与双引擎协议

[USEPA v5.2.4](https://github.com/USEPA/Stormwater-Management-Model/releases/tag/v5.2.4) 对应提交 [7952ca837988b1c32f791812eccc9fd64547e093](https://github.com/USEPA/Stormwater-Management-Model/tree/7952ca837988b1c32f791812eccc9fd64547e093)。该标签没有独立 LICENSE 或 NOTICE。分发时保留 [原始 README 中的 Public Domain 声明和 EPA 免责声明](swmm/upstream/README.md) 及源码文件头。上游目录只含该文件、两个库的 C 源码、头和编译时包含的 error.txt、xsect.dat。

## 构建与复核

在仓库根目录运行 `cargo test --locked --offline -p hydro-worker -- --nocapture`。使用上文的 Windows x64 MSVC 工具，在 `OUT_DIR/epanet`、`OUT_DIR/swmm` 分开暂存，按各自清单校验全部源文件及补丁 SHA-256 后离线应用。SWMM 使用 [独立清单](swmm/build-manifest.json)，VS2019 内置 CMake 3.20 与 CMake 4.0.3 均可构建。只有 Worker 链接原生库。部署时需要匹配的 MSVC 动态运行库和 Microsoft OpenMP 运行库。

| 补丁 | 用途 |
| --- | --- |
| 01-static-reference | 仅构建 swmm5 与 swmm-output 两个静态目标。Release、/MD、/fp:precise、标准 /openmp。隔离重名 C 符号，编译器版本写入 build/compiler.txt。 |
| 02-quota-and-state | 打开模型前关闭 OpenMP 动态调节并设上限。保留上游对小模型的降线程逻辑。读取 NumThreads、实际演进钟、模块与统计状态、断面和面积比。 |
| 03-private-files | 固定当前目录内的临时文件名，忽略 TEMPDIR。外部输入只准以只读方式打开生成的 deps 路径。拒绝 SAVE 和 LID 外部报告，处理 UTF-8 BOM、接口文件错误与部分打开后的释放。 |
| 04-checked-output | SMO_open 失败后仍由调用者关闭句柄。验证 52004 头尾、偏移、变量表、帧长、名称、时间与读取结果，封装原生帧日期，修复越界和分配所有权问题。 |
| 05-frame-block | 在已校验的 SMO 句柄上按帧连续读取节点或管段，校验范围和短读。Rust 分批处理并跳过水质列。 |
| 06-report-view | Windows 原生报告生成期间只读映射已写出的二进制结果，按边界读取，无法映射时沿用原文件读取路径。 |

## 宿主调用

```rust
use hydro_host::swmm::{SwmmOptions, run_swmm};
use std::time::Duration;

let run = run_swmm(worker, root, source, SwmmOptions {
    threads: 1,
    max_output_bytes: Some(256 * 1024 * 1024),
    output_plan: None,
}, Duration::from_secs(60))?;
```

- `root` 是调用者控制的独占本机 ASCII 工作根。源模型为 UTF-8，可含 BOM、中文路径、空格与括号。宿主读取模型声明的本地文件，支持同目录、子目录和盘符绝对路径，拒绝父级穿越与网络路径。仅向可信来源提供外部文件读取权限。沙箱内物化路径为 `deps/dep_001.dat` 等，保留其余原始字节。Job Object 负责进程隔离和强杀，文件访问另由宿主物化、Worker 校验及原生补丁约束。
- `output_plan: None` 沿用源报告范围和间隔。显式计划以整数秒指定报告步长，SWMM 的 `Ids` 按模型对象分类写入沙箱的 REPORT，内部步始终覆盖整个模型。EPANET 复用原入口，或用 `run_epanet_with_plan` 指定全网计划。预算在启动前取领域时序估算和含头部、系统量、原生各属性的估算两者较大值。预算针对原生时序输出，不限制整个作业目录的实际磁盘占用。保留策略中的 `preserve_raw_output=false` 会在提取事实并关闭读取器后删除 model.out，清单记录删除前字节数。
- `request.json` 的 `engine` 是 `EPANET` 或 `SWMM`，缺省沿用 EPANET。SWMM 的 `threads` 默认 1，范围 1 至 64，读取求解器最终采用的 NumThreads。直接调试只接受已经物化的计划与依赖。独立的无外部文件模型可直接用 `{"engine":"SWMM","threads":1}`。
- `manifest.json` 的 `model_hash` 指源输入，`materialized_model_hash` 指沙箱输入。依赖逐项记录原节、行号、路径、访问方式和内容哈希。simulation_key 使用固定顺序 JSON、排序去重后的指标与 ID、输入和依赖、引擎提交与 Worker 二进制、编译参数、适配器版本、PDA 或线程参数及计划计算 BLAKE3。重新链接 Worker 可能改变键。预算与临时目录不入键。

## SWMM 事实口径

- SWMM 分步运行，最后一步 elapsed 返回 0 时仍采样。内部步与 SMO 报告极值各自记录来源、原模型零基索引、ID、经过秒数和模型单位值。报告时刻由实际帧日期换算，按 SMO_getElementName 映射节点和连接。SMO 序列使用半开区间，返回数组统一经 SMO_free 释放。拒绝把 AVERAGES YES 的期间平均数当作时刻值。
- 只对 Conduit 计算管渠极值。relative_water_depth 取水深除以 yFull，wetted_area_ratio 取 LINK_CAPACITY 的面积比，flow_capacity_ratio 取流量绝对值除以全部并联孔的满流能力。DUMMY 和无效分母不产生对应比值。流量与流速峰值按绝对值计，控制构筑物的设置值不计入管渠指标。
- swmm_end 后、swmm_close 前读连续性误差。实测值用百分数，水质取绝对值最大的带符号误差。与报告的三位小数相互核验，允许半个末位及 float 舍入误差。启用且执行过统计的模块如缺段或数值不符则失败。未适用模块返回 NotApplicable，禁用统计返回 Unknown 并说明原因。总溢流损失取 Flow Routing Continuity 的第二个体积栏，保留报告单位和精度。
