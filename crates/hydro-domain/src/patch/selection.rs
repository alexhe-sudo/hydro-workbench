use super::ElementSelector;
use crate::{
    Result,
    model::{CrossSection, HydroModel, Pipe, Shape, Tag},
    units::DiameterMm,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) enum Kind<'a> {
    Pipe(&'a Pipe),
    Conduit(Option<&'a CrossSection>),
    Junction,
    Pump,
    Valve,
}

pub(super) struct Element<'a> {
    pub id: &'a str,
    pub line: usize,
    pub kind: Kind<'a>,
}

impl Element<'_> {
    pub fn diameter(&self) -> Result<(usize, usize, DiameterMm)> {
        match self.kind {
            Kind::Pipe(pipe) => Ok((self.line, 4, pipe.diameter.si)),
            Kind::Conduit(None) => Err(format!("{}: missing [XSECTIONS]", self.id)),
            Kind::Conduit(Some(x)) if x.shape == Shape::Circular => {
                let d = x
                    .diameter()
                    .ok_or_else(|| format!("{}: missing diameter", self.id))?;
                Ok((x.locator.line, 2, d))
            }
            _ => Err(format!(
                "{}: diameter requires an EPANET pipe or SWMM CIRCULAR conduit",
                self.id
            )),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Scope {
    Pipes,
    Links,
    Junctions,
}

impl Scope {
    fn includes(self, kind: Kind<'_>) -> bool {
        match self {
            Self::Pipes => matches!(kind, Kind::Pipe(_) | Kind::Conduit(_)),
            Self::Links => !matches!(kind, Kind::Junction),
            Self::Junctions => matches!(kind, Kind::Junction),
        }
    }
}

pub(super) struct Index<'a> {
    pub elements: Vec<Element<'a>>,
    tags: &'a [Tag],
    status_lines: HashMap<String, usize>,
}

impl<'a> Index<'a> {
    pub fn new(model: &'a HydroModel) -> Result<Self> {
        let mut elements = Vec::new();
        let mut status_lines = HashMap::new();
        let tags = match model {
            HydroModel::Epanet(m) => {
                for j in &m.junctions {
                    elements.push(Element {
                        id: &j.id,
                        line: j.locator.line,
                        kind: Kind::Junction,
                    });
                }
                for p in &m.pipes {
                    elements.push(Element {
                        id: &p.id,
                        line: p.locator.line,
                        kind: Kind::Pipe(p),
                    });
                }
                for p in &m.pumps {
                    elements.push(Element {
                        id: &p.id,
                        line: p.locator.line,
                        kind: Kind::Pump,
                    });
                }
                for v in &m.valves {
                    elements.push(Element {
                        id: &v.id,
                        line: v.locator.line,
                        kind: Kind::Valve,
                    });
                }
                for s in &m.status {
                    if status_lines
                        .insert(s.id.to_ascii_uppercase(), s.locator.line)
                        .is_some()
                    {
                        return Err(format!("duplicate [STATUS] for {}", s.id));
                    }
                }
                &m.tags
            }
            HydroModel::Swmm(m) => {
                let mut sections = HashMap::new();
                for x in &m.xsections {
                    if sections.insert(x.id.to_ascii_uppercase(), x).is_some() {
                        return Err(format!("duplicate [XSECTIONS] for {}", x.id));
                    }
                }
                for c in &m.conduits {
                    elements.push(Element {
                        id: &c.id,
                        line: c.locator.line,
                        kind: Kind::Conduit(sections.get(&c.id.to_ascii_uppercase()).copied()),
                    });
                }
                &m.tags
            }
        };
        // 节点与管线允许同名，同一命名空间内的重复定义无法安全定位。
        let mut seen = HashSet::new();
        for e in &elements {
            if !seen.insert((matches!(e.kind, Kind::Junction), e.id.to_ascii_uppercase())) {
                return Err(format!("ambiguous element ID {}", e.id));
            }
        }
        elements.sort_by_key(|e| e.line);
        Ok(Self {
            elements,
            tags,
            status_lines,
        })
    }

    pub fn status(&self, id: &str) -> Option<usize> {
        self.status_lines.get(&id.to_ascii_uppercase()).copied()
    }

    pub fn select(&self, selector: &ElementSelector, scope: Scope) -> Result<Vec<&Element<'a>>> {
        use ElementSelector::*;
        let candidates = self.elements.iter().filter(|e| scope.includes(e.kind));
        let selected: Vec<_> = match selector {
            ByIds(ids) => {
                let mut requested: HashSet<_> =
                    ids.iter().map(|id| id.to_ascii_uppercase()).collect();
                let found = candidates
                    .filter(|e| requested.remove(&e.id.to_ascii_uppercase()))
                    .collect();
                if let Some(id) = requested.iter().min() {
                    return Err(format!("unknown or unsupported ID {id} for {scope:?}"));
                }
                found
            }
            ByPrefix(prefix) => {
                if prefix.trim().is_empty() {
                    return Err("empty ID prefix".into());
                }
                let prefix = prefix.to_ascii_uppercase();
                candidates
                    .filter(|e| e.id.to_ascii_uppercase().starts_with(&prefix))
                    .collect()
            }
            ByTag(tag) => {
                let kind = if matches!(scope, Scope::Junctions) {
                    "NODE"
                } else {
                    "LINK"
                };
                let ids: HashSet<_> = self
                    .tags
                    .iter()
                    .filter(|t| {
                        t.kind.eq_ignore_ascii_case(kind) && t.tag.eq_ignore_ascii_case(tag)
                    })
                    .map(|t| t.id.to_ascii_uppercase())
                    .collect();
                candidates
                    .filter(|e| ids.contains(&e.id.to_ascii_uppercase()))
                    .collect()
            }
            ByDiameterRangeMm { min, max } => {
                if !min.is_finite() || !max.is_finite() || *min < 0. || max < min {
                    return Err("invalid diameter range".into());
                }
                candidates
                    .filter(|e| {
                        e.diameter().is_ok_and(|(_, _, d)| {
                            // 英寸、英尺转毫米时允许边界有浮点舍入误差。
                            let eps = d.0.abs() * 4. * f64::EPSILON;
                            d.0.is_finite() && d.0 >= min - eps && d.0 <= max + eps
                        })
                    })
                    .collect()
            }
            AllPipesOrConduits => candidates
                .filter(|e| Scope::Pipes.includes(e.kind))
                .collect(),
        };
        if selected.is_empty() {
            return Err(format!("selector matched no {scope:?}"));
        }
        Ok(selected)
    }
}
