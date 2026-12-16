use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse, GetStockObject,
    RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DRAW_TEXT_FORMAT, DT_CENTER, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, FW_NORMAL, HDC, HGDIOBJ, NULL_BRUSH, NULL_PEN, OUT_DEFAULT_PRECIS, PS_SOLID,
    TRANSPARENT,
};
use windows::Win32::Graphics::Gdi::{FillRect, HBRUSH};

use crate::geometry::{Point, Rect};
use crate::monitor::MonitorInfo;

use super::annotate::{
    BrushSettings, Tool, MAX_BRUSH_WIDTH, MIN_BRUSH_WIDTH, MOSAIC_BLOCK_SIZE, PALETTE_RGB,
};

pub const BUTTON_CANCEL: usize = 0;
pub const BUTTON_BRUSH: usize = 1;
pub const BUTTON_MOSAIC: usize = 2;
pub const BUTTON_SAVE: usize = 3;
pub const BUTTON_COPY: usize = 4;
pub const BUTTON_PIN: usize = 5;
pub const LABELS: [&str; 6] = ["取消", "画笔", "马赛克", "保存", "复制", "钉图"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    pub button_w: i32,
    pub button_h: i32,
    pub pad: i32,
    pub gap: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SliderLayout {
    /// The whole 32-DIP-high hit area, not only the thin painted track.
    pub hit: Rect,
    pub value_text: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextLayout {
    pub rect: Rect,
    pub swatches: Vec<Rect>,
    pub slider: Option<SliderLayout>,
    pub undo: Rect,
    pub undo_all: Rect,
    pub hint: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub primary: Rect,
    pub context: Option<ContextLayout>,
    pub buttons: [Rect; 6],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Button(usize),
    Swatch(usize),
    Slider,
    Undo,
    UndoAll,
}

#[derive(Clone, Copy, Debug)]
pub struct DrawState {
    pub active_tool: Option<Tool>,
    pub brush: BrushSettings,
    pub has_history: bool,
    pub hover: Option<Hit>,
}

pub fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi as i64 + 48) / 96) as i32
}

pub fn metrics(dpi: u32) -> Metrics {
    Metrics {
        button_w: scale(58, dpi),
        button_h: scale(32, dpi),
        pad: scale(6, dpi),
        gap: scale(8, dpi),
    }
}

fn primary_natural_width(dpi: u32) -> i32 {
    let m = metrics(dpi);
    m.button_w * LABELS.len() as i32 + m.pad * (LABELS.len() as i32 + 1)
}

fn palette_width(dpi: u32) -> i32 {
    9 * scale(24, dpi) + 8 * scale(3, dpi)
}

fn undo_widths(dpi: u32) -> (i32, i32, i32) {
    (scale(84, dpi), scale(66, dpi), scale(6, dpi))
}

fn context_natural_width(tool: Tool, dpi: u32) -> i32 {
    let pad = scale(8, dpi);
    let section = scale(12, dpi);
    let (undo, undo_all, undo_gap) = undo_widths(dpi);
    match tool {
        Tool::Brush => {
            pad + palette_width(dpi)
                + section
                + scale(112, dpi)
                + scale(6, dpi)
                + scale(42, dpi)
                + section
                + undo
                + undo_gap
                + undo_all
                + pad
        }
        Tool::Mosaic => pad + scale(196, dpi) + section + undo + undo_gap + undo_all + pad,
    }
}

