//! JetBrains-style hover tooltip state machine and popup renderer for the editor.

use super::{CELL, GUTTER, Message, PAD, ROW, Tab, U};
use crate::{
    T, color, font_code, font_code_medium, font_ui_medium, h_divider, link_button_style,
    secondary_button_style,
};
use dockyard_editor::{
    Diagnostic, Document, HoverAction, HoverInfo, HoverSection, HoverSeverity, ImageUpdateInfo,
    ImageUpdateStatus, Provider, VersionMatchKind,
};
use iced::widget::{
    Space, button, column, container, mouse_area, operation, row, scrollable, text,
};
use iced::{Alignment, Element, Fill, Length, Padding, Size, Task, mouse};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SHOW_DELAY: Duration = Duration::from_millis(450);
const SWITCH_DELAY: Duration = Duration::from_millis(150);
const HIDE_DELAY: Duration = Duration::from_millis(220);
const IMAGE_CACHE_TTL: Duration = Duration::from_secs(600);
const EDGE_MARGIN: f32 = 8.0;

#[derive(Clone, Copy)]
pub(super) struct HoverContext<'a> {
    pub providers: &'a [Arc<dyn Provider>],
    pub env: &'a dockyard_editor::EnvMap,
    pub store: &'a dockyard_core::Store,
    pub backend: &'a dockyard_core::BackendId,
}

#[derive(Clone)]
struct HoverEntry {
    tab: usize,
    line: usize,
    col: usize,
    info: HoverInfo,
    diagnostics: Vec<(usize, Diagnostic)>,
}

#[derive(Default)]
pub(super) struct HoverState {
    generation: u64,
    pending: Option<HoverEntry>,
    active: Option<HoverEntry>,
    in_popup: bool,
    hiding: bool,
    copied: Option<(String, Instant)>,
    image_cache: HashMap<String, (Instant, ImageUpdateInfo)>,
    image_in_flight: HashSet<String>,
    image_failed: HashSet<String>,
}

impl HoverState {
    pub fn is_open(&self) -> bool {
        self.active.is_some()
    }

    pub fn highlighted_range(&self, tab: usize) -> Option<Range<usize>> {
        self.active
            .as_ref()
            .filter(|a| a.tab == tab)
            .map(|a| a.info.range.clone())
    }

    pub fn dismiss(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.active = None;
        self.in_popup = false;
        self.hiding = false;
    }

    pub fn mark_copied(&mut self, value: String) {
        self.copied = Some((value, Instant::now()));
    }

    pub fn on_move(
        &mut self,
        tab_index: usize,
        tab: &Tab,
        line: usize,
        col: usize,
        ctx: HoverContext<'_>,
    ) -> Task<Message> {
        if self.in_popup {
            return Task::none();
        }
        let Some(byte) = byte_at_line_col(&tab.source, line, col) else {
            return self.on_leave_code();
        };

        // Keep active popup steady while cursor stays inside the same token.
        if let Some(active) = &self.active
            && active.tab == tab_index
            && active.info.range.contains(&byte)
        {
            if self.hiding {
                self.hiding = false;
                self.generation = self.generation.wrapping_add(1);
            }
            self.pending = None;
            return Task::none();
        }

        // Keep pending timer steady while cursor stays inside the pending token.
        if let Some(pending) = &self.pending
            && pending.tab == tab_index
            && pending.info.range.contains(&byte)
        {
            return Task::none();
        }

        let Some(mut entry) = resolve_entry(tab_index, tab, line, col, byte, ctx) else {
            return self.on_leave_code();
        };
        self.hydrate_image_cache(&mut entry.info);

        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.hiding = false;
        let delay = if self.active.is_some() {
            SWITCH_DELAY
        } else {
            SHOW_DELAY
        };
        self.pending = Some(entry);
        Task::perform(
            async move {
                tokio::time::sleep(delay).await;
            },
            move |()| Message::HoverShow(generation),
        )
    }

    pub fn show_immediate(
        &mut self,
        tab_index: usize,
        tab: &Tab,
        line: usize,
        col: usize,
        ctx: HoverContext<'_>,
    ) -> Task<Message> {
        let Some(byte) = byte_at_line_col(&tab.source, line, col) else {
            return Task::none();
        };
        let Some(mut entry) = resolve_entry(tab_index, tab, line, col, byte, ctx) else {
            return Task::none();
        };
        self.hydrate_image_cache(&mut entry.info);
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.hiding = false;
        self.in_popup = false;
        self.active = Some(entry);
        self.maybe_fetch_image(ctx.providers)
    }

    pub fn on_show(&mut self, generation: u64, providers: &[Arc<dyn Provider>]) -> Task<Message> {
        if generation != self.generation {
            return Task::none();
        }
        let Some(pending) = self.pending.take() else {
            return Task::none();
        };
        self.active = Some(pending);
        self.hiding = false;
        self.maybe_fetch_image(providers)
    }

    pub fn on_leave_code(&mut self) -> Task<Message> {
        self.pending = None;
        if self.active.is_none() || self.in_popup || self.hiding {
            return Task::none();
        }
        self.arm_hide()
    }

