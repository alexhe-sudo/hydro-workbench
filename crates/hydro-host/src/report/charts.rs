//! 工程图表渲染：同一场景分别输出独立 SVG 与纯 Rust 高清 PNG。
//!
//! PNG 文字优先使用 Windows 系统黑体/等线/仿宋/楷体（或微软雅黑/宋体集合），
//! 字体只在进程内加载一次；没有可用字体时安全降级到内置 5x7 ASCII 点阵字。

use crate::report::{RenderedChart, ReportError, Result};
use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use hydro_domain::report::{
    ChartKind, ChartReferenceLine, ChartSeries, FigureSpec, ReportViewModel,
};
use png::{BitDepth, ColorType, Encoder, PixelDimensions, Unit};
use std::fs;
use std::sync::OnceLock;

type Rgb = [u8; 3];

const WHITE: Rgb = [255, 255, 255];
const INK: Rgb = [31, 56, 100];
const INK_SOFT: Rgb = [72, 92, 116];
const GRID: Rgb = [216, 224, 232];
const AXIS: Rgb = [51, 78, 104];
const REF_RED: Rgb = [199, 62, 62];
const SERIES_COLORS: [Rgb; 6] = [
    [31, 90, 146],
    [14, 143, 138],
    [224, 122, 45],
    [107, 76, 154],
    [193, 148, 34],
    [64, 145, 108],
];

const FONT_CANDIDATES: [&str; 4] = [
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\Deng.ttf",
    r"C:\Windows\Fonts\simfang.ttf",
    r"C:\Windows\Fonts\simkai.ttf",
];
const COLLECTION_CANDIDATES: [&str; 2] =
    [r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\simsun.ttc"];

static FONT_CACHE: OnceLock<Option<FontVec>> = OnceLock::new();

fn cached_font() -> Option<&'static FontVec> {
    FONT_CACHE.get_or_init(load_font).as_ref()
}

fn load_font() -> Option<FontVec> {
    for path in FONT_CANDIDATES {
        if let Ok(bytes) = fs::read(path)
            && let Ok(font) = FontVec::try_from_vec_and_index(bytes, 0)
        {
            return Some(font);
        }
    }
    for path in COLLECTION_CANDIDATES {
        if let Ok(bytes) = fs::read(path)
            && let Ok(font) = FontVec::try_from_vec_and_index(bytes, 0)
        {
            return Some(font);
        }
    }
    None
}

/// 渲染单张图表的 SVG 与 PNG。
pub fn render_figure(spec: &FigureSpec, width: u32, height: u32) -> Result<RenderedChart> {
    let width = width.clamp(320, 8192);
    let height = height.clamp(240, 8192);
    let scene = build_scene(spec, width, height);
    let svg = render_svg(&scene);
    let png_bytes = render_png(&scene)?;
    Ok(RenderedChart {
        figure_id: spec.figure_id.clone(),
        figure_number: spec.figure_number.clone(),
        caption: spec.caption.clone(),
        svg,
        png_bytes,
        width,
        height,
    })
}

/// 按视图模型中的图表顺序批量渲染。
pub fn render_all_figures(
    vm: &ReportViewModel,
    width: u32,
    height: u32,
) -> Result<Vec<RenderedChart>> {
    vm.figures
        .iter()
        .map(|figure| render_figure(figure, width, height))
        .collect()
}

/// 生成 Word 母版使用的 1600x960 干净占位图。
pub(crate) fn render_placeholder_png(width: u32, height: u32) -> Result<Vec<u8>> {
    let w = width as f32;
    let h = height as f32;
    let scale = (w / 1600.0).min(h / 960.0).clamp(0.5, 2.0);
    let mut scene = Scene::new(width, height);
    let border = LineSpec {
        color: [190, 207, 224],
        width: 2.0 * scale,
        dash: false,
    };
    scene.line(
        36.0 * scale,
        36.0 * scale,
        w - 36.0 * scale,
        36.0 * scale,
        border,
    );
    scene.line(
        w - 36.0 * scale,
        36.0 * scale,
        w - 36.0 * scale,
        h - 36.0 * scale,
        border,
    );
    scene.line(
        w - 36.0 * scale,
        h - 36.0 * scale,
        36.0 * scale,
        h - 36.0 * scale,
        border,
    );
    scene.line(
        36.0 * scale,
        h - 36.0 * scale,
        36.0 * scale,
        36.0 * scale,
        border,
    );

    let title = fit_text("工程图表占位", w - 160.0, 72.0 * scale, true);
    scene.text(
        w / 2.0,
        h / 2.0 - 22.0 * scale,
        title,
        TextStyle {
            size: 72.0 * scale,
            color: INK,
            bold: true,
            anchor: Anchor::Middle,
        },
    );
    let hint = fit_text(
        "由计算书渲染器替换为高清工程图表",
        w - 180.0,
        34.0 * scale,
        false,
    );
    scene.text(
        w / 2.0,
        h / 2.0 + 58.0 * scale,
        hint,
        TextStyle {
            size: 34.0 * scale,
            color: INK_SOFT,
            bold: false,
            anchor: Anchor::Middle,
        },
    );
    render_png(&scene)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Start,
    Middle,
    End,
}

#[derive(Debug, Clone, Copy)]
struct LineSpec {
    color: Rgb,
    width: f32,
    dash: bool,
}

#[derive(Debug, Clone, Copy)]
struct TextStyle {
    size: f32,
    color: Rgb,
    bold: bool,
    anchor: Anchor,
}

#[derive(Debug, Clone)]
enum DrawCmd {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: Rgb,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        style: LineSpec,
    },
    Polyline {
        points: Vec<(f32, f32)>,
        color: Rgb,
        width: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        fill: Rgb,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        style: TextStyle,
    },
}

struct Scene {
    width: u32,
    height: u32,
    cmds: Vec<DrawCmd>,
}

