use super::*;
use windows::Win32::Graphics::{Direct2D::ID2D1Bitmap, Imaging::IWICBitmapSource};
use zsdesk_ui::{chrome::{format_size, CommandId}, theme::glyph};
use zsdesk_windows::{gfx::{Align, Canvas, Color, RectF, TextStyle}, shell::{icons, pidl}};

/// Shell icon converted once to WIC and uploaded per render-target generation.
pub(super) struct IconEntry { pub(super) wic: Option<IWICBitmapSource>, pub(super) bitmap: Option<(u64, ID2D1Bitmap)> }

pub(super) fn c(color: zsdesk_ui::theme::Color) -> Color { Color::rgba8(color.r, color.g, color.b, color.a) }
fn rf(r: LayoutRect) -> RectF { RectF::new(r.x as f32, r.y as f32, r.width as f32, r.height as f32) }

pub(super) const UI_TEXT: f32 = 12.0;
pub(super) const ICON_DIP: i32 = 16;

fn pixel_aligned_icon(rect: RectF) -> RectF {
    RectF::new(rect.x.round(), rect.y.round(), rect.w.round().max(1.0), rect.h.round().max(1.0))
}

impl WindowState {
    pub(super) fn sf(&self, v: f32) -> f32 { v * self.dpi as f32 / 96.0 }
    pub(super) fn ui_style(&self) -> TextStyle { TextStyle::ui(self.sf(UI_TEXT)) }

    /// Resolves (and caches) the small Shell icon for a location.
    fn icon_for(&mut self, location: &ShellLocation) -> Option<ID2D1Bitmap> {
        let px = self.s(ICON_DIP);
        let key = format!("{px}|{}", location.address());
        let gfx = self.gfx.as_ref()?;
        let generation = gfx.generation();
        if !self.icons.contains_key(&key) {
            let wic = resolve_icon(location, px).and_then(|icon| gfx.wic_from_icon(icon.0));
            if self.icons.len() > 256 { self.icons.clear(); }
            self.icons.insert(key.clone(), IconEntry { wic, bitmap: None });
        }
        let entry = self.icons.get_mut(&key)?;
        if entry.bitmap.as_ref().is_none_or(|(g, _)| *g != generation) {
            entry.bitmap = entry.wic.as_ref().and_then(|w| gfx.upload(w)).map(|b| (generation, b));
        }
        entry.bitmap.as_ref().map(|(_, b)| b.clone())
    }

    /// Loads (once) the embedded application icon for the title-bar mark.
    fn app_mark(&mut self) -> Option<ID2D1Bitmap> {
        let px = self.s(ICON_DIP);
        let gfx = self.gfx.as_ref()?;
        let generation = gfx.generation();
        if self.app_icon.is_none() {
            let wic = unsafe { GetModuleHandleW(None) }.ok()
                .and_then(|module| unsafe {
                    LoadImageW(Some(HINSTANCE(module.0)), PCWSTR(101 as *const u16), IMAGE_ICON, px, px, LR_DEFAULTCOLOR).ok()
                })
                .and_then(|handle| {
                    let icon = HICON(handle.0);
                    let wic = gfx.wic_from_icon(icon);
                    let _ = unsafe { DestroyIcon(icon) };
                    wic
                });
            self.app_icon = Some(IconEntry { wic, bitmap: None });
        }
        let entry = self.app_icon.as_mut()?;
        if entry.bitmap.as_ref().is_none_or(|(g, _)| *g != generation) {
            entry.bitmap = entry.wic.as_ref().and_then(|w| gfx.upload(w)).map(|b| (generation, b));
        }
        entry.bitmap.as_ref().map(|(_, b)| b.clone())
    }

    pub(super) fn paint(&mut self) {
        // A window whose last tab left for another window has nothing to show;
        // every layer reads the active tab.
        if self.session.tabs.is_empty() { return; }
        let (width, height) = self.client_size();
        if Surface::ensure(&mut self.surface, width, height).is_none() { return; }
        // Decoding and blurring the wallpaper needs `&mut self`, so it happens
        // before the drawing closure borrows the state.
        let layer = self.prepare_wallpaper(width, height);
        let view_icons = self.prepare_view_icons();
        let (tree_first, tree_icons) = self.prepare_tree_icons();
        // Native EDITs paint no glyphs in material mode; their text is drawn
        // with D2D after the backdrop, so it has to be collected first.
        let edits = self.prepare_edits();
        // Collect icons first: uploading needs `&mut self`, drawing only `&self`.
        let tab_icons: Vec<Option<ID2D1Bitmap>> = self.layout.tabs.clone().iter()
            .map(|slot| { let l = self.session.tabs[slot.index].current().clone(); self.icon_for(&l) }).collect();
        let current = self.current_location().clone();
        let address_icon = self.icon_for(&current);
        let bookmark_icons: Vec<Option<ID2D1Bitmap>> = (0..self.layout.bookmarks.len())
            .map(|i| { let t = self.session.bookmarks[i].target.clone(); self.icon_for(&t) }).collect();
        let mark = self.app_mark();
        let (Some(gfx), Some(surface)) = (self.gfx.as_ref(), self.surface.as_ref()) else { return };
        let result = gfx.draw(surface, |cv| {
            self.paint_backdrop(cv, width, height, layer.as_ref());
            self.paint_strip(cv, &tab_icons, mark.as_ref());
            self.paint_nav(cv, address_icon.as_ref());
            self.paint_commands(cv);
            self.paint_bookmarks(cv, &bookmark_icons);
            self.paint_search_panel(cv);
            self.paint_content(cv, &view_icons, tree_first, &tree_icons);
            self.paint_status(cv);
            self.paint_edits(cv, &edits);
            self.paint_picker_footer(cv);
        });
        if result.is_err() {
            self.icons.values_mut().for_each(|e| e.bitmap = None);
            if let Some(mark) = self.app_icon.as_mut() { mark.bitmap = None; }
        }
    }