    pub fn on_enter_popup(&mut self) {
        self.in_popup = true;
        self.hiding = false;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn on_exit_popup(&mut self) -> Task<Message> {
        self.in_popup = false;
        if self.active.is_some() {
            self.arm_hide()
        } else {
            Task::none()
        }
    }

    pub fn on_hide(&mut self, generation: u64) {
        if generation == self.generation && !self.in_popup {
            self.active = None;
            self.hiding = false;
        }
    }

    pub fn on_image_versions(&mut self, cache_key: String, info: ImageUpdateInfo) {
        self.image_in_flight.remove(&cache_key);
        if info.status == ImageUpdateStatus::Unavailable {
            self.image_failed.insert(cache_key.clone());
        } else {
            self.image_failed.remove(&cache_key);
            self.image_cache
                .insert(cache_key.clone(), (Instant::now(), info.clone()));
        }
        if let Some(active) = &mut self.active
            && active
                .info
                .image_query
                .as_ref()
                .is_some_and(|q| q.cache_key() == cache_key)
        {
            active.info.image_update = Some(info);
        }
    }

    pub fn refresh_active(&mut self, tab_index: usize, tab: &Tab, ctx: HoverContext<'_>) {
        let Some(active) = self.active.as_ref() else {
            return;
        };
        if active.tab != tab_index {
            return;
        }
        let prev_image = active.info.image_update.clone();
        let line = active.line;
        let col = active.col;
        let Some(byte) = byte_at_line_col(&tab.source, line, col) else {
            self.dismiss();
            return;
        };
        if let Some(mut next) = resolve_entry(tab_index, tab, line, col, byte, ctx) {
            self.hydrate_image_cache(&mut next.info);
            if next.info.image_update.is_none()
                && let (Some(new_q), Some(prev)) = (&next.info.image_query, prev_image)
                && active
                    .info
                    .image_query
                    .as_ref()
                    .is_some_and(|old_q| old_q.cache_key() == new_q.cache_key())
            {
                next.info.image_update = Some(prev);
            }
            self.active = Some(next);
        } else {
            self.dismiss();
        }
    }

    fn arm_hide(&mut self) -> Task<Message> {
        self.hiding = true;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        Task::perform(
            async move {
                tokio::time::sleep(HIDE_DELAY).await;
            },
            move |()| Message::HoverHide(generation),
        )
    }

    fn hydrate_image_cache(&self, info: &mut HoverInfo) {
        let Some(query) = &info.image_query else {
            return;
        };
        if let Some(cached) = self.cached_image(&query.cache_key()) {
            info.image_update = Some(cached);
        }
    }

    pub fn cached_image(&self, key: &str) -> Option<ImageUpdateInfo> {
        self.image_cache
            .get(key)
            .filter(|(at, _)| at.elapsed() < IMAGE_CACHE_TTL)
            .map(|(_, info)| info.clone())
    }

    pub fn is_failed(&self, key: &str) -> bool {
        self.image_failed.contains(key)
    }

    pub fn is_in_flight(&self, key: &str) -> bool {
        self.image_in_flight.contains(key)
    }

    pub fn invalidate_image(&mut self, key: &str) {
        self.image_cache.remove(key);
        self.image_failed.remove(key);
    }

    pub fn fetch_image(
        &mut self,
        cache_key: String,
        image_ref: String,
        local_context: Option<dockyard_editor::LocalImageContext>,
        providers: &[Arc<dyn Provider>],
    ) -> Task<Message> {
        if let Some(cached) = self.cached_image(&cache_key) {
            return Task::done(Message::ImageVersions(cache_key, Box::new(cached)));
        }
        if !crate::prefs::registry_lookups() {
            return Task::none();
        }
        let Some(lookup) = providers.iter().find_map(|p| p.image_lookup_with_context()) else {
            return Task::none();
        };
        if !self.image_in_flight.insert(cache_key.clone()) {
            return Task::none();
        }
        Task::perform(lookup(image_ref, local_context), move |res| {
            Message::ImageVersions(cache_key, Box::new(res))
        })
    }

    fn maybe_fetch_image(&mut self, providers: &[Arc<dyn Provider>]) -> Task<Message> {
        let Some((cache_key, image_ref, local_context)) = self
            .active
            .as_ref()
            .and_then(|a| a.info.image_query.as_ref())
            .map(|q| (q.cache_key(), q.image_ref.clone(), q.local_context.clone()))
        else {
            return Task::none();
        };
        if let Some(cached) = self.cached_image(&cache_key) {
            if let Some(active) = &mut self.active {
                active.info.image_update = Some(cached);
            }
            return Task::none();
        }
        if !crate::prefs::registry_lookups() {
            return Task::none();
        }
        let Some(lookup) = providers.iter().find_map(|p| p.image_lookup_with_context()) else {
            return Task::none();
        };
        if let Some(active) = &mut self.active {
            active.info.image_update = Some(ImageUpdateInfo::loading(&image_ref, ""));
        }
        if !self.image_in_flight.insert(cache_key.clone()) {
            return Task::none();
        }
        Task::perform(lookup(image_ref, local_context), move |res| {
            Message::ImageVersions(cache_key, Box::new(res))
        })
    }

    pub fn view(
        &self,
        tab_index: usize,
        viewport: Size,
        scroll: operation::AbsoluteOffset,
        read_only: bool,
    ) -> Option<Element<'_, Message>> {
        let active = self.active.as_ref().filter(|a| a.tab == tab_index)?;
        if viewport.width < 120.0 || viewport.height < 80.0 {
            return None;
        }
        let popup_width = (viewport.width - EDGE_MARGIN * 2.0).clamp(104.0, 440.0);
        let max_card_h = (viewport.height - EDGE_MARGIN * 2.0).max(80.0);
        let mut card_col = column![].width(Fill);

        // 1. Overlapping diagnostics banner at top.
        if !active.diagnostics.is_empty() {
            let mut diag_col = column![]
                .spacing(U * 1.25)
                .padding([U * 1.75, U * 2.5])
                .width(Fill);
            for (diag_idx, diag) in &active.diagnostics {
                let msg_row = row![
                    text("▲").size(T.fonts.log_size).color(color(T.status.warn)),
                    text(diag.message.clone())
                        .size(T.fonts.log_size)
                        .color(color(T.text.warn_card_text))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Fill),
                ]
                .spacing(U * 1.5)
                .align_y(Alignment::Start)
                .width(Fill);
                let mut item_col = column![msg_row].spacing(U * 0.75).width(Fill);
                if !read_only && let Some(fix) = &diag.fix {
                    item_col = item_col.push(
                        container(
                            button(
                                text(fix.title.clone())
                                    .size(T.fonts.log_size)
                                    .font(font_ui_medium())
                                    .wrapping(text::Wrapping::WordOrGlyph),
                            )
                            .padding([U * 0.5, U * 1.5])
                            .style(link_button_style(T.text.warn_card_title))
                            .on_press(Message::Apply(*diag_idx)),
                        )
                        .padding(Padding::new(0.0).left(U * 3.0)),
                    );
                }
                item_col = item_col.push(
                    button(text("Explain in Assistant").size(T.fonts.log_size))
                        .style(link_button_style(T.text.warn_card_title))
                        .padding([U * 0.5, U * 1.5])
                        .on_press(Message::Explain(*diag_idx, diag.message.clone())),
                );
                diag_col = diag_col.push(item_col);
            }
            let diag_max_h = (viewport.height * 0.32).clamp(60.0, 140.0);
            card_col = card_col
                .push(
                    container(scrollable(diag_col).width(Fill))
                        .max_height(diag_max_h)
                        .width(Fill)
                        .style(|_| container::Style::default().background(color(T.bg.warn))),
                )
                .push(h_divider());
        }

