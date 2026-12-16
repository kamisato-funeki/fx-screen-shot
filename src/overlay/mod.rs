pub mod annotate;
pub mod color;
pub mod edit;
pub mod keyboard;
pub mod snap;
pub mod toolbar;
pub mod window;

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_C, VK_DOWN, VK_ESCAPE, VK_LBUTTON, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SetCursorPos, SetForegroundWindow, SetTimer, WM_APP,
};

use crate::capture::clipboard;
use crate::geometry::{Point, Rect};
use crate::logging;
use crate::monitor::{self, MonitorInfo};
use crate::naming;
use crate::pin::{self, PinRequest};
use crate::win_util::{self, WindowInfo};

use self::annotate::{BrushSettings, SelectionCanvas, Tool};
use self::color::ColorFormat;
use self::window::{DimSurface, FrameSurface, OverlayWindow};

pub const WM_APP_OVERLAY_CLOSE: u32 = WM_APP + 0x20;
pub use keyboard::WM_APP_OVERLAY_KEY;

pub const KEY_MOD_CTRL: u32 = 1;
pub const KEY_MOD_ALT: u32 = 2;
pub const KEY_MOD_WIN: u32 = 4;

const NOTICE_DURATION: Duration = Duration::from_millis(1200);
const COLOR_TIMER_INTERVAL_MS: u32 = 30;

#[derive(Clone, Debug)]
pub struct OverlayOptions {
    pub save_dir: PathBuf,
    pub clipboard: bool,
    pub snap_distance: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Hover,
    Dragging,
    Locked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionMode {
    Free,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorKind {
    Crosshair,
    Arrow,
    Move,
    SizeHorizontal,
    SizeVertical,
    SizeNwse,
    SizeNesw,
    Hand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditGesture {
    Brush { last: Point },
    Mosaic { start: Point, current: Point },
    Slider,
}

impl CursorKind {
    fn from_handle(handle: edit::Handle) -> Self {
        match handle {
            edit::Handle::West | edit::Handle::East => Self::SizeHorizontal,
            edit::Handle::North | edit::Handle::South => Self::SizeVertical,
            edit::Handle::NorthWest | edit::Handle::SouthEast => Self::SizeNwse,
            edit::Handle::NorthEast | edit::Handle::SouthWest => Self::SizeNesw,
        }
    }

    pub(crate) fn from_hit(hit: edit::Hit) -> Self {
        match hit {
            edit::Hit::Move => Self::Move,
            edit::Hit::Resize(handle) => Self::from_handle(handle),
        }
    }
}

pub struct OverlaySession {
    pub main_hwnd: HWND,
    pub options: OverlayOptions,
    pub frame: crate::capture::Frame,
    pub monitors: Vec<MonitorInfo>,
    pub windows: Vec<WindowInfo>,
    pub virtual_rect: Rect,
    pub overlays: Vec<OverlayWindow>,
    pub frame_surface: FrameSurface,
    pub dim_surface: DimSurface,
    pub phase: Phase,
    pub hover: Option<usize>,
    pub selection: Option<Rect>,
    pub selection_mode: SelectionMode,
    pub selection_drag: Option<edit::SelectionDrag>,
    pub locked_title: Option<String>,
    pub pressed: bool,
    pub dragging: bool,
    pub down_point: Point,
    pub down_window: Option<usize>,
    pub toolbar_layout: Option<toolbar::Layout>,
    pub toolbar_dpi: u32,
    pub toolbar_hover: Option<toolbar::Hit>,
    pub active_tool: Option<Tool>,
    pub brush_settings: BrushSettings,
    pub edit_canvas: Option<SelectionCanvas>,
    pub edit_gesture: Option<EditGesture>,
    pub color_format: ColorFormat,
    pub pointer: Option<Point>,
    pub pointer_on_monitor: bool,
    pub shift_down: bool,
    pub shift_armed: bool,
    pub copy_notice: Option<(String, Instant)>,
    pub pending_pin: Option<PinRequest>,
    pub close_requested: bool,
    pub hook: Option<keyboard::KeyboardHook>,
}

thread_local! {
    static SESSION: RefCell<Option<OverlaySession>> = const { RefCell::new(None) };
}

pub(super) fn with_session<R>(f: impl FnOnce(&OverlaySession) -> R) -> Option<R> {
    SESSION.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|session| session.as_ref().map(f))
    })
}

pub(super) fn with_session_mut<R>(f: impl FnOnce(&mut OverlaySession) -> R) -> Option<R> {
    SESSION.with(|cell| {
        cell.try_borrow_mut()
            .ok()
            .and_then(|mut session| session.as_mut().map(f))
    })
}

pub fn is_active() -> bool {
    SESSION.with(|cell| cell.borrow().is_some())
}