    fn button_fill(&self, cv: &Canvas, rect: LayoutRect, hit: Hit, radius: f32) {
        if rect.is_empty() { return; }
        let p = &self.palette;
        if self.pressed == Some(hit) && self.hover == hit { cv.round(rf(rect), radius, c(p.pressed)); }
        else if self.hover == hit { cv.round(rf(rect), radius, c(p.hover)); }
    }

    /// Decodes (or reuses) the wallpaper for this window size.
    fn prepare_wallpaper(&mut self, width: i32, height: i32) -> Option<(ID2D1Bitmap, f32)> {
        let gfx = self.gfx.as_ref()?;
        let prefs = self.session.ui.appearance.wallpaper.clone().normalized();
        self.wallpaper.prepare(gfx, width, height, &prefs)
    }

    /// True when the material is actually composited: fullscreen windows have no
    /// extended frame, so their transparent pixels would turn black.
    fn material_visible(&self) -> bool { self.material && self.fullscreen_restore.is_none() }

    /// Fills the window behind every other layer: the DWM material either shows
    /// through (transparent clear) or an opaque base covers an unsupported
    /// system, and the wallpaper sits on top of both.
    fn paint_backdrop(&self, cv: &Canvas, width: i32, height: i32, layer: Option<&(ID2D1Bitmap, f32)>) {
        let full = RectF::new(0.0, 0.0, width as f32, height as f32);
        if !self.material_visible() {
            // No composited material: the window has to paint itself opaque,
            // otherwise the extended frame would show through as black.
            cv.fill(full, c(self.palette.content));
            crate::wallpaper::paint(cv, full, layer);
            return;
        }
        // Transparent pixels let the DWM material (acrylic / mica) through.
        cv.clear_rect(full);
        crate::wallpaper::paint(cv, full, layer);
        let Some((_, opacity)) = layer else {
            // No picture: the material already supplies a base, so the tint
            // stays thin and the acrylic keeps its depth.
            cv.fill(full, c(self.palette.layer).with_alpha(if self.dark { 0.32 } else { 0.20 }));
            return;
        };
        // Readability scrim. A picture behind text needs help, but a fixed
        // wash over it was what made even a fully opaque wallpaper look milky.
        // How much help it needs is read from the picture itself: a bright one
        // is drawn as it is, a dark one is lifted only as far as the text
        // requires. The scrim follows the theme, so the text keeps its contrast
        // against the side the theme puts it on.
        let behind = if self.dark { 0.12 } else { 0.90 };
        let effective = self.wallpaper.mean() * *opacity + behind * (1.0 - *opacity);
        // 0.42 is about 9:1 contrast for black text and 0.20 about 4.2:1 for
        // white, so the scrim only has to reach the point where the text is
        // comfortably legible instead of flattening the picture.
        let target = if self.dark { 0.20 } else { 0.42 };
        let scrim = if self.dark {
            if effective > target { (1.0 - target / effective.max(0.001)).clamp(0.0, 0.72) } else { 0.0 }
        } else if effective < target {
            ((target - effective) / (1.0 - effective).max(0.001)).clamp(0.0, 0.72)
        } else { 0.0 };
        if scrim > 0.002 {
            let tone = if self.dark { Color::rgba8(0, 0, 0, 255) } else { Color::rgba8(255, 255, 255, 255) };
            cv.fill(full, tone.with_alpha(scrim));
        }
    }

    /// A chrome strip: the material and wallpaper show through when a material
    /// is composited, otherwise the strip is painted solid.
    fn paint_chrome_layer(&self, cv: &Canvas, rect: RectF) {
        if self.material_visible() { cv.fill(rect, c(self.palette.veil(0.06))); }
        else { cv.fill(rect, c(self.palette.layer)); }
    }

