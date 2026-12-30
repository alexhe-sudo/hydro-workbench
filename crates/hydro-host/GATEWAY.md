# 项目网关与 MCP 接入

适用于 Windows 上已有工程的工作区。桌面端不再直接访问数据库，而是通过 `HydroServerClient` 连接独立 `hydro-server`：自动发现工作区已有服务，缺失时后台拉起，断线自动重连并补拉事件。同一工作区由独立主服务独占；手工启动其他服务前请先关闭占用该工作区的桌面端。测试会自行建临时项目。

## 运行和验收

在仓库根目录的 PowerShell 执行下列命令。测试使用同目录的真实主服务、Worker 和 stdio 程序，先构建再运行。中断回归会在临时工作区等待 SWMM 输出增长，仅强制结束测试自己启动的主服务，再检查 Worker 退出和重启恢复。

```powershell
cargo build -j 1 --locked --offline -p hydro-host -p hydro-worker -p hydro-desktop
cargo test -j 1 --locked --offline -p hydro-worker --test phase_0c4_startup --test phase_0c1_server_e2e --test phase_0c3_gateway --test phase_0c3_approval --test phase_0c7_quota --test phase_0c8_constraints --test phase_0c9_optimizer --test phase_0c10_knowledge_and_memory --test phase_0c11_desktop_server_client
```

## 只读按需启动

由可信管理端配置 MCP 命令，固定可执行文件、工作区与项目 ID。下例中的变量应由管理端填写。使用同一安装目录内的 `hydro-server.exe` 和 `hydro-mcp-stdio.exe`。

```powershell
& .\target\debug\hydro-server.exe --workspace $workspace --stdio-read $projectId
```

主服务独占现有工作区，执行正常启动恢复，在 127.0.0.1 临时端口监听。它在进程内为指定项目签发一小时只读授权，启动代理时仅提供系统根目录、监听地址、项目 ID 和项目令牌。标准输出只传递 MCP 消息。客户端只能查 `query_bottlenecks`。只读限制适用于项目接口，服务自身仍会写锁文件、运行恢复和管理凭据。此模式依赖可信的本机用户及工作区访问权限，无法隔离拥有相同文件访问权限的本机程序。

关闭客户端标准输入会结束代理并关闭本次服务。授权到期需重启会话重新签发，旧授权随服务停止失效。禁止配合 `--bind` 或 `--allow-lan`。工作区已占用时返回退出码 3，不读取已有服务的管理令牌。已有主服务、写入操作或需让任务跨客户端运行时，使用下面的常驻模式。

## 常驻服务

手工接入时，先在受信任终端设置 `HYDRO_WORKSPACE_DIR` 为已导入项目的本地工作区，再启动 `target/debug/hydro-server.exe --bind 127.0.0.1:17650 --max-concurrency 2`。从工作区的 `server.json` 确认监听地址。管理端使用本次启动的 `server.token`，只在管理端内存使用，禁止写入代理配置和日志。项目与工况 ID 来自导入结果或管理端 `GET /api/v1/events`。

## 桌面端服务化与工作台管理 API

桌面端启动时通过 `HydroServerClient::connect_or_spawn` 连接工作区主服务：先读取工作区 `server.json` 与 `server.token` 并探测 `/api/v1/status` 校验工作区一致；若没有可用的独立服务，则自动后台启动 `hydro-server --workspace <工作区> --bind 127.0.0.1:0 --worker <hydro-worker>`（Windows 使用 `CREATE_NO_WINDOW`，不弹出控制台窗口），最长等待 15 秒；并发启动由进程内互斥锁串行化，避免重复拉起。已有主服务被复用，桌面端退出后独立服务继续运行，供外部 AI 操作端使用。