fn build_context(rect: Rect, tool: Tool, dpi: u32, wrapped: bool) -> ContextLayout {
    let m = metrics(dpi);
    let ctrl_pad = scale(8, dpi);
    let button_h = m.button_h;
    let first_y = rect.top + m.pad;
    let second_y = first_y + button_h + scale(4, dpi);
    let undo_y = if wrapped { second_y } else { first_y };
    let (undo_w, undo_all_w, undo_gap) = undo_widths(dpi);
    let undo_all = Rect::new(
        rect.right - ctrl_pad - undo_all_w,
        undo_y,
        rect.right - ctrl_pad,
        undo_y + button_h,
    );
    let undo = Rect::new(
        undo_all.left - undo_gap - undo_w,
        undo_y,
        undo_all.left - undo_gap,
        undo_y + button_h,
    );

    match tool {
        Tool::Brush => {
            let slot = scale(24, dpi);
            let gap = scale(3, dpi);
            let top = if wrapped {
                first_y + (button_h - slot) / 2
            } else {
                rect.top + (rect.height() - slot) / 2
            };
            let mut swatches = Vec::with_capacity(PALETTE_RGB.len());
            for index in 0..PALETTE_RGB.len() {
                let x = rect.left + ctrl_pad + index as i32 * (slot + gap);
                swatches.push(Rect::new(x, top, x + slot, top + slot));
            }
            let slider_left = if wrapped {
                rect.left + ctrl_pad
            } else {
                rect.left + ctrl_pad + palette_width(dpi) + scale(12, dpi)
            };
            let y = if wrapped { second_y } else { first_y };
            let slider = SliderLayout {
                hit: Rect::new(slider_left, y, slider_left + scale(112, dpi), y + button_h),
                value_text: Rect::new(
                    slider_left + scale(112, dpi) + scale(6, dpi),
                    y,
                    slider_left + scale(112, dpi) + scale(6, dpi) + scale(42, dpi),
                    y + button_h,
                ),
            };
            ContextLayout {
                rect,
                swatches,
                slider: Some(slider),
                undo,
                undo_all,
                hint: None,
            }
        }
        Tool::Mosaic => {
            let hint = Rect::new(
                rect.left + ctrl_pad,
                first_y,
                (undo.left - scale(12, dpi)).max(rect.left + ctrl_pad),
                first_y + button_h,
            );
            ContextLayout {
                rect,
                swatches: Vec::new(),
                slider: None,
                undo,
                undo_all,
                hint: Some(hint),
            }
        }
    }
}

/// Lays out the primary row and, only for an active annotation tool, its
/// attached control row. Both are kept inside the monitor containing the
/// selection centre.
pub fn layout(
    selection: Rect,
    monitor: &MonitorInfo,
    dpi: u32,
    active_tool: Option<Tool>,
) -> Layout {
    let m = metrics(dpi);
    let stack_gap = scale(4, dpi);
    let primary_w = primary_natural_width(dpi);
    let primary_h = m.button_h + m.pad * 2;
    let available_w = (monitor.rect.width() - m.gap * 2).max(0);
    let wrapped = active_tool == Some(Tool::Brush)
        && context_natural_width(Tool::Brush, dpi) > available_w
        && available_w >= primary_w;
    let context_w = active_tool.map(|tool| {
        if wrapped {
            available_w
        } else {
            primary_w.max(context_natural_width(tool, dpi))
        }
    });
    let context_h = if wrapped {
        m.pad * 2 + m.button_h * 2 + scale(4, dpi)
    } else {
        primary_h
    };

    let min_x = monitor.rect.left + m.gap;
    let max_primary_x = (monitor.rect.right - m.gap - primary_w).max(min_x);
    let primary_left = (selection.right - primary_w).clamp(min_x, max_primary_x);

    let min_y = monitor.rect.top + m.gap;
    let inner_bottom = monitor.rect.bottom - m.gap;
    let max_y = (inner_bottom - primary_h).max(min_y);
    let below_y = selection.bottom + m.gap;
    let above_y = selection.top - m.gap - primary_h;
    let primary_top = if below_y <= max_y && below_y >= min_y {
        below_y
    } else if above_y >= min_y && above_y <= max_y {
        above_y
    } else {
        (selection.bottom - m.gap - primary_h).clamp(min_y, max_y)
    };

    let primary = Rect::new(
        primary_left,
        primary_top,
        primary_left + primary_w,
        primary_top + primary_h,
    );
    let context = active_tool.map(|tool| {
        let context_w = context_w.unwrap_or(primary_w);
        let max_x = (monitor.rect.right - m.gap - context_w).max(min_x);
        let x = (primary.right - context_w).clamp(min_x, max_x);
        let below = primary.bottom + stack_gap;
        let above = primary.top - stack_gap - context_h;
        let fits = |top: i32| top >= min_y && top + context_h <= inner_bottom;
        let primary_was_above_selection = primary.bottom <= selection.top;
        let mut context_top = if primary_was_above_selection {
            above
        } else {
            below
        };
        if !fits(context_top) {
            context_top = if primary_was_above_selection {
                below
            } else {
                above
            };
        }
        if !fits(context_top) {
            let max_context_y = (inner_bottom - context_h).max(min_y);
            let free_above = primary.top - stack_gap - min_y;
            let free_below = inner_bottom - primary.bottom - stack_gap;
            context_top = if free_above >= free_below {
                above.clamp(min_y, max_context_y)
            } else {
                below.clamp(min_y, max_context_y)
            };
        }
        build_context(
            Rect::new(x, context_top, x + context_w, context_top + context_h),
            tool,
            dpi,
            wrapped,
        )
    });

    Layout {
        primary,
        context,
        buttons: button_rects(primary, dpi),
    }
}

