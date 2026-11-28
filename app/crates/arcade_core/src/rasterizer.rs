use crate::{DrawCmd, GameCanvas, Rgba, TextAlign};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

/// Pure-Rust RGBA8 offscreen image buffer for deterministic visual verification and headless PNG dumps.
#[derive(Clone, Debug)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaImage {
    pub fn new(width: u32, height: u32, clear: Rgba) -> Self {
        let mut data = vec![0u8; (width as usize) * (height as usize) * 4];
        for px in data.chunks_exact_mut(4) {
            px[0] = clear.0;
            px[1] = clear.1;
            px[2] = clear.2;
            px[3] = clear.3;
        }
        Self {
            width,
            height,
            data,
        }
    }

    #[inline]
    pub fn blend_pixel(&mut self, x: i32, y: i32, c: Rgba) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || c.3 == 0 {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        if c.3 == 255 {
            self.data[idx] = c.0;
            self.data[idx + 1] = c.1;
            self.data[idx + 2] = c.2;
            self.data[idx + 3] = 255;
            return;
        }
        let a = c.3 as u32;
        let inv = 255 - a;
        self.data[idx] = ((c.0 as u32 * a + self.data[idx] as u32 * inv) / 255) as u8;
        self.data[idx + 1] = ((c.1 as u32 * a + self.data[idx + 1] as u32 * inv) / 255) as u8;
        self.data[idx + 2] = ((c.2 as u32 * a + self.data[idx + 2] as u32 * inv) / 255) as u8;
        self.data[idx + 3] = 255;
    }

    pub fn fill_clear(&mut self, c: Rgba) {
        for px in self.data.chunks_exact_mut(4) {
            px[0] = c.0;
            px[1] = c.1;
            px[2] = c.2;
            px[3] = 255;
        }
    }
}

