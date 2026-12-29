use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{IsTerminal, Write as _};
use std::num::NonZeroU16;
use std::time::Duration;

use fontdue::{Font, FontSettings, Metrics};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::ImageEncoder;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::{Position, Rect, Size};
use ratatui::style::Color;
use ratatui::Frame;
use ratatui_image::{
    picker::{cap_parser::QueryStdioOptions, Picker, ProtocolType},
    protocol::Protocol,
    FontSize, Image, Resize,
};
use tiny_skia::{Paint, Path, PathBuilder, Pixmap, Point, Stroke, StrokeDash, Transform};

use crate::projection::{ChangeKind, EdgeKind};
use crate::ui::theme::{self, Theme};

use super::scene::{CardRole, ImpactCard, ImpactRoute, ImpactScene};

/// Embedded Noto Mono Regular (SIL Open Font License 1.1, 107 KB) for deterministic,
/// zero-system-font-dependency glyph rasterization across macOS and Linux.
const EMBEDDED_MONO_TTF: &[u8] = include_bytes!("fonts/NotoMono-Regular.ttf");

const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
const DIRECT_KITTY_IMAGE_ID: u32 = 1;
const DIRECT_KITTY_DELETE_SEQ: &str = "\x1b_Ga=d,d=i,i=1,q=2\x1b\\";
const MAX_FULL_CACHE: usize = 16;

struct BaseLayer {
    key: u64,
    pane_size: Size,
    pixmap: Pixmap,
}

enum RenderedFrame {
    DirectKitty(String),
    RatatuiImage(Protocol),
}

pub(crate) struct FontAtlas {
    font: Font,
    glyphs: HashMap<(char, u16), (Metrics, Vec<u8>)>,
}

impl FontAtlas {
    pub(crate) fn new() -> Result<Self, String> {
        let font = Font::from_bytes(EMBEDDED_MONO_TTF, FontSettings::default())
            .map_err(|e| format!("embedded font load failed: {e}"))?;
        Ok(Self {
            font,
            glyphs: HashMap::with_capacity(256),
        })
    }

    fn rasterize(&mut self, ch: char, px: f32) -> (&Metrics, &[u8]) {
        let key_px = (px * 10.0).round().clamp(40.0, 640.0) as u16;
        let font = &self.font;
        let entry = self
            .glyphs
            .entry((ch, key_px))
            .or_insert_with(|| font.rasterize(ch, f32::from(key_px) / 10.0));
        (&entry.0, entry.1.as_slice())
    }

    fn measure_width(&mut self, text: &str, px: f32) -> f32 {
        let mut w = 0.0_f32;
        for ch in text.chars() {
            let (m, _) = self.rasterize(ch, px);
            w += m.advance_width;
        }
        w
    }
}

pub(crate) enum GraphicsProbe {
    Unprobed,
    Available(Box<GraphicsCanvas>),
    Unavailable,
}

impl GraphicsProbe {
    /// Probes terminal graphics once, intended to run after entering alternate screen and before
    /// the event loop reads any user input so stdio queries never race with keystrokes or
    /// synchronized-update brackets.
    pub(crate) fn probe_once(&mut self) {
        if matches!(self, Self::Unprobed) {
            *self = match GraphicsCanvas::probe() {
                Some(canvas) => Self::Available(Box::new(canvas)),
                None => Self::Unavailable,
            };
        }
    }

    pub(crate) fn canvas_mut(&mut self) -> Option<&mut GraphicsCanvas> {
        match self {
            Self::Available(canvas) => Some(canvas),
            Self::Unprobed | Self::Unavailable => None,
        }
    }

    pub(crate) fn clear_direct_kitty_if_visible(&mut self) {
        if let Self::Available(canvas) = self {
            canvas.clear_direct_kitty_if_visible();
        }
    }
}

pub(crate) struct GraphicsCanvas {
    picker: Picker,
    protocol_type: ProtocolType,
    atlas: FontAtlas,
    base: Option<BaseLayer>,
    full_cache: VecDeque<(u64, Size, RenderedFrame)>,
    kitty_visible: bool,
}

impl Drop for GraphicsCanvas {
    fn drop(&mut self) {
        self.clear_direct_kitty_if_visible();
    }
}

