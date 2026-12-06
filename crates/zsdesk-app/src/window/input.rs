use super::*;
use zsdesk_ui::{chrome::{CommandId, SearchPanelHit}, menus::{self, MenuItemSpec, MenuSpec, ShowState, SortKey, UiCommand}};
use zsdesk_windows::shell::commands::{folder_settings, set_folder_settings, Column};

impl WindowState {
    pub(super) unsafe fn rebuild_tabs(&mut self) {
        self.relayout();
        unsafe { self.update_address(); }
    }

    pub(super) unsafe fn action(&mut self, id: usize, value: isize) {
        match id {
            ACTION_COMMIT_ADDRESS => unsafe { self.commit_address() },
            ACTION_CANCEL_ADDRESS => { self.end_address_edit(); self.focus_view(); }
            ACTION_END_ADDRESS_EDIT => if unsafe { GetFocus() } != self.address_edit { self.end_address_edit(); },
            ACTION_COMMIT_RENAME => unsafe { if !self.commit_view_rename() { self.commit_bookmark_rename() } },
            ACTION_CANCEL_RENAME => unsafe { if !self.cancel_view_rename() { self.cancel_rename() } },
            ACTION_VIEW_RENAME => unsafe { if let Some(index) = self.file_view.focus() { self.begin_view_rename(index) } },
            // The pane's menu commits a rename the Shell would have started on
            // the hidden view: the row the user right-clicked is the selection.
            ACTION_TREE_RENAME => unsafe { if let Some(index) = self.nav_tree.selection { self.begin_tree_rename(index) } },
            ACTION_VIEW_COMMIT => unsafe { self.commit_view_rename(); },
            ACTION_VIEW_CANCEL => unsafe { self.cancel_view_rename(); },
            ACTION_SEARCH => unsafe { self.search() },
            ACTION_SEARCH_PAGE => unsafe { self.request_integrated_search(false) },
            ACTION_CLOSE_SEARCH => unsafe { self.close_integrated_search() },
            ACTION_SEARCH_SETTINGS => unsafe { self.search_settings_menu() },
            ACTION_EMPTY_RECYCLE_DONE => unsafe { self.empty_recycle_bin_finished(value) },
            ACTION_FOCUS_VIEW => { self.end_address_edit(); self.focus_view(); }
            // The target applied a move: the rows on disk are gone from here.
            ACTION_AFTER_DRAG => unsafe { self.execute(Command::Refresh) },
            _ => if let Some(command) = Command::from_id(id as u16) { unsafe { self.execute(command); } },
        }
    }

    pub(super) fn focus_view(&self) {
        // The Shell view is hidden while ZSDesk paints the list: focus belongs
        // to the window itself, which then routes the keys.
        if self.custom_view { let _ = unsafe { SetFocus(Some(self.hwnd)) }; return; }
        if let Some(browser) = &self.browser { unsafe { browser.focus(); } }
    }

    unsafe fn execute(&mut self, command: Command) {
        match command {
            Command::NewTab => unsafe { self.new_tab(ShellLocation::ThisPc) },
            Command::CloseTab => unsafe { self.close_tab(self.session.active_tab) },
            Command::ReopenTab => unsafe { self.reopen_tab() },
            Command::NextTab | Command::PreviousTab => {
                let delta = if command == Command::NextTab { 1 } else { -1 };
                let next = (self.session.active_tab as isize + delta).rem_euclid(self.session.tabs.len() as isize) as usize;
                unsafe { self.select_tab(next); }
            }
            Command::SelectTab(n) => {
                let index = if n == 9 { self.session.tabs.len() - 1 } else { (n as usize).saturating_sub(1) };
                unsafe { self.select_tab(index); }
            }
            Command::Back => unsafe { self.travel(true) },
            Command::Forward => unsafe { self.travel(false) },
            Command::Up => unsafe { self.go_up() },
            Command::FocusAddress => unsafe { self.focus_address() },
            Command::Refresh => unsafe {
                // 刷新 also re-reads the pinned quick-access folders: the pane
                // is built from the Shell namespace, and a pin made in another
                // window would otherwise stay invisible until a restart.
                self.refresh_nav_tree();
                if matches!(self.current_location(), ShellLocation::Search { .. }) {
                    self.cancel_fast_search();
                    self.request_integrated_search(false);
                } else {
                    self.capture_active(); self.navigate_current();
                }
            },
            Command::AddBookmark => self.add_current_bookmark(),
            Command::FocusSearch => unsafe { self.open_integrated_search() },
            Command::NewFolder => self.shell_result(self.browser.as_ref().map(|b| b.invoke_background(self.hwnd, "NewFolder"))),
            Command::CopyPath => self.copy_paths(),
            Command::TogglePreview => { let d = self.session.ui.show_details; self.set_panes(!self.session.ui.show_preview, d && self.session.ui.show_preview); }
            Command::ToggleDetails => { let p = self.session.ui.show_preview; self.set_panes(p && self.session.ui.show_details, !self.session.ui.show_details); }
            Command::NewWindow => self.new_window(),
            Command::ToggleFullscreen => self.toggle_fullscreen(),
            Command::FocusNext => self.cycle_focus(false),
            Command::FocusPrevious => self.cycle_focus(true),
            Command::ZoomIn => self.zoom_view(true),
            Command::ZoomOut => self.zoom_view(false),
            Command::ResetZoom => if self.custom_view { self.choose_view("medium") } else { self.set_view_dimensions(windows::Win32::UI::Shell::FVM_ICON.0,48) },
            Command::ViewPreset(number) => {
                if self.custom_view {
                    if let Some(id)=super::window_actions::preset_layout(number) { self.choose_view(id); }
                } else if let Some((mode,size))=super::window_actions::view_preset(number) {self.set_view_dimensions(mode,size);}
            },
        }
    }

    pub(super) fn shell_result(&mut self, result: Option<windows::core::Result<()>>) {
        let ran = result.is_some();
        if let Some(Err(error)) = result {
            // ERROR_CANCELLED / no selection are not failures worth reporting.
            if ![0x800704C7u32, 0x80004005, 0x80070490].contains(&(error.code().0 as u32)) { self.show_message(format!("操作失败：{}", error.message())); }
        }
        // A verb changed the folder (copy, delete, new folder…): re-read it so
        // the painted rows match the Shell view again.
        if ran { self.reload_file_view(); }
        // 固定到快速访问 / 从快速访问取消固定 is carried out by the Shell on its
        // own thread and can land after the menu returns, so the pane is read
        // again a moment later instead of only once.
        if ran { unsafe { SetTimer(Some(self.hwnd), super::TIMER_NAV_REFRESH, 600, None) }; }
        self.refresh_status();
    }

    // ---- pointer --------------------------------------------------------

    pub(super) fn set_hover(&mut self, hit: Hit, crumb: Option<CrumbPart>) {
        if hit == self.hover && crumb == self.hover_crumb { return; }
        let old = self.hover;
        self.hover = hit;
        self.hover_crumb = crumb;
        self.update_tooltip();
        let rows = [self.layout.strip,self.layout.tab_panel, self.layout.nav_row, self.layout.command_row,
            self.layout.search_panel.card, self.layout.bookmarks_row, self.layout.status];
        for row in rows {
            let touches = |h: Hit| self.row_of(h) == Some(row);
            if touches(old) || touches(hit) { self.invalidate_rect(row); }
        }
        if matches!(old, Hit::Splitter) || matches!(hit, Hit::Splitter) { self.invalidate_rect(self.layout.splitter); }
        // The picker footer sits outside the laid-out chrome; hovering it must
        // still repaint the button under the pointer.
        if self.pick.is_some() {
            if let Some(footer) = self.pick_footer() { self.invalidate_rect(footer.bar); }
        }
    }