impl Scene {
    fn new(width: u32, height: u32) -> Self {
        let mut scene = Self {
            width,
            height,
            cmds: Vec::new(),
        };
        scene.rect(0.0, 0.0, width as f32, height as f32, WHITE);
        scene
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, fill: Rgb) {
        self.cmds.push(DrawCmd::Rect { x, y, w, h, fill });
    }

    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, style: LineSpec) {
        self.cmds.push(DrawCmd::Line {
            x1,
            y1,
            x2,
            y2,
            style,
        });
    }

    fn polyline(&mut self, points: Vec<(f32, f32)>, color: Rgb, width: f32) {
        self.cmds.push(DrawCmd::Polyline {
            points,
            color,
            width,
        });
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, fill: Rgb) {
        self.cmds.push(DrawCmd::Circle { cx, cy, r, fill });
    }

    fn text(&mut self, x: f32, y: f32, text: String, style: TextStyle) {
        self.cmds.push(DrawCmd::Text { x, y, text, style });
    }
}

#[derive(Debug, Clone, Copy)]
struct Layout {
    width: f32,
    height: f32,
    scale: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    title_size: f32,
    label_size: f32,
    tick_size: f32,
    data_size: f32,
    legend_size: f32,
}

impl Layout {
    fn new(width: u32, height: u32) -> Self {
        let w = width as f32;
        let h = height as f32;
        let scale = ((w / 1600.0).min(h / 960.0)).clamp(0.72, 1.65);
        let left = (96.0 * scale).max(64.0);
        let right = w - (44.0 * scale).max(28.0);
        let top = (96.0 * scale).max(64.0);
        let bottom = h - (120.0 * scale).max(82.0);
        Self {
            width: w,
            height: h,
            scale,
            left,
            right,
            top,
            bottom,
            title_size: 32.0 * scale,
            label_size: 20.0 * scale,
            tick_size: 18.0 * scale,
            data_size: 17.0 * scale,
            legend_size: 18.0 * scale,
        }
    }

    fn plot_width(self) -> f32 {
        (self.right - self.left).max(1.0)
    }

    fn plot_height(self) -> f32 {
        (self.bottom - self.top).max(1.0)
    }

    fn y_of(self, axis: &Axis, value: f64) -> f32 {
        let span = axis.max - axis.min;
        if !span.is_finite() || span <= 0.0 {
            return self.bottom;
        }
        let ratio = ((value - axis.min) / span).clamp(0.0, 1.0) as f32;
        self.bottom - ratio * self.plot_height()
    }
}

#[derive(Debug, Clone)]
struct Axis {
    min: f64,
    max: f64,
    #[allow(dead_code)]
    step: f64,
    ticks: Vec<f64>,
}

fn build_scene(spec: &FigureSpec, width: u32, height: u32) -> Scene {
    let layout = Layout::new(width, height);
    let title = format_title(spec);
    let has_finite = spec
        .series
        .iter()
        .any(|series| series.values.iter().any(|value| value.is_finite()));
    if !has_finite {
        return placeholder_scene(&layout, &title);
    }

    let target_ticks =
        ((layout.plot_height() / (layout.tick_size * 2.2)).floor() as usize).clamp(2, 7);
    let Some(axis) = compute_axis(spec, target_ticks) else {
        return placeholder_scene(&layout, &title);
    };

    let categories_count = effective_category_count(spec);
    if categories_count == 0 {
        return placeholder_scene(&layout, &title);
    }

    let mut scene = Scene::new(width, height);
    let fitted_title = fit_text(&title, layout.width - 72.0, layout.title_size, true);
    scene.text(
        layout.width / 2.0,
        42.0 * layout.scale,
        fitted_title,
        TextStyle {
            size: layout.title_size,
            color: INK,
            bold: true,
            anchor: Anchor::Middle,
        },
    );

    let y_axis_title = axis_title(&spec.y_label, &spec.y_unit);
    if !y_axis_title.is_empty() {
        let fitted = fit_text(&y_axis_title, layout.plot_width(), layout.label_size, false);
        scene.text(
            layout.left,
            layout.top - 18.0 * layout.scale,
            fitted,
            TextStyle {
                size: layout.label_size,
                color: INK_SOFT,
                bold: false,
                anchor: Anchor::Start,
            },
        );
    }

    // 浅灰水平网格与 Y 轴刻度。
    for tick in &axis.ticks {
        let y = layout.y_of(&axis, *tick);
        scene.line(
            layout.left,
            y,
            layout.right,
            y,
            LineSpec {
                color: GRID,
                width: (1.0 * layout.scale).max(0.8),
                dash: false,
            },
        );
        scene.text(
            layout.left - 10.0 * layout.scale,
            y + layout.tick_size * 0.35,
            format_number(*tick),
            TextStyle {
                size: layout.tick_size,
                color: INK_SOFT,
                bold: false,
                anchor: Anchor::End,
            },
        );
    }

    let series: Vec<&ChartSeries> = spec.series.iter().collect();
    let group_width = layout.plot_width() / categories_count as f32;

    match spec.kind {
        ChartKind::Bar | ChartKind::GroupedBar => {
            draw_bars(&mut scene, &layout, &axis, &series, categories_count);
        }
        ChartKind::Line => {
            draw_lines(&mut scene, &layout, &axis, &series, categories_count);
        }
    }

    // 国标/规范参考线：在柱体/折线之上绘制红色虚线，并以右对齐白底胶囊框避让标注名称与阈值（防与宽柱顶部数值重叠）。
    draw_reference_lines(&mut scene, &layout, &axis, &spec.reference_lines);

    // 坐标轴。
    scene.line(
        layout.left,
        layout.top,
        layout.left,
        layout.bottom,
        LineSpec {
            color: AXIS,
            width: 1.8 * layout.scale,
            dash: false,
        },
    );
    scene.line(
        layout.left,
        layout.bottom,
        layout.right,
        layout.bottom,
        LineSpec {
            color: AXIS,
            width: 1.8 * layout.scale,
            dash: false,
        },
    );

    // X 轴分类刻度与标签。
    for index in 0..categories_count {
        let x = layout.left + (index as f32 + 0.5) * group_width;
        scene.line(
            x,
            layout.bottom,
            x,
            layout.bottom + 6.0 * layout.scale,
            LineSpec {
                color: AXIS,
                width: 1.4 * layout.scale,
                dash: false,
            },
        );
        let raw = spec
            .categories
            .get(index)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| (index + 1).to_string());
        let fitted = fit_text(
            &raw,
            (group_width - 4.0 * layout.scale).max(12.0),
            layout.tick_size,
            false,
        );
        scene.text(
            x,
            layout.bottom + 26.0 * layout.scale,
            fitted,
            TextStyle {
                size: layout.tick_size,
                color: INK_SOFT,
                bold: false,
                anchor: Anchor::Middle,
            },
        );
    }

    if !spec.x_label.trim().is_empty() {
        let fitted = fit_text(&spec.x_label, layout.plot_width(), layout.label_size, false);
        scene.text(
            layout.left + layout.plot_width() / 2.0,
            layout.bottom + 52.0 * layout.scale,
            fitted,
            TextStyle {
                size: layout.label_size,
                color: INK_SOFT,
                bold: false,
                anchor: Anchor::Middle,
            },
        );
    }

    draw_legend(&mut scene, &layout, &series);
    scene
}