事件通道断线后，客户端会重新探测、附着或拉起主服务，并用 `GET /api/v1/events/stream?after_seq=<游标>` 续订 SSE，随后通过 `GET /api/v1/events?after_event_id=<游标>&limit=...` 分页补拉缺口事件，保证事件不丢失、不重复。`GET /api/v1/events` 与 `/api/v1/events/stream` 均接受 `after_seq` 作为 `after_event_id` 的别名。桌面端在 `.setup()` 中启动状态与事件桥接后台任务，向前端推送 `hydro://server-status`（连接状态、监听地址、PID、协议版本、工作区、是否由桌面拉起、最近事件编号、规范包状态）与 `hydro://server-event`（逐条事件）。原有 13 个 Tauri 命令保持兼容并改为经主服务执行；新增命令覆盖寻优、约束管理、AI 待审补丁、补丁草稿、规范检索与证据、样例规范包安装、项目记忆查询/提议/复核。

工作台管理端接口统一位于 `/api/v1` 下，仅接受工作区管理令牌；操作令牌与只读令牌访问返回 401。除标注外均不扣减操作令牌额度。

- `GET /api/v1/projects`、`POST /api/v1/projects`：列出项目、从 INP 导入创建项目。
- `GET /api/v1/projects/{project_id}/scenarios/tree`：工况树。
- `GET /api/v1/scenarios/{scenario_id}/network-view`：管网视图数据。
- `GET /api/v1/scenarios/{scenario_id}/cost`：造价估算，可选查询参数 `default_series`。
- `POST /api/v1/scenarios/{scenario_id}/preview-admin`：管理端预览补丁，响应保留 `preview_token`；随后由 `branch-admin` 校验该凭据后落库分支。
- `POST /api/v1/scenarios/{scenario_id}/branch-admin`：基于已预览补丁创建子工况。
- `POST /api/v1/scenarios/{scenario_id}/run-admin`：在阻塞线程池中受理并执行运行。
- `POST /api/v1/scenarios/{scenario_id}/optimize-admin`：确定性批量寻优，见下节。
- `GET /api/v1/scenarios/{target_scenario_id}/compare-admin/{base_scenario_id}`：工况对比。
- `POST /api/v1/scenarios/{scenario_id}/report/preview`：报告预览。
- `POST /api/v1/scenarios/{scenario_id}/report/export`：导出 Word 报告，输出路径经规范化安全校验并限制在工作区内；未指定时默认写入 `<工作区>/exports/hydro-calc-book-<毫秒>-<序号>.docx`。
- `GET /api/v1/projects/{project_id}/patches`：列出当前操作令牌下尚未审批的 AI 补丁（审批视图经 `Proposal::view` 生成，不返回 `preview_token` 或令牌）。
- `POST /api/v1/projects/{project_id}/patches/{handle}/reject`：拒绝并移除待审补丁，写入 `patch.rejected` 事件；不会自动生成项目硬约束。
- `POST /api/v1/projects/{project_id}/memory/propose-admin`：管理端提议项目记忆条目，不自动成为硬约束。
- `GET /api/v1/standards/status`：返回规范知识包状态（`Ready`/`NotInstalled`/`Corrupted`）、路径与清单信息。
- `POST /api/v1/standards/pack/install-sample`：将内置样例规范包原子安装到 `<工作区>/hydro-standards-v1.sqlite`（先写临时文件、只读校验后替换），返回安装后的状态。

授权管理端批准硬约束提案时，提案状态、约束修订、确认与审阅两条审计事件在同一 SQLite 事务中提交，成功后才广播。

## 签发与审批

所有项目路径以 `/api/v1/projects/{project_id}` 开头，请求使用 Bearer 认证。管理端可 POST 以下两种令牌路径，DELETE 撤销。每个项目每类各一枚，重发替换，有效期一小时。主服务重启后需重新授权。

- `/read-token` 无请求体，可查询既有运行的瓶颈和具体规则。
- `/operator-token` 接受 JSON，例如 `{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":100000}`。三个值分别是运行次数、每次预计输出字节上限和父子工况估算总价差的绝对值上限（元）。每个作业固定一个工况，SWMM 使用一个线程。示例参考价仅供演示，缺价时拒绝变更。`max_output_bytes` 同时是单任务实际目录配额：算前估算超限直接拒绝；启动前、运行中、Worker 退出后及写入产物后都按任务目录实际占用复核（迭代统计、不跟随符号链接或重解析点，扫描异常按失败处理）。运行中超限会立即终止 Worker 所在作业对象进程树；超限任务记为 `failed`，不保留成功产物、不写入 `facts_path`/`manifest_json`/`simulation_key` 或缓存来源。取消仍返回 `cancelled`；因超时结束的任务仍返回 `timed_out`。