/// Smooth perceptually vivid Turbo false-color gradient (`t` in `0..1`) for depth heatmaps.
#[inline]
pub fn turbo_colormap(t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let r = (0.13572138
        + t * (4.61539260
            + t * (-42.66032258 + t * (132.13108234 + t * (-152.94239396 + t * 59.28637943)))))
        .clamp(0.0, 1.0);
    let g = (0.09140261
        + t * (2.19418839
            + t * (4.84296658 + t * (-14.18503333 + t * (4.27729857 + t * 2.82956604)))))
        .clamp(0.0, 1.0);
    let b = (0.10667330
        + t * (12.64194608
            + t * (-60.58204836 + t * (110.36276771 + t * (-89.90310912 + t * 27.34824973)))))
        .clamp(0.0, 1.0);
    [(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8]
}

/// Rasterize a hardware-independent `GameCanvas` into an RGBA8 image of `(width, height)`.
pub fn rasterize_canvas(canvas: &GameCanvas, width: u32, height: u32) -> RgbaImage {
    let mut img = RgbaImage::new(width, height, Rgba::BLACK);
    rasterize_canvas_onto(&mut img, canvas);
    img
}

/// Rasterize all commands in `canvas` directly on top of an existing `RgbaImage` with alpha blending.
pub fn rasterize_canvas_onto(img: &mut RgbaImage, canvas: &GameCanvas) {
    let width = img.width;
    let height = img.height;
    let scale = height as f32;
    let x_scale = (width as f32) / canvas.aspect_ratio.max(0.5);
    let mut shake = [0.0_f32, 0.0_f32];

    for cmd in &canvas.commands {
        match cmd {
            DrawCmd::Clear(c) => img.fill_clear(*c),
            DrawCmd::ScreenShake { offset_x, offset_y } => {
                shake = [*offset_x * x_scale, *offset_y * scale];
            }
            DrawCmd::RadialGlow {
                center,
                radius,
                inner,
                outer,
            } => {
                let cx = center[0] * x_scale + shake[0];
                let cy = center[1] * scale + shake[1];
                let r = (*radius * scale).max(1.0);
                draw_radial_glow(img, cx, cy, r, *inner, *outer);
            }
            DrawCmd::Circle {
                center,
                radius,
                fill,
            } => {
                let cx = center[0] * x_scale + shake[0];
                let cy = center[1] * scale + shake[1];
                let r = (*radius * scale).max(0.5);
                draw_circle(img, cx, cy, r, *fill);
            }
            DrawCmd::Ring {
                center,
                radius,
                stroke_width,
                color,
            } => {
                let cx = center[0] * x_scale + shake[0];
                let cy = center[1] * scale + shake[1];
                let r = (*radius * scale).max(0.5);
                let sw = (*stroke_width * scale).max(1.0);
                draw_ring(img, cx, cy, r, sw, *color);
            }
            DrawCmd::Line {
                a,
                b,
                width: lw,
                color,
            } => {
                let p0 = [a[0] * x_scale + shake[0], a[1] * scale + shake[1]];
                let p1 = [b[0] * x_scale + shake[0], b[1] * scale + shake[1]];
                let w = (*lw * scale).max(1.0);
                draw_thick_line(img, p0, p1, w, *color);
            }
            DrawCmd::RoundedRect {
                rect,
                corner_radius,
                fill,
                stroke,
            } => {
                let rx = rect[0] * x_scale + shake[0];
                let ry = rect[1] * scale + shake[1];
                let rw = rect[2] * x_scale;
                let rh = rect[3] * scale;
                let cr = (*corner_radius * scale).min(rw * 0.5).min(rh * 0.5);
                draw_rounded_rect(
                    img,
                    rx,
                    ry,
                    rw,
                    rh,
                    cr,
                    *fill,
                    stroke.map(|(sw, c)| ((sw * scale).max(1.0), c)),
                );
            }
            DrawCmd::Polygon {
                points,
                fill,
                stroke,
            } => {
                if points.len() >= 3 {
                    let pts: Vec<[f32; 2]> = points
                        .iter()
                        .map(|p| [p[0] * x_scale + shake[0], p[1] * scale + shake[1]])
                        .collect();
                    draw_polygon(img, &pts, *fill);
                    if let Some((sw, sc)) = stroke {
                        let w = (*sw * scale).max(1.0);
                        for i in 0..pts.len() {
                            draw_thick_line(img, pts[i], pts[(i + 1) % pts.len()], w, *sc);
                        }
                    }
                }
            }
            DrawCmd::Text {
                pos,
                text,
                size,
                color,
                align,
            } => {
                let px = pos[0] * x_scale + shake[0];
                let py = pos[1] * scale + shake[1];
                let sz = (*size * scale).max(7.0);
                draw_text(img, px, py, text, sz, *color, *align);
            }
        }
    }
}

pub fn save_rgba_png(path: &Path, img: &RgbaImage) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let file = File::create(path)?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, img.width, img.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("failed to write PNG header for {}: {e}", path.display()),
        )
    })?;
    writer.write_image_data(&img.data).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("failed to write PNG data for {}: {e}", path.display()),
        )
    })?;
    Ok(())
}

fn draw_radial_glow(img: &mut RgbaImage, cx: f32, cy: f32, r: f32, inner: Rgba, outer: Rgba) {
    let x0 = (cx - r).floor().max(0.0) as i32;
    let x1 = (cx + r).ceil().min(img.width as f32 - 1.0) as i32;
    let y0 = (cy - r).floor().max(0.0) as i32;
    let y1 = (cy + r).ceil().min(img.height as f32 - 1.0) as i32;
    let r2 = r * r;
    for y in y0..=y1 {
        let dy = y as f32 + 0.5 - cy;
        for x in x0..=x1 {
            let dx = x as f32 + 0.5 - cx;
            let d2 = dx * dx + dy * dy;
            if d2 <= r2 {
                let t = (d2.sqrt() / r).clamp(0.0, 1.0);
                let s = (1.0 - t) * (1.0 - t);
                let c = Rgba(
                    (inner.0 as f32 * s + outer.0 as f32 * (1.0 - s)) as u8,
                    (inner.1 as f32 * s + outer.1 as f32 * (1.0 - s)) as u8,
                    (inner.2 as f32 * s + outer.2 as f32 * (1.0 - s)) as u8,
                    (inner.3 as f32 * s + outer.3 as f32 * (1.0 - s)) as u8,
                );
                img.blend_pixel(x, y, c);
            }
        }
    }
}

