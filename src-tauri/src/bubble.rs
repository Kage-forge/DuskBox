use crate::profile::ProfileId;

/// Standard Windows baseline DPI (100% scaling).
pub const BASE_DPI: u32 = 96;

/// Minimum supported DPI floor for safe scaling math.
pub const MIN_DPI: u32 = 96;

/// Upper bound on DPI to guard against corrupted OS values.
pub const MAX_DPI: u32 = 480;

/// Logical pixel width/height of the layered floating bubble window (holds the circular bubble,
/// soft drop shadow, and top-right unread badge without clipping).
pub const BUBBLE_WINDOW_LOGICAL_SIZE: i32 = 68;

/// Vertical logical pixel spacing between Primary and Secondary default right-edge bubble slots.
pub const BUBBLE_STACK_OFFSET_LOGICAL: i32 = 72;

/// Logical pixel margin between the layered bubble window edge and the snapped monitor edge.
pub const BUBBLE_SNAP_MARGIN_LOGICAL: i32 = 6;

/// Logical pixel movement threshold separating a left-click from a drag gesture.
pub const BUBBLE_DRAG_THRESHOLD_LOGICAL: i32 = 6;

/// Compact Popover Mode logical inner width.
pub const POPOVER_LOGICAL_WIDTH: i32 = 420;

/// Compact Popover Mode logical inner height.
pub const POPOVER_LOGICAL_HEIGHT: i32 = 620;

/// Logical horizontal gap between the floating bubble and its anchored compact popover.
pub const POPOVER_GAP_LOGICAL: i32 = 8;

/// Default vertical anchor ratio for Primary's first-run bubble slot (~35% down the work area).
pub const PRIMARY_DEFAULT_HEIGHT_RATIO: f64 = 0.35;

/// Physical screen-space coordinate (supports negative coordinates on multi-monitor desktops).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenPoint {
    pub x: i32,
    pub y: i32,
}

impl ScreenPoint {
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Physical screen-space width and height in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenSize {
    pub width: i32,
    pub height: i32,
}

impl ScreenSize {
    #[must_use]
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }

    #[must_use]
    pub const fn square(side: i32) -> Self {
        Self {
            width: side,
            height: side,
        }
    }
}

/// Physical monitor work-area rectangle (`left..right`, `top..bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    #[must_use]
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    #[must_use]
    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    #[must_use]
    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    #[must_use]
    pub const fn center_x(self) -> i32 {
        self.left.saturating_add(self.width() / 2)
    }

    #[must_use]
    pub const fn center_y(self) -> i32 {
        self.top.saturating_add(self.height() / 2)
    }
}

/// Clamps an OS DPI value into a safe non-zero scaling range (`96..=480`).
#[must_use]
pub const fn normalize_dpi(dpi: u32) -> u32 {
    if dpi < MIN_DPI {
        MIN_DPI
    } else if dpi > MAX_DPI {
        MAX_DPI
    } else {
        dpi
    }
}

/// Scales a logical pixel measurement into physical pixels for `dpi` (rounded to nearest integer).
#[must_use]
pub const fn scale_logical(logical: i32, dpi: u32) -> i32 {
    let clamped_dpi = normalize_dpi(dpi) as i64;
    let scaled = (logical as i64 * clamped_dpi + (BASE_DPI as i64 / 2)) / BASE_DPI as i64;
    if logical > 0 && scaled < 1 {
        1
    } else {
        scaled as i32
    }
}

/// Returns the physical square pixel dimension of the layered bubble window at `dpi`.
#[must_use]
pub const fn bubble_pixel_size(dpi: u32) -> i32 {
    scale_logical(BUBBLE_WINDOW_LOGICAL_SIZE, dpi)
}

/// Clamps a top-left `pos` of a rectangle with `size` so it stays completely inside `work_area`.
///
/// If the rectangle is larger than `work_area` along an axis, it aligns to `work_area.left`/`top`.
#[must_use]
pub fn clamp_rect_to_work_area(
    pos: ScreenPoint,
    size: ScreenSize,
    work_area: ScreenRect,
) -> ScreenPoint {
    let width = size.width.max(0);
    let height = size.height.max(0);
    let max_x = work_area.right.saturating_sub(width).max(work_area.left);
    let max_y = work_area.bottom.saturating_sub(height).max(work_area.top);

    ScreenPoint {
        x: pos.x.clamp(work_area.left, max_x),
        y: pos.y.clamp(work_area.top, max_y),
    }
}

/// Computes the default first-run physical bubble position along the right edge of `work_area`.
///
/// - `Primary`: right edge at ~35% of work-area height.
/// - `Secondary`: stacked 72 logical pixels directly below `Primary` (zero overlap).
#[must_use]
pub fn default_bubble_position(profile: ProfileId, work_area: ScreenRect, dpi: u32) -> ScreenPoint {
    let size = bubble_pixel_size(dpi);
    let margin = scale_logical(BUBBLE_SNAP_MARGIN_LOGICAL, dpi);
    let x = work_area.right.saturating_sub(size).saturating_sub(margin);

    let primary_center_y = work_area.top
        + ((work_area.height().max(0) as f64) * PRIMARY_DEFAULT_HEIGHT_RATIO).round() as i32;
    let primary_y = primary_center_y.saturating_sub(size / 2);

    let raw_y = match profile {
        ProfileId::Primary => primary_y,
        ProfileId::Secondary => {
            primary_y.saturating_add(scale_logical(BUBBLE_STACK_OFFSET_LOGICAL, dpi))
        }
    };

    clamp_rect_to_work_area(
        ScreenPoint::new(x, raw_y),
        ScreenSize::square(size),
        work_area,
    )
}

/// Snaps a bubble horizontally to the nearest left or right edge of `work_area`, clamping `y`.
#[must_use]
pub fn snap_bubble_to_edge(
    pos: ScreenPoint,
    bubble_size: i32,
    work_area: ScreenRect,
    dpi: u32,
) -> ScreenPoint {
    let size = bubble_size.max(1);
    let margin = scale_logical(BUBBLE_SNAP_MARGIN_LOGICAL, dpi);
    let bubble_center_x = i64::from(pos.x) + i64::from(size) / 2;
    let work_center_x = i64::from(work_area.left) + i64::from(work_area.width()) / 2;

    let snapped_x = if bubble_center_x < work_center_x {
        work_area.left.saturating_add(margin)
    } else {
        work_area.right.saturating_sub(size).saturating_sub(margin)
    };

    clamp_rect_to_work_area(
        ScreenPoint::new(snapped_x, pos.y),
        ScreenSize::square(size),
        work_area,
    )
}

/// Returns `true` when pointer movement from `start` to `current` meets or exceeds the
/// 6-logical-pixel click-vs-drag threshold at `dpi`.
#[must_use]
pub fn exceeds_drag_threshold(start: ScreenPoint, current: ScreenPoint, dpi: u32) -> bool {
    let threshold = i64::from(scale_logical(BUBBLE_DRAG_THRESHOLD_LOGICAL, dpi));
    let dx = i64::from(current.x) - i64::from(start.x);
    let dy = i64::from(current.y) - i64::from(start.y);
    dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
        >= threshold.saturating_mul(threshold)
}

