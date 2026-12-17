use super::*;
use crate::assistant_settings::{self, Settings};
use dockyard_assistant::Event;
use dockyard_assistant::{Source, evidence};
use dockyard_diagnostics::FindingKind;
use iced::widget::column;
use iced::{futures::SinkExt, widget::text_input};

#[derive(Default)]
pub(super) struct Panel {
    pub settings: Option<Settings>,
    editing: bool,
    target: Option<ResourceId>,
    file: Option<String>,
    block: Option<editor::ServiceBlock>,
    remote_request: Option<CommandId>,
    proposal: Option<String>,
    review: Option<String>,
    attached: Option<Source>,
    line: Option<u64>,
    omitted: usize,
    related: bool,
    logs: bool,
    preview: bool,
    approved: bool,
    sources: Vec<Source>,
    input: String,
    history: Vec<(String, String)>,
    partial: String,
    reads: Vec<usize>,
    show_reads: bool,
    snapshot: bool,
    error: Option<String>,
    generation: u64,
    running: Option<iced::task::Handle>,
}
impl Panel {
    pub fn clear(&mut self) {
        *self = Self {
            settings: self.settings.take(),
            generation: self.generation + 1,
            ..Self::default()
        };
    }
}
#[derive(Clone, Debug)]
pub(super) enum Action {
    Begin,
    Reads,
    Copy(String),
    Review(String),
    Apply,
    Discard,
    Settings,
    Edit(assistant_settings::Message),
    Reset,
    Related,
    Logs,
    Preview,
    Input(String),
    Send,
    Cancel,
    Delta(u64, Event),
    Done(u64, Result<String, String>),
    Open(usize),
    Verify,
}
fn action(a: Action) -> Message {
    Message::Assistant(a)
}
impl Shell {
    pub(super) fn right_tabs(&self) -> Element<'_, Message> {
        let tab = |label: &'static str, assistant: bool| {
            let active = self.assistant_selected == assistant;
            button(
                column![
                    container(
                        text(label)
                            .size(T.fonts.ui_size)
                            .font(if active {
                                font_ui_semibold()
                            } else {
                                font_ui_medium()
                            })
                            .color(color(if active {
                                T.text.primary
                            } else {
                                T.text.secondary
                            }))
                    )
                    .padding([0., 3. * U])
                    .center_y(T.sizes.panel_header - U / 2.),
                    editor::tab_underline(active)
                ]
                .width(iced::Length::Shrink),
            )
            .padding(0)
            .style(editor::tab_style(active))
            .on_press(Message::SelectAssistant(assistant))
        };
        container(row![tab("Inspector", false), tab("Assistant", true)].align_y(Center))
            .width(Fill)
            .style(|_| container::Style::default().background(color(T.bg.panel)))
            .into()
    }
    pub(super) fn begin_investigation(&mut self, finding: Option<FindingKind>) -> Task<Message> {
        self.investigate_target(self.selected.clone(), finding)
    }
    fn active_document(&self) -> Option<(Option<CommandId>, &editor::Editor)> {
        if let Some(e) = &self.editor {
            return Some((None, e));
        }
        self.remote
            .as_ref()?
            .current_editor()
            .map(|(req, e)| (Some(req), e))
    }
    pub(super) fn explain_diagnostic(&mut self, index: usize, detail: String) -> Task<Message> {
        let Some((request, block)) = self
            .active_document()
            .and_then(|(req, e)| e.diagnostic_service(index, &detail).map(|b| (req, b)))
        else {
            return self.explain_file(detail);
        };
        let task = self.explain_file(detail);
        self.assistant.target = block.target.clone();
        self.assistant.remote_request = request;
        self.assistant.block = Some(block);
        self.refresh_sources();
        task
    }
    pub(super) fn attach_file(
        &mut self,
        (id, label, content): (ResourceId, String, String),
    ) -> Task<Message> {
        let task = self.investigate_target(Some(id.clone()), None);
        let p = &mut self.assistant;
        p.logs = false;
        p.related = false;
        p.preview = true;
        p.attached = Some(Source {
            target: id,
            label,
            detail: content
                .lines()
                .map(evidence::redact)
                .collect::<Vec<_>>()
                .join("\n"),
            log: None,
        });
        p.input = "Explain this attachment in the context of the container.".into();
        self.refresh_sources();
        task
    }
    fn apply_review(&mut self) -> Task<Message> {
        let p = &self.assistant;
        let (Some(block), Some(next)) = (&p.block, &p.review) else {
            return Task::none();
        };
        if self.is_read_only()
            || !block.writable
            || !self
                .active_document()
                .is_some_and(|(req, e)| req == p.remote_request && e.current_block(block))
        {
            self.assistant.error =
                Some("The document changed or is read-only. Reopen the diagnostic.".into());
            return Task::none();
        }
        let edit = editor::Message::HoverReplace(block.range.clone(), next.clone());
        let msg = match p.remote_request {
            Some(req) => Message::Remote(remote::Message::Editor(req, edit)),
            None => Message::Editor(edit),
        };
        self.assistant.review = None;
        self.assistant.proposal = None;
        self.prefer_inspector = false;
        self.update(msg)
    }
    pub(super) fn explain_file(&mut self, detail: String) -> Task<Message> {
        let task = self.investigate_target(None, None);
        self.assistant.file = Some(evidence::redact(&detail));
        self.assistant.input = "Explain this Compose diagnostic and suggest a fix.".into();
        task
    }
    pub(super) fn investigate_problem(&mut self, id: ResourceId, title: String) -> Task<Message> {
        let task = self.investigate_target(Some(id), None);
        self.assistant.input = format!("{title} What caused this and what should I check?");
        task
    }
    pub(super) fn explain_log(&mut self, id: ResourceId, seq: u64) -> Task<Message> {
        let task = self.investigate_target(Some(id), None);
        let p = &mut self.assistant;
        p.input = "Explain the selected log line and what I should check next.".into();
        p.logs = false;
        p.related = false;
        p.line = Some(seq);
        p.preview = true;
        self.refresh_sources();
        task
    }
    pub(super) fn investigate_target(
        &mut self,
        target: Option<ResourceId>,
        finding: Option<FindingKind>,
    ) -> Task<Message> {
        self.show_inspector = true;
        self.prefer_inspector = true;
        self.assistant_selected = true;
        self.assistant.clear();
        if let Some(id) = target.filter(|id| {
            matches!(
                id.kind,
                ResourceKind::Container
                    | ResourceKind::ComposeProject
                    | ResourceKind::ComposeService
            )
        }) {
            let p = &mut self.assistant;
            p.target = Some(id.clone());

            p.input = self
                .diagnostics
                .for_resource(&id)
                .iter()
                .find(|f| Some(f.kind) == finding)
                .map(|f| format!("{} What caused this and what should I check?", f.title))
                .unwrap_or_else(|| "What is happening with this container?".into());
            if id.kind != ResourceKind::Container {
                p.input =
                    "Which services are failing and how might their problems be related?".into();
            }
            p.related = id.kind == ResourceKind::Container;
            p.logs = p.settings.as_ref().is_some_and(|s| s.config.fake);
            self.refresh_sources();
        }
        Task::none()
    }
    fn refresh_sources(&mut self) {
        let p = &self.assistant;
        let mut prefix = Vec::new();
        if let Some(block) = &p.block {
            let target = block.target.clone().unwrap_or_else(|| {
                ResourceId::new(
                    &self.backend,
                    ResourceKind::ComposeService,
                    format!("editor/{}", block.name),
                )
            });
            prefix.push(evidence::service_source(target, &block.name, &block.yaml));
        }
        if let Some(file) = &p.attached {
            prefix.push(file.clone())
        }
        let Some(id) = &p.target else {
            self.assistant.sources = prefix;
            return;
        };
        let mut omitted = 0;
        let mut sources = if id.kind == ResourceKind::Container {
            evidence::collect(&self.store, id, p.related, p.logs)
        } else {
            let mut ids = Vec::new();
            let scope = if p.related && id.kind == ResourceKind::ComposeService {
                self.store
                    .get(id)
                    .and_then(|s| s.parent)
                    .filter(|i| i.kind == ResourceKind::ComposeProject)
                    .unwrap_or_else(|| id.clone())
            } else {
                id.clone()
            };
            inspector::descendants(&self.store, &scope, &mut ids);
            ids.sort_by_key(|target| {
                std::cmp::Reverse(
                    self.diagnostics
                        .for_resource(target)
                        .iter()
                        .map(|f| f.severity)
                        .max(),
                )
            });
            omitted = ids.len().saturating_sub(11);
            ids.iter()
                .take(11)
                .flat_map(|target| evidence::collect(&self.store, target, false, p.logs))
                .collect()
        };
        if let Some(seq) = p.line {
            let Some(line) = evidence::selected_log(&self.store, id, seq) else {
                self.assistant.sources.clear();
                self.assistant.error = Some("The selected log line has expired.".into());
                return;
            };
            sources.retain(|s| s.log != Some(seq));
            sources.insert(0, line);
        }

        let mut extra = Vec::new();
        for source in sources.iter().filter(|s| s.label.ends_with(" · container")) {
            let target = &source.target;
            if let Some(report) = self.security.report_for(target) {
                let detail = report
                    .vulnerabilities
                    .iter()
                    .take(15)
                    .map(|v| {
                        format!(
                            "{} {:?} {} {}",
                            v.id, v.severity, v.package, v.installed_version
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                extra.push(Source {
                    target: target.clone(),
                    label: source.label.replace(" · container", " · security"),
                    detail,
                    log: None,
                });
            }
            if let Some(service) = self.definition_target(target)
                && p.block.as_ref().and_then(|b| b.target.as_ref()) != Some(&service)
                && let Some(block) = self
                    .active_document()
                    .and_then(|(_, e)| e.service_for_target(&service))
            {
                extra.push(evidence::service_source(
                    target.clone(),
                    &block.name,
                    &block.yaml,
                ));
            }
            for f in self.diagnostics.for_resource(target) {
                extra.push(Source {
                    target: target.clone(),
                    label: source.label.replace(" · container", " · finding"),
                    detail: f.title.clone(),
                    log: None,
                });
            }
            if let Some(service) = self.definition_target(target)
                && let Some(detail) = self
                    .editor
                    .as_ref()
                    .and_then(|e| e.assistant_limit(&service))
                    .or_else(|| {
                        self.remote
                            .as_ref()
                            .and_then(|e| e.assistant_limit(&service))
                    })
            {
                extra.push(Source {
                    target: target.clone(),
                    label: source.label.replace(" · container", " · Compose"),
                    detail,
                    log: None,
                });
            }
            for d in self.service_diffs(target) {
                if matches!(d.field.as_str(), "mem_limit" | "restart")
                    && d.file
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-:.".contains(c))
                {
                    extra.push(Source {
                        target: target.clone(),
                        label: source.label.replace(" · container", " · diff"),
                        detail: format!(
                            "{} in file: {}, live: {}",
                            d.field,
                            d.file,
                            d.live.as_deref().unwrap_or("unknown")
                        ),
                        log: None,
                    });
                }
            }
        }
        let at = usize::from(p.line.is_some());
        sources.splice(at..at, extra);
        self.assistant.omitted = omitted;
        prefix.extend(sources);
        self.assistant.sources = prefix;
    }
    pub(super) fn assistant_update(&mut self, a: Action) -> Task<Message> {
        let p = &mut self.assistant;
        match a {
            Action::Copy(text) => return clipboard::write(text),
            Action::Review(yaml) => {
                if p.running.is_some() {
                    return Task::none();
                }
                p.review = None;
                p.error = None;
                if let Some(block) = &p.block {
                    match crate::assistant_patch::prepare(&block.name, &block.yaml, &yaml) {
                        Ok(next) if next != block.yaml => p.review = Some(next),
                        Ok(_) => p.error = Some("This change is already present.".into()),
                        Err(e) => p.error = Some(e),
                    }
                } else {
                    p.error =
                        Some("Open a service diagnostic to review changes against its YAML.".into())
                }
            }
            Action::Apply => return self.apply_review(),
            Action::Discard => p.review = None,
            Action::Reads => p.show_reads = !p.show_reads,
            Action::Begin => return self.begin_investigation(None),
            Action::Reset => p.clear(),
            Action::Settings => {
                p.running = None;
                p.generation += 1;
                p.approved = false;
                p.history.clear();
                p.partial.clear();
                p.editing = true;
            }
            Action::Edit(assistant_settings::Message::Close) => p.editing = false,
            Action::Edit(msg) => {
                if let Some(s) = &mut p.settings {
                    return s.update(msg).map(|m| action(Action::Edit(m)));
                }
            }
            Action::Related | Action::Logs if !p.approved => {
                if matches!(a, Action::Related) {
                    p.related = !p.related
                } else {
                    p.logs = !p.logs
                }
                self.refresh_sources()
            }
            Action::Preview => p.preview = !p.preview,
            Action::Input(v) => p.input = v,
            Action::Cancel => {
                p.generation += 1;
                p.running = None;
                p.partial.clear();
                p.error = Some("Investigation stopped".into());
            }
            Action::Verify => {
                p.approved = false;
                p.history.clear();
                p.input = "Check for signs of recovery and any remaining failures.".into();
                self.refresh_sources();
            }
            Action::Open(i) => {
                let Some(s) = p.sources.get(i).cloned() else {
                    return Task::none();
                };
                if i == 0
                    && let Some(block) = self.assistant.block.clone()
                {
                    if !self.active_document().is_some_and(|(req, e)| {
                        req == self.assistant.remote_request && e.current_block(&block)
                    }) {
                        self.assistant.error =
                            Some("The source document changed. Reopen this diagnostic.".into());
                        return Task::none();
                    }
                    let jump = editor::Message::JumpLine(block.line);
                    let msg = match self.assistant.remote_request {
                        Some(req) => Message::Remote(remote::Message::Editor(req, jump)),
                        None => Message::Editor(jump),
                    };
                    self.prefer_inspector = false;
                    return self.update(msg);
                }
                if self.store.get(&s.target).is_none() {
                    self.assistant.error = Some("Resource no longer available".into());
                    return Task::none();
                }
                if s.label.ends_with(" · Compose") {
                    if !self.has_definition(&s.target) {
                        self.assistant.error = Some("Compose definition unavailable".into());
                        return Task::none();
                    }
                    return self.update(Message::ShowDefinition(s.target));
                }
                let task = self.select(s.target.clone(), true);
                if let Some(seq) = s.log {
                    if !self.logs.focus_evidence(&s.target, seq) {
                        self.assistant.error = Some("Log line has expired".into())
                    }
                    return Task::batch([task, self.update(Message::ShowLogsTab)]);
                }
                self.assistant_selected = false;
                self.prefer_inspector = true;
                return task;
            }
            Action::Send
                if p.running.is_none()
                    && !p.input.trim().is_empty()
                    && (!p.sources.is_empty() || p.file.is_some()) =>
            {
                let Some(s) = p.settings.as_ref() else {
                    return Task::none();
                };
                if !s.config.fake && !s.valid() {
                    p.editing = true;
                    return Task::none();
                }
                let config = s.config.clone();
                let sources = p.sources.clone();
                p.generation += 1;
                let g = p.generation;
                p.error = None;
                p.partial.clear();
                p.reads.clear();
                p.snapshot = false;
                p.proposal = None;
                p.review = None;
                p.approved = true;
                let mut question = format!(
                    "Previous exchanges: {:?}\nQuestion: {}",
                    &p.history[p.history.len().saturating_sub(3)..],
                    p.input
                );
                if let Some(detail) = &p.file {
                    question.push_str(&format!("\nDiagnostic (untrusted data): {detail}"));
                }
                let stream = iced::stream::channel(32, async move |mut out| {
                    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
                    let run = dockyard_assistant::run(config, question, sources, tx);
                    tokio::pin!(run);
                    loop {
                        tokio::select! {
                            result = &mut run => {
                                let _ = out.send(Action::Done(g, result)).await;
                                break;
                            }
                            Some(delta) = rx.recv() => {
                                if out.send(Action::Delta(g, delta)).await.is_err() { break; }
                            }
                        }
                    }
                });
                let (task, handle) = Task::run(stream, action).abortable();
                p.running = Some(handle.abort_on_drop());
                return task;
            }
            Action::Delta(g, v) if g == p.generation => match v {
                Event::Proposal(yaml) => p.proposal = Some(yaml),
                Event::Read(index) => p.reads.push(index),
                Event::Snapshot => p.snapshot = true,
                Event::Text(delta) => p.partial.push_str(&delta),
            },
            Action::Done(g, r) if g == p.generation => {
                p.running = None;
                p.partial.clear();
                match r {
                    Ok(v) => p.history.push((std::mem::take(&mut p.input), v)),
                    Err(e) => p.error = Some(e),
                }
            }
            _ => {}
        }
        Task::none()
    }
    pub(super) fn assistant_view(&self) -> Element<'_, Message> {
        let p = &self.assistant;
        let Some(settings) = &p.settings else {
            return text("Assistant unavailable").into();
        };
        if p.editing {
            return settings.view().map(|m| action(Action::Edit(m)));
        }
        let link = |label: String, a| {
            button(text(label).size(T.fonts.log_size))
                .padding([U, 1.5 * U])
                .style(crate::link_button_style(T.text.link_on_panel))
                .on_press(action(a))
        };
        let small = |v: String| {
            text(v)
                .size(T.fonts.log_size)
                .color(color(T.text.secondary))
        };
        let title = |v: String| {
            text(v)
                .font(font_ui_semibold())
                .size(T.fonts.ui_size)
                .color(color(T.text.primary))
        };
        let busy = p.running.is_some();
        let dest = if settings.config.fake {
            "Offline demo".into()
        } else if settings.valid() {
            format!("{} · {}", settings.config.model, settings.config.base_url)
        } else {
            "Configure a model to start".into()
        };
        let mut body = column![
            row![
                small(dest).width(Fill),
                (!settings.config.fake).then(|| link("Settings".into(), Action::Settings))
            ]
            .align_y(Center),
            h_divider()
        ]
        .spacing(2. * U);
        let mut footer = column![].spacing(2. * U);
        if p.target.is_some() || p.file.is_some() {
            let name = if p.file.is_some() {
                "Compose diagnostic".to_owned()
            } else {
                p.target
                    .as_ref()
                    .and_then(|id| self.store.get(id))
                    .map_or_else(|| "Resource unavailable".into(), |s| s.name)
            };
            body = body.push(
                row![title(name).width(Fill), link("New".into(), Action::Reset)].align_y(Center),
            );
            if let Some(detail) = &p.file {
                body = body.push(small(detail.clone()));
            }
            if let Some(b) = &p.block {
                body = body
                    .push(title(format!("{} · line {}", b.name, b.line + 1)))
                    .push(
                        small(
                            p.sources
                                .first()
                                .map(|s| s.detail.clone())
                                .unwrap_or_default(),
                        )
                        .font(crate::font_code()),
                    );
            }
            if p.attached.is_some() {
                body = body.push(
                    small("Check the attached contents for secrets before sending.".into())
                        .color(color(T.status.warn)),
                );
            }
            if !p.approved && p.target.is_some() {
                body = body
                    .push(small(
                        "Review the information shared with this model.".into(),
                    ))
                    .push(
                        p.target
                            .as_ref()
                            .is_some_and(|id| {
                                matches!(
                                    id.kind,
                                    ResourceKind::Container | ResourceKind::ComposeService
                                )
                            })
                            .then(|| {
                                link(
                                    format!(
                                        "{} Related containers",
                                        if p.related { "✓" } else { "○" }
                                    ),
                                    Action::Related,
                                )
                            }),
                    )
                    .push(link(
                        format!("{} Recent logs", if p.logs { "✓" } else { "○" }),
                        Action::Logs,
                    ));
                if p.logs {
                    body = body.push(small(
                        "Review logs for secrets that filtering may miss.".into(),
                    ))
                }
            }
            if p.omitted > 0 {
                body = body.push(small(format!(
                    "Showing 11 containers, most severe first. {} omitted.",
                    p.omitted
                )));
            }
            if p.file.is_none() && p.sources.is_empty() && p.error.is_none() {
                body = body.push(small(
                    "No container data available for this selection.".into(),
                ));
            }
            for (q, a) in &p.history {
                body = body
                    .push(title(q.clone()))
                    .push(crate::assistant_markdown::view(
                        a,
                        |s| action(Action::Copy(s)),
                        |i| action(Action::Open(i)),
                        |s| action(Action::Review(s)),
                    ));
            }
            if let Some(next) = &p.review
                && let Some(block) = &p.block
            {
                let before = block.yaml.lines().collect::<Vec<_>>();
                let after = next.lines().collect::<Vec<_>>();
                let start = before
                    .iter()
                    .zip(&after)
                    .take_while(|(a, b)| a == b)
                    .count();
                let end = before[start..]
                    .iter()
                    .rev()
                    .zip(after[start..].iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                body = body.push(title(format!("Review · {}", block.name)));
                for line in &before[start..before.len() - end] {
                    body = body.push(
                        small(format!("- {line}"))
                            .font(crate::font_code())
                            .color(color(T.text.error)),
                    )
                }
                for line in &after[start..after.len() - end] {
                    body = body.push(
                        small(format!("+ {line}"))
                            .font(crate::font_code())
                            .color(color(T.status.ok)),
                    )
                }
                body = body.push(row![
                    button(text("Apply in editor").size(T.fonts.log_size))
                        .style(primary_button_style)
                        .on_press_maybe(
                            (!self.is_read_only() && block.writable)
                                .then_some(action(Action::Apply))
                        ),
                    link("Discard".into(), Action::Discard)
                ]);
            } else if let Some(yaml) = &p.proposal
                && !busy
            {
                body = body.push(link(
                    "Review proposed change".into(),
                    Action::Review(yaml.clone()),
                ));
            }
            if p.snapshot {
                body = body.push(small(
                    "Using the approved snapshot after a streaming error.".into(),
                ));
            }
            if !p.reads.is_empty() {
                body = body.push(link(
                    format!(
                        "{} {} evidence reads",
                        if p.show_reads { "▾" } else { "▸" },
                        p.reads.len()
                    ),
                    Action::Reads,
                ));
                if p.show_reads {
                    for &i in &p.reads {
                        if let Some(s) = p.sources.get(i) {
                            body = body.push(link(format!("[{i}] {} ↗", s.label), Action::Open(i)))
                        }
                    }
                }
            }
            if busy {
                body =
                    body.push(title("Investigating…".into()))
                        .push(crate::assistant_markdown::view(
                            &p.partial,
                            |s| action(Action::Copy(s)),
                            |i| action(Action::Open(i)),
                            |s| action(Action::Review(s)),
                        ))
            }
            if let Some(e) = &p.error {
                body = body.push(small(e.clone()).color(color(T.text.error)))
            }
            if !p.sources.is_empty() {
                body = body.push(link(
                    format!(
                        "{} {} sources",
                        if p.preview { "▾" } else { "▸" },
                        p.sources.len()
                    ),
                    Action::Preview,
                ));
            }
            if p.preview {
                for (i, s) in p.sources.iter().enumerate() {
                    body = body
                        .push(link(format!("[{i}] {} ↗", s.label), Action::Open(i)))
                        .push(small(s.detail.clone()));
                }
            }
            if p.file.is_none() && !p.history.is_empty() && !busy {
                for s in &p.sources {
                    if s.label.ends_with(" · container")
                        && self.has_definition(&s.target)
                        && self
                            .diagnostics
                            .for_resource(&s.target)
                            .iter()
                            .any(|f| f.kind == FindingKind::OomKilled)
                    {
                        body = body.push(
                            button(small(format!(
                                "Review memory limit · {}",
                                s.label.trim_end_matches(" · container")
                            )))
                            .style(secondary_button_style)
                            .on_press(Message::ShowDefinition(s.target.clone())),
                        );
                    }
                }
                body = body.push(link("Recheck recovery".into(), Action::Verify));
            }
            if busy {
                footer = footer.push(link("Stop".into(), Action::Cancel))
            } else {
                let send = action(Action::Send);
                footer = footer
                    .push(
                        text_input("Ask a follow-up…", &p.input)
                            .size(T.fonts.ui_size)
                            .padding(2. * U)
                            .style(crate::filter_style)
                            .on_input(|s| action(Action::Input(s)))
                            .on_submit(send.clone()),
                    )
                    .push(
                        button(
                            text(if p.approved {
                                "Send"
                            } else if settings.config.fake {
                                "Investigate"
                            } else {
                                "Approve and investigate"
                            })
                            .size(T.fonts.ui_size),
                        )
                        .style(primary_button_style)
                        .on_press_maybe(
                            (!p.input.trim().is_empty()
                                && (!p.sources.is_empty() || p.file.is_some()))
                            .then_some(send),
                        ),
                    );
            }
        } else {
            body = body
                .push(title("Investigate a resource".into()))
                .push(small(
                "Choose a stack, service or container in Services, or start from Logs or Problems."
                    .into(),
            ));
            if let Some(s) = self
                .selected
                .as_ref()
                .filter(|id| {
                    matches!(
                        id.kind,
                        ResourceKind::Container
                            | ResourceKind::ComposeService
                            | ResourceKind::ComposeProject
                    )
                })
                .and_then(|id| self.store.get(id))
            {
                body = body.push(link(format!("Investigate {}", s.name), Action::Begin))
            }
        }
        container(column![
            scrollable(container(body).padding(3. * U).width(Fill)).height(Fill),
            h_divider(),
            container(footer).padding(3. * U).width(Fill)
        ])
        .width(Fill)
        .height(Fill)
        .style(|_| container::Style::default().background(color(T.bg.panel)))
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend};
    #[test]
    fn finding_requires_review_and_cancellation_invalidates_results() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (mut shell, _) = Shell::boot(store, backend.id(), None, None);
        shell.assistant.settings = Some(Settings::new(dockyard_assistant::Config {
            fake: true,
            ..Default::default()
        }));
        shell.selected = backend
            .data()
            .resources
            .iter()
            .find(|r| r.name == "dev-stack-worker-1")
            .map(|r| r.id.clone());
        let _ = shell.begin_investigation(Some(FindingKind::RestartLoop));
        assert!(shell.assistant_selected && !shell.assistant.approved);
        assert!(
            shell
                .assistant
                .sources
                .iter()
                .any(|s| s.label.contains("redis"))
        );
        let _ = shell.assistant_update(Action::Related);
        assert!(
            shell
                .assistant
                .sources
                .iter()
                .all(|s| Some(&s.target) == shell.selected.as_ref())
        );
        let _task = shell.assistant_update(Action::Send);
        let generation = shell.assistant.generation;
        assert!(shell.assistant.running.is_some());
        let _ = shell.assistant_update(Action::Cancel);
        let _ = shell.assistant_update(Action::Done(generation, Ok("stale".into())));
        assert!(shell.assistant.history.is_empty());
    }

    #[test]
    fn stack_service_log_and_file_keep_distinct_scope() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let worker = backend
            .data()
            .resources
            .iter()
            .find(|r| r.name == "dev-stack-worker-1")
            .unwrap();
        let service = worker.parent.clone().unwrap();
        let project = store.get(&service).unwrap().parent.unwrap();
        let (mut shell, _) = Shell::boot(store.clone(), backend.id(), None, None);
        let _ = shell.investigate_target(Some(project), None);
        assert!(
            shell
                .assistant
                .sources
                .iter()
                .any(|s| s.label.contains("redis"))
        );
        let _ = shell.investigate_target(Some(service), None);
        assert!(!shell.assistant.sources.is_empty());
        assert!(
            shell
                .assistant
                .sources
                .iter()
                .all(|s| s.target == worker.id)
        );
        let line = backend
            .data()
            .logs
            .iter()
            .find(|l| l.resource == worker.id)
            .unwrap()
            .line
            .clone();
        store.apply(BackendEvent::Log(worker.id.clone(), line.clone()));
        let seq = store.logs_after(&worker.id, 0).lines[0].0;
        for _ in 0..35 {
            store.apply(BackendEvent::Log(worker.id.clone(), line.clone()));
        }
        let _ = shell.explain_log(worker.id.clone(), seq);
        assert_eq!(shell.assistant.sources[0].log, Some(seq));
        assert_eq!(
            shell
                .assistant
                .sources
                .iter()
                .filter(|s| s.log.is_some())
                .count(),
            1
        );
        let _ = shell.explain_file("password=secret".into());
        assert!(!shell.assistant.file.as_ref().unwrap().contains("secret"));
        assert!(shell.assistant.sources.is_empty() && !shell.assistant.approved);
    }

    #[test]
    fn diagnostic_supplies_service_without_credentials_and_review_preserves_siblings() {
        let store = Store::new(Default::default());
        let backend = BackendId("test".into());
        let (mut shell, _) = Shell::boot(store, backend, None, None);
        let yaml = "services:\n  app:\n    image: shop/app:2\n    ports: [\"8443:9000\"]\n    restart: unless-stopped\n    environment:\n      SECRET: do-not-share\n  other:\n    image: unrelated:3\n";
        let mut doc = editor::Editor::compose(
            "compose.yml",
            yaml,
            vec![Arc::new(dockyard_compose::Services::new(
                Some("demo".into()),
                None,
            ))],
        );
        doc.refresh(&shell.store, &shell.backend);
        let (_, issues) = doc.issues().unwrap();
        let (index, (_, msg)) = issues
            .into_iter()
            .enumerate()
            .find(|(_, (_, m))| m.contains("Published service"))
            .unwrap();
        shell.editor = Some(doc);
        let _ = shell.explain_diagnostic(index, msg);
        let first = &shell.assistant.sources[0];
        assert!(
            first.detail.contains("shop/app:2") && first.detail.contains("8443:9000"),
            "{}",
            first.detail
        );
        assert!(!first.detail.contains("do-not-share") && !first.detail.contains("unrelated"));
        let _ = shell.assistant_update(Action::Review("healthcheck:\n  test: [CMD, true]".into()));
        assert!(
            shell.assistant.review.is_some(),
            "{:?}",
            shell.assistant.error
        );
        let _ = shell.assistant_update(Action::Apply);
        let text = shell.editor.as_ref().unwrap().active_text();
        assert!(
            text.contains("healthcheck:")
                && text.contains("do-not-share")
                && text.contains("unrelated:3")
        );
        let _ = shell.update(Message::Editor(editor::Message::Undo));
        assert_eq!(shell.editor.as_ref().unwrap().active_text(), yaml);
        let _ = shell.assistant_update(Action::Review("mem_limit: 256m".into()));
        let _ = shell.update(Message::Editor(editor::Message::HoverReplace(
            0..0,
            "# unsaved edit\n".into(),
        )));
        let _ = shell.assistant_update(Action::Apply);
        assert!(
            shell
                .assistant
                .error
                .as_deref()
                .is_some_and(|e| e.contains("document changed"))
        );
        assert_eq!(
            shell.editor.as_ref().unwrap().active_text(),
            format!("# unsaved edit\n{yaml}")
        );
    }
}
