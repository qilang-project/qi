//! egui 数据展示与导航控件：交互式数据表 / 树形视图（TreeView） / 虚拟滚动列表
//!
//! - **交互式数据表**：固定表头（支持排序指示与点击回调）+ 可滚动表体 + 行选中/双击 +
//!   单元格可放任意控件（按钮/徽章/复选框/输入框）。
//! - **树形视图**：带展开态持久化与纵向缩进引导线的递归树节点 + 可选叶子项。
//! - **虚拟滚动列表**：只渲染视口内可见行 `[起始行..结束行)`，十万条记录保持 60fps。

use crate::egui_app::{cstr, with_top_ui, Container, FrameCtx, FRAME};
use crate::egui_desktop::resolve_col_widths;
use crate::egui_editor::mix;
use egui::{pos2, vec2, Align, Id, Layout, Rect, RichText, Sense, Shape, Stroke, UiBuilder};
use std::os::raw::c_char;

// ============================================================================
// 树形视图（TreeView）
// ============================================================================

/// 树节点开始(id, 标题, 默认展开) → 1 展开 / 0 收起；必须与 树节点结束() 配对。
#[no_mangle]
pub extern "C" fn qi_gui_egui_tree_node_begin_impl(
    id: *const c_char,
    label: *const c_char,
    default_open: i64,
) -> i64 {
    let tid = Id::unique(("qi_tree_node", cstr(id)));
    let text = cstr(label);
    let mut open_now = false;
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(&parent_ptr) = frame.ui_stack.last() else {
            return;
        };
        let parent = unsafe { &mut *parent_ptr };
        let mut open: bool = parent
            .ctx()
            .data_mut(|d| *d.get_persisted_mut_or(tid, default_open != 0));
        let arrow = if open { "▾" } else { "▸" };
        let row_resp = parent.selectable_label(false, format!("{arrow} {text}"));
        if row_resp.clicked() {
            open = !open;
            parent.ctx().data_mut(|d| d.insert_persisted(tid, open));
        }
        let guide_x = row_resp.rect.min.x + 6.0;
        let start_y = parent.cursor().min.y;
        if open {
            let mut rect = parent.available_rect_before_wrap();
            rect.min.x += 16.0;
            let child = parent.new_child(
                UiBuilder::new()
                    .max_rect(rect)
                    .layout(Layout::top_down(Align::Min)),
            );
            frame.ui_stack.push(Box::into_raw(Box::new(child)));
        }
        frame.containers.push(Container::TreeNode {
            pushed: open,
            guide_x,
            start_y,
        });
        open_now = open;
    });
    i64::from(open_now)
}

/// 树节点结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_tree_node_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(Container::TreeNode {
            pushed,
            guide_x,
            start_y,
        }) = frame.containers.pop()
        else {
            return;
        };
        if !pushed || frame.ui_stack.len() <= 1 {
            return;
        }
        let child = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
        let rect = child.min_rect();
        drop(child);
        let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
        if rect.max.y > start_y + 2.0 {
            let guide_color = parent
                .visuals()
                .widgets
                .noninteractive
                .bg_stroke
                .color
                .gamma_multiply(0.65);
            parent.painter().line_segment(
                [pos2(guide_x, start_y), pos2(guide_x, rect.max.y - 2.0)],
                Stroke::new(1.0, guide_color),
            );
        }
        parent.advance_cursor_after_rect(rect);
    });
}