        // 2. Header row: monospace title + status pill + category badge.
        let mut header = row![
            text(active.info.title.clone())
                .size(T.fonts.ui_size)
                .font(font_code_medium())
                .color(color(T.text.primary))
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Fill),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);
        if let Some((status_label, sev)) = &active.info.status {
            let tint = severity_color(*sev);
            header = header.push(text("●").size(10.0).color(color(tint))).push(
                text(status_label.clone())
                    .size(T.fonts.log_size)
                    .color(color(tint)),
            );
        }
        header = header.push(
            container(
                text(active.info.badge.clone())
                    .size(11.0)
                    .color(color(T.text.secondary)),
            )
            .padding([U * 0.5, U * 1.5])
            .style(|_| container::Style {
                background: Some(color(T.bg.hover).into()),
                border: iced::border::rounded(U),
                ..Default::default()
            }),
        );
        card_col = card_col
            .push(container(header).padding([U * 2.0, U * 2.5]).width(Fill))
            .push(h_divider());

        // 3. Scrollable body.
        let mut body = column![]
            .spacing(U * 2.0)
            .padding([U * 2.0, U * 2.5])
            .width(Fill);
        for section in &active.info.sections {
            match section {
                HoverSection::Notice {
                    severity,
                    text: msg,
                } => {
                    let (bg, fg) = match severity {
                        HoverSeverity::Warn => (T.bg.warn, T.text.warn_card_text),
                        HoverSeverity::Error => (T.bg.error, T.text.error),
                        HoverSeverity::Ok => (T.bg.ok, T.text.primary),
                        HoverSeverity::Info => (T.bg.selection, T.text.primary),
                    };
                    body = body.push(
                        container(
                            text(msg.clone())
                                .size(T.fonts.log_size)
                                .color(color(fg))
                                .wrapping(text::Wrapping::WordOrGlyph),
                        )
                        .padding([U * 1.25, U * 2.0])
                        .width(Fill)
                        .style(move |_| container::Style {
                            background: Some(color(bg).into()),
                            border: iced::border::rounded(U),
                            ..Default::default()
                        }),
                    );
                }
                HoverSection::Fields { title, items } => {
                    let mut group = column![].spacing(U);
                    if let Some(heading) = title {
                        group = group.push(
                            text(heading.to_uppercase())
                                .size(10.5)
                                .font(font_ui_medium())
                                .color(color(T.text.muted)),
                        );
                    }
                    for field in items {
                        let val_color = field.tone.map(severity_color).unwrap_or(T.text.primary);
                        let mut val_text = text(field.value.clone())
                            .size(T.fonts.log_size)
                            .color(color(val_color))
                            .wrapping(text::Wrapping::WordOrGlyph);
                        if field.monospace {
                            val_text = val_text.font(font_code());
                        }
                        group = group.push(
                            row![
                                text(field.label.clone())
                                    .size(T.fonts.log_size)
                                    .color(color(T.text.muted))
                                    .width(Length::Fixed(104.0)),
                                val_text.width(Fill),
                            ]
                            .spacing(U * 2.0)
                            .align_y(Alignment::Start),
                        );
                    }
                    body = body.push(group);
                }
                HoverSection::List { title, items } => {
                    let mut group = column![
                        text(title.to_uppercase())
                            .size(10.5)
                            .font(font_ui_medium())
                            .color(color(T.text.muted)),
                    ]
                    .spacing(U);
                    for item in items {
                        let mut line_row = row![].spacing(U * 1.25).align_y(Alignment::Center);
                        if let Some(tone) = item.tone {
                            line_row = line_row
                                .push(text("●").size(9.0).color(color(severity_color(tone))));
                        }
                        let mut label_text = text(item.label.clone())
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.primary))
                            .wrapping(text::Wrapping::WordOrGlyph);
                        if item.detail.is_none() {
                            label_text = label_text.width(Fill);
                        }
                        line_row = line_row.push(label_text);
                        if let Some(detail) = &item.detail {
                            line_row = line_row.push(
                                text(detail.clone())
                                    .size(T.fonts.log_size)
                                    .color(color(T.text.secondary))
                                    .wrapping(text::Wrapping::WordOrGlyph)
                                    .width(Fill),
                            );
                        }
                        if let Some(jump) = item.jump_line {
                            line_row = line_row.push(
                                button(
                                    text(format!("Line {} ↗", jump + 1))
                                        .size(11.0)
                                        .color(color(T.text.link_on_panel)),
                                )
                                .padding([U * 0.25, U])
                                .style(link_button_style(T.text.link_on_panel))
                                .on_press(Message::JumpLine(jump)),
                            );
                        }
                        group = group.push(line_row);
                    }
                    body = body.push(group);
                }
                HoverSection::Description(desc) => {
                    body = body.push(
                        text(desc.clone())
                            .size(T.fonts.log_size)
                            .color(color(T.text.secondary))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    );
                }
            }
        }

        // Registry version lookup section (if image_update is present).
        if let Some(update) = &active.info.image_update {
            let (badge_text, badge_color) = match update.status {
                ImageUpdateStatus::Loading => ("Checking…", T.text.secondary),
                ImageUpdateStatus::UpToDate => ("Up to date", T.status.ok),
                ImageUpdateStatus::UpdateAvailable => {
                    if update.remote_tag.is_some() {
                        ("Update available", T.status.warn)
                    } else if update.closest_version.is_some() {
                        ("Closest version", T.text.link_on_panel)
                    } else {
                        ("Update available", T.status.warn)
                    }
                }
                ImageUpdateStatus::MutableTag => ("Mutable tag", T.status.warn),
                ImageUpdateStatus::Unavailable => ("Unavailable", T.text.muted),
            };
            let mut reg_col = column![
                row![
                    text("REGISTRY VERSIONS")
                        .size(10.5)
                        .font(font_ui_medium())
                        .color(color(T.text.muted)),
                    Space::new().width(Fill),
                    text(badge_text)
                        .size(11.0)
                        .font(font_ui_medium())
                        .color(color(badge_color)),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(U * 1.25);

            if let Some(closest) = &update.closest_version {
                let (kind_label, kind_bg, kind_fg) = match closest.kind {
                    VersionMatchKind::ExactDigest => ("Exact match", T.bg.ok, T.status.ok),
                    VersionMatchKind::ImageLabel => {
                        ("Version label", T.bg.selection, T.text.primary)
                    }
                    VersionMatchKind::BuildDate => {
                        ("Closest by date", T.bg.warn, T.text.warn_card_title)
                    }
                };
                let mut closest_box = column![].spacing(U * 0.75);
                if update.remote_tag.is_some() {
                    closest_box = closest_box.push(
                        text("RUNNING CONTAINER")
                            .size(10.0)
                            .font(font_ui_medium())
                            .color(color(T.text.muted)),
                    );
                }
                closest_box = closest_box
                    .push(
                        row![
                            container(text(kind_label).size(10.5).color(color(kind_fg)))
                                .padding([U * 0.35, U * 1.25])
                                .style(move |_| container::Style {
                                    background: Some(color(kind_bg).into()),
                                    border: iced::border::rounded(U),
                                    ..Default::default()
                                }),
                            text(closest.tag.clone())
                                .size(T.fonts.ui_size)
                                .font(font_code_medium())
                                .color(color(T.text.primary)),
                        ]
                        .spacing(U * 1.25)
                        .align_y(Alignment::Center),
                    )
                    .push(
                        text(closest.reason.clone())
                            .size(11.0)
                            .color(color(T.text.secondary))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    );

                let mut context_parts = Vec::new();
                if let Some(prev) = &closest.previous {
                    context_parts.push(format!("Prev: {prev}"));
                }
                if let Some(next) = &closest.next {
                    context_parts.push(format!("Next: {next}"));
                }
                if let Some(rev) = &closest.revision {
                    let short: String = rev.chars().take(7).collect();
                    context_parts.push(format!("Commit: {short}"));
                }
                if !context_parts.is_empty() {
                    closest_box = closest_box.push(
                        text(context_parts.join(" · "))
                            .size(11.0)
                            .font(font_code())
                            .color(color(T.text.muted))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    );
                }
                reg_col = reg_col.push(
                    container(closest_box)
                        .padding([U * 1.25, U * 1.75])
                        .width(Fill)
                        .style(|_| container::Style {
                            background: Some(color(T.bg.editor).into()),
                            border: iced::Border {
                                color: color(T.border.divider),
                                width: 1.0,
                                radius: U.into(),
                            },
                            ..Default::default()
                        }),
                );
            }

            if let Some(rt) = &update.remote_tag {
                let age = rt
                    .remote_updated
                    .as_deref()
                    .and_then(|s| format_short_age(s, jiff::Timestamp::now()));
                let remote_line = match rt.update_available {
                    Some(true) => {
                        let mut s = match &rt.remote_version {
                            Some(rv) => format!("Remote :{} → {rv}", rt.tag),
                            None => format!("Remote :{} has a newer image", rt.tag),
                        };
                        if let Some(a) = &age {
                            s.push_str(&format!(" · updated {a}"));
                        }
                        Some((s, T.status.warn))
                    }
                    Some(false) => {
                        let mut s = match &rt.remote_version {
                            Some(rv) => format!("Matches remote :{} ({rv})", rt.tag),
                            None => format!("Matches remote :{}", rt.tag),
                        };
                        if let Some(a) = &age {
                            s.push_str(&format!(" · updated {a}"));
                        }
                        Some((s, T.status.ok))
                    }
                    None => rt.remote_version.as_ref().map(|rv| {
                        let mut s = format!("Remote :{} → {rv}", rt.tag);
                        if let Some(a) = &age {
                            s.push_str(&format!(" · updated {a}"));
                        }
                        (s, T.text.secondary)
                    }),
                };
                if let Some((line, tint)) = remote_line {
                    reg_col = reg_col.push(
                        text(line)
                            .size(11.0)
                            .font(font_code())
                            .color(color(tint))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    );
                }
            }

            if !read_only
                && let Some(query) = &active.info.image_query
                && query.can_apply()
            {
                let make_apply_msg = |tag: &str| {
                    if query.editable {
                        Message::HoverReplace(
                            query.value_range.clone(),
                            query.replacement_for_tag(tag),
                        )
                    } else if let Some(env_target) = &query.env_target {
                        Message::UpdateEnvVar {
                            file: env_target.file.clone(),
                            line: env_target.line,
                            var_name: env_target.var_name.clone(),
                            value: query.env_value_for_tag(tag),
                        }
                    } else {
                        Message::HoverNoop
                    }
                };
                if let Some(rec) = &update.recommended {
                    let action_label = if let Some(env_target) = &query.env_target {
                        format!("Update {} to {rec}", env_target.var_name)
                    } else if update.remote_tag.is_some() {
                        format!("Pin to {rec}")
                    } else if update.closest_version.is_some() {
                        format!("Switch to {rec}")
                    } else {
                        format!("Update to {rec}")
                    };
                    reg_col = reg_col.push(
                        button(
                            text(action_label)
                                .size(T.fonts.log_size)
                                .font(font_ui_medium()),
                        )
                        .padding([U * 0.9, U * 2.0])
                        .style(secondary_button_style)
                        .on_press(make_apply_msg(rec)),
                    );
                }
                let other_tags: Vec<&String> = update
                    .newer_versions
                    .iter()
                    .filter(|t| update.recommended.as_ref() != Some(*t))
                    .collect();
                if !other_tags.is_empty() {
                    let mut chips = row![].spacing(U).align_y(Alignment::Center);
                    for tag in other_tags.into_iter().take(4) {
                        chips = chips.push(
                            button(
                                text(tag.clone())
                                    .size(11.0)
                                    .font(font_code())
                                    .color(color(T.text.link_on_panel)),
                            )
                            .padding([U * 0.5, U * 1.25])
                            .style(secondary_button_style)
                            .on_press(make_apply_msg(tag)),
                        );
                    }
                    reg_col = reg_col.push(chips);
                }
            } else if !update.newer_versions.is_empty() {
                reg_col = reg_col.push(
                    text(format!("Available: {}", update.newer_versions.join(", ")))
                        .size(T.fonts.log_size)
                        .font(font_code())
                        .color(color(T.text.primary))
                        .wrapping(text::Wrapping::WordOrGlyph),
                );
            }

            if let Some(query) = &active.info.image_query {
                let browse_label = if !update.all_tags.is_empty() {
                    format!("Browse all {} tags ↗", update.all_tags.len())
                } else {
                    "Browse tags…".to_owned()
                };
                reg_col = reg_col.push(
                    button(
                        text(browse_label)
                            .size(T.fonts.log_size)
                            .font(font_ui_medium()),
                    )
                    .padding([U * 0.75, U * 1.75])
                    .style(link_button_style(T.text.link_on_panel))
                    .on_press(Message::OpenImageTags(Box::new(query.clone()))),
                );
            }

            if let Some(note) = &update.note {
                reg_col = reg_col.push(
                    text(note.clone())
                        .size(11.0)
                        .color(color(T.text.muted))
                        .wrapping(text::Wrapping::WordOrGlyph),
                );
            }
            body = body.push(reg_col);
        }

        if active.info.image_update.is_none()
            && active.info.image_query.is_some()
            && !crate::prefs::registry_lookups()
        {
            body = body.push(
                column![
                    text("REGISTRY VERSIONS")
                        .size(10.5)
                        .font(font_ui_medium())
                        .color(color(T.text.muted)),
                    text("Registry lookups are disabled in Settings")
                        .size(T.fonts.log_size)
                        .color(color(T.text.muted)),
                ]
                .spacing(U * 0.5),
            );
        }

        let chrome_h = if active.diagnostics.is_empty() {
            100.0
        } else {
            190.0
        };
        let body_max_h = (max_card_h - chrome_h).clamp(80.0, 280.0);
        card_col = card_col.push(container(scrollable(body).width(Fill)).max_height(body_max_h));

        // 4. Footer bar with actions + Esc hint.
        let recent_copy = self
            .copied
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(2))
            .map(|(v, _)| v.as_str());
        let mut footer = row![].spacing(U * 2.0).align_y(Alignment::Center);
        for action in &active.info.actions {
            match action {
                HoverAction::Inspect { label, target } => {
                    footer = footer.push(
                        button(text(label.clone()).size(T.fonts.log_size))
                            .padding([U * 0.5, U * 1.25])
                            .style(link_button_style(T.text.link))
                            .on_press(Message::Inspect(target.clone())),
                    );
                }
                HoverAction::JumpLine { label, line } => {
                    footer = footer.push(
                        button(text(label.clone()).size(T.fonts.log_size))
                            .padding([U * 0.5, U * 1.25])
                            .style(link_button_style(T.text.link))
                            .on_press(Message::JumpLine(*line)),
                    );
                }
                HoverAction::Replace {
                    label,
                    range,
                    replacement,
                } if !read_only => {
                    footer = footer.push(
                        button(text(label.clone()).size(T.fonts.log_size))
                            .padding([U * 0.5, U * 1.25])
                            .style(link_button_style(T.text.link))
                            .on_press(Message::HoverReplace(range.clone(), replacement.clone())),
                    );
                }
                HoverAction::Replace { .. } => {}
                HoverAction::OpenFile { label, path, line } => {
                    footer = footer.push(
                        button(text(label.clone()).size(T.fonts.log_size))
                            .padding([U * 0.5, U * 1.25])
                            .style(link_button_style(T.text.link))
                            .on_press(Message::OpenFile(path.clone(), *line)),
                    );
                }
                HoverAction::Copy { label, value } => {
                    if recent_copy == Some(value.as_str()) {
                        footer = footer.push(
                            text("✓ Copied")
                                .size(T.fonts.log_size)
                                .color(color(T.status.ok)),
                        );
                    } else {
                        footer = footer.push(
                            button(text(label.clone()).size(T.fonts.log_size))
                                .padding([U * 0.5, U * 1.25])
                                .style(link_button_style(T.text.link))
                                .on_press(Message::HoverCopy(value.clone())),
                        );
                    }
                }
            }
        }
        footer = footer
            .push(Space::new().width(Fill))
            .push(text("Esc").size(11.0).color(color(T.text.muted)));
        card_col = card_col.push(h_divider()).push(
            container(footer)
                .padding([U * 1.25, U * 2.5])
                .width(Fill)
                .style(|_| container::Style::default().background(color(T.bg.editor))),
        );

        let card = mouse_area(
            container(container(card_col).width(Fill).clip(true))
                .width(popup_width)
                .max_height(max_card_h)
                .style(|_| container::Style {
                    background: Some(color(T.bg.panel).into()),
                    border: iced::Border {
                        color: color(T.border.button),
                        width: 1.0,
                        radius: (U * 1.5).into(),
                    },
                    shadow: iced::Shadow {
                        color: iced::Color::from_rgba(0., 0., 0., 0.45),
                        offset: iced::Vector::new(0., 6.),
                        blur_radius: 18.,
                    },
                    ..Default::default()
                }),
        )
        .on_enter(Message::HoverEnterPopup)
        .on_exit(Message::HoverExitPopup)
        .on_press(Message::HoverNoop)
        .interaction(mouse::Interaction::Idle);

        let est_h = estimated_height(active);
        let (x, y) = position_popup(
            active.line,
            active.col,
            viewport,
            scroll,
            popup_width,
            est_h,
        );

        Some(
            container(card)
                .padding(Padding {
                    top: y,
                    right: 0.0,
                    bottom: 0.0,
                    left: x,
                })
                .width(Fill)
                .height(Fill)
                .into(),
        )
    }
}