    fn paint_strip(&self, cv: &Canvas, icons: &[Option<ID2D1Bitmap>], mark: Option<&ID2D1Bitmap>) {
        let p = &self.palette;
        let strip = rf(self.layout.strip);
        // With a material the strip keeps the wallpaper visible; fullscreen has
        // no extended DWM frame, so transparent pixels would turn black there.
        if !self.material_visible() || window_actions::fullscreen(self.hwnd) {
            cv.fill(strip, if self.active { c(p.strip) } else { c(p.layer) });
        } else {
            // Over a material the strip is a translucent veil, not a slab: a
            // white band here is what made the top of the window look washed.
            cv.fill(strip, c(p.veil(0.05)));
        }
        // Application mark: far left of the title bar, above the strip tint.
        if let Some(bitmap) = mark {
            let rect = rf(self.layout.app_icon);
            if rect.w > 0.0 { cv.image(bitmap, pixel_aligned_icon(rect), 1.0); }
        }
        let text = if self.active { c(p.text) } else { c(p.text_secondary) };
        // Tab footprints: the selected one is a translucent veil so the
        // wallpaper shows through instead of a white chip.
        let (chip, hover_fill) = if self.material_visible() { (c(p.veil(0.09)), c(p.veil(0.05))) } else { (c(p.layer), c(p.hover)) };
        let active = self.session.active_tab;
        let radius = self.sf(8.0);
        let foot = self.sf(6.0);
        if self.layout.vertical_tabs{
            cv.fill(rf(self.layout.tab_panel), if self.material_visible() { c(p.veil(0.05)) } else { c(p.strip) });
            let edge = if self.layout.nav_row.x > 0 { self.layout.tab_panel.right() as f32 - 0.5 } else { self.layout.tab_panel.x as f32 + 0.5 };
            cv.line(edge, self.layout.tab_panel.y as f32, edge, self.layout.tab_panel.bottom() as f32, c(p.divider), 1.0);
            let title=self.session.current_location().title();
            cv.text(&title,RectF::new(self.layout.app_icon.right() as f32+self.sf(8.0),strip.y,(self.layout.tab_list.x as f32-self.sf(24.0)).max(0.0),strip.h),&self.ui_style(),text);
        }
        for (n, slot) in self.layout.tabs.iter().enumerate() {
            let r = rf(slot.rect);
            if self.layout.vertical_tabs { cv.push_clip(r); }
            let is_active = slot.index == active;
            let hovered = matches!(self.hover, Hit::Tab(i) | Hit::TabClose(i) if i == slot.index);
            if is_active {
                if self.layout.vertical_tabs{cv.round(r,self.sf(6.0),chip);}else{cv.tab_shape(r, radius, foot, chip);}
            } else if hovered {
                // Hovering paints the same footprint as the selected tab: a
                // shorter chip reads as a divider instead of a tab.
                let hover_rect = RectF::new(r.x + self.sf(2.0), r.y + self.sf(2.0), r.w - self.sf(4.0), r.h - self.sf(2.0));
                if self.layout.vertical_tabs { cv.round(hover_rect, self.sf(6.0), hover_fill); }
                else { cv.tab_shape(hover_rect, radius, foot, hover_fill); }
            } else {
                // Separator unless the neighbour is active or hovered.
                let next = self.layout.tabs.get(n + 1).map(|t| t.index);
                let next_busy = next.is_some_and(|i| i == active || matches!(self.hover, Hit::Tab(h) | Hit::TabClose(h) if h == i));
                if !self.layout.vertical_tabs && !next_busy && next.is_some() {
                    let x = r.right() - 0.5;
                    cv.line(x, r.y + self.sf(9.0), x, r.bottom() - self.sf(9.0), c(p.inactive_tab_separator), 1.0);
                }
            }
            let icon_size = self.sf(ICON_DIP as f32);
            let icon_rect = RectF::new(r.x + self.sf(12.0), r.y + (r.h - icon_size) / 2.0, icon_size, icon_size);
            if let Some(Some(bitmap)) = icons.get(n) { cv.image(bitmap, pixel_aligned_icon(icon_rect), 1.0); }
            else { cv.glyph(if matches!(self.session.tabs[slot.index].current(),ShellLocation::Search{..}){glyph::SEARCH}else{glyph::FOLDER}, icon_rect, self.sf(14.0), text); }
            let title_right = if slot.show_close { slot.close.x as f32 - self.sf(2.0) } else { r.right() - self.sf(10.0) };
            let title = self.session.tabs[slot.index].current().title();
            let title_x = icon_rect.right() + self.sf(8.0);
            cv.text(&title, RectF::new(title_x, r.y, (title_right - title_x).max(0.0), r.h), &self.ui_style(), text);
            if slot.show_close {
                let close = rf(slot.close);
                if self.hover == Hit::TabClose(slot.index) { cv.round(close, self.sf(4.0), c(p.hover)); }
                cv.glyph(glyph::CLOSE_SMALL, close, self.sf(10.0), text);
            }
            if self.layout.vertical_tabs { cv.pop_clip(); }
        }
        // New tab, tab list (count) and app menu buttons.
        if !self.layout.new_tab.is_empty() {
            self.button_fill(cv, self.layout.new_tab, Hit::NewTab, self.sf(4.0));
            let r=rf(self.layout.new_tab);
            if self.layout.vertical_tabs{
                cv.glyph(glyph::ADD,RectF::new(r.x,r.y,self.sf(32.0),r.h),self.sf(12.0),text);
                cv.text("新建标签页",RectF::new(r.x+self.sf(34.0),r.y,(r.w-self.sf(38.0)).max(0.0),r.h),&self.ui_style(),text);
            }else{cv.glyph(glyph::ADD,r,self.sf(12.0),text);}
        }
        if !self.layout.tab_list.is_empty() {
            self.button_fill(cv, self.layout.tab_list, Hit::TabList, self.sf(4.0));
            let r = rf(self.layout.tab_list);
            let count=self.session.tabs.len();let label=count.to_string();
            let badge_w=self.sf((label.len()as f32*7.0+8.0).max(18.0)).min(r.w-self.sf(6.0));
            let badge = RectF::new(r.x+(r.w-badge_w)/2.0,r.y+(r.h-self.sf(18.0))/2.0,badge_w,self.sf(18.0));
            cv.stroke_round(badge, self.sf(3.0), text, self.sf(1.2).max(1.0));
            cv.text(&label, badge, &TextStyle::ui(self.sf(if label.len()>4{9.0}else{11.0})).weight(600).align(Align::Center), text);
        }
        if !self.layout.theme_button.is_empty() {
            self.button_fill(cv, self.layout.theme_button, Hit::Theme, self.sf(4.0));
            // The glyph itself carries the answer: a sun for light, a moon for
            // dark and the neutral swatch while the system decides. The tooltip
            // names the mode, the menu behind it changes it.
            let icon = match (self.session.ui.appearance.color_scheme, self.dark) {
                (zsdesk_core::model::explorer::ColorScheme::System, _) => glyph::THEME,
                (_, true) => "\u{E708}",
                _ => "\u{E706}",
            };
            cv.glyph(icon, rf(self.layout.theme_button), self.sf(14.0), text);
        }
        if !self.layout.settings_button.is_empty() {
            self.button_fill(cv, self.layout.settings_button, Hit::Settings, self.sf(4.0));
            cv.glyph(glyph::SETTINGS, rf(self.layout.settings_button), self.sf(14.0), text);
        }
        // A window with the frame extended over its whole client area no longer
        // has a caption band for DWM to paint into, so the buttons are drawn
        // here in both modes; `ZSDesk.NativeCaption` still lets DWM handle Snap
        // Layouts and the caption hit tests.
        self.paint_caption_buttons(cv, text);
    }