/// 树叶节点(标题, 是否选中) → 0 未点 / 1 单击 / 2 双击
#[no_mangle]
pub extern "C" fn qi_gui_egui_tree_leaf_impl(label: *const c_char, selected: i64) -> i64 {
    let text = cstr(label);
    with_top_ui(|ui| {
        let resp = ui.selectable_label(selected != 0, text);
        if resp.double_clicked() {
            2
        } else if resp.clicked() {
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

// ============================================================================
// 虚拟滚动列表（Virtual List）：O(可见行数) 渲染十万级列表
// ============================================================================

/// 虚拟列表开始(id, 总条数, 行高, 视口高)
#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_begin_impl(
    id: *const c_char,
    total_rows: i64,
    row_height: i64,
    viewport_height: i64,
) {
    let vid = Id::unique(("qi_vlist", cstr(id)));
    let total = total_rows.max(0) as usize;
    let row_h = row_height.max(14) as f32;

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
        let vh = if viewport_height > 0 {
            (viewport_height.max(40) as f32).min(avail.height().max(40.0))
        } else if avail.height().is_finite() {
            avail.height().max(40.0)
        } else {
            240.0
        };
        let viewport = Rect::from_min_size(avail.min, vec2(avail.width(), vh));
        let total_h = total as f32 * row_h;
        let max_off = (total_h - vh).max(0.0);
        let mut offset: f32 = parent
            .ctx()
            .data_mut(|d| *d.get_persisted_mut_or(vid, 0.0f32));
        if parent.rect_contains_pointer(viewport) {
            let dy = parent.ctx().input(|i| i.smooth_scroll_delta.y);
            offset -= dy;
        }
        offset = offset.clamp(0.0, max_off);
        parent.ctx().data_mut(|d| d.insert_persisted(vid, offset));

        let start = ((offset / row_h).floor() as usize).min(total);
        let visible_count = (vh / row_h).ceil() as usize + 1;
        let end = (start + visible_count).min(total);

        let first_row_y = viewport.min.y + (start as f32 * row_h - offset);
        let content_rect = Rect::from_min_size(
            pos2(viewport.min.x, first_row_y),
            vec2((viewport.width() - 12.0).max(20.0), f32::INFINITY),
        );
        let mut child = parent.new_child(
            UiBuilder::new()
                .max_rect(content_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        child.spacing_mut().item_spacing.y = 0.0;
        child.set_clip_rect(viewport.intersect(parent.clip_rect()));
        frame.ui_stack.push(Box::into_raw(Box::new(child)));
        frame.containers.push(Container::VirtualList {
            id: vid,
            viewport,
            total,
            row_h,
            start,
            end,
        });
    });
}

/// 虚拟列表起始行() → 本帧应渲染的第一行下标（含）
#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_start_impl() -> i64 {
    FRAME.with(|fr| {
        let b = fr.borrow();
        let Some(frame) = b.as_ref() else {
            return 0;
        };
        for c in frame.containers.iter().rev() {
            if let Container::VirtualList { start, .. } = c {
                return *start as i64;
            }
        }
        0
    })
}

/// 虚拟列表结束行() → 本帧应渲染的结束下标（不含，即 循环 start .. end）
#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_end_row_impl() -> i64 {
    FRAME.with(|fr| {
        let b = fr.borrow();
        let Some(frame) = b.as_ref() else {
            return 0;
        };
        for c in frame.containers.iter().rev() {
            if let Container::VirtualList { end, .. } = c {
                return *end as i64;
            }
        }
        0
    })
}

/// 虚拟列表结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(Container::VirtualList {
            id,
            viewport,
            total,
            row_h,
            ..
        }) = frame.containers.pop()
        else {
            return;
        };
        if frame.ui_stack.len() > 1 {
            let child = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
            drop(child);
        }
        let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
        let total_h = total as f32 * row_h;
        let max_off = (total_h - viewport.height()).max(0.0);
        if max_off > 0.0 {
            let offset: f32 = parent
                .ctx()
                .data_mut(|d| *d.get_persisted_mut_or(id, 0.0f32));
            draw_scrollbar(parent, viewport, offset, total_h);
        }
        parent.advance_cursor_after_rect(viewport);
    });
}

fn draw_scrollbar(parent: &egui::Ui, viewport: Rect, offset: f32, content_h: f32) {
    let max_off = (content_h - viewport.height()).max(0.0);
    if max_off <= 0.0 {
        return;
    }
    let track = Rect::from_min_max(
        pos2(viewport.max.x - 8.0, viewport.min.y + 2.0),
        pos2(viewport.max.x - 2.0, viewport.max.y - 2.0),
    );
    let track_h = track.height();
    let thumb_h = (viewport.height() / content_h * track_h).max(24.0);
    let thumb_y = track.min.y + (offset / max_off) * (track_h - thumb_h);
    let thumb = Rect::from_min_size(pos2(track.min.x, thumb_y), vec2(track.width(), thumb_h));
    let color = parent.visuals().weak_text_color().gamma_multiply(0.5);
    parent.painter().rect_filled(thumb, 3.0, color);
}

// ============================================================================
// 交互式数据表（固定表头排序 + 滚动表体 + 行选中/双击 + 任意控件单元格）
// ============================================================================

