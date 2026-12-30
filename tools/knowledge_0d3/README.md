# knowledge_0d3 — 离线规范源登记与只读知识包工具（0D3/0D4 交接）

仅使用 Python 标准库，独立离线运行；不访问网络、私密目录或凭据，不修改生产规则，
不内嵌规范全文。仓内没有真实授权材料：内置登记默认全部隔离或待核，没有任何正式可
引用来源；正式授权只能来自独立可信的人工审核清单（`--authorization-list`）。

## 文件

- `knowledge_0d3.py`：CLI（`tokenize`、`validate-registry`、`refresh-registry`、
  `import`、`build`、`verify`）；`validate-registry`/`refresh-registry`/`import`/
  `build` 均接受 `--authorization-list`。
- `lib/blake3_pure.py`：纯标准库 BLAKE3，与 Rust `blake3` 输出一致。
- `lib/tokenizer.py`：Rust `knowledge::tokenize_text`（`zh-pre-1`）的逐字符兼容实现。
- `lib/registry.py`：规范源登记校验、证据自洽哈希（仅元数据自洽，不等于授权）与独立
  人工审核清单校验。
- `lib/formula.py`：受限算术公式校对（仅数字、变量、`+ - * / **` 与白名单函数）。
- `lib/importer.py`：TSV/CSV 表格与 `[section]` 结构化文本块导入，校验页表、
  公式、授权范围、权威来源、独立审核授权与 Synthetic 隔离；不合格行进入
  `quarantined` 报告且不进入正式内容。
- `lib/gate.py`：编包前授权/证据/结构门禁（正式来源、Verified 条款与 verified 映射
  必须绑定独立人工审核清单）。
- `lib/pack_builder.py`：生成与 Rust 只读加载器兼容的 SQLite 包。
- `registry/verified_sources.json`：内置登记默认全部隔离或待核。GB 55026-2022、
  GB 50014-2021 标题与文义未经人工核定，登记为 `PendingReview`（无授权、无证据、
  无来源页）；GB 50014-2006 历史旧版与 DB31/T 2023 地方差异示意样例显式标记
  `Synthetic` 隔离，仅限独立测试资料，不得正式检索、规则映射或引用；GB 50013-2018、
  GB 55027-2022 保持 `Quarantined`。
- `registry/manual_review_authorization.json`：默认独立人工审核授权清单，为空
  （关闭状态）。任何来源都不得仅凭登记表自填 `Authorized`/`Verified` 或重算元数据
  哈希取得正式引用资格。
- `fixtures/`：内置默认夹具为关闭/待核演示，导入结果不包含任何正式条款、取值、
  适用条件或规则映射；`fixtures/synthetic/` 为明确隔离的合成测试资料（`SYN-*`，
  非真实标准），配套 `synthetic_authorization.json` 独立测试授权清单，仅用于
  历史/地方/部分废止/附注说明取值区分/授权门禁正负回归测试，不得合并进正式登记。

## 包格式与哈希

- 核心表与旧包一致：`pack_manifest`、`standard_clauses`、`rule_clause_mappings`、
  `standard_clauses_fts`。schema v1 旧包哈希为 `(clauses, mappings)` 的 BLAKE3，
  Rust 加载器继续只读兼容。
- schema v2 新增 `source_registry`、`clause_applicability`、`clause_values`、
  `clause_sources`、`reviewed_sources`；内容哈希覆盖
  `(2, clauses, mappings, sources, applicability, values, clause_sources,
  reviewed_sources)` 的紧凑 JSON UTF-8 BLAKE3，排序键与 Rust
  `extended_content_hash` 一致。
- `reviewed_sources` 仅由独立人工审核授权清单与来源登记交叉匹配派生（来源 +
  许可声明 + 内容指纹），不从内容 JSON 自填值采信。
- 分词器版本 `zh-pre-1`：领域词、CJK 2/3 字滑窗、单位/符号归一化（`DN300`、`h/D`、
  `MPa`、`m/s` 等）与 Rust 完全一致；Python 与 Rust 编包得到相同内容哈希。

## 导入格式

表格（TSV/CSV，首行表头，`#` 注释）：

- `pages.tsv`: `page_id, printed_page, pdf_page, locator, note`。条款/取值/公式的
  `page_id` 必须存在于页表，否则隔离。
- `clauses.tsv`: `clause_uid, standard_code, edition, clause_no, title, summary,
  explanation_summary, table_note, jurisdiction, effective_from, effective_until,
  status, superseded_by, normative_mandatory, source_category, verification_status,
  source_page, authorization_scope, authority_source, page_id, source_id`。
- `values.tsv`: `clause_uid, value_key, value_text, unit, value_kind, page_id,
  source_page, note`；`value_kind` 区分 `normative_limit`、`reference_value`、
  `local_difference`、`project_reference`、`software_strategy`、`table_note`、
  `explanation`，附注/说明不作为数值取值。
- `applicability.tsv`: `clause_uid, key, value`（如 `region`、`discipline`、
  `scenario_type`）。
