//! Document history and syntax analysis, independent of the window toolkit.
mod history;
mod syntax;

pub use history::History;
pub use syntax::{Language, Syntax, Token};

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