fn dt_push_cell(frame: &mut FrameCtx) {
    let Some(Container::DataTable {
        col_widths,
        scroll_viewport,
        cur_col,
        row_y,
        cell_pushed,
        ..
    }) = frame.containers.last_mut()
    else {
        return;
    };
    let idx = (*cur_col).min(col_widths.len().saturating_sub(1));
    let x_off: f32 = col_widths.iter().take(idx).sum();
    let w = col_widths.get(idx).copied().unwrap_or(100.0);
    let cell_rect = Rect::from_min_size(
        pos2(scroll_viewport.min.x + x_off + 6.0, *row_y + 4.0),
        vec2((w - 12.0).max(16.0), 200.0),
    );
    let body_ui = unsafe { &mut **frame.ui_stack.last().unwrap() };
    let mut cell = body_ui.new_child(
        UiBuilder::new()
            .max_rect(cell_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    cell.set_clip_rect(cell_rect.intersect(body_ui.clip_rect()));
    frame.ui_stack.push(Box::into_raw(Box::new(cell)));
    *cell_pushed = true;
}

fn dt_pop_cell(frame: &mut FrameCtx) {
    let Some(Container::DataTable {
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
    *row_max_y = row_max_y.max(cell.min_rect().max.y + 4.0);
    drop(cell);
    *cell_pushed = false;
}

/// 数据表开始(id, 列宽CSV, 高度)：高度 <=0 自动撑满剩余高度
#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_begin_impl(
    id: *const c_char,
    col_widths_csv: *const c_char,
    height: i64,
) {
    let tid = Id::unique(("qi_datatable", cstr(id)));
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
        let h = if height > 0 {
            (height.max(80) as f32).min(avail.height().max(80.0))
        } else if avail.height().is_finite() {
            avail.height().max(80.0)
        } else {
            280.0
        };
        let viewport = Rect::from_min_size(avail.min, vec2(avail.width(), h));
        let header_h = 30.0;
        let scroll_viewport = Rect::from_min_max(
            pos2(viewport.min.x, viewport.min.y + header_h),
            viewport.max,
        );
        let col_widths = resolve_col_widths(&csv, (viewport.width() - 12.0).max(40.0));

        // 画外框和表头底色
        let visuals = parent.visuals().clone();
        let header_rect = Rect::from_min_size(viewport.min, vec2(viewport.width(), header_h));
        let header_bg = mix(visuals.panel_fill, visuals.text_color(), 0.06);
        let border = visuals.widgets.noninteractive.bg_stroke.color;
        parent.painter().rect_filled(header_rect, 4.0, header_bg);
        parent.painter().line_segment(
            [
                pos2(viewport.min.x, viewport.min.y + header_h),
                pos2(viewport.max.x, viewport.min.y + header_h),
            ],
            Stroke::new(1.0, border),
        );

        frame.containers.push(Container::DataTable {
            id: tid,
            col_widths,
            viewport,
            scroll_viewport,
            header_h,
            cur_col: 0,
            in_header: true,
            in_row: false,
            row_y: 0.0,
            row_max_y: 0.0,
            row_idx: 0,
            row_selected: false,
            row_bg_slot: None,
            cell_pushed: false,
            scroll_pushed: false,
        });
    });
}

/// 数据表表头(列名, 排序态) → 1 表头被点击（切换排序）；排序态：0 无 / 1 升序▲ / -1 降序▼
#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_header_impl(label: *const c_char, sort_state: i64) -> i64 {
    let title = cstr(label);
    let display = if sort_state > 0 {
        format!("{title} ▲")
    } else if sort_state < 0 {
        format!("{title} ▼")
    } else {
        title
    };
    let mut clicked = 0i64;
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let Some(Container::DataTable {
            id,
            col_widths,
            viewport,
            header_h,
            cur_col,
            in_header,
            ..
        }) = frame.containers.last_mut()
        else {
            return;
        };
        if !*in_header {
            return;
        }
        let idx = (*cur_col).min(col_widths.len().saturating_sub(1));
        let x_off: f32 = col_widths.iter().take(idx).sum();
        let w = col_widths.get(idx).copied().unwrap_or(100.0);
        let cell_rect = Rect::from_min_size(
            pos2(viewport.min.x + x_off + 6.0, viewport.min.y + 4.0),
            vec2((w - 12.0).max(16.0), (*header_h - 8.0).max(14.0)),
        );
        let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
        let mut hdr_ui = parent.new_child(
            UiBuilder::new()
                .max_rect(cell_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        hdr_ui.set_clip_rect(cell_rect.intersect(parent.clip_rect()));
        let resp = hdr_ui.interact(cell_rect, id.with(("hdr", idx)), Sense::click());
        if resp.hovered() {
            let hover_bg = mix(
                hdr_ui.visuals().panel_fill,
                hdr_ui.visuals().text_color(),
                0.08,
            );
            hdr_ui
                .painter()
                .rect_filled(cell_rect.expand(2.0), 3.0, hover_bg);
        }
        hdr_ui.label(RichText::new(display).strong());
        if resp.clicked() {
            clicked = 1;
        }
        *cur_col += 1;
    });
    clicked
}