    fn row_of(&self, hit: Hit) -> Option<LayoutRect> {
        Some(match hit {
            Hit::None | Hit::Splitter => return None,
            Hit::Tab(_) | Hit::TabClose(_) | Hit::NewTab if self.layout.vertical_tabs=>self.layout.tab_panel,
            Hit::Caption | Hit::Tab(_) | Hit::TabClose(_) | Hit::NewTab | Hit::TabList | Hit::Theme | Hit::Settings => self.layout.strip,
            Hit::Search if self.search_panel.open => self.layout.search,
            Hit::SearchPanel(_) => self.layout.search,
            Hit::Back | Hit::Forward | Hit::Up | Hit::Refresh | Hit::Address | Hit::Search => self.layout.nav_row,
            Hit::Command(_) => self.layout.command_row,
            Hit::Bookmark(_) | Hit::BookmarkOverflow | Hit::BookmarksBar => self.layout.bookmarks_row,
            Hit::StatusDetails | Hit::StatusTiles | Hit::Status => self.layout.status,
            Hit::PickBar | Hit::PickAccept | Hit::PickCancel => return None,
        })
    }

    fn update_tooltip(&mut self) {
        if self.tooltip.0.is_null() { return; }
        let tab_title = |i: usize| self.session.tabs.get(i).map(|t| t.current().address()).unwrap_or_default();
        let (text, rect): (String, LayoutRect) = match self.hover {
            Hit::Tab(i) => (tab_title(i), self.layout.tabs.iter().find(|t| t.index == i).map(|t| t.rect).unwrap_or_default()),
            Hit::TabClose(i) => ("关闭标签页 (Ctrl+W)".into(), self.layout.tabs.iter().find(|t| t.index == i).map(|t| t.close).unwrap_or_default()),
            Hit::NewTab => ("新建标签页 (Ctrl+T)".into(), self.layout.new_tab),
            Hit::TabList => (format!("所有标签页（{} 个）", self.session.tabs.len()), self.layout.tab_list),
            Hit::Theme => (format!("主题：{}", match self.session.ui.appearance.color_scheme {
                zsdesk_core::model::explorer::ColorScheme::System => "跟随系统",
                zsdesk_core::model::explorer::ColorScheme::Light => "浅色",
                zsdesk_core::model::explorer::ColorScheme::Dark => "深色",
            }), self.layout.theme_button),
            Hit::Settings => ("设置".into(), self.layout.settings_button),
            Hit::Back => ("后退 (Alt+左箭头)".into(), self.layout.back),
            Hit::Forward => ("前进 (Alt+右箭头)".into(), self.layout.forward),
            Hit::Up => ("上移到上一级 (Alt+上箭头)".into(), self.layout.up),
            Hit::Refresh => ("刷新 (F5)".into(), self.layout.refresh),
            Hit::Search => ("搜索文件和文件夹 (Ctrl+F)".into(), self.layout.search),
            Hit::SearchPanel(action) => {
                let panel = &self.layout.search_panel;
                match action {
                    SearchPanelHit::Category(index) => {
                        let labels = ["全部文件和文件夹", "只显示文件夹", "只显示文档", "只显示图片", "只显示视频", "只显示音频"];
                        (labels.get(index as usize).copied().unwrap_or("").into(), panel.categories.get(index as usize).copied().unwrap_or_default())
                    }
                    SearchPanelHit::Scope => {
                        let scope = self.search_controls().scope.map(|path| path.to_string_lossy().into_owned()).unwrap_or_else(|| "全部磁盘".into());
                        (format!("搜索范围：{scope}；点击更改"), panel.scope)
                    }
                    SearchPanelHit::Sort => ("更改全部搜索结果的排序方式".into(), panel.sort),
                    SearchPanelHit::Previous => ("上一页搜索结果".into(), panel.previous),
                    SearchPanelHit::Next => ("下一页搜索结果".into(), panel.next),
                    SearchPanelHit::Clear => ("清空搜索内容".into(), panel.clear),
                    SearchPanelHit::Close => ("关闭搜索并返回原文件夹 (Esc)".into(), panel.close),
                    SearchPanelHit::Submit => ("开始搜索 (Enter)".into(), panel.submit),
                    SearchPanelHit::IndexSettings => ("打开 Everything 索引设置".into(), panel.index_settings),
                    SearchPanelHit::Retry => if let Some(error) = self.search_controls().error {
                        (format!("重试搜索：{error}"), panel.retry)
                    } else { (String::new(), LayoutRect::default()) },
                }
            }
            Hit::Command(id) => (id.tooltip().into(), self.layout.command_rect(id).unwrap_or_default()),
            Hit::Bookmark(i) => (self.session.bookmarks.get(i).map(|b| b.target.address()).unwrap_or_default(), self.layout.bookmarks.get(i).copied().unwrap_or_default()),
            Hit::StatusDetails => ("在窗口中显示每一项的相关信息 (Ctrl+Shift+6)".into(), self.layout.status_details),
            Hit::StatusTiles => ("使用大缩略图显示项 (Ctrl+Shift+2)".into(), self.layout.status_tiles),
            _ => (String::new(), LayoutRect::default()),
        };
        self.tooltip_text = wide(&text);
        unsafe { SendMessageW(self.tooltip, TTM_POP, None, None); }
        let info = TTTOOLINFOW { cbSize: size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_SUBCLASS, hwnd: self.hwnd, uId: 1,
            rect: win_rect(rect), lpszText: PWSTR(self.tooltip_text.as_mut_ptr()), ..Default::default() };
        unsafe {
            SendMessageW(self.tooltip, TTM_NEWTOOLRECTW, None, Some(LPARAM(&info as *const TTTOOLINFOW as isize)));
            SendMessageW(self.tooltip, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&info as *const TTTOOLINFOW as isize)));
        }
    }

    pub(super) fn mouse_move(&mut self, p: POINT, _keys: usize) {
        if !self.tracking_mouse {
            let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            self.tracking_mouse = unsafe { TrackMouseEvent(&mut track) }.is_ok();
        }
        if self.drag_edit_selection(p) { return; }
        // A held pinned row turns into a reorder once the pointer leaves the
        // press point, the same threshold the file list uses for its drag.
        if self.tree_press.is_some() {
            if unsafe { GetKeyState(VK_LBUTTON.0 as i32) } < 0 {
                if self.tree_drag_move(p) { return; }
            } else {
                self.tree_press = None;
                self.tree_drag = None;
                self.nav_tree.set_drop_line(None);
            }
        }
        // A held row press turns into a Shell drag once the pointer moves far
        // enough: the drawn list has no Shell view behind it to start one.
        if self.view_press.is_some() {
            if unsafe { GetKeyState(VK_LBUTTON.0 as i32) } < 0 {
                if self.drag_view(p) { return; }
            } else {
                self.view_press = None;
                if unsafe { GetCapture() } == self.hwnd { let _ = unsafe { ReleaseCapture() }; }
            }
        }
        // A column boundary owns the pointer while it is held, exactly like
        // the scrollbar thumb: both keep following it outside the pane.
        if self.view_drag_divider(p) { return; }
        // The scrollbar thumb follows the pointer even outside the pane, which
        // is what makes a long list draggable at all.
        if self.view_drag_bar(p) { return; }
        if let Some((start_x, start_w)) = self.splitter_drag {
            let width = (start_w + p.x - start_x).max(self.s(zsdesk_ui::chrome::MIN_TREE_W));
            let dip = (width as i64 * 96 / self.dpi as i64) as i32;
            if dip != self.session.ui.tree_width {
                self.session.ui.tree_width = dip.clamp(120, 800);
                self.relayout();
                self.position_children();
            }
            return;
        }
        if let Some(mut drag) = self.tab_drag {
            let threshold = unsafe { GetSystemMetricsForDpi(if self.layout.vertical_tabs { SM_CYDRAG } else { SM_CXDRAG }, self.dpi) };
            let axis=if self.layout.vertical_tabs{p.y}else{p.x};
            if !drag.moved && (axis - drag.start_axis).abs() > threshold { drag.moved = true; }
            if drag.moved {
                // Leaving the window turns the drag into a detach: the card
                // follows the pointer and releasing there opens a window.
                if self.pointer_outside(p) {
                    self.show_detach_card(drag.index, p);
                } else {
                    self.hide_detach_card();
                    let target = self.layout.tab_drag_target(p.x, p.y);
                    if let Some(target) = target.filter(|&t| t != drag.index && t < self.session.tabs.len()) {
                        let tab = self.session.tabs.remove(drag.index);
                        self.session.tabs.insert(target, tab);
                        self.session.active_tab = target;
                        drag.index = target;
                        self.relayout();
                        self.invalidate_rect(if self.layout.vertical_tabs { self.layout.tab_panel } else { self.layout.strip });
                    }
                }
            }
            self.tab_drag = Some(drag);
            return;
        }
        // The picker's footer floats over the content, so it answers first.
        if let Some(hit) = self.pick_hit(p.x, p.y) { self.set_hover(hit, None); return; }
        self.tree_hover(p);
        if self.custom_tree() && self.tree_rect().contains(p.x as f32, p.y as f32) {
            self.set_hover(Hit::None, None);
            return;
        }
        if self.view_hover(p) { self.set_hover(Hit::None, None); return; }
        let hit = self.layout.hit(p.x, p.y);
        let crumb = if hit == Hit::Address { self.crumb_at(p.x, p.y) } else { None };
        self.set_hover(hit, crumb);
    }

    pub(super) fn mouse_down(&mut self, p: POINT) {
        // The picker footer owns every press inside it, over any content.
        if let Some(hit) = self.pick_hit(p.x, p.y) {
            self.end_address_edit();
            self.pressed = Some(hit);
            if let Some(footer) = self.pick_footer() { self.invalidate_rect(footer.bar); }
            return;
        }
        // Self-drawn fields: the native control paints nothing, so the caret has
        // to be placed here. A click on an unfocused search box still selects
        // everything, the way the panel has always opened.
        if let Some(edit) = self.visible_edit_at(p) {
            if edit == self.search_edit && unsafe { GetFocus() } != edit {
                unsafe { self.open_integrated_search() };
                self.edit_drag = Some(edit.0 as isize);
                return;
            }
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
            if self.focus_edit_at(p, shift) { return; }
        }
        if self.custom_tree() && self.tree_rect().contains(p.x as f32, p.y as f32) {
            self.end_address_edit();
            // A pinned quick-access row starts a reorder instead of opening on
            // the press; every other row keeps navigating immediately.
            if let nav_tree::NavHit::Row(index) = self.tree_hit(p) {
                if self.nav_tree.is_pinned_root(index) {
                    let _ = unsafe { SetCapture(self.hwnd) };
                    self.tree_press(p, index);
                    return;
                }
            }
            self.tree_click(p);
            return;
        }
        if self.custom_view && self.view_hit(p).is_some() {
            // Clicking the list takes the focus off the address box first.
            self.end_address_edit();
            let _ = unsafe { SetFocus(Some(self.hwnd)) };
            let (control, shift) = unsafe { (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0) };
            self.view_click(p, control, shift);
            return;
        }
        let hit = self.layout.hit(p.x, p.y);
        if hit != Hit::Address { self.end_address_edit(); }
        self.pressed = Some(hit);
        match hit {
            Hit::Tab(i) => {
                unsafe { self.select_tab(i); }
                self.tab_drag = Some(TabDrag { index: self.session.active_tab, start_axis: if self.layout.vertical_tabs{p.y}else{p.x}, moved: false });
                unsafe { SetCapture(self.hwnd); }
            }
            Hit::Splitter => { self.splitter_drag = Some((p.x, self.layout.tree.width)); unsafe { SetCapture(self.hwnd); } }
            Hit::Address if self.crumb_at(p.x, p.y).is_none() && !self.address_editing => { self.pressed = None; unsafe { self.focus_address(); } return; }
            Hit::Search => { self.pressed = None; unsafe { self.open_integrated_search(); } return; }
            Hit::SearchPanel(_) => unsafe { let _ = SetCapture(self.hwnd); },
            Hit::None | Hit::Status | Hit::BookmarksBar => {}
            _ => unsafe { let _ = SetCapture(self.hwnd); },
        }
        if let Some(row) = self.row_of(hit) { self.invalidate_rect(row); }
    }

    pub(super) fn mouse_up(&mut self, p: POINT) {
        let pressed = self.pressed.take();
        // A press that never left its row is a plain click, and stops being a
        // candidate for a drag here.
        self.view_press = None;
        let had_capture = unsafe { GetCapture() } == self.hwnd;
        // The navigation pane's press is answered before any other release
        // path: it either reorders the pinned group or opens the row.
        if self.finish_tree_drag(p) {
            if had_capture { let _ = unsafe { ReleaseCapture() }; }
            return;
        }
        if self.end_edit_drag() {
            if had_capture { let _ = unsafe { ReleaseCapture() }; }
            return;
        }
        if self.end_view_drag_divider() {
            if had_capture { let _ = unsafe { ReleaseCapture() }; }
            return;
        }
        if self.end_view_drag_bar() {
            if had_capture { let _ = unsafe { ReleaseCapture() }; }
            return;
        }
        if self.splitter_drag.take().is_some() { if had_capture { let _ = unsafe { ReleaseCapture() }; } self.save(); self.invalidate(); return; }
        if let Some(drag) = self.tab_drag.take() {
            if had_capture { let _ = unsafe { ReleaseCapture() }; }
            self.hide_detach_card();
            let outside = self.pointer_outside(p);
            if drag.moved {
                // Released over another file window: the tab moves there. Any
                // other spot outside this window gives the folder its own window.
                if outside {
                    if unsafe { !self.merge_tab(drag.index, p) } { unsafe { self.detach_tab(drag.index, p); } }
                } else { self.save(); }
            }
            return;
        }
        if had_capture { let _ = unsafe { ReleaseCapture() }; }
        if let Some(hit) = self.pick_hit(p.x, p.y) {
            // A press that was never recorded still counts: the first click on
            // an inactive picker activates it, and the answer the user aimed at
            // must not be dropped because of that.
            if pressed == Some(hit) || pressed.is_none() {
                match hit {
                    Hit::PickAccept => self.confirm_pick(),
                    Hit::PickCancel => { unsafe { let _ = DestroyWindow(self.hwnd); } }
                    _ => {}
                }
            }
            if let Some(footer) = self.pick_footer() { self.invalidate_rect(footer.bar); }
            return;
        }
        let hit = self.layout.hit(p.x, p.y);
        if let Some(row) = self.row_of(hit) { self.invalidate_rect(row); }
        if pressed != Some(hit) { return; }
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        match hit {
            Hit::TabClose(i) => unsafe { self.close_tab(i) },
            Hit::NewTab => unsafe { self.new_tab(ShellLocation::ThisPc) },
            Hit::TabList => unsafe { self.tab_list_menu() },
            Hit::Theme => self.theme_menu(),
            Hit::Settings => self.open_settings(),
            Hit::Back => unsafe { self.execute(Command::Back) },
            Hit::Forward => unsafe { self.execute(Command::Forward) },
            Hit::Up => unsafe { self.execute(Command::Up) },
            Hit::Refresh => unsafe { self.execute(Command::Refresh) },
            Hit::SearchPanel(action) => unsafe { self.search_panel_action(action) },
            Hit::Address => if let Some(part) = self.crumb_at(p.x, p.y) { unsafe { self.crumb_click(part, ctrl); } },
            Hit::Command(id) => unsafe { self.command(id) },
            Hit::Bookmark(i) => unsafe { self.open_bookmark(i, ctrl) },
            Hit::BookmarkOverflow => unsafe { self.bookmarks_overflow() },
            Hit::StatusDetails => if self.custom_view { self.choose_view("details") } else { self.set_view(menus::view_choice("details")) },
            Hit::StatusTiles => if self.custom_view { self.choose_view("large") } else { self.set_view(menus::view_choice("large")) },
            _ => {}
        }
    }

    /// True when the captured pointer has left this window's client area. A few
    /// DIP of slack keeps the card from flickering along the frame.
    fn pointer_outside(&self, p: POINT) -> bool {
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() { return false; }
        let margin = zsdesk_ui::chrome::scale(6, self.dpi);
        p.x < -margin || p.y < -margin || p.x >= client.right + margin || p.y >= client.bottom + margin
    }

    /// Removes the detach card; the drag itself keeps going.
    pub(super) fn hide_detach_card(&mut self) {
        if let Some(ghost) = self.drag_ghost.as_mut() { ghost.hide(); }
    }

    /// Cancels a tab drag: the card belongs to the drag and goes with it.
    pub(super) fn cancel_tab_drag(&mut self) { self.hide_detach_card(); }

    /// Follows the pointer with the card while the dragged tab is outside.
    fn show_detach_card(&mut self, index: usize, p: POINT) {
        let Some(title) = self.session.tabs.get(index).map(|tab| tab.current().title()) else { return };
        let mut screen = p;
        let _ = unsafe { ClientToScreen(self.hwnd, &mut screen) };
        // Over another file window the release merges the two windows; the card
        // says which one will happen.
        let last = self.session.tabs.len() <= 1;
        let hint = if super::tab_transfer::target(&self.config_path, screen, self.hwnd).is_some() {
            "松开以合并到该窗口"
        } else if last {
            // The window must keep showing a folder: dragging its only tab
            // somewhere else would leave an empty window behind.
            "拖到另一个窗口以合并"
        } else {
            "松开以在新窗口中打开"
        };
        if self.drag_ghost.is_none() {
            self.drag_ghost = super::tab_ghost::TabGhost::new(self.hwnd, self.dpi);
        }
        if let Some(ghost) = self.drag_ghost.as_mut() {
            ghost.present(screen, &title, hint, self.dark, self.palette);
        }
    }

    /// Drops the tab at `index` into its own window under the pointer, the way
    /// a browser detaches a tab. The folder opens first, so a failure leaves
    /// the tab where it was.
    unsafe fn detach_tab(&mut self, index: usize, p: POINT) {
        if self.session.tabs.len() <= 1 {
            self.show_message("先把标签拖到另一个窗口才能合并；只有一个标签页时不能拖出新窗口".into());
            return;
        }
        let Some(location) = self.session.tabs.get(index).map(|tab| tab.current().clone()) else { return };
        // A search result tab is a query, not a folder: there is nothing to
        // show in a new window.
        if matches!(location, ShellLocation::Search { .. }) {
            self.show_message("搜索结果不能拖出为新窗口".into());
            return;
        }
        let mut screen = p;
        let _ = unsafe { ClientToScreen(self.hwnd, &mut screen) };
        crate::runtime::trace(&format!("tab-detach index={index} active={} drop={}x{} tabs={:?}", self.session.active_tab,
            screen.x, screen.y, self.session.tabs.iter().map(|tab| tab.current().title()).collect::<Vec<_>>()));
        unsafe { self.capture_active(); }
        self.open_in_new_window_at(location, None, Some((screen.x, screen.y)));
        unsafe { self.remove_left_tab(index); }
    }

    /// Hands the dragged tab to the file window under the pointer, merging the
    /// two windows. False means there is no such window, so the caller opens a
    /// new one instead.
    unsafe fn merge_tab(&mut self, index: usize, p: POINT) -> bool {
        let mut screen = p;
        if !unsafe { ClientToScreen(self.hwnd, &mut screen) }.as_bool() { return false; }
        let Some(target) = super::tab_transfer::target(&self.config_path, screen, self.hwnd) else { return false };
        // The tab the user dragged is the active one; its view is captured so
        // the tab leaves the window in the state it was shown in.
        unsafe { self.capture_active(); }
        let Some(tab) = self.session.tabs.get(index).cloned() else { return false };
        // A search result is a query scoped to this window's search panel.
        if matches!(tab.current(), ShellLocation::Search { .. }) { return false; }
        let transfer = super::tab_transfer::Transfer { tab, at: Some((screen.x, screen.y)) };
        if !super::tab_transfer::send(target, &transfer) { return false; }
        crate::runtime::trace(&format!("tab-merge index={index} target={:?}", target.0));
        unsafe { self.remove_left_tab(index); }
        true
    }

    /// Removes a tab that now lives in another window (merged or detached) and
    /// keeps a neighbour active. Merging the only tab away closes this window:
    /// it would have nothing left to show.
    unsafe fn remove_left_tab(&mut self, index: usize) {
        let active = self.session.active_tab;
        let was_active = active == index;
        self.session.tabs.remove(index);
        if self.session.tabs.is_empty() {
            crate::runtime::trace("tab-merge source window closes");
            // Nothing is left to show and the folder now lives in the other
            // window. From here on the window only runs its teardown.
            self.closing = true;
            // Posted, not sent: this runs inside the window's own mouse-up.
            unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).ok(); }
            return;
        }
        self.session.active_tab = active_after_detach(active, index, self.session.tabs.len());
        unsafe { self.rebuild_tabs(); }
        // The shell view still shows the folder that left when that tab was the
        // active one; otherwise the remaining tab is already on screen.
        if was_active { unsafe { self.navigate_current(); } }
        self.save();
    }

    pub(super) fn middle_click(&mut self, p: POINT) {
        match self.layout.hit(p.x, p.y) {
            Hit::Tab(i) | Hit::TabClose(i) => unsafe { self.close_tab(i) },
            Hit::Bookmark(i) => unsafe { self.open_bookmark(i, true) },
            Hit::Address => if let Some(CrumbPart::Crumb(i)) = self.crumb_at(p.x, p.y) {
                let location = self.crumbs[i].location.clone();
                unsafe { self.new_tab(location); }
            },
            _ => {}
        }
    }

    pub(super) fn right_click(&mut self, p: POINT) {
        if self.custom_tree() && self.tree_rect().contains(p.x as f32, p.y as f32) {
            // A row hands its identity to the Shell, which builds the menu
            // Explorer shows in its own pane (固定到快速访问, 管理, 格式化为 …).
            // Right-clicking a row selects it without navigating, and empty
            // space inside the pane keeps the old behaviour of no menu.
            match self.tree_hit(p) {
                nav_tree::NavHit::Row(index) | nav_tree::NavHit::Chevron(index) => {
                    let _ = unsafe { SetFocus(Some(self.hwnd)) };
                    unsafe { self.tree_context_menu(p, index) };
                }
                nav_tree::NavHit::Empty => {}
            }
            return;
        }
        if self.custom_view && self.view_hit(p).is_some() {
            unsafe { self.view_context_menu(p); }
            return;
        }
        match self.layout.hit(p.x, p.y) {
            Hit::Tab(i) | Hit::TabClose(i) => unsafe { self.tab_menu(i) },
            Hit::Bookmark(i) => unsafe { self.bookmark_menu(i) },
            Hit::BookmarksBar | Hit::BookmarkOverflow => unsafe { self.bookmarks_bar_menu() },
            Hit::Address => {
                let target = match self.crumb_at(p.x, p.y) { Some(CrumbPart::Crumb(i)) => self.crumbs[i].location.clone(), _ => self.current_location().clone() };
                let spec = menus::menu(vec![
                    menus::item("在新窗口中打开", "open-tab"),
                    menus::item("复制地址", "copy"),
                    menus::item("编辑地址", "edit"),
                ]);
                match popup(self.hwnd, &spec, None).as_deref() {
                    Some("open-tab") => unsafe { self.new_tab(target) },
                    Some("copy") => set_clipboard_text(self.hwnd, &target.address()),
                    Some("edit") => unsafe { self.focus_address() },
                    _ => {}
                }
            }
            _ => {}
        }
    }

    unsafe fn crumb_click(&mut self, part: CrumbPart, new_tab: bool) {
        match part {
            CrumbPart::Crumb(i) => {
                let location = self.crumbs[i].location.clone();
                if new_tab { unsafe { self.new_tab(location); } } else { unsafe { self.navigate_to(location); } }
            }
            CrumbPart::Chevron(i) => {
                let rect = self.crumb_slots.iter().find(|s| s.part == part).map(|s| s.rect);
                self.open_chevron = Some(part);
                self.invalidate_rect(self.layout.nav_row);
                let children = unsafe { zsdesk_windows::shell::child_folders(&self.crumbs[i].location, 400) };
                let items: Vec<MenuItemSpec> = if children.is_empty() {
                    vec![menus::entry("（没有子文件夹）", "none", false, false)]
                } else {
                    children.iter().enumerate().map(|(n, c)| menus::item(&c.title.replace('&', "&&"), &format!("c{n}"))).collect()
                };
                let choice = popup(self.hwnd, &menus::menu(items), rect);
                self.open_chevron = None;
                self.invalidate_rect(self.layout.nav_row);
                if let Some(n) = choice.and_then(|c| c.strip_prefix('c').and_then(|n| n.parse::<usize>().ok())) {
                    if let Some(child) = children.get(n) { unsafe { self.navigate_to(child.location.clone()); } }
                }
            }
            CrumbPart::Overflow => {
                let shown = self.crumb_slots.iter().find_map(|s| match s.part { CrumbPart::Crumb(i) => Some(i), _ => None }).unwrap_or(0);
                let items: Vec<MenuItemSpec> = self.crumbs[..shown].iter().enumerate().rev()
                    .map(|(n, c)| menus::item(&c.title.replace('&', "&&"), &format!("c{n}"))).collect();
                let rect = self.crumb_slots.first().map(|s| s.rect);
                if let Some(n) = popup(self.hwnd, &menus::menu(items), rect).and_then(|c| c.strip_prefix('c').and_then(|n| n.parse::<usize>().ok())) {
                    let location = self.crumbs[n].location.clone();
                    unsafe { self.navigate_to(location); }
                }
            }
        }
    }

    // ---- command bar ----------------------------------------------------

    unsafe fn command(&mut self, id: CommandId) {
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let hwnd = self.hwnd;
        match id {
            CommandId::New => {
                let rect = self.layout.command_rect(id).unwrap_or_default();
                let point = self.screen_point(rect.x, rect.bottom());
                let result = self.browser.as_ref().map(|b| b.show_new_menu(hwnd, point));
                self.shell_result(result);
            }
            CommandId::Cut => { if !self.search_shortcut(keyboard::FileShortcut::Cut) { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "cut", false)); self.shell_result(r); } }
            CommandId::Copy => { if !self.search_shortcut(keyboard::FileShortcut::Copy) { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "copy", false)); self.shell_result(r); } }
            CommandId::Paste => { if !self.search_shortcut(keyboard::FileShortcut::Paste) { let r = self.browser.as_ref().map(|b| b.invoke_background(hwnd, "paste")); self.shell_result(r); } }
            CommandId::Rename => {
                if self.custom_view {
                    if let Some(index) = self.file_view.focus() { unsafe { self.begin_view_rename(index); } }
                } else {
                    let r = self.browser.as_ref().map(|b| b.rename_selection());
                    self.shell_result(r);
                }
            }
            CommandId::Share => { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "Windows.ModernShare", false)); self.shell_result(r); }
            CommandId::Delete => { if !self.search_shortcut(keyboard::FileShortcut::Delete { permanent: shift }) { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "delete", shift)); self.shell_result(r); } }
            CommandId::Sort => unsafe {
                if matches!(self.current_location(), ShellLocation::Search { .. }) {
                    self.search_panel_action(SearchPanelHit::Sort);
                } else { self.sort_menu(); }
            },
            CommandId::View => unsafe { self.view_menu() },
            CommandId::More => unsafe { self.more_menu() },
            CommandId::DetailsPane => unsafe { self.execute(Command::ToggleDetails) },
            CommandId::EmptyRecycle => unsafe { self.empty_recycle_bin() },
            CommandId::PreviewPane => unsafe { self.execute(Command::TogglePreview) },
        }
        self.focus_view();
    }

    /// Empties the Recycle Bin from the command bar.
    ///
    /// The confirmation stays — the bin is the last stop before the files are
    /// gone — but it is asked here instead of by the Shell, because the Shell's
    /// own path keeps the caller busy for the whole deletion: its progress
    /// window, its sound and its per-item enumeration all run on the thread
    /// that asked, which is the thread that paints this window. So the click
    /// asks, and a worker does the emptying with `NOPROGRESSUI | NOSOUND`,
    /// leaving the window responsive and reporting back through
    /// `ACTION_EMPTY_RECYCLE_DONE`.
    unsafe fn empty_recycle_bin(&mut self) {
        use windows::Win32::UI::Shell::SHEmptyRecycleBinW;
        if self.empty_bin_running { return; }
        let question = wide("清空回收站？\n\n回收站里的所有项目都会被永久删除，无法撤销。");
        let title = wide("清空回收站");
        let answer = unsafe {
            MessageBoxW(Some(self.hwnd), pcwstr(&question), PCWSTR(title.as_ptr()),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2)
        };
        if answer != IDYES { return; }
        // NOCONFIRMATION: already asked. NOPROGRESSUI | NOSOUND: the two things
        // that made a fast deletion feel slow.
        const FLAGS: u32 = 0x1 | 0x2 | 0x4;
        self.empty_bin_running = true;
        self.show_message("正在清空回收站…".to_owned());
        let window = self.hwnd.0 as isize;
        let spawned = std::thread::Builder::new().name("zsdesk-empty-bin".to_owned()).spawn(move || {
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
            let hwnd = HWND(window as *mut _);
            let result = unsafe {
                let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
                let result = SHEmptyRecycleBinW(Some(hwnd), PCWSTR::null(), FLAGS);
                if initialized { CoUninitialize(); }
                result
            };
            let code = match result { Ok(()) => 0isize, Err(error) => error.code().0 as isize };
            // The window may be gone by now; posting is still the safe way back.
            post(hwnd, WM_ACTION, ACTION_EMPTY_RECYCLE_DONE, code);
        });
        if spawned.is_err() {
            // No worker thread: empty it here rather than do nothing at all.
            let code = match unsafe { SHEmptyRecycleBinW(Some(self.hwnd), PCWSTR::null(), FLAGS) } {
                Ok(()) => 0isize,
                Err(error) => error.code().0 as isize,
            };
            unsafe { self.empty_recycle_bin_finished(code) };
        }
    }

    /// The worker is done: say so and read the folder again.
    unsafe fn empty_recycle_bin_finished(&mut self, code: isize) {
        self.empty_bin_running = false;
        if code == 0 {
            self.show_message("回收站已清空".to_owned());
            unsafe { self.execute(Command::Refresh) };
        } else {
            self.show_message(format!("无法清空回收站：0x{:08X}", code as u32));
        }
    }

    fn screen_point(&self, x: i32, y: i32) -> POINT {
        let mut p = POINT { x, y };
        let _ = unsafe { ClientToScreen(self.hwnd, &mut p) };
        p
    }

    pub(super) fn set_panes(&mut self, preview: bool, details: bool) {
        let details_changed=self.session.ui.show_details!=details;
        self.session.ui.show_preview = preview;
        self.session.ui.show_details = details;
        self.save();
        if !details_changed {unsafe{self.resize();}return;}
        // IExplorerBrowser reads pane visibility only while initializing, so the
        // view is recreated and returns to the same folder, selection and layout.
        unsafe { self.capture_active(); }
        self.cancel_fast_search();self.browser = None;self.browser_role=BrowserRole::Fresh;
        self.pending = None;
        self.queued = None;
        self.shown_tab = None;
        let panes = Panes { preview:false, details };
        let created=if cfg!(test) {
            unsafe { ExplorerBrowserHost::create_transient(self.hwnd, win_rect(self.layout.browser), self.modern, panes) }
        } else { unsafe { ExplorerBrowserHost::create(self.hwnd, win_rect(self.layout.browser), self.modern, panes) } };
        match created {
            Ok(browser) => {browser.set_context_menu_options(crate::context_preferences::native(&self.session.ui.context_menu));self.browser = Some(browser);self.guard_native_view();},
            Err(error) => self.show_message(format!("无法切换窗格：{error}")),
        }
        self.icons.clear();
        unsafe { self.resize(); }
        self.theme_children();
        unsafe { self.navigate_current(); }
        self.invalidate_rect(self.layout.command_row);
    }

    fn set_view(&mut self, choice: Option<menus::ViewChoice>) {
        let Some(choice) = choice else { return };
        if let Some(browser) = &self.browser {
            if let Err(err) = browser.set_view_mode(choice.mode, choice.icon_size) { self.show_message(format!("视图切换失败：{err}")); }
            else { unsafe { self.capture_active(); } self.save(); }
        }
        self.refresh_status();
    }

    /// Switches the drawn list's layout. The hidden Shell view keeps its own
    /// mode, so a folder opened with the drawn list off still looks like
    /// Explorer; only the visible list changes here.
    pub(super) fn choose_view(&mut self, id: &str) {
        // 此电脑 draws device cards; a layout would change nothing but the tick.
        if self.file_view.is_devices() { return; }
        let Some(layout) = file_view::Layout::from_id(id) else { return };
        if !self.file_view.set_layout(layout) { return; }
        self.file_view.set_viewport(self.view_rect(), self.dpi);
        self.refresh_status();
        self.invalidate_rect(self.layout.browser);
        self.invalidate_rect(self.layout.status);
        unsafe { let _ = SetFocus(Some(self.hwnd)); }
    }

    unsafe fn view_menu(&mut self) {
        let (hidden, extensions) = folder_settings();
        let show = ShowState {
            navigation: self.session.ui.show_tree, preview: self.session.ui.show_preview, details: self.session.ui.show_details,
            bookmarks: self.session.ui.show_bookmarks, checkboxes: self.browser.as_ref().is_some_and(|b| b.checkboxes()),
            extensions, hidden,
        };
        let anchor = self.layout.command_rect(CommandId::View);
        let spec = if self.custom_view {
            // 此电脑 draws device cards, so the eight modes would only move a
            // tick; every other folder really changes geometry.
            if self.file_view.is_devices() {
                menus::view_menu_with(self.file_view.layout().id(), show, false)
            } else {
                menus::view_menu_current(self.file_view.layout().id(), show)
            }
        } else {
            let (mode, icon) = self.browser.as_ref().and_then(|b| b.view_mode()).unwrap_or((0, 0));
            menus::view_menu(mode, icon, show)
        };
        let choice = popup(self.hwnd, &spec, anchor);
        match choice.as_deref() {
            Some("show-nav") => {
                self.session.ui.show_tree = !show.navigation; self.save(); unsafe { self.resize(); }
                // A hidden tree is not synced while navigating; catch up when shown again.
                if let Some(tree) = self.tree.as_ref().filter(|_| self.session.ui.show_tree) {
                    let current = self.current_location().clone();
                    if !matches!(current, ShellLocation::Search { .. }) { unsafe { tree.select_location_with_policy(&current,self.navigation_auto_expand()); } }
                }
            }
            Some("show-preview") => self.set_panes(!show.preview, false),
            Some("show-details") => self.set_panes(false, !show.details),
            Some("show-bookmarks") => { self.session.ui.show_bookmarks = !show.bookmarks; self.save(); unsafe { self.resize(); } }
            Some("show-checkboxes") => { if let Some(b) = &self.browser { let _ = b.set_checkboxes(!show.checkboxes); } }
            Some("show-extensions") => { set_folder_settings(None, Some(!show.extensions)); unsafe { self.execute(Command::Refresh); } }
            Some("show-hidden") => { set_folder_settings(Some(!show.hidden), None); unsafe { self.execute(Command::Refresh); } }
            Some(id) => if self.custom_view { self.choose_view(id) } else { self.set_view(menus::view_choice(id)) },
            None => {}
        }
    }

    unsafe fn sort_menu(&mut self) {
        let to_key = |c: Column| match c { Column::Name => SortKey::Name, Column::Modified => SortKey::Modified, Column::Type => SortKey::Type, Column::Size => SortKey::Size, Column::Created => SortKey::Created };
        let to_column = |k: SortKey| match k { SortKey::Name => Column::Name, SortKey::Modified => Column::Modified, SortKey::Type => Column::Type, SortKey::Size => Column::Size, SortKey::Created => Column::Created };
        let to_view = |k: SortKey| match k { SortKey::Name => file_view::SortKey::Name, SortKey::Modified => file_view::SortKey::Modified, SortKey::Type => file_view::SortKey::Kind, SortKey::Size => file_view::SortKey::Size, SortKey::Created => file_view::SortKey::Created };
        let custom = self.custom_view;
        let (current, group) = if custom {
            (self.file_view.sort_order().map(|(key, ascending)| match key {
                file_view::SortKey::Name => (SortKey::Name, ascending),
                file_view::SortKey::Modified => (SortKey::Modified, ascending),
                file_view::SortKey::Kind => (SortKey::Type, ascending),
                file_view::SortKey::Size => (SortKey::Size, ascending),
                file_view::SortKey::Created => (SortKey::Created, ascending),
            }), None)
        } else {
            let Some(browser) = &self.browser else { return };
            (browser.sort().map(|(column, ascending)| (to_key(column), ascending)), browser.group().map(to_key))
        };
        let anchor = self.layout.command_rect(CommandId::Sort);
        // The drawn list has no grouping yet, and 此电脑 keeps its drives in
        // letter order, so sorting it would only move the tick.
        let sortable = !(custom && self.file_view.is_devices());
        let choice = popup(self.hwnd, &menus::sort_menu_with(current, group, !custom, sortable), anchor);
        if custom {
            match choice.as_deref() {
                Some("sort-asc") => { if let Some((key, _)) = self.file_view.sort_order() { self.file_view.sort_by(key, true); } }
                Some("sort-desc") => { if let Some((key, _)) = self.file_view.sort_order() { self.file_view.sort_by(key, false); } }
                Some(id) => { if let Some(key) = menus::sort_key(id) { self.file_view.set_sort(to_view(key)); } }
                None => {}
            }
            self.file_view.set_viewport(self.view_rect(), self.dpi);
            self.invalidate_rect(self.layout.browser);
            return;
        }
        let Some(browser) = &self.browser else { return };
        let (column, ascending) = current.map(|(key, ascending)| (to_column(key), ascending)).unwrap_or((Column::Name, true));
        let result = match choice.as_deref() {
            Some("sort-asc") => browser.set_sort(column, true),
            Some("sort-desc") => browser.set_sort(column, false),
            Some("group-none") => browser.set_group(None),
            Some(id) if id.starts_with("group-") => browser.set_group(menus::sort_key(id).map(to_column)),
            Some(id) => match menus::sort_key(id) { Some(key) => browser.set_sort(to_column(key), ascending), None => Ok(()) },
            None => Ok(()),
        };
        self.shell_result(Some(result));
    }

    unsafe fn more_menu(&mut self) {
        let anchor = self.layout.command_rect(CommandId::More);
        let mut spec=menus::more_menu(self.view_status.selected > 0, crate::edition::NETWORK);
        spec.items.push(MenuItemSpec::Separator);
        spec.items.push(self.search_options_menu());
        let choice = popup(self.hwnd, &spec, anchor);
        if let Some(id)=choice.as_deref(){if unsafe{self.apply_search_option(id)}{return;}}
        let hwnd = self.hwnd;
        match choice.as_deref() {
            Some("select-all") => if let Some(b) = &self.browser { b.select_all(true) },
            Some("select-none") => if let Some(b) = &self.browser { b.select_all(false) },
            Some("select-invert") => {
                let result = self.browser.as_ref().map(|b| b.invert_selection());
                self.shell_result(result);
            }
            Some("copy-path") => self.copy_paths(),
            Some("terminal") => self.open_terminal(),
            Some("properties") => {
                let r = self.browser.as_ref().map(|b| if self.view_status.selected > 0 { b.invoke_selection(hwnd, "properties", false) } else { b.invoke_background(hwnd, "properties") });
                self.shell_result(r);
            }
            Some("folder-options") => open_folder_options(),
            Some("map-drive") if crate::edition::NETWORK => {
                use windows::Win32::NetworkManagement::WNet::{WNetConnectionDialog, RESOURCETYPE_DISK};
                let _ = unsafe { WNetConnectionDialog(hwnd, RESOURCETYPE_DISK.0) };
                if matches!(self.current_location(), ShellLocation::ThisPc) { unsafe { self.execute(Command::Refresh); } }
            }
            Some("disconnect-drive") if crate::edition::NETWORK => {
                use windows::Win32::NetworkManagement::WNet::{WNetDisconnectDialog, RESOURCETYPE_DISK};
                let _ = unsafe { WNetDisconnectDialog(Some(hwnd), RESOURCETYPE_DISK.0) };
                if matches!(self.current_location(), ShellLocation::ThisPc) { unsafe { self.execute(Command::Refresh); } }
            }
            Some("add-netplace") if crate::edition::NETWORK => {
                // System wizard for network locations (SMB shares, FTP sites, WebDAV).
                if std::process::Command::new("rundll32.exe").args(["shwebsvc.dll,AddNetPlaceRunDll"]).spawn().is_err() {
                    self.show_message("无法打开“添加网络位置”向导".into());
                }
            }
            _ => {}
        }
        self.refresh_status();
    }

    fn copy_paths(&mut self) {
        let mut paths = self.browser.as_ref().map(|b| b.selection_paths()).unwrap_or_default();
        if paths.is_empty() { paths.push(self.current_location().address()); }
        let text = paths.iter().map(|p| if p.contains(' ') { format!("\"{p}\"") } else { p.clone() }).collect::<Vec<_>>().join("\r\n");
        set_clipboard_text(self.hwnd, &text);
        self.show_message(format!("已复制 {} 个路径", paths.len()));
    }

    fn open_terminal(&mut self) {
        self.launch_default_terminal();
    }

    /// Opens the settings dialog. Every preference lives there; the gear is the
    /// only entry point left in the title strip.
    fn open_settings(&mut self) {
        if let Err(error) = crate::settings::open(self.hwnd, &self.config_path) {
            self.show_message(format!("无法打开设置：{error:#}"));
        }
    }

    /// Runs one application action by id. The settings dialog sends the ids it
    /// cannot perform itself back through `WM_SETTINGS_ACTION`, so the dialog
    /// and the shell window share a single implementation.
    pub(super) unsafe fn run_app_action(&mut self, choice: Option<&str>) {
        match choice {
            Some("new-window" | "new-tab") => unsafe { self.new_tab(ShellLocation::ThisPc) },
            Some("quick-search") => unsafe{self.execute(Command::FocusSearch)},
            Some("quick-search-settings") => unsafe { self.search_settings_menu(); },
            Some(id @ ("search-index-settings" | "search-everything-service")) => { self.search_engine_menu_action(id); },
            Some("search-everything-program") => {
                match crate::fast_search::everything::choose_executable(self.hwnd) {
                    Ok(Some(path))=>{self.session.ui.everything_executable=Some(path);self.session.ui.search_backend=zsdesk_core::model::explorer::SearchBackendPreference::Everything;self.save();self.search_backend_changed();},
                    Ok(None)=>{},Err(error)=>self.show_message(error.to_string()),
                }
            },
            Some("search-rebuild-index") => {
                self.rebuild_search_index();
            },
            Some("routing-settings") => self.show_routing_settings(),
            Some(id @ ("integration-off" | "integration-context" | "integration-default" | "integration-restore")) => self.set_integration(id),
            Some("integration-recycle") => self.set_recycle_bin_takeover(),
            Some("integration-forward") => {self.session.ui.forward_unhandled_windows=!self.session.ui.forward_unhandled_windows;self.save();let _=crate::quick_search::start_if_enabled(&self.config_path);},
            Some("bookmark") => self.add_current_bookmark(),
            Some("folder-options") => open_folder_options(),
            Some("shortcuts") => {
                let text = wide(SHORTCUTS);
                unsafe { MessageBoxW(Some(self.hwnd), pcwstr(&text), PCWSTR(wide("键盘快捷键").as_ptr()), MB_OK | MB_ICONINFORMATION); }
            }
            Some("about") => {
                let mut parts = vec!["单标签文件管理器"];
                if crate::edition::NETWORK { parts.push("FTP / SSH 访问"); }
                let text = wide(&format!("ZSDesk {} {}\n\nWindows 11 风格：{}。\n界面设计基于 ZSUI，内容区为系统 Shell 视图。", env!("CARGO_PKG_VERSION"), crate::edition::name(), parts.join("、")));
                unsafe { MessageBoxW(Some(self.hwnd), pcwstr(&text), PCWSTR(wide("关于 ZSDesk").as_ptr()), MB_OK | MB_ICONINFORMATION); }
            }
            _ => {}
        }
    }

    /// Index administration is reached only through explicit menu actions.
    fn search_engine_menu_action(&mut self, id: &str) -> bool {
        match id {
            "search-index-settings" => self.launch_search_settings(false),
            "search-everything-service" => self.launch_search_settings(true),
            _ => return false,
        };
        true
    }

    /// 规划 §6.1.8: per-user takeover with backup and one-click restore.
    fn set_integration(&mut self, id: &str) {
        use zsdesk_windows::integration::{self, Integration};
        let level = match id { "integration-context" => Integration::ContextMenu, "integration-default" => Integration::Default, _ => Integration::Off };
        let recycle = self.session.ui.recycle_bin_takeover;
        if level == Integration::Default {
            let scope = if recycle { "Win+E、文件夹、磁盘、桌面“此电脑”和“回收站”" } else { "Win+E、文件夹、磁盘和桌面“此电脑”" };
            let text = wide(&format!("{scope}将用 ZSDesk 打开（仅当前用户）。\n\n修改前会备份原有设置，可随时在“设置 → 系统集成 → 恢复系统资源管理器”中还原。\n\n继续？"));
            if unsafe { MessageBoxW(Some(self.hwnd), pcwstr(&text), PCWSTR(wide("默认用 ZSDesk 打开").as_ptr()), MB_OKCANCEL | MB_ICONQUESTION) } != IDOK { return; }
        }
        let Ok(exe) = std::env::current_exe() else { return };
        let backup = self.config_path.with_file_name("takeover-backup.json");
        match integration::apply(level, &exe, &backup, recycle) {
            Ok(()) => {
                let message=match level {
                Integration::Off => "已恢复接管前的文件夹设置".into(),
                Integration::ContextMenu => "已添加右键菜单“使用 ZSDesk 打开”".into(),
                Integration::Default if recycle => "Win+E、文件夹、磁盘、此电脑和回收站将默认用 ZSDesk 打开".into(),
                Integration::Default => "Win+E、文件夹、磁盘和此电脑将默认用 ZSDesk 打开".into(),
                };self.show_message(message);
                if let Err(error)=crate::routing_control::configure(&self.config_path,level==Integration::Default,self.hwnd){self.show_message(format!("文件夹设置已保存；文件位置转发未更新：{error}"));}
                if let Err(error)=crate::quick_search::start_if_enabled(&self.config_path){self.show_message(format!("后台接管未启动：{error}"));}
            },
            Err(error) => self.show_message(format!("系统集成失败，已回滚：{error}")),
        }
    }

    /// Turns the desktop Recycle Bin verb on or off without touching the other
    /// owned verbs; the switch is stored per profile so it survives restarts.
    fn set_recycle_bin_takeover(&mut self) {
        use zsdesk_windows::integration::{self, Integration};
        let recycle = !self.session.ui.recycle_bin_takeover;
        self.session.ui.recycle_bin_takeover = recycle;
        self.save();
        if integration::current() != Integration::Default { return; }
        let Ok(exe) = std::env::current_exe() else { return };
        let backup = self.config_path.with_file_name("takeover-backup.json");
        match integration::upgrade_default(&exe, &backup, recycle) {
            Ok(_) => {}
            Err(error) => {
                self.session.ui.recycle_bin_takeover = !recycle;
                self.save();
                self.show_message(format!("回收站接管更新失败：{error}"));
                return;
            }
        }
        if !recycle || integration::recycle_bin_enabled(&exe) == recycle {
            self.show_message(if recycle { "桌面回收站已在 ZSDesk 中打开".into() } else { "桌面回收站已交还系统资源管理器".into() });
        } else {
            self.show_message("回收站接管未生效：请在“设置 → 系统集成”中重新选择“默认打开文件夹、磁盘和此电脑”".into());
        }
    }

    /// Title-bar colour mode switch: light, dark or follow Windows.
    fn theme_menu(&mut self) {
        let spec = menus::theme_menu(&self.session.ui.appearance);
        let Some(choice) = popup(self.hwnd, &spec, Some(self.layout.theme_button)) else { return };
        if !menus::apply_appearance(&mut self.session.ui.appearance, &choice) { return; }
        // Everything that reads the palette — panes, chrome, DWM frame, Shell
        // controls — is redrawn from one place.
        self.refresh_system_theme();
        self.save();
        let mode = match self.session.ui.appearance.color_scheme {
            zsdesk_core::model::explorer::ColorScheme::System => "主题：跟随系统",
            zsdesk_core::model::explorer::ColorScheme::Light => "主题：浅色",
            zsdesk_core::model::explorer::ColorScheme::Dark => "主题：深色",
        };
        self.show_message(mode.into());
    }

    unsafe fn tab_list_menu(&mut self) {
        let titles: Vec<String> = self.session.tabs.iter().map(|t| t.current().title()).collect();
        let spec = menus::tab_list_menu(&titles, self.session.active_tab, !self.closed_tabs.is_empty());
        match popup(self.hwnd, &spec, Some(self.layout.tab_list)).as_deref() {
            Some("restore") => unsafe { self.reopen_tab() },
            Some(id) => if let Some(i) = id.strip_prefix("tab-").and_then(|n| n.parse().ok()) { unsafe { self.select_tab(i); } },
            None => {}
        }
    }

    unsafe fn tab_menu(&mut self, index: usize) {
        if index >= self.session.tabs.len() { return; }
        let spec = menus::tab_menu(self.session.tabs.len(), index, !self.closed_tabs.is_empty());
        match popup(self.hwnd, &spec, None).as_deref() {
            Some("new") => unsafe { self.new_tab(ShellLocation::ThisPc) },
            Some("duplicate") => { let location = self.session.tabs[index].current().clone(); unsafe { self.new_tab(location); } }
            Some("bookmark") => { let l = self.session.tabs[index].current().clone(); self.add_bookmark(l.title(), l); }
            Some("close") => unsafe { self.close_tab(index) },
            Some("restore") => unsafe { self.reopen_tab() },
            Some(action @ ("close-others" | "close-right")) => unsafe { self.close_group(index, action == "close-right") },
            _ => {}
        }
    }

    unsafe fn close_group(&mut self, index: usize, right_only: bool) {
        let keep = self.session.tabs[index].id;
        let old = self.session.active_tab().id;
        unsafe { self.capture_active(); }
        let mut position = 0;
        self.session.tabs.retain(|tab| {
            let remove = tab.id != keep && (!right_only || position > index);
            position += 1;
            if remove { self.closed_tabs.push(tab.clone()); }
            !remove
        });
        let excess = self.closed_tabs.len().saturating_sub(20);
        self.closed_tabs.drain(..excess);
        self.session.active_tab = self.session.tabs.iter().position(|t| t.id == old)
            .unwrap_or_else(|| self.session.tabs.iter().position(|t| t.id == keep).unwrap());
        if self.queued.as_ref().is_some_and(|q| !self.session.tabs.iter().any(|t| t.id == q.tab.id)) { self.queued = None; }
        unsafe { self.rebuild_tabs(); }
        if old != self.session.active_tab().id { unsafe { self.navigate_current(); } }
        self.save();
    }

    unsafe fn search(&mut self) {
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_SEARCH) };
        unsafe { self.request_integrated_search(true); }
    }

    /// Called after typing pauses: searches, or returns to the folder when cleared.
    pub(super) unsafe fn live_search(&mut self) {
        unsafe { self.request_integrated_search(true); }
    }

    pub(super) fn in_search_results(&self) -> bool { self.search_result.as_ref() == Some(self.current_location()) }

}

