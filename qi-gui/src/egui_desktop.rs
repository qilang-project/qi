//! egui 桌面交互原语层：停靠面板 / 模态弹窗 / 右键菜单 / 密码框 / 颜色选择 / 禁用态 / 轻提示 / 网格
//!
//! 为完整桌面应用提供基础交互容器与控件，全部构建在 `egui_app::FRAME` 单帧栈上，
//! 无需额外 GPU/WebView 依赖，支持无头单测（`run_headless_frame`）。

use crate::egui_app::{
    cstr, replace_root_ui, ret_str, with_ctx, with_top_ui, Container, PanelSide, FRAME,
};
use crate::egui_editor::{mix, unpack_rgb};
use egui::{
    pos2, vec2, Align, Color32, CursorIcon, FontId, Id, LayerId, Layout, Order, Pos2, Rect, Sense,
    Shape, Stroke, StrokeKind, UiBuilder,
};
use std::cell::RefCell;
use std::os::raw::c_char;
use std::time::{Duration, Instant};

// ============================================================================
// 轻提示气泡（Toast）：一次触发、自动消隐，由 帧结束 自动绘制在最顶层
// ============================================================================

struct ToastItem {
    text: String,
    expires: Instant,
}

thread_local! {
    static TOASTS: RefCell<Vec<ToastItem>> = const { RefCell::new(Vec::new()) };
}

/// 弹出轻提示(文本, 持续毫秒)：触发一条底部居中的自动消隐气泡提示
#[no_mangle]
pub extern "C" fn qi_gui_egui_toast_push_impl(text: *const c_char, duration_ms: i64) {
    let text = cstr(text);
    if text.is_empty() {
        return;
    }
    let ms = duration_ms.clamp(300, 30_000) as u64;
    let expires = Instant::now() + Duration::from_millis(ms);
    TOASTS.with(|list| {
        let mut list = list.borrow_mut();
        list.push(ToastItem { text, expires });
        if list.len() > 5 {
            let excess = list.len() - 5;
            list.drain(..excess);
        }
    });
}

/// 帧结束前调用：清理已过期提示并绘制活跃提示。返回是否仍有活跃提示。
pub(crate) fn render_toasts(ctx: &egui::Context) -> bool {
    let now = Instant::now();
    let active: Vec<String> = TOASTS.with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|item| item.expires > now);
        list.iter().map(|item| item.text.clone()).collect()
    });
    if active.is_empty() {
        return false;
    }
    let screen = ctx.content_rect();
    let layer_id = LayerId::new(Order::Tooltip, Id::unique("qi_toasts"));
    let painter = ctx.layer_painter(layer_id);
    let font = FontId::proportional(13.5);
    let mut bottom_y = screen.max.y - 24.0;
    for text in active.iter().rev() {
        let galley = painter.layout_no_wrap(text.clone(), font.clone(), Color32::WHITE);
        let pad = vec2(16.0, 8.0);
        let size = galley.size() + pad * 2.0;
        let min = pos2(screen.center().x - size.x * 0.5, bottom_y - size.y);
        let rect = Rect::from_min_size(min, size);
        painter.rect_filled(rect, 8.0, Color32::from_rgba_unmultiplied(24, 28, 36, 232));
        painter.rect_stroke(
            rect,
            8.0,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
            StrokeKind::Inside,
        );
        painter.galley(min + pad, galley, Color32::WHITE);
        bottom_y = min.y - 8.0;
    }
    true
}

// ============================================================================
// 停靠面板：顶栏 / 底栏 / 左栏（可调宽） / 右栏（可调宽）
// ============================================================================

