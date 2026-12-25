//! 桌面交互原语 / 窗口管理 / 交互式表格 / 树形视图 / 虚拟列表 / 进阶画布 FFI 转发
//!
//! 与 `gui_ffi.rs` / `gui_native_ffi.rs` 同族：
//! - `has_gui` 特性启用时转发到 `qi-gui` 的 `*_impl`
//! - 不带 GUI 编译时用安全桩函数吞参并返回默认值（0 / 空串），保证命令行程序无 GUI 依赖

use std::os::raw::c_char;

#[cfg(has_gui)]
extern "C" {
    // ── 桌面原语（egui_desktop.rs）──
    fn qi_gui_egui_toast_push_impl(text: *const c_char, duration_ms: i64);
    fn qi_gui_egui_panel_top_begin_impl(height: i64);
    fn qi_gui_egui_panel_top_end_impl();
    fn qi_gui_egui_panel_bottom_begin_impl(height: i64);
    fn qi_gui_egui_panel_bottom_end_impl();
    fn qi_gui_egui_panel_left_begin_impl(id: *const c_char, width: i64, resizable: i64);
    fn qi_gui_egui_panel_left_end_impl();
    fn qi_gui_egui_panel_right_begin_impl(id: *const c_char, width: i64, resizable: i64);
    fn qi_gui_egui_panel_right_end_impl();
    fn qi_gui_egui_modal_begin_impl(
        id: *const c_char,
        title: *const c_char,
        width: i64,
        height: i64,
    ) -> i64;
    fn qi_gui_egui_modal_end_impl();
    fn qi_gui_egui_context_area_begin_impl(id: *const c_char);
    fn qi_gui_egui_context_area_end_impl();
    fn qi_gui_egui_context_menu_open_impl(id: *const c_char);
    fn qi_gui_egui_context_menu_begin_impl(id: *const c_char) -> i64;
    fn qi_gui_egui_context_menu_item_impl(text: *const c_char) -> i64;
    fn qi_gui_egui_context_menu_separator_impl();
    fn qi_gui_egui_context_menu_end_impl();
    fn qi_gui_egui_password_edit_impl(id: *const c_char, value: *const c_char) -> *const c_char;
    fn qi_gui_egui_text_edit_hint_impl(
        id: *const c_char,
        value: *const c_char,
        hint: *const c_char,
    ) -> *const c_char;
    fn qi_gui_egui_color_picker_impl(id: *const c_char, rgb: i64) -> i64;
    fn qi_gui_egui_disabled_begin_impl(disabled: i64);
    fn qi_gui_egui_disabled_end_impl();
    fn qi_gui_egui_grid_begin_impl(id: *const c_char, col_widths_csv: *const c_char, striped: i64);
    fn qi_gui_egui_grid_next_col_impl();
    fn qi_gui_egui_grid_next_row_impl();
    fn qi_gui_egui_grid_end_impl();

    // ── 窗口管理与原生对话框（egui_app.rs / native_dialog.rs）──
    fn qi_gui_egui_window_width_impl(app_id: u64) -> i64;
    fn qi_gui_egui_window_height_impl(app_id: u64) -> i64;
    fn qi_gui_egui_window_set_size_impl(app_id: u64, width: i64, height: i64);
    fn qi_gui_egui_window_set_min_size_impl(app_id: u64, width: i64, height: i64);
    fn qi_gui_egui_window_set_fullscreen_impl(app_id: u64, fullscreen: i64);
    fn qi_gui_egui_window_set_always_on_top_impl(app_id: u64, on_top: i64);
    fn qi_gui_egui_window_set_decorations_impl(app_id: u64, decorated: i64);
    fn qi_gui_egui_window_minimize_impl(app_id: u64);
    fn qi_gui_egui_window_set_maximized_impl(app_id: u64, maximized: i64);
    fn qi_gui_egui_window_focused_impl(app_id: u64) -> i64;
    fn qi_gui_egui_clipboard_get_impl() -> *const c_char;
    fn qi_gui_egui_clipboard_set_impl(text: *const c_char) -> i64;
    fn qi_gui_dialog_open_files_impl(title: *const c_char, filters: *const c_char)
        -> *const c_char;
    fn qi_gui_dialog_confirm_impl(title: *const c_char, message: *const c_char) -> i64;

    // ── 交互式数据表 / 树形视图 / 虚拟列表（egui_data.rs）──
    fn qi_gui_egui_tree_node_begin_impl(
        id: *const c_char,
        label: *const c_char,
        default_open: i64,
    ) -> i64;
    fn qi_gui_egui_tree_node_end_impl();
    fn qi_gui_egui_tree_leaf_impl(label: *const c_char, selected: i64) -> i64;
    fn qi_gui_egui_virtual_list_begin_impl(
        id: *const c_char,
        total_rows: i64,
        row_height: i64,
        viewport_height: i64,
    );
    fn qi_gui_egui_virtual_list_start_impl() -> i64;
    fn qi_gui_egui_virtual_list_end_row_impl() -> i64;
    fn qi_gui_egui_virtual_list_end_impl();
    fn qi_gui_egui_data_table_begin_impl(
        id: *const c_char,
        col_widths_csv: *const c_char,
        height: i64,
    );
    fn qi_gui_egui_data_table_header_impl(label: *const c_char, sort_state: i64) -> i64;
    fn qi_gui_egui_data_table_row_begin_impl(row_idx: i64, selected: i64) -> i64;
    fn qi_gui_egui_data_table_cell_next_impl();
    fn qi_gui_egui_data_table_row_end_impl();
    fn qi_gui_egui_data_table_end_impl();

    // ── 进阶画布（egui_canvas.rs）──
    fn qi_gui_egui_canvas_rounded_rect_impl(
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        r: i64,
        g: i64,
        b: i64,
        a: i64,
    );
    fn qi_gui_egui_canvas_rect_stroke_impl(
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
    );
    fn qi_gui_egui_canvas_circle_rgba_impl(
        x: i64,
        y: i64,
        radius: i64,
        r: i64,
        g: i64,
        b: i64,
        a: i64,
    );
    fn qi_gui_egui_canvas_circle_stroke_impl(
        x: i64,
        y: i64,
        radius: i64,
        stroke_w: i64,
        r: i64,
        g: i64,
        b: i64,
        a: i64,
    );
    fn qi_gui_egui_canvas_line_rgba_impl(
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
        width: i64,
        r: i64,
        g: i64,
        b: i64,
        a: i64,
    );
    fn qi_gui_egui_canvas_polygon_impl(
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
    );
    fn qi_gui_egui_canvas_polyline_impl(
        points_csv: *const c_char,
        width: i64,
        r: i64,
        g: i64,
        b: i64,
        a: i64,
    );
    fn qi_gui_egui_canvas_bezier_impl(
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
    );
    fn qi_gui_egui_canvas_mouse_down_impl() -> i64;
    fn qi_gui_egui_canvas_right_clicked_impl() -> i64;
    fn qi_gui_egui_canvas_scroll_delta_impl() -> i64;
    fn qi_gui_egui_canvas_drag_x_impl() -> i64;
    fn qi_gui_egui_canvas_drag_y_impl() -> i64;
}