pub fn start(
    main_hwnd: HWND,
    frame: crate::capture::Frame,
    monitors: Vec<MonitorInfo>,
    windows: Vec<WindowInfo>,
    options: OverlayOptions,
) -> Result<()> {
    if monitors.is_empty() {
        return Err(anyhow!("没有可用的显示器"));
    }
    if is_active() {
        return Err(anyhow!("选区遮罩已经在运行"));
    }

    let virtual_rect = monitor::virtual_rect(&monitors);
    let frame_surface = FrameSurface::new(&frame)?;
    let dim_surface = DimSurface::new()?;
    let hinstance = HINSTANCE(unsafe { GetModuleHandleW(None)?.0 });
    let pointer = win_util::get_cursor_pos();
    let pointer_on_monitor = pointer
        .map(|point| monitors.iter().any(|monitor| monitor.rect.contains(point)))
        .unwrap_or(false);
    let shift_down = win_util::key_down(VK_SHIFT.0 as u32);

    let session = OverlaySession {
        main_hwnd,
        options,
        frame,
        monitors,
        windows,
        virtual_rect,
        overlays: Vec::new(),
        frame_surface,
        dim_surface,
        phase: Phase::Idle,
        hover: None,
        selection: None,
        selection_mode: SelectionMode::Free,
        selection_drag: None,
        locked_title: None,
        pressed: false,
        dragging: false,
        down_point: Point::default(),
        down_window: None,
        toolbar_layout: None,
        toolbar_dpi: 96,
        toolbar_hover: None,
        active_tool: None,
        brush_settings: BrushSettings::default(),
        edit_canvas: None,
        edit_gesture: None,
        color_format: ColorFormat::Rgb,
        pointer,
        pointer_on_monitor,
        shift_down,
        shift_armed: !shift_down,
        copy_notice: None,
        pending_pin: None,
        close_requested: false,
        hook: None,
    };

    SESSION.with(|cell| *cell.borrow_mut() = Some(session));

    let result = (|| -> Result<()> {
        let monitor_count = SESSION.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|session| session.monitors.len())
                .unwrap_or(0)
        });
        for index in 0..monitor_count {
            let monitor = SESSION
                .with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .and_then(|session| session.monitors.get(index).cloned())
                })
                .ok_or_else(|| anyhow!("显示器信息丢失"))?;
            let overlay = OverlayWindow::create(&monitor, index, hinstance)?;
            SESSION.with(|cell| {
                if let Some(session) = cell.borrow_mut().as_mut() {
                    session.overlays.push(overlay);
                }
            });
        }

        let fallback_hwnd = SESSION
            .with(|cell| {
                cell.borrow()
                    .as_ref()
                    .and_then(|session| session.overlays.first().map(|overlay| overlay.hwnd))
            })
            .ok_or_else(|| anyhow!("创建遮罩窗口失败"))?;

        let timer = unsafe {
            SetTimer(
                Some(fallback_hwnd),
                window::TIMER_COLOR_PICK,
                COLOR_TIMER_INTERVAL_MS,
                None,
            )
        };
        if timer == 0 {
            logging::warn("color picker timer could not be created; falling back to mouse events");
        }

        let cursor = win_util::get_cursor_pos().unwrap_or(Point::new(0, 0));
        let target = SESSION
            .with(|cell| {
                cell.borrow().as_ref().and_then(|session| {
                    session
                        .monitors
                        .iter()
                        .position(|monitor| monitor.rect.contains(cursor))
                        .and_then(|index| session.overlays.get(index).map(|overlay| overlay.hwnd))
                })
            })
            .unwrap_or(fallback_hwnd);

        unsafe {
            let _ = SetForegroundWindow(target);
            let _ = SetFocus(Some(target));
        }

        let hook = match keyboard::install(main_hwnd) {
            Ok(hook) => Some(hook),
            Err(err) => {
                logging::warn(&format!("keyboard hook install failed: {err:#}"));
                None
            }
        };
        SESSION.with(|cell| {
            if let Some(session) = cell.borrow_mut().as_mut() {
                session.hook = hook;
            }
        });

        with_session_mut(|session| {
            session.refresh_hover();
            session.invalidate_all();
        });
        window::set_cursor(CursorKind::Crosshair);
        logging::info("selection overlay opened");
        Ok(())
    })();

    if result.is_err() {
        finish();
    }
    result
}

pub fn finish() {
    let session = SESSION.with(|cell| cell.borrow_mut().take());
    let pending_pin = if let Some(mut session) = session {
        session.hook = None;
        for overlay in session.overlays.drain(..) {
            overlay.destroy();
        }
        logging::info("selection overlay closed");
        session.pending_pin.take()
    } else {
        None
    };
    if let Some(request) = pending_pin {
        let main_hwnd = request.main_hwnd;
        if let Err(err) = pin::create(request) {
            logging::error(&format!("pin create failed: {err:#}"));
            crate::app::notify_error(main_hwnd, &format!("钉图失败：{err:#}"));
        }
    }
    window::set_cursor(CursorKind::Arrow);
}

fn arrow_delta(vk: u32) -> Option<(i32, i32)> {
    if vk == VK_LEFT.0 as u32 {
        Some((-1, 0))
    } else if vk == VK_RIGHT.0 as u32 {
        Some((1, 0))
    } else if vk == VK_UP.0 as u32 {
        Some((0, -1))
    } else if vk == VK_DOWN.0 as u32 {
        Some((0, 1))
    } else {
        None
    }
}

fn nudge_target(point: Point, dx: i32, dy: i32, bounds: Rect) -> Point {
    let max_x = bounds.right.saturating_sub(1).max(bounds.left);
    let max_y = bounds.bottom.saturating_sub(1).max(bounds.top);
    Point::new(
        point.x.saturating_add(dx).clamp(bounds.left, max_x),
        point.y.saturating_add(dy).clamp(bounds.top, max_y),
    )
}

