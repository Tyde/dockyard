//! Modal overview panel for browsing, filtering, copying, and applying container image tags.

use super::{Message, U};
use crate::{
    T, color, filter_style, font_code, font_code_medium, font_ui_medium, font_ui_semibold,
    ghost_button_style, h_divider, link_button_style, primary_button_style, secondary_button_style,
};
use dockyard_core::{BackendId, ResourceKind, Store};
use dockyard_editor::{
    ImageQuery, ImageTagEntry, ImageUpdateInfo, ImageUpdateStatus, TagCategory, VersionMatchKind,
};
use iced::widget::{
    Space, button, column, container, mouse_area, row, scrollable, text, text_input,
};
use iced::{Alignment, Element, Fill, Size, mouse};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

pub(super) const FILTER_ID: &str = "image-tags-filter";
const COPY_FLASH: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CategoryFilter {
    All,
    Newer,
    Stable,
    Channels,
    Prerelease,
    Local,
}

pub(super) struct TagsPanel {
    pub tab: usize,
    pub query: ImageQuery,
    pub original_scalar: String,
    pub info: ImageUpdateInfo,
    pub local_tags: HashSet<String>,
    pub filter: String,
    pub category: CategoryFilter,
    pub variant: Option<String>,
    copied: Option<(String, Instant)>,
}

impl TagsPanel {
    pub fn new(
        tab: usize,
        query: ImageQuery,
        original_scalar: String,
        info: ImageUpdateInfo,
        local_tags: HashSet<String>,
    ) -> Self {
        Self {
            tab,
            query,
            original_scalar,
            info,
            local_tags,
            filter: String::new(),
            category: CategoryFilter::All,
            variant: None,
            copied: None,
        }
    }

    pub fn set_info(&mut self, info: ImageUpdateInfo) {
        self.info = info;
        if let Some(selected) = &self.variant {
            let still_exists = self.available_variants().contains(selected);
            if !still_exists {
                self.variant = None;
            }
        }
    }

    pub fn mark_copied(&mut self, value: String) {
        self.copied = Some((value, Instant::now()));
    }

    /// Merge registry tags with any local-only tags present in the Store.
    pub fn all_entries(&self) -> Vec<(ImageTagEntry, bool)> {
        let mut out = Vec::with_capacity(self.info.all_tags.len() + self.local_tags.len());
        let mut seen = HashSet::new();
        for entry in &self.info.all_tags {
            seen.insert(entry.tag.clone());
            let is_local = self.local_tags.contains(&entry.tag);
            out.push((entry.clone(), is_local));
        }
        let mut extra: Vec<&String> = self
            .local_tags
            .iter()
            .filter(|t| !seen.contains(*t))
            .collect();
        extra.sort();
        for tag in extra {
            let category = if *tag == self.info.current_tag {
                TagCategory::Current
            } else if looks_like_semver_tag(tag) {
                TagCategory::Stable
            } else {
                TagCategory::Channel
            };
            let major = major_of_tag(tag);
            out.push((
                ImageTagEntry {
                    tag: tag.clone(),
                    category,
                    variant: variant_of_tag(tag),
                    major,
                    updated: None,
                    size_bytes: None,
                },
                true,
            ));
        }
        out
    }

    pub fn available_variants(&self) -> Vec<String> {
        let mut has_default = false;
        let mut named: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for (entry, _) in self.all_entries() {
            if entry.category == TagCategory::Channel {
                continue;
            }
            match &entry.variant {
                None => has_default = true,
                Some(v) => {
                    if seen.insert(v.clone()) {
                        named.push(v.clone());
                    }
                }
            }
        }
        named.sort();
        let mut out = Vec::new();
        if has_default {
            out.push(String::new());
        }
        out.extend(named);
        out
    }