impl GraphicsCanvas {
    /// Probes terminal graphics support via `ratatui-image` (`Kitty`, `iTerm2`, `Sixel`) with a
    /// short timeout, rejecting `Halfblocks` and non-TTY stdio.
    pub(crate) fn probe() -> Option<Self> {
        if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
            return None;
        }
        let options = QueryStdioOptions {
            timeout: PROBE_TIMEOUT,
            ..QueryStdioOptions::default()
        };
        let picker = Picker::from_query_stdio_with_options(options).ok()?;
        let protocol_type = picker.protocol_type();
        if protocol_type == ProtocolType::Halfblocks {
            return None;
        }
        let atlas = FontAtlas::new().ok()?;
        Some(Self {
            picker,
            protocol_type,
            atlas,
            base: None,
            full_cache: VecDeque::with_capacity(MAX_FULL_CACHE),
            kitty_visible: false,
        })
    }

    pub(crate) fn clear_direct_kitty_if_visible(&mut self) {
        if !self.kitty_visible {
            return;
        }
        self.kitty_visible = false;
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        let _ = handle.write_all(DIRECT_KITTY_DELETE_SEQ.as_bytes());
        let _ = handle.flush();
    }

    fn encode_frame(&mut self, bitmap: Pixmap, size: Size) -> Result<RenderedFrame, String> {
        if self.protocol_type == ProtocolType::Kitty {
            return encode_direct_kitty_png(&bitmap, size).map(RenderedFrame::DirectKitty);
        }
        let (w, h) = (bitmap.width(), bitmap.height());
        let image = image::RgbaImage::from_raw(w, h, bitmap.take()).ok_or("Invalid RGBA buffer")?;
        let protocol = self
            .picker
            .new_protocol(image.into(), size, Resize::Fit(None))
            .map_err(|e| e.to_string())?;
        Ok(RenderedFrame::RatatuiImage(protocol))
    }

    pub(crate) fn draw_scene(
        &mut self,
        frame: &mut Frame,
        pane: Rect,
        scene: &ImpactScene,
        viewport: Position,
        focus_idx: usize,
        model_generation: u64,
    ) -> Result<(), String> {
        if pane.is_empty() || scene.cards.is_empty() {
            return Ok(());
        }
        let t = theme::get();
        let offset = scene.card_offset(pane.as_size());
        let base_key = scene.base_hash(viewport, theme_fingerprint(t), model_generation);
        let focus_key = focus_idx as u64;

        self.ensure_base(pane, viewport, offset, base_key, t, |surface| {
            paint_static_scene(surface, scene, t);
        })?;

        let combined_key = base_key.rotate_left(17) ^ focus_key.wrapping_mul(0x9E37_79B9_7F4A_7C15);

        self.draw_full_with_focus(frame, pane, viewport, offset, combined_key, |s| {
            paint_focus_layer(s, scene, focus_idx, t);
        })
    }

    fn ensure_base(
        &mut self,
        pane: Rect,
        viewport: Position,
        offset: Position,
        base_key: u64,
        t: &Theme,
        paint_base: impl FnOnce(&mut PixelSurface<'_>),
    ) -> Result<(), String> {
        if self
            .base
            .as_ref()
            .is_some_and(|b| b.key == base_key && b.pane_size == pane.as_size())
        {
            return Ok(());
        }
        let cell = self.picker.font_size();
        let width = u32::from(pane.width) * u32::from(cell.width);
        let height = u32::from(pane.height) * u32::from(cell.height);
        if width == 0 || height == 0 {
            return Ok(());
        }
        if width.saturating_mul(height) > 16_777_216 {
            return Err("Graphics viewport exceeds 16 megapixels".to_owned());
        }
        let mut bitmap = Pixmap::new(width, height).ok_or("Invalid pixel dimensions")?;
        let (r, g, b) = color_rgb(t.canvas_color(), t);
        bitmap.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
        let mut surface = PixelSurface::new(cell, bitmap, &mut self.atlas, offset, viewport, 0, t);
        paint_base(&mut surface);
        self.base = Some(BaseLayer {
            key: base_key,
            pane_size: pane.as_size(),
            pixmap: surface.bitmap,
        });
        self.full_cache.clear();
        Ok(())
    }

    fn draw_full_with_focus(
        &mut self,
        frame: &mut Frame,
        pane: Rect,
        viewport: Position,
        offset: Position,
        combined_key: u64,
        paint_focus: impl FnOnce(&mut PixelSurface<'_>),
    ) -> Result<(), String> {
        let pane_size = pane.as_size();
        if let Some(pos) = self
            .full_cache
            .iter()
            .position(|(k, s, _)| *k == combined_key && *s == pane_size)
        {
            if let Some(entry) = self.full_cache.remove(pos) {
                self.full_cache.push_back(entry);
            }
            if let Some((_, _, rendered)) = self.full_cache.back() {
                self.kitty_visible = render_cached_frame(frame, pane, rendered);
                return Ok(());
            }
        }
        let Some(base_pixmap) = self.base.as_ref().map(|b| b.pixmap.clone()) else {
            return Ok(());
        };
        let bitmap = {
            let mut surface = PixelSurface::new(
                self.picker.font_size(),
                base_pixmap,
                &mut self.atlas,
                offset,
                viewport,
                0,
                theme::get(),
            );
            paint_focus(&mut surface);
            surface.bitmap
        };
        let rendered = self.encode_frame(bitmap, pane_size)?;
        if self.full_cache.len() >= MAX_FULL_CACHE {
            self.full_cache.pop_front();
        }
        self.full_cache
            .push_back((combined_key, pane_size, rendered));
        if let Some((_, _, rendered)) = self.full_cache.back() {
            self.kitty_visible = render_cached_frame(frame, pane, rendered);
        }
        Ok(())
    }
}

fn render_cached_frame(frame: &mut Frame, pane: Rect, rendered: &RenderedFrame) -> bool {
    match rendered {
        RenderedFrame::DirectKitty(seq) => {
            render_direct_kitty(seq, pane, frame.buffer_mut());
            true
        }
        RenderedFrame::RatatuiImage(protocol) => {
            frame.render_widget(Image::new(protocol), pane);
            false
        }
    }
}

/// Encodes a premultiplied-opaque RGBA pixmap as a direct Kitty graphics PNG sequence
/// (`a=T,f=100,q=2`) with no `U=1` Unicode placeholders so every Kitty-capable terminal renders
/// it immediately.
fn encode_direct_kitty_png(bitmap: &Pixmap, size: Size) -> Result<String, String> {
    const RAW_CHUNK: usize = 3072; // 4096 base64 chars per Kitty chunk
    let mut png = Vec::with_capacity((bitmap.width() * bitmap.height() / 8) as usize);
    let encoder = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(
            bitmap.data(),
            bitmap.width(),
            bitmap.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| format!("PNG encode failed: {e}"))?;

    let chunks: Vec<&[u8]> = png.chunks(RAW_CHUNK).collect();
    let chunk_count = chunks.len().max(1);
    let mut out = String::with_capacity(
        DIRECT_KITTY_DELETE_SEQ.len() + (png.len() * 4 / 3) + chunk_count * 48,
    );
    out.push_str(DIRECT_KITTY_DELETE_SEQ);

    for (idx, chunk) in chunks.iter().enumerate() {
        let more = u8::from(idx + 1 < chunks.len());
        if idx == 0 {
            let _ = write!(
                out,
                "\x1b_Ga=T,f=100,q=2,i={DIRECT_KITTY_IMAGE_ID},p=1,c={},r={},C=1,m={more};",
                size.width, size.height
            );
        } else {
            let _ = write!(out, "\x1b_Gm={more};");
        }
        append_base64(chunk, &mut out);
        out.push_str("\x1b\\");
    }
    Ok(out)
}

fn render_direct_kitty(seq: &str, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    if let Some(cell) = buf.cell_mut((area.x, area.y)) {
        cell.set_symbol(seq)
            .set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
    }
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if x == area.x && y == area.y {
                continue;
            }
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_diff_option(CellDiffOption::Skip);
            }
        }
    }
}