pub fn handle_key(vk: u32, modifiers: u32) {
    with_session_mut(|session| {
        if session.close_requested {
            return;
        }
        if vk == VK_ESCAPE.0 as u32 {
            session.request_close();
        } else if vk == VK_RETURN.0 as u32 || vk == VK_SPACE.0 as u32 {
            if session.phase == Phase::Locked && session.edit_gesture.is_none() {
                session.save_or_copy(false);
            }
        } else if vk == VK_Z.0 as u32 {
            if modifiers & KEY_MOD_CTRL != 0 && modifiers & (KEY_MOD_ALT | KEY_MOD_WIN) == 0 {
                session.undo_last();
            }
        } else if vk == VK_C.0 as u32 {
            if modifiers & (KEY_MOD_ALT | KEY_MOD_WIN) != 0 {
                return;
            }
            if modifiers & KEY_MOD_CTRL != 0 {
                if session.phase == Phase::Locked && session.edit_gesture.is_none() {
                    session.save_or_copy(true);
                }
            } else if session.active_tool.is_none() && session.edit_gesture.is_none() {
                session.copy_color();
            }
        } else if let Some((dx, dy)) = arrow_delta(vk) {
            if modifiers & (KEY_MOD_ALT | KEY_MOD_WIN) != 0 {
                return;
            }
            session.nudge_cursor(dx, dy);
        }
    });
}

impl OverlaySession {
    fn dpi_at(&self, point: Point) -> u32 {
        monitor::select_monitor(point, &self.monitors)
            .and_then(|index| self.monitors.get(index))
            .map(|monitor| monitor.dpi)
            .unwrap_or(96)
    }

    fn monitor_for_rect(&self, rect: Rect) -> Option<&MonitorInfo> {
        let index = monitor::select_monitor(rect.center(), &self.monitors)?;
        self.monitors.get(index)
    }

    fn refresh_toolbar(&mut self, rect: Rect) {
        let dpi = self.dpi_at(rect.center());
        let active_tool = self.active_tool;
        self.toolbar_dpi = dpi;
        self.toolbar_layout = self
            .monitor_for_rect(rect)
            .map(|monitor| toolbar::layout(rect, monitor, dpi, active_tool));
        self.toolbar_hover = None;
    }

    pub fn has_history(&self) -> bool {
        self.edit_canvas
            .as_ref()
            .is_some_and(SelectionCanvas::is_edited)
    }

    fn geometry_locked(&self) -> bool {
        self.active_tool.is_some() || self.has_history()
    }

    fn toolbar_hit_at(&self, point: Point) -> Option<toolbar::Hit> {
        self.toolbar_layout
            .as_ref()
            .and_then(|layout| layout.hit(point, self.has_history()))
    }

    fn toolbar_contains(&self, point: Point) -> bool {
        self.toolbar_layout
            .as_ref()
            .is_some_and(|layout| layout.contains(point))
    }

    fn refresh_pointer(&mut self) -> bool {
        let point = win_util::get_cursor_pos();
        let on_monitor = point
            .map(|point| {
                self.monitors
                    .iter()
                    .any(|monitor| monitor.rect.contains(point))
            })
            .unwrap_or(false);
        let changed = point != self.pointer || on_monitor != self.pointer_on_monitor;
        self.pointer = point;
        self.pointer_on_monitor = on_monitor;
        changed
    }

    fn update_pointer(&mut self, point: Point) -> bool {
        let on_monitor = self
            .monitors
            .iter()
            .any(|monitor| monitor.rect.contains(point));
        let changed = self.pointer != Some(point) || self.pointer_on_monitor != on_monitor;
        self.pointer = Some(point);
        self.pointer_on_monitor = on_monitor;
        changed
    }

    /// `Shift` is a latch: the first press switches RGB to HEX, the next press
    /// switches back. The key-down that opened the overlay (Shift+F1) is
    /// ignored until Shift is released once.
    fn update_format_from_shift(&mut self) -> bool {
        let down = win_util::key_down(VK_SHIFT.0 as u32);
        let mut changed = false;
        if !down {
            self.shift_armed = true;
        }
        if down != self.shift_down {
            if down && self.shift_armed {
                self.color_format = self.color_format.toggle();
                changed = true;
            }
            self.shift_down = down;
        }
        changed
    }

    fn clear_expired_notice(&mut self) -> bool {
        if let Some((_, until)) = &self.copy_notice {
            if Instant::now() >= *until {
                self.copy_notice = None;
                return true;
            }
        }
        false
    }

    pub fn on_tick(&mut self) {
        if self.close_requested {
            return;
        }
        let mut changed = self.refresh_pointer();
        changed |= self.update_format_from_shift();
        changed |= self.clear_expired_notice();
        if changed {
            self.invalidate_all();
        }
    }

    fn can_nudge_cursor(&self) -> bool {
        if self.close_requested
            || self.pressed
            || self.dragging
            || self.edit_gesture.is_some()
            || self.phase == Phase::Dragging
            || self.selection_drag.is_some()
        {
            return false;
        }
        // Defensive: the overlay can open while the left button is already
        // held, before it has seen WM_LBUTTONDOWN.
        !win_util::key_down(VK_LBUTTON.0 as u32)
    }