    pub fn filtered_entries(&self) -> Vec<(ImageTagEntry, bool)> {
        let needle = self.filter.trim().to_ascii_lowercase();
        self.all_entries()
            .into_iter()
            .filter(|(entry, is_local)| {
                let matches_cat = match self.category {
                    CategoryFilter::All => true,
                    CategoryFilter::Newer => {
                        matches!(
                            entry.category,
                            TagCategory::Recommended | TagCategory::Newer
                        )
                    }
                    CategoryFilter::Stable => matches!(
                        entry.category,
                        TagCategory::Current
                            | TagCategory::Recommended
                            | TagCategory::Newer
                            | TagCategory::Stable
                    ),
                    CategoryFilter::Channels => entry.category == TagCategory::Channel,
                    CategoryFilter::Prerelease => entry.category == TagCategory::Prerelease,
                    CategoryFilter::Local => *is_local,
                };
                if !matches_cat {
                    return false;
                }
                if let Some(wanted_variant) = &self.variant {
                    let entry_var = entry.variant.as_deref().unwrap_or("");
                    if entry_var != wanted_variant {
                        return false;
                    }
                }
                if !needle.is_empty() {
                    let tag_match = entry.tag.to_ascii_lowercase().contains(&needle);
                    let var_match = entry
                        .variant
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(&needle));
                    if !tag_match && !var_match {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    pub fn view(&self, viewport: Size, read_only: bool) -> Element<'_, Message> {
        let card_w = (viewport.width - 32.0).clamp(320.0, 620.0);
        let card_h = (viewport.height - 32.0).clamp(240.0, 520.0);
        let list_max_h = (card_h - 196.0).max(110.0);

        let all = self.all_entries();
        let total_count = all.len();
        let newer_count = all
            .iter()
            .filter(|(e, _)| matches!(e.category, TagCategory::Recommended | TagCategory::Newer))
            .count();
        let stable_count = all
            .iter()
            .filter(|(e, _)| {
                matches!(
                    e.category,
                    TagCategory::Current
                        | TagCategory::Recommended
                        | TagCategory::Newer
                        | TagCategory::Stable
                )
            })
            .count();
        let channel_count = all
            .iter()
            .filter(|(e, _)| e.category == TagCategory::Channel)
            .count();
        let pre_count = all
            .iter()
            .filter(|(e, _)| e.category == TagCategory::Prerelease)
            .count();
        let local_count = all.iter().filter(|(_, l)| *l).count();

        let filtered = self.filtered_entries();

        // 1. Header.
        let (status_label, status_color) = match self.info.status {
            ImageUpdateStatus::Loading => ("Checking…", T.text.secondary),
            ImageUpdateStatus::UpToDate => ("Up to date", T.status.ok),
            ImageUpdateStatus::UpdateAvailable => {
                if self.info.remote_tag.is_some() {
                    ("Update available", T.status.warn)
                } else if self.info.closest_version.is_some() {
                    ("Closest version", T.text.link_on_panel)
                } else {
                    ("Update available", T.status.warn)
                }
            }
            ImageUpdateStatus::MutableTag => ("Mutable tag", T.status.warn),
            ImageUpdateStatus::Unavailable => ("Unavailable", T.text.muted),
        };
        let mut header = row![
            text(self.info.repository.clone())
                .size(T.fonts.ui_size + 1.0)
                .font(font_code_medium())
                .color(color(T.text.primary))
                .wrapping(text::Wrapping::WordOrGlyph),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);

        if !self.info.registry.is_empty() {
            header = header.push(pill_badge(
                &self.info.registry,
                T.bg.hover,
                T.text.secondary,
            ));
        }
        header = header
            .push(text("●").size(10.0).color(color(status_color)))
            .push(
                text(status_label)
                    .size(T.fonts.log_size)
                    .color(color(status_color)),
            )
            .push(Space::new().width(Fill))
            .push(
                button(text("Refresh").size(T.fonts.log_size))
                    .padding([U * 0.75, U * 1.75])
                    .style(ghost_button_style(false))
                    .on_press_maybe(
                        (self.info.status != ImageUpdateStatus::Loading)
                            .then_some(Message::ImageTagsRefresh),
                    ),
            )
            .push(
                button(text("×").size(T.fonts.ui_size + 1.0))
                    .padding([U * 0.5, U * 1.5])
                    .style(ghost_button_style(false))
                    .on_press(Message::CloseImageTags),
            );

        // 2. Summary strip.
        let mut summary_row = row![
            text("Current:")
                .size(T.fonts.log_size)
                .color(color(T.text.muted)),
            pill_badge(
                if self.info.current_tag.is_empty() {
                    "(none)"
                } else {
                    &self.info.current_tag
                },
                T.bg.editor,
                T.text.primary,
            ),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);

        if !read_only
            && self.query.can_apply()
            && let Some(rec) = &self.info.recommended
        {
            let label = if let Some(env_target) = &self.query.env_target {
                format!("Update {} to {rec}", env_target.var_name)
            } else if self.info.remote_tag.is_some() {
                format!("Pin to {rec}")
            } else if self.info.closest_version.is_some() {
                format!("Switch to {rec}")
            } else {
                format!("Update to {rec}")
            };
            summary_row = summary_row.push(
                button(text(label).size(T.fonts.log_size).font(font_ui_medium()))
                    .padding([U * 0.75, U * 2.0])
                    .style(primary_button_style)
                    .on_press(Message::ImageTagsApply(rec.clone())),
            );
        } else if !self.query.can_apply() {
            summary_row = summary_row.push(
                text("Interpolated image ref · copy a tag to update your variable")
                    .size(11.0)
                    .color(color(T.text.muted)),
            );
        }
        if let Some(rt) = &self.info.remote_tag {
            let (rt_label, rt_bg, rt_fg) = match rt.update_available {
                Some(true) => (
                    match &rt.remote_version {
                        Some(rv) => format!("Remote :{} → {rv}", rt.tag),
                        None => format!("Newer :{} available", rt.tag),
                    },
                    T.bg.warn,
                    T.text.warn_card_title,
                ),
                Some(false) => (
                    match &rt.remote_version {
                        Some(rv) => format!("Matches remote :{} ({rv})", rt.tag),
                        None => format!("Matches remote :{}", rt.tag),
                    },
                    T.bg.ok,
                    T.status.ok,
                ),
                None => (
                    match &rt.remote_version {
                        Some(rv) => format!("Remote :{} → {rv}", rt.tag),
                        None => format!("Remote :{}", rt.tag),
                    },
                    T.bg.panel,
                    T.text.secondary,
                ),
            };
            summary_row = summary_row.push(pill_badge(&rt_label, rt_bg, rt_fg));
        }
        if let Some(closest) = &self.info.closest_version {
            let (kind_label, kind_bg, kind_fg) = match closest.kind {
                VersionMatchKind::ExactDigest => ("Exact match", T.bg.ok, T.status.ok),
                VersionMatchKind::ImageLabel => ("Version label", T.bg.selection, T.text.primary),
                VersionMatchKind::BuildDate => {
                    ("Closest by date", T.bg.warn, T.text.warn_card_title)
                }
            };
            let mut detail = closest.reason.clone();
            if let Some(prev) = &closest.previous {
                detail.push_str(&format!(" · Prev: {prev}"));
            }
            if let Some(next) = &closest.next {
                detail.push_str(&format!(" · Next: {next}"));
            }
            if self.info.remote_tag.is_some() {
                summary_row = summary_row.push(
                    row![
                        text("Running:").size(11.0).color(color(T.text.muted)),
                        pill_badge(&closest.tag, T.bg.editor, T.text.primary),
                        pill_badge(kind_label, kind_bg, kind_fg),
                        text(detail)
                            .size(11.0)
                            .color(color(T.text.muted))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    ]
                    .spacing(U)
                    .align_y(Alignment::Center),
                );
            } else {
                summary_row = summary_row.push(
                    row![
                        pill_badge(kind_label, kind_bg, kind_fg),
                        text(detail)
                            .size(11.0)
                            .color(color(T.text.muted))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    ]
                    .spacing(U)
                    .align_y(Alignment::Center),
                );
            }
        } else if self.query.can_apply()
            && self.info.remote_tag.is_none()
            && let Some(note) = &self.info.note
        {
            summary_row = summary_row.push(
                text(note.clone())
                    .size(11.0)
                    .color(color(T.text.muted))
                    .wrapping(text::Wrapping::WordOrGlyph),
            );
        }

        // 3. Filter input + category chips + optional variant chips.
        let mut filter_row = row![
            text_input("Filter tags…", &self.filter)
                .id(FILTER_ID)
                .size(T.fonts.log_size)
                .padding([U * 1.25, U * 2.0])
                .style(filter_style)
                .on_input(Message::ImageTagsFilter)
                .width(Fill),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);

        if !self.filter.is_empty() {
            filter_row = filter_row.push(
                button(text("Clear").size(T.fonts.log_size))
                    .padding([U * 1.0, U * 1.75])
                    .style(secondary_button_style)
                    .on_press(Message::ImageTagsFilter(String::new())),
            );
        }

        let mut cat_row = row![category_chip(
            format!("All {total_count}"),
            CategoryFilter::All,
            self.category,
        )]
        .spacing(U)
        .align_y(Alignment::Center);

        if newer_count > 0 {
            cat_row = cat_row.push(category_chip(
                format!("Newer {newer_count}"),
                CategoryFilter::Newer,
                self.category,
            ));
        }
        if stable_count > 0 {
            cat_row = cat_row.push(category_chip(
                format!("Stable {stable_count}"),
                CategoryFilter::Stable,
                self.category,
            ));
        }
        if channel_count > 0 {
            cat_row = cat_row.push(category_chip(
                format!("Channels {channel_count}"),
                CategoryFilter::Channels,
                self.category,
            ));
        }
        if pre_count > 0 {
            cat_row = cat_row.push(category_chip(
                format!("Pre-release {pre_count}"),
                CategoryFilter::Prerelease,
                self.category,
            ));
        }
        if local_count > 0 {
            cat_row = cat_row.push(category_chip(
                format!("Local {local_count}"),
                CategoryFilter::Local,
                self.category,
            ));
        }

        let mut controls_col = column![summary_row, filter_row, cat_row]
            .spacing(U * 1.5)
            .width(Fill);

        let variants = self.available_variants();
        if variants.len() > 1 {
            let mut var_row = row![variant_chip("All variants", None, self.variant.as_ref(),)]
                .spacing(U)
                .align_y(Alignment::Center);
            for var in variants.iter().take(6) {
                let label = if var.is_empty() {
                    "default"
                } else {
                    var.as_str()
                };
                var_row = var_row.push(variant_chip(
                    label,
                    Some(var.clone()),
                    self.variant.as_ref(),
                ));
            }
            controls_col = controls_col.push(
                scrollable(var_row)
                    .direction(scrollable::Direction::Horizontal(Default::default()))
                    .width(Fill),
            );
        }

        // 4. Tag list body.
        let now = jiff::Timestamp::now();
        let recent_copy = self
            .copied
            .as_ref()
            .filter(|(_, at)| at.elapsed() < COPY_FLASH)
            .map(|(v, _)| v.as_str());
        let repo_base = repo_prefix_for_copy(&self.query.image_ref);

        let list_content: Element<'_, Message> =
            if self.info.status == ImageUpdateStatus::Loading && filtered.is_empty() {
                container(
                    text("Fetching tags from registry…")
                        .size(T.fonts.log_size)
                        .color(color(T.text.muted)),
                )
                .padding(U * 4.0)
                .center_x(Fill)
                .into()
            } else if filtered.is_empty() {
                let mut empty_col = column![
                    text(if total_count == 0 {
                        self.info.note.clone().unwrap_or_else(|| {
                            if crate::prefs::registry_lookups() {
                                "No tags returned by registry.".into()
                            } else {
                                "Registry lookups are disabled in Settings.".into()
                            }
                        })
                    } else {
                        "No tags match the active filter.".into()
                    })
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
                ]
                .spacing(U * 1.5)
                .align_x(Alignment::Center);
                if self.info.status == ImageUpdateStatus::Unavailable {
                    empty_col = empty_col.push(
                        button(text("Retry").size(T.fonts.log_size))
                            .padding([U * 0.75, U * 2.0])
                            .style(secondary_button_style)
                            .on_press(Message::ImageTagsRefresh),
                    );
                }
                container(empty_col).padding(U * 4.0).center_x(Fill).into()
            } else {
                let mut tracks: BTreeMap<std::cmp::Reverse<u64>, Vec<(ImageTagEntry, bool)>> =
                    BTreeMap::new();
                let mut ungrouped_semver = Vec::new();
                let mut channels = Vec::new();
                let mut prereleases = Vec::new();

                for item in &filtered {
                    match item.0.category {
                        TagCategory::Channel => channels.push(item.clone()),
                        TagCategory::Prerelease => prereleases.push(item.clone()),
                        _ => match item.0.major {
                            Some(m) => tracks
                                .entry(std::cmp::Reverse(m))
                                .or_default()
                                .push(item.clone()),
                            None => ungrouped_semver.push(item.clone()),
                        },
                    }
                }

                let mut groups = column![].spacing(U * 2.0).width(Fill);
                for (std::cmp::Reverse(major), items) in tracks {
                    groups = groups.push(self.render_group(
                        format!("v{major}.x"),
                        &items,
                        read_only,
                        &repo_base,
                        recent_copy,
                        now,
                    ));
                }
                if !ungrouped_semver.is_empty() {
                    groups = groups.push(self.render_group(
                        "Versions".to_owned(),
                        &ungrouped_semver,
                        read_only,
                        &repo_base,
                        recent_copy,
                        now,
                    ));
                }
                if !channels.is_empty() {
                    groups = groups.push(self.render_group(
                        "Channels".to_owned(),
                        &channels,
                        read_only,
                        &repo_base,
                        recent_copy,
                        now,
                    ));
                }
                if !prereleases.is_empty() {
                    groups = groups.push(self.render_group(
                        "Pre-release".to_owned(),
                        &prereleases,
                        read_only,
                        &repo_base,
                        recent_copy,
                        now,
                    ));
                }
                scrollable(groups).width(Fill).into()
            };

        // 5. Footer.
        let footer = row![
            text(format!(
                "Showing {} of {} tag{}",
                filtered.len(),
                total_count,
                if total_count == 1 { "" } else { "s" }
            ))
            .size(11.0)
            .color(color(T.text.muted)),
            Space::new().width(Fill),
            text("Esc to close").size(11.0).color(color(T.text.muted)),
        ]
        .align_y(Alignment::Center);

        let card = mouse_area(
            container(
                column![
                    container(header).padding([U * 2.0, U * 2.5]).width(Fill),
                    h_divider(),
                    container(controls_col)
                        .padding([U * 1.75, U * 2.5])
                        .width(Fill),
                    h_divider(),
                    container(list_content)
                        .padding([U * 1.5, U * 2.5])
                        .width(Fill)
                        .max_height(list_max_h)
                        .style(|_| container::Style::default().background(color(T.bg.editor))),
                    h_divider(),
                    container(footer)
                        .padding([U * 1.25, U * 2.5])
                        .width(Fill)
                        .style(|_| container::Style::default().background(color(T.bg.panel))),
                ]
                .width(Fill),
            )
            .width(card_w)
            .max_height(card_h)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::Border {
                    color: color(T.border.button),
                    width: 1.0,
                    radius: (U * 2.0).into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0., 0., 0., 0.55),
                    offset: iced::Vector::new(0., 8.),
                    blur_radius: 24.,
                },
                ..Default::default()
            }),
        )
        .on_press(Message::HoverNoop)
        .interaction(mouse::Interaction::Idle);

        mouse_area(container(card).center(Fill).style(|_| container::Style {
            background: Some(iced::Color::from_rgba(0., 0., 0., 0.55).into()),
            ..Default::default()
        }))
        .on_press(Message::CloseImageTags)
        .into()
    }

