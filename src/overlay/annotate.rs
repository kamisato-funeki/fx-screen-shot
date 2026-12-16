use crate::geometry::{Point, Rect};

pub const PALETTE_RGB: [[u8; 3]; 9] = [
    [255, 59, 48],
    [255, 149, 0],
    [255, 214, 10],
    [52, 199, 89],
    [50, 173, 230],
    [10, 132, 255],
    [175, 82, 222],
    [255, 255, 255],
    [0, 0, 0],
];

pub const DEFAULT_COLOR_INDEX: usize = 0;
pub const MIN_BRUSH_WIDTH: i32 = 1;
pub const MAX_BRUSH_WIDTH: i32 = 40;
pub const DEFAULT_BRUSH_WIDTH: i32 = 6;
pub const MOSAIC_BLOCK_SIZE: i32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Brush,
    Mosaic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrushSettings {
    pub color_index: usize,
    pub width: i32,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self {
            color_index: DEFAULT_COLOR_INDEX,
            width: DEFAULT_BRUSH_WIDTH,
        }
    }
}

impl BrushSettings {
    pub fn normalized(self) -> Self {
        Self {
            color_index: self.color_index.min(PALETTE_RGB.len() - 1),
            width: self.width.clamp(MIN_BRUSH_WIDTH, MAX_BRUSH_WIDTH),
        }
    }

    pub fn rgb(self) -> [u8; 3] {
        PALETTE_RGB[self.normalized().color_index]
    }
}

#[derive(Debug)]
struct HistoryEntry {
    /// Local half-open rectangle covered by `before`.
    rect: Rect,
    before: Vec<u8>,
}

#[derive(Debug)]
struct BrushPreview {
    pixels: Vec<u8>,
    /// Maximum coverage (0–255) reached at each canvas pixel by this gesture.
    /// Keeping cumulative coverage prevents overlapping round caps and densely
    /// sampled segments from blending an antialiased edge more than once.
    coverage: Vec<u8>,
    settings: BrushSettings,
}

/// A committed, selection-local BGRA image plus undo history.
///
/// The source frame is never modified. During a brush gesture `preview`
/// contains the provisional image shown by the overlay; it is committed as a
/// single history step only when the gesture ends normally.
#[derive(Debug)]
pub struct SelectionCanvas {
    selection: Rect,
    width: usize,
    height: usize,
    pixels: Vec<u8>,
    preview: Option<BrushPreview>,
    history: Vec<HistoryEntry>,
}

impl SelectionCanvas {
    /// `source` is the original crop of `selection`, top-down BGRA.
    pub fn new(selection: Rect, source: &[u8]) -> Option<Self> {
        let width = usize::try_from(selection.width()).ok()?;
        let height = usize::try_from(selection.height()).ok()?;
        if width == 0 || height == 0 || selection.is_empty() {
            return None;
        }
        let expected = width.checked_mul(height)?.checked_mul(4)?;
        if source.len() != expected {
            return None;
        }
        Some(Self {
            selection,
            width,
            height,
            pixels: source.to_vec(),
            preview: None,
            history: Vec::new(),
        })
    }

    pub fn selection(&self) -> Rect {
        self.selection
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Committed pixels, without a brush gesture that is still in progress.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Pixels that should be painted in the overlay, including live preview.
    pub fn display_pixels(&self) -> &[u8] {
        self.preview
            .as_ref()
            .map(|preview| preview.pixels.as_slice())
            .unwrap_or(&self.pixels)
    }

    pub fn has_preview(&self) -> bool {
        self.preview.is_some()
    }

    #[cfg(test)]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    pub fn is_edited(&self) -> bool {
        !self.history.is_empty()
    }