    /// Windows 11 caption buttons drawn over the opaque strip (DWM still hit-tests them).
    fn paint_caption_buttons(&self, cv: &Canvas, text: Color) {
        let Some(buttons) = self.caption_buttons() else { return };
        let (hover, pressed) = caption_visual(self.hwnd);
        let maximized = unsafe { IsZoomed(self.hwnd) }.as_bool() || window_actions::fullscreen(self.hwnd);
        let glyphs = [("\u{E921}", HTMINBUTTON), (if maximized { "\u{E923}" } else { "\u{E922}" }, HTMAXBUTTON), ("\u{E8BB}", HTCLOSE)];
        for (rect, (g, code)) in buttons.iter().zip(glyphs) {
            let r = rf(*rect);
            let mut color = text;
            if hover == code {
                if code == HTCLOSE {
                    cv.fill(r, if pressed { Color::rgba8(0xC8, 0x47, 0x3A, 0xFF) } else { c(self.palette.danger) });
                    color = Color::rgba8(0xFF, 0xFF, 0xFF, 0xFF);
                } else {
                    cv.fill(r, if pressed { c(self.palette.pressed) } else { c(self.palette.hover) });
                }
            }
            cv.glyph(g, r, self.sf(10.0), color);
        }
    }

    fn paint_nav(&self, cv: &Canvas, address_icon: Option<&ID2D1Bitmap>) {
        let p = &self.palette;
        let l = &self.layout;
        self.paint_chrome_layer(cv, rf(LayoutRect::new(l.nav_row.x, l.nav_row.y, l.nav_row.width, l.top - l.nav_row.y)));
        let tab = self.session.active_tab();
        let busy = self.pending.is_some();
        let buttons = [
            (l.back, Hit::Back, glyph::BACK, tab.can_go_back() && !busy),
            (l.forward, Hit::Forward, glyph::FORWARD, tab.can_go_forward() && !busy),
            (l.up, Hit::Up, glyph::UP, !matches!(self.current_location(), ShellLocation::ThisPc) && !busy),
            (l.refresh, Hit::Refresh, glyph::REFRESH, true),
        ];
        for (rect, hit, g, enabled) in buttons {
            if enabled { self.button_fill(cv, rect, hit, self.sf(4.0)); }
            cv.glyph(g, rf(rect), self.sf(14.0), if enabled { c(p.text) } else { c(p.text_disabled) });
        }
        // Address box.
        let address = rf(l.address);
        let focused = self.address_editing;
        self.text_box(cv, address, focused, self.hover == Hit::Address && !focused);
        if !focused {
            let icon = self.sf(ICON_DIP as f32);
            let icon_rect = RectF::new(address.x + self.sf(10.0), address.y + (address.h - icon) / 2.0, icon, icon);
            if let Some(bitmap) = address_icon { cv.image(bitmap, pixel_aligned_icon(icon_rect), 1.0); }
            for slot in &self.crumb_slots {
                let r = rf(slot.rect);
                let hovered = self.hover_crumb == Some(slot.part);
                let open = self.open_chevron == Some(slot.part);
                if open { cv.round(r, self.sf(4.0), c(p.pressed)); } else if hovered { cv.round(r, self.sf(4.0), c(p.hover)); }
                match slot.part {
                    CrumbPart::Crumb(i) => {
                        let title = &self.crumbs[i].title;
                        cv.text(title, r, &self.ui_style().align(Align::Center), c(p.text));
                    }
                    CrumbPart::Chevron(_) => cv.glyph(if open { glyph::CHEVRON_DOWN } else { glyph::CHEVRON_RIGHT }, r, self.sf(9.0), c(p.text_secondary)),
                    CrumbPart::Overflow => cv.text("…", r, &self.ui_style().align(Align::Center), c(p.text)),
                }
            }
        }
        // Search box.
        {
            let search = rf(l.search);
            let search_focused = unsafe { GetFocus() } == self.search_edit;
            self.text_box(cv, search, search_focused, self.hover == Hit::Search && !search_focused);
            let glyph_rect = RectF::new(search.right() - self.sf(34.0), search.y, self.sf(30.0), search.h);
            cv.glyph(if self.search_panel.open { glyph::CLOSE_SMALL } else { glyph::SEARCH }, glyph_rect, self.sf(13.0), c(p.text_secondary));
        }
    }