    fn render_group(
        &self,
        title: String,
        items: &[(ImageTagEntry, bool)],
        read_only: bool,
        repo_base: &str,
        recent_copy: Option<&str>,
        now: jiff::Timestamp,
    ) -> Element<'_, Message> {
        let mut col = column![
            text(title.to_uppercase())
                .size(10.5)
                .font(font_ui_semibold())
                .color(color(T.text.muted)),
        ]
        .spacing(U)
        .width(Fill);

        for (entry, is_local) in items {
            let dot_color = match entry.category {
                TagCategory::Current => T.status.ok,
                TagCategory::Recommended | TagCategory::Newer => T.status.warn,
                TagCategory::Stable => T.text.secondary,
                TagCategory::Prerelease | TagCategory::Channel => T.text.muted,
            };
            let mut r = row![
                text("●").size(9.0).color(color(dot_color)),
                text(entry.tag.clone())
                    .size(T.fonts.log_size)
                    .font(font_code())
                    .color(color(T.text.primary)),
            ]
            .spacing(U * 1.25)
            .align_y(Alignment::Center);

            match entry.category {
                TagCategory::Current => r = r.push(pill_badge("Current", T.bg.ok, T.status.ok)),
                TagCategory::Recommended => {
                    let badge = if self
                        .info
                        .remote_tag
                        .as_ref()
                        .and_then(|rt| rt.remote_version.as_deref())
                        == Some(entry.tag.as_str())
                    {
                        "Remote :latest"
                    } else if self
                        .info
                        .closest_version
                        .as_ref()
                        .is_some_and(|c| c.tag == entry.tag)
                    {
                        "Closest"
                    } else {
                        "Recommended"
                    };
                    r = r.push(pill_badge(badge, T.bg.warn, T.text.warn_card_title));
                }
                TagCategory::Newer => {
                    r = r.push(pill_badge("Newer", T.bg.selection, T.text.primary));
                }
                TagCategory::Prerelease => {
                    r = r.push(pill_badge("Pre-release", T.bg.panel, T.text.secondary));
                }
                TagCategory::Channel => {
                    r = r.push(pill_badge("Channel", T.bg.panel, T.text.secondary));
                }
                TagCategory::Stable => {}
            }
            if self.info.remote_tag.is_some()
                && let Some(closest) = &self.info.closest_version
                && closest.tag == entry.tag
            {
                let label = if closest.kind == VersionMatchKind::BuildDate {
                    "≈ Running"
                } else {
                    "Running"
                };
                r = r.push(pill_badge(label, T.bg.ok, T.status.ok));
            }
            if *is_local {
                r = r.push(pill_badge("Local", T.bg.selection, T.text.secondary));
            }
            if let Some(var) = &entry.variant {
                r = r.push(pill_badge(var, T.bg.panel, T.text.secondary));
            }

            r = r.push(Space::new().width(Fill));

            let mut meta_parts = Vec::new();
            if let Some(updated) = &entry.updated
                && let Some(age) = format_age(updated, now)
            {
                meta_parts.push(age);
            }
            if let Some(size) = entry.size_bytes {
                meta_parts.push(human_size(size));
            }
            if !meta_parts.is_empty() {
                r = r.push(
                    text(meta_parts.join(" · "))
                        .size(11.0)
                        .color(color(T.text.muted)),
                );
            }

            let full_ref = format!("{repo_base}:{}", entry.tag);
            if recent_copy == Some(full_ref.as_str()) {
                r = r.push(text("✓ Copied").size(11.0).color(color(T.status.ok)));
            } else {
                r = r.push(
                    button(text("Copy").size(11.0))
                        .padding([U * 0.4, U * 1.25])
                        .style(link_button_style(T.text.link_on_panel))
                        .on_press(Message::ImageTagsCopy(full_ref)),
                );
            }

            let can_apply =
                !read_only && self.query.can_apply() && entry.tag != self.info.current_tag;
            if can_apply {
                r = r.push(
                    button(text("Use").size(11.0).font(font_ui_medium()))
                        .padding([U * 0.4, U * 1.5])
                        .style(secondary_button_style)
                        .on_press(Message::ImageTagsApply(entry.tag.clone())),
                );
            }

            col = col.push(
                container(r)
                    .padding([U * 0.9, U * 1.5])
                    .width(Fill)
                    .style(|_| container::Style {
                        background: Some(color(T.bg.panel).into()),
                        border: iced::border::rounded(U),
                        ..Default::default()
                    }),
            );
        }
        col.into()
    }
}