    /// Starts a freehand gesture. The first point must be inside the selection.
    pub fn begin_brush(&mut self, at: Point, settings: BrushSettings) -> bool {
        if self.preview.is_some() || !self.selection.contains(at) {
            return false;
        }
        let settings = settings.normalized();
        let mut preview = BrushPreview {
            pixels: self.pixels.clone(),
            coverage: vec![0; self.width * self.height],
            settings,
        };
        paint_brush_preview(
            &mut preview,
            &self.pixels,
            self.width,
            self.height,
            self.selection,
            &[at],
        );
        self.preview = Some(preview);
        true
    }

    /// Adds one continuous segment to the provisional brush image.
    pub fn extend_brush(&mut self, from: Point, to: Point, _settings: BrushSettings) -> bool {
        let Some(preview) = self.preview.as_mut() else {
            return false;
        };
        paint_brush_preview(
            preview,
            &self.pixels,
            self.width,
            self.height,
            self.selection,
            &[from, to],
        );
        true
    }

    /// Commits the provisional brush image as one history step.
    pub fn finish_brush(&mut self) -> bool {
        let Some(preview) = self.preview.take() else {
            return false;
        };
        let Some(diff) = diff_bounds(&self.pixels, &preview.pixels, self.width, self.height) else {
            return false;
        };
        let before = crop_pixels(&self.pixels, self.width, diff);
        for row in 0..diff.height() as usize {
            let dst = (diff.top as usize + row) * self.width * 4 + diff.left as usize * 4;
            let src = (diff.top as usize + row) * self.width * 4 + diff.left as usize * 4;
            let len = diff.width() as usize * 4;
            self.pixels[dst..dst + len].copy_from_slice(&preview.pixels[src..src + len]);
        }
        self.history.push(HistoryEntry { rect: diff, before });
        true
    }

    /// Drops a provisional brush gesture without changing committed pixels.
    pub fn cancel_brush(&mut self) {
        self.preview = None;
    }

    /// Applies the 16-pixel block mosaic to a global rectangle clipped to the
    /// selection. Existing annotations are part of the sampled pixels.
    pub fn commit_mosaic(&mut self, rect: Rect) -> bool {
        if self.preview.is_some() {
            return false;
        }
        let rect = rect.normalized().intersection(self.selection);
        if rect.is_empty() {
            return false;
        }
        let local = Rect::new(
            rect.left - self.selection.left,
            rect.top - self.selection.top,
            rect.right - self.selection.left,
            rect.bottom - self.selection.top,
        );
        let w = local.width() as usize;
        let h = local.height() as usize;
        let mut patch = vec![0u8; w * h * 4];
        for block_y in (0..h).step_by(MOSAIC_BLOCK_SIZE as usize) {
            let block_h = (h - block_y).min(MOSAIC_BLOCK_SIZE as usize);
            for block_x in (0..w).step_by(MOSAIC_BLOCK_SIZE as usize) {
                let block_w = (w - block_x).min(MOSAIC_BLOCK_SIZE as usize);
                let mut sums = [0u64; 3];
                for row in 0..block_h {
                    let src_y = local.top as usize + block_y + row;
                    let src_x = local.left as usize + block_x;
                    let src = (src_y * self.width + src_x) * 4;
                    for x in 0..block_w {
                        let pixel = &self.pixels[src + x * 4..src + x * 4 + 4];
                        sums[0] += pixel[0] as u64;
                        sums[1] += pixel[1] as u64;
                        sums[2] += pixel[2] as u64;
                    }
                }
                let count = (block_w * block_h) as u64;
                let color = [
                    ((sums[0] + count / 2) / count) as u8,
                    ((sums[1] + count / 2) / count) as u8,
                    ((sums[2] + count / 2) / count) as u8,
                    255,
                ];
                for row in 0..block_h {
                    let dst_y = block_y + row;
                    for x in 0..block_w {
                        let index = (dst_y * w + block_x + x) * 4;
                        patch[index..index + 4].copy_from_slice(&color);
                    }
                }
            }
        }
        self.commit_patch(local, &patch)
    }

    /// Undoes one completed brush stroke or mosaic rectangle.
    pub fn undo_last(&mut self) -> bool {
        if self.preview.is_some() {
            return false;
        }
        let Some(entry) = self.history.pop() else {
            return false;
        };
        write_rect(&mut self.pixels, self.width, entry.rect, &entry.before);
        true
    }