    /// Windows 11 TextBox: rounded fill, hairline border and bottom stroke (accent when focused).
    fn text_box(&self, cv: &Canvas, r: RectF, focused: bool, hovered: bool) {
        let p = &self.palette;
        let radius = self.sf(4.0);
        // Over a material the field is a translucent veil rather than a white
        // plate: a solid field punched a hole in the wallpaper.
        let fill = if self.material_visible() {
            c(p.veil(if focused { 0.11 } else if hovered { 0.09 } else { 0.07 }))
        } else if focused { c(p.input_focused) }
        else if hovered && p.mode == Mode::Light { Color::rgba8(0xF9, 0xF9, 0xF9, 0xFF) }
        else { c(p.input) };
        cv.round(r, radius, fill);
        let border = if self.material_visible() {
            // A dark theme needs a light hairline: a black one disappears into
            // a picture that is already dark.
            if self.dark { Color::rgba8(0xFF, 0xFF, 0xFF, 0x26) } else { c(p.veil(0.16)) }
        } else { c(p.input_border) };
        cv.stroke_round(r, radius, border, 1.0);
        cv.push_clip(RectF::new(r.x, r.bottom() - radius, r.w, radius));
        if focused {
            cv.push_clip(RectF::new(r.x, r.bottom() - self.sf(2.0), r.w, self.sf(2.0)));
            cv.round(r, radius, c(p.accent));
            cv.pop_clip();
        } else {
            cv.push_clip(RectF::new(r.x, r.bottom() - 1.0, r.w, 1.0));
            cv.round(r, radius, c(p.input_underline).with_alpha(0.55));
            cv.pop_clip();
        }
        cv.pop_clip();
    }

    fn paint_commands(&self, cv: &Canvas) {
        let p = &self.palette;
        let l = &self.layout;
        let row = l.command_row;
        if row.is_empty() { return; }
        cv.line(row.x as f32, row.y as f32 + 0.5, row.right() as f32, row.y as f32 + 0.5, c(p.divider), 1.0);
        let selected = self.view_status.selected > 0;
        let can_paste = clipboard_has_files();
        for (id, rect) in &l.commands {
            let enabled = match id {
                CommandId::Cut | CommandId::Copy | CommandId::Rename | CommandId::Delete | CommandId::Share => selected,
                CommandId::Paste => can_paste,
                _ => true,
            };
            let hit = Hit::Command(*id);
            let toggled = (*id == CommandId::DetailsPane && self.session.ui.show_details) || (*id == CommandId::PreviewPane && self.session.ui.show_preview);
            if toggled { cv.round(rf(*rect), self.sf(4.0), c(p.pressed)); }
            if enabled { self.button_fill(cv, *rect, hit, self.sf(4.0)); }
            let color = if enabled { c(p.text) } else { c(p.text_disabled) };
            let r = rf(*rect);
            let g = match id {
                CommandId::New => glyph::ADD, CommandId::Cut => glyph::CUT, CommandId::Copy => glyph::COPY,
                CommandId::Paste => glyph::PASTE, CommandId::Rename => glyph::RENAME, CommandId::Share => glyph::SHARE,
                CommandId::Delete => glyph::DELETE, CommandId::Sort => glyph::SORT, CommandId::View => glyph::VIEW,
                CommandId::More => glyph::MORE, CommandId::DetailsPane => glyph::PROPERTIES, CommandId::PreviewPane => glyph::PREVIEW,
                CommandId::EmptyRecycle => glyph::DELETE,
            };
            let glyph_color = if enabled && *id == CommandId::New { c(p.accent) } else { color };
            if l.compact_commands {
                cv.glyph(g, r, self.sf(15.0), glyph_color);
                continue;
            }
            match id.label() {
                None => cv.glyph(g, r, self.sf(15.0), glyph_color),
                Some(label) => {
                    let icon = RectF::new(r.x + self.sf(8.0), r.y, self.sf(20.0), r.h);
                    cv.glyph(g, icon, self.sf(15.0), glyph_color);
                    let right = if id.has_dropdown() { r.right() - self.sf(20.0) } else { r.right() - self.sf(6.0) };
                    let x = icon.right() + self.sf(6.0);
                    cv.text(label, RectF::new(x, r.y, right - x, r.h), &self.ui_style(), color);
                    if id.has_dropdown() {
                        cv.glyph(glyph::CHEVRON_DOWN, RectF::new(r.right() - self.sf(20.0), r.y, self.sf(14.0), r.h), self.sf(8.0), color);
                    }
                }
            }
        }
        for sep in &l.separators { cv.fill(rf(*sep), c(p.divider)); }
    }