fn severity_color(sev: HoverSeverity) -> crate::theme::Rgba {
    match sev {
        HoverSeverity::Ok => T.status.ok,
        HoverSeverity::Warn => T.status.warn,
        HoverSeverity::Error => T.text.error,
        HoverSeverity::Info => T.text.link_on_panel,
    }
}

fn byte_at_line_col(source: &str, line: usize, col: usize) -> Option<usize> {
    let mut start = 0;
    for _ in 0..line {
        let rel = source[start..].find('\n')?;
        start += rel + 1;
    }
    let line_end = source[start..]
        .find('\n')
        .map_or(source.len(), |rel| start + rel);
    let line_str = &source[start..line_end];
    let (byte_offset, _) = line_str.char_indices().nth(col)?;
    Some(start + byte_offset)
}

fn resolve_entry(
    tab_index: usize,
    tab: &Tab,
    line: usize,
    col: usize,
    byte: usize,
    ctx: HoverContext<'_>,
) -> Option<HoverEntry> {
    let doc = Document {
        source: &tab.source,
        mappings: &tab.mappings,
        env: ctx.env,
        store: ctx.store,
        backend: ctx.backend,
    };
    let info = tab
        .syntax
        .yaml_at(&tab.source, byte)
        .and_then(|loc| ctx.providers.iter().find_map(|p| p.hover(&doc, &loc)));

    let diagnostics: Vec<(usize, Diagnostic)> = tab
        .decorations
        .diagnostics
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            let at_byte = d.range.start <= byte && byte < d.range.end;
            let overlaps_info = info
                .as_ref()
                .is_some_and(|i| d.range.start < i.range.end && i.range.start < d.range.end);
            at_byte || overlaps_info
        })
        .map(|(i, d)| (i, d.clone()))
        .collect();

    let info = match info {
        Some(info) => info,
        None if !diagnostics.is_empty() => HoverInfo {
            range: diagnostics[0].1.range.clone(),
            title: "Diagnostic".into(),
            badge: "Warning".into(),
            status: None,
            sections: Vec::new(),
            actions: Vec::new(),
            image_query: None,
            image_update: None,
        },
        None => return None,
    };

    Some(HoverEntry {
        tab: tab_index,
        line,
        col,
        info,
        diagnostics,
    })
}

