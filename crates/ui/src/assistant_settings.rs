//! Settings for the assistant endpoint.
use crate::{T, color, font_ui_semibold, primary_button_style, secondary_button_style};
use iced::widget::{button, column, container, row, text, text_input};
use iced::{Element, Fill, Task};

#[derive(Clone)]
pub enum Message {
    BaseUrl(String),
    Model(String),
    ApiKey(String),
    Test,
    Discover,
    Discovered(Result<Vec<String>, String>),
    TestFinished(Result<(), String>),
    Save,
    Close,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BaseUrl(_) => "BaseUrl",
            Self::Model(_) => "Model",
            Self::ApiKey(_) => "ApiKey([redacted])",
            Self::Test => "Test",
            Self::Discover => "Discover",
            Self::Discovered(_) => "Discovered",
            Self::TestFinished(_) => "TestFinished",
            Self::Save => "Save",
            Self::Close => "Close",
        })
    }
}

pub struct Settings {
    pub config: dockyard_assistant::Config,
    status: Option<String>,
    testing: bool,
    models: Vec<String>,
}

impl Settings {
    pub fn new(mut config: dockyard_assistant::Config) -> Self {
        if config.base_url.is_empty()
            && config.api_key.is_empty()
            && !config.fake
            && let Some(dir) = dockyard_core::default_config_dir()
            && let Ok(bytes) = std::fs::read(dir.join("assistant.json"))
            && let Ok(saved) = serde_json::from_slice::<serde_json::Value>(&bytes)
        {
            if let Some(value) = saved.get("base_url").and_then(|v| v.as_str()) {
                config.base_url = value.to_owned();
                #[cfg(target_os = "macos")]
                if !value.is_empty()
                    && let Ok(key) = security_framework::passwords::get_generic_password(
                        "Dockyard Assistant",
                        value,
                    )
                {
                    config.api_key = String::from_utf8(key).unwrap_or_default();
                }
            }
            if let Some(value) = saved.get("model").and_then(|v| v.as_str()) {
                config.model = value.to_owned();
            }
        }
        Self {
            config,
            status: None,
            testing: false,
            models: Vec::new(),
        }
    }

    fn valid_endpoint(&self) -> bool {
        let Ok(url) = url::Url::parse(&self.config.base_url) else {
            return false;
        };
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        (url.scheme() == "https" || (url.scheme() == "http" && local))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }

    pub fn valid(&self) -> bool {
        self.valid_endpoint() && !self.config.model.trim().is_empty()
    }

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::BaseUrl(v) => {
                if self.config.base_url != v {
                    self.config.api_key.clear();
                    self.models.clear();
                }
                self.config.base_url = v;
                self.status = None;
            }
            Message::Model(v) => {
                self.config.model = v;
                self.status = None;
            }
            Message::ApiKey(v) => {
                self.config.api_key = v;
                self.status = None;
            }
            Message::Discover if self.valid_endpoint() && !self.testing => {
                self.testing = true;
                let config = self.config.clone();
                return Task::perform(
                    async move {
                        let client = reqwest::Client::builder()
                            .redirect(reqwest::redirect::Policy::none())
                            .timeout(std::time::Duration::from_secs(20))
                            .build()
                            .map_err(|_| "Could not initialize connection".to_string())?;
                        let endpoint = format!("{}/models", config.base_url.trim_end_matches('/'));
                        let mut request = client.get(endpoint);
                        if !config.api_key.is_empty() {
                            request = request.bearer_auth(config.api_key);
                        }
                        let response = request
                            .send()
                            .await
                            .map_err(|_| "Model discovery failed".to_string())?
                            .error_for_status()
                            .map_err(|_| "Model discovery failed".to_string())?;
                        let data: serde_json::Value = response
                            .json()
                            .await
                            .map_err(|_| "Invalid model list".to_string())?;
                        Ok(data
                            .get("data")
                            .and_then(|v| v.as_array())
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(|v| v.get("id").and_then(|v| v.as_str()))
                                    .take(100)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default())
                    },
                    Message::Discovered,
                );
            }
            Message::Discovered(result) => {
                self.testing = false;
                match result {
                    Ok(models) => {
                        self.status = Some(format!("Found {} models.", models.len()));
                        self.models = models;
                    }
                    Err(error) => self.status = Some(error),
                }
            }
            Message::Test if self.valid() && !self.testing => {
                self.testing = true;
                let config = self.config.clone();
                return Task::perform(
                    async move {
                        let provider = rig::providers::openai::OpenAIConfig::new(config.api_key)
                            .with_base_url(config.base_url)
                            .client();
                        let agent = rig::AgentBuilder::new(provider.chat(config.model)).build();
                        match tokio::time::timeout(
                            std::time::Duration::from_secs(20),
                            agent.prompt("Reply with OK.").max_turns(1),
                        )
                        .await
                        {
                            Ok(Ok(_)) => Ok(()),
                            Ok(Err(_)) => {
                                Err("Connection failed. Check the endpoint, model and API key."
                                    .into())
                            }
                            Err(_) => Err("Connection timed out.".into()),
                        }
                    },
                    Message::TestFinished,
                );
            }
            Message::TestFinished(result) => {
                self.testing = false;
                self.status = Some(
                    result
                        .err()
                        .unwrap_or_else(|| "Connection successful.".into()),
                );
            }
            Message::Save if self.valid() => {
                self.status = Some(match save_config(&self.config) {
                    Ok(()) => save_key(&self.config),
                    Err(_) => {
                        "Could not save settings. The API key remains available for this session."
                            .into()
                    }
                });
            }
            Message::Discover | Message::Test | Message::Save => {
                self.status =
                    Some("Enter a model and an HTTPS URL, or an HTTP loopback URL.".into())
            }
            Message::Close => {}
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let field = |label: &'static str| {
            text(label)
                .size(T.fonts.log_size)
                .color(color(T.text.secondary))
        };
        let mut content = column![
            text("Assistant settings")
                .font(font_ui_semibold())
                .size(T.fonts.ui_size),
            field("OpenAI-compatible base URL"),
            text_input("http://localhost:11434/v1", &self.config.base_url)
                .style(crate::filter_style)
                .size(T.fonts.ui_size)
                .padding(2. * T.sizes.unit)
                .on_input(Message::BaseUrl),
            field("Model"),
            text_input("Model name", &self.config.model)
                .style(crate::filter_style)
                .size(T.fonts.ui_size)
                .padding(2. * T.sizes.unit)
                .on_input(Message::Model),
            field(if cfg!(target_os = "macos") {
                "API key · Save uses Keychain"
            } else {
                "API key · session only"
            }),
            text_input("Optional API key", &self.config.api_key)
                .secure(true)
                .style(crate::filter_style)
                .size(T.fonts.ui_size)
                .padding(2. * T.sizes.unit)
                .on_input(Message::ApiKey),
            row![
                button(
                    text(if self.testing {
                        "Testing…"
                    } else {
                        "Test connection"
                    })
                    .size(T.fonts.log_size)
                )
                .style(secondary_button_style)
                .on_press_maybe((self.valid() && !self.testing).then_some(Message::Test)),
                button(text("Discover models").size(T.fonts.log_size))
                    .style(secondary_button_style)
                    .on_press_maybe(
                        (self.valid_endpoint() && !self.testing).then_some(Message::Discover)
                    ),
            ]
            .spacing(2. * T.sizes.unit),
            row![
                button(text("Save").size(T.fonts.log_size))
                    .style(primary_button_style)
                    .on_press_maybe(self.valid().then_some(Message::Save)),
                button(text("Close").size(T.fonts.log_size))
                    .style(secondary_button_style)
                    .on_press(Message::Close),
            ]
            .spacing(T.sizes.unit * 2.),
        ]
        .spacing(T.sizes.unit * 2.)
        .width(Fill);
        for model in &self.models {
            content = content.push(
                button(text(model).size(T.fonts.log_size))
                    .style(secondary_button_style)
                    .on_press(Message::Model(model.clone())),
            );
        }
        if let Some(status) = &self.status {
            content = content.push(text(status).size(T.fonts.log_size));
        }
        iced::widget::scrollable(container(content).padding(T.sizes.unit * 3.).width(Fill))
            .height(Fill)
            .into()
    }
}

fn save_config(config: &dockyard_assistant::Config) -> std::io::Result<()> {
    let dir = dockyard_core::default_config_dir()
        .ok_or_else(|| std::io::Error::other("No configuration directory"))?;
    std::fs::create_dir_all(&dir)?;
    let contents = serde_json::json!({"base_url": config.base_url, "model": config.model});
    std::fs::write(
        dir.join("assistant.json"),
        serde_json::to_vec_pretty(&contents)?,
    )
}

#[cfg(target_os = "macos")]
fn save_key(c: &dockyard_assistant::Config) -> String {
    use security_framework::passwords::*;
    let result = if c.api_key.is_empty() {
        delete_generic_password("Dockyard Assistant", &c.base_url)
    } else {
        set_generic_password("Dockyard Assistant", &c.base_url, c.api_key.as_bytes())
    };
    match result {
        Ok(()) => "Settings saved.".into(),
        Err(e) if c.api_key.is_empty() && e.code() == -25300 => "Settings saved.".into(),
        Err(_) => {
            "Endpoint saved. Keychain update failed. The current key applies to this session."
                .into()
        }
    }
}
#[cfg(not(target_os = "macos"))]
fn save_key(_: &dockyard_assistant::Config) -> String {
    "Settings saved. Key is session only.".into()
}