fn panel_begin(side: PanelSide, id_str: &str, size_px: i64, resizable: bool) {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let rem = frame.remaining_rect;
        if rem.width() <= 1.0 || rem.height() <= 1.0 {
            return;
        }
        let ctx = frame.ctx.clone();
        let visuals = ctx.global_style().visuals.clone();
        let bg = visuals.faint_bg_color;
        let border_color = visuals.widgets.noninteractive.bg_stroke.color;
        let pid = Id::unique(("qi_panel", side as u8, id_str));

        let rect = match side {
            PanelSide::Top => {
                let h = (size_px.max(24) as f32).min(rem.height());
                let r = Rect::from_min_size(rem.min, vec2(rem.width(), h));
                frame.remaining_rect.min.y = (rem.min.y + h).min(rem.max.y);
                r
            }
            PanelSide::Bottom => {
                let h = (size_px.max(20) as f32).min(rem.height());
                let y = (rem.max.y - h).max(rem.min.y);
                let r = Rect::from_min_size(pos2(rem.min.x, y), vec2(rem.width(), rem.max.y - y));
                frame.remaining_rect.max.y = y;
                r
            }
            PanelSide::Left => {
                let default_w = size_px.clamp(60, 800) as f32;
                let mut w: f32 = if resizable {
                    ctx.data_mut(|d| *d.get_persisted_mut_or(pid, default_w))
                } else {
                    default_w
                };
                w = w.clamp(60.0, (rem.width() - 80.0).max(60.0));
                if resizable {
                    let handle = Rect::from_center_size(
                        pos2(rem.min.x + w, rem.center().y),
                        vec2(6.0, rem.height()),
                    );
                    let handle_layer = LayerId::new(Order::Middle, pid.with("resize_layer"));
                    let handle_ui = egui::Ui::new(
                        ctx.clone(),
                        pid.with("resize_ui"),
                        UiBuilder::new().layer_id(handle_layer).max_rect(handle),
                    );
                    let resp = handle_ui.interact(handle, pid.with("resize"), Sense::drag());
                    if resp.hovered() || resp.dragged() {
                        ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    if resp.dragged() {
                        w = (w + resp.drag_delta().x).clamp(60.0, (rem.width() - 80.0).max(60.0));
                        ctx.data_mut(|d| d.insert_persisted(pid, w));
                    }
                }
                let r = Rect::from_min_size(rem.min, vec2(w, rem.height()));
                frame.remaining_rect.min.x = (rem.min.x + w).min(rem.max.x);
                r
            }
            PanelSide::Right => {
                let default_w = size_px.clamp(60, 800) as f32;
                let mut w: f32 = if resizable {
                    ctx.data_mut(|d| *d.get_persisted_mut_or(pid, default_w))
                } else {
                    default_w
                };
                w = w.clamp(60.0, (rem.width() - 80.0).max(60.0));
                if resizable {
                    let handle = Rect::from_center_size(
                        pos2(rem.max.x - w, rem.center().y),
                        vec2(6.0, rem.height()),
                    );
                    let handle_layer = LayerId::new(Order::Middle, pid.with("resize_layer"));
                    let handle_ui = egui::Ui::new(
                        ctx.clone(),
                        pid.with("resize_ui"),
                        UiBuilder::new().layer_id(handle_layer).max_rect(handle),
                    );
                    let resp = handle_ui.interact(handle, pid.with("resize"), Sense::drag());
                    if resp.hovered() || resp.dragged() {
                        ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    if resp.dragged() {
                        w = (w - resp.drag_delta().x).clamp(60.0, (rem.width() - 80.0).max(60.0));
                        ctx.data_mut(|d| d.insert_persisted(pid, w));
                    }
                }
                let x = (rem.max.x - w).max(rem.min.x);
                let r = Rect::from_min_size(pos2(x, rem.min.y), vec2(rem.max.x - x, rem.height()));
                frame.remaining_rect.max.x = x;
                r
            }
        };

        let layer_id = LayerId::background();
        let bg_slot = (ctx.layer_painter(layer_id).add(Shape::Noop), bg);
        let inner = rect.shrink2(vec2(8.0, 6.0));
        let mut child = egui::Ui::new(
            ctx,
            pid.with("content"),
            UiBuilder::new()
                .layer_id(layer_id)
                .max_rect(inner)
                .layout(Layout::top_down(Align::Min)),
        );
        child.set_clip_rect(rect);
        frame.ui_stack.push(Box::into_raw(Box::new(child)));
        frame.containers.push(Container::Panel {
            side,
            rect,
            bg_slot,
            border_color,
            layer_id,
        });
    });
}

