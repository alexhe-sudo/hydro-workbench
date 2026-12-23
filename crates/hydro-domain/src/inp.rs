//! 行号从 1 开始，列从 0 开始。span 是含 BOM 的完整 UTF-8 文本中的半开字节区间。
use crate::Result;
use std::ops::Range;
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct LineLocator {
    pub line: usize,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub span: Range<usize>,
    pub value: String,
    pub quoted: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct InpLine {
    pub locator: LineLocator,
    pub section: String,
    pub is_header: bool,
    pub span: Range<usize>,
    pub ending: String,
    pub tokens: Vec<Token>,
    pub comment: Option<Range<usize>>,
}
impl InpLine {
    pub fn field(&self, col: usize) -> Option<&str> {
        self.tokens.get(col).map(|t| t.value.as_str())
    }
    pub fn required(&self, col: usize) -> Result<&str> {
        self.field(col).ok_or_else(|| {
            format!(
                "line {} [{}]: missing column {col}",
                self.locator.line, self.section
            )
        })
    }
    pub fn is(&self, col: usize, x: &str) -> bool {
        self.field(col).is_some_and(|s| s.eq_ignore_ascii_case(x))
    }
    pub(crate) fn compact_pipe_status(&self) -> bool {
        self.section == "PIPES"
            && self.tokens.len() == 7
            && (self.is(6, "OPEN") || self.is(6, "CLOSED") || self.is(6, "CV"))
    }
    pub fn is_data(&self) -> bool {
        !self.is_header && !self.tokens.is_empty()
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct InpDocument {
    raw: String,
    lines: Vec<InpLine>,
    bom: bool,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum FileAccess {
    Read,
    Write,
}
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct ExternalFileRef {
    pub locator: LineLocator,
    pub section: String,
    pub column: usize,
    pub path: String,
    pub access: FileAccess,
}
fn tokenize(line: &str, start: usize) -> (Vec<Token>, Option<Range<usize>>) {
    let mut tokens = Vec::new();
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i] == b';' {
            return (tokens, Some(start + i..start + b.len()));
        }
        let left = i;
        let mut in_quotes = false;
        while i < b.len() {
            if b[i] == b'"' {
                in_quotes = !in_quotes;
            }
            if !in_quotes && (b[i].is_ascii_whitespace() || b[i] == b';') {
                break;
            }
            i += 1;
        }
        let raw = &line[left..i];
        let quoted = raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"');
        let value = if quoted {
            raw[1..raw.len() - 1].replace("\"\"", "\"")
        } else {
            raw.into()
        };
        tokens.push(Token {
            span: start + left..start + i,
            value,
            quoted,
        });
    }
    (tokens, None)
}
pub(crate) fn single_token(value: &str, quoted: bool) -> Result<String> {
    if value.is_empty()
        || value.contains(['\r', '\n', '\0', '"'])
        || (!quoted && (value.contains([';', '[', ']']) || value.contains(char::is_whitespace)))
    {
        return Err("expected a single safe field".into());
    }
    Ok(if quoted {
        format!("\"{value}\"")
    } else {
        value.to_owned()
    })
}
impl InpDocument {
    pub fn parse(raw: &str) -> Result<Self> {
        let body = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let mut start = raw.len() - body.len();
        let bom = start > 0;
        let mut lines = vec![];
        let mut section = String::new();
        for chunk in body.split_inclusive('\n') {
            let text = chunk
                .strip_suffix("\r\n")
                .or_else(|| chunk.strip_suffix('\n'))
                .unwrap_or(chunk);
            let (tokens, comment) = tokenize(text, start);
            let end = start + text.len();
            let content = raw[start..comment.as_ref().map_or(end, |s| s.start)].trim();
            let header = content.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
            if let Some(name) = header {
                section = name.trim().to_ascii_uppercase();
            }
            lines.push(InpLine {
                locator: LineLocator {
                    line: lines.len() + 1,
                },
                section: section.clone(),
                is_header: header.is_some(),
                span: start..end,
                ending: chunk[text.len()..].into(),
                tokens,
                comment,
            });
            start += chunk.len();
        }
        Ok(Self {
            raw: raw.into(),
            lines,
            bom,
        })
    }
    pub fn as_str(&self) -> &str {
        &self.raw
    }
    pub fn has_bom(&self) -> bool {
        self.bom
    }
    pub fn to_inp_string(&self) -> String {
        self.raw.clone()
    }
    pub fn hash(&self) -> String {
        blake3::hash(self.raw.as_bytes()).to_hex().to_string()
    }
    pub fn lines(&self) -> &[InpLine] {
        &self.lines
    }
    pub fn line(&self, number: usize) -> Result<&InpLine> {
        number
            .checked_sub(1)
            .and_then(|i| self.lines.get(i))
            .ok_or_else(|| format!("line {number} out of range"))
    }
    pub fn sections(&self) -> impl Iterator<Item = &str> {
        self.lines
            .iter()
            .filter(|l| l.is_header)
            .map(|l| l.section.as_str())
    }
    pub fn rows(&self, section: &str) -> impl Iterator<Item = &InpLine> {
        self.lines
            .iter()
            .filter(move |l| l.is_data() && l.section.eq_ignore_ascii_case(section))
    }
    pub fn raw_field(&self, line: &InpLine, col: usize) -> Result<&str> {
        let token = line.tokens.get(col).ok_or("column out of range")?;
        self.raw
            .get(token.span.clone())
            .ok_or_else(|| "invalid span".into())
    }
    pub fn replace_token(&mut self, line: usize, column: usize, value: &str) -> Result<()> {
        let row = self.line(line)?;
        if !row.is_data() {
            return Err("expected a data row".into());
        }
        let token = row.tokens.get(column).ok_or("column out of range")?;
        let edit = (token.span.clone(), single_token(value, token.quoted)?);
        *self = self.edited(vec![edit])?;
        Ok(())
    }
    // 合并所有基于同一版本的编辑。只复制一次原文，避免批量改管时逐行重新解析。
    pub(crate) fn edited(&self, mut edits: Vec<(Range<usize>, String)>) -> Result<Self> {
        edits.sort_by_key(|(range, _)| range.start);
        let mut out = String::with_capacity(self.raw.len());
        let mut pos = 0;
        for (range, new) in edits {
            out.push_str(self.raw.get(pos..range.start).ok_or("overlapping edits")?);
            out.push_str(&new);
            pos = range.end;
        }
        out.push_str(self.raw.get(pos..).ok_or("invalid edit")?);
        Self::parse(&out)
    }
    pub fn set_option(&mut self, key: &str, value: &str) -> Result<()> {
        self.upsert_option("OPTIONS", key, value)
    }
    pub fn upsert_option(&mut self, section: &str, key: &str, value: &str) -> Result<()> {
        let (key, row) = self.option_target(section, key, value)?;
        if let Some(row) = row {
            return self.replace_token(row.locator.line, row.tokens.len() - 1, value);
        }
        let (pos, _, text) = self.rows_insertion(section, &[format!("{key} {value}")])?;
        *self = self.edited(vec![(pos..pos, text)])?;
        Ok(())
    }

    // set_option 和批量 Patch 共用定位与安全校验。匹配阶段不改动任何 span。
    pub(crate) fn option_target(
        &self,
        section: &str,
        key: &str,
        value: &str,
    ) -> Result<(String, Option<&InpLine>)> {
        single_token(section, false)?;
        single_token(value, false)?;
        if section.eq_ignore_ascii_case("END") || key.contains(['\n', '\r']) {
            return Err("invalid section or key".into());
        }
        let words: Vec<_> = key.split_ascii_whitespace().collect();
        if words.is_empty() || words.iter().any(|w| single_token(w, false).is_err()) {
            return Err("invalid option key".into());
        }
        let mut hit = None;
        for row in self
            .rows(section)
            .filter(|l| words.iter().enumerate().all(|(i, w)| l.is(i, w)))
        {
            // PRESSURE 与 PRESSURE EXPONENT 是两个不同的键。
            if words.len() == 1 && row.is(0, "PRESSURE") && row.is(1, "EXPONENT") {
                continue;
            }
            if row.tokens.len() != words.len() + 1 || hit.is_some() {
                return Err(format!("ambiguous option: {key}"));
            }
            hit = Some(row);
        }
        Ok((words.join(" "), hit))
    }

    // 返回插入字节位置、原文中的插入行锚点和整批文本。缺节时在 [END] 之前创建一次。
    pub(crate) fn rows_insertion(
        &self,
        section: &str,
        rows: &[String],
    ) -> Result<(usize, usize, String)> {
        let mut headers = self
            .lines
            .iter()
            .filter(|l| l.is_header && l.section.eq_ignore_ascii_case(section));
        let header = headers.next();
        if headers.next().is_some() {
            return Err(format!("ambiguous section [{section}]"));
        }
        let next = if let Some(h) = header {
            self.lines[h.locator.line..].iter().find(|l| l.is_header)
        } else {
            self.lines
                .iter()
                .find(|l| l.is_header && l.section == "END")
        };
        let pos = next.map_or(self.raw.len(), |l| l.span.start);
        let line = next.map_or(self.lines.len() + 1, |l| l.locator.line);
        let eol = header
            .map(|h| h.ending.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.lines
                    .iter()
                    .find(|l| !l.ending.is_empty())
                    .map(|l| l.ending.as_str())
            })
            .unwrap_or("\n");
        let mut insert = String::new();
        if !self.raw[..pos].trim_start_matches('\u{feff}').is_empty()
            && !self.raw[..pos].ends_with('\n')
        {
            insert.push_str(eol);
        }
        if header.is_none() {
            insert.push_str(&format!("[{section}]{eol}"));
        }
        insert.push_str(&rows.join(eol));
        if next.is_some() || self.raw.ends_with('\n') {
            insert.push_str(eol);
        }
        Ok((pos, line, insert))
    }
    pub fn external_file_refs(&self) -> Vec<ExternalFileRef> {
        use FileAccess::*;
        self.lines
            .iter()
            .filter(|l| l.is_data())
            .filter_map(|l| {
                let (col, access) = match l.section.as_str() {
                    "FILES" => (2, if l.is(0, "SAVE") { Write } else { Read }),
                    "RAINGAGES" if l.is(4, "FILE") => (5, Read),
                    "TIMESERIES" if l.is(1, "FILE") => (2, Read),
                    "EVAPORATION" | "TEMPERATURE" if l.is(0, "FILE") => {
                        // EVAPORATION FILE 后也可以只有十二个月的蒸发皿系数。
                        if l.section == "EVAPORATION"
                            && !l.tokens.get(1)?.quoted
                            && l.field(1)?.parse::<f64>().is_ok()
                        {
                            return None;
                        }
                        (1, Read)
                    }
                    "HYDRAULICS" => (1, if l.is(0, "SAVE") { Write } else { Read }),
                    "OPTIONS" if l.is(0, "HYDRAULICS") => {
                        (2, if l.is(1, "SAVE") { Write } else { Read })
                    }
                    "OPTIONS" if l.is(0, "MAP") => (1, Read),
                    "BACKDROP" if l.is(0, "FILE") => (1, Read),
                    "REPORT" if l.is(0, "FILE") => (1, Write),
                    _ => return None,
                };
                let path = l.field(col)?;
                if path.is_empty() || path == "*" {
                    return None;
                }
                Some(ExternalFileRef {
                    locator: l.locator,
                    section: l.section.clone(),
                    column: col,
                    path: path.into(),
                    access,
                })
            })
            .collect()
    }
}
