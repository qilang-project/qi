//! egui 画布层 —— 用 egui painter 自绘图元（矩形/圆/线/文本）
//!
//! 用 egui 的
//! `allocate_painter` 在 immediate mode 帧里划出一块定尺寸自绘区，图元通过
//! `egui::Painter` 直接画到软件光栅缓冲上。坐标为**画布局部坐标**（左上角 0,0），
//! 内部自动加上画布在窗口中的偏移。
//!
//! ## 用法（帧循环内）
//! ```text
//! 画布开始("场景", 640, 360)
//!   画布矩形(0, 0, 640, 56, 36, 42, 58)
//!   画布圆(320, 180, 28, 255, 184, 76)
//!   画布线(0, 300, 640, 300, 2, 120, 120, 120)
//!   画布文本(20, 14, "标题", 18, 235, 238, 245)
//!   如果 (画布点击() == 1) { ... 画布鼠标X() / 画布鼠标Y() ... }
//! 画布结束()
//! ```
//! 帧循环天然驱动动画：每帧重画即可，无需定时器。

use crate::egui_app::{canvas_begin, canvas_end, cstr, with_top_canvas};
use egui::{Align2, Color32, FontId, Stroke};
use std::os::raw::c_char;

/// 画布开始(id, 宽, 高)：在当前 Ui 占一块定尺寸自绘区。id 目前仅作语义标注。
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_begin_impl(_id: *const c_char, width: i64, height: i64) {
    canvas_begin(width as f32, height as f32);
}

/// 画布结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_end_impl() {
    canvas_end();
}

/// 画布矩形(x, y, 宽, 高, r, g, b)：填充矩形，坐标为画布局部坐标
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_rect_impl(
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    r: i64,
    g: i64,
    b: i64,
) {
    with_top_canvas(|c| {
        let min = c.offset + egui::vec2(x as f32, y as f32);
        let rect = egui::Rect::from_min_size(min, egui::vec2(w.max(0) as f32, h.max(0) as f32));
        c.painter
            .rect_filled(rect, 0.0, Color32::from_rgb(r as u8, g as u8, b as u8));
    });
}

/// 画布圆(x, y, 半径, r, g, b)：填充圆，(x,y) 为圆心的画布局部坐标
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_circle_impl(
    x: i64,
    y: i64,
    radius: i64,
    r: i64,
    g: i64,
    b: i64,
) {
    with_top_canvas(|c| {
        let center = c.offset + egui::vec2(x as f32, y as f32);
        c.painter.circle_filled(
            center,
            radius.max(0) as f32,
            Color32::from_rgb(r as u8, g as u8, b as u8),
        );
    });
}

/// 画布线(x1, y1, x2, y2, 粗, r, g, b)：线段，端点为画布局部坐标
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_line_impl(
    x1: i64,
    y1: i64,
    x2: i64,
    y2: i64,
    width: i64,
    r: i64,
    g: i64,
    b: i64,
) {
    with_top_canvas(|c| {
        let p1 = c.offset + egui::vec2(x1 as f32, y1 as f32);
        let p2 = c.offset + egui::vec2(x2 as f32, y2 as f32);
        let stroke = Stroke::new(
            (width.max(1) as f32).max(0.5),
            Color32::from_rgb(r as u8, g as u8, b as u8),
        );
        c.painter.line_segment([p1, p2], stroke);
    });
}

/// 画布文本(x, y, 文本, 字号, r, g, b)：左上对齐绘制文本，(x,y) 为局部坐标
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_text_impl(
    x: i64,
    y: i64,
    text: *const c_char,
    size: i64,
    r: i64,
    g: i64,
    b: i64,
) {
    let s = cstr(text);
    with_top_canvas(|c| {
        let pos = c.offset + egui::vec2(x as f32, y as f32);
        c.painter.text(
            pos,
            Align2::LEFT_TOP,
            s,
            FontId::proportional((size.max(1) as f32).max(4.0)),
            Color32::from_rgb(r as u8, g as u8, b as u8),
        );
    });
}

/// 画布点击() → 整数：本帧画布是否被点击（1/0）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_clicked_impl() -> i64 {
    with_top_canvas(|c| if c.response.clicked() { 1 } else { 0 }).unwrap_or(0)
}

/// 画布鼠标X() → 整数：鼠标在画布内的局部 X（无悬停返回 -1）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_mouse_x_impl() -> i64 {
    with_top_canvas(|c| match c.response.hover_pos() {
        Some(p) => (p.x - c.offset.x) as i64,
        None => -1,
    })
    .unwrap_or(-1)
}

/// 画布鼠标Y() → 整数：鼠标在画布内的局部 Y（无悬停返回 -1）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_mouse_y_impl() -> i64 {
    with_top_canvas(|c| match c.response.hover_pos() {
        Some(p) => (p.y - c.offset.y) as i64,
        None => -1,
    })
    .unwrap_or(-1)
}

