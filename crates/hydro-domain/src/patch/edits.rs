use super::{Attribute, Element, ElementState, FieldDiff, Kind, ValueChange};
use crate::{
    Result,
    inp::{InpDocument, single_token},
    model::PipeStatus,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

#[derive(Default)]
struct AddedRows {
    text: Vec<String>,
    diffs: Vec<FieldDiff>,
}

pub(super) struct Changes<'a> {
    doc: &'a InpDocument,
    written: HashSet<(usize, usize)>,
    keys: HashSet<String>,
    demand_lines: HashMap<String, Vec<usize>>,
    edits: Vec<(Range<usize>, String)>,
    diffs: Vec<FieldDiff>,
    additions: BTreeMap<&'static str, AddedRows>,
}

impl<'a> Changes<'a> {
    pub fn new(doc: &'a InpDocument) -> Self {
        // EPANET [DEMANDS] 的第一条分类会替换 [JUNCTIONS] 的需水量。
        let mut demand_lines = HashMap::<String, Vec<usize>>::new();
        for row in doc.rows("DEMANDS").filter(|r| !r.is(0, "MULTIPLY")) {
            let key = row.tokens[0].value.to_ascii_uppercase();
            demand_lines.entry(key).or_default().push(row.locator.line);
        }
        Self {
            doc,
            demand_lines,
            written: HashSet::new(),
            keys: HashSet::new(),
            edits: Vec::new(),
            diffs: Vec::new(),
            additions: BTreeMap::new(),
        }
    }

    fn field(
        &mut self,
        id: Option<&str>,
        line: usize,
        column: usize,
        field: &str,
        value: &str,
    ) -> Result<()> {
        let row = self.doc.line(line)?;
        let compact = row.compact_pipe_status();
        // 短格式状态原文位于列 6，按完整格式的逻辑列 7 查重。
        let logical_col = if compact && field == "Status" {
            7
        } else {
            column
        };
        if !self.written.insert((line, logical_col)) {
            return Err(format!(
                "conflicting writes at line {line}, column {column} ({field})"
            ));
        }
        let (span, old_raw, new_raw, replacement) = if compact && field == "MinorLoss" {
            let end = row.tokens[5].span.end;
            let raw = single_token(value, false)?;
            (end..end, "", raw.clone(), format!(" {raw}"))
        } else if let Some(t) = row.tokens.get(column) {
            let raw = single_token(value, t.quoted)?;
            (
                t.span.clone(),
                self.doc.raw_field(row, column)?,
                raw.clone(),
                raw,
            )
        } else if column == row.tokens.len() && row.is_data() {
            // 可选末列缺失时，在最后一个 token 后插入，原有的空格和注释不动。
            let end = row.tokens[column - 1].span.end;
            let raw = single_token(value, false)?;
            (end..end, "", raw.clone(), format!(" {raw}"))
        } else {
            return Err(format!("line {line}: missing column {column}"));
        };
        if old_raw != new_raw {
            self.edits.push((span, replacement));
            self.diffs.push(FieldDiff {
                element_id: id.map(str::to_owned),
                line,
                column,
                field: field.into(),
                old_raw: old_raw.into(),
                new_raw,
            });
        }
        Ok(())
    }

    fn append(
        &mut self,
        section: &'static str,
        id: Option<&str>,
        key: &str,
        field: &str,
        value: &str,
    ) {
        let added = self.additions.entry(section).or_default();
        added.text.push(format!("{key} {value}"));
        added.diffs.push(FieldDiff {
            element_id: id.map(str::to_owned),
            line: 0,
            column: key.split_ascii_whitespace().count(),
            field: field.into(),
            old_raw: String::new(),
            new_raw: value.into(),
        });
    }

    pub fn option(&mut self, key: &str, value: &str) -> Result<()> {
        if value.parse::<f64>().is_ok_and(|v| !v.is_finite()) {
            return Err("non-finite option".into());
        }
        let (key, row) = self.doc.option_target("OPTIONS", key, value)?;
        let field = key.to_ascii_uppercase();
        if !self.keys.insert(field.clone()) {
            return Err(format!("conflicting option {key}"));
        }
        if let Some(row) = row {
            self.field(None, row.locator.line, row.tokens.len() - 1, &field, value)
        } else {
            self.append("OPTIONS", None, &key, &field, value);
            Ok(())
        }
    }