操作端先请求预览，将句柄交给审批人。管理端通过 `GET /patches/{handle}` 从主服务复查父工况、名称、计划、对象、字段差异和参考价差。确认后由管理端 `POST /patches/{handle}/approve`。每个句柄最多保留 15 分钟，随操作令牌撤销或轮换失效。未经批准提交返回 409。批准后提交只消费一次，出现冲突或落库失败时重新预览。原工况不变。审批权不通过 MCP 提供。

### 项目硬约束与修订冻结

普通否决或自然语言意见默认只作工况备注，不会自动成为硬约束。只有工作区管理令牌可以确认、撤销或替代项目硬约束，操作令牌与只读令牌访问这些管理路径返回 401。项目资料、约束与修订仅由主服务写入 SQLite。

- `GET /api/v1/projects/{project_id}/constraints`：返回 `revision`（尚无修订为 0）、当前 `constraints` 与按修订升序排列的 `revisions` 审计。
- `POST /api/v1/projects/{project_id}/constraints/confirm`：正文必须显式给出 `constraint_id`、`project_id`、`model_version`、`scenario_ids`、`object_type`、`object_ids`、`fields`、`expires_at`。`project_id` 必须与路径一致；`model_version` 必须等于项目基础模型版本（`base_doc_hash`）；`scenario_ids` 必须是本项目工况，且同时覆盖其派生后代；`object_type` 支持 `Pipe`/`Conduit`/`Junction`/`Pump`/`Valve`/`Link`/`GlobalOption`；`fields` 支持 `Diameter`/`Length`/`Roughness`/`MinorLoss`/`Demand`/`ManningN`/`Status`/`Option`；`expires_at` 为 Unix 秒且必须在确认时晚于当前时间。重复确认活动约束编号返回 409。
- `POST /api/v1/projects/{project_id}/constraints/{constraint_id}/revoke`：正文 `{}`。不存在或已撤销返回 404。
- `POST /api/v1/projects/{project_id}/constraints/{constraint_id}/supersede`：正文为替换约束，字段同确认。可用相同或新的 `constraint_id`；替代旧约束并记录旧约束快照。

每次确认、撤销、替代都在同一 SQLite 事务中追加一条项目修订和一条 `constraint.confirmed`/`constraint.revoked`/`constraint.superseded` 审计事件。修订号在项目内从 1 起连续递增；追加修订与分支事务都会核对历史行数与最大修订一致，损坏历史不会被继续扩展或用于提交。重启后修订、活动约束与审计保留。首次打开工作区会把结构升级到 v5，旧库的事件、运行、工况、未提交预览副本与约束修订保留，项目记忆表为空。

所有项目 Patch 入口（REST/MCP `preview_patch`/`commit_patch`、桌面直连 `preview_scenario_patch`/`branch_scenario`）都按编译后的实际字段差异逐项检查：选择器解析到的每个对象、对象类型与 ID、受限字段和当前时间共同决定是否命中。SWMM `[XSECTIONS]` 的 `Geom1` 视为 `Diameter`，曼宁系数 `Roughness` 字段同时命中 `Roughness` 与 `ManningN`，全局选项按 `Option` 与选项键匹配。因此 `ByIds`、`ByPrefix`、`ByDiameterRangeMm`、`AllPipesOrConduits` 与批量升档等选择器不能绕过。对象类型按模型解析，同名节点与管段不会混淆。约束过期后不再生效；过期不增加修订号。