fn placeholder_scene(layout: &Layout, title: &str) -> Scene {
    let mut scene = Scene::new(layout.width as u32, layout.height as u32);
    let fitted_title = fit_text(title, layout.width - 72.0, layout.title_size, true);
    scene.text(
        layout.width / 2.0,
        42.0 * layout.scale,
        fitted_title,
        TextStyle {
            size: layout.title_size,
            color: INK,
            bold: true,
            anchor: Anchor::Middle,
        },
    );
    let message = fit_text(
        "暂无可绘制数据",
        layout.width - 100.0,
        28.0 * layout.scale,
        true,
    );
    scene.text(
        layout.width / 2.0,
        layout.height / 2.0 - 6.0 * layout.scale,
        message,
        TextStyle {
            size: 28.0 * layout.scale,
            color: INK,
            bold: true,
            anchor: Anchor::Middle,
        },
    );
    let hint = fit_text(
        "请检查分类、系列数值是否为空或全部为非有限值",
        layout.width - 120.0,
        17.0 * layout.scale,
        false,
    );
    scene.text(
        layout.width / 2.0,
        layout.height / 2.0 + 30.0 * layout.scale,
        hint,
        TextStyle {
            size: 17.0 * layout.scale,
            color: INK_SOFT,
            bold: false,
            anchor: Anchor::Middle,
        },
    );
    scene
}

fn format_title(spec: &FigureSpec) -> String {
    let number = spec.figure_number.trim();
    let caption = spec.caption.trim();
    match (number.is_empty(), caption.is_empty()) {
        (false, false) => format!("{number} {caption}"),
        (false, true) => number.to_owned(),
        (true, false) => caption.to_owned(),
        (true, true) => {
            let id = spec.figure_id.trim();
            if id.is_empty() {
                "工程计算图".to_owned()
            } else {
                id.to_owned()
            }
        }
    }
}

fn axis_title(label: &str, unit: &str) -> String {
    let label = label.trim();
    let unit = unit.trim();
    match (label.is_empty(), unit.is_empty()) {
        (false, false) => format!("{label}（{unit}）"),
        (false, true) => label.to_owned(),
        (true, false) => format!("单位：{unit}"),
        (true, true) => String::new(),
    }
}

fn effective_category_count(spec: &FigureSpec) -> usize {
    spec.series
        .iter()
        .map(|series| series.values.len())
        .max()
        .unwrap_or(0)
        .max(spec.categories.len())
}

fn compute_axis(spec: &FigureSpec, target_ticks: usize) -> Option<Axis> {
    let mut raw_min = f64::INFINITY;
    let mut raw_max = f64::NEG_INFINITY;
    let mut has_value = false;
    for series in &spec.series {
        for value in &series.values {
            if value.is_finite() {
                has_value = true;
                raw_min = raw_min.min(*value);
                raw_max = raw_max.max(*value);
            }
        }
    }
    for reference in &spec.reference_lines {
        if reference.value.is_finite() {
            let value = reference.value;
            raw_min = raw_min.min(value);
            raw_max = raw_max.max(value);
        }
    }
    if !has_value || !raw_min.is_finite() || !raw_max.is_finite() {
        return None;
    }

    let mut min = raw_min;
    let mut max = raw_max;
    match spec.kind {
        ChartKind::Bar | ChartKind::GroupedBar => {
            min = min.min(0.0);
            max = max.max(0.0);
            if min == 0.0 && max == 0.0 {
                max = 1.0;
            }
        }
        ChartKind::Line => {
            let span = max - min;
            if !span.is_finite() {
                return None;
            }
            if span <= f64::EPSILON * min.abs().max(max.abs()).max(1.0) {
                let pad = if min.abs() > 1e-12 {
                    min.abs() * 0.08
                } else {
                    1.0
                };
                min -= pad;
                max += pad;
            } else {
                let pad = span * 0.08;
                min -= pad;
                max += pad;
            }
        }
    }

    if !min.is_finite() || !max.is_finite() || max <= min {
        return None;
    }
    nice_axis(min, max, target_ticks)
}

fn nice_axis(min: f64, max: f64, target_ticks: usize) -> Option<Axis> {
    let span = max - min;
    if !span.is_finite() || span <= 0.0 {
        return None;
    }
    let raw_step = span / target_ticks.max(1) as f64;
    if !raw_step.is_finite() || raw_step <= 0.0 {
        return None;
    }
    let magnitude = 10f64.powf(raw_step.log10().floor());
    if !magnitude.is_finite() || magnitude <= 0.0 {
        return None;
    }
    let normalized = raw_step / magnitude;
    let factor = if normalized <= 1.0 {
        1.0
    } else if normalized <= 2.0 {
        2.0
    } else if normalized <= 2.5 {
        2.5
    } else if normalized <= 5.0 {
        5.0
    } else {
        10.0
    };
    let mut step = factor * magnitude;
    if !step.is_finite() || step <= 0.0 {
        step = raw_step;
    }
    let nice_min = (min / step).floor() * step;
    let nice_max = (max / step).ceil() * step;
    if !nice_min.is_finite() || !nice_max.is_finite() || nice_max <= nice_min {
        return None;
    }
    let count = ((nice_max - nice_min) / step).round();
    if !count.is_finite() || count < 1.0 {
        return None;
    }
    let count = (count as usize).clamp(1, 12);
    let ticks = (0..=count)
        .map(|index| nice_min + index as f64 * step)
        .collect();
    Some(Axis {
        min: nice_min,
        max: nice_max,
        step,
        ticks,
    })
}

