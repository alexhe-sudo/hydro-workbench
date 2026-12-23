# 项目网关与 MCP 接入

适用于 Windows 上已有工程的工作区。桌面端直接访问数据库，与主服务共用工作区独占锁。使用任一服务模式前请先关闭直开同一工作区的桌面端。测试会自行建临时项目。

## 运行和验收

在 `D:/Projects/hydro-workbench` 的 PowerShell 执行下列命令。测试使用同目录的真实 Worker 和 stdio 程序，先构建再运行。

```powershell
cargo build -j 1 --locked --offline -p hydro-host -p hydro-worker
cargo test -j 1 --locked --offline -p hydro-worker --test phase_0c4_startup --test phase_0c1_server_e2e --test phase_0c3_gateway --test phase_0c3_approval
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

## 签发与审批

所有项目路径以 `/api/v1/projects/{project_id}` 开头，请求使用 Bearer 认证。管理端可 POST 以下两种令牌路径，DELETE 撤销。每个项目每类各一枚，重发替换，有效期一小时。主服务重启后需重新授权。

- `/read-token` 无请求体，可查询既有运行的瓶颈和具体规则。
- `/operator-token` 接受 JSON，例如 `{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":100000}`。三个值分别是运行次数、每次预计输出字节上限和父子工况估算总价差的绝对值上限（元）。每个作业固定一个工况，SWMM 使用一个线程。示例参考价仅供演示，缺价时拒绝变更。输出预算按算前估算执行，未限制整个工作目录的实际占用。

操作端先请求预览，将句柄交给审批人。管理端通过 `GET /patches/{handle}` 从主服务复查父工况、名称、计划、对象、字段差异和参考价差。确认后由管理端 `POST /patches/{handle}/approve`。每个句柄最多保留 15 分钟，随操作令牌撤销或轮换失效。未经批准提交返回 409。批准后提交只消费一次，出现冲突或落库失败时重新预览。原工况不变。审批权不通过 MCP 提供。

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

保存项目 ID 和受理时返回的 task_id。服务重启后，由管理端重新签发该项目的操作令牌，再用 get_task 或表中的 GET 单任务接口查询。只读令牌没有此权限。预览与审批授权仍仅保留在内存中。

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