fn append_base64(bytes: &[u8], out: &mut String) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let (chunks, remainder) = bytes.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }
    match remainder {
        [b0] => {
            let n = u32::from(*b0) << 16;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push_str("==");
        }
        [b0, b1] => {
            let n = (u32::from(*b0) << 16) | (u32::from(*b1) << 8);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
}

pub(crate) struct PixelSurface<'a> {
    pub(crate) cell: FontSize,
    pub(crate) bitmap: Pixmap,
    pub(crate) atlas: &'a mut FontAtlas,
    pub(crate) origin: Point,
    pub(crate) theme: &'a Theme,
}

pub(crate) fn paint_static_scene(surface: &mut PixelSurface<'_>, scene: &ImpactScene, t: &Theme) {
    for route in &scene.routes {
        surface.draw_route(route, false, t);
    }
    for card in &scene.cards {
        surface.draw_card(card, false, false, t);
    }
}

pub(crate) fn paint_focus_layer(
    surface: &mut PixelSurface<'_>,
    scene: &ImpactScene,
    focus_idx: usize,
    t: &Theme,
) {
    let Some(focused) = scene.cards.get(focus_idx) else {
        return;
    };
    for route in &scene.routes {
        if route.from_id == focused.symbol_id || route.to_id == focused.symbol_id {
            surface.draw_route(route, true, t);
        }
    }
    for (idx, card) in scene.cards.iter().enumerate() {
        let active = idx == focus_idx;
        let endpoint = scene.is_endpoint_of(focus_idx, &card.symbol_id);
        if active || endpoint {
            surface.draw_card(card, active, endpoint, t);
        }
    }
}

struct PillSpec {
    y: f32,
    h: f32,
    font_px: f32,
    col: f32,
}

#[derive(Clone, Copy)]
struct TextStyle {
    px: f32,
    color: Color,
    bold: bool,
    center: bool,
}

impl<'a> PixelSurface<'a> {
    fn new(
        cell: FontSize,
        bitmap: Pixmap,
        atlas: &'a mut FontAtlas,
        offset: Position,
        viewport: Position,
        strip_dy: u16,
        theme: &'a Theme,
    ) -> Self {
        Self {
            cell,
            bitmap,
            atlas,
            origin: Point::from_xy(
                f32::from(offset.x) - f32::from(viewport.x),
                f32::from(offset.y) - f32::from(viewport.y) - f32::from(strip_dy),
            ),
            theme,
        }
    }

    fn cell_pt(&self, p: Position) -> Point {
        Point::from_xy(
            (self.origin.x + f32::from(p.x)) * f32::from(self.cell.width),
            (self.origin.y + f32::from(p.y)) * f32::from(self.cell.height),
        )
    }