// ============================================================================
// 桌面交互原语
// ============================================================================

#[no_mangle]
pub extern "C" fn qi_gui_egui_toast_push(text: *const c_char, duration_ms: i64) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_toast_push_impl(text, duration_ms);
    }
    #[cfg(not(has_gui))]
    let _ = (text, duration_ms);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_top_begin(height: i64) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_top_begin_impl(height);
    }
    #[cfg(not(has_gui))]
    let _ = height;
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_top_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_top_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_bottom_begin(height: i64) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_bottom_begin_impl(height);
    }
    #[cfg(not(has_gui))]
    let _ = height;
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_bottom_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_bottom_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_left_begin(id: *const c_char, width: i64, resizable: i64) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_left_begin_impl(id, width, resizable);
    }
    #[cfg(not(has_gui))]
    let _ = (id, width, resizable);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_left_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_left_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_right_begin(id: *const c_char, width: i64, resizable: i64) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_right_begin_impl(id, width, resizable);
    }
    #[cfg(not(has_gui))]
    let _ = (id, width, resizable);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_panel_right_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_panel_right_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_modal_begin(
    id: *const c_char,
    title: *const c_char,
    width: i64,
    height: i64,
) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_modal_begin_impl(id, title, width, height) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = (id, title, width, height);
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_modal_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_modal_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_context_area_begin(id: *const c_char) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_context_area_begin_impl(id);
    }
    #[cfg(not(has_gui))]
    let _ = id;
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_context_area_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_context_area_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_open(id: *const c_char) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_context_menu_open_impl(id);
    }
    #[cfg(not(has_gui))]
    let _ = id;
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_begin(id: *const c_char) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_context_menu_begin_impl(id) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = id;
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_item(text: *const c_char) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_context_menu_item_impl(text) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = text;
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_separator() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_context_menu_separator_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_context_menu_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_context_menu_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_password_edit(
    id: *const c_char,
    value: *const c_char,
) -> *mut c_char {
    #[cfg(has_gui)]
    {
        super::qi_str::qi_string_from_cstr(unsafe { qi_gui_egui_password_edit_impl(id, value) })
    }
    #[cfg(not(has_gui))]
    {
        let _ = id;
        super::qi_str::qi_string_from_cstr(value)
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_text_edit_hint(
    id: *const c_char,
    value: *const c_char,
    hint: *const c_char,
) -> *mut c_char {
    #[cfg(has_gui)]
    {
        super::qi_str::qi_string_from_cstr(unsafe {
            qi_gui_egui_text_edit_hint_impl(id, value, hint)
        })
    }
    #[cfg(not(has_gui))]
    {
        let _ = (id, hint);
        super::qi_str::qi_string_from_cstr(value)
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_color_picker(id: *const c_char, rgb: i64) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_color_picker_impl(id, rgb) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = id;
        rgb
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_disabled_begin(disabled: i64) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_disabled_begin_impl(disabled);
    }
    #[cfg(not(has_gui))]
    let _ = disabled;
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_disabled_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_disabled_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_begin(
    id: *const c_char,
    col_widths_csv: *const c_char,
    striped: i64,
) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_grid_begin_impl(id, col_widths_csv, striped);
    }
    #[cfg(not(has_gui))]
    let _ = (id, col_widths_csv, striped);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_next_col() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_grid_next_col_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_next_row() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_grid_next_row_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_grid_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_grid_end_impl();
    }
}