fn panel_end(expected: PanelSide) {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(Container::Panel {
            side,
            rect,
            bg_slot: (slot, bg),
            border_color,
            layer_id,
        }) = frame.containers.pop()
        else {
            return;
        };
        if side != expected {
            return;
        }
        if frame.ui_stack.len() > 1 {
            let child = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
            drop(child);
        }
        let painter = frame.ctx.layer_painter(layer_id);
        painter.set(slot, Shape::rect_filled(rect, 0.0, bg));
        let stroke = Stroke::new(1.0, border_color);
        match side {
            PanelSide::Top => {
                painter.line_segment([pos2(rect.min.x, rect.max.y), rect.max], stroke)
            }
            PanelSide::Bottom => {
                painter.line_segment([rect.min, pos2(rect.max.x, rect.min.y)], stroke)
            }
            PanelSide::Left => {
                painter.line_segment([pos2(rect.max.x, rect.min.y), rect.max], stroke)
            }
            PanelSide::Right => {
                painter.line_segment([rect.min, pos2(rect.min.x, rect.max.y)], stroke)
            }
        };
        // 重建根 Ui，使后续主工作区落在剩余矩形内
        replace_root_ui(frame);
    });
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_top_begin_impl(height: i64) {
    panel_begin(PanelSide::Top, "top", height, false);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_top_end_impl() {
    panel_end(PanelSide::Top);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_bottom_begin_impl(height: i64) {
    panel_begin(PanelSide::Bottom, "bottom", height, false);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_bottom_end_impl() {
    panel_end(PanelSide::Bottom);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_left_begin_impl(id: *const c_char, width: i64, resizable: i64) {
    panel_begin(PanelSide::Left, &cstr(id), width, resizable != 0);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_left_end_impl() {
    panel_end(PanelSide::Left);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_right_begin_impl(
    id: *const c_char,
    width: i64,
    resizable: i64,
) {
    panel_begin(PanelSide::Right, &cstr(id), width, resizable != 0);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_right_end_impl() {
    panel_end(PanelSide::Right);
}

// ============================================================================
// 真模态弹窗：半透明遮罩拦截背景输入 + 居中卡片 + Esc / 点击遮罩 / × 请求关闭
// ============================================================================

/// 弹窗开始(id, 标题, 宽, 高) → 1 表示用户本帧请求关闭（点遮罩/×/按Esc），0 保持打开。
/// 总是压入弹窗 Ui，必须与 弹窗结束() 配对。高度 <=0 表示随内容自适应。
#[no_mangle]
pub extern "C" fn qi_gui_egui_modal_begin_impl(
    id: *const c_char,
    title: *const c_char,
    width: i64,
    height: i64,
) -> i64 {
    let id_str = cstr(id);
    let title_str = cstr(title);
    let mut close_req = 0i64;

    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let ctx = frame.ctx.clone();
        let screen = ctx.content_rect();
        let modal_id = Id::unique(("qi_modal", &id_str));

        // 1. 全屏半透明遮罩（Order::Middle），拦截所有背景点击与悬停
        let scrim_layer = LayerId::new(Order::Middle, modal_id.with("scrim_layer"));
        let scrim_painter = ctx.layer_painter(scrim_layer);
        scrim_painter.rect_filled(screen, 0.0, Color32::from_black_alpha(120));
        let mut scrim_ui = egui::Ui::new(
            ctx.clone(),
            modal_id.with("scrim_ui"),
            UiBuilder::new().layer_id(scrim_layer).max_rect(screen),
        );
        let scrim_resp = scrim_ui.allocate_rect(screen, Sense::click());
        if scrim_resp.clicked() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close_req = 1;
        }

        // 2. 前景居中卡片（Order::Foreground）
        let w = (width.max(240) as f32).min((screen.width() - 32.0).max(240.0));
        let fixed_h = height > 0;
        let est_h = if fixed_h {
            (height.max(120) as f32).min((screen.height() - 32.0).max(120.0))
        } else {
            ctx.data(|d| d.get_temp::<f32>(modal_id.with("last_h")).unwrap_or(200.0))
                .min((screen.height() - 32.0).max(120.0))
        };
        let outer = Rect::from_center_size(screen.center(), vec2(w, est_h));
        let fg_layer = LayerId::new(Order::Foreground, modal_id.with("fg_layer"));
        let fg_painter = ctx.layer_painter(fg_layer);
        let visuals = ctx.global_style().visuals.clone();
        let bg = visuals.window_fill;
        let border = visuals.window_stroke.color;
        let text_color = visuals.text_color();

        let bg_slot = fg_painter.add(Shape::Noop);
        let border_slot = fg_painter.add(Shape::Noop);

        // 标题栏 + 关闭按钮 ×
        let pad = 16.0;
        let title_h = 38.0;
        let title_rect = Rect::from_min_size(outer.min, vec2(outer.width(), title_h));
        let mut title_ui = egui::Ui::new(
            ctx.clone(),
            modal_id.with("title_ui"),
            UiBuilder::new()
                .layer_id(fg_layer)
                .max_rect(title_rect.shrink2(vec2(pad, 6.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        title_ui.label(
            egui::RichText::new(&title_str)
                .strong()
                .size(15.0)
                .color(text_color),
        );
        title_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("×").clicked() {
                close_req = 1;
            }
        });
        fg_painter.line_segment(
            [
                pos2(outer.min.x, outer.min.y + title_h),
                pos2(outer.max.x, outer.min.y + title_h),
            ],
            Stroke::new(1.0, border),
        );

        let body_max_h = if fixed_h {
            (est_h - title_h - pad * 2.0).max(20.0)
        } else {
            (screen.height() - 64.0 - title_h - pad * 2.0).max(60.0)
        };
        let body_rect = Rect::from_min_size(
            pos2(outer.min.x + pad, outer.min.y + title_h + pad * 0.75),
            vec2((outer.width() - pad * 2.0).max(40.0), body_max_h),
        );
        let mut body_ui = egui::Ui::new(
            ctx,
            modal_id.with("body_ui"),
            UiBuilder::new()
                .layer_id(fg_layer)
                .max_rect(body_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        body_ui.set_clip_rect(body_rect.expand(2.0));
        frame.ui_stack.push(Box::into_raw(Box::new(body_ui)));
        frame.containers.push(Container::Modal {
            outer,
            title_h,
            pad,
            fixed_h,
            bg_slot,
            border_slot,
            bg,
            border,
            layer_id: fg_layer,
        });
    });

    close_req
}

/// 弹窗结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_modal_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(Container::Modal {
            outer,
            title_h,
            pad,
            fixed_h,
            bg_slot,
            border_slot,
            bg,
            border,
            layer_id,
        }) = frame.containers.pop()
        else {
            return;
        };
        let mut final_rect = outer;
        if frame.ui_stack.len() > 1 {
            let child = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
            if !fixed_h {
                let needed_h = (child.min_rect().height() + title_h + pad * 1.75).max(110.0);
                final_rect.max.y = final_rect.min.y + needed_h;
                frame
                    .ctx
                    .data_mut(|d| d.insert_temp(layer_id.id.with("last_h"), needed_h));
            }
            drop(child);
        }
        let painter = frame.ctx.layer_painter(layer_id);
        painter.set(bg_slot, Shape::rect_filled(final_rect, 10.0, bg));
        painter.set(
            border_slot,
            Shape::rect_stroke(
                final_rect,
                10.0,
                Stroke::new(1.0, border),
                StrokeKind::Outside,
            ),
        );
    });
}

// ============================================================================
// 右键上下文菜单：右键区域绑定 + 浮动菜单层
// ============================================================================

fn ctx_menu_id(id: &str) -> Id {
    Id::unique(("qi_ctx_menu", id))
}

/// 右键区域开始(id)：包裹任意控件，右键点击该区域即弹出对应 id 的右键菜单
#[no_mangle]
pub extern "C" fn qi_gui_egui_context_area_begin_impl(id: *const c_char) {
    let mid = ctx_menu_id(&cstr(id));
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(&parent_ptr) = frame.ui_stack.last() else {
            return;
        };
        let parent = unsafe { &mut *parent_ptr };
        let start_min = parent.cursor().min;
        frame
            .containers
            .push(Container::ContextArea { id: mid, start_min });
    });
}

/// 右键区域结束()：计算包裹区矩形，检测本帧鼠标右键点击并记录弹出位置
#[no_mangle]
pub extern "C" fn qi_gui_egui_context_area_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(Container::ContextArea { id, start_min }) = frame.containers.pop() else {
            return;
        };
        let Some(&parent_ptr) = frame.ui_stack.last() else {
            return;
        };
        let parent = unsafe { &*parent_ptr };
        let end_max = parent.min_rect().max;
        let rect = Rect::from_min_max(
            start_min,
            pos2(
                end_max.x.max(start_min.x + 1.0),
                end_max.y.max(start_min.y + 1.0),
            ),
        );
        let right_click_pos = frame.ctx.input(|i| {
            if i.pointer.secondary_clicked() {
                i.pointer.interact_pos().filter(|p| rect.contains(*p))
            } else {
                None
            }
        });
        if let Some(pos) = right_click_pos {
            frame.ctx.data_mut(|d| d.insert_temp(id, pos));
        }
    });
}