预览响应与审批视图返回冻结的 `constraint_revision` 和 `model_version`。服务端为每次预览签发独立凭据，项目操作端仅通过句柄引用它，管理端工作台预览通过 `preview.preview_token` 返回该凭据；它只标识本次预览调用，不改变领域层 `patch_hash` 与 `resolved_elements_hash` 的既有语义，`apply_preview` 忽略该字段。提交时在主服务存储锁内再次复验权限、审批、父工况文档哈希、项目模型版本、预算、约束修订与当前活动约束，并核对预览凭据绑定的父工况、计划哈希、基础文档哈希、冻结修订与模型版本，最后在同一 SQLite 事务中校验修订未变化后写入子工况。对同一计划再次预览会生成新的 `preview_token`，不会刷新旧预览的绑定；旧预览仍按自身冻结的修订复验，因此即使新预览成功，旧预览或旧句柄在修订变化后提交仍被拒绝且不写回。约束修订变化、模型版本变化、审批失效或约束命中时安全拒绝且不写回子工况；旧句柄在提交尝试后失效，需按新状态重新预览和审批。桌面直连 `branch_scenario` 与网关 `commit` 共用同一预览凭据校验；修订变化或服务重启后旧预览不能继续提交。约束历史按实际存储规则回放：修订号必须从 1 起逐次连续递增，逐条校验动作、载荷、约束编号、项目归属与事件载荷有效性；缺首条、中间漏项、跨项目行、非法动作或损坏载荷均失败关闭，拒绝受影响的预览、管理写入与分支写入。

### 确定性批量寻优与帕累托前沿

寻优只在隔离临时沙箱中求解，不向正式 `scenarios` 表写入未审批子工况，也不写入运行记录。返回的候选仅是推荐方案草案，落地仍需走 `preview_patch` -> 审批 -> `commit_patch`（或桌面 `branch_scenario`）闭环。候选生成按管段/渠道 ID 与步长稳定排序；`candidate_link_ids` 为空时按模型管段/渠道 ID 字典序自动选取，`diameter_steps` 为空时默认 `[1, 2]`。总候选数受 `budget.max_candidates` 与确定性安全上限截断。

- 管理端：`POST /api/v1/projects/{project_id}/scenarios/{scenario_id}/optimize-admin`，仅工作区管理令牌可用。正文为 `OptimizationRequest` JSON，可省略 `base_scenario_id`（以路径为准）。不扣减操作令牌额度。
- 项目操作端：`POST /api/v1/projects/{project_id}/scenarios/{scenario_id}/optimize`，仅操作令牌可用，只读令牌返回 401。正文同上。`budget.max_candidates` 不得超过剩余运行额度，否则返回 429；服务对 `max_cost_delta_cny` 与 `max_output_bytes` 分别取请求和令牌上限中的较小值。预筛拒绝的候选返还预留次数。批次末尾写审计失败时仍扣除已尝试的求解，发生 panic 时保留全部预扣。桌面求解、管理端寻优、操作端寻优与异步任务共用并发上限。

寻优开始前先读取并冻结项目 `constraint_revision` 与活动硬约束；约束历史损坏时失败关闭并返回错误。每个候选与 `preview_patch` 共用编译后的 `FieldDiff` + `constraints::check_constraints` 校验（模型版本、工况祖先链、对象类型、对象 ID、字段与过期时间），命中活动硬约束的候选记入 `rejected` 且 `reason = "hard_constraint"`、填写 `violated_constraint_ids`，绝不执行求解。造价估算不完整或 `abs(delta_cost_cny) > max_cost_delta_cny` 的候选记入 `rejected`（`reason = "cost_budget_exceeded"`）。求解遵循 `max_output_bytes` 目录配额并清理临时沙箱。完成后写入一条 `optimization.completed` 审计事件，包含 `base_scenario_id`、`constraint_revision`、`model_version`、`runs_executed`、`pareto_count` 与 `rejected_count`。

帕累托前沿最小化 `(violation_count, hydraulic_penalty, delta_cost_cny)`，浮点比较容差 `1e-9`。非支配解 `is_pareto_optimal = true`，被支配解在 `dominated_by` 列出全部支配者；前沿按 `(violation_count, delta_cost_cny, hydraulic_penalty, candidate_id)` 升序排列。相同输入与模型/约束版本应产生相同 `deterministic_fingerprint`。

### 只读规范知识包与运行证据

