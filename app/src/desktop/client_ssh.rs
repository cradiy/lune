//! Per-tab SSH remote directory browser integration on `Client`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use winit::dpi::PhysicalPosition;
use winit::event::{Ime, KeyEvent};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

use super::clipboard;
use super::confirm::{self, ConfirmTarget};
use super::context_menu::{ContextMenu, MenuAction, MenuEntry};
use super::directory;
use super::paint::NoticeKind;
use super::ssh::{
    self, BrowserAction, BrowserStatus, EntryKind, InlinePrompt, InlinePromptKind,
    SshBrowserUpdate, SshOpKind, SshOpResult, SshUploadPicked, TransferDirection, TransferState,
    TransferUpdate,
};
use super::{Client, PaneId, TerminalMode};

const SSH_POLL_INTERVAL: Duration = Duration::from_millis(450);

impl Client {
    pub(super) fn ssh_browser(&self) -> &ssh::SshBrowser {
        &self.tabs[self.active].ssh_browser
    }

    pub(super) fn ssh_browser_mut(&mut self) -> &mut ssh::SshBrowser {
        &mut self.tabs[self.active].ssh_browser
    }

    pub(super) fn tab_index_for_pane(&self, pane_id: PaneId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.pane(pane_id).is_some())
    }

    pub(super) fn disconnect_unused_ssh_session(&self, session_key: &str) {
        let still_used = self.tabs.iter().any(|tab| {
            tab.ssh_browser
                .session
                .as_ref()
                .is_some_and(|s| s.key() == session_key)
        });
        if !still_used && let Some(worker) = &self.sftp_worker {
            worker.disconnect(session_key.to_owned());
        }
    }

    fn ensure_sftp_worker(&mut self) -> bool {
        if self.sftp_worker.is_some() {
            return true;
        }
        match ssh::SftpWorker::spawn(self.proxy.clone()) {
            Ok(worker) => {
                self.sftp_worker = Some(worker);
                true
            }
            Err(error) => {
                log::warn!("Failed to start SFTP worker: {error}");
                self.show_notice(NoticeKind::Error, format!("SFTP worker failed: {error}"));
                false
            }
        }
    }

    pub(super) fn toggle_ssh_browser(&mut self) {
        let next_open = !self.ssh_browser().open;
        let browser = self.ssh_browser_mut();
        browser.open = next_open;
        browser.focused = false;
        browser.hovered = None;
        browser.prompt = None;
        if next_open {
            self.sync_ssh_browser_session(true);
        } else {
            self.ssh_browser_resize_drag = None;
            self.restore_pane_ime();
        }
        self.resize_pending = true;
        self.apply_resize();
        self.painter.invalidate_overlay();
        self.update_cursor_icon();
        self.window.request_redraw();
    }

    pub(super) fn close_ssh_browser(&mut self) {
        if !self.ssh_browser().open {
            return;
        }
        let browser = self.ssh_browser_mut();
        browser.open = false;
        browser.focused = false;
        browser.hovered = None;
        browser.prompt = None;
        self.ssh_browser_resize_drag = None;
        self.restore_pane_ime();
        self.resize_pending = true;
        self.apply_resize();
        self.painter.invalidate_overlay();
        self.update_cursor_icon();
        self.window.request_redraw();
    }

    fn restore_pane_ime(&mut self) {
        self.overlay_ime_area.invalidate();
        let pane = self.tabs[self.active].focused_pane_mut();
        pane.invalidate_ime_area();
        self.window
            .set_ime_allowed(self.focused && self.confirm.is_none() && pane.allows_ime());
        self.sync_active_ime_area();
    }

    pub(super) fn reflow_ssh_browser(&mut self) {
        let size = self.painter.size();
        let chrome_cell = self.painter.chrome_metrics().cell;
        let scale = self.window.scale_factor();
        let top_inset = if self.mode == TerminalMode::Modern {
            self.titlebar.height
        } else {
            0
        };
        let bottom_inset = if self.mode == TerminalMode::Classic {
            self.bar.height
        } else {
            0
        };
        let left_bar_width = if self.mode == TerminalMode::Modern {
            self.titlebar.sidebar_width
        } else {
            0
        };
        self.tabs[self.active].ssh_browser.reflow(
            size,
            chrome_cell,
            scale,
            top_inset,
            bottom_inset,
            left_bar_width,
        );
    }

    pub(super) fn compute_tab_ssh_browser_width(
        &self,
        tab_index: usize,
        size: winit::dpi::PhysicalSize<u32>,
        chrome_cell: lune_terminal::PixelSize,
        scale: f64,
        left_bar_width: u32,
    ) -> u32 {
        let browser = &self.tabs[tab_index].ssh_browser;
        ssh::SshBrowser::compute_width(
            size,
            chrome_cell,
            scale,
            browser.open,
            left_bar_width,
            browser.width_cells,
        )
    }

    pub(super) fn poll_ssh_browser(&mut self, now: Instant) -> Option<Instant> {
        if !self.ssh_browser().open {
            return None;
        }
        if now >= self.ssh_poll_next {
            self.ssh_poll_next = now + SSH_POLL_INTERVAL;
            self.sync_ssh_browser_session(false);
        }
        Some(self.ssh_poll_next)
    }

    pub(super) fn sync_ssh_browser_session(&mut self, force_refresh: bool) {
        if !self.ssh_browser().open {
            return;
        }
        let pane = self.tabs[self.active].focused_pane();
        let pane_id = pane.id;
        let detected = ssh::detect_pane_ssh(
            pane.session.foreground_process_group(),
            pane.session.child_id(),
        );
        let remote_osc7 = pane
            .session
            .processor()
            .working_directory_uri()
            .map(str::to_owned);

        let pane_switched = self.ssh_browser().active_pane != Some(pane_id);
        self.ssh_browser_mut().active_pane = Some(pane_id);

        let Some(session) = detected else {
            let had_session = self.ssh_browser().session.is_some()
                || self.ssh_browser().status != BrowserStatus::NoSession;
            let prev_key = self.ssh_browser_mut().session.take().map(|prev| prev.key());
            self.ssh_browser_mut().clear_session();
            if let Some(key) = prev_key {
                self.disconnect_unused_ssh_session(&key);
            }
            if had_session || pane_switched {
                self.reflow_ssh_browser();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
            return;
        };

        let session_changed = self
            .ssh_browser()
            .session
            .as_ref()
            .is_none_or(|prev| prev.key() != session.key());
        if session_changed {
            let prev_key = self.ssh_browser_mut().session.take().map(|prev| prev.key());
            self.ssh_browser_mut().clear_session();
            self.ssh_browser_mut().session = Some(session.clone());
            if let Some(key) = prev_key {
                self.disconnect_unused_ssh_session(&key);
            }
        }

        if !session.is_socket_live() {
            if self.ssh_browser().status != BrowserStatus::Loading {
                let browser = self.ssh_browser_mut();
                browser.status = BrowserStatus::Loading;
                browser.error = None;
                self.reflow_ssh_browser();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
            return;
        }

        // Check remote OSC 7 CWD follow when enabled.
        let followed_path = if self.ssh_browser().follow_cwd
            && let Some(uri) = remote_osc7.as_deref()
            && self.ssh_browser().last_followed_uri.as_deref() != Some(uri)
            && let Some((_, remote_dir)) = directory::remote_path(uri)
        {
            self.ssh_browser_mut().last_followed_uri = Some(uri.to_owned());
            Some(remote_dir)
        } else {
            None
        };

        let browser = self.ssh_browser();
        let should_fetch = force_refresh
            || pane_switched
            || session_changed
            || followed_path.is_some()
            || (browser.status == BrowserStatus::Loading
                && browser.entries.is_empty()
                && browser.generation == 0)
            || browser.status == BrowserStatus::NoSession;

        if should_fetch {
            let target =
                followed_path.or_else(|| (!browser.path.is_empty()).then(|| browser.path.clone()));
            self.request_ssh_list_dir_for_tab(self.active, target, false);
        }
    }

    pub(super) fn request_ssh_list_dir(&mut self, path: Option<String>, verify_directory: bool) {
        self.request_ssh_list_dir_for_tab(self.active, path, verify_directory);
    }

    pub(super) fn request_ssh_list_dir_for_tab(
        &mut self,
        tab_index: usize,
        path: Option<String>,
        verify_directory: bool,
    ) {
        let Some(tab) = self.tabs.get(tab_index) else {
            return;
        };
        let Some(session) = tab.ssh_browser.session.clone() else {
            return;
        };
        let pane_id = tab.ssh_browser.active_pane.unwrap_or(tab.focused);
        if !self.ensure_sftp_worker() {
            let browser = &mut self.tabs[tab_index].ssh_browser;
            browser.status = BrowserStatus::Error;
            browser.error = Some("Could not start SFTP worker".to_owned());
            if tab_index == self.active {
                self.reflow_ssh_browser();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
            return;
        }
        let browser = &mut self.tabs[tab_index].ssh_browser;
        let generation = browser.next_generation();
        browser.status = BrowserStatus::Loading;
        browser.error = None;
        if let Some(worker) = &self.sftp_worker {
            worker.list_dir(pane_id, generation, session, path, verify_directory);
        }
        if tab_index == self.active {
            self.reflow_ssh_browser();
            self.painter.invalidate_overlay();
            self.window.request_redraw();
        }
    }

    pub(super) fn handle_ssh_browser_update(&mut self, update: SshBrowserUpdate) {
        let Some(tab_index) = self.tab_index_for_pane(update.pane_id) else {
            return;
        };
        if self.tabs[tab_index].ssh_browser.apply_update(update) && tab_index == self.active {
            self.reflow_ssh_browser();
            self.painter.invalidate_overlay();
            self.window.request_redraw();
        }
    }

    pub(super) fn handle_ssh_browser_action(&mut self, action: BrowserAction) {
        match action {
            BrowserAction::Close => self.close_ssh_browser(),
            BrowserAction::Up => {
                self.close_ssh_prompt();
                if let Some(parent) = self.ssh_browser().parent_path() {
                    self.request_ssh_list_dir(Some(parent), false);
                }
            }
            BrowserAction::Refresh | BrowserAction::Retry => {
                self.close_ssh_prompt();
                self.sync_ssh_browser_session(true);
            }
            BrowserAction::ToggleHidden => {
                let browser = self.ssh_browser_mut();
                browser.show_hidden = !browser.show_hidden;
                browser.rebuild_visible();
                self.reflow_ssh_browser();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
            BrowserAction::ToggleFollowCwd => {
                let follow = !self.ssh_browser().follow_cwd;
                let browser = self.ssh_browser_mut();
                browser.follow_cwd = follow;
                if follow {
                    browser.last_followed_uri = None;
                    self.sync_ssh_browser_session(false);
                }
                self.reflow_ssh_browser();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
            BrowserAction::Upload => {
                self.close_ssh_prompt();
                self.open_ssh_upload_picker();
            }
            BrowserAction::NewFolder => {
                self.toggle_ssh_new_folder_prompt();
            }
            BrowserAction::Rename => {
                self.toggle_ssh_rename_prompt();
            }
            BrowserAction::NewSshTab => {
                self.close_ssh_prompt();
                self.new_tab_from_current_ssh_or_picker();
            }
            BrowserAction::ConnectSsh => {
                self.close_ssh_prompt();
                self.open_ssh_connect_palette();
            }
            BrowserAction::PromptInput => {
                self.ssh_browser_mut().focused = true;
            }
            BrowserAction::Breadcrumb(idx) => {
                self.close_ssh_prompt();
                if let Some(crumb) = self.ssh_browser().layout.breadcrumbs.get(idx) {
                    let target = crumb.path.clone();
                    self.request_ssh_list_dir(Some(target), false);
                }
            }
            BrowserAction::Row(visible_idx) => {
                self.close_ssh_prompt();
                self.ssh_browser_mut().focused = true;
                let is_double = self
                    .ssh_browser_mut()
                    .record_row_click(visible_idx, Instant::now());
                if is_double
                    && let Some(entry) = self.ssh_browser().entry_at_visible(visible_idx)
                    && matches!(entry.kind, EntryKind::Directory | EntryKind::Symlink)
                {
                    let target = self.ssh_browser().full_path_for(&entry.name);
                    let verify = entry.kind == EntryKind::Symlink;
                    self.request_ssh_list_dir(Some(target), verify);
                    return;
                }
                self.reflow_ssh_browser();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
            BrowserAction::TransferButton(id) => {
                if self.ssh_browser_mut().cancel_or_dismiss_transfer(id) {
                    self.reflow_ssh_browser();
                    self.painter.invalidate_overlay();
                    self.window.request_redraw();
                }
            }
        }
    }

    pub(super) fn open_ssh_prompt(&mut self, prompt: InlinePrompt) {
        let browser = self.ssh_browser_mut();
        browser.prompt = Some(prompt);
        browser.focused = true;
        self.window.set_ime_allowed(self.focused);
        self.reflow_ssh_browser();
        self.overlay_ime_area.invalidate();
        self.sync_active_ime_area();
        self.painter.invalidate_overlay();
        self.update_cursor_icon();
        self.window.request_redraw();
    }

    pub(super) fn close_ssh_prompt(&mut self) {
        if self.ssh_browser_mut().prompt.take().is_some() {
            self.restore_pane_ime();
            self.reflow_ssh_browser();
            self.painter.invalidate_overlay();
            self.update_cursor_icon();
            self.window.request_redraw();
        }
    }

    pub(super) fn toggle_ssh_new_folder_prompt(&mut self) {
        if matches!(
            self.ssh_browser().prompt.as_ref().map(|p| &p.kind),
            Some(InlinePromptKind::CreateDir)
        ) {
            self.close_ssh_prompt();
            return;
        }
        if self.ssh_browser().status != BrowserStatus::Ready || self.ssh_browser().path.is_empty() {
            return;
        }
        self.open_ssh_prompt(InlinePrompt::create_dir());
    }

    pub(super) fn toggle_ssh_rename_prompt(&mut self) {
        if matches!(
            self.ssh_browser().prompt.as_ref().map(|p| &p.kind),
            Some(InlinePromptKind::Rename { .. })
        ) {
            self.close_ssh_prompt();
            return;
        }
        if self.ssh_browser().status != BrowserStatus::Ready {
            return;
        }
        let Some(entry) = self.ssh_browser().selected_entry() else {
            return;
        };
        let name = entry.name.clone();
        let path = self.ssh_browser().full_path_for(&name);
        self.open_ssh_prompt(InlinePrompt::rename(path, name));
    }

    pub(super) fn start_ssh_rename(&mut self, path: String, name: String) {
        if self.ssh_browser().status != BrowserStatus::Ready {
            return;
        }
        self.open_ssh_prompt(InlinePrompt::rename(path, name));
    }

    pub(super) fn handle_ssh_prompt_key(&mut self, event: &KeyEvent) {
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let super_key = self.modifiers.super_key();
        let mut changed = false;

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_ssh_prompt();
                return;
            }
            Key::Named(NamedKey::Enter) => {
                self.submit_ssh_prompt();
                return;
            }
            Key::Named(NamedKey::ArrowLeft) if !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    changed = prompt.move_left(shift, ctrl);
                }
            }
            Key::Named(NamedKey::ArrowRight) if !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    changed = prompt.move_right(shift, ctrl);
                }
            }
            Key::Named(NamedKey::Home) if !ctrl && !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    changed = prompt.move_home(shift);
                }
            }
            Key::Named(NamedKey::End) if !ctrl && !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    changed = prompt.move_end(shift);
                }
            }
            Key::Named(NamedKey::Backspace) if !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    changed = if ctrl {
                        prompt.delete_word()
                    } else {
                        prompt.backspace()
                    };
                }
            }
            Key::Named(NamedKey::Delete) if !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    changed = if ctrl {
                        prompt.delete_word_forward()
                    } else {
                        prompt.delete_forward()
                    };
                }
            }
            Key::Character(text) if ctrl && !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    if text.eq_ignore_ascii_case("a") {
                        changed = prompt.select_all();
                    } else if text.eq_ignore_ascii_case("e") {
                        changed = prompt.move_end(shift);
                    } else if text.eq_ignore_ascii_case("b") {
                        changed = prompt.move_left(shift, false);
                    } else if text.eq_ignore_ascii_case("f") {
                        changed = prompt.move_right(shift, false);
                    } else if text.eq_ignore_ascii_case("h") {
                        changed = prompt.backspace();
                    } else if text.eq_ignore_ascii_case("d") {
                        changed = prompt.delete_forward();
                    } else if text.eq_ignore_ascii_case("w") {
                        changed = prompt.delete_word();
                    } else if text.eq_ignore_ascii_case("u") {
                        changed = prompt.delete_to_start();
                    } else if text.eq_ignore_ascii_case("k") {
                        changed = prompt.delete_to_end();
                    }
                }
            }
            Key::Named(NamedKey::Space) if !ctrl && !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    changed = prompt.push_text(" ");
                }
            }
            Key::Character(text) if !ctrl && !alt && !super_key => {
                if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
                    if event.physical_key == PhysicalKey::Code(KeyCode::Backspace) {
                        changed = prompt.backspace();
                    } else if event.physical_key == PhysicalKey::Code(KeyCode::Delete) {
                        changed = prompt.delete_forward();
                    } else {
                        changed = prompt.push_text(text);
                    }
                }
            }
            _ => {
                if !alt
                    && !super_key
                    && let Some(prompt) = &mut self.ssh_browser_mut().prompt
                {
                    match event.physical_key {
                        PhysicalKey::Code(KeyCode::Backspace) => {
                            changed = if ctrl {
                                prompt.delete_word()
                            } else {
                                prompt.backspace()
                            };
                        }
                        PhysicalKey::Code(KeyCode::Delete) => {
                            changed = if ctrl {
                                prompt.delete_word_forward()
                            } else {
                                prompt.delete_forward()
                            };
                        }
                        _ => return,
                    }
                } else {
                    return;
                }
            }
        }

        if changed {
            self.sync_active_ime_area();
            self.painter.invalidate_overlay();
            self.window.request_redraw();
        }
    }

    pub(super) fn click_ssh_prompt(&mut self, point: PhysicalPosition<f64>) {
        let Some(prompt_rect) = self.ssh_browser().layout.prompt_rect else {
            return;
        };
        let layout = &self.ssh_browser().layout;
        let icon_sz = layout
            .icon_size
            .min(prompt_rect.size.height.get().saturating_sub(6).max(10));
        let text_x = prompt_rect.origin.x + layout.item_gap + icon_sz + layout.item_gap;
        let rel_x = (point.x - f64::from(text_x)).max(0.0);
        let cell_w = f64::from(self.painter.chrome_metrics().cell.width.get().max(1));
        let target_cols = (rel_x / cell_w).round() as usize;
        if let Some(prompt) = &mut self.ssh_browser_mut().prompt {
            let mut byte_pos = prompt.text.len();
            let mut cols = 0usize;
            for (idx, ch) in prompt.text.char_indices() {
                if cols >= target_cols {
                    byte_pos = idx;
                    break;
                }
                cols += if ch.is_ascii() { 1 } else { 2 };
            }
            if prompt.set_cursor(byte_pos) {
                self.sync_active_ime_area();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
        }
        self.ssh_browser_mut().focused = true;
    }

    pub(super) fn handle_ssh_prompt_ime(&mut self, ime: Ime) {
        let Some(prompt) = &mut self.ssh_browser_mut().prompt else {
            return;
        };
        match ime {
            Ime::Preedit(text, _) => {
                if prompt.preedit != text {
                    prompt.preedit = text;
                    self.sync_active_ime_area();
                    self.painter.invalidate_overlay();
                    self.window.request_redraw();
                }
            }
            Ime::Commit(text) => {
                prompt.preedit.clear();
                prompt.push_text(&text);
                self.sync_active_ime_area();
                self.painter.invalidate_overlay();
                self.window.request_redraw();
            }
            _ => {}
        }
    }

    fn submit_ssh_prompt(&mut self) {
        let Some(prompt) = self.ssh_browser().prompt.clone() else {
            return;
        };
        let name = prompt.text.trim();
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\0')
        {
            self.show_notice(NoticeKind::Warning, "Invalid name".into());
            return;
        }

        let Some(session) = self.ssh_browser().session.clone() else {
            self.close_ssh_prompt();
            return;
        };
        let current_dir = self.ssh_browser().path.clone();
        if current_dir.is_empty() {
            self.close_ssh_prompt();
            return;
        }
        let pane_id = self
            .ssh_browser()
            .active_pane
            .unwrap_or(self.tabs[self.active].focused);

        match prompt.kind {
            InlinePromptKind::CreateDir => {
                let target = ssh::join_remote_path(&current_dir, name);
                self.close_ssh_prompt();
                if self.ensure_sftp_worker()
                    && let Some(worker) = &self.sftp_worker
                {
                    worker.create_dir(pane_id, session, target);
                }
            }
            InlinePromptKind::Rename {
                old_path,
                original_name,
            } => {
                if name == original_name {
                    self.close_ssh_prompt();
                    return;
                }
                let parent = ssh::parent_remote_path(&old_path).unwrap_or(current_dir);
                let new_path = ssh::join_remote_path(&parent, name);
                self.close_ssh_prompt();
                if self.ensure_sftp_worker()
                    && let Some(worker) = &self.sftp_worker
                {
                    worker.rename(pane_id, session, old_path, new_path);
                }
            }
        }
    }

    pub(super) fn handle_ssh_browser_key(&mut self, event: &KeyEvent) -> bool {
        if !self.ssh_browser().open || !self.ssh_browser().focused {
            return false;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.ssh_browser_mut().focused = false;
                self.painter.invalidate_overlay();
                self.window.request_redraw();
                true
            }
            Key::Named(NamedKey::F2) => {
                self.toggle_ssh_rename_prompt();
                true
            }
            Key::Named(NamedKey::ArrowUp) => {
                if self.ssh_browser_mut().move_selection(-1) {
                    self.reflow_ssh_browser();
                    self.painter.invalidate_overlay();
                    self.window.request_redraw();
                }
                true
            }
            Key::Named(NamedKey::ArrowDown) => {
                if self.ssh_browser_mut().move_selection(1) {
                    self.reflow_ssh_browser();
                    self.painter.invalidate_overlay();
                    self.window.request_redraw();
                }
                true
            }
            Key::Named(NamedKey::PageUp) => {
                let page = self.ssh_browser().layout.visible_rows.max(1) as isize;
                if self.ssh_browser_mut().move_selection(-page) {
                    self.reflow_ssh_browser();
                    self.painter.invalidate_overlay();
                    self.window.request_redraw();
                }
                true
            }
            Key::Named(NamedKey::PageDown) => {
                let page = self.ssh_browser().layout.visible_rows.max(1) as isize;
                if self.ssh_browser_mut().move_selection(page) {
                    self.reflow_ssh_browser();
                    self.painter.invalidate_overlay();
                    self.window.request_redraw();
                }
                true
            }
            Key::Named(NamedKey::Enter | NamedKey::ArrowRight) => {
                if let Some(entry) = self.ssh_browser().selected_entry()
                    && matches!(entry.kind, EntryKind::Directory | EntryKind::Symlink)
                {
                    let target = self.ssh_browser().full_path_for(&entry.name);
                    let verify = entry.kind == EntryKind::Symlink;
                    self.request_ssh_list_dir(Some(target), verify);
                }
                true
            }
            Key::Named(NamedKey::Backspace | NamedKey::ArrowLeft) => {
                self.handle_ssh_browser_action(BrowserAction::Up);
                true
            }
            Key::Character(text) if !self.modifiers.control_key() && !self.modifiers.alt_key() => {
                match text.as_str() {
                    "k" => {
                        if self.ssh_browser_mut().move_selection(-1) {
                            self.reflow_ssh_browser();
                            self.painter.invalidate_overlay();
                            self.window.request_redraw();
                        }
                        true
                    }
                    "j" => {
                        if self.ssh_browser_mut().move_selection(1) {
                            self.reflow_ssh_browser();
                            self.painter.invalidate_overlay();
                            self.window.request_redraw();
                        }
                        true
                    }
                    "h" => {
                        self.handle_ssh_browser_action(BrowserAction::Up);
                        true
                    }
                    "l" => {
                        if let Some(entry) = self.ssh_browser().selected_entry()
                            && matches!(entry.kind, EntryKind::Directory | EntryKind::Symlink)
                        {
                            let target = self.ssh_browser().full_path_for(&entry.name);
                            let verify = entry.kind == EntryKind::Symlink;
                            self.request_ssh_list_dir(Some(target), verify);
                        }
                        true
                    }
                    "r" => {
                        self.handle_ssh_browser_action(BrowserAction::Refresh);
                        true
                    }
                    "n" => {
                        self.toggle_ssh_new_folder_prompt();
                        true
                    }
                    "u" => {
                        self.open_ssh_upload_picker();
                        true
                    }
                    "." => {
                        self.handle_ssh_browser_action(BrowserAction::ToggleHidden);
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    pub(super) fn open_ssh_context_menu(
        &mut self,
        pos: PhysicalPosition<f64>,
        visible_row: Option<usize>,
    ) {
        let mut entries = Vec::new();
        let ready = self.ssh_browser().status == BrowserStatus::Ready
            && !self.ssh_browser().path.is_empty();
        if let Some(row_idx) = visible_row
            && let Some(entry) = self.ssh_browser().entry_at_visible(row_idx).cloned()
        {
            self.ssh_browser_mut().selected = Some(row_idx);
            let full_path = self.ssh_browser().full_path_for(&entry.name);
            if entry.kind == EntryKind::Directory {
                entries.push(MenuEntry::item(
                    MenuAction::SshOpenDir(full_path.clone()),
                    "Open Directory",
                    "Enter",
                ));
                entries.push(MenuEntry::item(
                    MenuAction::SshCdHere(full_path.clone()),
                    "cd Here in Terminal",
                    "",
                ));
            } else if entry.kind == EntryKind::Symlink {
                entries.push(MenuEntry::item(
                    MenuAction::SshOpenDir(full_path.clone()),
                    "Open as Directory",
                    "Enter",
                ));
            }
            entries.push(MenuEntry::item(
                MenuAction::SshDownload {
                    path: full_path.clone(),
                    is_dir: entry.kind == EntryKind::Directory,
                },
                "Download to Downloads",
                "",
            ));
            entries.push(MenuEntry::item(
                MenuAction::SshRename {
                    path: full_path.clone(),
                    name: entry.name.clone(),
                },
                "Rename",
                "F2",
            ));
            entries.push(MenuEntry::item(
                MenuAction::SshCopyPath(full_path.clone()),
                "Copy Remote Path",
                "",
            ));
            entries.push(MenuEntry::item(
                MenuAction::SshInsertPath(full_path.clone()),
                "Insert Path in Terminal",
                "",
            ));
            entries.push(MenuEntry::Separator);
            if ready {
                entries.push(MenuEntry::item(MenuAction::SshNewFolder, "New Folder", "n"));
                entries.push(MenuEntry::item(MenuAction::SshUpload, "Upload Files…", "u"));
            }
            entries.push(MenuEntry::item(MenuAction::SshRefresh, "Refresh", "r"));
            entries.push(MenuEntry::danger(
                MenuAction::SshDelete {
                    path: full_path,
                    is_dir: entry.kind == EntryKind::Directory,
                },
                "Delete",
                "",
            ));
        } else if ready {
            let current = self.ssh_browser().path.clone();
            entries.push(MenuEntry::item(
                MenuAction::SshNewTab,
                "New SSH Tab (this host)",
                "",
            ));
            entries.push(MenuEntry::item(
                MenuAction::SshConnect,
                "Connect SSH Host…",
                "",
            ));
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(MenuAction::SshUpload, "Upload Files…", "u"));
            entries.push(MenuEntry::item(MenuAction::SshNewFolder, "New Folder", "n"));
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(
                MenuAction::SshCdHere(current.clone()),
                "cd Here in Terminal",
                "",
            ));
            entries.push(MenuEntry::item(
                MenuAction::SshCopyPath(current),
                "Copy Current Path",
                "",
            ));
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(MenuAction::SshRefresh, "Refresh", "r"));
        } else {
            entries.push(MenuEntry::item(
                MenuAction::SshConnect,
                "Connect SSH Host…",
                "",
            ));
            entries.push(MenuEntry::item(MenuAction::SshRefresh, "Refresh", "r"));
        }

        let anchor = lune_terminal::PixelPosition {
            x: pos.x.max(0.0) as u32,
            y: pos.y.max(0.0) as u32,
        };
        if let Some(menu) = ContextMenu::new(anchor, entries) {
            self.context_menu = Some(menu);
            self.painter.invalidate_overlay();
            self.window.request_redraw();
        }
    }

    pub(super) fn ssh_cd_in_terminal(&mut self, path: &str) {
        let cmd = format!("cd {}\r", ssh::posix_shell_quote(path));
        self.close_ssh_prompt();
        self.ssh_browser_mut().focused = false;
        self.tabs[self.active].focused_pane_mut().commit_paste(cmd);
        self.painter.invalidate_overlay();
        self.window.request_redraw();
    }

    pub(super) fn ssh_insert_path_in_terminal(&mut self, path: &str) {
        let quoted = ssh::posix_shell_quote(path);
        self.close_ssh_prompt();
        self.ssh_browser_mut().focused = false;
        self.tabs[self.active]
            .focused_pane_mut()
            .commit_paste(quoted);
        self.painter.invalidate_overlay();
        self.window.request_redraw();
    }

    pub(super) fn ssh_copy_path(&mut self, path: String) {
        let preview = if path.chars().count() > 40 {
            let short: String = path.chars().take(40).collect();
            format!("Copied path: {short}…")
        } else {
            format!("Copied path: {path}")
        };
        if self.copy_pending {
            self.queued_copy = Some(path);
            self.show_notice(NoticeKind::Success, preview);
        } else {
            match clipboard::write(path, self.clipboard_handle(), self.proxy.clone()) {
                Ok(()) => {
                    self.copy_pending = true;
                    self.show_notice(NoticeKind::Success, preview);
                }
                Err(error) => {
                    log::warn!("Failed to start the clipboard copy worker: {error}");
                }
            }
        }
    }

    pub(super) fn ssh_browser_drag_resize(&mut self, position: PhysicalPosition<f64>) {
        let Some(drag) = self.ssh_browser_resize_drag else {
            return;
        };
        let size = self.painter.size();
        let chrome_cell = self.painter.chrome_metrics().cell;
        let scale = self.window.scale_factor();
        let left_bar_width = if self.mode == TerminalMode::Modern {
            self.titlebar.sidebar_width
        } else {
            0
        };
        let cell_w = f64::from(chrome_cell.width.get().max(1));
        let delta = drag.start_x - position.x;
        let desired_px = (drag.start_width_px + delta).max(cell_w * 20.0);
        let next_cells = desired_px / cell_w;
        let next_px = ssh::SshBrowser::compute_width(
            size,
            chrome_cell,
            scale,
            true,
            left_bar_width,
            Some(next_cells),
        );
        let prev_px = self.ssh_browser().layout.width();
        if next_px != prev_px {
            self.ssh_browser_mut().width_cells = Some(f64::from(next_px) / cell_w);
            self.resize_pending = true;
            self.apply_resize();
        }
    }

    pub(super) fn ensure_transfer_worker(&mut self) -> bool {
        if self.transfer_worker.is_some() {
            return true;
        }
        match ssh::TransferWorker::spawn(self.proxy.clone()) {
            Ok(worker) => {
                self.transfer_worker = Some(worker);
                true
            }
            Err(error) => {
                log::warn!("Failed to start SFTP transfer worker: {error}");
                self.show_notice(
                    NoticeKind::Error,
                    "Could not start SFTP transfer worker".into(),
                );
                false
            }
        }
    }

    pub(super) fn open_ssh_upload_picker(&mut self) {
        if self.ssh_picker_open {
            return;
        }
        let Some(session) = self.ssh_browser().session.clone() else {
            self.show_notice(NoticeKind::Warning, "No active SSH session".into());
            return;
        };
        if self.ssh_browser().status != BrowserStatus::Ready || self.ssh_browser().path.is_empty() {
            self.show_notice(NoticeKind::Warning, "Remote directory is not ready".into());
            return;
        }
        let pane_id = self
            .ssh_browser()
            .active_pane
            .unwrap_or(self.tabs[self.active].focused);
        let remote_dir = self.ssh_browser().path.clone();
        match ssh::open_upload_picker(pane_id, session.key(), remote_dir, self.proxy.clone()) {
            Ok(()) => {
                self.ssh_picker_open = true;
            }
            Err(error) => {
                self.show_notice(
                    NoticeKind::Error,
                    format!("Could not open file picker: {error}"),
                );
            }
        }
    }

    pub(super) fn handle_ssh_upload_picked(&mut self, picked: SshUploadPicked) {
        self.ssh_picker_open = false;
        let paths = match picked.result {
            Ok(paths) if paths.is_empty() => return,
            Ok(paths) => paths,
            Err(error) => {
                self.show_notice(
                    NoticeKind::Warning,
                    format!("File picker unavailable ({error}); drag & drop files instead"),
                );
                return;
            }
        };
        let Some(tab_index) = self.tab_index_for_pane(picked.pane_id) else {
            return;
        };
        for local_path in paths {
            self.enqueue_ssh_upload_in_tab(
                tab_index,
                local_path,
                Some((&picked.session_key, &picked.remote_dir)),
            );
        }
    }

    pub(super) fn enqueue_ssh_upload(&mut self, local_path: PathBuf) {
        self.enqueue_ssh_upload_in_tab(self.active, local_path, None);
    }

    fn enqueue_ssh_upload_in_tab(
        &mut self,
        tab_index: usize,
        local_path: PathBuf,
        expected: Option<(&str, &str)>,
    ) {
        let Some(tab) = self.tabs.get(tab_index) else {
            return;
        };
        let Some(session) = tab.ssh_browser.session.clone() else {
            self.show_notice(NoticeKind::Warning, "No active SSH session".into());
            return;
        };
        if let Some((expected_key, _)) = expected
            && session.key() != expected_key
        {
            return;
        }
        let remote_dir = match expected {
            Some((_, dir)) if !dir.is_empty() => dir.to_owned(),
            _ => tab.ssh_browser.path.clone(),
        };
        if remote_dir.is_empty() {
            self.show_notice(NoticeKind::Warning, "Remote directory is not ready".into());
            return;
        }
        let pane_id = tab.ssh_browser.active_pane.unwrap_or(tab.focused);
        if !self.ensure_transfer_worker() {
            return;
        }
        let name = local_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("item")
            .to_owned();
        let (id, cancel) = self.tabs[tab_index].ssh_browser.enqueue_transfer(
            pane_id,
            session.key(),
            TransferDirection::Upload,
            name.clone(),
            remote_dir.clone(),
        );
        if let Some(worker) = &self.transfer_worker {
            worker.upload(id, session, local_path, remote_dir, cancel);
        }
        self.show_notice(NoticeKind::Success, format!("Uploading {name}…"));
        if tab_index == self.active {
            self.reflow_ssh_browser();
            self.painter.invalidate_overlay();
            self.window.request_redraw();
        }
    }

    pub(super) fn enqueue_ssh_download(&mut self, remote_path: String, is_dir: bool) {
        let Some(session) = self.ssh_browser().session.clone() else {
            self.show_notice(NoticeKind::Warning, "No active SSH session".into());
            return;
        };
        if !self.ensure_transfer_worker() {
            return;
        }
        let name = remote_path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("item")
            .to_owned();
        let pane_id = self
            .ssh_browser()
            .active_pane
            .unwrap_or(self.tabs[self.active].focused);
        let remote_dir = self.ssh_browser().path.clone();
        let (id, cancel) = self.ssh_browser_mut().enqueue_transfer(
            pane_id,
            session.key(),
            TransferDirection::Download,
            name.clone(),
            remote_dir,
        );
        if let Some(worker) = &self.transfer_worker {
            worker.download(id, session, remote_path, is_dir, cancel);
        }
        self.show_notice(NoticeKind::Success, format!("Downloading {name}…"));
        self.reflow_ssh_browser();
        self.painter.invalidate_overlay();
        self.window.request_redraw();
    }

    pub(super) fn handle_ssh_transfer_update(&mut self, update: TransferUpdate) {
        let Some(tab_index) = self
            .tabs
            .iter()
            .position(|tab| tab.ssh_browser.transfers.iter().any(|t| t.id == update.id))
        else {
            return;
        };
        let Some(item) = self.tabs[tab_index]
            .ssh_browser
            .apply_transfer_update(update)
        else {
            return;
        };
        match &item.state {
            TransferState::Finished(target) => match item.direction {
                TransferDirection::Upload => {
                    self.show_notice(NoticeKind::Success, format!("Uploaded {}", item.name));
                    let browser = &self.tabs[tab_index].ssh_browser;
                    if browser.open
                        && browser.active_pane == Some(item.pane_id)
                        && browser
                            .session
                            .as_ref()
                            .is_some_and(|s| s.key() == item.session_key)
                        && browser.path == item.remote_dir
                    {
                        let path = browser.path.clone();
                        self.request_ssh_list_dir_for_tab(tab_index, Some(path), false);
                    }
                }
                TransferDirection::Download => {
                    self.show_notice(NoticeKind::Success, format!("Saved to {target}"));
                }
            },
            TransferState::Failed(err) => {
                self.show_notice(
                    NoticeKind::Error,
                    format!("Transfer failed ({}): {err}", item.name),
                );
            }
            TransferState::Cancelled => {
                self.show_notice(NoticeKind::Warning, format!("Cancelled {}", item.name));
            }
            TransferState::Queued | TransferState::Running => {}
        }
        if tab_index == self.active {
            self.reflow_ssh_browser();
            self.painter.invalidate_overlay();
            self.window.request_redraw();
        }
    }

    pub(super) fn prompt_ssh_delete(&mut self, path: String, is_dir: bool) {
        let pane = self
            .ssh_browser()
            .active_pane
            .unwrap_or(self.tabs[self.active].focused);
        let kind = if is_dir { "directory" } else { "file" };
        let message = format!("Delete remote {kind} '{path}'?");
        self.confirm = Some(confirm::Dialog::new(
            ConfirmTarget::DeleteRemote { pane, path, is_dir },
            message,
        ));
        self.painter.invalidate_overlay();
        self.window.request_redraw();
    }

    pub(super) fn execute_ssh_delete(&mut self, pane_id: PaneId, path: String, is_dir: bool) {
        let Some(tab_index) = self.tab_index_for_pane(pane_id) else {
            return;
        };
        let Some(session) = self.tabs[tab_index].ssh_browser.session.clone() else {
            return;
        };
        if !self.ensure_sftp_worker() {
            return;
        }
        if let Some(worker) = &self.sftp_worker {
            worker.delete(pane_id, session, path, is_dir);
        }
    }

    pub(super) fn detect_tab_ssh_session(&self, tab_index: usize) -> Option<ssh::SshSession> {
        let tab = self.tabs.get(tab_index)?;
        if let Some(session) = &tab.ssh_browser.session {
            return Some(session.clone());
        }
        let pane = tab.focused_pane();
        ssh::detect_pane_ssh(
            pane.session.foreground_process_group(),
            pane.session.child_id(),
        )
    }

    pub(super) fn launch_ssh_tab(&mut self, spec: ssh::SshLaunchSpec) {
        let label = spec.display_label();
        match self.new_ssh_tab(spec) {
            Ok(()) => {
                self.show_notice(NoticeKind::Success, format!("Connecting to {label}…"));
            }
            Err(error) => {
                log::warn!("Could not open SSH tab: {error}");
                self.show_notice(
                    NoticeKind::Error,
                    format!("Could not open SSH tab: {error}"),
                );
            }
        }
    }

    pub(super) fn new_tab_from_current_ssh_or_picker(&mut self) {
        if let Some(session) = self.detect_tab_ssh_session(self.active) {
            self.launch_ssh_tab(ssh::SshLaunchSpec::from_session(&session));
        } else {
            self.open_ssh_connect_palette();
        }
    }

    pub(super) fn open_ssh_connect_palette(&mut self) {
        let active_session = self.detect_tab_ssh_session(self.active);
        let hosts = ssh::load_ssh_config_hosts();
        let entries = super::palette::build_ssh_connect_entries(active_session.as_ref(), &hosts);
        self.context_menu = None;
        self.dragging_divider = None;
        self.command_palette = Some(super::palette::CommandPalette::for_ssh_connect(entries));
        self.window.set_ime_allowed(self.focused);
        self.overlay_ime_area.invalidate();
        self.sync_active_ime_area();
        self.painter.reset_cursor_motion();
        self.painter.invalidate_overlay();
        self.update_cursor_icon();
        self.window.request_redraw();
    }

    pub(super) fn handle_ssh_op_result(&mut self, update: SshOpResult) {
        match update.result {
            Ok(()) => {
                let notice = match update.kind {
                    SshOpKind::Delete => format!("Deleted {}", update.label),
                    SshOpKind::CreateDir => format!("Created folder {}", update.label),
                    SshOpKind::Rename => format!("Renamed to {}", update.label),
                };
                self.show_notice(NoticeKind::Success, notice);
                if let Some(tab_index) = self.tab_index_for_pane(update.pane_id) {
                    let browser = &self.tabs[tab_index].ssh_browser;
                    if browser.open
                        && browser.active_pane == Some(update.pane_id)
                        && browser
                            .session
                            .as_ref()
                            .is_some_and(|s| s.key() == update.session_key)
                    {
                        let current = (!browser.path.is_empty()).then(|| browser.path.clone());
                        self.request_ssh_list_dir_for_tab(tab_index, current, false);
                    }
                }
            }
            Err(error) => {
                let prefix = match update.kind {
                    SshOpKind::Delete => "Delete failed",
                    SshOpKind::CreateDir => "Create folder failed",
                    SshOpKind::Rename => "Rename failed",
                };
                self.show_notice(NoticeKind::Error, format!("{prefix}: {error}"));
            }
        }
    }
}
