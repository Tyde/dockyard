use anyhow::{Result, bail};
use std::{ffi::OsString, path::PathBuf};

pub struct Options {
    pub fake: bool,
    pub compose: Option<PathBuf>,
    pub project_name: Option<String>,
}

/// Parse command-line arguments, excluding argv[0].
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Options> {
    let mut fake = false;
    let mut compose = None;
    let mut project_name = None;
    let mut args = args.into_iter();

    while let Some(arg) = args.next() {
        if arg == "--fake" {
            if fake {
                bail!("duplicate option --fake");
            }
            fake = true;
        } else if arg == "--compose" {
            if compose.is_some() {
                bail!("duplicate option --compose");
            }
            let value = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("--compose requires a file path"))?;
            if value.is_empty() || is_flag(&value) {
                bail!("--compose requires a file path");
            }
            compose = Some(PathBuf::from(value));
        } else if arg == "--project-name" {
            if project_name.is_some() {
                bail!("duplicate option --project-name");
            }
            let value = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("--project-name requires a name"))?;
            if is_flag(&value) {
                bail!("--project-name requires a name");
            }
            let value = value
                .into_string()
                .map_err(|_| anyhow::anyhow!("project name must be valid UTF-8"))?;
            if !valid_project_name(&value) {
                bail!("invalid Compose project name {value:?}");
            }
            project_name = Some(value);
        } else {
            bail!("unknown argument {:?}", arg);
        }
    }

    if project_name.is_some() && compose.is_none() {
        bail!("--project-name requires --compose");
    }

    Ok(Options {
        fake,
        compose,
        project_name,
    })
}

fn is_flag(value: &OsString) -> bool {
    value.to_string_lossy().starts_with("--")
}

fn valid_project_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::{Options, parse};
    use std::{ffi::OsString, path::PathBuf};

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_fake_and_compose_options_in_any_order() {
        let Options {
            fake,
            compose,
            project_name,
        } = parse(args(&[
            "--project-name",
            "web_stack-2",
            "--fake",
            "--compose",
            "compose.yaml",
        ]))
        .unwrap();
        assert!(fake);
        assert_eq!(compose, Some(PathBuf::from("compose.yaml")));
        assert_eq!(project_name.as_deref(), Some("web_stack-2"));
    }

    #[test]
    fn defaults_to_docker_without_compose() {
        let options = parse(args(&[])).unwrap();
        assert!(!options.fake);
        assert_eq!(options.compose, None);
        assert_eq!(options.project_name, None);
    }

    #[test]
    fn requires_compose_for_project_name() {
        assert!(parse(args(&["--project-name", "demo"])).is_err());
    }

    #[test]
    fn rejects_invalid_names_unknown_flags_and_duplicates() {
        for name in ["", "Upper", "-start", "has space", "å"] {
            assert!(parse(args(&["--compose", "x.yml", "--project-name", name])).is_err());
        }
        assert!(parse(args(&["--wat"])).is_err());
        assert!(parse(args(&["--fake", "--fake"])).is_err());
        assert!(parse(args(&["--compose", "a", "--compose", "b"])).is_err());
        assert!(
            parse(args(&[
                "--project-name",
                "a",
                "--compose",
                "x",
                "--project-name",
                "b"
            ]))
            .is_err()
        );
    }

    #[test]
    fn rejects_missing_or_flag_like_values() {
        assert!(parse(args(&["--compose"])).is_err());
        assert!(parse(args(&["--compose", "--fake"])).is_err());
        assert!(parse(args(&["--project-name"])).is_err());
        assert!(parse(args(&["--project-name", "--fake"])).is_err());
    }
}