/// 打开右键菜单(id)：在当前鼠标位置手动打开右键菜单（配合画布右键点击等场景）
#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_open_impl(id: *const c_char) {
    let mid = ctx_menu_id(&cstr(id));
    with_ctx(|ctx| {
        let pos = ctx
            .input(|i| i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()))
            .unwrap_or_else(|| ctx.content_rect().center());
        ctx.data_mut(|d| d.insert_temp(mid, pos));
    });
}

/// 右键菜单开始(id) → 1 菜单已打开（需调用 右键菜单结束），0 未打开
#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_begin_impl(id: *const c_char) -> i64 {
    let mid = ctx_menu_id(&cstr(id));
    let mut opened = 0i64;
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(raw_pos) = frame.ctx.data(|d| d.get_temp::<Pos2>(mid)) else {
            return;
        };
        let screen = frame.ctx.content_rect();
        let menu_w = 180.0f32;
        let pos = pos2(
            raw_pos
                .x
                .min((screen.max.x - menu_w - 8.0).max(screen.min.x)),
            raw_pos.y.min((screen.max.y - 140.0).max(screen.min.y)),
        );
        let fg_layer = LayerId::new(Order::Foreground, mid.with("layer"));
        let painter = frame.ctx.layer_painter(fg_layer);
        let visuals = frame.ctx.global_style().visuals.clone();
        let bg = visuals.window_fill;
        let border = visuals.window_stroke.color;
        let bg_slot = painter.add(Shape::Noop);
        let border_slot = painter.add(Shape::Noop);

        let inner_rect = Rect::from_min_size(pos + vec2(6.0, 6.0), vec2(menu_w - 12.0, 400.0));
        let menu_ui = egui::Ui::new(
            frame.ctx.clone(),
            mid.with("ui"),
            UiBuilder::new()
                .layer_id(fg_layer)
                .max_rect(inner_rect)
                .layout(Layout::top_down_justified(Align::Min)),
        );
        frame.ui_stack.push(Box::into_raw(Box::new(menu_ui)));
        frame.containers.push(Container::ContextMenu {
            id: mid,
            pos,
            bg_slot,
            border_slot,
            bg,
            border,
            layer_id: fg_layer,
        });
        opened = 1;
    });
    opened
}