const SHORTCUTS: &str = "文件管理器\n每个窗口一个标签页：Ctrl+T / Ctrl+N 新建窗口　Ctrl+W / Ctrl+F4 关闭窗口\nAlt+← / Backspace 后退　Alt+→ 前进　Alt+↑ 上一级　F5 刷新\nCtrl+L / Alt+D / F4 地址栏　Ctrl+F / Ctrl+E / F3 搜索（输入即搜）\nCtrl+Shift+N 新建文件夹　Ctrl+Shift+C 复制路径　Ctrl+D 收藏\nAlt+P 预览窗格　Alt+Shift+P 详细信息窗格\nF2 重命名　Del 删除　Shift+Del 永久删除　Alt+Enter 属性　Ctrl+A 全选\n文件夹：中键在新窗口打开；收藏：中键在新窗口打开";

fn open_folder_options() {
    let _ = std::process::Command::new("rundll32.exe").args(["shell32.dll,Options_RunDLL", "0"]).spawn();
}

pub(super) fn set_clipboard_text(owner: HWND, text: &str) {
    use windows::Win32::{Foundation::HANDLE, System::{DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE}, Ole::CF_UNICODETEXT}};
    let data: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        if OpenClipboard(Some(owner)).is_err() { return; }
        let _ = EmptyClipboard();
        if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2) {
            let target = GlobalLock(memory) as *mut u16;
            if !target.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
                let _ = GlobalUnlock(memory);
                let _ = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0)));
            }
        }
        let _ = CloseClipboard();
    }
}