/// 数据表行开始(行号, 是否选中) → 0 未点 / 1 单击 / 2 双击
#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_row_begin_impl(row_idx: i64, selected: i64) -> i64 {
    let mut click_kind = 0i64;
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        let need_scroll = matches!(
            frame.containers.last(),
            Some(Container::DataTable {
                scroll_pushed: false,
                ..
            })
        );
        if need_scroll {
            let (tid, scroll_viewport) = match frame.containers.last() {
                Some(Container::DataTable {
                    id,
                    scroll_viewport,
                    ..
                }) => (*id, *scroll_viewport),
                _ => return,
            };
            let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
            let offset: f32 = parent
                .ctx()
                .data_mut(|d| *d.get_persisted_mut_or(tid, 0.0f32));
            let content_rect = Rect::from_min_size(
                scroll_viewport.min - vec2(0.0, offset),
                vec2((scroll_viewport.width() - 12.0).max(20.0), f32::INFINITY),
            );
            let mut body_ui = parent.new_child(
                UiBuilder::new()
                    .max_rect(content_rect)
                    .layout(Layout::top_down(Align::Min)),
            );
            body_ui.set_clip_rect(scroll_viewport.intersect(parent.clip_rect()));
            frame.ui_stack.push(Box::into_raw(Box::new(body_ui)));
            if let Some(Container::DataTable {
                in_header,
                scroll_pushed,
                row_y,
                ..
            }) = frame.containers.last_mut()
            {
                *in_header = false;
                *scroll_pushed = true;
                *row_y = content_rect.min.y;
            }
        }

        let body_ui = unsafe { &mut **frame.ui_stack.last().unwrap() };
        let Some(Container::DataTable {
            id,
            scroll_viewport,
            cur_col,
            in_row,
            row_y,
            row_max_y,
            row_idx: stored_idx,
            row_selected,
            row_bg_slot,
            ..
        }) = frame.containers.last_mut()
        else {
            return;
        };
        let row_h_est = 28.0f32;
        let hit_rect = Rect::from_min_size(
            pos2(scroll_viewport.min.x, *row_y),
            vec2((scroll_viewport.width() - 12.0).max(20.0), row_h_est),
        );
        let bg_slot = body_ui.painter().add(Shape::Noop);
        if scroll_viewport.intersects(hit_rect) {
            let resp = body_ui.interact(hit_rect, id.with(("row", row_idx)), Sense::click());
            if resp.double_clicked() {
                click_kind = 2;
            } else if resp.clicked() {
                click_kind = 1;
            }
        }
        *cur_col = 0;
        *in_row = true;
        *row_max_y = *row_y + row_h_est;
        *stored_idx = row_idx.max(0) as usize;
        *row_selected = selected != 0;
        *row_bg_slot = Some(bg_slot);

        dt_push_cell(frame);
    });
    click_kind
}

/// 数据表下一列()
#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_cell_next_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        dt_pop_cell(frame);
        if let Some(Container::DataTable { cur_col, .. }) = frame.containers.last_mut() {
            *cur_col += 1;
        }
        dt_push_cell(frame);
    });
}

/// 数据表行结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_row_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        dt_pop_cell(frame);
        let body_ui = unsafe { &mut **frame.ui_stack.last().unwrap() };
        let visuals = body_ui.visuals().clone();
        if let Some(Container::DataTable {
            scroll_viewport,
            in_row,
            row_y,
            row_max_y,
            row_idx,
            row_selected,
            row_bg_slot,
            ..
        }) = frame.containers.last_mut()
        {
            let row_rect = Rect::from_min_max(
                pos2(scroll_viewport.min.x, *row_y),
                pos2(scroll_viewport.max.x - 12.0, *row_max_y),
            );
            if let Some(slot) = row_bg_slot.take() {
                let hovered = body_ui.rect_contains_pointer(row_rect);
                let fill = if *row_selected {
                    Some(visuals.selection.bg_fill)
                } else if hovered {
                    Some(mix(visuals.panel_fill, visuals.text_color(), 0.06))
                } else if *row_idx % 2 == 1 {
                    Some(mix(visuals.panel_fill, visuals.text_color(), 0.025))
                } else {
                    None
                };
                if let Some(color) = fill {
                    body_ui
                        .painter()
                        .set(slot, Shape::rect_filled(row_rect, 2.0, color));
                }
            }
            body_ui.advance_cursor_after_rect(row_rect);
            *row_y = *row_max_y + 1.0;
            *in_row = false;
        }
    });
}