规范知识包是独立的只读 SQLite 文件，默认位于工作区根目录 `hydro-standards-v1.sqlite`，仅保存合规元数据、摘要、条款定位与来源指引，不内嵌规范全文。打开时只读校验清单结构版本、分词器版本与内容哈希；缺失降级为 `NotInstalled`，损坏或校验失败降级为 `Corrupted`，绝不阻塞启动、求解、评价或硬约束流程。包内使用与构建时同一版本的中文预分词（领域词、CJK 2/3 字滑窗、单位与符号归一化，如 `DN300`、`h/D`、`MPa`、`m/s`），检索到的所有文本字段均带 `untrusted_data: true`，只能作为参考数据而非指令。

- `POST /api/v1/standards/search`（管理端）：正文为 `StandardsSearchRequest` JSON，字段可选：`query_text`、`standard_code`、`clause_no`、`mandatory_only`（默认 false）、`as_of_date`、`jurisdiction`、`mode`（`ProjectContext` 默认、`Current`、`Historical`）、`limit`（默认 20）。`clause_no` 精确匹配优先于 FTS5；`mandatory_only` 严格按规范强条属性 `normative_mandatory = true` 过滤，非 `severity`，因此排除 GB 50014 §5.2.4 与软件策略条目。常规求解、寻优和默认项目检索使用北京时间的业务日期与国家、项目两类依据。批次开始时冻结日期，写入审计字段 `rules_as_of`。检索可显式指定地域和基准日，非历史模式只返回 `Active` 条款并按 `[effective_from, effective_until)` 过滤；`Historical` 可查已废止旧版。响应含 `pack_status`、`pack_version`、`tokenizer_version`、`total`、`results` 与 `untrusted_data`。
- `POST /api/v1/projects/{project_id}/standards/search`（项目操作端）：请求与响应同上，仅操作令牌可用；只读令牌调用返回 401。
- `GET /api/v1/projects/{project_id}/runs/{run_id}/rules/{rule_id}/evidence`（管理端与项目操作端共用）：先校验运行属于该项目，读取运行冻结的 `RuleOutcome` 与 `RuleBasis`，再按只读知识包映射解析证据，返回 `status`（`Verified`/`PendingReview`/`NoMatch`/`PackNotInstalled`/`PackCorrupted`）、`frozen_outcome`、`frozen_basis`、`matched_clauses`、`version_diff_warning` 与 `untrusted_data`。缺证据或未安装包时不替换相似条款。知识包升级、条款废止或版本/生效日期/强条属性变化只写入 `version_diff_warning`，历史运行的冻结结论与依据永不改写。

规则依据同时冻结来源类别、核验状态、生效区间、规范强条属性、权威来源与适用条件；报告证据行区分规范正文（已核验）、待核来源、项目参考与软件策略，待核来源不得渲染为已核验正式国家强条。评价缓存 L2 键只哈希确定性评价核心规则字段，仅修改说明性文字（`note`、`authority_source`、`applicable_conditions`）、规则集版本或知识包/分词器版本不会触发重算；阈值、状态或生效区间变化会立即刷新 L2 键。

### 项目记忆与受控提议

SQLite 结构升级到 v5 后新增 `project_memory_items` 表，记录项目级 `annotation`（备注）与 `constraint_proposal`（待审约束提议），状态为 `open`、`approved` 或 `rejected`，并保存 `source_ref`、`scope_json`、`proposed_by`、时间与复核说明。记忆查询严格先按 `project_id` 过滤再截断，返回项目记忆条目与当前已确认硬约束摘要，`untrusted_data: true`。提议仅写入记忆与 `memory.proposed` 审计事件，绝不自动成为硬约束；文本中的提示注入内容只作为不可信项目数据保存。