    fn commit_patch(&mut self, local: Rect, patch: &[u8]) -> bool {
        let w = local.width() as usize;
        let h = local.height() as usize;
        if local.is_empty()
            || patch.len() != w.checked_mul(h).and_then(|v| v.checked_mul(4)).unwrap_or(0)
        {
            return false;
        }
        if local.left < 0
            || local.top < 0
            || local.right > self.width as i32
            || local.bottom > self.height as i32
        {
            return false;
        }
        let mut diff: Option<Rect> = None;
        for row in 0..h {
            let y = local.top as usize + row;
            for x in 0..w {
                let dst = (y * self.width + local.left as usize + x) * 4;
                let src = (row * w + x) * 4;
                if self.pixels[dst..dst + 4] != patch[src..src + 4] {
                    let px = local.left + x as i32;
                    let py = local.top + row as i32;
                    diff = Some(match diff {
                        Some(r) => Rect::new(
                            r.left.min(px),
                            r.top.min(py),
                            r.right.max(px + 1),
                            r.bottom.max(py + 1),
                        ),
                        None => Rect::new(px, py, px + 1, py + 1),
                    });
                }
            }
        }
        let Some(diff) = diff else {
            return false;
        };
        let before = crop_pixels(&self.pixels, self.width, diff);
        for row in 0..diff.height() as usize {
            let y = diff.top as usize + row;
            let dst = (y * self.width + diff.left as usize) * 4;
            let src_y = y - local.top as usize;
            let src = (src_y * w + (diff.left - local.left) as usize) * 4;
            let len = diff.width() as usize * 4;
            self.pixels[dst..dst + len].copy_from_slice(&patch[src..src + len]);
        }
        self.history.push(HistoryEntry { rect: diff, before });
        true
    }
}

fn paint_brush_preview(
    preview: &mut BrushPreview,
    base: &[u8],
    canvas_width: usize,
    canvas_height: usize,
    selection: Rect,
    points: &[Point],
) {
    let settings = preview.settings;
    let Some((rect, mask)) = brush_mask(canvas_width, canvas_height, selection, points, settings)
    else {
        return;
    };
    let color = settings.rgb();
    let w = rect.width() as usize;
    for row in 0..rect.height() as usize {
        for x in 0..w {
            let alpha = mask[row * w + x];
            if alpha == 0 {
                continue;
            }
            let coverage_index = (rect.top as usize + row) * canvas_width + rect.left as usize + x;
            if alpha <= preview.coverage[coverage_index] {
                continue;
            }
            preview.coverage[coverage_index] = alpha;
            let index = coverage_index * 4;
            let source = &base[index..index + 4];
            let pixel = &mut preview.pixels[index..index + 4];
            pixel[0] = blend(source[0], color[2], alpha);
            pixel[1] = blend(source[1], color[1], alpha);
            pixel[2] = blend(source[2], color[0], alpha);
            pixel[3] = 255;
        }
    }
}

fn blend(old: u8, new: u8, alpha: u8) -> u8 {
    let a = alpha as u32;
    ((old as u32 * (255 - a) + new as u32 * a + 127) / 255) as u8
}