    fn paint_bookmarks(&self, cv: &Canvas, icons: &[Option<ID2D1Bitmap>]) {
        let p = &self.palette;
        let l = &self.layout;
        if l.bookmarks_row.is_empty() { return; }
        self.paint_chrome_layer(cv, rf(l.bookmarks_row));
        if self.session.bookmarks.is_empty() {
            let r = rf(l.bookmarks_row);
            cv.text("将文件夹拖到这里，或按 Ctrl+D 收藏当前文件夹", RectF::new(r.x + self.sf(14.0), r.y, r.w - self.sf(28.0), r.h), &self.ui_style(), c(p.text_secondary));
        }
        for (i, rect) in l.bookmarks.iter().enumerate() {
            if self.rename_index == Some(i) {
                let r = rf(LayoutRect::new(rect.x, rect.y, rect.width.max(self.s(140)), rect.height));
                self.text_box(cv, r, true, false);
                continue;
            }
            self.button_fill(cv, *rect, Hit::Bookmark(i), self.sf(4.0));
            let r = rf(*rect);
            let icon = self.sf(ICON_DIP as f32);
            let icon_rect = RectF::new(r.x + self.sf(8.0), r.y + (r.h - icon) / 2.0, icon, icon);
            match icons.get(i) { Some(Some(b)) => cv.image(b, pixel_aligned_icon(icon_rect), 1.0), _ => cv.glyph(glyph::FOLDER, icon_rect, self.sf(14.0), c(p.text)) }
            let x = icon_rect.right() + self.sf(6.0);
            cv.text(&self.session.bookmarks[i].display_name, RectF::new(x, r.y, r.right() - x - self.sf(6.0), r.h), &self.ui_style(), c(p.text));
        }
        if !l.bookmark_overflow.is_empty() {
            self.button_fill(cv, l.bookmark_overflow, Hit::BookmarkOverflow, self.sf(4.0));
            cv.glyph("\u{E76C}", rf(l.bookmark_overflow), self.sf(10.0), c(p.text));
        }
    }

    fn paint_content(&self, cv: &Canvas, view_icons: &[Option<ID2D1Bitmap>], tree_first: usize,
        tree_icons: &[Option<ID2D1Bitmap>]) {
        let p = &self.palette;
        let l = &self.layout;
        cv.line(l.nav_row.x as f32, l.top as f32 - 0.5, l.nav_row.right() as f32, l.top as f32 - 0.5, c(p.divider), 1.0);
        // Visible only around the native children (splitter, empty tree area while loading).
        let content = LayoutRect::new(l.nav_row.x, l.top, l.nav_row.width, (l.status.y - l.top).max(0));
        // The panes carry the material themselves; only the gaps between them
        // need a fill, and with a material they stay transparent.
        if !self.material_visible() { cv.fill(rf(content), c(p.content)); }
        if self.custom_tree() {
            self.nav_tree.paint(cv, self.tree_rect(), p, self.material_visible(), tree_icons, tree_first);
        }
        if self.custom_view {
            // Rows are painted over the material/wallpaper, never over a fill.
            self.file_view.paint(cv, self.view_rect(), self.dpi, p, view_icons);
        }
        if !l.splitter.is_empty() && (self.hover == Hit::Splitter || self.splitter_drag.is_some()) {
            let x = l.splitter.x as f32 + l.splitter.width as f32 / 2.0;
            cv.line(x, l.splitter.y as f32, x, l.splitter.bottom() as f32, c(p.divider), 1.0);
        }
    }