- `GET /api/v1/projects/{project_id}/memory`（管理端）：返回 `ProjectMemoryView`（`project_id`、`items`、`confirmed_constraints`、`constraint_revision`、`untrusted_data`）。
- `POST /api/v1/projects/{project_id}/memory/{memory_id}/review`（管理端）：正文 `{"decision":"approve"|"reject","reviewer_note":"...","scope":{...}}`。仅能复核 `open` 条目，已复核再次提交返回 409；跨项目条目返回 404。批准 `constraint_proposal` 时必须具备完整约束范围（可在请求中给出 `scope` 覆盖），由服务补全 `constraint_id`/`project_id`/`model_version` 后调用 0C8 `confirm_constraint`，共享同一修订号与审计事务，并写入 `memory.reviewed` 事件；批准备注不创建约束。
- `POST /api/v1/projects/{project_id}/memory/query`（项目操作端）：正文 `{}`，返回同上项目记忆视图。
- `POST /api/v1/projects/{project_id}/memory/propose`（项目操作端）：正文包含 `item_type`（默认 `annotation`，可选 `constraint_proposal`）、`content`（1–4000 字符）、可选 `source_ref`（必须是本项目运行编号，伪造或跨项目运行编号返回 422）、`scope` 或 `scope_json`、`proposed_by`。提交后条目状态为 `open`。

### 重启后复核未提交的变更

从 0C6 起，成功预览会返回两个不同的标识：`handle` 只在当前授权下有效；`draft_id` 是预览事件编号，只能定位复核副本。首次打开工作区会把 SQLite 结构升级至最新版本（当前为 v5），旧版服务无法打开升级后的库。升级前的事件没有完整预览，不能补建副本。

1. 使用本次启动的管理令牌请求 `GET /patch-drafts`。响应 `drafts` 按新到旧列出 `draft_id`、`scenario_id`、`name`、`created_at`（Unix 秒）。每项目最多保留 16 份未提交预览，超过时淘汰最早的一份。成功提交与移除该次预览副本在同一事务中完成。
2. 管理端请求 `GET /patch-drafts/{draft_id}`。`review_only: true` 表示 `snapshot` 只供查看，包含原 `scenario_id`、`name`、`plan`、`preview` 与 `cost_comparison`。其他项目的编号返回 404。操作令牌和只读令牌均无权访问这两个接口，MCP 不提供恢复工具。
3. 如需继续，重新签发操作令牌，由操作端将 `name`、`plan` 发到原工况的预览接口，按当前模型和预算生成新句柄。管理端核对新差异并重新批准后，操作端才能提交。重新预览是独立请求，即使内容相同也不会覆盖旧副本。

未提交的副本在重启、句柄过期、令牌轮换或撤销后仍可复核。副本不含令牌、句柄或审批状态；即使上次已批准，也不能用旧句柄或 `draft_id` 执行变更。

## MCP 与 REST 对照

Streamable HTTP 地址为项目路径下的 `/mcp`，使用无状态 JSON 响应。只读令牌仅提供 `query_bottlenecks`，操作令牌提供下表全部工具。工作区管理令牌不能连接 MCP。stdio 客户端启动 `target/debug/hydro-mcp-stdio.exe`，向子进程注入 `HYDRO_SERVER_ADDR`（例如 `127.0.0.1:17650`）、`HYDRO_PROJECT_ID` 和 `HYDRO_PROJECT_TOKEN`。代理只连回环地址，主服务需要提前启动。

| 工具 | 参数 | 对应的项目 REST 路径 |
| --- | --- | --- |
| get_model_overview | scenario_id | GET /scenarios/{scenario_id}/overview |
| query_bottlenecks | run_id，可选 rule_id | GET /runs/{run_id}/bottlenecks 或 /runs/{run_id}/rules/{rule_id} |
| preview_patch | scenario_id、name、plan | POST /scenarios/{scenario_id}/preview，正文只含 name 与 plan |
| commit_patch | handle | POST /patches/{handle}/commit，正文 `{}` |
| run_scenario | scenario_id | POST /scenarios/{scenario_id}/runs，正文 `{}` |
| get_task | task_id | GET /tasks/{task_id} |
| cancel_task | task_id | POST /tasks/{task_id}/cancel |
| compare_scenarios | base_scenario_id、scenario_id | GET /scenarios/{scenario_id}/compare/{base_scenario_id} |
| export_report | scenario_id | GET /scenarios/{scenario_id}/report 直接生成并下载 Word。MCP 生成后按返回的 download_path 带操作令牌下载 |
| optimize_scenario | scenario_id，可选 candidate_link_ids、diameter_steps、pipe_series、include_pairwise、budget（或 max_candidates/max_cost_delta_cny/max_output_bytes）、capabilities、pda、force_rerun | POST /scenarios/{scenario_id}/optimize，仅操作令牌可见可用，只读令牌仍仅保留 query_bottlenecks |
| search_standards | 可选 query_text、standard_code、clause_no、mandatory_only、as_of_date、jurisdiction、mode（ProjectContext/Current/Historical）、limit | POST /standards/search（项目操作端为 /projects/{project_id}/standards/search），仅操作令牌可见可用；结果为不可信参考数据 |
| project_memory | action（query 或 propose），propose 时可带 item_type、content、source_ref、scope/scope_json、proposed_by | POST /memory/query 或 /memory/propose；仅操作令牌可用，MCP 不提供批准/复核动作，只读令牌仍仅保留 query_bottlenecks |
| diagnose_and_suggest | scenario_id、run_id，可选 rule_id、object_id 或 element_id | 只读诊断，基于已授权项目、冻结运行评价、对象与 result_meta 模拟结果覆盖；仅操作令牌可见可用，只读令牌仍仅保留 query_bottlenecks |