    fn fill(&mut self, path: &Path, color: Color) {
        self.bitmap.fill_path(
            path,
            &ink(color, self.theme),
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    fn stroke(&mut self, path: &Path, color: Color, width: f32, dashed: bool) {
        let stroke = Stroke {
            width,
            dash: if dashed {
                StrokeDash::new(vec![5.0, 3.0], 0.0)
            } else {
                None
            },
            line_cap: tiny_skia::LineCap::Round,
            ..Stroke::default()
        };
        self.bitmap.stroke_path(
            path,
            &ink(color, self.theme),
            &stroke,
            Transform::identity(),
            None,
        );
    }

    fn draw_text(&mut self, origin: Point, max_width: f32, text: &str, style: TextStyle) {
        if max_width <= 2.0 || style.px <= 1.0 || text.is_empty() {
            return;
        }
        let rgb = color_rgb(style.color, self.theme);
        let fitted = self.fit_text(text, max_width, style.px);
        let total_w = self.atlas.measure_width(&fitted, style.px);
        let mut pen_x = if style.center {
            origin.x + ((max_width - total_w) * 0.5).max(0.0)
        } else {
            origin.x
        };
        let baseline_y = origin.y + style.px * 0.92;
        for ch in fitted.chars() {
            let (metrics, coverage) = self.atlas.rasterize(ch, style.px);
            let gx = (pen_x + metrics.xmin as f32).round() as i32;
            let gy = (baseline_y - metrics.height as f32 - metrics.ymin as f32).round() as i32;
            blit_glyph(
                &mut self.bitmap,
                gx,
                gy,
                metrics.width,
                metrics.height,
                coverage,
                rgb,
                255,
            );
            if style.bold {
                blit_glyph(
                    &mut self.bitmap,
                    gx + 1,
                    gy,
                    metrics.width,
                    metrics.height,
                    coverage,
                    rgb,
                    165,
                );
            }
            pen_x += metrics.advance_width;
        }
    }

    fn fit_text(&mut self, text: &str, max_width: f32, px: f32) -> String {
        if self.atlas.measure_width(text, px) <= max_width {
            return text.to_owned();
        }
        let ellipsis_w = self.atlas.measure_width("…", px);
        let budget = (max_width - ellipsis_w).max(0.0);
        let mut out = String::new();
        let mut used = 0.0_f32;
        for ch in text.chars() {
            let (m, _) = self.atlas.rasterize(ch, px);
            if used + m.advance_width > budget {
                break;
            }
            used += m.advance_width;
            out.push(ch);
        }
        out.push('…');
        out
    }

    fn draw_signal_segments(
        &mut self,
        x: f32,
        y: f32,
        max_width: f32,
        px: f32,
        segments: &[(String, Color, bool)],
    ) {
        let mut cursor_x = x;
        let right_edge = x + max_width;
        for (text, color, bold) in segments {
            let w = self.atlas.measure_width(text, px);
            let avail = right_edge - cursor_x;
            if avail <= 4.0 {
                break;
            }
            self.draw_text(
                Point::from_xy(cursor_x, y),
                avail,
                text,
                TextStyle {
                    px,
                    color: *color,
                    bold: *bold,
                    center: false,
                },
            );
            cursor_x += w;
        }
    }

    fn draw_pill(&mut self, rx: &mut f32, spec: &PillSpec, text: &str, fg: Color, blend_pct: u16) {
        let pw = (text.chars().count() as f32 * spec.col * 0.72 + 10.0).max(24.0);
        *rx -= pw;
        let bg = blend_color(self.theme.ui.surface_code, fg, blend_pct, self.theme);
        if let Some(pill) = rounded(*rx, spec.y, pw, spec.h, 4.0) {
            self.fill(&pill, bg);
        }
        let text_y = spec.y + (spec.h - spec.font_px) * 0.42;
        self.draw_text(
            Point::from_xy(*rx, text_y),
            pw,
            text,
            TextStyle {
                px: spec.font_px,
                color: fg,
                bold: true,
                center: true,
            },
        );
        *rx -= 4.0;
    }

    fn draw_impact_pills(
        &mut self,
        right_x: f32,
        top_y: f32,
        row: f32,
        col: f32,
        card: &ImpactCard,
    ) {
        let mut rx = right_x;
        let pill_h = (row * 0.76).max(12.0);
        let spec = PillSpec {
            y: top_y + (row - pill_h) * 0.12,
            h: pill_h,
            font_px: (row * 0.56).clamp(8.5, 13.0),
            col,
        };
        let depth_fg = if card.depth == 0 {
            self.theme.ui.accent
        } else {
            self.theme.ui.text_muted
        };
        self.draw_pill(
            &mut rx,
            &spec,
            &format!("d{}", card.depth),
            depth_fg,
            if card.depth == 0 { 26 } else { 14 },
        );
        let fi_fg = if card.fan_in >= 3 {
            self.theme.ui.modified
        } else {
            self.theme.ui.text_muted
        };
        self.draw_pill(
            &mut rx,
            &spec,
            &format!("×{}", card.fan_in),
            fi_fg,
            if card.fan_in >= 3 { 30 } else { 14 },
        );
        if let Some(p) = card.priority.filter(|&v| v > 0) {
            let (fg, pct) = if p >= 65 {
                (self.theme.ui.deleted, 34)
            } else if p >= 45 {
                (self.theme.ui.modified, 30)
            } else {
                (self.theme.ui.text_muted, 16)
            };
            self.draw_pill(&mut rx, &spec, &format!("P{p}"), fg, pct);
        }
    }

    fn draw_card(&mut self, card: &ImpactCard, active: bool, endpoint: bool, t: &Theme) {
        let at = self.cell_pt(card.area.as_position());
        let row = f32::from(self.cell.height);
        let col = f32::from(self.cell.width);
        let w = f32::from(card.area.width) * col;
        let h = f32::from(card.area.height) * row;
        let Some(outline) = rounded(at.x + 2.0, at.y + 2.0, w - 4.0, h - 4.0, 9.0) else {
            return;
        };

        let removed = card.change_kind == Some(ChangeKind::Removed);
        let is_subject = card.role == CardRole::Subject;
        let base_fill = card
            .change_kind
            .map_or(t.ui.surface_code, |ck| change_surface(ck, t));
        let card_fill = if !is_subject && !active {
            blend_color(t.canvas_color(), base_fill, 62, t)
        } else if is_subject {
            blend_color(base_fill, t.ui.accent, 12, t)
        } else {
            base_fill
        };
        self.fill(&outline, card_fill);

        if is_subject {
            if let Some(bar) = rounded(at.x + 2.0, at.y + 2.0, 4.5, h - 4.0, 2.0) {
                self.fill(&bar, t.ui.accent);
            }
        }

        let pad = col * 1.15;
        let text_w = (w - 2.0 * pad).max(4.0);
        let mut y = at.y + row * if card.area.height >= 4 { 0.36 } else { 0.14 };
        let body_px = (row * 0.70).min(col * 1.48).clamp(9.0, 16.0);
        let sub_px = (row * 0.58).clamp(8.5, 13.0);

        self.draw_impact_pills(at.x + w - pad, y, row, col, card);

        let kind_x = if is_subject {
            if let Some(dot) = PathBuilder::from_circle(at.x + pad + 3.5, y + row * 0.42, 3.0) {
                self.fill(&dot, t.ui.accent);
            }
            at.x + pad + 10.0
        } else {
            at.x + pad
        };
        let kind_color = if is_subject {
            t.ui.accent
        } else {
            t.ui.text_muted
        };
        self.draw_text(
            Point::from_xy(kind_x, y),
            text_w * 0.48,
            card.kind.as_str(),
            TextStyle {
                px: sub_px,
                color: kind_color,
                bold: is_subject,
                center: false,
            },
        );
        y += row * 0.88;

        let name_color = if removed {
            t.ui.text_muted
        } else {
            t.ui.text_primary
        };
        self.draw_text(
            Point::from_xy(at.x + pad, y),
            text_w,
            &card.label,
            TextStyle {
                px: body_px,
                color: name_color,
                bold: true,
                center: false,
            },
        );

        if card.area.height >= 5 {
            let signals = build_signal_segments(card, t);
            if !signals.is_empty() {
                y += row * 0.96;
                self.draw_signal_segments(at.x + pad, y, text_w, sub_px, &signals);
            }
        }

        if let Some(ck) = card.change_kind {
            self.draw_card_badge(at, w, h, row, sub_px, ck, t);
        }
        self.stroke_card_frame(at, w, h, &outline, card, active, endpoint, t);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "badge helper needs card anchor, dimensions, row metric, font size, change kind, and theme"
    )]
    fn draw_card_badge(
        &mut self,
        at: Point,
        w: f32,
        h: f32,
        row: f32,
        sub_px: f32,
        ck: ChangeKind,
        t: &Theme,
    ) {
        let badge_h = (row * 0.90).max(12.0);
        let badge_top = at.y + h - badge_h - 2.5;
        let (badge_label, badge_fg, badge_bg) = change_badge(ck, t);
        if let Some(band) = rounded(at.x + 3.0, badge_top, w - 6.0, badge_h, 5.0) {
            self.fill(&band, badge_bg);
        }
        let badge_y = badge_top + (badge_h - sub_px) * 0.40;
        self.draw_text(
            Point::from_xy(at.x, badge_y),
            w,
            badge_label,
            TextStyle {
                px: sub_px,
                color: badge_fg,
                bold: true,
                center: true,
            },
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "card frame helper needs anchor, size, outline path, card metadata, focus flags, and theme"
    )]
    fn stroke_card_frame(
        &mut self,
        at: Point,
        w: f32,
        h: f32,
        outline: &Path,
        card: &ImpactCard,
        active: bool,
        endpoint: bool,
        t: &Theme,
    ) {
        let removed = card.change_kind == Some(ChangeKind::Removed);
        let border = card
            .change_kind
            .filter(|ck| *ck != ChangeKind::Modified)
            .map_or(t.ui.border, |ck| change_color(ck, t));
        self.stroke(
            outline,
            border,
            if card.change_kind.is_some() { 1.6 } else { 1.0 },
            removed,
        );
        if active || endpoint {
            if let Some(ring) = rounded(at.x, at.y, w, h, 11.0) {
                self.stroke(&ring, t.ui.accent, if active { 2.4 } else { 1.5 }, false);
            }
        }
    }

    fn draw_route(&mut self, route: &ImpactRoute, active: bool, t: &Theme) {
        let mut points: Vec<Point> = route.points.iter().map(|&p| self.cell_pt(p)).collect();
        points.dedup();
        if points.len() < 2 {
            return;
        }
        let color = if active {
            t.ui.accent
        } else {
            route
                .change_kind
                .map_or(t.ui.border, |ck| change_color(ck, t))
        };
        let start = points[0];
        let end = points[points.len() - 1];
        let mut direction = end - points[points.len() - 2];
        if !direction.set_length(8.0) {
            return;
        }

        let mut path = PathBuilder::new();
        path.move_to(start.x, start.y);
        for bend in points.windows(3) {
            let b = bend[1];
            let mut u = bend[0] - b;
            let mut v = bend[2] - b;
            let radius = 16.0_f32.min(u.length() * 0.5).min(v.length() * 0.5);
            u.set_length(radius);
            v.set_length(radius);
            path.line_to(b.x + u.x, b.y + u.y);
            path.quad_to(b.x, b.y, b.x + v.x, b.y + v.y);
        }
        let foot = end - direction;
        path.line_to(foot.x, foot.y);
        if let Some(p) = path.finish() {
            let width = if active {
                2.8
            } else if route.change_kind.is_some() {
                2.0
            } else {
                1.3
            };
            self.stroke(
                &p,
                color,
                width,
                route.change_kind == Some(ChangeKind::Removed),
            );
        }

        let mut side = Point::from_xy(-direction.y, direction.x);
        side.set_length(4.5);
        let mut arrow = PathBuilder::new();
        arrow.push_circle(start.x, start.y, 2.5);
        arrow.move_to(end.x, end.y);
        arrow.line_to(foot.x + side.x, foot.y + side.y);
        arrow.line_to(foot.x - side.x, foot.y - side.y);
        arrow.close();
        if let Some(p) = arrow.finish() {
            self.fill(&p, color);
        }

        self.draw_edge_label(&points, route.kind, color, active, t);
    }

    fn draw_edge_label(
        &mut self,
        points: &[Point],
        kind: EdgeKind,
        color: Color,
        active: bool,
        t: &Theme,
    ) {
        let Some((a, b)) = points
            .windows(2)
            .map(|w| (w[0], w[1]))
            .max_by(|(a1, b1), (a2, b2)| (*b1 - *a1).length().total_cmp(&(*b2 - *a2).length()))
        else {
            return;
        };
        let label = kind.as_str();
        let pw = (label.len() as f32 * 6.8 + 12.0).clamp(36.0, 96.0);
        if (b - a).length() < pw + 10.0 {
            return;
        }
        let mid = Point::from_xy(f32::midpoint(a.x, b.x), f32::midpoint(a.y, b.y));
        let ph = 15.0_f32;
        if let Some(pill) = rounded(mid.x - pw * 0.5, mid.y - ph * 0.5, pw, ph, ph * 0.45) {
            self.fill(&pill, t.canvas_color());
            self.stroke(
                &pill,
                if active { t.ui.accent } else { t.ui.border },
                1.0,
                false,
            );
        }
        let font_px = 10.0;
        self.draw_text(
            Point::from_xy(mid.x - pw * 0.5, mid.y - font_px * 0.55),
            pw,
            label,
            TextStyle {
                px: font_px,
                color: if active { t.ui.accent } else { color },
                bold: active,
                center: true,
            },
        );
    }
}

fn build_signal_segments(card: &ImpactCard, t: &Theme) -> Vec<(String, Color, bool)> {
    let mut out = Vec::new();
    for flag in card.flags.iter().take(3) {
        if !out.is_empty() {
            out.push((" ".to_owned(), t.ui.text_muted, false));
        }
        let color = match flag.as_str() {
            "sig" | "model" | "cycle" => t.ui.deleted,
            "wrapper" | "dup" => t.ui.modified,
            f if f.starts_with("cc") || f.starts_with("nest") => t.ui.modified,
            _ => t.ui.text_muted,
        };
        out.push((flag.clone(), color, true));
    }
    if card.cc > 1 && !card.flags.iter().any(|f| f.starts_with("cc")) {
        if !out.is_empty() {
            out.push((" · ".to_owned(), t.ui.text_muted, false));
        }
        let cc_color = if card.cc > 10 {
            t.ui.deleted
        } else if card.cc >= 6 {
            t.ui.modified
        } else {
            t.ui.text_muted
        };
        out.push((format!("CC{}", card.cc), cc_color, false));
    }
    if card.added_lines > 0 || card.deleted_lines > 0 {
        if !out.is_empty() {
            out.push((" · ".to_owned(), t.ui.text_muted, false));
        }
        if card.added_lines > 0 {
            out.push((format!("+{}", card.added_lines), t.ui.added, false));
        }
        if card.deleted_lines > 0 {
            if card.added_lines > 0 {
                out.push((" ".to_owned(), t.ui.text_muted, false));
            }
            out.push((format!("-{}", card.deleted_lines), t.ui.deleted, false));
        }
    }
    out
}

fn change_color(kind: ChangeKind, t: &Theme) -> Color {
    match kind {
        ChangeKind::Added => t.ui.added,
        ChangeKind::Removed => t.ui.deleted,
        ChangeKind::Modified => t.ui.modified,
    }
}

fn change_surface(kind: ChangeKind, t: &Theme) -> Color {
    match kind {
        ChangeKind::Added => t.diff.added_bg,
        ChangeKind::Removed => t.diff.deleted_bg,
        ChangeKind::Modified => blend_color(t.ui.surface_code, t.ui.modified, 10, t),
    }
}

fn change_badge(kind: ChangeKind, t: &Theme) -> (&'static str, Color, Color) {
    match kind {
        ChangeKind::Added => ("+ Added", t.ui.added, t.diff.added_gutter_bg),
        ChangeKind::Removed => ("− Removed", t.ui.deleted, t.diff.deleted_gutter_bg),
        ChangeKind::Modified => (
            "~ Modified",
            t.ui.modified,
            blend_color(t.ui.surface_code, t.ui.modified, 22, t),
        ),
    }
}

fn color_rgb(color: Color, t: &Theme) -> (u8, u8, u8) {
    match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Reset => match t.mode {
            theme::ThemeMode::Dark => (0xE9, 0xE5, 0xD8),
            theme::ThemeMode::Light => (0x29, 0x2D, 0x30),
        },
        _ => (0xC0, 0xC4, 0xCC),
    }
}