/// Rasterizes round-capped segments into an alpha mask local to the returned
/// clipped canvas rectangle.
fn brush_mask(
    canvas_width: usize,
    canvas_height: usize,
    selection: Rect,
    points: &[Point],
    settings: BrushSettings,
) -> Option<(Rect, Vec<u8>)> {
    if points.is_empty() {
        return None;
    }
    let radius = settings.width as f64 / 2.0;
    let extent = radius + 0.5;
    let local: Vec<(f64, f64)> = points
        .iter()
        .map(|p| {
            (
                (p.x as i64 - selection.left as i64) as f64 + 0.5,
                (p.y as i64 - selection.top as i64) as f64 + 0.5,
            )
        })
        .collect();
    let (mut min_x, mut max_x, mut min_y, mut max_y) = local.iter().fold(
        (
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ),
        |acc, &(x, y)| (acc.0.min(x), acc.1.max(x), acc.2.min(y), acc.3.max(y)),
    );
    min_x = (min_x - extent).floor().clamp(0.0, canvas_width as f64);
    max_x = (max_x + extent).ceil().clamp(0.0, canvas_width as f64);
    min_y = (min_y - extent).floor().clamp(0.0, canvas_height as f64);
    max_y = (max_y + extent).ceil().clamp(0.0, canvas_height as f64);
    let left = min_x as i32;
    let top = min_y as i32;
    let right = max_x as i32;
    let bottom = max_y as i32;
    if left >= right || top >= bottom {
        return None;
    }
    let rect = Rect::new(left, top, right, bottom);
    let w = rect.width() as usize;
    let h = rect.height() as usize;
    let mut mask = vec![0u8; w * h];

    let segment_count = if local.len() == 1 { 1 } else { local.len() - 1 };
    for segment in 0..segment_count {
        let (a, b) = if local.len() == 1 {
            (local[0], local[0])
        } else {
            (local[segment], local[segment + 1])
        };
        let sx0 = (a.0.min(b.0) - extent).floor().max(rect.left as f64) as i32;
        let sx1 = (a.0.max(b.0) + extent).ceil().min(rect.right as f64) as i32;
        let sy0 = (a.1.min(b.1) - extent).floor().max(rect.top as f64) as i32;
        let sy1 = (a.1.max(b.1) + extent).ceil().min(rect.bottom as f64) as i32;
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let px = x as f64 + 0.5;
                let py = y as f64 + 0.5;
                let distance = distance_to_segment(px, py, a, b);
                let coverage = (extent - distance).clamp(0.0, 1.0);
                let alpha = (coverage * 255.0).round() as u8;
                let index = (y - rect.top) as usize * w + (x - rect.left) as usize;
                mask[index] = mask[index].max(alpha);
            }
        }
    }
    if mask.iter().all(|&alpha| alpha == 0) {
        return None;
    }
    Some((rect, mask))
}

fn distance_to_segment(px: f64, py: f64, a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let length_sq = dx * dx + dy * dy;
    let t = if length_sq == 0.0 {
        0.0
    } else {
        (((px - a.0) * dx + (py - a.1) * dy) / length_sq).clamp(0.0, 1.0)
    };
    let nx = a.0 + dx * t;
    let ny = a.1 + dy * t;
    ((px - nx).powi(2) + (py - ny).powi(2)).sqrt()
}

fn diff_bounds(a: &[u8], b: &[u8], width: usize, height: usize) -> Option<Rect> {
    let mut result: Option<Rect> = None;
    for y in 0..height {
        for x in 0..width {
            let index = (y * width + x) * 4;
            if a[index..index + 4] != b[index..index + 4] {
                result = Some(match result {
                    Some(r) => Rect::new(
                        r.left.min(x as i32),
                        r.top.min(y as i32),
                        r.right.max(x as i32 + 1),
                        r.bottom.max(y as i32 + 1),
                    ),
                    None => Rect::new(x as i32, y as i32, x as i32 + 1, y as i32 + 1),
                });
            }
        }
    }
    result
}

fn crop_pixels(pixels: &[u8], width: usize, rect: Rect) -> Vec<u8> {
    let row_len = rect.width() as usize * 4;
    let mut result = Vec::with_capacity(row_len * rect.height() as usize);
    for y in rect.top as usize..rect.bottom as usize {
        let start = (y * width + rect.left as usize) * 4;
        result.extend_from_slice(&pixels[start..start + row_len]);
    }
    result
}