// ============================================================================
// 窗口管理、剪贴板与原生对话框
// ============================================================================

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_width(app_id: i64) -> i64 {
    #[cfg(has_gui)]
    {
        if app_id <= 0 {
            return 0;
        }
        unsafe { qi_gui_egui_window_width_impl(app_id as u64) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = app_id;
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_height(app_id: i64) -> i64 {
    #[cfg(has_gui)]
    {
        if app_id <= 0 {
            return 0;
        }
        unsafe { qi_gui_egui_window_height_impl(app_id as u64) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = app_id;
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_set_size(app_id: i64, width: i64, height: i64) {
    #[cfg(has_gui)]
    if app_id > 0 {
        unsafe { qi_gui_egui_window_set_size_impl(app_id as u64, width, height) };
    }
    #[cfg(not(has_gui))]
    let _ = (app_id, width, height);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_set_min_size(app_id: i64, width: i64, height: i64) {
    #[cfg(has_gui)]
    if app_id > 0 {
        unsafe { qi_gui_egui_window_set_min_size_impl(app_id as u64, width, height) };
    }
    #[cfg(not(has_gui))]
    let _ = (app_id, width, height);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_set_fullscreen(app_id: i64, fullscreen: i64) {
    #[cfg(has_gui)]
    if app_id > 0 {
        unsafe { qi_gui_egui_window_set_fullscreen_impl(app_id as u64, fullscreen) };
    }
    #[cfg(not(has_gui))]
    let _ = (app_id, fullscreen);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_set_always_on_top(app_id: i64, on_top: i64) {
    #[cfg(has_gui)]
    if app_id > 0 {
        unsafe { qi_gui_egui_window_set_always_on_top_impl(app_id as u64, on_top) };
    }
    #[cfg(not(has_gui))]
    let _ = (app_id, on_top);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_set_decorations(app_id: i64, decorated: i64) {
    #[cfg(has_gui)]
    if app_id > 0 {
        unsafe { qi_gui_egui_window_set_decorations_impl(app_id as u64, decorated) };
    }
    #[cfg(not(has_gui))]
    let _ = (app_id, decorated);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_minimize(app_id: i64) {
    #[cfg(has_gui)]
    if app_id > 0 {
        unsafe { qi_gui_egui_window_minimize_impl(app_id as u64) };
    }
    #[cfg(not(has_gui))]
    let _ = app_id;
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_set_maximized(app_id: i64, maximized: i64) {
    #[cfg(has_gui)]
    if app_id > 0 {
        unsafe { qi_gui_egui_window_set_maximized_impl(app_id as u64, maximized) };
    }
    #[cfg(not(has_gui))]
    let _ = (app_id, maximized);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_window_focused(app_id: i64) -> i64 {
    #[cfg(has_gui)]
    {
        if app_id <= 0 {
            return 0;
        }
        unsafe { qi_gui_egui_window_focused_impl(app_id as u64) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = app_id;
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_clipboard_get() -> *mut c_char {
    #[cfg(has_gui)]
    {
        super::qi_str::qi_string_from_cstr(unsafe { qi_gui_egui_clipboard_get_impl() })
    }
    #[cfg(not(has_gui))]
    {
        super::qi_str::qi_string_from_cstr(std::ptr::null())
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_clipboard_set(text: *const c_char) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_clipboard_set_impl(text) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = text;
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_dialog_open_files(
    title: *const c_char,
    filters: *const c_char,
) -> *mut c_char {
    #[cfg(has_gui)]
    {
        super::qi_str::qi_string_from_cstr(unsafe { qi_gui_dialog_open_files_impl(title, filters) })
    }
    #[cfg(not(has_gui))]
    {
        let _ = (title, filters);
        super::qi_str::qi_string_from_cstr(std::ptr::null())
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_dialog_confirm(title: *const c_char, message: *const c_char) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_dialog_confirm_impl(title, message) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = (title, message);
        0
    }
}

// ============================================================================
// 树形视图 / 虚拟滚动列表 / 交互式数据表
// ============================================================================

#[no_mangle]
pub extern "C" fn qi_gui_egui_tree_node_begin(
    id: *const c_char,
    label: *const c_char,
    default_open: i64,
) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_tree_node_begin_impl(id, label, default_open) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = (id, label, default_open);
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_tree_node_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_tree_node_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_tree_leaf(label: *const c_char, selected: i64) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_tree_leaf_impl(label, selected) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = (label, selected);
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_begin(
    id: *const c_char,
    total_rows: i64,
    row_height: i64,
    viewport_height: i64,
) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_virtual_list_begin_impl(id, total_rows, row_height, viewport_height);
    }
    #[cfg(not(has_gui))]
    let _ = (id, total_rows, row_height, viewport_height);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_start() -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_virtual_list_start_impl() }
    }
    #[cfg(not(has_gui))]
    {
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_end_row() -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_virtual_list_end_row_impl() }
    }
    #[cfg(not(has_gui))]
    {
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_virtual_list_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_virtual_list_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_begin(
    id: *const c_char,
    col_widths_csv: *const c_char,
    height: i64,
) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_data_table_begin_impl(id, col_widths_csv, height);
    }
    #[cfg(not(has_gui))]
    let _ = (id, col_widths_csv, height);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_header(label: *const c_char, sort_state: i64) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_data_table_header_impl(label, sort_state) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = (label, sort_state);
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_row_begin(row_idx: i64, selected: i64) -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_data_table_row_begin_impl(row_idx, selected) }
    }
    #[cfg(not(has_gui))]
    {
        let _ = (row_idx, selected);
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_cell_next() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_data_table_cell_next_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_row_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_data_table_row_end_impl();
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_data_table_end() {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_data_table_end_impl();
    }
}

// ============================================================================
// 进阶画布原语
// ============================================================================

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_rounded_rect(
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
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_rounded_rect_impl(x, y, w, h, radius, r, g, b, a);
    }
    #[cfg(not(has_gui))]
    let _ = (x, y, w, h, radius, r, g, b, a);
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_rect_stroke(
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
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_rect_stroke_impl(x, y, w, h, radius, stroke_w, r, g, b, a);
    }
    #[cfg(not(has_gui))]
    let _ = (x, y, w, h, radius, stroke_w, r, g, b, a);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_circle_rgba(
    x: i64,
    y: i64,
    radius: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_circle_rgba_impl(x, y, radius, r, g, b, a);
    }
    #[cfg(not(has_gui))]
    let _ = (x, y, radius, r, g, b, a);
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_circle_stroke(
    x: i64,
    y: i64,
    radius: i64,
    stroke_w: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_circle_stroke_impl(x, y, radius, stroke_w, r, g, b, a);
    }
    #[cfg(not(has_gui))]
    let _ = (x, y, radius, stroke_w, r, g, b, a);
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_line_rgba(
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
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_line_rgba_impl(x1, y1, x2, y2, width, r, g, b, a);
    }
    #[cfg(not(has_gui))]
    let _ = (x1, y1, x2, y2, width, r, g, b, a);
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_polygon(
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
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_polygon_impl(points_csv, fr, fg, fb, fa, stroke_w, sr, sg, sb, sa);
    }
    #[cfg(not(has_gui))]
    let _ = (points_csv, fr, fg, fb, fa, stroke_w, sr, sg, sb, sa);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_polyline(
    points_csv: *const c_char,
    width: i64,
    r: i64,
    g: i64,
    b: i64,
    a: i64,
) {
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_polyline_impl(points_csv, width, r, g, b, a);
    }
    #[cfg(not(has_gui))]
    let _ = (points_csv, width, r, g, b, a);
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn qi_gui_egui_canvas_bezier(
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
    #[cfg(has_gui)]
    unsafe {
        qi_gui_egui_canvas_bezier_impl(x0, y0, cx1, cy1, cx2, cy2, x3, y3, width, r, g, b, a);
    }
    #[cfg(not(has_gui))]
    let _ = (x0, y0, cx1, cy1, cx2, cy2, x3, y3, width, r, g, b, a);
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_mouse_down() -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_canvas_mouse_down_impl() }
    }
    #[cfg(not(has_gui))]
    {
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_right_clicked() -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_canvas_right_clicked_impl() }
    }
    #[cfg(not(has_gui))]
    {
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_scroll_delta() -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_canvas_scroll_delta_impl() }
    }
    #[cfg(not(has_gui))]
    {
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_drag_x() -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_canvas_drag_x_impl() }
    }
    #[cfg(not(has_gui))]
    {
        0
    }
}

#[no_mangle]
pub extern "C" fn qi_gui_egui_canvas_drag_y() -> i64 {
    #[cfg(has_gui)]
    {
        unsafe { qi_gui_egui_canvas_drag_y_impl() }
    }
    #[cfg(not(has_gui))]
    {
        0
    }
}