fn blend_color(base: Color, tint: Color, alpha_pct: u16, t: &Theme) -> Color {
    let (br, bg, bb) = color_rgb(base, t);
    let (tr, tg, tb) = color_rgb(tint, t);
    let inv = 100_u16.saturating_sub(alpha_pct);
    Color::Rgb(
        ((u16::from(br) * inv + u16::from(tr) * alpha_pct) / 100) as u8,
        ((u16::from(bg) * inv + u16::from(tg) * alpha_pct) / 100) as u8,
        ((u16::from(bb) * inv + u16::from(tb) * alpha_pct) / 100) as u8,
    )
}

fn ink(color: Color, t: &Theme) -> Paint<'static> {
    let (r, g, b) = color_rgb(color, t);
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, 255);
    paint.anti_alias = true;
    paint
}

fn rounded(left: f32, top: f32, width: f32, height: f32, radius: f32) -> Option<Path> {
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let r = radius.min(width * 0.5).min(height * 0.5).max(0.0);
    let right = left + width;
    let bottom = top + height;
    let mut pb = PathBuilder::new();
    pb.move_to(left + r, top);
    pb.line_to(right - r, top);
    pb.quad_to(right, top, right, top + r);
    pb.line_to(right, bottom - r);
    pb.quad_to(right, bottom, right - r, bottom);
    pb.line_to(left + r, bottom);
    pb.quad_to(left, bottom, left, bottom - r);
    pb.line_to(left, top + r);
    pb.quad_to(left, top, left + r, top);
    pb.close();
    pb.finish()
}

