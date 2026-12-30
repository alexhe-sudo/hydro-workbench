# 工程模板

## 计算书

- Word 使用 [DOCX 母版](reports/hydro-calc-book-template.docx)，PDF 使用 [Typst 母版](reports/hydro-calc-book.typ)。导出 PDF 前请按[构建说明](../README.zh-CN.md)配置可信的 Typst CLI。
- 复核两种格式时请使用同一运行记录，核对指标单位、时刻、规则引用、缺失资料和人工复核状态。历史运行缺少证据快照时，应保留缺证提示。

## 规则与单价

[规则基线](rules/cn-gb-baseline.json) v0.3.0 包含 6 条项目参考规则、1 条软件策略和 6 条规范条款规则。使用前请核对版本、适用条件、项目输入和人工复核要求。软件检查级别与条文强制属性分别记录。

规则中的 `Verified` 表示该规则的审校状态。规范原文引用另受[知识包授权清单](../tools/knowledge_0d3/README.md)控制。仓内默认清单为空，待核登记和合成夹具均不得用作正式引用。

[示例单价](rules/price-book-sample.json)仅供测试和演示。实际估算需要核对币种、计价日期、计量单位和缺价项目。
