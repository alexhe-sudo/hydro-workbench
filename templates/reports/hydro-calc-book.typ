// 给排水工程计算书 Typst PDF 静态母版。
// 所有用户数据通过 `--input data=@data.json` 传入（隔离临时目录内相对文件），模板不读取任何外部文件或网络资源。
#let raw-data = sys.inputs.at("data")
#let data = if raw-data.len() > 0 and raw-data.slice(0, 1) == "@" {
  json(raw-data.slice(1))
} else {
  json(bytes(raw-data))
}

#set document(title: str(data.metadata.report_title))
#set page(
  paper: "a4",
  margin: (x: 1.5cm, y: 1.7cm),
  footer: context [
    #text(size: 8pt, fill: luma(90))[第 #counter(page).display() 页]
  ],
  footer-descent: 1.2em,
)
#set text(
  font: (
    "Microsoft YaHei",
    "SimHei",
    "Noto Sans CJK SC",
    "Source Han Sans SC",
    "SimSun",
    "Arial",
  ),
  size: 9pt,
  lang: "zh",
  region: "cn",
)
#set par(leading: 0.65em, justify: true)
#set table(inset: 3.5pt)

// 标题与表题使用 sticky 块与后文粘连，避免落单在页尾。
#let h1(t) = block(sticky: true, above: 1.1em, below: 0.55em, text(size: 14pt, weight: "bold", fill: rgb("#1F3864"), t))
#let h2(t) = block(sticky: true, above: 0.9em, below: 0.45em, text(size: 10.5pt, weight: "bold", fill: rgb("#1F5A92"), t))

// 按实际渲染顺序连续编号表格，避免条件分支造成跳号。
#let table-counter = counter("hydro-table")
#let caption(t) = {
  table-counter.step()
  block(
    sticky: true,
    above: 0.85em,
    below: 0.35em,
    align(center, text(size: 8.5pt, fill: rgb("#333F4F"), context [表 #table-counter.display() #t])),
  )
}

#let cell(x) = if x == none { "N/A" } else { str(x) }

// 长标识在分隔符与长串间插入零宽断行机会，保留完整内容且不跨列覆盖数值。
#let brk(s) = {
  let out = ""
  let run = 0
  for c in s.clusters() {
    if c == "." or c == "_" or c == "/" or c == ":" or c == "-" or c == "," or c == ";" or c == "(" or c == ")" or c == "[" or c == "]" {
      out += c + "\u{200B}"
      run = 0
    } else {
      out += c
      if c.match(regex("^[A-Za-z0-9]$")) != none {
        run += 1
        if run >= 8 {
          out += "\u{200B}"
          run = 0
        }
      } else {
        run = 0
      }
    }
  }
  out
}

#let grid(cols, headers, rows) = {
  set text(size: 7.8pt)
  set par(justify: false, leading: 0.55em)
  let body-rows = if rows.len() == 0 {
    (headers.map(_ => "无"),)
  } else {
    rows
  }
  table(
    columns: cols,
    stroke: 0.4pt + rgb("#8EA9C1"),
    align: left + top,
    fill: (_, y) => if y == 0 { rgb("#DCE6F1") } else { white },
    table.header(..headers.map(h => text(weight: "bold", fill: rgb("#1F3864"), brk(str(h))))),
    ..body-rows.flatten().map(x => brk(cell(x))),
  )
}

