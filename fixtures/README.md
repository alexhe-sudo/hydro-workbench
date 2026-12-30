# 回归模型夹具（Fixtures）

Git 已通过 `.gitattributes` 对 `*.inp` 禁用自动换行符转换（`*.inp -text`），确保 BOM 与 CRLF/LF 原样保留。

## 0A1 真实风格领域层夹具（`fixtures/0a1/`）

| 文件 | 覆盖场景 |
| :--- | :--- |
| `epanet_municipal_si.inp` | UTF-8 BOM + CRLF + 中英文注释 + 列对齐 + 7 列省略局部损失短格式管段 + CV 止回管 + `[DEMANDS]` 多分类覆盖 + `[EMITTERS]` + `[CONTROLS]`/`[RULES]`/`[BACKDROP]` 外部文件 + 未知自定义节 `[X_DESIGN_META]` |
| `epanet_us_dw.inp` | UTF-8 无 BOM + LF + US Customary（`UNITS GPM`）+ Darcy-Weisbach 粗糙度（验证不触发 H-W 误报与英制英寸双向换算） |
| `swmm_urban_drainage.inp` | UTF-8 无 BOM + CRLF + 中文注释 + 带空格双引号外部文件（`[FILES]`/`[RAINGAGES]`）+ `CIRCULAR` 与 `RECT_CLOSED` 混合断面 + 有意倒坡 + 非常规曼宁系数 + `[LID_CONTROLS]` 与自定义未知节 `[X_LOCAL_NOTES]` |

## 0A2 EPANET 水力基准与陷阱（`fixtures/0a2/`）

| 文件 | 验证内容 |
| --- | --- |
| `Net1.inp` | [OWA v2.2 原始算例](https://github.com/OpenWaterAnalytics/EPANET/blob/4d8d82ddc260fce216af9321fc3d9a4646ac6827/example-networks/Net1.inp)，许可见 [MIT](../native/epanet/upstream/LICENSE)。参照同提交 `tests/outfile/test_output.cpp` 的第二个节点压力和第二条连接流量前三期数值，绝对误差须小于 0.02 原单位。逐帧核对完整序列。 |
| `low.inp` | 单时段，DDA 负压和警告，PDA 显式指定压力和指数。 |
| `emitter.inp` | 双分类需水模式及全局倍率产生 6、8.4、9.6 L/s，在 DDA 和 PDA 下分别验证漏损扣除与守恒。 |
| `peak.inp` | 15 分钟水力步，1 小时报告步，压力最低和速度最高均落在第 900 秒。 |

在根目录运行 `cargo test -p hydro-worker -- --nocapture` 可复核序列、工程事实、中文路径、异常输入及真实父子 PID 的超时清理。

## 0A3 SWMM 5.2.4 自建回归算例（`fixtures/0a3/`）

| 文件 | 核验内容 |
| --- | --- |
| `partial.inp` | 直径 1 m、长 100 m、坡度 0.01、曼宁 n 0.013 的圆管，恒定流量 2.185 m³/s。按 θ = 2 acos(1 − 2h/D) 核对 (θ − sin θ)/(2π)，与 SWMM 圆管查表结果允许相差 0.0003。 |
| `peak.inp` | 动力波，1 秒演进、600 秒报告。第 15 分钟的入流尖峰触发溢流。PIPE 和 PULSE 在模型中均排第二，另有干管 EMPTY 和控制构筑物 BYPASS。改为 300 秒报告并只选两项，可复核子集映射和 Summary 清理。 |
| `external.inp`、`边界 （脉冲）.dat` | 独立时序文件。测试在副本中将 00:15 入流从 1 改为 6 m³/s，核对源模型、物化字节、外部依赖哈希、缓存键与流量。 |
| `rain.inp`、`降雨 （设计）.dat` | 标准雨量站文件、2.5 ha 汇水区和 TSS，核对径流、演进和水质三项连续性误差及雨量临时文件清理。 |

运行 `cargo test --locked --offline -p hydro-worker -- --nocapture` 查看实测值。测试还会生成 32 条独立管渠以验证线程限额，构造失效热启动文件、越权写入、缺失连续性段和损坏二进制输出。所有变体位于测试目录，原夹具保持不变。

## 0A4 官方基准与端到端回归（`fixtures/0a4/`）

| 文件 | 来源与核验内容 |
| --- | --- |
| `Example1.inp` | [USEPA 回归套件固定版本](https://github.com/USEPA/swmm-nrtestsuite/blob/f3fa3e903581edbf8bf7d4a1c676c9b3b326ff94/public/examples/Example1.inp)。源码包不含该文件。测试前在项目根目录运行 `./tools/prepare-example1.ps1`，可用 `-SourceFile` 指定离线副本。SHA-256 为 `B13771411BBD35EC0E30AE357B9D47536114A809235024E6183F6F04FEC3DF2E`。 |

`Example1.inp` 由 `crates/hydro-worker/tests/regression_matrix.rs` 核验：单位 `CFS`/`ft`/`ft/s`，14 个节点（`node_ids[1] == "10"`）、13 条管段、36 个 3600 s 报告期；径流、演进、水质三项连续性误差均为实测值（`Balance::Measured`）；报告峰值流量 ≥ 4.63 cfs、峰值流速 ≥ 5.89 ft/s、峰值管渠相对水深 ≈ 1.0，且内部峰值不低于报告峰值。同一集成测试文件还覆盖：升径 Patch 的逐字节隔离与求解前后对比（EPANET `low.inp`、SWMM `partial.inp`）、US/SI 单位端到端换算往返、崩溃后父子进程清理与截断 `response.json` 容错、以及带本地 `[BACKDROP]` 外部依赖文件的 DDA/PDA 对比。运行 `cargo test -p hydro-worker --test regression_matrix -- --nocapture` 可查看全部实测值。

## 其他测试数据

- `0c2/mixed-diameters.inp` 是双管径合成算例，用于验证不同充满度限值。
- `0d2/` 是导入、坐标转换与拓扑修复测试用的小型数据集。目录中的坐标和单价均不得用作工程依据。
- `0d2/malformed-input/` 包含刻意构造的无效文件、外部关系和不安全的归档路径，供解析器拒绝测试。不要直接打开或解压这些文件。
