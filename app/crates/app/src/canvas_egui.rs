use arcade_core::{turbo_colormap, DrawCmd, GameCanvas, Rgba, RgbaImage, TextAlign};
use calibration::{Homography, CALIB_CORNERS_NORM};
use depth_input::DepthFrame;
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, Vec2};
use vision::{HitEvent, TrackedPresence};

/// Render a pure-domain `GameCanvas` onto a GPU `egui::Painter` inside `rect`.
pub fn paint_game_canvas(painter: &Painter, rect: Rect, canvas: &GameCanvas) {
    let x_scale = rect.width() / canvas.aspect_ratio.max(0.5);
    let y_scale = rect.height();
    let mut shake = Vec2::ZERO;

    for cmd in &canvas.commands {
        match cmd {
            DrawCmd::Clear(c) => {
                painter.rect_filled(rect, 0.0, to_c32(*c));
            }
            DrawCmd::ScreenShake { offset_x, offset_y } => {
                shake = Vec2::new(*offset_x * x_scale, *offset_y * y_scale);
            }
            DrawCmd::RadialGlow {
                center,
                radius,
                inner,
                outer: _,
            } => {
                let p = to_pos(rect, *center, x_scale, y_scale, shake);
                let r = (*radius * y_scale).max(1.0);
                // Smooth 3-ring translucent approximation on GPU without custom shaders.
                for (scale_f, alpha_f) in [(1.0, 0.16), (0.68, 0.30), (0.38, 0.48)] {
                    let a = ((inner.3 as f32) * alpha_f) as u8;
                    painter.circle_filled(p, r * scale_f, Color32::from_rgba_unmultiplied(inner.0, inner.1, inner.2, a));
                }
            }
            DrawCmd::Circle {
                center,
                radius,
                fill,
            } => {
                let p = to_pos(rect, *center, x_scale, y_scale, shake);
                painter.circle_filled(p, (*radius * y_scale).max(1.0), to_c32(*fill));
            }
            DrawCmd::Ring {
                center,
                radius,
                stroke_width,
                color,
            } => {
                let p = to_pos(rect, *center, x_scale, y_scale, shake);
                painter.circle_stroke(
                    p,
                    (*radius * y_scale).max(1.0),
                    Stroke::new((*stroke_width * y_scale).max(1.0), to_c32(*color)),
                );
            }
            DrawCmd::Line { a, b, width, color } => {
                let p0 = to_pos(rect, *a, x_scale, y_scale, shake);
                let p1 = to_pos(rect, *b, x_scale, y_scale, shake);
                painter.line_segment([p0, p1], Stroke::new((*width * y_scale).max(1.0), to_c32(*color)));
            }
            DrawCmd::RoundedRect {
                rect: r,
                corner_radius,
                fill,
                stroke,
            } => {
                let min = to_pos(rect, [r[0], r[1]], x_scale, y_scale, shake);
                let max = Pos2::new(min.x + r[2] * x_scale, min.y + r[3] * y_scale);
                let er = Rect::from_min_max(min, max);
                let cr = (*corner_radius * y_scale).max(0.0);
                painter.rect_filled(er, cr, to_c32(*fill));
                if let Some((sw, sc)) = stroke {
                    painter.rect_stroke(
                        er,
                        cr,
                        Stroke::new((*sw * y_scale).max(1.0), to_c32(*sc)),
                        egui::StrokeKind::Middle,
                    );
                }
            }
            DrawCmd::Polygon {
                points,
                fill,
                stroke,
            } => {
                if points.len() >= 3 {
                    let pts: Vec<Pos2> = points
                        .iter()
                        .map(|pt| to_pos(rect, *pt, x_scale, y_scale, shake))
                        .collect();
                    let st = stroke
                        .map(|(sw, sc)| Stroke::new((sw * y_scale).max(1.0), to_c32(sc)))
                        .unwrap_or(Stroke::NONE);
                    painter.add(Shape::convex_polygon(pts, to_c32(*fill), st));
                }
            }
            DrawCmd::Text {
                pos,
                text,
                size,
                color,
                align,
            } => {
                let p = to_pos(rect, *pos, x_scale, y_scale, shake);
                let anchor = match align {
                    TextAlign::Left => Align2::LEFT_TOP,
                    TextAlign::Center => Align2::CENTER_TOP,
                    TextAlign::Right => Align2::RIGHT_TOP,
                };
                painter.text(
                    p,
                    anchor,
                    text,
                    FontId::proportional((*size * y_scale).max(10.0)),
                    to_c32(*color),
                );
            }
        }
    }
}