fn palette(index: usize) -> Rgb {
    SERIES_COLORS[index % SERIES_COLORS.len()]
}

fn series_name(series: &ChartSeries, index: usize) -> String {
    let name = series.name.trim();
    if name.is_empty() {
        format!("系列 {}", index + 1)
    } else {
        name.to_owned()
    }
}

fn draw_reference_lines(
    scene: &mut Scene,
    layout: &Layout,
    axis: &Axis,
    references: &[ChartReferenceLine],
) {
    let mut entries: Vec<(f32, &ChartReferenceLine)> = references
        .iter()
        .filter(|r| r.value.is_finite())
        .map(|r| (layout.y_of(axis, r.value), r))
        .collect();
    // 按 y 坐标从上到下排序，确保多条参考线胶囊标签垂直避让不重叠。
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));

    let size = layout.tick_size * 0.92;
    let pad_x = 8.0 * layout.scale;
    let pad_y = 4.0 * layout.scale;
    let box_height = size + pad_y * 2.0;
    let min_gap = box_height + 4.0 * layout.scale;
    let mut last_box_top: Option<f32> = None;

    for (y, reference) in entries {
        scene.line(
            layout.left,
            y,
            layout.right,
            y,
            LineSpec {
                color: REF_RED,
                width: (1.7 * layout.scale).max(1.2),
                dash: true,
            },
        );
        let value = format_number(reference.value);
        let label = reference.label.trim();
        let raw = if label.is_empty() {
            format!("规范限值 {value}")
        } else {
            format!("{label} = {value}")
        };
        let fitted = fit_text(&raw, layout.plot_width() * 0.44, size, false);
        let text_w = measure_text(&fitted, size, false);
        let box_w = text_w + pad_x * 2.0;
        let box_x =
            (layout.right - box_w - 8.0 * layout.scale).max(layout.left + 6.0 * layout.scale);

        let preferred_top =
            if y - box_height - 4.0 * layout.scale >= layout.top + 2.0 * layout.scale {
                y - box_height - 4.0 * layout.scale
            } else {
                y + 4.0 * layout.scale
            };
        let mut box_top = preferred_top;
        if let Some(prev_top) = last_box_top
            && box_top < prev_top + min_gap
        {
            box_top = prev_top + min_gap;
        }
        let max_top = (layout.bottom - box_height - 3.0 * layout.scale).max(layout.top);
        box_top = box_top.clamp(layout.top + 2.0 * layout.scale, max_top);
        last_box_top = Some(box_top);

        // 白底胶囊外框 + 细红边，确保与宽柱顶部或折线重合时依然清晰可读。
        scene.rect(box_x, box_top, box_w, box_height, WHITE);
        let border = LineSpec {
            color: REF_RED,
            width: (1.0 * layout.scale).max(0.8),
            dash: false,
        };
        scene.line(box_x, box_top, box_x + box_w, box_top, border);
        scene.line(
            box_x,
            box_top + box_height,
            box_x + box_w,
            box_top + box_height,
            border,
        );
        scene.line(box_x, box_top, box_x, box_top + box_height, border);
        scene.line(
            box_x + box_w,
            box_top,
            box_x + box_w,
            box_top + box_height,
            border,
        );
        scene.text(
            box_x + box_w - pad_x,
            box_top + pad_y + size * 0.84,
            fitted,
            TextStyle {
                size,
                color: REF_RED,
                bold: false,
                anchor: Anchor::End,
            },
        );
    }
}

fn draw_bars(
    scene: &mut Scene,
    layout: &Layout,
    axis: &Axis,
    series: &[&ChartSeries],
    categories_count: usize,
) {
    let group_width = layout.plot_width() / categories_count as f32;
    let series_count = series.len().max(1) as f32;
    let group_padding = group_width * 0.14;
    let slots_width = (group_width - 2.0 * group_padding).max(1.0);
    let slot_width = slots_width / series_count;
    let gap = (slot_width * 0.12).min(6.0 * layout.scale);
    let bar_width = (slot_width - gap).max(0.8);
    let zero_y = layout.y_of(axis, 0.0);

    for (series_index, item) in series.iter().enumerate() {
        let color = palette(series_index);
        for index in 0..categories_count {
            let Some(value) = item.values.get(index).copied() else {
                continue;
            };
            if !value.is_finite() {
                continue;
            }
            let group_left = layout.left + index as f32 * group_width + group_padding;
            let x = group_left + series_index as f32 * slot_width + gap * 0.5;
            let value_y = layout.y_of(axis, value);
            let top = value_y.min(zero_y);
            let height = (value_y - zero_y).abs();
            scene.rect(x, top, bar_width, height, color);

            let raw_label = format_number(value);
            let fitted = fit_text(
                &raw_label,
                (slot_width + group_width * 0.08).max(16.0),
                layout.data_size,
                false,
            );
            let baseline = if value >= 0.0 {
                let above = top - 6.0 * layout.scale;
                if above < layout.top + layout.data_size {
                    top + layout.data_size + 3.0 * layout.scale
                } else {
                    above
                }
            } else {
                (top + height + layout.data_size + 4.0 * layout.scale)
                    .min(layout.bottom - 3.0 * layout.scale)
            };
            scene.text(
                x + bar_width / 2.0,
                baseline,
                fitted,
                TextStyle {
                    size: layout.data_size,
                    color: if baseline > top
                        && baseline <= top + height
                        && bar_width >= layout.data_size * 4.0
                    {
                        WHITE
                    } else {
                        INK
                    },
                    bold: false,
                    anchor: Anchor::Middle,
                },
            );
        }
    }
}

