//! Preferences read by widgets that cannot reach the shell (confirmation rules, editor and
//! registry gates). The shell calls [`apply`] whenever settings change.
//!
//! Stored per thread: all widget state lives on the UI thread, and tests run one per thread,
//! so each test sees only the preferences it sets.

use std::cell::Cell;

use dockyard_core::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Prefs {
    indent: usize,
    yaml_lsp: bool,
    registry_lookups: bool,
    confirm_destructive: bool,
    typed_confirm_on_production: bool,
}

impl Prefs {
    const DEFAULT: Self = Self {
        indent: 2,
        yaml_lsp: true,
        registry_lookups: true,
        confirm_destructive: true,
        typed_confirm_on_production: true,
    };
}

thread_local! {
    static PREFS: Cell<Prefs> = const { Cell::new(Prefs::DEFAULT) };
}

fn get() -> Prefs {
    PREFS.with(Cell::get)
}

/// Copies the preferences the widgets read from `settings`.
pub(crate) fn apply(settings: &Settings) {
    PREFS.with(|cell| {
        cell.set(Prefs {
            indent: usize::from(settings.editor.indent.clamp(1, 8)),
            yaml_lsp: settings.editor.yaml_lsp,
            registry_lookups: settings.editor.registry_lookups,
            confirm_destructive: settings.safety.confirm_destructive,
            typed_confirm_on_production: settings.safety.typed_confirm_on_production,
        })
    });
}

/// Spaces inserted by the Tab key in the editor.
pub(crate) fn indent() -> usize {
    get().indent
}

/// Whether the YAML language server may start.
pub(crate) fn yaml_lsp() -> bool {
    get().yaml_lsp
}

/// Whether image hover tooltips and tag overviews may query registries.
pub(crate) fn registry_lookups() -> bool {
    get().registry_lookups
}

/// Whether confirmation is shown for non-destructive lifecycle actions (Start, Stop, Restart,
/// Pause, Unpause). Remove, prune, volume deletion and Compose Down always confirm.
pub(crate) fn confirm_destructive() -> bool {
    get().confirm_destructive
}

/// Whether Production hosts require typing a name before confirming.
pub(crate) fn typed_confirm_on_production() -> bool {
    get().typed_confirm_on_production
}

/// Whether an action asks first. `skippable` marks non-destructive actions that the
/// `confirm_destructive` preference may skip. Production always asks.
pub(crate) fn needs_confirmation(production: bool, skippable: bool) -> bool {
    production || !skippable || confirm_destructive()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_core_settings_and_apply_copies_values() {
        assert_eq!(get(), Prefs::DEFAULT);
        assert_eq!(indent(), Settings::default().editor.indent as usize);
        let mut settings = Settings::default();
        settings.editor.indent = 4;
        settings.editor.yaml_lsp = false;
        settings.editor.registry_lookups = false;
        settings.safety.confirm_destructive = false;
        settings.safety.typed_confirm_on_production = false;
        apply(&settings);
        assert_eq!(indent(), 4);
        assert!(!yaml_lsp());
        assert!(!registry_lookups());
        assert!(!confirm_destructive());
        assert!(!typed_confirm_on_production());
    }

    #[test]
    fn production_always_confirms_lifecycle_actions() {
        let mut settings = Settings::default();
        settings.safety.confirm_destructive = false;
        apply(&settings);
        assert!(!needs_confirmation(false, true));
        assert!(needs_confirmation(true, true));
        assert!(needs_confirmation(false, false));
    }
}