pub(super) fn collect_local_tags(
    store: &Store,
    backend: &BackendId,
    image_ref: &str,
) -> HashSet<String> {
    let mut tags = HashSet::new();
    let Some(target_repo) = normalize_repo(image_ref) else {
        return tags;
    };
    for id in store.by_kind(backend, ResourceKind::Image) {
        let Some(snap) = store.get(&id) else {
            continue;
        };
        let mut refs: Vec<&str> = snap.detail["repo_tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        if refs.is_empty() {
            if let Some(t) = snap.detail["tag"].as_str() {
                refs.push(t);
            } else if !snap.name.is_empty() {
                refs.push(&snap.name);
            }
        }
        for r in refs {
            if r.is_empty() || r == "<none>:<none>" {
                continue;
            }
            if let Some((repo, tag)) = split_repo_tag(r)
                && repo == target_repo
            {
                tags.insert(tag.unwrap_or("latest").to_owned());
            }
        }
    }
    tags
}

fn split_repo_tag(raw: &str) -> Option<(String, Option<&str>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("sha256:") {
        return None;
    }
    let without_digest = trimmed.split_once('@').map_or(trimmed, |(a, _)| a);
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let (repo_part, tag) = match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => (&without_digest[..c], Some(&without_digest[c + 1..])),
        (None, Some(c)) => (&without_digest[..c], Some(&without_digest[c + 1..])),
        _ => (without_digest, None),
    };
    let normalized = normalize_repo(repo_part)?;
    Some((normalized, tag.filter(|t| !t.is_empty())))
}