pub fn button_rects(primary: Rect, dpi: u32) -> [Rect; 6] {
    let m = metrics(dpi);
    let count = LABELS.len() as i32;
    let inner_left = primary.left + m.pad;
    let inner_right = primary.right - m.pad;
    let inner_w = (inner_right - inner_left).max(0);
    let min_gap = m.pad;
    let extra = (inner_w - count * m.button_w - (count - 1) * min_gap).max(0);
    let gap = min_gap + extra / (count - 1);
    let used = count * m.button_w + (count - 1) * gap;
    let start = inner_left + (inner_w - used) / 2;
    let y = primary.top + m.pad;
    let mut result = [Rect::default(); 6];
    for (i, slot) in result.iter_mut().enumerate() {
        let bx = start + i as i32 * (m.button_w + gap);
        *slot = Rect::new(bx, y, bx + m.button_w, y + m.button_h);
    }
    result
}

impl Layout {
    pub fn button_at(&self, point: Point) -> Option<usize> {
        self.buttons.iter().position(|rect| rect.contains(point))
    }

    /// `has_history` controls whether the two undo controls are interactive.
    /// Disabled controls deliberately produce no hit so they have no hover or
    /// click action.
    pub fn hit(&self, point: Point, has_history: bool) -> Option<Hit> {
        if let Some(index) = self.button_at(point) {
            return Some(Hit::Button(index));
        }
        let context = self.context.as_ref()?;
        if !context.rect.contains(point) {
            return None;
        }
        if let Some(index) = context
            .swatches
            .iter()
            .position(|rect| rect.contains(point))
        {
            return Some(Hit::Swatch(index));
        }
        if context
            .slider
            .is_some_and(|slider| slider.hit.contains(point))
        {
            return Some(Hit::Slider);
        }
        if has_history {
            if context.undo.contains(point) {
                return Some(Hit::Undo);
            }
            if context.undo_all.contains(point) {
                return Some(Hit::UndoAll);
            }
        }
        None
    }

    pub fn contains(&self, point: Point) -> bool {
        self.primary.contains(point)
            || self
                .context
                .as_ref()
                .is_some_and(|context| context.rect.contains(point))
    }
}

fn slider_inset(dpi: u32) -> i32 {
    scale(7, dpi).max(1)
}

pub fn slider_value_at(slider: Rect, dpi: u32, point: Point) -> i32 {
    let inset = slider_inset(dpi);
    let left = slider.left + inset;
    let right = (slider.right - inset).max(left);
    if right == left {
        return MIN_BRUSH_WIDTH;
    }
    let fraction = ((point.x - left) as f64 / (right - left) as f64).clamp(0.0, 1.0);
    let span = (MAX_BRUSH_WIDTH - MIN_BRUSH_WIDTH) as f64;
    MIN_BRUSH_WIDTH + (fraction * span).round() as i32
}