fn draw_lines(
    scene: &mut Scene,
    layout: &Layout,
    axis: &Axis,
    series: &[&ChartSeries],
    categories_count: usize,
) {
    let group_width = layout.plot_width() / categories_count as f32;
    let line_width = (3.0 * layout.scale).max(1.8);
    let radius = (4.2 * layout.scale).max(2.4);
    for (series_index, item) in series.iter().enumerate() {
        let color = palette(series_index);
        let mut segment: Vec<(f32, f32)> = Vec::new();
        for index in 0..categories_count {
            let Some(value) = item.values.get(index).copied() else {
                flush_segment(scene, &mut segment, color, line_width);
                continue;
            };
            if !value.is_finite() {
                flush_segment(scene, &mut segment, color, line_width);
                continue;
            }
            let x = layout.left + (index as f32 + 0.5) * group_width;
            let y = layout.y_of(axis, value);
            segment.push((x, y));
        }
        flush_segment(scene, &mut segment, color, line_width);

        for index in 0..categories_count {
            let Some(value) = item.values.get(index).copied() else {
                continue;
            };
            if !value.is_finite() {
                continue;
            }
            let x = layout.left + (index as f32 + 0.5) * group_width;
            let y = layout.y_of(axis, value);
            scene.circle(x, y, radius, color);
            let raw = format_number(value);
            let fitted = fit_text(&raw, group_width * 0.95, layout.data_size, false);
            let above = y - 9.0 * layout.scale;
            let baseline = if above < layout.top + layout.data_size {
                y + layout.data_size + 6.0 * layout.scale
            } else {
                above
            };
            scene.text(
                x,
                baseline.min(layout.bottom - 3.0 * layout.scale),
                fitted,
                TextStyle {
                    size: layout.data_size,
                    color: INK,
                    bold: false,
                    anchor: Anchor::Middle,
                },
            );
        }
    }
}

fn flush_segment(scene: &mut Scene, segment: &mut Vec<(f32, f32)>, color: Rgb, width: f32) {
    if segment.len() >= 2 {
        scene.polyline(std::mem::take(segment), color, width);
    } else {
        segment.clear();
    }
}

fn draw_legend(scene: &mut Scene, layout: &Layout, series: &[&ChartSeries]) {
    let mut items: Vec<(String, Rgb)> = series
        .iter()
        .enumerate()
        .map(|(index, item)| (series_name(item, index), palette(index)))
        .collect();
    if items.is_empty() {
        return;
    }

    let gap = 22.0 * layout.scale;
    let swatch = 13.0 * layout.scale;
    let text_gap = 7.0 * layout.scale;
    let max_item_text =
        (layout.plot_width() / items.len() as f32 - swatch - text_gap - gap).max(20.0);
    let mut total = 0.0;
    let widths: Vec<f32> = items
        .iter()
        .map(|(name, _)| {
            let width = measure_text(name, layout.legend_size, false).min(max_item_text);
            total += swatch + text_gap + width + gap;
            width
        })
        .collect();
    total -= gap;
    let mut start = layout.left + (layout.plot_width() - total) / 2.0;
    let baseline = layout.height - 24.0 * layout.scale;
    for ((name, color), width) in items.iter_mut().zip(widths.iter()) {
        let fitted = fit_text(name, *width, layout.legend_size, false);
        scene.rect(
            start,
            baseline - 11.0 * layout.scale,
            swatch,
            12.0 * layout.scale,
            *color,
        );
        scene.text(
            start + swatch + text_gap,
            baseline,
            fitted,
            TextStyle {
                size: layout.legend_size,
                color: INK_SOFT,
                bold: false,
                anchor: Anchor::Start,
            },
        );
        start += swatch + text_gap + *width + gap;
    }
}

fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "N/A".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let abs = value.abs();
    if abs >= 10_000_000.0 || abs < 0.0001 {
        return format!("{value:.2e}");
    }
    let decimals = if abs >= 1000.0 {
        0
    } else {
        (3.0 - abs.log10().floor()).clamp(0.0, 4.0) as usize
    };
    let mut rendered = format!("{value:.decimals$}");
    if rendered.contains('.') {
        while rendered.ends_with('0') {
            rendered.pop();
        }
        if rendered.ends_with('.') {
            rendered.pop();
        }
    }
    if rendered == "-0" {
        "0".to_owned()
    } else {
        rendered
    }
}

fn measure_text(text: &str, size: f32, bold: bool) -> f32 {
    if let Some(font) = cached_font() {
        let scaled = font.as_scaled(PxScale::from(size));
        let mut width = 0.0f32;
        for ch in text.chars() {
            let id = scaled.glyph_id(ch);
            width += scaled.h_advance(id);
        }
        width + if bold { 0.7 } else { 0.0 }
    } else {
        let scale = (size / 7.0).max(1.0);
        let count = text.chars().count() as f32;
        if count > 0.0 {
            count * 6.0 * scale - scale
        } else {
            0.0
        }
    }
}

fn fit_text(text: &str, max_width: f32, size: f32, bold: bool) -> String {
    if max_width <= 0.0 || measure_text(text, size, bold) <= max_width {
        return text.to_owned();
    }
    let ellipsis = if cached_font().is_some() {
        "…"
    } else {
        "..."
    };
    let mut fitted = String::new();
    for ch in text.chars() {
        let mut candidate = fitted.clone();
        candidate.push(ch);
        candidate.push_str(ellipsis);
        if measure_text(&candidate, size, bold) > max_width {
            break;
        }
        fitted.push(ch);
    }
    if fitted.is_empty() {
        ellipsis.to_owned()
    } else {
        fitted.push_str(ellipsis);
        fitted
    }
}

fn escape_xml(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\n' | '\r' => escaped.push(' '),
            ch if ch < '\u{20}' => {}
            ch => escaped.push(ch),
        }
    }
    escaped
}

fn color_hex(color: Rgb) -> String {
    format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2])
}

fn svg_number(value: f32) -> String {
    if value.is_finite() {
        format!("{value:.2}")
    } else {
        "0.00".to_owned()
    }
}