fn normalize_repo(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("${") {
        return None;
    }
    let without_digest = trimmed.split_once('@').map_or(trimmed, |(a, _)| a);
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let repo_part = match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => &without_digest[..c],
        (None, Some(c)) => &without_digest[..c],
        _ => without_digest,
    };
    let mut r = repo_part;
    for prefix in [
        "docker.io/library/",
        "index.docker.io/library/",
        "registry-1.docker.io/library/",
        "docker.io/",
        "index.docker.io/",
        "registry-1.docker.io/",
        "library/",
    ] {
        if let Some(rest) = r.strip_prefix(prefix) {
            r = rest;
            break;
        }
    }
    (!r.is_empty()).then(|| r.to_owned())
}

fn repo_prefix_for_copy(image_ref: &str) -> String {
    let base = image_ref.split_once('@').map_or(image_ref, |(a, _)| a);
    let slash = base.rfind('/');
    let colon = base.rfind(':');
    match (slash, colon) {
        (Some(s), Some(c)) if c > s => base[..c].to_owned(),
        (None, Some(c)) => base[..c].to_owned(),
        _ => base.to_owned(),
    }
}

fn looks_like_semver_tag(tag: &str) -> bool {
    let s = tag.strip_prefix('v').unwrap_or(tag);
    s.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn major_of_tag(tag: &str) -> Option<u64> {
    let s = tag.strip_prefix('v').unwrap_or(tag);
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    (end > 0).then(|| s[..end].parse::<u64>().ok()).flatten()
}

fn variant_of_tag(tag: &str) -> Option<String> {
    let s = tag.strip_prefix('v').unwrap_or(tag);
    let ver_end = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let rest = s[ver_end..].trim_start_matches('-');
    (!rest.is_empty()).then(|| rest.to_owned())
}

fn pill_badge<'a>(
    label: &str,
    bg: crate::theme::Rgba,
    fg: crate::theme::Rgba,
) -> Element<'a, Message> {
    container(
        text(label.to_owned())
            .size(10.5)
            .font(font_ui_medium())
            .color(color(fg)),
    )
    .padding([U * 0.25, U * 1.25])
    .style(move |_| container::Style {
        background: Some(color(bg).into()),
        border: iced::border::rounded(U),
        ..Default::default()
    })
    .into()
}