fn estimated_height(entry: &HoverEntry) -> f32 {
    let mut h = 76.0; // header + footer + dividers
    if !entry.diagnostics.is_empty() {
        let diag_h: f32 = entry
            .diagnostics
            .iter()
            .map(|(_, d)| {
                let lines = (d.message.chars().count() as f32 / 52.0).ceil().max(1.0);
                let fix_h = if d.fix.is_some() { 26.0 } else { 0.0 };
                14.0 + lines * 17.0 + fix_h
            })
            .sum();
        h += diag_h.min(140.0);
    }
    for s in &entry.info.sections {
        h += match s {
            HoverSection::Notice { .. } => 38.0,
            HoverSection::Description(_) => 44.0,
            HoverSection::Fields { items, title } => {
                (if title.is_some() { 18.0 } else { 0.0 }) + items.len() as f32 * 22.0
            }
            HoverSection::List { items, .. } => 20.0 + items.len() as f32 * 22.0,
        };
    }
    if let Some(update) = &entry.info.image_update {
        h += if update.closest_version.is_some() {
            136.0
        } else {
            68.0
        };
        if update.remote_tag.is_some() {
            h += 24.0;
        }
    } else if entry.info.image_query.is_some() {
        h += 68.0;
    }
    h.min(440.0)
}