fn render_svg(scene: &Scene) -> String {
    let mut out = String::with_capacity(scene.cmds.len() * 96 + 256);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\" role=\"img\">\n",
        scene.width, scene.height, scene.width, scene.height
    ));
    for cmd in &scene.cmds {
        match cmd {
            DrawCmd::Rect { x, y, w, h, fill } => {
                out.push_str(&format!(
                    "  <rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\"/>\n",
                    svg_number(*x),
                    svg_number(*y),
                    svg_number(*w),
                    svg_number(*h),
                    color_hex(*fill)
                ));
            }
            DrawCmd::Line {
                x1,
                y1,
                x2,
                y2,
                style,
            } => {
                let dash = if style.dash {
                    " stroke-dasharray=\"12 8\""
                } else {
                    ""
                };
                out.push_str(&format!(
                    "  <line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"round\"{dash}/>\n",
                    svg_number(*x1),
                    svg_number(*y1),
                    svg_number(*x2),
                    svg_number(*y2),
                    color_hex(style.color),
                    svg_number(style.width)
                ));
            }
            DrawCmd::Polyline {
                points,
                color,
                width,
            } => {
                if points.len() >= 2 {
                    let rendered_points = points
                        .iter()
                        .map(|(x, y)| format!("{},{}", svg_number(*x), svg_number(*y)))
                        .collect::<Vec<_>>()
                        .join(" ");
                    out.push_str(&format!(
                        "  <polyline points=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-linejoin=\"round\" stroke-linecap=\"round\"/>\n",
                        rendered_points,
                        color_hex(*color),
                        svg_number(*width)
                    ));
                }
            }
            DrawCmd::Circle { cx, cy, r, fill } => {
                out.push_str(&format!(
                    "  <circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{}\"/>\n",
                    svg_number(*cx),
                    svg_number(*cy),
                    svg_number(*r),
                    color_hex(*fill)
                ));
            }
            DrawCmd::Text { x, y, text, style } => {
                let anchor = match style.anchor {
                    Anchor::Start => "start",
                    Anchor::Middle => "middle",
                    Anchor::End => "end",
                };
                let weight = if style.bold {
                    " font-weight=\"700\""
                } else {
                    ""
                };
                out.push_str(&format!(
                    "  <text x=\"{}\" y=\"{}\" font-family=\"Microsoft YaHei, SimHei, Noto Sans CJK SC, sans-serif\" font-size=\"{}\" fill=\"{}\" text-anchor=\"{anchor}\"{weight}>{}</text>\n",
                    svg_number(*x),
                    svg_number(*y),
                    svg_number(style.size),
                    color_hex(style.color),
                    escape_xml(text)
                ));
            }
        }
    }
    out.push_str("</svg>\n");
    out
}

struct Raster {
    width: i32,
    height: i32,
    pixels: Vec<u8>,
}

impl Raster {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width: width as i32,
            height: height as i32,
            pixels: vec![255; width as usize * height as usize * 3],
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: Rgb, coverage: f32) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let alpha = coverage.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return;
        }
        let index = ((y * self.width + x) * 3) as usize;
        for channel in 0..3 {
            let destination = f32::from(self.pixels[index + channel]);
            let source = f32::from(color[channel]);
            let blended = (destination + (source - destination) * alpha).clamp(0.0, 255.0);
            self.pixels[index + channel] = blended.round() as u8;
        }
    }

    fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgb) {
        if !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
            || w <= 0.0
            || h <= 0.0
        {
            return;
        }
        let x0 = x.round() as i32;
        let y0 = y.round() as i32;
        let x1 = ((x + w).round() as i32).max(x0 + 1);
        let y1 = ((y + h).round() as i32).max(y0 + 1);
        let x0 = x0.max(0);
        let y0 = y0.max(0);
        let x1 = x1.min(self.width);
        let y1 = y1.min(self.height);
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend(px, py, color, 1.0);
            }
        }
    }

    fn draw_segment(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgb, width: f32) {
        if ![x1, y1, x2, y2, width]
            .iter()
            .all(|value| value.is_finite())
            || width <= 0.0
        {
            return;
        }
        let radius = width / 2.0;
        let margin = radius + 1.0;
        let min_x = (x1.min(x2) - margin).floor() as i32;
        let max_x = (x1.max(x2) + margin).ceil() as i32;
        let min_y = (y1.min(y2) - margin).floor() as i32;
        let max_y = (y1.max(y2) + margin).ceil() as i32;
        let dx = x2 - x1;
        let dy = y2 - y1;
        let length_squared = dx * dx + dy * dy;
        for py in min_y.max(0)..=max_y.min(self.height - 1) {
            for px in min_x.max(0)..=max_x.min(self.width - 1) {
                let cx = px as f32 + 0.5;
                let cy = py as f32 + 0.5;
                let t = if length_squared > f32::EPSILON {
                    (((cx - x1) * dx + (cy - y1) * dy) / length_squared).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let nx = x1 + t * dx;
                let ny = y1 + t * dy;
                let distance = ((cx - nx).powi(2) + (cy - ny).powi(2)).sqrt();
                let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
                self.blend(px, py, color, coverage);
            }
        }
    }

    fn draw_dashed_segment(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgb, width: f32) {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let total = (dx * dx + dy * dy).sqrt();
        if !total.is_finite() || total <= f32::EPSILON {
            return;
        }
        let dash = 12.0f32;
        let gap = 8.0f32;
        let mut position = 0.0f32;
        while position < total {
            let end = (position + dash).min(total);
            let start_ratio = position / total;
            let end_ratio = end / total;
            self.draw_segment(
                x1 + dx * start_ratio,
                y1 + dy * start_ratio,
                x1 + dx * end_ratio,
                y1 + dy * end_ratio,
                color,
                width,
            );
            position += dash + gap;
        }
    }

    fn draw_polyline(&mut self, points: &[(f32, f32)], color: Rgb, width: f32) {
        for pair in points.windows(2) {
            self.draw_segment(pair[0].0, pair[0].1, pair[1].0, pair[1].1, color, width);
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgb) {
        if ![cx, cy, radius].iter().all(|value| value.is_finite()) || radius <= 0.0 {
            return;
        }
        let min_x = (cx - radius - 1.0).floor() as i32;
        let max_x = (cx + radius + 1.0).ceil() as i32;
        let min_y = (cy - radius - 1.0).floor() as i32;
        let max_y = (cy + radius + 1.0).ceil() as i32;
        for py in min_y.max(0)..=max_y.min(self.height - 1) {
            for px in min_x.max(0)..=max_x.min(self.width - 1) {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let distance = (dx * dx + dy * dy).sqrt();
                let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
                self.blend(px, py, color, coverage);
            }
        }
    }

    fn draw_text(&mut self, text: &str, x: f32, y: f32, style: TextStyle) {
        let TextStyle {
            size,
            color,
            bold,
            anchor,
        } = style;
        if !x.is_finite() || !y.is_finite() || !size.is_finite() {
            return;
        }
        let width = measure_text(text, size, bold);
        let start_x = match anchor {
            Anchor::Start => x,
            Anchor::Middle => x - width / 2.0,
            Anchor::End => x - width,
        };
        if let Some(font) = cached_font() {
            self.draw_text_with_font(font, text, start_x, y, style);
        } else {
            self.draw_bitmap_text(text, start_x, y, size, color);
        }
    }

    fn draw_text_with_font(
        &mut self,
        font: &FontVec,
        text: &str,
        start_x: f32,
        baseline: f32,
        style: TextStyle,
    ) {
        let TextStyle {
            size,
            color,
            bold,
            anchor: _,
        } = style;
        let scaled = font.as_scaled(PxScale::from(size));
        let mut pen = start_x;
        for ch in text.chars() {
            let glyph_id = scaled.glyph_id(ch);
            let advance = scaled.h_advance(glyph_id);
            if !ch.is_whitespace() {
                let glyph =
                    glyph_id.with_scale_and_position(PxScale::from(size), point(pen, baseline));
                if let Some(outlined) = scaled.outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    let min_x = bounds.min.x as i32;
                    let min_y = bounds.min.y as i32;
                    outlined.draw(|gx, gy, coverage| {
                        let px = min_x + gx as i32;
                        let py = min_y + gy as i32;
                        self.blend(px, py, color, coverage);
                        if bold {
                            self.blend(px + 1, py, color, coverage * 0.72);
                        }
                    });
                }
            }
            pen += advance;
        }
    }

    fn draw_bitmap_text(&mut self, text: &str, start_x: f32, baseline: f32, size: f32, color: Rgb) {
        let scale = (size / 7.0).max(1.0);
        let top = baseline - 7.0 * scale;
        let mut pen = start_x;
        for ch in text.chars() {
            if ch != ' ' {
                let rows = bitmap_rows(ch);
                for (row, bits) in rows.iter().enumerate() {
                    for col in 0..5 {
                        if bits & (1 << (4 - col)) != 0 {
                            let px = pen + col as f32 * scale;
                            let py = top + row as f32 * scale;
                            self.fill_rect(px, py, scale.ceil(), scale.ceil(), color);
                        }
                    }
                }
            }
            pen += 6.0 * scale;
        }
    }

    fn draw_scene(&mut self, scene: &Scene) {
        for cmd in &scene.cmds {
            match cmd {
                DrawCmd::Rect { x, y, w, h, fill } => self.fill_rect(*x, *y, *w, *h, *fill),
                DrawCmd::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    style,
                } => {
                    if style.dash {
                        self.draw_dashed_segment(*x1, *y1, *x2, *y2, style.color, style.width);
                    } else {
                        self.draw_segment(*x1, *y1, *x2, *y2, style.color, style.width);
                    }
                }
                DrawCmd::Polyline {
                    points,
                    color,
                    width,
                } => self.draw_polyline(points, *color, *width),
                DrawCmd::Circle { cx, cy, r, fill } => self.fill_circle(*cx, *cy, *r, *fill),
                DrawCmd::Text { x, y, text, style } => self.draw_text(text, *x, *y, *style),
            }
        }
    }
}