fn category_chip<'a>(
    label: String,
    cat: CategoryFilter,
    active: CategoryFilter,
) -> Element<'a, Message> {
    let selected = cat == active;
    button(
        text(label)
            .size(11.0)
            .font(font_ui_medium())
            .color(color(if selected {
                T.text.on_accent
            } else {
                T.text.secondary
            })),
    )
    .padding([U * 0.5, U * 1.5])
    .style(move |_, status| button::Style {
        background: Some(
            color(if selected {
                T.bg.accent_button
            } else if status == button::Status::Hovered {
                T.bg.hover
            } else {
                T.bg.editor
            })
            .into(),
        ),
        text_color: color(if selected {
            T.text.on_accent
        } else {
            T.text.secondary
        }),
        border: iced::Border {
            color: color(if selected {
                T.bg.accent_button
            } else {
                T.border.button
            }),
            width: 1.0,
            radius: U.into(),
        },
        ..Default::default()
    })
    .on_press(Message::ImageTagsCategory(cat))
    .into()
}

fn variant_chip<'a>(
    label: &str,
    value: Option<String>,
    active: Option<&String>,
) -> Element<'a, Message> {
    let selected = value.as_ref() == active;
    button(
        text(label.to_owned())
            .size(10.5)
            .font(font_code())
            .color(color(if selected {
                T.text.primary
            } else {
                T.text.secondary
            })),
    )
    .padding([U * 0.35, U * 1.25])
    .style(move |_, status| button::Style {
        background: Some(
            color(if selected {
                T.bg.selection
            } else if status == button::Status::Hovered {
                T.bg.hover
            } else {
                T.bg.editor
            })
            .into(),
        ),
        text_color: color(if selected {
            T.text.primary
        } else {
            T.text.secondary
        }),
        border: iced::Border {
            color: color(if selected {
                T.border.accent
            } else {
                T.border.divider
            }),
            width: 1.0,
            radius: U.into(),
        },
        ..Default::default()
    })
    .on_press(Message::ImageTagsVariant(value))
    .into()
}