fn draw_circle(img: &mut RgbaImage, cx: f32, cy: f32, r: f32, fill: Rgba) {
    let x0 = (cx - r - 1.0).floor().max(0.0) as i32;
    let x1 = (cx + r + 1.0).ceil().min(img.width as f32 - 1.0) as i32;
    let y0 = (cy - r - 1.0).floor().max(0.0) as i32;
    let y1 = (cy + r + 1.0).ceil().min(img.height as f32 - 1.0) as i32;
    for y in y0..=y1 {
        let dy = y as f32 + 0.5 - cy;
        for x in x0..=x1 {
            let dx = x as f32 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = ((fill.3 as f32) * cov) as u8;
                img.blend_pixel(x, y, fill.with_alpha(a));
            }
        }
    }
}

fn draw_ring(img: &mut RgbaImage, cx: f32, cy: f32, r: f32, sw: f32, color: Rgba) {
    let half = sw * 0.5;
    let outer = r + half;
    let x0 = (cx - outer - 1.0).floor().max(0.0) as i32;
    let x1 = (cx + outer + 1.0).ceil().min(img.width as f32 - 1.0) as i32;
    let y0 = (cy - outer - 1.0).floor().max(0.0) as i32;
    let y1 = (cy + outer + 1.0).ceil().min(img.height as f32 - 1.0) as i32;
    for y in y0..=y1 {
        let dy = y as f32 + 0.5 - cy;
        for x in x0..=x1 {
            let dx = x as f32 + 0.5 - cx;
            let dist = ((dx * dx + dy * dy).sqrt() - r).abs();
            let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = ((color.3 as f32) * cov) as u8;
                img.blend_pixel(x, y, color.with_alpha(a));
            }
        }
    }
}

fn draw_thick_line(img: &mut RgbaImage, a: [f32; 2], b: [f32; 2], width: f32, color: Rgba) {
    let half = width * 0.5;
    let x0 = (a[0].min(b[0]) - half - 1.0).floor().max(0.0) as i32;
    let x1 = (a[0].max(b[0]) + half + 1.0)
        .ceil()
        .min(img.width as f32 - 1.0) as i32;
    let y0 = (a[1].min(b[1]) - half - 1.0).floor().max(0.0) as i32;
    let y1 = (a[1].max(b[1]) + half + 1.0)
        .ceil()
        .min(img.height as f32 - 1.0) as i32;

    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let ab_len2 = (abx * abx + aby * aby).max(1e-6);

    for y in y0..=y1 {
        let py = y as f32 + 0.5;
        for x in x0..=x1 {
            let px = x as f32 + 0.5;
            let t = (((px - a[0]) * abx + (py - a[1]) * aby) / ab_len2).clamp(0.0, 1.0);
            let cx = a[0] + abx * t;
            let cy = a[1] + aby * t;
            let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            let cov = (half + 0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                img.blend_pixel(x, y, color.with_alpha(((color.3 as f32) * cov) as u8));
            }
        }
    }
}

