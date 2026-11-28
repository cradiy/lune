//! GPU rendering for the right-side SSH remote directory browser drawer.

use std::num::NonZeroU32;
use std::ops::Range;

use lune_terminal::{PaletteEntry, PixelPosition, PixelSize};

use crate::PixelRect;

use super::super::ssh::{
    BrowserAction, BrowserStatus, BrowserView, EntryKind, InlinePromptKind, TransferDirection,
    TransferState, format_size,
};
use super::super::svg;
use super::{ATLAS_SIDE, CHROME_LABEL_CACHE, TextRenderer, mix_color};

impl TextRenderer {
    pub(in super::super) fn prepare_ssh_browser(&mut self, view: &BrowserView<'_>) -> Range<u32> {
        let start = self.instances.len() as u32;
        let browser = view.browser;
        let layout = &browser.layout;
        let Some(drawer_rect) = layout.rect else {
            return start..start;
        };
        let drawer_x = drawer_rect.origin.x;
        let drawer_y = drawer_rect.origin.y;
        let area = drawer_rect.size;
        let prev_area = std::mem::replace(&mut self.area, area);

        let scale = view.scale.max(1.0);
        let px = |logical: f64| (logical * scale).round().max(1.0) as u32;
        let bg = view.palette.color(PaletteEntry::Background);
        let fg = view.palette.color(PaletteEntry::Foreground);
        let accent = view.palette.color(PaletteEntry::Indexed(4));
        let green = view.palette.color(PaletteEntry::Indexed(2));
        let yellow = view.palette.color(PaletteEntry::Indexed(3));
        let red = view.palette.color(PaletteEntry::Indexed(1));
        let muted = mix_color(bg, fg, 145);
        let panel_bg = mix_color(bg, fg, 9);
        let panel_alpha = if view.background_opacity >= 1.0 {
            0.95
        } else {
            (view.background_opacity * 0.92).max(0.62)
        };

        let to_local = |r: PixelRect| PixelRect {
            origin: PixelPosition {
                x: r.origin.x.saturating_sub(drawer_x),
                y: r.origin.y.saturating_sub(drawer_y),
            },
            size: r.size,
        };

        // Drawer background + left divider hairline.
        self.rect(
            PixelRect {
                origin: PixelPosition { x: 0, y: 0 },
                size: area,
            },
            panel_bg,
            panel_alpha,
        );
        self.rect(
            PixelRect {
                origin: PixelPosition { x: 0, y: 0 },
                size: PixelSize {
                    width: NonZeroU32::new(1).unwrap(),
                    height: area.height,
                },
            },
            if browser.focused {
                mix_color(bg, accent, 140)
            } else {
                mix_color(bg, fg, 34)
            },
            0.75,
        );

        let ui_metrics = self.chrome_metrics;
        let cell_h = ui_metrics.cell.height.get();

        // Header: status dot + remote host label + toolbar icon buttons.
        if let Some(header_abs) = layout.header_rect {
            let header = to_local(header_abs);
            let dot_size = px(7.0).clamp(6, 10);
            let dot_color = match browser.status {
                BrowserStatus::Ready => green,
                BrowserStatus::Loading => yellow,
                BrowserStatus::Error => red,
                BrowserStatus::NoSession => muted,
            };
            if let Some(ds) = NonZeroU32::new(dot_size) {
                self.rounded_rect(
                    PixelRect {
                        origin: PixelPosition {
                            x: header.origin.x,
                            y: header.origin.y
                                + header.size.height.get().saturating_sub(dot_size) / 2,
                        },
                        size: PixelSize {
                            width: ds,
                            height: ds,
                        },
                    },
                    dot_size / 2,
                    0,
                    dot_color,
                    0.95,
                );
            }

            let header_buttons_left = layout
                .toolbar_buttons
                .iter()
                .filter(|b| matches!(b.action, BrowserAction::Close | BrowserAction::NewSshTab))
                .map(|b| b.rect.origin.x.saturating_sub(drawer_x))
                .min()
                .unwrap_or(header.origin.x + header.size.width.get());
            let host_x = header.origin.x + dot_size + layout.item_gap;
            let host_avail = header_buttons_left
                .saturating_sub(layout.item_gap)
                .saturating_sub(host_x);
            let host_label = browser
                .session
                .as_ref()
                .map(|s| s.display_host())
                .unwrap_or_else(|| "SSH Files".to_owned());
            if host_avail > 0 {
                self.clamped_chrome_text(
                    PixelPosition {
                        x: host_x,
                        y: header.origin.y + header.size.height.get().saturating_sub(cell_h) / 2,
                    },
                    host_avail,
                    &host_label,
                    if browser.session.is_some() { fg } else { muted },
                );
            }
        }

        // Toolbar vertical group separator.
        if let (Some(toolbar_abs), Some(sep_abs_x)) = (layout.toolbar_rect, layout.toolbar_sep_x) {
            let toolbar = to_local(toolbar_abs);
            let sep_h = toolbar.size.height.get().saturating_mul(55) / 100;
            if let Some(sh) = NonZeroU32::new(sep_h.max(8)) {
                self.rect(
                    PixelRect {
                        origin: PixelPosition {
                            x: sep_abs_x.saturating_sub(drawer_x),
                            y: toolbar.origin.y
                                + toolbar.size.height.get().saturating_sub(sh.get()) / 2,
                        },
                        size: PixelSize {
                            width: NonZeroU32::new(1).unwrap(),
                            height: sh,
                        },
                    },
                    mix_color(bg, fg, 42),
                    0.55,
                );
            }
        }

        // Header Close button + Action toolbar icon buttons.
        for button in &layout.toolbar_buttons {
            let rect = to_local(button.rect);
            let hovered = button.enabled && browser.hovered == Some(button.action);
            if button.enabled && (button.active || hovered) {
                let r = (rect.size.height.get() / 4).max(4);
                let fill = if button.active {
                    mix_color(bg, accent, 42)
                } else {
                    mix_color(panel_bg, fg, 26)
                };
                self.rounded_rect(rect, r, 0, fill, if button.active { 0.85 } else { 0.82 });
            }
            let side = rect.size.width.get().min(rect.size.height.get());
            let icon_sz = (side.saturating_mul(56) / 100).max(10).min(side);
            let icon_svg = match button.action {
                BrowserAction::Up => svg::icons::ARROW_UP,
                BrowserAction::Refresh => svg::icons::REFRESH,
                BrowserAction::ToggleHidden => svg::icons::EYE,
                BrowserAction::ToggleFollowCwd => svg::icons::TERMINAL,
                BrowserAction::Upload => svg::icons::UPLOAD,
                BrowserAction::NewFolder => svg::icons::FOLDER_PLUS,
                BrowserAction::Rename => svg::icons::PENCIL,
                BrowserAction::NewSshTab => svg::icons::PLUS,
                BrowserAction::Close => svg::icons::CLOSE,
                _ => continue,
            };
            let (icon_color, icon_alpha) = if !button.enabled {
                (muted, 0.34)
            } else if button.active {
                (accent, 0.96)
            } else if hovered {
                (fg, 0.96)
            } else {
                (muted, 0.92)
            };
            self.svg_mask(
                PixelPosition {
                    x: rect.origin.x + rect.size.width.get().saturating_sub(icon_sz) / 2,
                    y: rect.origin.y + rect.size.height.get().saturating_sub(icon_sz) / 2,
                },
                icon_sz,
                icon_svg,
                icon_color,
                icon_alpha,
            );
        }

        // Breadcrumb / path bar.
        if let Some(path_abs) = layout.path_rect {
            let path_bar = to_local(path_abs);
            let bar_r = (path_bar.size.height.get() / 4).max(5);
            self.rounded_rect(path_bar, bar_r, 0, mix_color(bg, fg, 15), 0.72);
            self.rounded_rect(path_bar, bar_r, 1, mix_color(bg, fg, 34), 0.45);
            let text_y = path_bar.origin.y + path_bar.size.height.get().saturating_sub(cell_h) / 2;

            if layout.breadcrumbs.is_empty() {
                let placeholder = match browser.status {
                    BrowserStatus::NoSession => "Not connected",
                    BrowserStatus::Loading => "Connecting...",
                    BrowserStatus::Error => "Disconnected",
                    BrowserStatus::Ready => "/",
                };
                let px_x = path_bar.origin.x + layout.item_gap;
                let avail = path_bar
                    .size
                    .width
                    .get()
                    .saturating_sub(layout.item_gap * 2);
                if avail > 0 {
                    self.clamped_chrome_text(
                        PixelPosition { x: px_x, y: text_y },
                        avail,
                        placeholder,
                        muted,
                    );
                }
            } else {
                let crumb_count = layout.breadcrumbs.len();
                for (idx, crumb) in layout.breadcrumbs.iter().enumerate() {
                    let cr = to_local(crumb.rect);
                    let hovered = browser.hovered == Some(BrowserAction::Breadcrumb(idx));
                    let is_last = idx + 1 == crumb_count;
                    if hovered {
                        let r = (cr.size.height.get() / 4).max(4);
                        self.rounded_rect(cr, r, 0, mix_color(bg, fg, 28), 0.8);
                    }
                    let pad = px(4.0);
                    let avail = cr.size.width.get().saturating_sub(pad * 2);
                    if avail > 0 {
                        self.clamped_chrome_text(
                            PixelPosition {
                                x: cr.origin.x + pad,
                                y: text_y,
                            },
                            avail,
                            &crumb.label,
                            if is_last || hovered { fg } else { muted },
                        );
                    }
                    if !is_last && crumb.label != "/" {
                        let sep = "/";
                        let sep_w = self.font.measure_text(ui_metrics, sep);
                        if let Some(sw) = NonZeroU32::new(sep_w.min(ATLAS_SIDE as u32)) {
                            let sep_x = cr.origin.x + cr.size.width.get() + px(2.0);
                            if sep_x + sw.get() < path_bar.origin.x + path_bar.size.width.get() {
                                self.glyph(
                                    PixelRect {
                                        origin: PixelPosition {
                                            x: sep_x,
                                            y: text_y,
                                        },
                                        size: PixelSize {
                                            width: sw,
                                            height: ui_metrics.cell.height,
                                        },
                                    },
                                    sep,
                                    CHROME_LABEL_CACHE,
                                    mix_color(bg, fg, 95),
                                    0.85,
                                );
                            }
                        }
                    }
                }
            }
        }

        // Inline input bar for Create Folder / Rename.
        if let (Some(prompt_abs), Some(prompt)) = (layout.prompt_rect, browser.prompt.as_ref()) {
            let box_rect = to_local(prompt_abs);
            let box_r = (box_rect.size.height.get() / 4).max(5);
            self.rounded_rect(box_rect, box_r, 0, mix_color(bg, fg, 20), 0.92);
            self.rounded_rect(box_rect, box_r, 1, mix_color(bg, accent, 175), 0.85);

            let icon_sz = layout
                .icon_size
                .min(box_rect.size.height.get().saturating_sub(6).max(10));
            let icon_x = box_rect.origin.x + layout.item_gap;
            let icon_y = box_rect.origin.y + box_rect.size.height.get().saturating_sub(icon_sz) / 2;
            let icon_svg = match prompt.kind {
                InlinePromptKind::CreateDir => svg::icons::FOLDER_PLUS,
                InlinePromptKind::Rename { .. } => svg::icons::PENCIL,
            };
            self.svg_mask(
                PixelPosition {
                    x: icon_x,
                    y: icon_y,
                },
                icon_sz,
                icon_svg,
                accent,
                0.95,
            );

            let text_x = icon_x + icon_sz + layout.item_gap;
            let text_y = box_rect.origin.y + box_rect.size.height.get().saturating_sub(cell_h) / 2;
            let caret_w = px(1.5).clamp(1, 2);
            let right_pad = layout.item_gap + caret_w + px(2.0);
            let text_avail = box_rect
                .origin
                .x
                .saturating_add(box_rect.size.width.get())
                .saturating_sub(right_pad)
                .saturating_sub(text_x);

            if prompt.text.is_empty() && prompt.preedit.is_empty() {
                let placeholder = match prompt.kind {
                    InlinePromptKind::CreateDir => "New folder name…",
                    InlinePromptKind::Rename { .. } => "New name…",
                };
                if text_avail > 0 {
                    self.clamped_chrome_text(
                        PixelPosition {
                            x: text_x,
                            y: text_y,
                        },
                        text_avail,
                        placeholder,
                        muted,
                    );
                }
                if let (Some(cw), Some(ch)) = (
                    NonZeroU32::new(caret_w),
                    NonZeroU32::new(cell_h.saturating_sub(2).max(8)),
                ) {
                    self.rect(
                        PixelRect {
                            origin: PixelPosition {
                                x: text_x,
                                y: text_y + 1,
                            },
                            size: PixelSize {
                                width: cw,
                                height: ch,
                            },
                        },
                        accent,
                        0.95,
                    );
                }
            } else {
                let cursor_byte = prompt.cursor.min(prompt.text.len());
                let (display, caret_byte) = if prompt.preedit.is_empty() {
                    (prompt.text.clone(), cursor_byte)
                } else {
                    let mut combined =
                        String::with_capacity(prompt.text.len() + prompt.preedit.len());
                    combined.push_str(&prompt.text[..cursor_byte]);
                    combined.push_str(&prompt.preedit);
                    combined.push_str(&prompt.text[cursor_byte..]);
                    (combined, cursor_byte + prompt.preedit.len())
                };

                // Scroll horizontally so `caret_byte` always stays inside `text_avail`.
                let mut view_start = 0usize;
                if text_avail > 0 {
                    while view_start < caret_byte
                        && self
                            .font
                            .measure_text(ui_metrics, &display[view_start..caret_byte])
                            > text_avail
                    {
                        let next_ch = display[view_start..]
                            .chars()
                            .next()
                            .map_or(1, char::len_utf8);
                        view_start = (view_start + next_ch).min(caret_byte);
                    }
                }
                let visible_slice = &display[view_start..];
                let caret_offset = self
                    .font
                    .measure_text(ui_metrics, &display[view_start..caret_byte])
                    .min(text_avail);

                // Selection highlight when active (e.g. Ctrl+A or Shift+Arrow).
                if prompt.preedit.is_empty()
                    && let Some(sel) = prompt.selection_range()
                    && sel.end > view_start
                    && text_avail > 0
                {
                    let sel_start = sel.start.max(view_start);
                    let sel_end = sel.end.min(display.len());
                    let x0 = self
                        .font
                        .measure_text(ui_metrics, &display[view_start..sel_start])
                        .min(text_avail);
                    let x1 = self
                        .font
                        .measure_text(ui_metrics, &display[view_start..sel_end])
                        .min(text_avail);
                    if let (Some(sw), Some(sh)) = (
                        NonZeroU32::new(x1.saturating_sub(x0)),
                        NonZeroU32::new(cell_h.saturating_sub(1).max(8)),
                    ) {
                        self.rounded_rect(
                            PixelRect {
                                origin: PixelPosition {
                                    x: text_x + x0,
                                    y: text_y,
                                },
                                size: PixelSize {
                                    width: sw,
                                    height: sh,
                                },
                            },
                            px(2.0),
                            0,
                            mix_color(bg, accent, 95),
                            0.55,
                        );
                    }
                }

                if text_avail > 0 && !visible_slice.is_empty() {
                    self.clamped_chrome_text(
                        PixelPosition {
                            x: text_x,
                            y: text_y,
                        },
                        text_avail,
                        visible_slice,
                        fg,
                    );
                }
                if let (Some(cw), Some(ch)) = (
                    NonZeroU32::new(caret_w),
                    NonZeroU32::new(cell_h.saturating_sub(2).max(8)),
                ) {
                    self.rect(
                        PixelRect {
                            origin: PixelPosition {
                                x: text_x + caret_offset,
                                y: text_y + 1,
                            },
                            size: PixelSize {
                                width: cw,
                                height: ch,
                            },
                        },
                        accent,
                        0.95,
                    );
                }
            }
        }

        // Body: Empty / Loading / Error state OR virtual-scrolled directory entries.
        let list_top = layout.list_top.saturating_sub(drawer_y);
        let list_bottom = layout.list_bottom.saturating_sub(drawer_y);
        let list_h = list_bottom.saturating_sub(list_top);
        let inner_x = 1 + layout.pad_x;
        let inner_w = area.width.get().saturating_sub(layout.pad_x * 2 + 1);

        match browser.status {
            BrowserStatus::NoSession => {
                if inner_w > 0 && list_h >= cell_h * 2 {
                    let y1 = list_top + list_h / 2 - cell_h - px(6.0);
                    let y2 = y1 + cell_h + px(6.0);
                    self.clamped_chrome_text(
                        PixelPosition { x: inner_x, y: y1 },
                        inner_w,
                        "No active SSH session",
                        fg,
                    );
                    self.clamped_chrome_text(
                        PixelPosition { x: inner_x, y: y2 },
                        inner_w,
                        "Run ssh <host> or connect below",
                        muted,
                    );
                }
                if let Some(connect_abs) = layout.connect_rect {
                    let btn = to_local(connect_abs);
                    let hovered = browser.hovered == Some(BrowserAction::ConnectSsh);
                    let r = (btn.size.height.get() / 4).max(5);
                    self.rounded_rect(
                        btn,
                        r,
                        0,
                        mix_color(bg, accent, if hovered { 68 } else { 42 }),
                        0.9,
                    );
                    self.rounded_rect(btn, r, 1, mix_color(bg, accent, 140), 0.65);
                    let label = "Connect SSH…";
                    let lw = self.font.measure_text(ui_metrics, label);
                    if let Some(w_nz) = NonZeroU32::new(lw.min(btn.size.width.get())) {
                        self.glyph(
                            PixelRect {
                                origin: PixelPosition {
                                    x: btn.origin.x
                                        + btn.size.width.get().saturating_sub(w_nz.get()) / 2,
                                    y: btn.origin.y
                                        + btn.size.height.get().saturating_sub(cell_h) / 2,
                                },
                                size: PixelSize {
                                    width: w_nz,
                                    height: ui_metrics.cell.height,
                                },
                            },
                            label,
                            CHROME_LABEL_CACHE,
                            fg,
                            0.95,
                        );
                    }
                }
            }
            BrowserStatus::Loading if browser.entries.is_empty() => {
                if inner_w > 0 && list_h >= cell_h {
                    let y = list_top + list_h / 2 - cell_h / 2;
                    let msg = if browser.path.is_empty() {
                        "Connecting via SFTP...".to_owned()
                    } else {
                        format!("Loading {}...", browser.path)
                    };
                    self.clamped_chrome_text(PixelPosition { x: inner_x, y }, inner_w, &msg, muted);
                }
            }
            BrowserStatus::Error => {
                if inner_w > 0 && list_h >= cell_h * 2 {
                    let y1 = list_top + list_h / 2 - cell_h.saturating_mul(2) - px(6.0);
                    self.clamped_chrome_text(
                        PixelPosition { x: inner_x, y: y1 },
                        inner_w,
                        "Could not load directory",
                        red,
                    );
                    if let Some(err) = &browser.error {
                        let line_step = cell_h + px(3.0);
                        let char_w = ui_metrics.cell.width.get().max(1);
                        let max_chars = (inner_w / char_w).max(12) as usize;
                        let mut remaining = err.as_str();
                        for line_idx in 0..3 {
                            if remaining.is_empty() {
                                break;
                            }
                            let y = y1 + cell_h + px(6.0) + line_step * line_idx;
                            if line_idx == 2 {
                                self.clamped_chrome_text(
                                    PixelPosition { x: inner_x, y },
                                    inner_w,
                                    remaining,
                                    muted,
                                );
                                break;
                            }
                            let split_at = remaining
                                .char_indices()
                                .nth(max_chars)
                                .map_or(remaining.len(), |(idx, _)| idx);
                            let (head, tail) = remaining.split_at(split_at);
                            self.clamped_chrome_text(
                                PixelPosition { x: inner_x, y },
                                inner_w,
                                head.trim_start(),
                                muted,
                            );
                            remaining = tail.trim_start();
                        }
                    }
                }
                if let Some(retry_abs) = layout.retry_rect {
                    let retry = to_local(retry_abs);
                    let hovered = browser.hovered == Some(BrowserAction::Retry);
                    let r = (retry.size.height.get() / 4).max(5);
                    self.rounded_rect(
                        retry,
                        r,
                        0,
                        mix_color(bg, accent, if hovered { 68 } else { 42 }),
                        0.9,
                    );
                    self.rounded_rect(retry, r, 1, mix_color(bg, accent, 140), 0.65);
                    let label = "Retry";
                    let lw = self.font.measure_text(ui_metrics, label);
                    if let Some(w_nz) = NonZeroU32::new(lw.min(retry.size.width.get())) {
                        self.glyph(
                            PixelRect {
                                origin: PixelPosition {
                                    x: retry.origin.x
                                        + retry.size.width.get().saturating_sub(w_nz.get()) / 2,
                                    y: retry.origin.y
                                        + retry.size.height.get().saturating_sub(cell_h) / 2,
                                },
                                size: PixelSize {
                                    width: w_nz,
                                    height: ui_metrics.cell.height,
                                },
                            },
                            label,
                            CHROME_LABEL_CACHE,
                            fg,
                            0.95,
                        );
                    }
                }
            }
            BrowserStatus::Ready | BrowserStatus::Loading => {
                if layout.rows.is_empty() {
                    if inner_w > 0 && list_h >= cell_h {
                        let y = list_top + list_h / 2 - cell_h / 2;
                        let empty_msg = if browser.entries.is_empty() {
                            "Empty directory"
                        } else {
                            "Only hidden files (toggle eye)"
                        };
                        self.clamped_chrome_text(
                            PixelPosition { x: inner_x, y },
                            inner_w,
                            empty_msg,
                            muted,
                        );
                    }
                } else {
                    for row in &layout.rows {
                        let Some(entry) = browser.entries.get(row.entry_idx) else {
                            continue;
                        };
                        let rect = to_local(row.rect);
                        let selected = browser.selected == Some(row.visible_idx);
                        let hovered = browser.hovered == Some(BrowserAction::Row(row.visible_idx));
                        if selected {
                            let fill = if browser.focused {
                                mix_color(bg, accent, 38)
                            } else {
                                mix_color(bg, fg, 22)
                            };
                            let border = if browser.focused {
                                mix_color(bg, accent, 130)
                            } else {
                                mix_color(bg, fg, 46)
                            };
                            self.rounded_rect(rect, layout.row_radius, 0, fill, 0.90);
                            self.rounded_rect(rect, layout.row_radius, 1, border, 0.45);
                        } else if hovered {
                            self.rounded_rect(
                                rect,
                                layout.row_radius,
                                0,
                                mix_color(bg, fg, 15),
                                0.75,
                            );
                        }

                        let icon_x = rect.origin.x + layout.item_gap;
                        let icon_y = rect.origin.y
                            + rect.size.height.get().saturating_sub(layout.icon_size) / 2;
                        let (icon_svg, icon_color) = match entry.kind {
                            EntryKind::Directory => (svg::icons::FOLDER, accent),
                            EntryKind::Symlink => (svg::icons::LINK, yellow),
                            EntryKind::File | EntryKind::Other => (svg::icons::FILE, muted),
                        };
                        self.svg_mask(
                            PixelPosition {
                                x: icon_x,
                                y: icon_y,
                            },
                            layout.icon_size,
                            icon_svg,
                            icon_color,
                            if selected || hovered { 0.95 } else { 0.82 },
                        );

                        let text_y =
                            rect.origin.y + rect.size.height.get().saturating_sub(cell_h) / 2;
                        let mut right_edge =
                            rect.origin.x + rect.size.width.get().saturating_sub(layout.item_gap);
                        if entry.kind != EntryKind::Directory
                            && let Some(size) = entry.size
                        {
                            let size_str = format_size(size);
                            let size_w = self.font.measure_text(ui_metrics, &size_str);
                            let name_min = ui_metrics.cell.width.get().saturating_mul(6);
                            let name_x = icon_x + layout.icon_size + layout.item_gap;
                            if right_edge > name_x + name_min + size_w + layout.item_gap
                                && let Some(sw) = NonZeroU32::new(size_w.min(ATLAS_SIDE as u32))
                            {
                                let sx = right_edge.saturating_sub(size_w);
                                self.glyph(
                                    PixelRect {
                                        origin: PixelPosition { x: sx, y: text_y },
                                        size: PixelSize {
                                            width: sw,
                                            height: ui_metrics.cell.height,
                                        },
                                    },
                                    &size_str,
                                    CHROME_LABEL_CACHE,
                                    mix_color(bg, fg, 110),
                                    0.85,
                                );
                                right_edge = sx.saturating_sub(layout.item_gap);
                            }
                        }

                        let name_x = icon_x + layout.icon_size + layout.item_gap;
                        let name_avail = right_edge.saturating_sub(name_x);
                        if name_avail > 0 {
                            let is_hidden = entry.name.starts_with('.');
                            let name_color = if selected {
                                fg
                            } else if is_hidden {
                                mix_color(bg, fg, 125)
                            } else if entry.kind == EntryKind::Directory || hovered {
                                mix_color(bg, fg, 220)
                            } else {
                                mix_color(bg, fg, 195)
                            };
                            self.clamped_chrome_text(
                                PixelPosition {
                                    x: name_x,
                                    y: text_y,
                                },
                                name_avail,
                                &entry.name,
                                name_color,
                            );
                        }
                    }

                    // Scrollbar thumb when entries exceed visible viewport.
                    let total = browser.visible_indices.len();
                    let visible = layout.visible_rows.max(1);
                    if total > visible && list_h > 16 {
                        let thumb_h = ((u64::from(list_h) * visible as u64) / total as u64)
                            .max(18)
                            .min(u64::from(list_h)) as u32;
                        let travel = list_h.saturating_sub(thumb_h);
                        let max_scroll = total - visible;
                        let thumb_y = list_top
                            + ((u64::from(travel) * browser.scroll as u64) / max_scroll as u64)
                                as u32;
                        let bar_w = px(3.0).clamp(2, 4);
                        if let (Some(w), Some(h)) =
                            (NonZeroU32::new(bar_w), NonZeroU32::new(thumb_h))
                        {
                            self.rounded_rect(
                                PixelRect {
                                    origin: PixelPosition {
                                        x: area.width.get().saturating_sub(bar_w + px(3.0)),
                                        y: thumb_y,
                                    },
                                    size: PixelSize {
                                        width: w,
                                        height: h,
                                    },
                                },
                                bar_w / 2,
                                0,
                                muted,
                                0.65,
                            );
                        }
                    }
                }
            }
        }

        // Bottom transfer queue strip (visible only when transfers exist).
        if let Some(xfer_top_abs) = layout.transfers_top {
            let xfer_top = xfer_top_abs.saturating_sub(drawer_y);
            if let Some(w_nz) = NonZeroU32::new(inner_w) {
                self.rect(
                    PixelRect {
                        origin: PixelPosition {
                            x: inner_x,
                            y: xfer_top,
                        },
                        size: PixelSize {
                            width: w_nz,
                            height: NonZeroU32::new(1).unwrap(),
                        },
                    },
                    mix_color(bg, fg, 34),
                    0.55,
                );
            }
            for slot in &layout.transfers {
                let Some(item) = browser.transfers.iter().find(|t| t.id == slot.id) else {
                    continue;
                };
                let rect = to_local(slot.rect);
                let btn = to_local(slot.button_rect);
                let r = (rect.size.height.get() / 4).max(5);
                self.rounded_rect(rect, r, 0, mix_color(bg, fg, 15), 0.85);
                self.rounded_rect(rect, r, 1, mix_color(bg, fg, 32), 0.45);

                let btn_hovered = browser.hovered == Some(BrowserAction::TransferButton(slot.id));
                if btn_hovered {
                    self.rounded_rect(
                        btn,
                        btn.size.width.get() / 2,
                        0,
                        mix_color(bg, fg, 44),
                        0.85,
                    );
                }
                let icon_sz = (btn.size.width.get().saturating_mul(52) / 100)
                    .max(8)
                    .min(btn.size.width.get());
                self.svg_mask(
                    PixelPosition {
                        x: btn.origin.x + btn.size.width.get().saturating_sub(icon_sz) / 2,
                        y: btn.origin.y + btn.size.height.get().saturating_sub(icon_sz) / 2,
                    },
                    icon_sz,
                    svg::icons::CLOSE,
                    if btn_hovered { fg } else { muted },
                    0.9,
                );

                let text_y = rect.origin.y + rect.size.height.get().saturating_sub(cell_h + 3) / 2;
                let status_str = match &item.state {
                    TransferState::Queued => "Queued".to_owned(),
                    TransferState::Running => {
                        if item.total_bytes > 0 {
                            let pct = ((u128::from(item.done_bytes) * 100)
                                / u128::from(item.total_bytes))
                            .min(100);
                            format!("{pct}%")
                        } else {
                            format_size(item.done_bytes)
                        }
                    }
                    TransferState::Finished(_) => "Done".to_owned(),
                    TransferState::Failed(_) => "Failed".to_owned(),
                    TransferState::Cancelled => "Cancelled".to_owned(),
                };
                let status_color = match &item.state {
                    TransferState::Finished(_) => green,
                    TransferState::Failed(_) => red,
                    TransferState::Cancelled => muted,
                    _ => accent,
                };
                let status_w = self.font.measure_text(ui_metrics, &status_str);
                let mut right_edge = btn.origin.x.saturating_sub(px(4.0));
                let label_x = rect.origin.x + layout.item_gap;
                if right_edge > label_x + status_w + px(24.0)
                    && let Some(sw) = NonZeroU32::new(status_w.min(ATLAS_SIDE as u32))
                {
                    let sx = right_edge.saturating_sub(status_w);
                    self.glyph(
                        PixelRect {
                            origin: PixelPosition { x: sx, y: text_y },
                            size: PixelSize {
                                width: sw,
                                height: ui_metrics.cell.height,
                            },
                        },
                        &status_str,
                        CHROME_LABEL_CACHE,
                        status_color,
                        0.92,
                    );
                    right_edge = sx.saturating_sub(layout.item_gap);
                }

                let arrow = match item.direction {
                    TransferDirection::Upload => "↑ ",
                    TransferDirection::Download => "↓ ",
                };
                let title = format!("{arrow}{}", item.name);
                let avail = right_edge.saturating_sub(label_x);
                if avail > 0 {
                    self.clamped_chrome_text(
                        PixelPosition {
                            x: label_x,
                            y: text_y,
                        },
                        avail,
                        &title,
                        fg,
                    );
                }

                // Thin bottom progress strip inside the transfer card.
                let bar_inset = px(5.0);
                let bar_total = rect.size.width.get().saturating_sub(bar_inset * 2);
                let fill_w = match &item.state {
                    TransferState::Finished(_) => bar_total,
                    TransferState::Running if item.total_bytes > 0 => {
                        ((u128::from(bar_total) * u128::from(item.done_bytes))
                            / u128::from(item.total_bytes))
                        .min(u128::from(bar_total)) as u32
                    }
                    TransferState::Running => (bar_total / 3).max(4),
                    _ => 0,
                };
                if let (Some(fw), Some(bh)) = (NonZeroU32::new(fill_w), NonZeroU32::new(2)) {
                    self.rect(
                        PixelRect {
                            origin: PixelPosition {
                                x: rect.origin.x + bar_inset,
                                y: rect.origin.y + rect.size.height.get() - 3,
                            },
                            size: PixelSize {
                                width: fw,
                                height: bh,
                            },
                        },
                        status_color,
                        0.9,
                    );
                }
            }
        }

        self.area = prev_area;
        start..self.instances.len() as u32
    }
}