fn human_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * KIB;
    const GIB: f64 = 1024.0 * MIB;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.0} MiB", b / MIB)
    } else {
        format!("{:.0} KiB", (b / KIB).max(1.0))
    }
}

fn format_age(ts: &str, now: jiff::Timestamp) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend, Health, ResourceId, ResourceSnapshot};

    fn sample_panel(local_tags: HashSet<String>) -> TagsPanel {
        let query = ImageQuery {
            image_ref: "redis:7.4".into(),
            value_range: 0..9,
            quote: None,
            editable: true,
            env_target: None,
            local_context: None,
        };
        let info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpdateAvailable,
            registry: "docker.io".into(),
            repository: "redis".into(),
            current_tag: "7.4".into(),
            recommended: Some("7.4.3".into()),
            newer_versions: vec!["7.4.3".into(), "8.0.0".into()],
            all_tags: vec![
                ImageTagEntry {
                    tag: "8.0.0".into(),
                    category: TagCategory::Newer,
                    variant: None,
                    major: Some(8),
                    updated: None,
                    size_bytes: Some(130 * 1024 * 1024),
                },
                ImageTagEntry {
                    tag: "8.0.0-rc1".into(),
                    category: TagCategory::Prerelease,
                    variant: Some("rc1".into()),
                    major: Some(8),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "7.4.3-alpine".into(),
                    category: TagCategory::Newer,
                    variant: Some("alpine".into()),
                    major: Some(7),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "7.4.3".into(),
                    category: TagCategory::Recommended,
                    variant: None,
                    major: Some(7),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "7.4".into(),
                    category: TagCategory::Current,
                    variant: None,
                    major: Some(7),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "latest".into(),
                    category: TagCategory::Channel,
                    variant: None,
                    major: None,
                    updated: None,
                    size_bytes: None,
                },
            ],
            closest_version: None,
            remote_tag: None,
            note: None,
        };
        TagsPanel::new(0, query, "redis:7.4".into(), info, local_tags)
    }

    #[test]
    fn filters_by_text_category_variant_and_merges_local_tags() {
        let mut local = HashSet::new();
        local.insert("7.4".into());
        local.insert("7.0-custom".into());
        let mut panel = sample_panel(local);

        assert_eq!(panel.all_entries().len(), 7);
        assert!(panel.available_variants().contains(&"alpine".to_owned()));
        assert!(panel.available_variants().contains(&String::new()));

        panel.category = CategoryFilter::Newer;
        let newer: Vec<String> = panel
            .filtered_entries()
            .into_iter()
            .map(|(e, _)| e.tag)
            .collect();
        assert_eq!(newer, ["8.0.0", "7.4.3-alpine", "7.4.3"]);

        panel.variant = Some("alpine".into());
        let alpine: Vec<String> = panel
            .filtered_entries()
            .into_iter()
            .map(|(e, _)| e.tag)
            .collect();
        assert_eq!(alpine, ["7.4.3-alpine"]);

        panel.variant = None;
        panel.category = CategoryFilter::Local;
        let local_filtered: Vec<String> = panel
            .filtered_entries()
            .into_iter()
            .map(|(e, _)| e.tag)
            .collect();
        assert_eq!(local_filtered, ["7.4", "7.0-custom"]);

        panel.category = CategoryFilter::All;
        panel.filter = "rc1".into();
        let search: Vec<String> = panel
            .filtered_entries()
            .into_iter()
            .map(|(e, _)| e.tag)
            .collect();
        assert_eq!(search, ["8.0.0-rc1"]);
    }

    #[test]
    fn collects_local_tags_from_store_matching_repository() {
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for r in &fake.data().resources {
            store.apply(BackendEvent::Upsert(r.clone()));
        }
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: ResourceId::new(&backend, ResourceKind::Image, "sha256:123456"),
            parent: None,
            name: "docker.io/library/redis:7.4.3".into(),
            health: Health::Unknown,
            labels: Default::default(),
            detail: serde_json::json!({
                "repo_tags": ["redis:7.4.3", "redis:latest"]
            }),
        }));

        let tags = collect_local_tags(&store, &backend, "redis:7.4");
        assert!(tags.contains("7.4"));
        assert!(tags.contains("7.4.3"));
        assert!(tags.contains("latest"));
    }

    #[test]
    fn renders_latest_tags_panel_with_running_closest_and_newer_filter() {
        use dockyard_editor::{ClosestVersion, RemoteTagStatus};

        let query = ImageQuery {
            image_ref: "nginx:latest".into(),
            value_range: 0..12,
            quote: None,
            editable: true,
            env_target: None,
            local_context: None,
        };
        let info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpdateAvailable,
            registry: "docker.io".into(),
            repository: "nginx".into(),
            current_tag: "latest".into(),
            recommended: Some("1.27.4".into()),
            newer_versions: vec!["1.27.4".into(), "1.27.3".into()],
            all_tags: vec![
                ImageTagEntry {
                    tag: "1.27.4".into(),
                    category: TagCategory::Recommended,
                    variant: None,
                    major: Some(1),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "1.27.3".into(),
                    category: TagCategory::Newer,
                    variant: None,
                    major: Some(1),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "1.26.3".into(),
                    category: TagCategory::Stable,
                    variant: None,
                    major: Some(1),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "latest".into(),
                    category: TagCategory::Current,
                    variant: None,
                    major: None,
                    updated: None,
                    size_bytes: None,
                },
            ],
            closest_version: Some(ClosestVersion {
                tag: "1.26.3".into(),
                kind: VersionMatchKind::BuildDate,
                reason: "Built 3d before running image".into(),
                previous: None,
                next: Some("1.27.3".into()),
                image_created: None,
                revision: None,
            }),
            remote_tag: Some(RemoteTagStatus {
                tag: "latest".into(),
                remote_digest: Some("sha256:newlatest".into()),
                remote_updated: None,
                remote_version: Some("1.27.4".into()),
                update_available: Some(true),
            }),
            note: None,
        };
        let mut panel = TagsPanel::new(0, query, "nginx:latest".into(), info, HashSet::new());
        panel.category = CategoryFilter::Newer;
        let newer: Vec<String> = panel
            .filtered_entries()
            .into_iter()
            .map(|(e, _)| e.tag)
            .collect();
        assert_eq!(newer, ["1.27.4", "1.27.3"]);
        panel.category = CategoryFilter::All;
        let _element = panel.view(Size::new(900.0, 700.0), false);
    }
}