/// 右键菜单项(文本) → 1 被点击（并自动关闭菜单），0 未点
#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_item_impl(text: *const c_char) -> i64 {
    let label = cstr(text);
    let clicked = with_top_ui(|ui| ui.selectable_label(false, label).clicked()).unwrap_or(false);
    if clicked {
        FRAME.with(|fr| {
            let b = fr.borrow();
            if let Some(frame) = b.as_ref() {
                for c in frame.containers.iter().rev() {
                    if let Container::ContextMenu { id, .. } = c {
                        frame.ctx.data_mut(|d| d.remove::<Pos2>(*id));
                        break;
                    }
                }
            }
        });
        1
    } else {
        0
    }
}

/// 右键菜单分隔线()
#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_separator_impl() {
    with_top_ui(|ui| {
        ui.separator();
    });
}

/// 右键菜单结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(Container::ContextMenu {
            id,
            pos,
            bg_slot,
            border_slot,
            bg,
            border,
            layer_id,
        }) = frame.containers.pop()
        else {
            return;
        };
        let mut outer = Rect::from_min_size(pos, vec2(180.0, 32.0));
        if frame.ui_stack.len() > 1 {
            let child = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
            let used = child.min_rect();
            outer = Rect::from_min_max(pos, used.max + vec2(6.0, 6.0));
            drop(child);
        }
        let painter = frame.ctx.layer_painter(layer_id);
        painter.set(bg_slot, Shape::rect_filled(outer, 6.0, bg));
        painter.set(
            border_slot,
            Shape::rect_stroke(outer, 6.0, Stroke::new(1.0, border), StrokeKind::Outside),
        );
        // 点菜单外部或按 Esc 自动关闭
        let dismiss = frame.ctx.input(|i| {
            if i.key_pressed(egui::Key::Escape) {
                return true;
            }
            if i.pointer.primary_clicked() {
                return i.pointer.interact_pos().is_some_and(|p| !outer.contains(p));
            }
            false
        });
        if dismiss {
            frame.ctx.data_mut(|d| d.remove::<Pos2>(id));
        }
    });
}