/// Shows a ZSUI menu spec as a native popup. `anchor` (client rect) places it below a button.
pub(super) fn popup(owner: HWND, spec: &MenuSpec, anchor: Option<LayoutRect>) -> Option<String> {
    let mut ids: Vec<String> = Vec::new();
    let menu = build_menu(spec, &mut ids)?;
    let mut pt = POINT::default();
    let mut flags = TPM_RETURNCMD | TPM_RIGHTBUTTON;
    if let Some(r) = anchor {
        pt = POINT { x: r.x, y: r.bottom() };
        let _ = unsafe { ClientToScreen(owner, &mut pt) };
        flags |= TPM_LEFTALIGN | TPM_TOPALIGN;
    } else {
        let _ = unsafe { GetCursorPos(&mut pt) };
    }
    let selected = unsafe { TrackPopupMenu(menu, flags, pt.x, pt.y, None, owner, None) }.0;
    let _ = unsafe { DestroyMenu(menu) };
    selected.checked_sub(1).and_then(|i| ids.get(i as usize)).cloned()
}

fn build_menu(spec: &MenuSpec, ids: &mut Vec<String>) -> Option<HMENU> {
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    for item in &spec.items {
        match item {
            MenuItemSpec::Command { label, command: UiCommand::Custom { id, .. }, checked, enabled, .. } => {
                ids.push(id.clone());
                let flags = MF_STRING | if *checked { MF_CHECKED } else { MF_UNCHECKED } | if *enabled { MF_ENABLED } else { MF_GRAYED };
                let _ = unsafe { AppendMenuW(menu, flags, ids.len(), PCWSTR(wide(label).as_ptr())) };
            }
            MenuItemSpec::Submenu { label, menu: inner, enabled, .. } => {
                if let Some(sub) = build_menu(inner, ids) {
                    let flags = MF_POPUP | if *enabled { MF_ENABLED } else { MF_GRAYED };
                    let _ = unsafe { AppendMenuW(menu, flags, sub.0 as usize, PCWSTR(wide(label).as_ptr())) };
                }
            }
            MenuItemSpec::Separator => { let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, None) }; }
            _ => {}
        }
    }
    Some(menu)
}

/// Active tab after the tab at `removed` left the window: its right-hand
/// neighbour takes over, and the last tab keeps the index it had.
fn active_after_detach(active: usize, removed: usize, remaining: usize) -> usize {
    let last = remaining.max(1) - 1;
    if removed < active { active - 1 } else { active.min(last) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detaching_a_tab_keeps_the_neighbour_active() {
        // A tab left of the active one: the active tab slides left with it.
        assert_eq!(active_after_detach(2, 0, 2), 1);
        // The active tab itself leaves: its right-hand neighbour takes over.
        assert_eq!(active_after_detach(1, 1, 2), 1);
        // The last tab leaves: the new last tab becomes active.
        assert_eq!(active_after_detach(2, 2, 2), 1);
        // A tab right of the active one: nothing moves.
        assert_eq!(active_after_detach(0, 2, 2), 0);
    }
}