fn bitmap_rows(ch: char) -> [u8; 7] {
    let upper = ch.to_ascii_uppercase();
    match upper {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00110, 0b00110,
        ],
        ',' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00110, 0b00100, 0b01000,
        ],
        ':' => [
            0b00000, 0b00110, 0b00110, 0b00000, 0b00110, 0b00110, 0b00000,
        ],
        '/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        '+' => [
            0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000,
        ],
        '=' => [
            0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000,
        ],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        '%' => [
            0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011,
        ],
        ' ' => [0; 7],
        _ => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100,
        ],
    }
}

fn render_png(scene: &Scene) -> Result<Vec<u8>> {
    let mut raster = Raster::new(scene.width, scene.height);
    raster.draw_scene(scene);
    let mut bytes = Vec::new();
    let mut encoder = Encoder::new(&mut bytes, scene.width, scene.height);
    encoder.set_color(ColorType::Rgb);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_pixel_dims(Some(PixelDimensions {
        xppu: 11_811,
        yppu: 11_811,
        unit: Unit::Meter,
    }));
    let mut writer = encoder
        .write_header()
        .map_err(|error| ReportError::Io(std::io::Error::other(error)))?;
    writer
        .write_image_data(&raster.pixels)
        .map_err(|error| ReportError::Io(std::io::Error::other(error)))?;
    writer
        .finish()
        .map_err(|error| ReportError::Io(std::io::Error::other(error)))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_figure(kind: ChartKind) -> FigureSpec {
        FigureSpec {
            figure_id: "fig-test".to_owned(),
            figure_number: "图 1".to_owned(),
            caption: "主干管水力工况 & 控制点校核 <示意>".to_owned(),
            kind,
            x_label: "管段编号".to_owned(),
            y_label: "节点压力 / 流速".to_owned(),
            y_unit: "m/s".to_owned(),
            categories: vec![
                "干管 A".to_owned(),
                "干管 B".to_owned(),
                "干管 C".to_owned(),
                "干管 D".to_owned(),
            ],
            series: vec![
                ChartSeries {
                    name: "设计工况".to_owned(),
                    values: vec![0.82, 1.16, 0.95, 1.43],
                },
                ChartSeries {
                    name: "事故工况".to_owned(),
                    values: vec![0.64, 0.98, 0.78, 1.21],
                },
            ],
            reference_lines: vec![ChartReferenceLine {
                label: "规范上限".to_owned(),
                value: 1.2,
            }],
        }
    }

    fn decode_rgb_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().expect("PNG 头应合法");
        let info = reader.info();
        let width = info.width;
        let height = info.height;
        assert_eq!(info.color_type, ColorType::Rgb);
        let size = reader.output_buffer_size().expect("应可计算输出缓冲区");
        let mut buffer = vec![0u8; size];
        let frame = reader.next_frame(&mut buffer).expect("PNG 像素应可解码");
        assert_eq!(frame.buffer_size(), width as usize * height as usize * 3);
        (width, height, buffer)
    }

    fn assert_non_white_ratio(bytes: &[u8], width: u32, height: u32, minimum: f64) {
        let non_white = bytes
            .chunks(3)
            .filter(|pixel| pixel.iter().any(|channel| *channel < 245))
            .count();
        let ratio = non_white as f64 / f64::from(width * height);
        assert!(ratio > minimum, "非纯白像素比例 {ratio} 应大于 {minimum}");
    }

    #[test]
    fn renders_bar_grouped_and_line_as_valid_svg_png() {
        for kind in [ChartKind::Bar, ChartKind::GroupedBar, ChartKind::Line] {
            let spec = sample_figure(kind);
            let chart = render_figure(&spec, 800, 600).expect("图表应渲染成功");
            assert_eq!(chart.figure_id, "fig-test");
            assert_eq!((chart.width, chart.height), (800, 600));
            assert!(
                chart
                    .svg
                    .starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>")
            );
            assert!(chart.svg.contains("xmlns=\"http://www.w3.org/2000/svg\""));
            assert!(chart.svg.contains("&amp;"));
            assert!(chart.svg.contains("&lt;示意&gt;"));
            assert!(!chart.svg.contains("暂无可绘制数据"));
            assert!(!chart.svg.contains("NaN"));
            assert!(!chart.svg.contains("inf"));
            assert_eq!(&chart.png_bytes[..8], b"\x89PNG\r\n\x1a\n");
            let phys = chart
                .png_bytes
                .windows(4)
                .position(|window| window == b"pHYs")
                .expect("PNG 应包含 pHYs 块");
            let x_density: [u8; 4] = chart.png_bytes[phys + 4..phys + 8]
                .try_into()
                .expect("pHYs 横向密度应为 4 字节");
            let y_density: [u8; 4] = chart.png_bytes[phys + 8..phys + 12]
                .try_into()
                .expect("pHYs 纵向密度应为 4 字节");
            assert_eq!(u32::from_be_bytes(x_density), 11_811);
            assert_eq!(u32::from_be_bytes(y_density), 11_811);
            assert_eq!(chart.png_bytes[phys + 12], 1, "pHYs 单位应为米");
            let (width, height, pixels) = decode_rgb_png(&chart.png_bytes);
            assert_eq!((width, height), (800, 600));
            assert_non_white_ratio(&pixels, width, height, 0.01);
            if let Ok(directory) = std::env::var("HYDRO_REPORT_PREVIEW_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("预览目录应可创建");
                std::fs::write(directory.join(format!("{kind:?}.png")), &chart.png_bytes)
                    .expect("预览 PNG 应可写入");
                std::fs::write(directory.join(format!("{kind:?}.svg")), &chart.svg)
                    .expect("预览 SVG 应可写入");
            }
        }
    }

    #[test]
    fn renders_empty_and_non_finite_data_without_panicking() {
        let mut specs = Vec::new();
        specs.push(FigureSpec {
            figure_id: "empty".to_owned(),
            figure_number: "图 1".to_owned(),
            caption: "空数据测试".to_owned(),
            kind: ChartKind::Bar,
            x_label: String::new(),
            y_label: String::new(),
            y_unit: String::new(),
            categories: Vec::new(),
            series: Vec::new(),
            reference_lines: Vec::new(),
        });
        specs.push(FigureSpec {
            figure_id: "nan".to_owned(),
            figure_number: "图 2".to_owned(),
            caption: "非有限值测试".to_owned(),
            kind: ChartKind::Line,
            x_label: "序号".to_owned(),
            y_label: "数值".to_owned(),
            y_unit: "m".to_owned(),
            categories: vec!["一".to_owned(), "二".to_owned(), "三".to_owned()],
            series: vec![ChartSeries {
                name: "无效系列".to_owned(),
                values: vec![f64::NAN, f64::INFINITY, f64::NEG_INFINITY],
            }],
            reference_lines: vec![ChartReferenceLine {
                label: "无效参考线".to_owned(),
                value: f64::NAN,
            }],
        });
        for spec in specs {
            let chart = render_figure(&spec, 640, 480).expect("空数据也应生成占位图");
            assert!(chart.svg.contains("暂无可绘制数据"));
            assert!(!chart.svg.contains("NaN"));
            assert_eq!(&chart.png_bytes[..8], b"\x89PNG\r\n\x1a\n");
            let (width, height, pixels) = decode_rgb_png(&chart.png_bytes);
            assert_eq!((width, height), (640, 480));
            assert_non_white_ratio(&pixels, width, height, 0.001);
        }
    }

    #[test]
    fn raster_handles_tiny_dimensions_and_extreme_finite_values() {
        let spec = FigureSpec {
            figure_id: "clamped".to_owned(),
            figure_number: String::new(),
            caption: String::new(),
            kind: ChartKind::Bar,
            x_label: "X".to_owned(),
            y_label: "Y".to_owned(),
            y_unit: "m".to_owned(),
            categories: vec!["A".to_owned()],
            series: vec![ChartSeries {
                name: String::new(),
                values: vec![f64::MAX],
            }],
            reference_lines: Vec::new(),
        };
        let chart = render_figure(&spec, 0, 0).expect("极端输入应安全降级");
        assert_eq!((chart.width, chart.height), (320, 240));
        assert!(!chart.svg.contains("NaN"));
        assert!(!chart.svg.contains("inf"));
        assert_non_white_ratio(&decode_rgb_png(&chart.png_bytes).2, 320, 240, 0.001);
    }

    #[test]
    fn number_formatter_never_emits_nan_coordinates() {
        assert_eq!(format_number(f64::NAN), "N/A");
        assert_eq!(format_number(f64::INFINITY), "N/A");
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(1.2300), "1.23");
        assert_eq!(format_number(0.000012), "1.20e-5");
        assert_eq!(svg_number(f32::NAN), "0.00");
        assert_eq!(svg_number(f32::INFINITY), "0.00");
    }
}