fn format_short_age(ts: &str, now: jiff::Timestamp) -> Option<String> {
    let at: jiff::Timestamp = ts.parse().ok()?;
    let secs = now.duration_since(at).as_secs().max(0);
    if secs < 3600 {
        Some(format!("{}m ago", (secs / 60).max(1)))
    } else if secs < 86_400 {
        Some(format!("{}h ago", secs / 3600))
    } else if secs < 30 * 86_400 {
        Some(format!("{}d ago", secs / 86_400))
    } else {
        Some(format!("{}mo ago", secs / (30 * 86_400)))
    }
}

fn position_popup(
    line: usize,
    col: usize,
    viewport: Size,
    scroll: operation::AbsoluteOffset,
    width: f32,
    est_height: f32,
) -> (f32, f32) {
    let token_x = GUTTER + col as f32 * CELL - scroll.x;
    let token_top = PAD + line as f32 * ROW - scroll.y;
    let token_bottom = token_top + ROW;

    let max_x = (viewport.width - width - EDGE_MARGIN).max(EDGE_MARGIN);
    let x = token_x.clamp(EDGE_MARGIN, max_x);

    let below_y = token_bottom + 4.0;
    let above_y = token_top - est_height - 4.0;
    let max_y = (viewport.height - est_height - EDGE_MARGIN).max(EDGE_MARGIN);
    let y = if below_y + est_height <= viewport.height - EDGE_MARGIN {
        below_y
    } else if above_y >= EDGE_MARGIN {
        above_y
    } else {
        below_y.clamp(EDGE_MARGIN, max_y)
    };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, BackendId, FakeBackend, Store};

    #[test]
    fn delay_cancellation_sticky_popup_and_same_token_stability() {
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for r in &fake.data().resources {
            store.apply(BackendEvent::Upsert(r.clone()));
        }
        let source = dockyard_editor::EXAMPLES[0].2;
        let mut tab = Tab::new((
            "docker-compose.yml",
            dockyard_editor::Language::Yaml,
            source,
        ));
        let providers: Vec<Arc<dyn Provider>> = vec![Arc::new(dockyard_compose::DemoServices)];
        let env = dockyard_editor::EnvMap::default();
        let doc = Document {
            source: &tab.source,
            mappings: &tab.mappings,
            env: &env,
            store: &store,
            backend: &backend,
        };
        tab.decorations =
            dockyard_editor::Decorations::collect(&doc, providers.iter().map(Arc::as_ref));

        let ctx = HoverContext {
            providers: &providers,
            env: &env,
            store: &store,
            backend: &backend,
        };
        let mut hover = HoverState::default();
        let line = source
            .lines()
            .position(|l| l.contains("image: redis:7.4"))
            .unwrap();
        let col = source.lines().nth(line).unwrap().find("redis:7.4").unwrap();

        // Moving onto token starts pending hover with SHOW_DELAY; stale gen is ignored.
        let _ = hover.on_move(0, &tab, line, col, ctx);
        let first_gen = hover.generation;
        assert!(!hover.is_open());

        // Moving away before SHOW_DELAY cancels pending show.
        let _ = hover.on_leave_code();
        let _ = hover.on_show(first_gen, &providers);
        assert!(!hover.is_open());

        // Moving back and firing matching generation opens popup.
        let _ = hover.on_move(0, &tab, line, col, ctx);
        let second_gen = hover.generation;
        let _ = hover.on_show(second_gen, &providers);
        assert!(hover.is_open());

        // Moving within same token keeps popup open without bumping generation.
        let _ = hover.on_move(0, &tab, line, col + 2, ctx);
        assert_eq!(hover.generation, second_gen);

        // Leaving code starts hide timer, but entering popup cancels hide.
        let _ = hover.on_leave_code();
        let hide_gen = hover.generation;
        hover.on_enter_popup();
        hover.on_hide(hide_gen);
        assert!(hover.is_open());

        // Exiting popup and letting new hide timer fire closes it.
        let _ = hover.on_exit_popup();
        let final_hide = hover.generation;
        hover.on_hide(final_hide);
        assert!(!hover.is_open());
    }

    #[test]
    fn viewport_positioning_prefers_below_flips_above_and_clamps() {
        let viewport = Size::new(800.0, 500.0);
        let scroll = operation::AbsoluteOffset::default();

        // Near top -> anchored below
        let (x, y) = position_popup(2, 10, viewport, scroll, 380.0, 200.0);
        assert!(x >= EDGE_MARGIN);
        assert!(y > PAD + 2.0 * ROW);

        // Near bottom -> flips above
        let (_, y_bottom) = position_popup(22, 10, viewport, scroll, 380.0, 200.0);
        assert!(y_bottom < PAD + 22.0 * ROW);

        // Far right -> clamped within viewport
        let (x_right, _) = position_popup(2, 120, viewport, scroll, 380.0, 200.0);
        assert!(x_right <= viewport.width - 380.0 - EDGE_MARGIN + 0.01);
    }

    #[test]
    fn byte_at_line_col_handles_multibyte_utf8() {
        let src = "a: café\nb: 1\n";
        let b = byte_at_line_col(src, 0, 6).unwrap(); // 'é'
        assert_eq!(&src[b..b + 2], "é");
        assert_eq!(byte_at_line_col(src, 0, 7), None);
        assert_eq!(byte_at_line_col(src, 5, 0), None);
        let _ = BackendId("test".into());
    }

    #[test]
    fn hover_view_handles_long_digest_diagnostic_on_small_and_normal_viewports() {
        let long_digest = "ghcr.io/toeverything/affine@sha256:b649f5ce2384ffdf13c23bccf81d759e15973d59d0b0058af65d895a84373099";
        let entry = HoverEntry {
            tab: 0,
            line: 3,
            col: 12,
            info: HoverInfo {
                range: 0..20,
                title: long_digest.into(),
                badge: "Image".into(),
                status: Some(("Running".into(), HoverSeverity::Warn)),
                sections: vec![HoverSection::List {
                    title: "References".into(),
                    items: vec![dockyard_editor::HoverListItem {
                        label: long_digest.into(),
                        detail: Some("deployed image".into()),
                        tone: Some(HoverSeverity::Warn),
                        jump_line: Some(3),
                    }],
                }],
                actions: Vec::new(),
                image_query: None,
                image_update: None,
            },
            diagnostics: vec![(
                0,
                Diagnostic {
                    range: 0..20,
                    message: format!(
                        "affine drift · image ghcr.io/toeverything/affine:0.25.7 is not applied; the deployed container uses {long_digest}. Recreate affine to apply it."
                    ),
                    fix: Some(dockyard_editor::QuickFix {
                        title: format!("Use deployed value {long_digest}"),
                        replacement: long_digest.into(),
                    }),
                },
            )],
        };
        assert!(estimated_height(&entry) > 150.0);

        let state = HoverState {
            active: Some(entry),
            ..Default::default()
        };
        assert!(
            state
                .view(0, Size::new(100.0, 100.0), Default::default(), false)
                .is_none()
        );
        assert!(
            state
                .view(0, Size::new(130.0, 180.0), Default::default(), false)
                .is_some()
        );
        assert!(
            state
                .view(0, Size::new(800.0, 600.0), Default::default(), false)
                .is_some()
        );
    }

    /// Counts registry requests made through the image lookup hook.
    struct RegistryCounter(Arc<std::sync::atomic::AtomicUsize>);

    impl dockyard_editor::Provider for RegistryCounter {
        fn provide(&self, _: &dockyard_editor::Document<'_>, _: &mut dockyard_editor::Decorations) {
        }

        fn image_lookup_with_context(&self) -> Option<dockyard_editor::ImageContextLookupFn> {
            let calls = self.0.clone();
            Some(Arc::new(move |image_ref: String, _| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let info = dockyard_editor::ImageUpdateInfo::loading(&image_ref, "");
                let future: dockyard_editor::ImageLookupFuture = Box::pin(async move { info });
                future
            }))
        }
    }

    #[test]
    fn registry_lookups_off_never_reach_the_registry() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let providers: Vec<Arc<dyn dockyard_editor::Provider>> =
            vec![Arc::new(RegistryCounter(calls.clone()))];
        let mut settings = dockyard_core::Settings::default();
        settings.editor.registry_lookups = false;
        crate::prefs::apply(&settings);
        let mut hover = HoverState::default();
        let _ = hover.fetch_image("nginx".into(), "nginx:1.27".into(), None, &providers);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        crate::prefs::apply(&dockyard_core::Settings::default());
        let _ = hover.fetch_image("nginx".into(), "nginx:1.27".into(), None, &providers);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