#[inline]
fn to_c32(c: Rgba) -> Color32 {
    Color32::from_rgba_unmultiplied(c.0, c.1, c.2, c.3)
}

#[inline]
fn to_pos(rect: Rect, p: [f32; 2], x_scale: f32, y_scale: f32, shake: Vec2) -> Pos2 {
    Pos2::new(
        rect.min.x + p[0] * x_scale + shake.x,
        rect.min.y + p[1] * y_scale + shake.y,
    )
}

/// Wizard Step 1 Projector Visual: bright cyan border + display badge.
pub fn build_wizard_step1_canvas(aspect: f32, resolution_label: &str) -> GameCanvas {
    let mut c = GameCanvas::new(aspect);
    c.push(DrawCmd::Clear(Rgba(8, 14, 28, 255)));
    c.push(DrawCmd::RoundedRect {
        rect: [0.015, 0.015, aspect - 0.03, 0.97],
        corner_radius: 0.01,
        fill: Rgba(8, 14, 28, 0),
        stroke: Some((0.014, Rgba::CYAN)),
    });
    c.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.36],
        text: "PROJECTOR DISPLAY".into(),
        size: 0.095,
        color: Rgba::CYAN,
        align: TextAlign::Center,
    });
    c.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.50],
        text: resolution_label.to_string(),
        size: 0.045,
        color: Rgba::WHITE,
        align: TextAlign::Center,
    });
    c.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.60],
        text: "VERIFY CYAN BORDER FILLS YOUR PROJECTION SURFACE".into(),
        size: 0.030,
        color: Rgba(175, 220, 255, 220),
        align: TextAlign::Center,
    });
    c
}

/// Wizard Step 3 Projector Visual: synchronized 3-second clear-surface countdown.
pub fn build_wizard_step3_canvas(aspect: f32, countdown_secs: f32, captured: bool) -> GameCanvas {
    let mut c = GameCanvas::new(aspect);
    c.push(DrawCmd::Clear(Rgba(10, 16, 30, 255)));
    let accent = if captured { Rgba::LIME } else { Rgba::GOLD };
    c.push(DrawCmd::RoundedRect {
        rect: [0.02, 0.02, aspect - 0.04, 0.96],
        corner_radius: 0.015,
        fill: Rgba(0, 0, 0, 0),
        stroke: Some((0.01, accent)),
    });
    c.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.25],
        text: if captured {
            "3D SURFACE BASELINE CAPTURED!"
        } else {
            "STEP CLEAR OF PROJECTION AREA"
        }
        .into(),
        size: 0.056,
        color: accent,
        align: TextAlign::Center,
    });
    if !captured {
        c.push(DrawCmd::Text {
            pos: [aspect * 0.5, 0.43],
            text: format!("{}", countdown_secs.ceil().max(1.0) as u32),
            size: 0.18,
            color: Rgba::WHITE,
            align: TextAlign::Center,
        });
    }
    c
}