pub fn slider_center(slider: Rect, dpi: u32, value: i32) -> Point {
    let inset = slider_inset(dpi);
    let left = slider.left + inset;
    let right = (slider.right - inset).max(left);
    let value = value.clamp(MIN_BRUSH_WIDTH, MAX_BRUSH_WIDTH);
    let fraction = (value - MIN_BRUSH_WIDTH) as f64 / (MAX_BRUSH_WIDTH - MIN_BRUSH_WIDTH) as f64;
    Point::new(
        left + (fraction * (right - left) as f64).round() as i32,
        slider.top + slider.height() / 2,
    )
}

pub fn draw(hdc: HDC, layout: &Layout, origin: Point, dpi: u32, state: &DrawState) {
    draw_panel(hdc, local_rect(layout.primary, origin), dpi);
    if let Some(context) = &layout.context {
        draw_panel(hdc, local_rect(context.rect, origin), dpi);
    }

    let font = make_font(dpi);
    let old_font = if font.0.is_null() {
        HGDIOBJ(std::ptr::null_mut())
    } else {
        unsafe { SelectObject(hdc, HGDIOBJ(font.0)) }
    };
    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
    }

    for (index, button) in layout.buttons.iter().enumerate() {
        let active = (index == BUTTON_BRUSH && state.active_tool == Some(Tool::Brush))
            || (index == BUTTON_MOSAIC && state.active_tool == Some(Tool::Mosaic));
        draw_button(
            hdc,
            local_rect(*button, origin),
            LABELS[index],
            dpi,
            state.hover == Some(Hit::Button(index)),
            active,
            true,
        );
    }

    if let Some(context) = &layout.context {
        for (index, swatch) in context.swatches.iter().enumerate() {
            draw_swatch(
                hdc,
                local_rect(*swatch, origin),
                dpi,
                PALETTE_RGB[index],
                index == state.brush.normalized().color_index,
                state.hover == Some(Hit::Swatch(index)),
            );
        }
        if let Some(slider) = context.slider {
            draw_slider(
                hdc,
                slider,
                origin,
                dpi,
                state.brush.normalized().width,
                &font,
            );
        }
        if let Some(hint) = context.hint {
            draw_simple_text(
                hdc,
                local_rect(hint, origin),
                &format!(
                    "固定马赛克 {} × {} 像素",
                    MOSAIC_BLOCK_SIZE, MOSAIC_BLOCK_SIZE
                ),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                color(191, 197, 207),
            );
        }
        draw_button(
            hdc,
            local_rect(context.undo, origin),
            "撤销上一步",
            dpi,
            state.has_history && state.hover == Some(Hit::Undo),
            false,
            state.has_history,
        );
        draw_button(
            hdc,
            local_rect(context.undo_all, origin),
            "全部撤销",
            dpi,
            state.has_history && state.hover == Some(Hit::UndoAll),
            false,
            state.has_history,
        );
    }

    unsafe {
        if !font.0.is_null() {
            let _ = SelectObject(hdc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    }
}

fn local_rect(rect: Rect, origin: Point) -> Rect {
    Rect::new(
        rect.left - origin.x,
        rect.top - origin.y,
        rect.right - origin.x,
        rect.bottom - origin.y,
    )
}

fn draw_panel(hdc: HDC, local: Rect, dpi: u32) {
    let radius = scale(9, dpi);
    fill_round_rect(hdc, local, radius, color(28, 30, 34));
    let pen = unsafe { CreatePen(PS_SOLID, 1, color(80, 86, 96)) };
    if pen.0.is_null() {
        return;
    }
    let old_pen = unsafe { SelectObject(hdc, HGDIOBJ(pen.0)) };
    let old_brush = unsafe { SelectObject(hdc, GetStockObject(NULL_BRUSH)) };
    unsafe {
        let _ = RoundRect(
            hdc,
            local.left,
            local.top,
            local.right,
            local.bottom,
            radius,
            radius,
        );
        let _ = SelectObject(hdc, old_brush);
        let _ = SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

fn draw_button(
    hdc: HDC,
    local: Rect,
    label: &str,
    dpi: u32,
    hover: bool,
    active: bool,
    enabled: bool,
) {
    if active {
        fill_round_rect(
            hdc,
            local,
            scale(6, dpi),
            if hover {
                color(43, 112, 184)
            } else {
                color(30, 92, 155)
            },
        );
    } else if hover && enabled {
        fill_round_rect(hdc, local, scale(6, dpi), color(58, 64, 74));
    }
    let text_color = if enabled {
        color(240, 240, 240)
    } else {
        color(112, 117, 126)
    };
    draw_simple_text(
        hdc,
        local,
        label,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        text_color,
    );
}

fn draw_swatch(hdc: HDC, slot: Rect, dpi: u32, rgb: [u8; 3], selected: bool, hover: bool) {
    if hover || selected {
        fill_round_rect(
            hdc,
            slot,
            scale(6, dpi),
            if selected {
                color(44, 65, 91)
            } else {
                color(58, 64, 74)
            },
        );
    }
    let inset = scale(3, dpi).max(1);
    let visual = Rect::new(
        slot.left + inset,
        slot.top + inset,
        slot.right - inset,
        slot.bottom - inset,
    );
    if visual.is_empty() {
        return;
    }
    let brush = unsafe { CreateSolidBrush(color(rgb[0], rgb[1], rgb[2])) };
    if brush.0.is_null() {
        return;
    }
    let old_brush = unsafe { SelectObject(hdc, HGDIOBJ(brush.0)) };
    let ring = if selected {
        unsafe { CreatePen(PS_SOLID, scale(2, dpi).max(1), color(96, 176, 255)) }
    } else {
        unsafe { CreatePen(PS_SOLID, 1, color(130, 136, 146)) }
    };
    let old_pen = if ring.0.is_null() {
        HGDIOBJ(std::ptr::null_mut())
    } else {
        unsafe { SelectObject(hdc, HGDIOBJ(ring.0)) }
    };
    unsafe {
        let _ = Ellipse(hdc, visual.left, visual.top, visual.right, visual.bottom);
        if !ring.0.is_null() {
            let _ = SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(ring.0));
        }
        let _ = SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

fn draw_slider(
    hdc: HDC,
    slider: SliderLayout,
    origin: Point,
    dpi: u32,
    value: i32,
    _font: &windows::Win32::Graphics::Gdi::HFONT,
) {
    let hit = local_rect(slider.hit, origin);
    let knob = slider_center(slider.hit, dpi, value);
    let knob = Point::new(knob.x - origin.x, knob.y - origin.y);
    let inset = slider_inset(dpi);
    let left = hit.left + inset;
    let right = hit.right - inset;
    let thickness = scale(4, dpi).max(1);
    let top = hit.top + (hit.height() - thickness) / 2;
    fill_rect(
        hdc,
        Rect::new(left, top, right, top + thickness),
        color(76, 82, 94),
    );
    if knob.x > left {
        fill_rect(
            hdc,
            Rect::new(left, top, knob.x, top + thickness),
            color(60, 151, 235),
        );
    }
    let radius = scale(7, dpi).max(2);
    let brush = unsafe { CreateSolidBrush(color(60, 151, 235)) };
    if !brush.0.is_null() {
        let old_brush = unsafe { SelectObject(hdc, HGDIOBJ(brush.0)) };
        let old_pen = unsafe { SelectObject(hdc, GetStockObject(NULL_PEN)) };
        unsafe {
            let _ = Ellipse(
                hdc,
                knob.x - radius,
                knob.y - radius,
                knob.x + radius + 1,
                knob.y + radius + 1,
            );
            let _ = SelectObject(hdc, old_pen);
            let _ = SelectObject(hdc, old_brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }
    draw_simple_text(
        hdc,
        local_rect(slider.value_text, origin),
        &format!("{value} px"),
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        color(225, 229, 235),
    );
}

fn fill_rect(hdc: HDC, rect: Rect, value: COLORREF) {
    if rect.is_empty() {
        return;
    }
    let brush = unsafe { CreateSolidBrush(value) };
    if brush.0.is_null() {
        return;
    }
    let native = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    unsafe {
        let _ = FillRect(hdc, &native, HBRUSH(brush.0));
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

fn fill_round_rect(hdc: HDC, rect: Rect, radius: i32, value: COLORREF) {
    if rect.is_empty() {
        return;
    }
    let brush = unsafe { CreateSolidBrush(value) };
    if brush.0.is_null() {
        return;
    }
    let old_brush = unsafe { SelectObject(hdc, HGDIOBJ(brush.0)) };
    let old_pen = unsafe { SelectObject(hdc, GetStockObject(NULL_PEN)) };
    unsafe {
        let _ = RoundRect(
            hdc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        let _ = SelectObject(hdc, old_pen);
        let _ = SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

fn draw_simple_text(hdc: HDC, rect: Rect, text: &str, flags: DRAW_TEXT_FORMAT, value: COLORREF) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut native = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    unsafe {
        let _ = SetTextColor(hdc, value);
        let _ = DrawTextW(hdc, &mut wide, &mut native, flags);
    }
}

fn make_font(dpi: u32) -> windows::Win32::Graphics::Gdi::HFONT {
    let face = crate::win_util::wide("Microsoft YaHei UI");
    let height = -scale(12, dpi);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

fn color(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor() -> MonitorInfo {
        MonitorInfo {
            hmon: windows::Win32::Graphics::Gdi::HMONITOR::default(),
            device_name: "DISPLAY".to_string(),
            rect: Rect::new(0, 0, 1920, 1080),
            dpi: 96,
            color_mode: crate::capture::hdr::ColorMode::Sdr,
        }
    }

    #[test]
    fn places_toolbar_inside_monitor() {
        let selection = Rect::new(100, 100, 500, 400);
        let toolbar = layout(selection, &monitor(), 96, None);
        assert!(toolbar.primary.left >= 0);
        assert!(toolbar.primary.right <= 1920);
        assert!(toolbar.primary.top >= 0);
        assert!(toolbar.primary.bottom <= 1080);
        assert_eq!(
            toolbar.primary.height(),
            metrics(96).button_h + metrics(96).pad * 2
        );
        assert!(toolbar.context.is_none());
    }

    #[test]
    fn six_buttons_are_in_the_agreed_order_and_hit_their_centres() {
        assert_eq!(LABELS, ["取消", "画笔", "马赛克", "保存", "复制", "钉图"]);
        assert_eq!(BUTTON_CANCEL, 0);
        assert_eq!(BUTTON_BRUSH, 1);
        assert_eq!(BUTTON_MOSAIC, 2);
        assert_eq!(BUTTON_SAVE, 3);
        assert_eq!(BUTTON_COPY, 4);
        assert_eq!(BUTTON_PIN, 5);

        let selection = Rect::new(100, 100, 500, 400);
        let dpi = 96;
        let toolbar = layout(selection, &monitor(), dpi, None);
        assert_eq!(toolbar.primary.right, selection.right);
        for (index, button) in toolbar.buttons.iter().enumerate() {
            assert_eq!(toolbar.button_at(button.center()), Some(index));
            assert_eq!(
                toolbar.hit(button.center(), false),
                Some(Hit::Button(index))
            );
            assert!(toolbar.primary.contains(button.center()));
            if index > 0 {
                assert!(toolbar.buttons[index - 1].right < button.left);
            }
        }
        assert_eq!(toolbar.hit(Point::new(0, 0), false), None);
    }

    #[test]
    fn context_is_shown_only_for_the_active_tool_and_has_expected_controls() {
        let selection = Rect::new(100, 100, 500, 400);
        let brush = layout(selection, &monitor(), 96, Some(Tool::Brush));
        let context = brush.context.as_ref().unwrap();
        assert!(context.rect.left < brush.primary.left);
        let inactive = layout(selection, &monitor(), 96, None);
        assert_eq!(brush.primary, inactive.primary);
        assert_eq!(brush.buttons, inactive.buttons);
        assert_eq!(context.swatches.len(), 9);
        assert!(context.slider.is_some());
        assert!(context.hint.is_none());
        for (index, swatch) in context.swatches.iter().enumerate() {
            assert!(context.rect.contains(swatch.center()));
            assert_eq!(brush.hit(swatch.center(), false), Some(Hit::Swatch(index)));
        }
        let slider = context.slider.unwrap();
        assert_eq!(brush.hit(slider.hit.center(), false), Some(Hit::Slider));
        assert_eq!(brush.hit(context.undo.center(), false), None);
        assert_eq!(brush.hit(context.undo.center(), true), Some(Hit::Undo));
        assert_eq!(
            brush.hit(context.undo_all.center(), true),
            Some(Hit::UndoAll)
        );

        let mosaic = layout(selection, &monitor(), 96, Some(Tool::Mosaic));
        let context = mosaic.context.as_ref().unwrap();
        assert!(context.swatches.is_empty());
        assert!(context.slider.is_none());
        assert!(context.hint.is_some());
        assert_eq!(
            mosaic.hit(context.undo_all.center(), true),
            Some(Hit::UndoAll)
        );

        let below = Rect::new(
            brush.context.as_ref().unwrap().undo.center().x,
            brush.primary.bottom + 1,
            brush.context.as_ref().unwrap().undo.center().x + 1,
            brush.primary.bottom + 2,
        );
        assert_eq!(inactive.hit(below.center(), true), None);
    }

    #[test]
    fn slider_maps_endpoints_and_intermediate_points_to_whole_pixel_widths() {
        let selection = Rect::new(100, 100, 500, 400);
        let toolbar = layout(selection, &monitor(), 96, Some(Tool::Brush));
        let slider = toolbar.context.unwrap().slider.unwrap().hit;
        let center_y = slider.center().y;
        assert_eq!(
            slider_value_at(slider, 96, Point::new(slider.left, center_y)),
            1
        );
        assert_eq!(
            slider_value_at(slider, 96, Point::new(slider.right, center_y)),
            40
        );
        assert_eq!(
            slider_value_at(slider, 96, Point::new(slider.center().x, center_y)),
            21
        );
        assert_eq!(
            slider_center(slider, 96, MIN_BRUSH_WIDTH).x,
            slider.left + slider_inset(96)
        );
        assert_eq!(
            slider_center(slider, 96, MAX_BRUSH_WIDTH).x,
            slider.right - slider_inset(96)
        );
    }

    #[test]
    fn active_toolbar_fits_at_high_dpi_and_respects_bottom_and_top_edges() {
        let selection = Rect::new(100, 100, 500, 400);
        let monitor = monitor();
        for tool in [None, Some(Tool::Brush), Some(Tool::Mosaic)] {
            for dpi in [96, 144, 192] {
                let toolbar = layout(selection, &monitor, dpi, tool);
                let baseline = layout(selection, &monitor, dpi, None);
                assert_eq!(toolbar.primary, baseline.primary);
                assert_eq!(toolbar.buttons, baseline.buttons);
                assert!(toolbar.primary.left >= monitor.rect.left);
                assert!(toolbar.primary.right <= monitor.rect.right);
                assert_eq!(toolbar.buttons.len(), LABELS.len());
                for button in toolbar.buttons {
                    assert!(toolbar.primary.contains(button.center()));
                }
                if let Some(context) = toolbar.context {
                    assert!(context.rect.width() >= toolbar.primary.width());
                    assert!(context.rect.left >= monitor.rect.left);
                    assert!(context.rect.right <= monitor.rect.right);
                    assert!(context.rect.bottom <= monitor.rect.bottom);
                    if context.rect.top >= toolbar.primary.bottom {
                        assert!(toolbar.primary.bottom < context.rect.top);
                    } else {
                        assert!(context.rect.bottom < toolbar.primary.top);
                    }
                }
            }
        }

        let bottom_selection = Rect::new(100, 900, 500, 1050);
        for tool in [Some(Tool::Brush), Some(Tool::Mosaic)] {
            let toolbar = layout(bottom_selection, &monitor, 96, tool);
            let context = toolbar.context.unwrap();
            assert!(context.rect.bottom < bottom_selection.top);
            assert!(context.rect.bottom < toolbar.primary.top);
            assert!(toolbar.primary.top >= monitor.rect.top);
        }
    }

    #[test]
    fn showing_the_context_never_moves_the_primary_row() {
        let monitor = monitor();
        for selection in [
            Rect::new(100, 100, 500, 400),
            Rect::new(100, 800, 500, 1000),
            Rect::new(100, 900, 500, 1050),
            Rect::new(100, 0, 500, 200),
        ] {
            let inactive = layout(selection, &monitor, 96, None);
            for tool in [Tool::Brush, Tool::Mosaic] {
                let active = layout(selection, &monitor, 96, Some(tool));
                assert_eq!(active.primary, inactive.primary);
                assert_eq!(active.buttons, inactive.buttons);
                let context = active.context.as_ref().unwrap();
                assert!(context.rect.bottom <= monitor.rect.bottom - metrics(96).gap);
                assert!(
                    context.rect.bottom < active.primary.top
                        || context.rect.top > active.primary.bottom
                );
            }
        }

        // The old total-height placement moved this primary from y=1008 to
        // y=748 as soon as the context appeared.
        let selection = Rect::new(100, 800, 500, 1000);
        let inactive = layout(selection, &monitor, 96, None);
        let active = layout(selection, &monitor, 96, Some(Tool::Brush));
        assert_eq!(inactive.primary.top, 1008);
        assert_eq!(active.primary.top, inactive.primary.top);
        assert!(active.context.as_ref().unwrap().rect.bottom < active.primary.top);
    }

    #[test]
    fn negative_monitor_origin_is_supported_for_both_rows() {
        let mut monitor = monitor();
        monitor.rect = Rect::new(-1920, -300, 0, 780);
        let selection = Rect::new(-1600, 50, -1200, 350);
        let toolbar = layout(selection, &monitor, 96, Some(Tool::Brush));
        assert!(toolbar.primary.left >= monitor.rect.left);
        assert!(toolbar.primary.right <= monitor.rect.right);
        assert!(toolbar.context.unwrap().rect.bottom <= monitor.rect.bottom);
    }

    #[test]
    fn brush_context_wraps_on_a_narrow_monitor_without_losing_controls() {
        let mut monitor = monitor();
        monitor.rect = Rect::new(0, 0, 500, 600);
        let selection = Rect::new(50, 50, 300, 200);
        let toolbar = layout(selection, &monitor, 96, Some(Tool::Brush));
        let context = toolbar.context.as_ref().unwrap();
        assert!(context.rect.height() > toolbar.primary.height());
        assert!(context.rect.left >= monitor.rect.left + metrics(96).gap);
        assert!(context.rect.right <= monitor.rect.right - metrics(96).gap);
        assert_eq!(context.swatches.len(), 9);
        for (index, swatch) in context.swatches.iter().enumerate() {
            assert!(context.rect.contains(swatch.center()));
            assert_eq!(
                toolbar.hit(swatch.center(), false),
                Some(Hit::Swatch(index))
            );
        }
        let slider = context.slider.unwrap();
        assert!(context.rect.contains(slider.hit.center()));
        assert!(context.rect.contains(slider.value_text.center()));
        assert!(slider.value_text.right < context.undo.left);
        assert!(context.rect.contains(context.undo.center()));
        assert!(context.rect.contains(context.undo_all.center()));
        assert!(context.undo.top > context.swatches[0].bottom);
        assert_eq!(context.undo.top, slider.hit.top);
        assert_eq!(toolbar.hit(slider.hit.center(), true), Some(Hit::Slider));
    }
}