fn draw_rounded_rect(
    img: &mut RgbaImage,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    cr: f32,
    fill: Rgba,
    stroke: Option<(f32, Rgba)>,
) {
    let pad = stroke.map(|(s, _)| s).unwrap_or(0.0) + 1.0;
    let x0 = (rx - pad).floor().max(0.0) as i32;
    let x1 = (rx + rw + pad).ceil().min(img.width as f32 - 1.0) as i32;
    let y0 = (ry - pad).floor().max(0.0) as i32;
    let y1 = (ry + rh + pad).ceil().min(img.height as f32 - 1.0) as i32;

    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let hx = rw * 0.5 - cr;
    let hy = rh * 0.5 - cr;

    for y in y0..=y1 {
        let py = y as f32 + 0.5;
        for x in x0..=x1 {
            let px = x as f32 + 0.5;
            let qx = (px - cx).abs() - hx;
            let qy = (py - cy).abs() - hy;
            let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - cr;

            let fill_cov = (0.5 - sdf).clamp(0.0, 1.0);
            if fill_cov > 0.0 {
                img.blend_pixel(x, y, fill.with_alpha(((fill.3 as f32) * fill_cov) as u8));
            }
            if let Some((sw, sc)) = stroke {
                let s_cov = (sw * 0.5 + 0.5 - sdf.abs()).clamp(0.0, 1.0);
                if s_cov > 0.0 {
                    img.blend_pixel(x, y, sc.with_alpha(((sc.3 as f32) * s_cov) as u8));
                }
            }
        }
    }
}

fn draw_polygon(img: &mut RgbaImage, pts: &[[f32; 2]], fill: Rgba) {
    let mut min_y = f32::MAX;
    let mut max_y = f32::MIN;
    for p in pts {
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let y0 = min_y.floor().max(0.0) as i32;
    let y1 = max_y.ceil().min(img.height as f32 - 1.0) as i32;
    let mut xs = Vec::with_capacity(pts.len());

    for y in y0..=y1 {
        let py = y as f32 + 0.5;
        xs.clear();
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            if (a[1] <= py && b[1] > py) || (b[1] <= py && a[1] > py) {
                let t = (py - a[1]) / (b[1] - a[1]);
                xs.push(a[0] + t * (b[0] - a[0]));
            }
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        for pair in xs.chunks_exact(2) {
            let x0 = pair[0].floor().max(0.0) as i32;
            let x1 = pair[1].ceil().min(img.width as f32 - 1.0) as i32;
            for x in x0..=x1 {
                img.blend_pixel(x, y, fill);
            }
        }
    }
}

/// Crisp scalable 5x7 bitmap font renderer for HUD & calibration annotations.
fn draw_text(
    img: &mut RgbaImage,
    x: f32,
    y: f32,
    text: &str,
    size_px: f32,
    color: Rgba,
    align: TextAlign,
) {
    let cell = (size_px / 7.0).max(1.0);
    let advance = cell * 6.0;
    let total_w = text.chars().count() as f32 * advance;
    let start_x = match align {
        TextAlign::Left => x,
        TextAlign::Center => x - total_w * 0.5,
        TextAlign::Right => x - total_w,
    };

    for (ci, ch) in text.chars().enumerate() {
        let glyph = glyph_5x7(ch.to_ascii_uppercase());
        let gx = start_x + ci as f32 * advance;
        for (row_idx, &bits) in glyph.iter().enumerate() {
            for col_idx in 0..5 {
                if (bits & (1 << (4 - col_idx))) != 0 {
                    let px0 = (gx + col_idx as f32 * cell).floor() as i32;
                    let py0 = (y + row_idx as f32 * cell).floor() as i32;
                    let px1 = (gx + (col_idx + 1) as f32 * cell).ceil() as i32;
                    let py1 = (y + (row_idx + 1) as f32 * cell).ceil() as i32;
                    for py in py0..py1 {
                        for px in px0..px1 {
                            img.blend_pixel(px, py, color);
                        }
                    }
                }
            }
        }
    }
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c {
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
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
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
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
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
        '0' => [
            0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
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
            0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
        ],
        '+' => [
            0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '!' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
        ],
        ':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100,
        ],
        '#' => [
            0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0b00000,
        ],
        '%' => [
            0b11001, 0b11010, 0b00100, 0b00100, 0b01011, 0b10011, 0b00000,
        ],
        '/' => [
            0b00001, 0b00010, 0b00100, 0b00100, 0b01000, 0b10000, 0b00000,
        ],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        _ => [0b00000; 7],
    }
}