    /// Moves the real cursor by one pixel, then runs the normal mouse-move
    /// path so hover, selection, toolbar and color sampling all stay in sync.
    pub fn nudge_cursor(&mut self, dx: i32, dy: i32) {
        if !self.can_nudge_cursor() {
            return;
        }
        let Some(point) = win_util::get_cursor_pos() else {
            return;
        };
        let target = nudge_target(point, dx, dy, self.virtual_rect);
        if target == point {
            return;
        }
        if unsafe { SetCursorPos(target.x, target.y) }.is_err() {
            return;
        }
        self.on_mouse_move();
    }

    pub fn sample_color(&self, point: Point) -> Option<[u8; 3]> {
        if !self
            .monitors
            .iter()
            .any(|monitor| monitor.rect.contains(point))
        {
            return None;
        }
        self.frame.pixel_at(point)
    }

    fn color_at_pointer(&self) -> Option<(Point, [u8; 3])> {
        let point = self.pointer?;
        let rgb = self.sample_color(point)?;
        Some((point, rgb))
    }

    fn show_notice(&mut self, text: &str) {
        self.copy_notice = Some((text.to_string(), Instant::now() + NOTICE_DURATION));
        self.invalidate_all();
    }

    fn copy_color(&mut self) {
        // Make Shift+C and fast pointer movement work even if the 30 ms timer
        // has not observed them yet.
        let _ = self.refresh_pointer();
        self.update_format_from_shift();
        let Some((point, rgb)) = self.color_at_pointer() else {
            self.show_notice("无有效像素");
            logging::warn("color picker: no pixel under cursor");
            return;
        };
        let text = self.color_format.copy_value(rgb);
        match clipboard::copy_text(self.main_hwnd, &text) {
            Ok(()) => {
                logging::info(&format!(
                    "color copied at ({}, {}): {}",
                    point.x, point.y, text
                ));
                self.show_notice("已复制");
            }
            Err(err) => {
                logging::warn(&format!("copy color to clipboard failed: {err:#}"));
                self.show_notice("复制失败");
            }
        }
    }

    fn hit_selection(&self, point: Point) -> Option<edit::Hit> {
        let selection = self.selection?;
        let tolerance = toolbar::scale(edit::HANDLE_TOLERANCE, self.dpi_at(point)).max(1);
        edit::hit_test(selection, point, tolerance)
    }

    pub fn cursor_kind(&self) -> CursorKind {
        if self.close_requested {
            return CursorKind::Arrow;
        }
        match self.phase {
            Phase::Idle | Phase::Hover | Phase::Dragging => CursorKind::Crosshair,
            Phase::Locked => {
                if let Some(gesture) = self.edit_gesture {
                    return match gesture {
                        EditGesture::Slider => CursorKind::Hand,
                        EditGesture::Brush { .. } | EditGesture::Mosaic { .. } => {
                            CursorKind::Crosshair
                        }
                    };
                }
                if let Some(drag) = self.selection_drag {
                    return match drag.mode {
                        edit::DragMode::Move => CursorKind::Move,
                        edit::DragMode::Resize(handle) => CursorKind::from_handle(handle),
                    };
                }
                let Some(point) = win_util::get_cursor_pos() else {
                    return CursorKind::Arrow;
                };
                if self.toolbar_hit_at(point).is_some() {
                    return CursorKind::Hand;
                }
                if self.toolbar_contains(point) {
                    return CursorKind::Arrow;
                }
                if self.active_tool.is_some() {
                    return self
                        .selection
                        .filter(|selection| selection.contains(point))
                        .map(|_| CursorKind::Crosshair)
                        .unwrap_or(CursorKind::Arrow);
                }
                if self.has_history() {
                    return CursorKind::Arrow;
                }
                self.hit_selection(point)
                    .map(CursorKind::from_hit)
                    .unwrap_or(CursorKind::Arrow)
            }
        }
    }

    pub fn refresh_hover(&mut self) {
        let Some(point) = win_util::get_cursor_pos() else {
            return;
        };
        self.hover = win_util::window_at_point(&self.windows, point);
        if let Some(index) = self.hover {
            if let Some(window) = self.windows.get(index) {
                self.selection = Some(window.rect.clamp_to(self.virtual_rect));
                self.phase = Phase::Hover;
                return;
            }
        }
        self.selection = None;
        self.phase = Phase::Idle;
    }

    pub fn on_mouse_move(&mut self) {
        let Some(point) = win_util::get_cursor_pos() else {
            return;
        };
        self.on_mouse_move_at(point);
    }