/// Wizard Step 4 Projector Visual: either Auto-Flash bullseye OR 4 numbered high-contrast crosshairs.
pub fn build_wizard_step4_canvas(
    aspect: f32,
    auto_flash_phase: Option<Option<usize>>,
    active_corner: usize,
    locked_count: usize,
    hold_progress: f32,
) -> GameCanvas {
    let mut c = GameCanvas::new(aspect);
    if let Some(flash_corner) = auto_flash_phase {
        // Sequential Differential Flash Calibration screen (pure black or single white bullseye).
        c.push(DrawCmd::Clear(Rgba::BLACK));
        if let Some(idx) = flash_corner {
            let norm = CALIB_CORNERS_NORM[idx.min(3)];
            let p = c.norm_to_canvas(norm);
            c.push(DrawCmd::Circle {
                center: p,
                radius: 0.055,
                fill: Rgba::WHITE,
            });
            c.push(DrawCmd::Ring {
                center: p,
                radius: 0.078,
                stroke_width: 0.008,
                color: Rgba::WHITE,
            });
        }
        return c;
    }

    // 4-Corner Calibration Crosshair display (Method B RGB Click / Method C Physical Hold).
    c.push(DrawCmd::Clear(Rgba(10, 14, 26, 255)));
    c.push(DrawCmd::RoundedRect {
        rect: [0.015, 0.015, aspect - 0.03, 0.97],
        corner_radius: 0.01,
        fill: Rgba(0, 0, 0, 0),
        stroke: Some((0.006, Rgba(50, 95, 165, 180))),
    });
    c.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.42],
        text: "4-POINT SURFACE CALIBRATION".into(),
        size: 0.054,
        color: Rgba::CYAN,
        align: TextAlign::Center,
    });
    c.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.51],
        text: format!("LOCKED {locked_count}/4 CORNERS  (ACTIVE: #{})", active_corner.min(3) + 1),
        size: 0.034,
        color: Rgba::WHITE,
        align: TextAlign::Center,
    });

    for (i, &norm) in CALIB_CORNERS_NORM.iter().enumerate() {
        let p = c.norm_to_canvas(norm);
        let is_done = i < locked_count;
        let is_active = i == active_corner && !is_done;
        let col = if is_done {
            Rgba::LIME
        } else if is_active {
            Rgba::GOLD
        } else {
            Rgba::CYAN
        };
        let r = if is_active { 0.048 } else { 0.036 };

        c.push(DrawCmd::RadialGlow {
            center: p,
            radius: r * 2.0,
            inner: col.with_alpha(120),
            outer: col.with_alpha(0),
        });
        c.push(DrawCmd::Ring {
            center: p,
            radius: r,
            stroke_width: 0.008,
            color: col,
        });
        if is_active && hold_progress > 0.01 {
            c.push(DrawCmd::Circle {
                center: p,
                radius: r * hold_progress.clamp(0.0, 1.0),
                fill: Rgba::LIME.with_alpha(170),
            });
        }
        c.push(DrawCmd::Line {
            a: [p[0] - r * 1.45, p[1]],
            b: [p[0] + r * 1.45, p[1]],
            width: 0.005,
            color: Rgba::WHITE,
        });
        c.push(DrawCmd::Line {
            a: [p[0], p[1] - r * 1.45],
            b: [p[0], p[1] + r * 1.45],
            width: 0.005,
            color: Rgba::WHITE,
        });
        c.push(DrawCmd::Text {
            pos: [p[0], p[1] - 0.016],
            text: format!("{}", i + 1),
            size: 0.036,
            color: Rgba::WHITE,
            align: TextAlign::Center,
        });
    }
    c
}

/// Wizard Step 5 Projector Visual: Aspect-corrected alignment target grid + real-time hits & presences.
pub fn build_wizard_step5_canvas(
    aspect: f32,
    hits: &[HitEvent],
    presences: &[TrackedPresence],
) -> GameCanvas {
    let mut c = GameCanvas::new(aspect);
    c.push(DrawCmd::Clear(Rgba(8, 14, 28, 255)));

    // Subtle precision alignment grid.
    for i in 1..8 {
        let x = (aspect / 8.0) * i as f32;
        c.push(DrawCmd::Line {
            a: [x, 0.0],
            b: [x, 1.0],
            width: 0.0025,
            color: Rgba(45, 90, 150, 110),
        });
    }
    for j in 1..5 {
        let y = 0.2 * j as f32;
        c.push(DrawCmd::Line {
            a: [0.0, y],
            b: [aspect, y],
            width: 0.0025,
            color: Rgba(45, 90, 150, 110),
        });
    }

    // 5 aspect-safe bullseye test targets.
    let bullseyes = [
        [0.20, 0.25],
        [0.80, 0.25],
        [0.50, 0.50],
        [0.20, 0.75],
        [0.80, 0.75],
    ];
    for &b in &bullseyes {
        let p = c.norm_to_canvas(b);
        c.push(DrawCmd::Ring {
            center: p,
            radius: 0.065,
            stroke_width: 0.005,
            color: Rgba::CYAN.with_alpha(180),
        });
        c.push(DrawCmd::Ring {
            center: p,
            radius: 0.032,
            stroke_width: 0.004,
            color: Rgba::WHITE.with_alpha(170),
        });
        c.push(DrawCmd::Circle {
            center: p,
            radius: 0.008,
            fill: Rgba::CYAN,
        });
    }

    c.push(DrawCmd::RoundedRect {
        rect: [0.04, 0.02, aspect - 0.08, 0.068],
        corner_radius: 0.016,
        fill: Rgba(10, 18, 38, 225),
        stroke: Some((0.003, Rgba::CYAN)),
    });
    c.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.040],
        text: "STEP 5: LIVE ALIGNMENT TEST - THROW BALLS OR WALK TO VERIFY".into(),
        size: 0.025,
        color: Rgba::WHITE,
        align: TextAlign::Center,
    });

    for pr in presences {
        let p = c.norm_to_canvas(pr.pos_norm);
        c.push(DrawCmd::RadialGlow {
            center: p,
            radius: 0.09,
            inner: Rgba::LIME.with_alpha(130),
            outer: Rgba::LIME.with_alpha(0),
        });
        c.push(DrawCmd::Ring {
            center: p,
            radius: 0.048,
            stroke_width: 0.007,
            color: Rgba::LIME,
        });
        c.push(DrawCmd::Text {
            pos: [p[0], p[1] - 0.075],
            text: format!("ID {} ({:.0} CM2)", pr.id, pr.area_cm2),
            size: 0.024,
            color: Rgba::LIME,
            align: TextAlign::Center,
        });
    }

    for hit in hits {
        let p = c.norm_to_canvas(hit.pos_norm);
        c.push(DrawCmd::RadialGlow {
            center: p,
            radius: 0.11,
            inner: Rgba::CORAL.with_alpha(180),
            outer: Rgba::CORAL.with_alpha(0),
        });
        c.push(DrawCmd::Circle {
            center: p,
            radius: 0.024,
            fill: Rgba::CORAL,
        });
        c.push(DrawCmd::Ring {
            center: p,
            radius: 0.058,
            stroke_width: 0.008,
            color: Rgba::GOLD,
        });
    }
    c
}