// ============================================================================
// 画布进阶原语（RGBA 透明 / 圆角 / 描边 / 多边形 / 折线 / 贝塞尔 / 交互）
// ============================================================================

fn rgba(r: i64, g: i64, b: i64, a: i64) -> Color32 {
    Color32::from_rgba_unmultiplied(
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
        a.clamp(0, 255) as u8,
    )
}

fn parse_points(csv: &str, offset: egui::Pos2) -> Vec<egui::Pos2> {
    let nums: Vec<f32> = csv
        .split([',', ';', ' '])
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    nums.as_chunks::<2>()
        .0
        .iter()
        .map(|&[x, y]| offset + egui::vec2(x, y))
        .collect()
}

/// 画布圆角矩形(x, y, 宽, 高, 圆角, r, g, b, a)：带透明度的圆角填充矩形
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_rounded_rect_impl(
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    radius: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    with_top_canvas(|c| {
        let min = c.offset + egui::vec2(x as f32, y as f32);
        let rect = egui::Rect::from_min_size(min, egui::vec2(w.max(0) as f32, h.max(0) as f32));
        c.painter
            .rect_filled(rect, radius.max(0) as f32, rgba(r, g, b, a));
    });
}

/// 画布矩形框(x, y, 宽, 高, 圆角, 线宽, r, g, b, a)：圆角描边矩形
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_rect_stroke_impl(
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    radius: i64,
    stroke_w: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    with_top_canvas(|c| {
        let min = c.offset + egui::vec2(x as f32, y as f32);
        let rect = egui::Rect::from_min_size(min, egui::vec2(w.max(0) as f32, h.max(0) as f32));
        let stroke = Stroke::new((stroke_w.max(1) as f32).max(0.5), rgba(r, g, b, a));
        c.painter
            .rect_stroke(rect, radius.max(0) as f32, stroke, egui::StrokeKind::Middle);
    });
}

/// 画布透明圆(x, y, 半径, r, g, b, a)：带透明度的填充圆
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_circle_rgba_impl(
    x: i64,
    y: i64,
    radius: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    with_top_canvas(|c| {
        let center = c.offset + egui::vec2(x as f32, y as f32);
        c.painter
            .circle_filled(center, radius.max(0) as f32, rgba(r, g, b, a));
    });
}

/// 画布圆环(x, y, 半径, 线宽, r, g, b, a)：描边空心圆
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_circle_stroke_impl(
    x: i64,
    y: i64,
    radius: i64,
    stroke_w: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    with_top_canvas(|c| {
        let center = c.offset + egui::vec2(x as f32, y as f32);
        let stroke = Stroke::new((stroke_w.max(1) as f32).max(0.5), rgba(r, g, b, a));
        c.painter
            .circle_stroke(center, radius.max(0) as f32, stroke);
    });
}

/// 画布透明线(x1, y1, x2, y2, 粗, r, g, b, a)：带透明度的线段
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_line_rgba_impl(
    x1: i64,
    y1: i64,
    x2: i64,
    y2: i64,
    width: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    with_top_canvas(|c| {
        let p1 = c.offset + egui::vec2(x1 as f32, y1 as f32);
        let p2 = c.offset + egui::vec2(x2 as f32, y2 as f32);
        let stroke = Stroke::new((width.max(1) as f32).max(0.5), rgba(r, g, b, a));
        c.painter.line_segment([p1, p2], stroke);
    });
}

/// 画布多边形(点坐标CSV, 填r, 填g, 填b, 填a, 边宽, 边r, 边g, 边b, 边a)：
/// 点坐标按 "x1,y1,x2,y2,..." 传入（至少 3 个点）
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_polygon_impl(
    points_csv: *const c_char,
    fr: i64,
    fg: i64,
    fb: i64,
    fa: i64,
    stroke_w: i64,
    sr: i64,
    sg: i64,
    sb: i64,
    sa: i64,
) {
    let csv = cstr(points_csv);
    with_top_canvas(|c| {
        let pts = parse_points(&csv, c.offset);
        if pts.len() < 3 {
            return;
        }
        let fill = if fa > 0 {
            rgba(fr, fg, fb, fa)
        } else {
            Color32::TRANSPARENT
        };
        let stroke = if stroke_w > 0 && sa > 0 {
            Stroke::new(stroke_w as f32, rgba(sr, sg, sb, sa))
        } else {
            Stroke::NONE
        };
        c.painter
            .add(egui::Shape::convex_polygon(pts, fill, stroke));
    });
}

/// 画布折线(点坐标CSV, 线宽, r, g, b, a)：开放多段折线
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_polyline_impl(
    points_csv: *const c_char,
    width: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    let csv = cstr(points_csv);
    with_top_canvas(|c| {
        let pts = parse_points(&csv, c.offset);
        if pts.len() < 2 {
            return;
        }
        let stroke = Stroke::new((width.max(1) as f32).max(0.5), rgba(r, g, b, a));
        c.painter.add(egui::Shape::line(pts, stroke));
    });
}