#[expect(
    clippy::too_many_arguments,
    reason = "glyph blit operates on raw pixel buffer coordinates, metrics, coverage, rgb, and weight"
)]
fn blit_glyph(
    bitmap: &mut Pixmap,
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    coverage: &[u8],
    rgb: (u8, u8, u8),
    weight: u8,
) {
    if w == 0 || h == 0 {
        return;
    }
    let bw = bitmap.width() as i32;
    let bh = bitmap.height() as i32;
    let stride = bitmap.width() as usize;
    let data = bitmap.data_mut();
    for gy in 0..h {
        let py = y + gy as i32;
        if py < 0 || py >= bh {
            continue;
        }
        for gx in 0..w {
            let px = x + gx as i32;
            if px < 0 || px >= bw {
                continue;
            }
            let cov = u32::from(coverage[gy * w + gx]);
            if cov == 0 {
                continue;
            }
            let alpha = (cov * u32::from(weight) + 127) / 255;
            let idx = 4 * (py as usize * stride + px as usize);
            let inv = 255 - alpha;
            data[idx] = ((u32::from(data[idx]) * inv + u32::from(rgb.0) * alpha + 127) / 255) as u8;
            data[idx + 1] =
                ((u32::from(data[idx + 1]) * inv + u32::from(rgb.1) * alpha + 127) / 255) as u8;
            data[idx + 2] =
                ((u32::from(data[idx + 2]) * inv + u32::from(rgb.2) * alpha + 127) / 255) as u8;
        }
    }
}