// ============================================================================
// 桌面常用控件：密码框 / 占位提示输入框 / 颜色选择器 / 禁用态 / 网格
// ============================================================================

/// 密码框(id, 当前值) → 新值（掩码显示）
#[no_mangle]
pub extern "C" fn qi_gui_egui_password_edit_impl(
    id: *const c_char,
    value: *const c_char,
) -> *const c_char {
    let id = cstr(id);
    let mut buf = cstr(value);
    with_top_ui(|ui| {
        let w = if ui.layout().main_dir().is_horizontal() {
            (ui.available_width() - 96.0).clamp(140.0, 320.0)
        } else {
            f32::INFINITY
        };
        ui.add(
            egui::TextEdit::singleline(&mut buf)
                .id(Id::unique(("qi_pwd", id)))
                .password(true)
                .desired_width(w),
        );
    });
    ret_str(buf)
}

/// 提示输入框(id, 当前值, 占位提示) → 新值
#[no_mangle]
pub extern "C" fn qi_gui_egui_text_edit_hint_impl(
    id: *const c_char,
    value: *const c_char,
    hint: *const c_char,
) -> *const c_char {
    let id = cstr(id);
    let mut buf = cstr(value);
    let hint = cstr(hint);
    with_top_ui(|ui| {
        let w = if ui.layout().main_dir().is_horizontal() {
            (ui.available_width() - 96.0).clamp(140.0, 320.0)
        } else {
            f32::INFINITY
        };
        ui.add(
            egui::TextEdit::singleline(&mut buf)
                .id(Id::unique(("qi_edit_hint", id)))
                .hint_text(hint)
                .desired_width(w),
        );
    });
    ret_str(buf)
}

/// 颜色选择(id, 打包RGB) → 新打包RGB（r*65536 + g*256 + b）；点击弹出调色盘
#[no_mangle]
pub extern "C" fn qi_gui_egui_color_picker_impl(id: *const c_char, rgb: i64) -> i64 {
    let id = cstr(id);
    let c = unpack_rgb(rgb);
    let mut srgb = [c.r(), c.g(), c.b()];
    with_top_ui(|ui| {
        ui.push_id(Id::unique(("qi_color", id)), |ui| {
            ui.color_edit_button_srgb(&mut srgb);
        });
    });
    ((srgb[0] as i64) << 16) | ((srgb[1] as i64) << 8) | (srgb[2] as i64)
}

/// 禁用开始(是否禁用)：disabled != 0 时内部控件全部灰显且不响应输入
#[no_mangle]
pub extern "C" fn qi_gui_egui_disabled_begin_impl(disabled: i64) {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(&parent_ptr) = frame.ui_stack.last() else {
            return;
        };
        let parent = unsafe { &mut *parent_ptr };
        let avail = parent.available_rect_before_wrap();
        let mut child = parent.new_child(UiBuilder::new().max_rect(avail).layout(*parent.layout()));
        if disabled != 0 {
            child.disable();
        }
        frame.ui_stack.push(Box::into_raw(Box::new(child)));
        frame.containers.push(Container::Disabled);
    });
}

/// 禁用结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_disabled_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        if !matches!(frame.containers.last(), Some(Container::Disabled)) {
            return;
        }
        frame.containers.pop();
        if frame.ui_stack.len() <= 1 {
            return;
        }
        let child = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
        let rect = child.min_rect();
        drop(child);
        let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
        parent.advance_cursor_after_rect(rect);
    });
}

// ============================================================================
// 多列对齐网格（可放任意控件：按钮、徽章、输入框、复选框）
// ============================================================================

pub(crate) fn resolve_col_widths(csv: &str, total_w: f32) -> Vec<f32> {
    let raw: Vec<f32> = csv
        .split(',')
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if raw.is_empty() {
        return vec![total_w.max(40.0)];
    }
    let fixed_sum: f32 = raw.iter().filter(|&&w| w > 0.0).sum();
    let flex_count = raw.iter().filter(|&&w| w <= 0.0).count();
    let flex_w = if flex_count > 0 {
        ((total_w - fixed_sum) / flex_count as f32).max(40.0)
    } else {
        0.0
    };
    raw.into_iter()
        .map(|w| if w > 0.0 { w } else { flex_w })
        .collect()
}