    pub fn on_mouse_move_at(&mut self, point: Point) {
        if self.close_requested {
            return;
        }
        let mut ui_changed = self.update_pointer(point);
        ui_changed |= self.update_format_from_shift();
        ui_changed |= self.clear_expired_notice();
        if ui_changed {
            self.invalidate_all();
        }

        if self.phase == Phase::Locked {
            if let Some(gesture) = self.edit_gesture {
                match gesture {
                    EditGesture::Brush { last } => {
                        let settings = self.brush_settings;
                        if self
                            .edit_canvas
                            .as_mut()
                            .is_some_and(|canvas| canvas.extend_brush(last, point, settings))
                        {
                            self.edit_gesture = Some(EditGesture::Brush { last: point });
                        }
                    }
                    EditGesture::Mosaic { start, .. } => {
                        self.edit_gesture = Some(EditGesture::Mosaic {
                            start,
                            current: point,
                        });
                    }
                    EditGesture::Slider => {
                        if let Some(slider) = self
                            .toolbar_layout
                            .as_ref()
                            .and_then(|layout| layout.context.as_ref())
                            .and_then(|context| context.slider)
                            .map(|slider| slider.hit)
                        {
                            self.brush_settings.width =
                                toolbar::slider_value_at(slider, self.toolbar_dpi, point);
                        }
                    }
                }
                self.invalidate_all();
                return;
            }
            if let Some(drag) = self.selection_drag {
                let delta = Point::new(point.x - drag.start.x, point.y - drag.start.y);
                if delta.x != 0 || delta.y != 0 {
                    let updated = match drag.mode {
                        edit::DragMode::Move => {
                            edit::move_rect(drag.original, delta, self.virtual_rect)
                        }
                        edit::DragMode::Resize(handle) => {
                            edit::resize_rect(drag.original, delta, handle, self.virtual_rect)
                        }
                    };
                    if self.selection != Some(updated) {
                        self.selection = Some(updated);
                        self.selection_mode = SelectionMode::Free;
                        self.locked_title = None;
                        self.refresh_toolbar(updated);
                        self.invalidate_all();
                    }
                }
                return;
            }

            let hover = self.toolbar_hit_at(point);
            if hover != self.toolbar_hover {
                self.toolbar_hover = hover;
                self.invalidate_all();
            }
            return;
        }

        if self.pressed {
            let distance = snap::distance(point, self.down_point);
            if !self.dragging && distance <= 3 {
                return;
            }
            self.dragging = true;
            self.phase = Phase::Dragging;
            let raw = Rect::from_points(self.down_point, point);
            let dpi = self.dpi_at(point);
            let threshold = toolbar::scale(self.options.snap_distance, dpi);
            let snapped = snap::snap_rect(
                raw,
                &self.windows,
                &self.monitors,
                threshold,
                self.virtual_rect,
            );
            self.selection = Some(snapped);
            self.invalidate_all();
            return;
        }

        self.hover = win_util::window_at_point(&self.windows, point);
        if let Some(index) = self.hover {
            if let Some(window) = self.windows.get(index) {
                self.selection = Some(window.rect.clamp_to(self.virtual_rect));
                self.phase = Phase::Hover;
                self.invalidate_all();
                return;
            }
        }
        if self.selection.is_some() || self.phase != Phase::Idle {
            self.selection = None;
            self.phase = Phase::Idle;
            self.invalidate_all();
        }
    }