// 封面标题
#align(center, text(size: 19pt, weight: "bold", fill: rgb("#1F3864"), data.metadata.report_title))
#v(0.2em)
#align(center, text(size: 9pt, fill: rgb("#5B6B7C"), "给排水工程计算书 · Typst PDF 渲染"))
#v(0.5em)
#{
  set par(justify: false, leading: 0.55em)
  table(
    columns: (30%, 70%),
    stroke: 0.4pt + rgb("#8EA9C1"),
    inset: 4pt,
    align: left + top,
    [报告编号], [#brk(cell(data.metadata.report_id))],
    [项目名称], [#brk(cell(data.metadata.project_name))],
    [项目编号], [#brk(cell(data.metadata.project_id))],
    [专业方向], [#brk(cell(data.metadata.discipline))],
    [场景名称], [#brk(cell(data.metadata.scenario_name))],
    [场景编号], [#brk(cell(data.metadata.scenario_id))],
    [场景类型], [#brk(cell(data.metadata.scenario_type))],
    [计算引擎], [#brk(cell(data.metadata.engine_name + " " + data.metadata.engine_tag))],
    [规则集], [#brk(cell(data.metadata.ruleset_id + " " + data.metadata.ruleset_version))],
    [模型文档哈希], [#brk(cell(data.metadata.doc_hash))],
    [运行编号], [#brk(cell(data.metadata.run_id))],
    [模拟键], [#brk(cell(data.metadata.simulation_key))],
    [生成时间], [#brk(cell(data.metadata.generated_at))],
    [编制说明], [#brk(cell(data.metadata.author_note))],
  )
}

// 1 项目与场景概况
#h1[1 项目与场景概况]
本计算书记录项目、场景、计算引擎、规则集与模型基线，并分节给出四轴评价、关键指标、规范核查、造价估算、方案对比与证据溯源。

// 2 四轴评价结论
#h1[2 四轴评价结论]
#grid(
  (14%, 16%, 14%, 56%),
  ("评价轴", "状态码", "状态", "原因"),
  data.four_axis.rows.map(row => (row.axis_label, row.status_code, row.status_label, row.reasons)),
)
综合声明：#data.four_axis.overall_disclaimer

数值策略说明：#data.four_axis.numerical_policy_note

人工复核标记：#data.four_axis.human_review_flag

// 3 关键指标
#h1[3 关键水力指标]
#caption[关键指标汇总表]
#grid(
  (22%, 13%, 9%, 15%, 15%, 26%),
  ("指标名称", "数值", "单位", "关联元素", "时间/工况", "数据来源"),
  data.key_metrics.map(row => (row.label, row.display_value, row.unit, row.element_id, row.time_display, row.source_label)),
)

// 4 规范规则核查
#h1[4 规范规则核查]
#caption[规范规则核查表]
#grid(
  (20%, 16%, 9%, 12%, 11%, 10%, 10%, 12%),
  ("规则名称", "标准条款", "级别", "观测值", "阈值", "状态", "人工复核", "判定依据"),
  data.rule_checks.map(row => (row.name, row.standard_clause, row.severity, row.observed, row.threshold, row.status, row.review, row.reason)),
)

// 5 工程量与造价估算
#h1[5 工程量与造价估算]
#grid(
  (26%, 74%),
  ("项目", "内容"),
  (
    ("价目表", data.cost.price_book),
    ("造价完整性", data.cost.completeness),
    ("总长度", data.cost.total_length),
    ("已计价长度", data.cost.priced_length),
    ("未计价长度", data.cost.unpriced_length),
    ("总造价", data.cost.total_cny),
    ("总造价（万元）", data.cost.total_wan),
    ("未计价构件", data.cost.unpriced_elements),
  ),
)
造价口径说明：#data.cost.disclaimer
#caption[管材规格工程量与造价汇总表]
#grid(
  (16%, 12%, 12%, 18%, 20%, 22%),
  ("规格编号", "公称直径", "管段数", "长度", "综合单价", "小计"),
  data.cost.by_spec.map(row => (row.spec_id, row.dn, row.count, row.length, row.unit_price, row.subtotal)),
)

// 6 方案对比
#h1[6 方案对比]
#if data.comparison == none [
  本报告为单工况计算书，未指定对比基准工况（不适用）。
] else [
  #let cmp = data.comparison
  对比基准“#cmp.base_name”与目标“#cmp.target_name”：#cmp.metrics.len() 项指标、#cmp.rules.len() 项规则状态变化。

  基准造价：#cmp.base_cost；目标造价：#cmp.target_cost；差额：#cmp.delta_cost。

  造价口径说明：#cmp.cost_note

  #caption[方案关键指标对比表]
  #grid(
    (24%, 12%, 20%, 20%, 24%),
    ("指标名称", "单位", "基准方案", "目标方案", "变化量"),
    cmp.metrics.map(row => (row.label, row.unit, row.base, row.target, row.delta)),
  )
  #caption[方案规则状态变化表]
  #grid(
    (26%, 30%, 22%, 22%),
    ("规则编号", "标准条款", "基准状态", "目标状态"),
    cmp.rules.map(row => (row.rule_id, row.standard_clause, row.base_status, row.target_status)),
  )
]

// 7 图表
#h1[7 工程图表]
#if data.figures.len() == 0 [
  暂无可绘制工程图表。
] else [
  #for fig in data.figures [
    #block(breakable: false)[
      #if fig.image != none [
        #align(center, image(fig.image, width: 88%))
      ]
      #v(0.2em)
      #align(center, text(size: 8.5pt, fill: rgb("#333F4F"), fig.number + " " + fig.caption))
    ]
  ]
]

// 8 证据溯源
#h1[8 工程证据溯源]
#caption[证据溯源表]
#grid(
  (12%, 22%, 14%, 14%, 38%),
  ("溯源编号", "指标或规则", "展示值", "原始值", "来源依据"),
  data.evidence_traces.map(row => (row.trace_id, row.target, row.display_value, row.raw_value, row.source_basis)),
)