    fn paint_status(&self, cv: &Canvas) {
        let p = &self.palette;
        let l = &self.layout;
        // The bar is always laid out, so a message never moves the pane.
        if l.status.is_empty() { return; }
        let r = rf(l.status);
        if self.material_visible() { cv.fill(r, c(p.veil(0.05))); } else { cv.fill(r, c(p.content)); }
        // The drawn list knows its own rows; a folder that is still being
        // enumerated says so instead of claiming to be empty.
        let mut text = if self.custom_view && !self.file_view.loaded {
            "正在读取…".to_string()
        } else {
            format!("{} 个项目", self.view_status.items)
        };
        if self.view_status.selected > 0 {
            text.push_str(&format!("    选中 {} 个项目", self.view_status.selected));
            if let Some(bytes) = self.view_status.selected_bytes { text.push_str(&format!("  {}", format_size(bytes))); }
        }
        let style = TextStyle::ui(self.sf(UI_TEXT - 0.5));
        let left = r.x + self.sf(12.0);
        let (w, _) = cv.gfx().measure(&text, &style, r.w);
        cv.text(&text, RectF::new(left, r.y, w + 2.0, r.h), &style, c(p.text_secondary));
        if !self.status.is_empty() || self.search_progress.is_some() || self.pick.is_some() {
            let x = left + w + self.sf(24.0);
            // The message runs up to the mode buttons, or to the end of the bar
            // when the drawn list leaves them out.
            let right = if l.status_details.is_empty() { r.right() - self.sf(12.0) } else { l.status_details.x as f32 - self.sf(8.0) };
            let text=if !self.status.is_empty(){self.status.as_str()}else if self.pick.is_some(){"选择模式：Enter 确定，Esc 取消"}else{self.search_progress.as_deref().unwrap_or("")};
            cv.text(text, RectF::new(x, r.y, (right - x).max(0.0), r.h), &style, c(if !self.status.is_empty(){p.danger}else if self.pick.is_some(){p.accent}else{p.text_secondary}));
        }
        let (mode, _) = self.view_mode;
        for (rect, hit, g, on) in [(l.status_details, Hit::StatusDetails, glyph::DETAILS_VIEW, mode == 4), (l.status_tiles, Hit::StatusTiles, glyph::TILES_VIEW, mode == 1)] {
            if rect.is_empty() { continue; }
            if on { cv.round(rf(rect), self.sf(4.0), c(p.pressed)); cv.round(RectF::new(rect.x as f32 + self.sf(9.0), rect.bottom() as f32 - self.sf(3.0), rect.width as f32 - self.sf(18.0), self.sf(2.0)), self.sf(1.0), c(p.accent)); }
            self.button_fill(cv, rect, hit, self.sf(4.0));
            cv.glyph(g, rf(rect), self.sf(12.0), c(p.text));
        }
    }

    /// The picker's footer: the path that will be handed back, and the two
    /// answers a file dialog would offer.
    ///
    /// It is the window's bottom strip — flush with the edge, the whole width,
    /// the list ending above it — and it has no surface of its own: the
    /// window's own is what shows, with one hairline to separate it, exactly as
    /// Explorer's status bar sits in its window.
    fn paint_picker_footer(&self, cv: &Canvas) {
        let Some(footer) = self.pick_footer() else { return };
        let p = &self.palette;
        let top = footer.bar.y as f32;
        cv.line(0.0, top, footer.bar.width as f32, top, c(p.divider), 1.0);
        let style = self.ui_style();
        let left = footer.bar.x as f32 + self.sf(16.0);
        let right = footer.accept.x as f32 - self.sf(12.0);
        let area = RectF::new(left, footer.bar.y as f32, (right - left).max(0.0), footer.bar.height as f32);
        // A complaint ("nothing is selected yet") belongs here: the status bar
        // is hidden while picking, so this strip is the only place it can be
        // read — and it is exactly where the pointer that caused it is.
        let complaint = !self.status.is_empty() && self.pick.is_some();
        let subject = if complaint { self.status.clone() } else { self.pick_subject() };
        // Nothing chosen yet reads as a hint, not as the answer.
        let color = if complaint { p.accent } else if self.pick_paths().is_empty() { p.text_secondary } else { p.text };
        cv.text(&subject, area, &style, c(color));

        let button = self.ui_style().align(Align::Center).weight(600);
        let radius = self.sf(6.0);
        // "打开" waits for an answer, the way the system dialog's button does:
        // a muted surface while there is nothing to open, the accent once there
        // is. A folder-mode picker always has an answer — the folder on screen.
        let ready = self.pick_ready();
        cv.round(rf(footer.accept), radius, c(if ready { p.accent } else { p.hover }));
        let accept = self.pick.as_ref().map_or("打开", |pick| pick.accept_label());
        cv.text(accept, rf(footer.accept), &button, c(if ready { p.accent_text } else { p.text_disabled }));
        // "Cancel" is the quiet one: a surface only while the pointer is on it.
        if self.hover == Hit::PickCancel { cv.round(rf(footer.cancel), radius, c(p.hover)); }
        cv.text("取消", rf(footer.cancel), &button, c(p.text));
    }

    /// Lays out the breadcrumb inside the address box (overflow collapses leading crumbs).
    pub(super) fn layout_crumbs(&mut self) {
        self.crumb_slots.clear();
        let Some(gfx) = self.gfx.as_ref() else { return };
        let a = self.layout.address;
        if a.is_empty() || self.crumbs.is_empty() { return; }
        let style = self.ui_style();
        let pad = self.s(6);
        let widths: Vec<i32> = self.crumbs.iter().map(|c| gfx.measure(&c.title, &style, 2000.0).0 as i32 + pad * 2).collect();
        self.crumb_slots = breadcrumb_geometry(a, &widths, self.dpi);
    }