    pub fn demand(&mut self, target: &Element<'_>, value: ValueChange) -> Result<()> {
        let id = target.id;
        let Some(lines) = self.demand_lines.get(&id.to_ascii_uppercase()).cloned() else {
            return self.numeric(id, target.line, 2, Attribute::Demand, value);
        };
        if lines.len() > 1 && matches!(value, ValueChange::Absolute(_)) {
            return Err(format!(
                "{id}: cannot distribute an absolute demand across multiple [DEMANDS] categories"
            ));
        }
        for line in lines {
            self.doc.line(line)?.required(1)?;
            self.numeric(id, line, 1, Attribute::Demand, value)?;
        }
        Ok(())
    }

    pub fn numeric(
        &mut self,
        id: &str,
        line: usize,
        column: usize,
        attribute: Attribute,
        change: ValueChange,
    ) -> Result<()> {
        use Attribute::*;
        let row = self.doc.line(line)?;
        let value = match change {
            ValueChange::Absolute(v) => v,
            ValueChange::Multiplier(factor) => {
                let before = match row.field(column) {
                    _ if attribute == MinorLoss && row.compact_pipe_status() => 0.,
                    None | Some("*") if matches!(attribute, MinorLoss | Demand) => 0.,
                    _ => row
                        .required(column)?
                        .parse::<f64>()
                        .map_err(|_| format!("{id}: invalid {attribute:?}"))?,
                };
                before * factor
            }
        };
        if !value.is_finite()
            || match attribute {
                Demand => false, // 负需水量可表示供给。
                MinorLoss => value < 0.,
                _ => value <= 0.,
            }
        {
            return Err(format!("{id}: invalid {attribute:?} value {value}"));
        }
        let field = match attribute {
            Diameter if row.section == "XSECTIONS" => "Geom1",
            Diameter => "Diameter",
            Length => "Length",
            MinorLoss => "MinorLoss",
            Demand => "Demand",
            Roughness | ManningN => "Roughness",
        };
        self.field(Some(id), line, column, field, &value.to_string())
    }

    pub fn toggle(
        &mut self,
        target: &Element<'_>,
        state: ElementState,
        status_line: Option<usize>,
    ) -> Result<()> {
        let value = match state {
            ElementState::Open => "OPEN",
            ElementState::Closed => "CLOSED",
        };
        let id = target.id;
        if matches!(target.kind,Kind::Pipe(p) if p.status == Some(PipeStatus::CheckValve)) {
            return Err(format!("{id}: cannot toggle a CV pipe"));
        }
        if let Some(line) = status_line {
            return self.field(Some(id), line, 1, "Status", value);
        }
        let row = self.doc.line(target.line)?;
        if matches!(target.kind, Kind::Pipe(_)) && row.tokens.len() >= 7 {
            let column = if row.compact_pipe_status() { 6 } else { 7 };
            return self.field(Some(id), target.line, column, "Status", value);
        }
        // 泵、阀及缺少局部损失列的管段统一在 [STATUS] 写入，避免填充无关列。
        let key = single_token(id, false)?;
        if !self
            .keys
            .insert(format!("[STATUS] {}", id.to_ascii_uppercase()))
        {
            return Err(format!("conflicting status for {id}"));
        }
        self.append("STATUS", Some(id), &key, "Status", value);
        Ok(())
    }

    pub fn finish(mut self) -> Result<(Vec<FieldDiff>, InpDocument)> {
        // 同一锚点的已有节必须先追加，随后才可创建缺失的节。稳定排序保留此顺序。
        let mut additions: Vec<_> = self.additions.into_iter().collect();
        additions.sort_by_key(|(section, _)| !self.doc.sections().any(|s| s == *section));
        for (section, mut added) in additions {
            let (pos, line, text) = self.doc.rows_insertion(section, &added.text)?;
            self.edits.push((pos..pos, text));
            for diff in &mut added.diffs {
                diff.line = line;
            }
            self.diffs.extend(added.diffs);
        }
        self.diffs.sort_by_key(|d| (d.line, d.column));
        Ok((self.diffs, self.doc.edited(self.edits)?))
    }
}