    pub fn on_lbutton_down(&mut self, hwnd: HWND, point: Point) {
        if self.close_requested {
            return;
        }
        let mut ui_changed = self.update_pointer(point);
        ui_changed |= self.update_format_from_shift();
        ui_changed |= self.clear_expired_notice();
        if ui_changed {
            self.invalidate_all();
        }

        if self.phase == Phase::Locked {
            if let Some(hit) = self.toolbar_hit_at(point) {
                self.handle_toolbar_hit(hit, hwnd);
                return;
            }
            if self.toolbar_contains(point) {
                return;
            }
            if let Some(tool) = self.active_tool {
                if self
                    .selection
                    .is_some_and(|selection| selection.contains(point))
                {
                    match tool {
                        Tool::Brush => self.begin_brush(hwnd, point),
                        Tool::Mosaic => self.begin_mosaic(hwnd, point),
                    }
                }
                return;
            }
            if self.geometry_locked() {
                return;
            }
            if let (Some(original), Some(hit)) = (self.selection, self.hit_selection(point)) {
                let mode = match hit {
                    edit::Hit::Move => edit::DragMode::Move,
                    edit::Hit::Resize(handle) => edit::DragMode::Resize(handle),
                };
                self.selection_drag = Some(edit::SelectionDrag {
                    mode,
                    start: point,
                    original,
                });
                unsafe {
                    SetCapture(hwnd);
                    let _ = SetFocus(Some(hwnd));
                }
                return;
            }
            self.clear_selection();
            return;
        }

        self.pressed = true;
        self.dragging = false;
        self.down_point = point;
        self.down_window = self.hover;
        unsafe {
            SetCapture(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
    }

    pub fn on_lbutton_up(&mut self, point: Point) {
        self.on_mouse_move_at(point);
        if self.edit_gesture.is_some() {
            self.finish_edit_gesture();
            let _ = unsafe { ReleaseCapture() };
            self.invalidate_all();
            return;
        }
        if self.selection_drag.take().is_some() {
            let _ = unsafe { ReleaseCapture() };
            match self.selection {
                Some(selection)
                    if selection.width() >= edit::MIN_SIZE
                        && selection.height() >= edit::MIN_SIZE =>
                {
                    self.refresh_toolbar(selection);
                }
                _ => self.clear_selection(),
            }
            self.invalidate_all();
            return;
        }
        if !self.pressed {
            return;
        }
        self.pressed = false;
        let was_dragging = self.dragging;
        let dragged_selection = self.selection;
        // ReleaseCapture delivers WM_CAPTURECHANGED synchronously. Clear the
        // drag flag first so our own release is not mistaken for capture loss.
        self.dragging = false;
        let _ = unsafe { ReleaseCapture() };

        if self.phase == Phase::Locked {
            return;
        }

        if was_dragging {
            if let Some(selection) = dragged_selection {
                if selection.width() >= 2 && selection.height() >= 2 {
                    self.lock_selection(selection, SelectionMode::Free, None);
                } else {
                    self.clear_selection();
                }
            } else {
                self.clear_selection();
            }
            return;
        }

        if let Some(index) = self.down_window {
            if let Some(window) = self.windows.get(index).cloned() {
                self.lock_selection(
                    window.rect.clamp_to(self.virtual_rect),
                    SelectionMode::Window,
                    Some(window.title),
                );
                return;
            }
        }
        self.clear_selection();
    }

    fn lock_selection(&mut self, rect: Rect, mode: SelectionMode, title: Option<String>) {
        let rect = rect.clamp_to(self.virtual_rect);
        if rect.width() < 2 || rect.height() < 2 {
            self.clear_selection();
            return;
        }
        self.active_tool = None;
        self.edit_canvas = None;
        self.edit_gesture = None;
        self.selection = Some(rect);
        self.selection_mode = mode;
        self.selection_drag = None;
        self.locked_title = title;
        self.phase = Phase::Locked;
        self.refresh_toolbar(rect);
        self.invalidate_all();
    }

    fn clear_selection(&mut self) {
        self.active_tool = None;
        self.edit_canvas = None;
        self.edit_gesture = None;
        self.selection = None;
        self.selection_drag = None;
        self.locked_title = None;
        self.toolbar_layout = None;
        self.toolbar_hover = None;
        self.phase = Phase::Idle;
        self.hover = None;
        self.invalidate_all();
    }

    fn handle_toolbar_hit(&mut self, hit: toolbar::Hit, hwnd: HWND) {
        match hit {
            toolbar::Hit::Button(button) => self.handle_toolbar_button(button),
            toolbar::Hit::Swatch(index) => {
                self.brush_settings = BrushSettings {
                    color_index: index,
                    ..self.brush_settings
                }
                .normalized();
                self.invalidate_all();
            }
            toolbar::Hit::Slider => {
                let Some(slider) = self
                    .toolbar_layout
                    .as_ref()
                    .and_then(|layout| layout.context.as_ref())
                    .and_then(|context| context.slider)
                    .map(|slider| slider.hit)
                else {
                    return;
                };
                if let Some(point) = self.pointer {
                    self.brush_settings.width =
                        toolbar::slider_value_at(slider, self.toolbar_dpi, point);
                }
                self.edit_gesture = Some(EditGesture::Slider);
                unsafe {
                    SetCapture(hwnd);
                    let _ = SetFocus(Some(hwnd));
                }
                self.invalidate_all();
            }
            toolbar::Hit::Undo => {
                let _ = self.undo_last();
            }
            toolbar::Hit::UndoAll => self.undo_all(),
        }
    }

    fn handle_toolbar_button(&mut self, button: usize) {
        match button {
            toolbar::BUTTON_CANCEL => self.request_close(),
            toolbar::BUTTON_BRUSH => self.toggle_tool(Tool::Brush),
            toolbar::BUTTON_MOSAIC => self.toggle_tool(Tool::Mosaic),
            toolbar::BUTTON_SAVE => self.save_or_copy(false),
            toolbar::BUTTON_COPY => self.save_or_copy(true),
            toolbar::BUTTON_PIN => self.pin_selection(),
            _ => {}
        }
    }

    fn toggle_tool(&mut self, tool: Tool) {
        if self.edit_gesture.is_some() {
            return;
        }
        self.active_tool = if self.active_tool == Some(tool) {
            None
        } else {
            Some(tool)
        };
        if let Some(selection) = self.selection {
            self.refresh_toolbar(selection);
        }
        self.invalidate_all();
    }

    fn ensure_canvas(&mut self) -> bool {
        if self.edit_canvas.is_some() {
            return true;
        }
        let Some(selection) = self.selection else {
            return false;
        };
        let Some(image) = self.frame.crop_bgra(selection) else {
            return false;
        };
        let Some(canvas) = SelectionCanvas::new(selection, &image.bgra) else {
            self.notify_error("创建标注画布失败");
            return false;
        };
        self.edit_canvas = Some(canvas);
        true
    }

    fn drop_canvas_if_empty(&mut self) {
        if self
            .edit_canvas
            .as_ref()
            .is_some_and(|canvas| !canvas.is_edited() && !canvas.has_preview())
        {
            self.edit_canvas = None;
        }
    }

    fn begin_brush(&mut self, hwnd: HWND, point: Point) {
        if self.edit_gesture.is_some() || !self.ensure_canvas() {
            return;
        }
        let settings = self.brush_settings.normalized();
        let started = self
            .edit_canvas
            .as_mut()
            .is_some_and(|canvas| canvas.begin_brush(point, settings));
        if !started {
            self.drop_canvas_if_empty();
            return;
        }
        self.brush_settings = settings;
        self.edit_gesture = Some(EditGesture::Brush { last: point });
        unsafe {
            SetCapture(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        self.invalidate_all();
    }

    fn begin_mosaic(&mut self, hwnd: HWND, point: Point) {
        if self.edit_gesture.is_some() {
            return;
        }
        self.edit_gesture = Some(EditGesture::Mosaic {
            start: point,
            current: point,
        });
        unsafe {
            SetCapture(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        self.invalidate_all();
    }

    fn finish_edit_gesture(&mut self) {
        let Some(gesture) = self.edit_gesture.take() else {
            return;
        };
        match gesture {
            EditGesture::Brush { .. } => {
                if let Some(canvas) = self.edit_canvas.as_mut() {
                    let _ = canvas.finish_brush();
                }
                self.drop_canvas_if_empty();
            }
            EditGesture::Mosaic { start, current } => {
                let Some(selection) = self.selection else {
                    return;
                };
                let rect = Rect::from_points(start, current).intersection(selection);
                if rect.is_empty() {
                    return;
                }
                if self.ensure_canvas() {
                    if let Some(canvas) = self.edit_canvas.as_mut() {
                        let _ = canvas.commit_mosaic(rect);
                    }
                    self.drop_canvas_if_empty();
                }
            }
            EditGesture::Slider => {}
        }
        self.toolbar_hover = self.pointer.and_then(|point| self.toolbar_hit_at(point));
    }

    pub fn on_capture_lost(&mut self) {
        let mut changed = false;
        if let Some(gesture) = self.edit_gesture.take() {
            if matches!(gesture, EditGesture::Brush { .. }) {
                if let Some(canvas) = self.edit_canvas.as_mut() {
                    canvas.cancel_brush();
                }
                self.drop_canvas_if_empty();
            }
            changed = true;
        }
        if let Some(original) =
            rollback_selection_drag(&mut self.selection, &mut self.selection_drag)
        {
            self.refresh_toolbar(original);
            changed = true;
        }
        if cancel_pending_frame(
            &mut self.selection,
            &mut self.hover,
            &mut self.pressed,
            &mut self.dragging,
            &mut self.down_window,
            &mut self.phase,
        ) {
            changed = true;
        }
        if changed {
            self.invalidate_all();
        }
    }

    fn undo_last(&mut self) -> bool {
        if self.edit_gesture.is_some() {
            return false;
        }
        let undone = self
            .edit_canvas
            .as_mut()
            .is_some_and(SelectionCanvas::undo_last);
        if undone {
            self.drop_canvas_if_empty();
            self.toolbar_hover = self.pointer.and_then(|point| self.toolbar_hit_at(point));
            self.invalidate_all();
        }
        undone
    }

    fn undo_all(&mut self) {
        if self.edit_gesture.is_some() {
            return;
        }
        self.edit_canvas = None;
        self.active_tool = None;
        if let Some(selection) = self.selection {
            self.refresh_toolbar(selection);
        }
        self.invalidate_all();
    }

    fn final_selection_image(&self) -> Option<crate::capture::CapturedImage> {
        let selection = self.selection?;
        if let Some(canvas) = &self.edit_canvas {
            if canvas.selection() != selection {
                return None;
            }
            return Some(crate::capture::CapturedImage {
                width: canvas.width() as u32,
                height: canvas.height() as u32,
                bgra: canvas.pixels().to_vec(),
            });
        }
        self.frame.crop_bgra(selection)
    }

    fn pin_selection(&mut self) {
        let Some(selection) = self.selection else {
            return;
        };
        let rect = selection.intersection(self.frame.bounds());
        if rect.is_empty() {
            self.notify_error("截图范围为空");
            return;
        }
        let Some(image) = self.final_selection_image() else {
            self.notify_error("截图范围为空");
            return;
        };
        logging::info(&format!(
            "pin requested {}x{} at ({}, {})",
            rect.width(),
            rect.height(),
            rect.left,
            rect.top
        ));
        self.pending_pin = Some(PinRequest {
            main_hwnd: self.main_hwnd,
            image,
            rect,
            virtual_rect: self.virtual_rect,
        });
        self.request_close();
    }

    fn save_or_copy(&mut self, copy_only: bool) {
        let Some(selection) = self.selection else {
            self.request_close();
            return;
        };
        logging::info(&format!(
            "selection {}x{} at ({}, {})",
            selection.width(),
            selection.height(),
            selection.left,
            selection.top
        ));
        let Some(image) = self.final_selection_image() else {
            self.notify_error("截图范围为空");
            self.request_close();
            return;
        };
        let width = image.width;
        let height = image.height;
        let mut rgb = Vec::with_capacity(image.bgra.len() / 4 * 3);
        for pixel in image.bgra.chunks_exact(4) {
            rgb.push(pixel[2]);
            rgb.push(pixel[1]);
            rgb.push(pixel[0]);
        }

        if !copy_only {
            match naming::save_png(&self.options.save_dir, &rgb, width, height) {
                Ok(path) => logging::info(&format!("saved screenshot {}", path.display())),
                Err(err) => {
                    self.notify_error(&format!("保存截图失败：{err:#}"));
                    self.request_close();
                    return;
                }
            }
        }

        if copy_only || self.options.clipboard {
            if let Err(err) = clipboard::copy_rgb(self.main_hwnd, &rgb, width, height) {
                logging::warn(&format!("copy to clipboard failed: {err:#}"));
                self.notify_error(&format!("复制到剪贴板失败：{err:#}"));
            }
        }

        self.request_close();
    }

    fn notify_error(&self, message: &str) {
        crate::app::notify_error(self.main_hwnd, message);
    }

    pub fn request_close(&mut self) {
        if self.close_requested {
            return;
        }
        self.close_requested = true;
        let _ = unsafe {
            PostMessageW(
                Some(self.main_hwnd),
                WM_APP_OVERLAY_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }

    pub fn invalidate_all(&self) {
        for overlay in &self.overlays {
            let _ = unsafe { InvalidateRect(Some(overlay.hwnd), None, false) };
        }
    }
}

fn rollback_selection_drag(
    selection: &mut Option<Rect>,
    drag: &mut Option<edit::SelectionDrag>,
) -> Option<Rect> {
    let drag = drag.take()?;
    *selection = Some(drag.original);
    Some(drag.original)
}

fn cancel_pending_frame(
    selection: &mut Option<Rect>,
    hover: &mut Option<usize>,
    pressed: &mut bool,
    dragging: &mut bool,
    down_window: &mut Option<usize>,
    phase: &mut Phase,
) -> bool {
    if !(*pressed || *dragging) {
        return false;
    }
    *pressed = false;
    *dragging = false;
    *down_window = None;
    *selection = None;
    *hover = None;
    *phase = Phase::Idle;
    true
}

/// Waits for the compositor to remove the overlay before a follow-up capture.
pub fn flush_after_close() {
    let _ = unsafe { DwmFlush() };
    std::thread::sleep(std::time::Duration::from_millis(30));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_keys_map_to_one_pixel_steps() {
        assert_eq!(arrow_delta(VK_LEFT.0 as u32), Some((-1, 0)));
        assert_eq!(arrow_delta(VK_RIGHT.0 as u32), Some((1, 0)));
        assert_eq!(arrow_delta(VK_UP.0 as u32), Some((0, -1)));
        assert_eq!(arrow_delta(VK_DOWN.0 as u32), Some((0, 1)));
        assert_eq!(arrow_delta(VK_C.0 as u32), None);
    }

    #[test]
    fn losing_capture_restores_a_locked_selection_drag() {
        let original = Rect::new(10, 20, 210, 120);
        let mut selection = Some(Rect::new(30, 40, 230, 140));
        let mut drag = Some(edit::SelectionDrag {
            mode: edit::DragMode::Move,
            start: Point::new(10, 20),
            original,
        });
        assert_eq!(
            rollback_selection_drag(&mut selection, &mut drag),
            Some(original)
        );
        assert_eq!(selection, Some(original));
        assert!(drag.is_none());
        assert_eq!(rollback_selection_drag(&mut selection, &mut drag), None);
    }

    #[test]
    fn losing_capture_cancels_an_unconfirmed_frame_and_keeps_normal_idle_state() {
        let mut selection = Some(Rect::new(100, 100, 300, 300));
        let mut hover = Some(4);
        let mut pressed = true;
        let mut dragging = true;
        let mut down_window = Some(4);
        let mut phase = Phase::Dragging;
        assert!(cancel_pending_frame(
            &mut selection,
            &mut hover,
            &mut pressed,
            &mut dragging,
            &mut down_window,
            &mut phase,
        ));
        assert_eq!(phase, Phase::Idle);
        assert_eq!(selection, None);
        assert_eq!(hover, None);
        assert_eq!(down_window, None);
        assert!(!pressed);
        assert!(!dragging);

        let mut untouched = Some(Rect::new(1, 2, 9, 10));
        let mut hover = Some(2);
        assert!(!cancel_pending_frame(
            &mut untouched,
            &mut hover,
            &mut pressed,
            &mut dragging,
            &mut down_window,
            &mut phase,
        ));
        assert_eq!(untouched, Some(Rect::new(1, 2, 9, 10)));
        assert_eq!(hover, Some(2));
    }

    #[test]
    fn nudge_target_clamps_to_virtual_desktop() {
        let bounds = Rect::new(-100, -50, 100, 50);
        assert_eq!(
            nudge_target(Point::new(0, 0), 1, 0, bounds),
            Point::new(1, 0)
        );
        assert_eq!(
            nudge_target(Point::new(0, 0), 0, 1, bounds),
            Point::new(0, 1)
        );
        assert_eq!(
            nudge_target(Point::new(99, 49), 1, 1, bounds),
            Point::new(99, 49)
        );
        assert_eq!(
            nudge_target(Point::new(-100, -50), -1, -1, bounds),
            Point::new(-100, -50)
        );
    }

    #[test]
    fn nudge_target_can_cross_monitor_gap() {
        let bounds = Rect::new(0, 0, 4000, 1000);
        assert_eq!(
            nudge_target(Point::new(1919, 500), 1, 0, bounds),
            Point::new(1920, 500)
        );
        assert_eq!(
            nudge_target(Point::new(1920, 500), 1, 0, bounds),
            Point::new(1921, 500)
        );
    }

    #[test]
    fn cursor_mapping_covers_all_handles() {
        assert_eq!(CursorKind::from_hit(edit::Hit::Move), CursorKind::Move);
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::West)),
            CursorKind::SizeHorizontal
        );
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::East)),
            CursorKind::SizeHorizontal
        );
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::North)),
            CursorKind::SizeVertical
        );
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::South)),
            CursorKind::SizeVertical
        );
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::NorthWest)),
            CursorKind::SizeNwse
        );
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::SouthEast)),
            CursorKind::SizeNwse
        );
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::NorthEast)),
            CursorKind::SizeNesw
        );
        assert_eq!(
            CursorKind::from_hit(edit::Hit::Resize(edit::Handle::SouthWest)),
            CursorKind::SizeNesw
        );
    }
}