fn push_grid_cell(frame: &mut crate::egui_app::FrameCtx) {
    let Some(Container::Grid {
        col_widths,
        start_x,
        row_y,
        cur_col,
        cell_pushed,
        ..
    }) = frame.containers.last_mut()
    else {
        return;
    };
    let col_idx = (*cur_col).min(col_widths.len().saturating_sub(1));
    let x_offset: f32 = col_widths.iter().take(col_idx).sum();
    let w = col_widths.get(col_idx).copied().unwrap_or(100.0);
    let cell_rect = Rect::from_min_size(
        pos2(*start_x + x_offset + 4.0, *row_y + 3.0),
        vec2((w - 8.0).max(16.0), 28.0),
    );
    let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
    let mut cell = parent.new_child(
        UiBuilder::new()
            .max_rect(cell_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    cell.set_clip_rect(cell_rect.intersect(parent.clip_rect()));
    frame.ui_stack.push(Box::into_raw(Box::new(cell)));
    *cell_pushed = true;
}

fn pop_grid_cell(frame: &mut crate::egui_app::FrameCtx) {
    let Some(Container::Grid {
        row_max_y,
        cell_pushed,
        ..
    }) = frame.containers.last_mut()
    else {
        return;
    };
    if !*cell_pushed || frame.ui_stack.len() <= 1 {
        return;
    }
    let cell = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
    *row_max_y = row_max_y.max(cell.min_rect().max.y + 3.0);
    drop(cell);
    *cell_pushed = false;
}

/// 网格开始(id, 列宽CSV, 斑马纹)：列宽传 0 表示自动均分剩余宽度，如 "140,0,100"
#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_begin_impl(
    _id: *const c_char,
    col_widths_csv: *const c_char,
    striped: i64,
) {
    let csv = cstr(col_widths_csv);
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(&parent_ptr) = frame.ui_stack.last() else {
            return;
        };
        let parent = unsafe { &mut *parent_ptr };
        let avail = parent.available_rect_before_wrap();
        let col_widths = resolve_col_widths(&csv, avail.width());
        let total_width: f32 = col_widths.iter().sum();
        let start_x = avail.min.x;
        let row_y = avail.min.y;
        let bg_slot = if striped != 0 {
            Some(parent.painter().add(Shape::Noop))
        } else {
            None
        };
        frame.containers.push(Container::Grid {
            col_widths,
            start_x,
            row_y,
            row_max_y: row_y + 24.0,
            cur_col: 0,
            row_idx: 0,
            striped: striped != 0,
            total_width,
            bg_slot,
            cell_pushed: false,
        });
        push_grid_cell(frame);
    });
}

/// 网格下一列()
#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_next_col_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        pop_grid_cell(frame);
        if let Some(Container::Grid { cur_col, .. }) = frame.containers.last_mut() {
            *cur_col += 1;
        }
        push_grid_cell(frame);
    });
}

/// 网格换行()
#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_next_row_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        pop_grid_cell(frame);
        let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
        let visuals = parent.visuals().clone();
        let stripe_color = mix(visuals.panel_fill, visuals.text_color(), 0.035);
        if let Some(Container::Grid {
            start_x,
            row_y,
            row_max_y,
            cur_col,
            row_idx,
            striped,
            total_width,
            bg_slot,
            ..
        }) = frame.containers.last_mut()
        {
            let row_rect = Rect::from_min_max(
                pos2(*start_x, *row_y),
                pos2(*start_x + *total_width, *row_max_y),
            );
            if *striped && *row_idx % 2 == 1 {
                if let Some(slot) = bg_slot.take() {
                    parent
                        .painter()
                        .set(slot, Shape::rect_filled(row_rect, 2.0, stripe_color));
                }
            }
            parent.advance_cursor_after_rect(row_rect);
            *row_y = *row_max_y + 2.0;
            *row_max_y = *row_y + 24.0;
            *cur_col = 0;
            *row_idx += 1;
            *bg_slot = if *striped {
                Some(parent.painter().add(Shape::Noop))
            } else {
                None
            };
        }
        push_grid_cell(frame);
    });
}