/// Computes the physical top-left position for the compact popover anchored next to a bubble.
///
/// Automatically flips between the left and right sides of the bubble depending on available
/// horizontal space, vertically centers near the bubble, and clamps strictly inside `work_area`.
#[must_use]
pub fn compute_popover_position(
    bubble_pos: ScreenPoint,
    bubble_size: i32,
    popover_size: ScreenSize,
    work_area: ScreenRect,
    dpi: u32,
) -> ScreenPoint {
    let b_size = bubble_size.max(1);
    let gap = scale_logical(POPOVER_GAP_LOGICAL, dpi);

    let left_candidate = bubble_pos
        .x
        .saturating_sub(gap)
        .saturating_sub(popover_size.width);
    let right_candidate = bubble_pos.x.saturating_add(b_size).saturating_add(gap);

    let fits_left = left_candidate >= work_area.left;
    let fits_right = right_candidate.saturating_add(popover_size.width) <= work_area.right;

    let bubble_center_x = i64::from(bubble_pos.x) + i64::from(b_size) / 2;
    let work_center_x = i64::from(work_area.left) + i64::from(work_area.width()) / 2;
    let bubble_on_right_half = bubble_center_x >= work_center_x;

    let space_left = bubble_pos.x.saturating_sub(work_area.left);
    let space_right = work_area
        .right
        .saturating_sub(bubble_pos.x.saturating_add(b_size));

    let chosen_x = if bubble_on_right_half {
        if fits_left {
            left_candidate
        } else if fits_right {
            right_candidate
        } else if space_left >= space_right {
            left_candidate
        } else {
            right_candidate
        }
    } else if fits_right {
        right_candidate
    } else if fits_left {
        left_candidate
    } else if space_right >= space_left {
        right_candidate
    } else {
        left_candidate
    };

    let bubble_center_y = bubble_pos.y.saturating_add(b_size / 2);
    let centered_y = bubble_center_y.saturating_sub(popover_size.height / 2);

    clamp_rect_to_work_area(
        ScreenPoint::new(chosen_x, centered_y),
        popover_size,
        work_area,
    )
}

/// Formats an unread count into the bubble badge string (`1`..`99+`), or `None` when `0`.
#[must_use]
pub fn format_badge_text(unread_count: u32) -> Option<String> {
    match unread_count {
        0 => None,
        1..=99 => Some(unread_count.to_string()),
        _ => Some("99+".to_string()),
    }
}

/// Snapshot of a profile's normal desktop window bounds and maximized state captured before
/// entering Compact Popover Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NormalWindowSnapshot {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

/// Presentation mode of a profile's DuskBox window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowPresentationMode {
    #[default]
    Normal,
    CompactPopover,
}

/// Per-profile state machine safeguarding normal desktop geometry across Compact Popover Mode
/// transitions and preventing `tauri-plugin-window-state` from persisting compact coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PopoverGeometryTracker {
    mode: WindowPresentationMode,
    normal_snapshot: Option<NormalWindowSnapshot>,
    geometry_dirty: bool,
}

impl PopoverGeometryTracker {
    /// Returns the current presentation mode (`Normal` or `CompactPopover`).
    #[must_use]
    pub const fn mode(&self) -> WindowPresentationMode {
        self.mode
    }

    /// Returns `true` while the profile window is actively displayed in Compact Popover Mode.
    #[must_use]
    pub const fn is_compact_popover(&self) -> bool {
        matches!(self.mode, WindowPresentationMode::CompactPopover)
    }

    /// Returns `true` whenever the live OS window still carries compact popover bounds (or an
    /// un-restored normal snapshot), blocking `tauri-plugin-window-state` from overwriting disk.
    #[must_use]
    pub const fn blocks_window_state_save(&self) -> bool {
        self.is_compact_popover() || self.geometry_dirty
    }

    /// Returns the preserved normal desktop window snapshot, if any.
    #[must_use]
    pub const fn normal_snapshot(&self) -> Option<NormalWindowSnapshot> {
        self.normal_snapshot
    }

    /// Transitions into Compact Popover Mode.
    ///
    /// Preserves any existing `normal_snapshot` (so re-opening a popover after hiding a prior
    /// popover never overwrites the original desktop bounds with `420x620`).
    /// Returns `true` if a transition into `CompactPopover` occurred, or `false` if already active.
    pub fn begin_compact_popover(&mut self, snapshot: NormalWindowSnapshot) -> bool {
        if self.is_compact_popover() {
            return false;
        }
        if self.normal_snapshot.is_none() {
            self.normal_snapshot = Some(snapshot);
        }
        self.mode = WindowPresentationMode::CompactPopover;
        self.geometry_dirty = true;
        true
    }

    /// Exits an active compact popover to the system tray while keeping `normal_snapshot` and
    /// `geometry_dirty` intact so normal geometry stays protected until Normal mode is reopened.
    ///
    /// Returns `true` if the window was in `CompactPopover` mode.
    pub fn exit_popover_to_tray(&mut self) -> bool {
        if !self.is_compact_popover() {
            return false;
        }
        self.mode = WindowPresentationMode::Normal;
        true
    }

    /// Transitions back to Normal desktop mode (triggered via tray icon, `Show / Hide`, or
    /// single-instance relaunch), clearing the window-state save guard and returning any
    /// snapshotted normal bounds to restore.
    pub fn enter_normal_mode(&mut self) -> Option<NormalWindowSnapshot> {
        self.mode = WindowPresentationMode::Normal;
        self.geometry_dirty = false;
        self.normal_snapshot.take()
    }

    /// Resets all popover geometry tracking when a profile window is destroyed.
    pub fn reset(&mut self) {
        self.mode = WindowPresentationMode::Normal;
        self.normal_snapshot = None;
        self.geometry_dirty = false;
    }
}

/// Parses a `tauri-plugin-window-state` `.window-state.json` entry for `window_label` into a
/// [`NormalWindowSnapshot`].
///
/// Used when `--minimized` startup deferred `MAXIMIZED` restoration and the user opens Compact
/// Popover Mode before ever opening the normal desktop window.
#[must_use]
pub fn parse_window_state_snapshot(
    raw_json: &str,
    window_label: &str,
) -> Option<NormalWindowSnapshot> {
    let root: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    let entry = root.get(window_label)?.as_object()?;

    let width = u32::try_from(entry.get("width")?.as_u64()?).ok()?;
    let height = u32::try_from(entry.get("height")?.as_u64()?).ok()?;
    if width == 0 || height == 0 {
        return None;
    }

    let maximized = entry
        .get("maximized")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    let x_val = if maximized {
        entry.get("prev_x").or_else(|| entry.get("x"))
    } else {
        entry.get("x")
    }?;
    let y_val = if maximized {
        entry.get("prev_y").or_else(|| entry.get("y"))
    } else {
        entry.get("y")
    }?;

    let x = i32::try_from(x_val.as_i64()?).ok()?;
    let y = i32::try_from(y_val.as_i64()?).ok()?;

    Some(NormalWindowSnapshot {
        x,
        y,
        width,
        height,
        maximized,
    })
}