fn theme_fingerprint(t: &Theme) -> u64 {
    let (r1, g1, b1) = color_rgb(t.canvas_color(), t);
    let (r2, g2, b2) = color_rgb(t.ui.accent, t);
    u64::from(r1)
        | (u64::from(g1) << 8)
        | (u64::from(b1) << 16)
        | (u64::from(r2) << 24)
        | (u64::from(g2) << 32)
        | (u64::from(b2) << 40)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::diff::DiffSide;
    use crate::projection::{
        EditKind, GraphErosion, ImpactEdge, ImpactModel, ImpactSymbol, ImpactTier, SymbolChange,
        SymbolKind, SymbolQuality, TierFileSlice, TierGroup,
    };

    fn sample_model() -> (ImpactModel, TierFileSlice) {
        let mut symbols = BTreeMap::new();
        symbols.insert(
            "a".to_owned(),
            ImpactSymbol {
                id: "a".to_owned(),
                label: "checkout::charge".to_owned(),
                kind: SymbolKind::Function,
                path: "src/checkout.rs".to_owned(),
                start_line: 10,
                end_line: 20,
                signature: "pub fn charge(amount: u64)".to_owned(),
                exported: true,
                fan_in: 4,
                fan_out: 0,
                depth: 1,
                quality: SymbolQuality {
                    complexity: 7,
                    ..SymbolQuality::default()
                },
                change: Some(SymbolChange {
                    change_kind: ChangeKind::Modified,
                    edit_kind: EditKind::Contract,
                    priority: 74,
                    tier: ImpactTier::HighBlastRadius,
                    added_lines: 12,
                    deleted_lines: 3,
                    flags: vec!["sig".to_owned(), "cc+2".to_owned()],
                    hunk_spans: vec![(DiffSide::New, 10..=20)],
                }),
            },
        );
        symbols.insert(
            "b".to_owned(),
            ImpactSymbol {
                id: "b".to_owned(),
                label: "api::post_order".to_owned(),
                kind: SymbolKind::Function,
                path: "src/api.rs".to_owned(),
                start_line: 4,
                end_line: 8,
                signature: "pub fn post_order()".to_owned(),
                exported: true,
                fan_in: 0,
                fan_out: 1,
                depth: 0,
                quality: SymbolQuality::default(),
                change: None,
            },
        );
        let slice = TierFileSlice {
            tier: ImpactTier::HighBlastRadius,
            path: "src/checkout.rs".to_owned(),
            max_priority: 74,
            symbol_ids: vec!["a".to_owned()],
            hunk_spans: vec![(DiffSide::New, 10..=20)],
        };
        let model = ImpactModel {
            symbols,
            edges: vec![ImpactEdge {
                from: "b".to_owned(),
                to: "a".to_owned(),
                kind: EdgeKind::Calls,
                path: "src/api.rs".to_owned(),
                line: 6,
                change_kind: Some(ChangeKind::Added),
            }],
            tiers: vec![TierGroup {
                tier: ImpactTier::HighBlastRadius,
                files: vec![slice.clone()],
            }],
            before_erosion: GraphErosion::default(),
            after_erosion: GraphErosion::default(),
        };
        (model, slice)
    }

    #[test]
    fn font_atlas_scene_layout_and_direct_kitty_png_render_in_dark_and_light_themes() {
        let mut atlas = FontAtlas::new().expect("embedded font loads");
        assert!(atlas.measure_width("charge(x)", 13.0) > 10.0);

        let (model, slice) = sample_model();

        let pane = Rect::new(30, 2, 80, 26);
        let scene = ImpactScene::build(&model, &slice, pane.as_size()).expect("graphlay layout");
        assert_eq!(scene.cards.len(), 2);
        assert_eq!(scene.routes.len(), 1);
        let offset = scene.card_offset(pane.as_size());
        assert_ne!(
            scene.base_hash(Position::ORIGIN, 1, 1),
            scene.base_hash(Position::ORIGIN, 1, 2),
            "model_generation must invalidate BaseLayer cache across watch reloads"
        );

        for theme in [Theme::lumiere_dark(), Theme::lumiere_light()] {
            let mut bitmap = Pixmap::new(800, 520).expect("pixmap");
            let (r, g, b) = color_rgb(theme.canvas_color(), &theme);
            bitmap.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
            let mut surface = PixelSurface::new(
                FontSize::new(10, 20),
                bitmap,
                &mut atlas,
                offset,
                Position::ORIGIN,
                0,
                &theme,
            );
            paint_static_scene(&mut surface, &scene, &theme);
            paint_focus_layer(&mut surface, &scene, 0, &theme);

            let (ar, ag, ab) = color_rgb(theme.ui.accent, &theme);
            let pixels = surface.bitmap.data().as_chunks::<4>().0;
            assert!(
                pixels.contains(&[ar, ag, ab, 255]),
                "accent color should appear in rendered pixels for {:?}",
                theme.mode
            );

            let seq =
                encode_direct_kitty_png(&surface.bitmap, pane.as_size()).expect("direct kitty PNG");
            assert!(seq.starts_with(DIRECT_KITTY_DELETE_SEQ));
            assert!(seq.contains("a=T,f=100,q=2,i=1,p=1,c=80,r=26,C=1"));
            assert!(!seq.contains("U=1"));
            assert!(seq.ends_with("\x1b\\"));

            let mut buf = Buffer::empty(Rect::new(0, 0, 120, 30));
            render_direct_kitty(&seq, pane, &mut buf);
            assert_eq!(buf.cell((pane.x, pane.y)).unwrap().symbol(), seq);
            assert_eq!(
                buf.cell((pane.x + 1, pane.y)).unwrap().diff_option,
                CellDiffOption::Skip
            );
        }
    }
}