    pub(super) fn crumb_at(&self, x: i32, y: i32) -> Option<CrumbPart> {
        if self.address_editing || !self.layout.address.contains(x, y) { return None; }
        self.crumb_slots.iter().find(|s| s.rect.contains(x, y)).map(|s| s.part)
    }

    pub(super) fn measure_bookmarks(&mut self) {
        let Some(gfx) = self.gfx.as_ref() else { return };
        let style = self.ui_style();
        let extra = self.s(8) + self.s(ICON_DIP) + self.s(6) + self.s(10);
        self.bookmark_widths = self.session.bookmarks.iter()
            .map(|b| (gfx.measure(&b.display_name, &style, 600.0).0 as i32 + extra).min(self.s(220))).collect();
    }
}

fn breadcrumb_geometry(address: LayoutRect, widths: &[i32], dpi: u32) -> Vec<CrumbSlot> {
    let s = |value| scale(value, dpi);
    let mut slots = Vec::new();
    if address.is_empty() || widths.is_empty() { return slots; }
    let mut x = address.x + s(10 + ICON_DIP + 4);
    let end = address.right() - s(8);
    let y = address.y + s(4);
    let height = (address.height - s(8)).max(0);
    if x >= end || height == 0 { return slots; }
    let chevron = s(18);
    let overflow = s(26);
    let mut first = 0;
    while first + 1 < widths.len()
        && widths[first..].iter().map(|width| i64::from(*width + chevron)).sum::<i64>()
            + if first > 0 { i64::from(overflow) } else { 0 } > i64::from(end - x) {
        first += 1;
    }
    if first > 0 && end - x >= overflow + s(24) {
        slots.push(CrumbSlot { part: CrumbPart::Overflow, rect: LayoutRect::new(x, y, overflow, height) });
        x += overflow;
    }
    for (index, desired) in widths.iter().enumerate().skip(first) {
        let remaining = end - x;
        if remaining <= 0 { break; }
        let arrow = if remaining >= s(24) + chevron { chevron } else { 0 };
        let width = (*desired).max(0).min(remaining - arrow);
        if width == 0 { break; }
        slots.push(CrumbSlot { part: CrumbPart::Crumb(index), rect: LayoutRect::new(x, y, width, height) });
        x += width;
        if arrow > 0 {
            slots.push(CrumbSlot { part: CrumbPart::Chevron(index), rect: LayoutRect::new(x, y, arrow, height) });
            x += arrow;
        }
    }
    slots
}

fn resolve_icon(location: &ShellLocation, px: i32) -> Option<icons::OwnedIcon> {
    if matches!(location,ShellLocation::Search{..}){return None;}
    // Network paths may be offline: resolve them from the name alone.
    if let ShellLocation::Path(path) = location {
        let text = path.to_string_lossy();
        if text.starts_with(r"\\") {
            let index = icons::icon_index_for_name(&text, path.extension().is_none())?;
            return icons::system_icon(index, px).map(icons::OwnedIcon);
        }
    }
    let pidl = pidl::location_pidl(location)?;
    icons::pidl_icon(&pidl, px)
}

fn clipboard_has_files() -> bool {
    use windows::Win32::System::{DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW}, Ole::CF_HDROP};
    if unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok() { return true; }
    let shell = unsafe { RegisterClipboardFormatW(windows::core::w!("Shell IDList Array")) };
    shell != 0 && unsafe { IsClipboardFormatAvailable(shell) }.is_ok()
}

#[cfg(test)]
mod icon_geometry_tests {
    use super::*;
    #[test]
    fn bitmap_icons_keep_integer_pixel_edges_at_fractional_scale() {
        let rect = pixel_aligned_icon(RectF::new(12.5, 7.5, 20.0, 20.0));
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (13.0, 8.0, 20.0, 20.0));
    }

    #[test]
    fn long_breadcrumbs_never_escape_narrow_or_offset_address_fields() {
        for dpi in [96, 120, 144, 192] { for offset in [0, 210] { for width in [30, 70, 120, 300] {
            let bounds = LayoutRect::new(scale(offset + 160, dpi), scale(80, dpi), scale(width, dpi), scale(32, dpi));
            let widths = [scale(90, dpi), scale(170, dpi), scale(700, dpi)];
            let slots = breadcrumb_geometry(bounds, &widths, dpi);
            for (index, slot) in slots.iter().enumerate() {
                assert!(slot.rect.x >= bounds.x && slot.rect.right() <= bounds.right());
                assert!(slot.rect.y >= bounds.y && slot.rect.bottom() <= bounds.bottom());
                assert!(!slot.rect.is_empty());
                if index > 0 { assert!(slots[index - 1].rect.right() <= slot.rect.x); }
            }
            if width >= 70 { assert!(slots.iter().any(|slot| slot.part == CrumbPart::Crumb(2))); }
        }}}
    }
}
