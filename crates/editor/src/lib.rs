//! Document history and syntax analysis, independent of the window toolkit.
mod extensions;
mod history;
mod hover;
pub mod lsp;
mod syntax;

pub use extensions::*;
pub use history::History;
pub use hover::*;
pub use syntax::{Language, Mapping, Syntax, Token, YamlLocation, YamlPart};

/// Embedded examples for the demo workspace. No file or daemon access.
pub const EXAMPLES: [(&str, Language, &str); 2] = [
    (
        "docker-compose.yml",
        Language::Yaml,
        include_str!("../fixtures/docker-compose.yml"),
    ),
    (
        "api/Dockerfile",
        Language::Dockerfile,
        include_str!("../fixtures/api/Dockerfile"),
    ),
];