/// 画布贝塞尔(x0, y0, cx1, cy1, cx2, cy2, x3, y3, 线宽, r, g, b, a)：三次贝塞尔曲线
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_bezier_impl(
    x0: i64,
    y0: i64,
    cx1: i64,
    cy1: i64,
    cx2: i64,
    cy2: i64,
    x3: i64,
    y3: i64,
    width: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    with_top_canvas(|c| {
        let pts = [
            c.offset + egui::vec2(x0 as f32, y0 as f32),
            c.offset + egui::vec2(cx1 as f32, cy1 as f32),
            c.offset + egui::vec2(cx2 as f32, cy2 as f32),
            c.offset + egui::vec2(x3 as f32, y3 as f32),
        ];
        let stroke = Stroke::new((width.max(1) as f32).max(0.5), rgba(r, g, b, a));
        c.painter.add(egui::Shape::CubicBezier(
            egui::epaint::CubicBezierShape::from_points_stroke(
                pts,
                false,
                Color32::TRANSPARENT,
                stroke,
            ),
        ));
    });
}

/// 画布按下() → 整数：鼠标左键当前在画布上按住/拖拽中（1/0）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_mouse_down_impl() -> i64 {
    with_top_canvas(|c| i64::from(c.response.is_pointer_button_down_on() || c.response.dragged()))
        .unwrap_or(0)
}

/// 画布右键点击() → 整数：本帧鼠标右键点击画布（1/0）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_right_clicked_impl() -> i64 {
    with_top_canvas(|c| i64::from(c.response.secondary_clicked())).unwrap_or(0)
}

/// 画布滚轮() → 整数：鼠标悬停画布时的垂直滚轮增量（向上正、向下负，无滚动 0）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_scroll_delta_impl() -> i64 {
    with_top_canvas(|c| {
        if c.response.hovered() {
            c.response
                .ctx
                .input(|i| i.smooth_scroll_delta.y.round() as i64)
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 画布拖拽X() → 整数：本帧在画布上的水平拖拽位移（像素）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_drag_x_impl() -> i64 {
    with_top_canvas(|c| {
        if c.response.dragged() {
            c.response.drag_delta().x.round() as i64
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 画布拖拽Y() → 整数：本帧在画布上的垂直拖拽位移（像素）
#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_drag_y_impl() -> i64 {
    with_top_canvas(|c| {
        if c.response.dragged() {
            c.response.drag_delta().y.round() as i64
        } else {
            0
        }
    })
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egui_app::run_headless_frame;
    use std::ffi::CString;

    #[test]
    fn advanced_canvas_shapes_rasterize_cleanly() {
        let frame = run_headless_frame(|| {
            let id = CString::new("adv").unwrap();
            let poly = CString::new("10,10,90,10,50,80").unwrap();
            let line = CString::new("10,90,40,120,90,100").unwrap();
            qi_gui_egui_canvas_begin_impl(id.as_ptr(), 240, 180);
            qi_gui_egui_canvas_rounded_rect_impl(5, 5, 100, 50, 8, 40, 120, 220, 180);
            qi_gui_egui_canvas_rect_stroke_impl(5, 5, 100, 50, 8, 2, 20, 40, 80, 255);
            qi_gui_egui_canvas_circle_rgba_impl(160, 40, 24, 240, 80, 60, 160);
            qi_gui_egui_canvas_circle_stroke_impl(160, 40, 24, 2, 180, 30, 30, 255);
            qi_gui_egui_canvas_line_rgba_impl(10, 150, 220, 150, 3, 20, 160, 80, 200);
            qi_gui_egui_canvas_polygon_impl(poly.as_ptr(), 255, 200, 0, 150, 2, 100, 80, 0, 255);
            qi_gui_egui_canvas_polyline_impl(line.as_ptr(), 2, 90, 60, 200, 255);
            qi_gui_egui_canvas_bezier_impl(
                20, 160, 80, 100, 160, 170, 220, 110, 2, 200, 40, 160, 255,
            );
            assert_eq!(qi_gui_egui_canvas_mouse_down_impl(), 0);
            assert_eq!(qi_gui_egui_canvas_right_clicked_impl(), 0);
            assert_eq!(qi_gui_egui_canvas_scroll_delta_impl(), 0);
            assert_eq!(qi_gui_egui_canvas_drag_x_impl(), 0);
            assert_eq!(qi_gui_egui_canvas_drag_y_impl(), 0);
            qi_gui_egui_canvas_end_impl();
        });
        assert!(!frame.shapes.is_empty());
        let pixels = frame.rasterize(300, 240, [255, 255, 255]);
        assert!(pixels.iter().any(|&p| p != 0x00FFFFFF));
    }
}