/// Render a 1280x720 offscreen depth heatmap (Turbo colormap, 0 = black) with ROI quad, presences & hits.
pub fn render_depth_heatmap_screenshot(
    depth: &DepthFrame,
    homography: Option<&Homography>,
    hits: &[HitEvent],
    presences: &[TrackedPresence],
    out_w: u32,
    out_h: u32,
) -> RgbaImage {
    let mut img = RgbaImage::new(out_w, out_h, Rgba(12, 16, 26, 255));
    let fw = depth.width as usize;
    let fh = depth.height as usize;

    // Blit nearest-neighbor scaled Turbo heatmap into output image.
    for y in 0..out_h as usize {
        let sy = (y * fh) / out_h as usize;
        for x in 0..out_w as usize {
            let sx = (x * fw) / out_w as usize;
            let z = depth.data_mm[sy * fw + sx];
            let c = if z == 0 {
                Rgba::BLACK
            } else {
                let t = ((z as f32 - 1400.0) / 2400.0).clamp(0.0, 1.0);
                let [r, g, b] = turbo_colormap(1.0 - t);
                Rgba(r, g, b, 255)
            };
            img.blend_pixel(x as i32, y as i32, c);
        }
    }

    // Overlay ROI quad, presences, hits, and header via a transparent GameCanvas.
    let aspect = out_w as f32 / out_h as f32;
    let mut overlay = GameCanvas::new(aspect);
    let px_to_canvas = |px: [f32; 2]| -> [f32; 2] {
        [
            (px[0] / depth.width as f32) * aspect,
            px[1] / depth.height as f32,
        ]
    };

    if let Some(hom) = homography {
        let q = hom.source_quad();
        for i in 0..4 {
            overlay.push(DrawCmd::Line {
                a: px_to_canvas(q[i]),
                b: px_to_canvas(q[(i + 1) % 4]),
                width: 0.007,
                color: Rgba::CYAN,
            });
            overlay.push(DrawCmd::Circle {
                center: px_to_canvas(q[i]),
                radius: 0.012,
                fill: Rgba::GOLD,
            });
        }
    }

    for pr in presences {
        let p = px_to_canvas(pr.raw_pos_px);
        overlay.push(DrawCmd::Ring {
            center: p,
            radius: 0.032,
            stroke_width: 0.006,
            color: Rgba::LIME,
        });
    }
    for hit in hits {
        let p = px_to_canvas(hit.raw_pos_px);
        overlay.push(DrawCmd::Circle {
            center: p,
            radius: 0.018,
            fill: Rgba::CORAL,
        });
        overlay.push(DrawCmd::Ring {
            center: p,
            radius: 0.042,
            stroke_width: 0.006,
            color: Rgba::WHITE,
        });
    }

    overlay.push(DrawCmd::RoundedRect {
        rect: [0.02, 0.02, aspect - 0.04, 0.072],
        corner_radius: 0.015,
        fill: Rgba(10, 14, 28, 225),
        stroke: Some((0.003, Rgba::CYAN)),
    });
    overlay.push(DrawCmd::Text {
        pos: [aspect * 0.5, 0.042],
        text: format!(
            "DEPTH HEATMAP (TURBO, 0=BLACK)  {}X{}  ROI=CYAN  HITS({})  TRACKS({})",
            depth.width,
            depth.height,
            hits.len(),
            presences.len()
        ),
        size: 0.022,
        color: Rgba::WHITE,
        align: TextAlign::Center,
    });

    arcade_core::rasterize_canvas_onto(&mut img, &overlay);
    img
}