// 9 共享证据附录（与 Word 同源）
#pagebreak(weak: true)
#h1[9 共享证据附录]
本附录由 Word 与 Typst PDF 共用同一证据模型生成，逐项核对同源数值、四轴状态、造价口径、规范引用、人工复核、缺证清单与项目资料证据复核追溯。以上附录由共享证据模型自动生成；未提供的比选或造价信息以明确的缺省说明呈现。

来源：报告 #data.appendix.source.report_id；项目 #data.appendix.source.project_name（#data.appendix.source.project_id）；场景 #data.appendix.source.scenario_name（#data.appendix.source.scenario_id）；模型哈希 #data.appendix.source.doc_hash；运行 #data.appendix.source.run_id；模拟键 #data.appendix.source.simulation_key；规则集 #data.appendix.source.ruleset_id #data.appendix.source.ruleset_version。

人工复核标记：#data.appendix.human_review_flag

缺证摘要：#data.appendix.missing_summary。

#h2[9.1 同源数值]
#caption[共享证据附录：同源数值摘要]
#grid(
  (24%, 22%, 22%, 32%),
  ("指标名称", "展示值", "原始值", "来源"),
  data.appendix.numeric_rows.map(row => (row.label, row.display_value, row.raw_value, row.source)),
)

#h2[9.2 四轴状态]
#caption[共享证据附录：四轴状态]
#grid(
  (14%, 16%, 14%, 56%),
  ("评价轴", "状态码", "状态", "原因"),
  data.appendix.four_axis_rows.map(row => (row.axis_label, row.status_code, row.status_label, row.reasons)),
)

#h2[9.3 造价口径]
#caption[共享证据附录：造价口径]
#grid(
  (24%, 76%),
  ("项目", "内容"),
  data.appendix.cost_rows.map(row => (row.item, row.value)),
)

#h2[9.4 规范引用]
#caption[共享证据附录：规范引用]
#grid(
  (19%, 15%, 17%, 8%, 10%, 31%),
  ("规则编号", "规则名称", "标准条款", "级别", "引用状态", "来源依据"),
  data.appendix.citation_rows.map(row => (row.rule_id, row.rule_name, row.standard_clause, row.severity, row.citation_status, row.source_basis)),
)

#h2[9.5 人工复核]
#caption[共享证据附录：人工复核清单]
#grid(
  (18%, 15%, 16%, 9%, 10%, 32%),
  ("规则编号", "规则名称", "标准条款", "状态", "复核标记", "判定依据"),
  data.appendix.review_rows.map(row => (row.rule_id, row.rule_name, row.standard_clause, row.status_label, row.review_label, row.reason)),
)

#h2[9.6 缺证清单]
#caption[共享证据附录：缺证清单]
#grid(
  (16%, 28%, 56%),
  ("类别", "条目", "缺证说明"),
  data.appendix.missing_rows.map(row => (row.category, row.item, row.detail)),
)

#h2[9.7 项目资料证据复核追溯]
#data.appendix.project_evidence.snapshot_note

#caption[项目资料证据复核追溯（仅已确认记录）]
#{
  // 仅本节追溯表：普通条目行禁止跨页拆行，整行换页；超长（可能超过单页）的行仍允许拆分以保持可读。
  set text(size: 7.8pt)
  set par(justify: false, leading: 0.55em)
  let headers = ("编号", "文件名", "哈希", "页表行项", "原值与单位/换算", "复核人/日期/说明", "版本", "标记")
  let raw-rows = data.appendix.project_evidence.confirmed_rows.map(row => (
    row.evidence_id,
    row.file_name,
    row.content_hash,
    row.locator,
    row.raw_value + "；" + row.unit_conversion,
    row.reviewer + " / " + row.reviewed_on + " / " + row.review_note,
    row.version,
    row.flags,
  ))
  let body-rows = if raw-rows.len() == 0 {
    (headers.map(_ => "无"),)
  } else {
    raw-rows
  }
  let render-row(row) = {
    let vals = row.map(x => brk(cell(x)))
    let total = vals.map(v => v.len()).sum()
    if total > 600 {
      vals
    } else {
      vals.map(v => table.cell(breakable: false, v))
    }
  }
  table(
    columns: (9%, 12%, 15%, 11%, 19%, 19%, 8%, 7%),
    stroke: 0.4pt + rgb("#8EA9C1"),
    align: left + top,
    fill: (_, y) => if y == 0 { rgb("#DCE6F1") } else { white },
    table.header(..headers.map(h => text(weight: "bold", fill: rgb("#1F3864"), brk(str(h))))),
    ..body-rows.map(render-row).flatten(),
  )
}

#h2[9.8 待复核与已驳回披露]
待复核披露：#data.appendix.project_evidence.pending_disclosure
已驳回披露：#data.appendix.project_evidence.rejected_disclosure
#data.appendix.project_evidence.review_disclaimer