/// Renders a crisp, DPI-aware, anti-aliased circular floating bubble with soft drop shadow,
/// DuskBox speech-bubble mark, profile theme, and optional live red unread badge (`1`..`99+`)
/// into a premultiplied BGRA byte buffer ready for Win32 `UpdateLayeredWindow`.
#[must_use]
pub fn render_bubble_bgra(
    profile: ProfileId,
    unread_count: u32,
    dpi: u32,
    hovered: bool,
) -> (i32, i32, Vec<u8>) {
    let clamped_dpi = normalize_dpi(dpi);
    let size = bubble_pixel_size(clamped_dpi);
    let scale = f32::from(size as u16) / (BUBBLE_WINDOW_LOGICAL_SIZE as f32);
    let aa = (1.0 / scale).max(0.45);

    let badge_text = format_badge_text(unread_count);
    let badge_layout = badge_text.as_deref().map(BadgeLayout::for_text);

    // Bubble disc center and radius in logical 68x68 space.
    let cx = 34.0_f32;
    let cy = 35.0_f32;
    let radius = 24.5_f32;

    // Theme palette (straight sRGB 0..=1).
    let (top_col, bot_col, rim_col, glyph_col, bar_col, cutout_col) = match profile {
        ProfileId::Primary => {
            let lift = if hovered { 0.055 } else { 0.0 };
            (
                rgb_lift(0x25, 0x2E, 0x45, lift), // Slate top
                rgb_lift(0x14, 0x18, 0x26, lift), // Deep slate bottom
                rgb_lift(0x4B, 0x5B, 0x82, lift), // Crisp slate-white rim
                rgb(0xEE, 0xF1, 0xF8),            // Soft-white speech bubble
                rgb(0x16, 0x1A, 0x27),            // Dark slate bars
                rgb(0x14, 0x18, 0x26),            // Badge cutout ring
            )
        }
        ProfileId::Secondary => {
            let lift = if hovered { 0.05 } else { 0.0 };
            (
                rgb_lift(0xF5, 0x9E, 0x0B, lift), // Amber #F59E0B
                rgb_lift(0xD9, 0x77, 0x06, lift), // Deep Gold #D97706
                rgb_lift(0xFD, 0xE6, 0x8A, lift), // Warm gold rim
                rgb(0x1E, 0x13, 0x06),            // Deep espresso speech bubble (high contrast)
                rgb(0xF5, 0x9E, 0x0B),            // Amber bars
                rgb(0x1E, 0x13, 0x06), // Dark cutout ring for high contrast against red badge
            )
        }
    };

    let mut bgra = vec![0u8; (size as usize) * (size as usize) * 4];

    for py in 0..size {
        let ly = (py as f32 + 0.5) / scale;
        for px in 0..size {
            let lx = (px as f32 + 0.5) / scale;

            let mut dst = [0.0_f32; 4]; // premultiplied (r, g, b, a)

            // 1. Soft radial drop shadow beneath the circular bubble.
            let shadow_dist = hypot(lx - cx, ly - (cy + 2.6)) - (radius - 0.8);
            if shadow_dist < 7.5 {
                let t = ((shadow_dist + 2.0) / 9.5).clamp(0.0, 1.0);
                let falloff = (1.0 - t) * (1.0 - t);
                let shadow_alpha = 0.34 * falloff;
                if shadow_alpha > 0.001 {
                    dst = blend_over(dst, [0.02, 0.03, 0.06], shadow_alpha);
                }
            }

            // 2. Main circular bubble disc + subtle vertical gradient + 1.25px rim.
            let disc_d = hypot(lx - cx, ly - cy) - radius;
            let disc_cov = cov_from_sdf(disc_d, aa);
            if disc_cov > 0.0 {
                let grad_t = ((ly - (cy - radius)) / (2.0 * radius)).clamp(0.0, 1.0);
                let base = lerp_rgb(top_col, bot_col, grad_t);
                dst = blend_over(dst, base, disc_cov);

                // Subtle inner specular highlight near top rim.
                let rim_cov = cov_from_sdf(disc_d, aa) * (1.0 - cov_from_sdf(disc_d + 1.3, aa));
                if rim_cov > 0.0 {
                    dst = blend_over(dst, rim_col, rim_cov * 0.85);
                }

                // 3. DuskBox speech bubble mark inside circle (scaled to ~25x22 logical px).
                let glyph_d = sd_speech_bubble(lx - cx, ly - cy);
                let glyph_cov = cov_from_sdf(glyph_d, aa) * disc_cov;
                if glyph_cov > 0.0 {
                    dst = blend_over(dst, glyph_col, glyph_cov);

                    let bar_d = sd_speech_bars(lx - cx, ly - cy);
                    let bar_cov = cov_from_sdf(bar_d, aa) * glyph_cov;
                    if bar_cov > 0.0 {
                        dst = blend_over(dst, bar_col, bar_cov);
                    }
                }
            }

            // 4. Optional live red unread badge pill (`1`..`99+`) at top-right.
            if let Some(ref badge) = badge_layout {
                let pill_d = sd_rounded_box(
                    lx - badge.cx,
                    ly - badge.cy,
                    badge.half_w,
                    badge.half_h,
                    badge.half_h,
                );

                // Outer ring cutout for crisp visual separation against both Slate & Amber themes.
                let ring_cov = cov_from_sdf(pill_d - 1.5, aa);
                if ring_cov > 0.0 {
                    dst = blend_over(dst, cutout_col, ring_cov * 0.96);
                }

                // Vibrant red pill fill (#EF4444 -> #DC2626).
                let pill_cov = cov_from_sdf(pill_d, aa);
                if pill_cov > 0.0 {
                    let b_grad =
                        ((ly - (badge.cy - badge.half_h)) / (2.0 * badge.half_h)).clamp(0.0, 1.0);
                    let badge_rgb = lerp_rgb(rgb(0xF4, 0x3F, 0x5E), rgb(0xDC, 0x26, 0x26), b_grad);
                    dst = blend_over(dst, badge_rgb, pill_cov);

                    // Crisp geometric SDF white digits inside badge pill.
                    if let Some(ref text) = badge_text {
                        let text_d = sd_badge_text(lx, ly, badge, text);
                        let text_cov = cov_from_sdf(text_d, aa * 0.85) * pill_cov;
                        if text_cov > 0.0 {
                            dst = blend_over(dst, rgb(0xFF, 0xFF, 0xFF), text_cov);
                        }
                    }
                }
            }

            // Convert premultiplied float RGBA -> premultiplied BGRA u8 (strictly r,g,b <= a).
            let a_u8 = (dst[3].clamp(0.0, 1.0) * 255.0).round() as u8;
            let r_u8 = ((dst[0].clamp(0.0, 1.0) * 255.0).round() as u8).min(a_u8);
            let g_u8 = ((dst[1].clamp(0.0, 1.0) * 255.0).round() as u8).min(a_u8);
            let b_u8 = ((dst[2].clamp(0.0, 1.0) * 255.0).round() as u8).min(a_u8);

            let idx = ((py as usize) * (size as usize) + (px as usize)) * 4;
            bgra[idx] = b_u8;
            bgra[idx + 1] = g_u8;
            bgra[idx + 2] = r_u8;
            bgra[idx + 3] = a_u8;
        }
    }

    (size, size, bgra)
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

#[inline]
fn rgb_lift(r: u8, g: u8, b: u8, lift: f32) -> [f32; 3] {
    let base = rgb(r, g, b);
    [
        (base[0] + lift).clamp(0.0, 1.0),
        (base[1] + lift).clamp(0.0, 1.0),
        (base[2] + lift).clamp(0.0, 1.0),
    ]
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Premultiplied Porter-Duff `source-over` compositing.
#[inline]
fn blend_over(dst: [f32; 4], src_rgb: [f32; 3], src_a: f32) -> [f32; 4] {
    let a = src_a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    [
        src_rgb[0] * a + dst[0] * inv,
        src_rgb[1] * a + dst[1] * inv,
        src_rgb[2] * a + dst[2] * inv,
        a + dst[3] * inv,
    ]
}

#[inline]
fn hypot(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

#[inline]
fn cov_from_sdf(d: f32, aa: f32) -> f32 {
    let t = ((0.5 * aa - d) / aa).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - (bx - r);
    let qy = py.abs() - (by - r);
    hypot(qx.max(0.0), qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    hypot(pax - bax * h, pay - bay * h)
}

#[inline]
fn sd_triangle(px: f32, py: f32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let e0 = (p1.0 - p0.0, p1.1 - p0.1);
    let e1 = (p2.0 - p1.0, p2.1 - p1.1);
    let e2 = (p0.0 - p2.0, p0.1 - p2.1);

    let v0 = (px - p0.0, py - p0.1);
    let v1 = (px - p1.0, py - p1.1);
    let v2 = (px - p2.0, py - p2.1);

    let pq0 = (
        v0.0 - e0.0 * ((v0.0 * e0.0 + v0.1 * e0.1) / (e0.0 * e0.0 + e0.1 * e0.1)).clamp(0.0, 1.0),
        v0.1 - e0.1 * ((v0.0 * e0.0 + v0.1 * e0.1) / (e0.0 * e0.0 + e0.1 * e0.1)).clamp(0.0, 1.0),
    );
    let pq1 = (
        v1.0 - e1.0 * ((v1.0 * e1.0 + v1.1 * e1.1) / (e1.0 * e1.0 + e1.1 * e1.1)).clamp(0.0, 1.0),
        v1.1 - e1.1 * ((v1.0 * e1.0 + v1.1 * e1.1) / (e1.0 * e1.0 + e1.1 * e1.1)).clamp(0.0, 1.0),
    );
    let pq2 = (
        v2.0 - e2.0 * ((v2.0 * e2.0 + v2.1 * e2.1) / (e2.0 * e2.0 + e2.1 * e2.1)).clamp(0.0, 1.0),
        v2.1 - e2.1 * ((v2.0 * e2.0 + v2.1 * e2.1) / (e2.0 * e2.0 + e2.1 * e2.1)).clamp(0.0, 1.0),
    );

    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (
        pq0.0 * pq0.0 + pq0.1 * pq0.1,
        s * (v0.0 * e0.1 - v0.1 * e0.0),
    );
    let d1 = (
        pq1.0 * pq1.0 + pq1.1 * pq1.1,
        s * (v1.0 * e1.1 - v1.1 * e1.0),
    );
    let d2 = (
        pq2.0 * pq2.0 + pq2.1 * pq2.1,
        s * (v2.0 * e2.1 - v2.1 * e2.0),
    );

    let min_dist_sq = d0.0.min(d1.0).min(d2.0);
    let min_sign = d0.1.min(d1.1).min(d2.1);
    -min_dist_sq.sqrt() * min_sign.signum()
}

/// Signed distance to DuskBox's iconic speech bubble silhouette (centered near `(0, 0)`).
#[inline]
fn sd_speech_bubble(dx: f32, dy: f32) -> f32 {
    let body = sd_rounded_box(dx, dy + 1.4, 12.0, 8.5, 4.4);
    let tail = sd_triangle(dx, dy, (-7.2, 6.2), (-9.2, 12.2), (-1.4, 6.9));
    body.min(tail)
}

/// Signed distance to the two chat message bars inside the speech bubble.
#[inline]
fn sd_speech_bars(dx: f32, dy: f32) -> f32 {
    let top_bar = sd_rounded_box(dx + 1.4, dy + 3.8, 5.6, 1.25, 1.25);
    let bot_bar = sd_rounded_box(dx + 3.1, dy - 0.8, 3.9, 1.25, 1.25);
    top_bar.min(bot_bar)
}

#[derive(Debug, Clone, Copy)]
struct BadgeLayout {
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    glyph_w: f32,
    glyph_h: f32,
    spacing: f32,
    stroke: f32,
}

impl BadgeLayout {
    fn for_text(text: &str) -> Self {
        let len = text.len();
        let (half_w, glyph_w, spacing) = match len {
            1 => (9.2, 4.6, 0.0),
            2 => (12.2, 4.4, 2.0),
            _ => (15.2, 4.2, 1.7),
        };
        let half_h = 9.2;
        // Anchor neatly at top-right inside the 68x68 canvas with room for the 1.5px cutout ring.
        let cx = (65.5_f32 - half_w).min(53.0);
        let cy = 12.5;
        Self {
            cx,
            cy,
            half_w,
            half_h,
            glyph_w,
            glyph_h: 8.2,
            spacing,
            stroke: 0.92,
        }
    }
}

fn sd_badge_text(lx: f32, ly: f32, layout: &BadgeLayout, text: &str) -> f32 {
    let count = text.len();
    if count == 0 {
        return f32::INFINITY;
    }
    let total_w = (count as f32) * layout.glyph_w + ((count - 1) as f32) * layout.spacing;
    let start_x = layout.cx - total_w * 0.5;
    let top_y = layout.cy - layout.glyph_h * 0.5;

    let mut min_d = f32::INFINITY;
    for (idx, ch) in text.bytes().enumerate() {
        let gx = start_x + (idx as f32) * (layout.glyph_w + layout.spacing);
        // Normalize point to [0..1] x [0..1] inside this character cell.
        let nx = (lx - gx) / layout.glyph_w;
        let ny = (ly - top_y) / layout.glyph_h;
        if (-0.6..=1.6).contains(&nx) && (-0.6..=1.6).contains(&ny) {
            let d_norm = sd_glyph(ch, nx, ny);
            // Convert normalized distance back to logical pixels using average cell scale.
            let cell_scale = (layout.glyph_w + layout.glyph_h) * 0.5;
            let d = d_norm * cell_scale - layout.stroke;
            if d < min_d {
                min_d = d;
            }
        }
    }
    min_d
}

/// Crisp geometric stroke SDFs for ASCII digits `0`..`9` and `+` in normalized `[0..1] x [0..1]` box.
fn sd_glyph(ch: u8, x: f32, y: f32) -> f32 {
    let mut d = f32::INFINITY;
    let seg = |d: &mut f32, ax: f32, ay: f32, bx: f32, by: f32| {
        *d = d.min(sd_segment(x, y, ax, ay, bx, by));
    };

    match ch {
        b'0' => {
            // Smooth rounded stadium loop.
            let rx = (x - 0.5).abs() - 0.22;
            let ry = (y - 0.5).abs() - 0.30;
            let box_d = hypot(rx.max(0.0), ry.max(0.0)) + rx.max(ry).min(0.0) - 0.20;
            d = box_d.abs();
        }
        b'1' => {
            seg(&mut d, 0.55, 0.08, 0.55, 0.92);
            seg(&mut d, 0.28, 0.26, 0.55, 0.08);
            seg(&mut d, 0.26, 0.92, 0.82, 0.92);
        }
        b'2' => {
            seg(&mut d, 0.14, 0.24, 0.32, 0.08);
            seg(&mut d, 0.32, 0.08, 0.72, 0.08);
            seg(&mut d, 0.72, 0.08, 0.88, 0.24);
            seg(&mut d, 0.88, 0.24, 0.86, 0.40);
            seg(&mut d, 0.86, 0.40, 0.14, 0.92);
            seg(&mut d, 0.14, 0.92, 0.88, 0.92);
        }
        b'3' => {
            seg(&mut d, 0.16, 0.16, 0.36, 0.08);
            seg(&mut d, 0.36, 0.08, 0.74, 0.08);
            seg(&mut d, 0.74, 0.08, 0.86, 0.24);
            seg(&mut d, 0.86, 0.24, 0.74, 0.46);
            seg(&mut d, 0.40, 0.48, 0.74, 0.48);
            seg(&mut d, 0.74, 0.48, 0.88, 0.68);
            seg(&mut d, 0.88, 0.68, 0.72, 0.92);
            seg(&mut d, 0.72, 0.92, 0.32, 0.92);
            seg(&mut d, 0.32, 0.92, 0.14, 0.82);
        }
        b'4' => {
            seg(&mut d, 0.72, 0.92, 0.72, 0.08);
            seg(&mut d, 0.72, 0.08, 0.12, 0.64);
            seg(&mut d, 0.12, 0.64, 0.92, 0.64);
        }
        b'5' => {
            seg(&mut d, 0.84, 0.08, 0.20, 0.08);
            seg(&mut d, 0.20, 0.08, 0.16, 0.46);
            seg(&mut d, 0.16, 0.46, 0.68, 0.44);
            seg(&mut d, 0.68, 0.44, 0.88, 0.62);
            seg(&mut d, 0.88, 0.62, 0.84, 0.80);
            seg(&mut d, 0.84, 0.80, 0.64, 0.92);
            seg(&mut d, 0.64, 0.92, 0.26, 0.92);
            seg(&mut d, 0.26, 0.92, 0.14, 0.82);
        }
        b'6' => {
            seg(&mut d, 0.78, 0.10, 0.42, 0.08);
            seg(&mut d, 0.42, 0.08, 0.16, 0.32);
            seg(&mut d, 0.16, 0.32, 0.14, 0.74);
            seg(&mut d, 0.14, 0.74, 0.34, 0.92);
            seg(&mut d, 0.34, 0.92, 0.72, 0.92);
            seg(&mut d, 0.72, 0.92, 0.88, 0.74);
            seg(&mut d, 0.88, 0.74, 0.86, 0.56);
            seg(&mut d, 0.86, 0.56, 0.68, 0.44);
            seg(&mut d, 0.68, 0.44, 0.28, 0.44);
            seg(&mut d, 0.28, 0.44, 0.14, 0.58);
        }
        b'7' => {
            seg(&mut d, 0.12, 0.08, 0.88, 0.08);
            seg(&mut d, 0.88, 0.08, 0.38, 0.92);
        }
        b'8' => {
            // Upper & lower loops.
            let top_d = (hypot((x - 0.5) * 1.15, (y - 0.28) * 1.4) - 0.28).abs() / 1.3;
            let bot_d = (hypot((x - 0.5) * 1.05, (y - 0.70) * 1.3) - 0.31).abs() / 1.2;
            d = top_d.min(bot_d);
        }
        b'9' => {
            seg(&mut d, 0.22, 0.90, 0.58, 0.92);
            seg(&mut d, 0.58, 0.92, 0.84, 0.68);
            seg(&mut d, 0.84, 0.68, 0.86, 0.26);
            seg(&mut d, 0.86, 0.26, 0.66, 0.08);
            seg(&mut d, 0.66, 0.08, 0.28, 0.08);
            seg(&mut d, 0.28, 0.08, 0.12, 0.26);
            seg(&mut d, 0.12, 0.26, 0.14, 0.44);
            seg(&mut d, 0.14, 0.44, 0.32, 0.56);
            seg(&mut d, 0.32, 0.56, 0.72, 0.56);
            seg(&mut d, 0.72, 0.56, 0.86, 0.42);
        }
        b'+' => {
            seg(&mut d, 0.50, 0.26, 0.50, 0.74);
            seg(&mut d, 0.14, 0.50, 0.86, 0.50);
        }
        _ => {}
    }

    d
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR_1080P: ScreenRect = ScreenRect::new(0, 0, 1920, 1040);

    #[test]
    fn dpi_scaling_handles_100_125_150_and_invalid_values() {
        assert_eq!(normalize_dpi(0), 96);
        assert_eq!(normalize_dpi(72), 96);
        assert_eq!(normalize_dpi(96), 96);
        assert_eq!(normalize_dpi(120), 120);
        assert_eq!(normalize_dpi(144), 144);
        assert_eq!(normalize_dpi(999), 480);

        assert_eq!(bubble_pixel_size(96), 68);
        assert_eq!(bubble_pixel_size(120), 85);
        assert_eq!(bubble_pixel_size(144), 102);

        assert_eq!(scale_logical(BUBBLE_DRAG_THRESHOLD_LOGICAL, 96), 6);
        assert_eq!(scale_logical(BUBBLE_DRAG_THRESHOLD_LOGICAL, 120), 8);
        assert_eq!(scale_logical(BUBBLE_DRAG_THRESHOLD_LOGICAL, 144), 9);

        assert_eq!(scale_logical(POPOVER_LOGICAL_WIDTH, 96), 420);
        assert_eq!(scale_logical(POPOVER_LOGICAL_HEIGHT, 96), 620);
        assert_eq!(scale_logical(POPOVER_LOGICAL_WIDTH, 144), 630);
        assert_eq!(scale_logical(POPOVER_LOGICAL_HEIGHT, 144), 930);
    }

    #[test]
    fn default_first_run_slots_stack_secondary_72_logical_px_below_primary_without_overlap() {
        for dpi in [96, 120, 144] {
            let p1 = default_bubble_position(ProfileId::Primary, MONITOR_1080P, dpi);
            let p2 = default_bubble_position(ProfileId::Secondary, MONITOR_1080P, dpi);
            let size = bubble_pixel_size(dpi);
            let stack_offset = scale_logical(BUBBLE_STACK_OFFSET_LOGICAL, dpi);
            let margin = scale_logical(BUBBLE_SNAP_MARGIN_LOGICAL, dpi);

            assert_eq!(p1.x, MONITOR_1080P.right - size - margin);
            assert_eq!(p2.x, p1.x);
            assert_eq!(p2.y - p1.y, stack_offset);
            assert!(
                p1.y + size <= p2.y,
                "Primary and Secondary default bubbles must not overlap at {dpi} DPI"
            );

            // Primary should sit near ~35% of work area height.
            let expected_center = (MONITOR_1080P.height() as f64 * 0.35).round() as i32;
            let actual_center = p1.y + size / 2;
            assert!((actual_center - expected_center).abs() <= 2);
        }
    }

    #[test]
    fn work_area_clamping_keeps_bubbles_and_popovers_on_screen_including_negative_monitors() {
        let left_monitor = ScreenRect::new(-1920, 0, 0, 1040);
        let size = ScreenSize::square(68);

        assert_eq!(
            clamp_rect_to_work_area(ScreenPoint::new(-2500, -100), size, left_monitor),
            ScreenPoint::new(-1920, 0)
        );
        assert_eq!(
            clamp_rect_to_work_area(ScreenPoint::new(500, 2000), size, left_monitor),
            ScreenPoint::new(-68, 1040 - 68)
        );
        assert_eq!(
            clamp_rect_to_work_area(ScreenPoint::new(-500, 300), size, left_monitor),
            ScreenPoint::new(-500, 300)
        );

        // Oversized rect relative to tiny monitor aligns cleanly to work_area.left/top.
        let tiny = ScreenRect::new(100, 50, 300, 250);
        assert_eq!(
            clamp_rect_to_work_area(ScreenPoint::new(0, 0), ScreenSize::new(420, 620), tiny),
            ScreenPoint::new(100, 50)
        );
    }

    #[test]
    fn snap_to_edge_snaps_horizontally_to_nearest_edge_and_clamps_vertical() {
        let size = bubble_pixel_size(96);
        let margin = scale_logical(BUBBLE_SNAP_MARGIN_LOGICAL, 96);

        // Left half -> snaps to left edge.
        let left_snap = snap_bubble_to_edge(ScreenPoint::new(400, 300), size, MONITOR_1080P, 96);
        assert_eq!(left_snap, ScreenPoint::new(margin, 300));

        // Right half -> snaps to right edge.
        let right_snap = snap_bubble_to_edge(ScreenPoint::new(1300, 300), size, MONITOR_1080P, 96);
        assert_eq!(
            right_snap,
            ScreenPoint::new(MONITOR_1080P.right - size - margin, 300)
        );

        // Negative-coordinate secondary monitor works identically.
        let left_mon = ScreenRect::new(-1920, 0, 0, 1040);
        let neg_left = snap_bubble_to_edge(ScreenPoint::new(-1600, -50), size, left_mon, 96);
        assert_eq!(neg_left, ScreenPoint::new(-1920 + margin, 0));
        let neg_right = snap_bubble_to_edge(ScreenPoint::new(-300, 2000), size, left_mon, 96);
        assert_eq!(neg_right, ScreenPoint::new(-size - margin, 1040 - size));
    }

    #[test]
    fn drag_threshold_enforces_exact_6_logical_pixel_click_vs_drag_boundary() {
        let origin = ScreenPoint::new(500, 500);

        // 96 DPI: threshold = 6 px.
        assert!(!exceeds_drag_threshold(
            origin,
            ScreenPoint::new(500, 500),
            96
        ));
        assert!(!exceeds_drag_threshold(
            origin,
            ScreenPoint::new(505, 500),
            96
        ));
        assert!(!exceeds_drag_threshold(
            origin,
            ScreenPoint::new(504, 504),
            96
        )); // sqrt(32) < 6
        assert!(exceeds_drag_threshold(
            origin,
            ScreenPoint::new(506, 500),
            96
        ));
        assert!(exceeds_drag_threshold(
            origin,
            ScreenPoint::new(494, 500),
            96
        ));
        assert!(exceeds_drag_threshold(
            origin,
            ScreenPoint::new(500, 506),
            96
        ));
        assert!(exceeds_drag_threshold(
            origin,
            ScreenPoint::new(505, 504),
            96
        )); // sqrt(41) >= 6

        // 144 DPI (150%): threshold = 9 px.
        assert!(!exceeds_drag_threshold(
            origin,
            ScreenPoint::new(508, 500),
            144
        ));
        assert!(exceeds_drag_threshold(
            origin,
            ScreenPoint::new(509, 500),
            144
        ));
    }

    #[test]
    fn popover_anchor_auto_flips_left_or_right_and_clamps_inside_work_area() {
        let bubble_size = bubble_pixel_size(96);
        let gap = scale_logical(POPOVER_GAP_LOGICAL, 96);
        let popover_size = ScreenSize::new(436, 659);

        // Bubble docked on right edge -> popover anchors to the LEFT of the bubble.
        let right_bubble = ScreenPoint::new(1920 - bubble_size - 6, 350);
        let left_anchored =
            compute_popover_position(right_bubble, bubble_size, popover_size, MONITOR_1080P, 96);
        assert_eq!(left_anchored.x, right_bubble.x - gap - popover_size.width);
        assert!(left_anchored.x >= MONITOR_1080P.left);
        assert!(left_anchored.y >= MONITOR_1080P.top);
        assert!(left_anchored.y + popover_size.height <= MONITOR_1080P.bottom);

        // Bubble docked on left edge -> popover flips to the RIGHT of the bubble.
        let left_bubble = ScreenPoint::new(6, 350);
        let right_anchored =
            compute_popover_position(left_bubble, bubble_size, popover_size, MONITOR_1080P, 96);
        assert_eq!(right_anchored.x, left_bubble.x + bubble_size + gap);
        assert!(right_anchored.x + popover_size.width <= MONITOR_1080P.right);

        // Bubble near top edge -> popover clamps top to work_area.top.
        let top_bubble = ScreenPoint::new(1920 - bubble_size - 6, 5);
        let top_clamped =
            compute_popover_position(top_bubble, bubble_size, popover_size, MONITOR_1080P, 96);
        assert_eq!(top_clamped.y, MONITOR_1080P.top);

        // Bubble near bottom edge -> popover clamps bottom to work_area.bottom.
        let bot_bubble = ScreenPoint::new(1920 - bubble_size - 6, 1040 - bubble_size);
        let bot_clamped =
            compute_popover_position(bot_bubble, bubble_size, popover_size, MONITOR_1080P, 96);
        assert_eq!(bot_clamped.y, MONITOR_1080P.bottom - popover_size.height);

        // Bubble on a narrow monitor where left side of right-half doesn't fit -> flips to right if fits.
        let narrow = ScreenRect::new(0, 0, 900, 800);
        let mid_right = ScreenPoint::new(400, 300); // center 434 < 450 (left half), right fits (400+68+8+436=912 > 900!)
        let flipped_left =
            compute_popover_position(mid_right, bubble_size, popover_size, narrow, 96);
        assert!(flipped_left.x >= narrow.left);
        assert!(flipped_left.x + popover_size.width <= narrow.right);
    }

    #[test]
    fn badge_text_formats_1_to_99_plus_and_hides_zero() {
        assert_eq!(format_badge_text(0), None);
        assert_eq!(format_badge_text(1), Some("1".to_string()));
        assert_eq!(format_badge_text(9), Some("9".to_string()));
        assert_eq!(format_badge_text(42), Some("42".to_string()));
        assert_eq!(format_badge_text(99), Some("99".to_string()));
        assert_eq!(format_badge_text(100), Some("99+".to_string()));
        assert_eq!(format_badge_text(9999), Some("99+".to_string()));
    }

    #[test]
    fn popover_geometry_tracker_protects_normal_snapshot_across_all_transitions() {
        let mut tracker = PopoverGeometryTracker::default();
        assert_eq!(tracker.mode(), WindowPresentationMode::Normal);
        assert!(!tracker.is_compact_popover());
        assert!(!tracker.blocks_window_state_save());
        assert_eq!(tracker.normal_snapshot(), None);

        let desktop_normal = NormalWindowSnapshot {
            x: 180,
            y: 90,
            width: 1200,
            height: 820,
            maximized: true,
        };
        let bogus_popover_bounds = NormalWindowSnapshot {
            x: 1400,
            y: 220,
            width: 420,
            height: 620,
            maximized: false,
        };

        // 1. Enter Compact Popover Mode -> snapshots normal bounds and blocks window-state save.
        assert!(tracker.begin_compact_popover(desktop_normal));
        assert!(tracker.is_compact_popover());
        assert!(tracker.blocks_window_state_save());
        assert_eq!(tracker.normal_snapshot(), Some(desktop_normal));

        // Re-entering while already in Compact Popover is a no-op and never clobbers snapshot.
        assert!(!tracker.begin_compact_popover(bogus_popover_bounds));
        assert_eq!(tracker.normal_snapshot(), Some(desktop_normal));

        // 2. Hide popover to tray (e.g., second bubble click / Close / Minimize):
        //    leaves CompactPopover mode, but keeps geometry_dirty + original normal_snapshot intact!
        assert!(tracker.exit_popover_to_tray());
        assert!(!tracker.is_compact_popover());
        assert!(
            tracker.blocks_window_state_save(),
            "hidden compact bounds must remain blocked from overwriting .window-state.json"
        );
        assert_eq!(tracker.normal_snapshot(), Some(desktop_normal));

        // 3. Re-open popover from bubble -> MUST preserve original desktop_normal, NOT 420x620!
        assert!(tracker.begin_compact_popover(bogus_popover_bounds));
        assert!(tracker.is_compact_popover());
        assert_eq!(tracker.normal_snapshot(), Some(desktop_normal));

        // 4. Open from Tray / Show-Hide / Single-Instance -> exits popover, returns original normal
        //    snapshot, and unblocks window-state saves.
        let restored = tracker.enter_normal_mode();
        assert_eq!(restored, Some(desktop_normal));
        assert!(!tracker.is_compact_popover());
        assert!(!tracker.blocks_window_state_save());
        assert_eq!(tracker.normal_snapshot(), None);

        // 5. Reset clears everything cleanly (e.g. disabling Secondary).
        assert!(tracker.begin_compact_popover(desktop_normal));
        tracker.reset();
        assert!(!tracker.is_compact_popover());
        assert!(!tracker.blocks_window_state_save());
        assert_eq!(tracker.normal_snapshot(), None);
    }

    #[test]
    fn window_state_json_snapshot_parser_extracts_normal_and_maximized_bounds() {
        let json = r#"{
            "main": {
                "width": 1280,
                "height": 840,
                "x": -8,
                "y": -8,
                "prev_x": 140,
                "prev_y": 95,
                "maximized": true,
                "visible": true,
                "decorated": true,
                "fullscreen": false
            },
            "secondary": {
                "width": 1100,
                "height": 760,
                "x": 260,
                "y": 110,
                "prev_x": 0,
                "prev_y": 0,
                "maximized": false,
                "visible": true,
                "decorated": true,
                "fullscreen": false
            }
        }"#;

        // Maximized window uses prev_x / prev_y so Restore Down lands on the real normal bounds.
        assert_eq!(
            parse_window_state_snapshot(json, "main"),
            Some(NormalWindowSnapshot {
                x: 140,
                y: 95,
                width: 1280,
                height: 840,
                maximized: true,
            })
        );
        // Non-maximized window uses x / y directly.
        assert_eq!(
            parse_window_state_snapshot(json, "secondary"),
            Some(NormalWindowSnapshot {
                x: 260,
                y: 110,
                width: 1100,
                height: 760,
                maximized: false,
            })
        );
        assert_eq!(parse_window_state_snapshot(json, "missing"), None);
        assert_eq!(parse_window_state_snapshot("not-json", "main"), None);
    }

    #[test]
    fn bubble_renderer_produces_valid_premultiplied_bgra_at_multiple_dpis_and_themes() {
        for dpi in [96, 120, 144] {
            let expected_size = bubble_pixel_size(dpi);
            let (w_p, h_p, primary_idle) = render_bubble_bgra(ProfileId::Primary, 0, dpi, false);
            let (w_p_u, h_p_u, primary_unread) =
                render_bubble_bgra(ProfileId::Primary, 125, dpi, false);
            let (w_s, h_s, secondary_idle) = render_bubble_bgra(ProfileId::Secondary, 0, dpi, true);

            assert_eq!((w_p, h_p), (expected_size, expected_size));
            assert_eq!((w_p_u, h_p_u), (expected_size, expected_size));
            assert_eq!((w_s, h_s), (expected_size, expected_size));
            assert_eq!(
                primary_idle.len(),
                (expected_size * expected_size * 4) as usize
            );

            // Top-left corner must be completely transparent so circular window has zero square box.
            assert_eq!(primary_idle[3], 0);
            assert_eq!(secondary_idle[3], 0);

            // Center pixel must be opaque.
            let center_idx =
                (((expected_size / 2) * expected_size + (expected_size / 2)) * 4) as usize;
            assert_eq!(primary_idle[center_idx + 3], 255);
            assert_eq!(secondary_idle[center_idx + 3], 255);

            // Premultiplied alpha invariant for UpdateLayeredWindow: B, G, R <= A for every pixel.
            for buf in [&primary_idle, &primary_unread, &secondary_idle] {
                for px in buf.as_chunks::<4>().0 {
                    assert!(px[0] <= px[3], "B ({}) must be <= A ({})", px[0], px[3]);
                    assert!(px[1] <= px[3], "G ({}) must be <= A ({})", px[1], px[3]);
                    assert!(px[2] <= px[3], "R ({}) must be <= A ({})", px[2], px[3]);
                }
            }

            // Primary and Secondary renders must be visually distinct, and unread badge must visibly alter buffer.
            assert_ne!(primary_idle, secondary_idle);
            assert_ne!(primary_idle, primary_unread);
        }
    }

    #[test]
    fn popover_anchor_handles_negative_multimonitor_and_high_dpi_with_edge_snap_flip() {
        let monitors = [
            ScreenRect::new(-2560, 0, 0, 1400),
            ScreenRect::new(1920, -200, 3840, 840),
        ];

        for work_area in monitors {
            for dpi in [120, 144] {
                let bubble_size = bubble_pixel_size(dpi);
                let gap = scale_logical(POPOVER_GAP_LOGICAL, dpi);
                let popover_size = ScreenSize::new(
                    scale_logical(POPOVER_LOGICAL_WIDTH, dpi),
                    scale_logical(POPOVER_LOGICAL_HEIGHT, dpi),
                );

                // Drag released on right half -> snaps to right edge, popover anchors LEFT of bubble.
                let right_drop = ScreenPoint::new(work_area.center_x() + 120, work_area.center_y());
                let snapped_right = snap_bubble_to_edge(right_drop, bubble_size, work_area, dpi);
                let left_popover = compute_popover_position(
                    snapped_right,
                    bubble_size,
                    popover_size,
                    work_area,
                    dpi,
                );
                assert_eq!(left_popover.x, snapped_right.x - gap - popover_size.width);
                assert!(left_popover.x >= work_area.left);
                assert!(left_popover.x + popover_size.width <= work_area.right);
                assert!(left_popover.y >= work_area.top);
                assert!(left_popover.y + popover_size.height <= work_area.bottom);

                // Drag released on left half -> snaps to left edge, popover auto-flips RIGHT of bubble.
                let left_drop = ScreenPoint::new(work_area.center_x() - 200, work_area.center_y());
                let snapped_left = snap_bubble_to_edge(left_drop, bubble_size, work_area, dpi);
                let right_popover = compute_popover_position(
                    snapped_left,
                    bubble_size,
                    popover_size,
                    work_area,
                    dpi,
                );
                assert_eq!(right_popover.x, snapped_left.x + bubble_size + gap);
                assert!(right_popover.x >= work_area.left);
                assert!(right_popover.x + popover_size.width <= work_area.right);
                assert!(right_popover.y >= work_area.top);
                assert!(right_popover.y + popover_size.height <= work_area.bottom);
            }
        }
    }

    #[test]
    fn display_disconnect_clamping_recovers_offscreen_bubble_and_popover_onto_primary_monitor() {
        for dpi in [96, 144] {
            let bubble_size = bubble_pixel_size(dpi);
            let popover_size = ScreenSize::new(
                scale_logical(POPOVER_LOGICAL_WIDTH, dpi),
                scale_logical(POPOVER_LOGICAL_HEIGHT, dpi),
            );

            // Simulate bubbles left stranded on disconnected left, right, or lower monitors.
            for stranded in [
                ScreenPoint::new(-1850, 320),
                ScreenPoint::new(2400, 900),
                ScreenPoint::new(500, -600),
                ScreenPoint::new(500, 1600),
            ] {
                let recovered = clamp_rect_to_work_area(
                    stranded,
                    ScreenSize::square(bubble_size),
                    MONITOR_1080P,
                );
                assert!(recovered.x >= MONITOR_1080P.left);
                assert!(recovered.x + bubble_size <= MONITOR_1080P.right);
                assert!(recovered.y >= MONITOR_1080P.top);
                assert!(recovered.y + bubble_size <= MONITOR_1080P.bottom);

                let popover = compute_popover_position(
                    recovered,
                    bubble_size,
                    popover_size,
                    MONITOR_1080P,
                    dpi,
                );
                assert!(popover.x >= MONITOR_1080P.left);
                assert!(popover.x + popover_size.width <= MONITOR_1080P.right);
                assert!(popover.y >= MONITOR_1080P.top);
                assert!(popover.y + popover_size.height <= MONITOR_1080P.bottom);
            }
        }
    }

    #[test]
    fn drag_threshold_handles_125_dpi_negative_coordinates_and_diagonals() {
        // 120 DPI (125%): 6 logical px rounds to 8 physical px.
        let origin = ScreenPoint::new(-1500, -200);
        assert!(!exceeds_drag_threshold(
            origin,
            ScreenPoint::new(-1493, -200),
            120
        ));
        assert!(exceeds_drag_threshold(
            origin,
            ScreenPoint::new(-1492, -200),
            120
        ));
        assert!(!exceeds_drag_threshold(
            origin,
            ScreenPoint::new(-1495, -194),
            120
        )); // 5^2 + 6^2 = 61 < 64
        assert!(exceeds_drag_threshold(
            origin,
            ScreenPoint::new(-1494, -194),
            120
        )); // 6^2 + 6^2 = 72 >= 64
    }

    #[test]
    fn window_state_snapshot_parser_handles_missing_prev_coords_and_rejects_zero_dimensions() {
        let maximized_without_prev = r#"{
            "main": {
                "width": 1280,
                "height": 840,
                "x": -1800,
                "y": 40,
                "maximized": true
            }
        }"#;
        assert_eq!(
            parse_window_state_snapshot(maximized_without_prev, "main"),
            Some(NormalWindowSnapshot {
                x: -1800,
                y: 40,
                width: 1280,
                height: 840,
                maximized: true,
            })
        );

        for invalid in [
            r#"{"main": {"width": 0, "height": 800, "x": 100, "y": 100}}"#,
            r#"{"main": {"width": 1200, "height": 0, "x": 100, "y": 100}}"#,
            r#"{"main": {"width": -10, "height": 800, "x": 100, "y": 100}}"#,
        ] {
            assert_eq!(
                parse_window_state_snapshot(invalid, "main"),
                None,
                "zero or negative window-state dimensions must fail closed: {invalid}"
            );
        }
    }

    #[test]
    fn bubble_renderer_renders_all_digits_and_hover_states_without_alpha_overflow() {
        for count in [10, 23, 45, 67, 89, 100] {
            let (w, h, normal) = render_bubble_bgra(ProfileId::Primary, count, 96, false);
            let (wh, hh, hovered) = render_bubble_bgra(ProfileId::Primary, count, 96, true);
            assert_eq!((w, h), (68, 68));
            assert_eq!((wh, hh), (68, 68));
            assert_ne!(normal, hovered, "hover state must visibly lift bubble disc");

            for buf in [&normal, &hovered] {
                for px in buf.as_chunks::<4>().0 {
                    assert!(px[0] <= px[3]);
                    assert!(px[1] <= px[3]);
                    assert!(px[2] <= px[3]);
                }
            }
        }
    }
}