fn write_rect(pixels: &mut [u8], width: usize, rect: Rect, data: &[u8]) {
    let row_len = rect.width() as usize * 4;
    for row in 0..rect.height() as usize {
        let dst = ((rect.top as usize + row) * width + rect.left as usize) * 4;
        let src = row * row_len;
        pixels[dst..dst + row_len].copy_from_slice(&data[src..src + row_len]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: i32, height: i32, bgr: [u8; 3]) -> Vec<u8> {
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            out.extend_from_slice(&[bgr[0], bgr[1], bgr[2], 255]);
        }
        out
    }

    fn pixel(canvas: &SelectionCanvas, x: i32, y: i32) -> [u8; 4] {
        let index = ((y * canvas.width() as i32 + x) * 4) as usize;
        let p = &canvas.pixels()[index..index + 4];
        [p[0], p[1], p[2], p[3]]
    }

    fn bgr(rgb: [u8; 3]) -> [u8; 4] {
        [rgb[2], rgb[1], rgb[0], 255]
    }

    fn white_canvas() -> SelectionCanvas {
        SelectionCanvas::new(Rect::new(0, 0, 80, 60), &solid(80, 60, [255, 255, 255])).unwrap()
    }

    #[test]
    fn defaults_and_bounds_are_fixed_to_the_agreed_values() {
        let settings = BrushSettings::default();
        assert_eq!(settings.color_index, 0);
        assert_eq!(settings.width, 6);
        assert_eq!(PALETTE_RGB.len(), 9);
        assert_eq!(settings.normalized().width, 6);
        assert_eq!(
            BrushSettings {
                color_index: 99,
                width: 0
            }
            .normalized(),
            BrushSettings {
                color_index: 8,
                width: 1
            }
        );
        assert_eq!(
            BrushSettings {
                color_index: 99,
                width: 99
            }
            .normalized()
            .width,
            40
        );
    }

    #[test]
    fn all_nine_palette_choices_map_to_distinct_fixed_colors() {
        let mut seen = Vec::new();
        for color_index in 0..PALETTE_RGB.len() {
            let rgb = BrushSettings {
                color_index,
                width: 6,
            }
            .rgb();
            assert!(!seen.contains(&rgb));
            seen.push(rgb);
        }
        assert_eq!(seen.len(), 9);
        assert_eq!(seen[0], [255, 59, 48]);
        assert_eq!(seen[8], [0, 0, 0]);
    }

    #[test]
    fn single_click_is_one_round_dot_and_one_undo_step() {
        let mut canvas = white_canvas();
        let before = canvas.pixels().to_vec();
        assert!(canvas.begin_brush(Point::new(20, 20), BrushSettings::default()));
        assert_eq!(canvas.history_len(), 0);
        assert!(canvas.has_preview());
        assert_ne!(canvas.display_pixels(), canvas.pixels());
        assert!(canvas.finish_brush());
        assert_eq!(canvas.history_len(), 1);
        assert_eq!(pixel(&canvas, 20, 20), bgr(PALETTE_RGB[0]));
        assert!(canvas.undo_last());
        assert_eq!(canvas.pixels(), before.as_slice());
        assert!(!canvas.undo_last());
    }

    #[test]
    fn brush_preview_is_discarded_on_cancel_and_committed_once_on_finish() {
        let mut canvas = white_canvas();
        let before = canvas.pixels().to_vec();
        let settings = BrushSettings {
            color_index: 5,
            width: 40,
        };
        assert!(canvas.begin_brush(Point::new(5, 30), settings));
        assert!(canvas.extend_brush(Point::new(5, 30), Point::new(70, 30), settings));
        assert!(canvas.has_preview());
        assert_eq!(canvas.pixels(), before.as_slice());
        canvas.cancel_brush();
        assert!(!canvas.has_preview());
        assert_eq!(canvas.pixels(), before.as_slice());
        assert_eq!(canvas.history_len(), 0);

        assert!(canvas.begin_brush(Point::new(5, 30), settings));
        assert!(canvas.extend_brush(Point::new(5, 30), Point::new(70, 30), settings));
        assert!(!canvas.commit_mosaic(Rect::new(0, 0, 10, 10)));
        assert!(!canvas.undo_last());
        assert!(canvas.finish_brush());
        assert_eq!(canvas.history_len(), 1);
        assert_eq!(pixel(&canvas, 35, 30), bgr(PALETTE_RGB[5]));
        assert_eq!(pixel(&canvas, 35, 0)[..3], [255, 255, 255]);
        assert!(canvas.undo_last());
        assert_eq!(canvas.pixels(), before.as_slice());
    }

    #[test]
    fn overlapping_segments_and_mouse_up_do_not_blend_the_edge_twice() {
        let mut canvas = white_canvas();
        let settings = BrushSettings::default();
        let point = Point::new(20, 20);
        assert!(canvas.begin_brush(point, settings));
        let after_click = canvas.display_pixels().to_vec();
        // A real click ends with the button-up path repeating the same point.
        for _ in 0..4 {
            assert!(canvas.extend_brush(point, point, settings));
            assert_eq!(canvas.display_pixels(), after_click.as_slice());
        }
        assert!(canvas.finish_brush());
        assert_eq!(canvas.history_len(), 1);
        assert_eq!(canvas.pixels(), after_click.as_slice());
    }

    #[test]
    fn brush_only_changes_pixels_inside_the_selection_and_clips_edges() {
        let selection = Rect::new(-100, 30, -60, 50);
        let mut canvas = SelectionCanvas::new(selection, &solid(40, 20, [255, 255, 255])).unwrap();
        assert!(!canvas.begin_brush(Point::new(-101, 31), BrushSettings::default()));
        assert!(canvas.begin_brush(Point::new(-100, 30), BrushSettings::default()));
        assert!(canvas.extend_brush(
            Point::new(-100, 30),
            Point::new(-60, 50),
            BrushSettings::default()
        ));
        assert!(canvas.finish_brush());
        assert_eq!(pixel(&canvas, 0, 0), bgr(PALETTE_RGB[0]));
        assert_eq!(pixel(&canvas, 39, 19), bgr(PALETTE_RGB[0]));
        assert_eq!(canvas.width(), 40);
        assert_eq!(canvas.height(), 20);

        let mut one =
            SelectionCanvas::new(Rect::new(0, 0, 1, 1), &solid(1, 1, [255, 255, 255])).unwrap();
        assert!(one.begin_brush(
            Point::new(0, 0),
            BrushSettings {
                color_index: 8,
                width: 1
            }
        ));
        assert!(one.finish_brush());
        assert_eq!(pixel(&one, 0, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn empty_brush_and_mosaic_operations_do_not_add_history() {
        let mut canvas = white_canvas();
        assert!(canvas.begin_brush(
            Point::new(10, 10),
            BrushSettings {
                color_index: 7,
                width: 6
            }
        ));
        assert!(!canvas.finish_brush());
        assert_eq!(canvas.history_len(), 0);
        assert!(!canvas.commit_mosaic(Rect::new(90, 70, 100, 80)));
        assert!(!canvas.commit_mosaic(Rect::new(10, 10, 11, 11)));
        assert_eq!(canvas.history_len(), 0);
    }

    #[test]
    fn mosaic_uses_16_pixel_mean_blocks_including_partial_edge_blocks() {
        let selection = Rect::new(100, 200, 140, 220);
        let mut source = Vec::new();
        for y in 0..20 {
            for x in 0..40 {
                source.extend_from_slice(&[
                    (x * 5) as u8,
                    (y * 11) as u8,
                    ((x + y) * 3) as u8,
                    255,
                ]);
            }
        }
        let original = source.clone();
        let mut canvas = SelectionCanvas::new(selection, &source).unwrap();
        let area = Rect::new(103, 202, 123, 220); // 20 x 18: 16 + partial 4, 16 + partial 2
        assert!(canvas.commit_mosaic(area));
        assert_eq!(canvas.history_len(), 1);

        let block_color = |sx: i32, sy: i32, bw: i32, bh: i32| -> [u8; 4] {
            let mut sums = [0u32; 3];
            for y in sy..sy + bh {
                for x in sx..sx + bw {
                    let i = ((y * 40 + x) * 4) as usize;
                    for c in 0..3 {
                        sums[c] += original[i + c] as u32;
                    }
                }
            }
            let n = (bw * bh) as u32;
            [
                ((sums[0] + n / 2) / n) as u8,
                ((sums[1] + n / 2) / n) as u8,
                ((sums[2] + n / 2) / n) as u8,
                255,
            ]
        };
        assert_eq!(pixel(&canvas, 3, 2), block_color(3, 2, 16, 16));
        assert_eq!(pixel(&canvas, 18, 2), block_color(3, 2, 16, 16));
        assert_eq!(pixel(&canvas, 19, 3), block_color(19, 2, 4, 16));
        // Partial right/bottom block (global x 119..123, y 218..220).
        assert_eq!(pixel(&canvas, 22, 18), block_color(19, 18, 4, 2));
        // Outside the dragged rectangle remains untouched.
        let outside = ((2 * 40 + 2) * 4) as usize;
        assert_eq!(
            canvas.pixels()[outside..outside + 4],
            original[outside..outside + 4]
        );
        assert_eq!(pixel(&canvas, 22, 0), {
            let i = 22 * 4;
            [
                original[i],
                original[i + 1],
                original[i + 2],
                original[i + 3],
            ]
        });
        assert!(canvas.undo_last());
        assert_eq!(canvas.pixels(), original.as_slice());
    }

    #[test]
    fn brush_and_mosaic_share_one_chronological_history() {
        let selection = Rect::new(0, 0, 60, 40);
        let original = solid(60, 40, [240, 240, 240]);
        let mut canvas = SelectionCanvas::new(selection, &original).unwrap();
        let red = BrushSettings::default();
        assert!(canvas.begin_brush(Point::new(10, 10), red));
        assert!(canvas.finish_brush());
        let after_red = canvas.pixels().to_vec();

        assert!(canvas.commit_mosaic(Rect::new(0, 0, 32, 20)));
        let after_mosaic = canvas.pixels().to_vec();
        assert_ne!(after_red, after_mosaic);
        assert!(canvas.begin_brush(
            Point::new(12, 10),
            BrushSettings {
                color_index: 5,
                width: 20
            }
        ));
        assert!(canvas.finish_brush());
        assert_eq!(canvas.history_len(), 3);
        assert_ne!(after_mosaic, canvas.pixels());

        assert!(canvas.undo_last());
        assert_eq!(canvas.pixels(), after_mosaic.as_slice());
        assert!(canvas.undo_last());
        assert_eq!(canvas.pixels(), after_red.as_slice());
        assert!(canvas.undo_last());
        assert_eq!(canvas.pixels(), original.as_slice());
        assert!(!canvas.undo_last());
    }

    #[test]
    fn changing_settings_is_not_a_history_step_and_new_edit_after_undo_has_no_redo() {
        let mut canvas = white_canvas();
        let first = BrushSettings::default();
        assert!(canvas.begin_brush(Point::new(10, 10), first));
        assert!(canvas.finish_brush());
        let after_first = canvas.pixels().to_vec();
        let second = BrushSettings {
            color_index: 3,
            width: 12,
        };
        assert!(canvas.begin_brush(Point::new(30, 10), second));
        assert!(canvas.finish_brush());
        assert_eq!(canvas.history_len(), 2);
        assert!(canvas.undo_last());
        assert_eq!(canvas.pixels(), after_first.as_slice());
        assert_eq!(canvas.history_len(), 1);
        assert!(canvas.commit_mosaic(Rect::new(0, 0, 16, 16)));
        assert_eq!(canvas.history_len(), 2);
        assert!(canvas.undo_last());
        assert_eq!(canvas.history_len(), 1);
        assert!(canvas.undo_last());
        assert_eq!(canvas.history_len(), 0);
        assert!(!canvas.undo_last());
    }
}