- `mappings.tsv`: `rule_id, clause_uid, mapping_status, note`。
- `formulas.tsv`: `formula_id, clause_uid, expression, expected, tolerance,
  variables, unit, page_id, note`；表达式白名单求值并与期望值在容差内比对，失败隔离条款。

结构化文本块（`--structured`）：`[page]`、`[clause]`、`[value]`、`[applicability]`、
`[mapping]`、`[formula]` 段，字段 `key: value`，多行值用 `key: |` 加缩进。

## 独立人工审核授权清单格式

```json
{
  "authorization_version": "0d4-1",
  "entries": [
    {
      "source_id": "SYN-TEST-002",
      "standard_code": "SYN-TEST-002",
      "edition": "synthetic",
      "license": "与来源登记 license_notice 完全一致的许可声明",
      "content_fingerprint": "64 位小写十六进制内容指纹（与来源登记 evidence_hash 一致）"
    }
  ]
}
```

- 清单必须独立于登记表提供，不由工具生成；缺省清单为空，正式路径关闭。
- 登记表自填 `Authorized`/`Verified` 且 `evidence_hash` 自洽仍不构成授权；必须存在
  清单条目且 `source_id`、`standard_code`、`edition`、`license`、
  `content_fingerprint` 与来源登记逐项匹配。
- `Synthetic` 状态或 `Synthetic` 辖区的来源永远不可正式引用，即使清单误列也不生效。

## 门禁

- 正式来源必须 `authorization_status=Authorized`、`evidence_status=Verified`、授权范围/
  权威来源/证据哈希/页定位非空，证据哈希与规范化来源元数据一致，且被独立人工审核
  清单逐项匹配；否则登记校验失败或导入隔离、编包门禁拒绝。
- `Verified` 规范正文条款必须有授权范围、权威来源、页定位及至少一个已登记且经独立
  人工审核清单授权的来源链接；`verified` 规则映射只能指向此类条款；否则隔离/拒绝。
- `Synthetic` 辖区条款不能进入正式内容；显式 `Synthetic` 来源不可作为正式来源。
- Rust 只读加载器同时校验清单版本、分词器版本、内容哈希；v2 正式检索与规则映射
  再次要求条款链接到 `reviewed_sources` 指纹匹配的正式来源，过滤 `PendingReview`、
  缺失授权/证据或未审核的伪造样例，故障降级为 `NotInstalled` / `Corrupted`。

## 常用命令

```bash
# 内置默认登记（全部隔离/待核，空授权清单，正式路径关闭）
python tools/knowledge_0d3/knowledge_0d3.py validate-registry \
  --registry tools/knowledge_0d3/registry/verified_sources.json \
  --authorization-list tools/knowledge_0d3/registry/manual_review_authorization.json
python tools/knowledge_0d3/knowledge_0d3.py import \
  --registry tools/knowledge_0d3/registry/verified_sources.json \
  --authorization-list tools/knowledge_0d3/registry/manual_review_authorization.json \
  --pages tools/knowledge_0d3/fixtures/pages.tsv \
  --clauses tools/knowledge_0d3/fixtures/curated_clauses.tsv \
  --values tools/knowledge_0d3/fixtures/values.tsv \
  --applicability tools/knowledge_0d3/fixtures/applicability.tsv \
  --mappings tools/knowledge_0d3/fixtures/mappings.tsv \
  --formulas tools/knowledge_0d3/fixtures/formulas.tsv \
  --out target/tmp/d4-D2/content.json --report target/tmp/d4-D2/import-report.json

# 独立 SYN 合成测试资料（仅测试；配套独立测试授权清单）
python tools/knowledge_0d3/knowledge_0d3.py import \
  --registry tools/knowledge_0d3/fixtures/synthetic/synthetic_registry.json \
  --authorization-list tools/knowledge_0d3/fixtures/synthetic/synthetic_authorization.json \
  --pages tools/knowledge_0d3/fixtures/synthetic/synthetic_pages.tsv \
  --clauses tools/knowledge_0d3/fixtures/synthetic/synthetic_clauses.tsv \
  --values tools/knowledge_0d3/fixtures/synthetic/synthetic_values.tsv \
  --applicability tools/knowledge_0d3/fixtures/synthetic/synthetic_applicability.tsv \
  --mappings tools/knowledge_0d3/fixtures/synthetic/synthetic_mappings.tsv \
  --formulas tools/knowledge_0d3/fixtures/synthetic/synthetic_formulas.tsv \
  --out target/tmp/d4-D2/syn-content.json --report target/tmp/d4-D2/syn-report.json --strict
python tools/knowledge_0d3/knowledge_0d3.py build \
  --content target/tmp/d4-D2/syn-content.json \
  --authorization-list tools/knowledge_0d3/fixtures/synthetic/synthetic_authorization.json \
  --out target/tmp/d4-D2/syn.sqlite --pack-version 2.0.0
python tools/knowledge_0d3/knowledge_0d3.py verify --pack target/tmp/d4-D2/syn.sqlite
```

Rust 回读与检索测试：`cargo test --locked --offline -p hydro-worker --test phase_0d3_knowledge`。