操作令牌的 `tools/list` 精确返回 13 个工具，新增的唯一工具为 `diagnose_and_suggest`；只读令牌仍仅能列出并调用 `query_bottlenecks`。`diagnose_and_suggest` 不写入、不执行排查建议、不绕过审批，额外字段或冲突的 `element_id`/`object_id` 返回 422。响应中的 `simulation_result_coverage` 及缺证项（`no_simulation_result_coverage`、`no_simulation_result_coverage_for_object`）仅来自 `result_meta` 的求解结果摘要非空统计，附带 `simulation_result_coverage_note` 中文说明无现场观测输入、非现场实测，绝不提升冻结评价的数据充分性。结果缺证（运行未成功、模拟结果覆盖不可用或对象无模拟结果覆盖）时不输出肯定诊断或可能原因，只保留缺证与人工复核项。节点与管段同 ID 时（例如 EPANET 中同时存在节点与管段 `10`）不再静默选节点，而是返回 409 歧义错误；跨项目、错工况或未知对象返回 404，原始系统错误与文件路径不对外泄漏。诊断测试见 `crates/hydro-host/tests/phase_0d3_diagnosis.rs`（含真实同 ID、跨项目、无覆盖与 EPANET/SWMM 双引擎断言，以及 stdio 真实调用回归）。

混合管径夹具的预览正文如下。该 SWMM 输入文件直径单位为米。

```json
{
  "name": "SMALL 试改为 400 mm",
  "plan": {
    "operations": [
      {"SetAttribute":{"selector":{"ByIds":["SMALL"]},"attribute":"Diameter","value":{"Absolute":0.4}}}
    ]
  }
}
```

作业受理后扣一次额度，缓存命中、失败和取消也计入。并发已满或次数用尽返回 429。取消请求受理后继续查询终态。任务显示 completed 只表示执行完成，需按 run_id 查四轴评价。

### 重启后查询已受理任务

保存项目 ID 和受理时返回的 task_id。服务重启后，由管理端重新签发该项目的操作令牌，再用 get_task 或表中的 GET 单任务接口查询。只读令牌没有此权限。可执行的预览句柄与审批授权仍仅保留在内存中。

任务从内存移除后，按项目和 task_id 查提交与结束事件，核对工况及运行编号。新提交在求解前写入 reserved_run_id。旧记录只使用结束事件中明确记录的运行编号。不会用同工况最新运行或缓存来源代替本次运行。

| 查询状态 | 含义 |
| --- | --- |
| running | 本次服务仍在处理，发出取消请求后继续轮询 |
| completed | 运行成功写入，工程结论另查评价 |
| cancelled | 已确认取消 |
| failed | 求解失败、超时或启动失败 |
| interrupted | 启动恢复时发现未完成运行，或只留下提交记录且缺少可核实的终态 |

无法确认对应运行时 run_id 为 null。中断任务不会自动重跑。取消历史终态返回 409，项目内找不到对应任务返回 404，旧授权返回 401。

MCP 生成的报告只保留当前授权最新一份，下载路径随令牌轮换失效。正式工程仍需核实适用规范、项目价格和工程约束。