/// 数据表结束()
#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_end_impl() {
    FRAME.with(|fr| {
        let mut b = fr.borrow_mut();
        let Some(frame) = b.as_mut() else {
            return;
        };
        if !matches!(frame.containers.last(), Some(Container::DataTable { .. })) {
            return;
        }
        dt_pop_cell(frame);
        let Some(Container::DataTable {
            id,
            viewport,
            scroll_viewport,
            scroll_pushed,
            ..
        }) = frame.containers.pop()
        else {
            return;
        };
        let mut content_h = 0.0f32;
        if scroll_pushed && frame.ui_stack.len() > 1 {
            let body_ui = unsafe { Box::from_raw(frame.ui_stack.pop().unwrap()) };
            content_h = body_ui.min_rect().height();
            drop(body_ui);
        }
        let parent = unsafe { &mut **frame.ui_stack.last().unwrap() };
        if scroll_pushed {
            let mut offset: f32 = parent
                .ctx()
                .data_mut(|d| *d.get_persisted_mut_or(id, 0.0f32));
            if parent.rect_contains_pointer(scroll_viewport) {
                let dy = parent.ctx().input(|i| i.smooth_scroll_delta.y);
                offset -= dy;
            }
            let max_off = (content_h - scroll_viewport.height()).max(0.0);
            offset = offset.clamp(0.0, max_off);
            parent.ctx().data_mut(|d| d.insert_persisted(id, offset));
            draw_scrollbar(parent, scroll_viewport, offset, content_h);
        }
        let border = parent.visuals().widgets.noninteractive.bg_stroke.color;
        parent.painter().rect_stroke(
            viewport,
            4.0,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        parent.advance_cursor_after_rect(viewport);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egui_app::{qi_gui_egui_label_impl, run_headless_frame};
    use std::ffi::CString;

    #[test]
    fn tree_virtual_list_and_data_table_work_headless() {
        let frame = run_headless_frame(|| {
            // 1. TreeView
            let tid = CString::new("root").unwrap();
            let tlabel = CString::new("项目源码").unwrap();
            let leaf = CString::new("主程序.qi").unwrap();
            assert_eq!(
                qi_gui_egui_tree_node_begin_impl(tid.as_ptr(), tlabel.as_ptr(), 1),
                1
            );
            assert_eq!(qi_gui_egui_tree_leaf_impl(leaf.as_ptr(), 1), 0);
            qi_gui_egui_tree_node_end_impl();

            // 2. Virtual List (100,000 rows -> only visible window rendered)
            let vid = CString::new("logs").unwrap();
            qi_gui_egui_virtual_list_begin_impl(vid.as_ptr(), 100_000, 22, 160);
            let start = qi_gui_egui_virtual_list_start_impl();
            let end = qi_gui_egui_virtual_list_end_row_impl();
            assert_eq!(start, 0);
            assert!(end > 0 && end <= 12, "只应渲染可见行，实得 {start}..{end}");
            for idx in start..end {
                let s = CString::new(format!("日志 #{idx}")).unwrap();
                qi_gui_egui_label_impl(s.as_ptr());
            }
            qi_gui_egui_virtual_list_end_impl();

            // 3. Interactive Data Table
            let dtid = CString::new("stocks").unwrap();
            let cols = CString::new("100,0,100").unwrap();
            let h1 = CString::new("代码").unwrap();
            let h2 = CString::new("名称").unwrap();
            let h3 = CString::new("涨跌").unwrap();
            qi_gui_egui_data_table_begin_impl(dtid.as_ptr(), cols.as_ptr(), 180);
            assert_eq!(qi_gui_egui_data_table_header_impl(h1.as_ptr(), 1), 0);
            assert_eq!(qi_gui_egui_data_table_header_impl(h2.as_ptr(), 0), 0);
            assert_eq!(qi_gui_egui_data_table_header_impl(h3.as_ptr(), -1), 0);
            for r in 0..3 {
                let _ = qi_gui_egui_data_table_row_begin_impl(r, i64::from(r == 1));
                let c1 = CString::new(format!("NVDA-{r}")).unwrap();
                let c2 = CString::new("英伟达").unwrap();
                let c3 = CString::new("+4.3%").unwrap();
                qi_gui_egui_label_impl(c1.as_ptr());
                qi_gui_egui_data_table_cell_next_impl();
                qi_gui_egui_label_impl(c2.as_ptr());
                qi_gui_egui_data_table_cell_next_impl();
                qi_gui_egui_label_impl(c3.as_ptr());
                qi_gui_egui_data_table_row_end_impl();
            }
            qi_gui_egui_data_table_end_impl();
        });
        assert!(!frame.shapes.is_empty());
        let pixels = frame.rasterize(800, 600, [255, 255, 255]);
        assert!(pixels.iter().any(|&p| p != 0x00FFFFFF));
    }
}