/// 网格结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        if !matches!(frame.containers.last(), Some(Container::Grid { .. })) {
            return;
        }
        pop_grid_cell(frame);
        let Some(Container::Grid {
            start_x,
            row_y,
            row_max_y,
            row_idx,
            striped,
            total_width,
            bg_slot,
            ..
        }) = frame.containers.pop()
        else {
            return;
        };
        let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
        let row_rect =
            Rect::from_min_max(pos2(start_x, row_y), pos2(start_x + total_width, row_max_y));
        if striped && row_idx % 2 == 1 {
            if let Some(slot) = bg_slot {
                let visuals = parent.visuals();
                let stripe_color = mix(visuals.panel_fill, visuals.text_color(), 0.035);
                parent
                    .painter()
                    .set(slot, Shape::rect_filled(row_rect, 2.0, stripe_color));
            }
        }
        parent.advance_cursor_after_rect(row_rect);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egui_app::{qi_gui_egui_button_impl, qi_gui_egui_label_impl, run_headless_frame};
    use std::ffi::CString;

    #[test]
    fn panels_modal_toast_and_controls_render_cleanly() {
        let frame = run_headless_frame(|| {
            let sid = CString::new("sidebar").unwrap();
            let mid = CString::new("confirm").unwrap();
            let title = CString::new("确认操作").unwrap();
            let lbl = CString::new("测试文本").unwrap();
            let btn = CString::new("确认").unwrap();
            let pid = CString::new("pwd").unwrap();
            let val = CString::new("secret").unwrap();
            let hint = CString::new("请输入密码").unwrap();
            let cid = CString::new("col").unwrap();
            let gid = CString::new("g1").unwrap();
            let cols = CString::new("120,0,80").unwrap();
            let toast = CString::new("已保存").unwrap();

            qi_gui_egui_panel_top_begin_impl(36);
            qi_gui_egui_label_impl(lbl.as_ptr());
            qi_gui_egui_panel_top_end_impl();

            qi_gui_egui_panel_bottom_begin_impl(24);
            qi_gui_egui_label_impl(lbl.as_ptr());
            qi_gui_egui_panel_bottom_end_impl();

            qi_gui_egui_panel_left_begin_impl(sid.as_ptr(), 180, 1);
            qi_gui_egui_label_impl(lbl.as_ptr());
            qi_gui_egui_panel_left_end_impl();

            let _ = qi_gui_egui_password_edit_impl(pid.as_ptr(), val.as_ptr());
            let _ = qi_gui_egui_text_edit_hint_impl(pid.as_ptr(), val.as_ptr(), hint.as_ptr());
            assert_eq!(
                qi_gui_egui_color_picker_impl(cid.as_ptr(), 0x2266CC),
                0x2266CC
            );

            qi_gui_egui_disabled_begin_impl(1);
            assert_eq!(qi_gui_egui_button_impl(btn.as_ptr()), 0);
            qi_gui_egui_disabled_end_impl();

            qi_gui_egui_grid_begin_impl(gid.as_ptr(), cols.as_ptr(), 1);
            qi_gui_egui_label_impl(lbl.as_ptr());
            qi_gui_egui_grid_next_col_impl();
            qi_gui_egui_label_impl(lbl.as_ptr());
            qi_gui_egui_grid_next_row_impl();
            qi_gui_egui_label_impl(lbl.as_ptr());
            qi_gui_egui_grid_end_impl();

            let close_req = qi_gui_egui_modal_begin_impl(mid.as_ptr(), title.as_ptr(), 320, 0);
            assert_eq!(close_req, 0);
            qi_gui_egui_label_impl(lbl.as_ptr());
            qi_gui_egui_modal_end_impl();

            qi_gui_egui_toast_push_impl(toast.as_ptr(), 1500);
        });
        assert!(!frame.shapes.is_empty());
        let pixels = frame.rasterize(800, 600, [245, 246, 248]);
        assert!(pixels.iter().any(|&p| p != 0x00F5F6F8));
    }

    #[test]
    fn context_menu_open_and_render() {
        let frame = run_headless_frame(|| {
            let id = CString::new("row1").unwrap();
            let item = CString::new("删除").unwrap();
            qi_gui_egui_context_area_begin_impl(id.as_ptr());
            qi_gui_egui_label_impl(item.as_ptr());
            qi_gui_egui_context_area_end_impl();
            qi_gui_egui_context_menu_open_impl(id.as_ptr());
            assert_eq!(qi_gui_egui_context_menu_begin_impl(id.as_ptr()), 1);
            assert_eq!(qi_gui_egui_context_menu_item_impl(item.as_ptr()), 0);
            qi_gui_egui_context_menu_separator_impl();
            qi_gui_egui_context_menu_end_impl();
        });
        assert!(!frame.shapes.is_empty());
    }
}
