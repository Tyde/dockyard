//! Image update suggestion advisor combining registry tag metadata and vulnerability findings.

use dockyard_core::{ImageUpdateSuggestion, Vulnerability};
use dockyard_editor::{ImageQuery, ImageUpdateInfo, ImageUpdateStatus, TagCategory};

pub fn suggest_update(
    image_ref: &str,
    info: &ImageUpdateInfo,
    vulns: &[Vulnerability],
) -> (Option<ImageUpdateSuggestion>, Option<String>) {
    let query = ImageQuery {
        image_ref: image_ref.to_owned(),
        value_range: 0..image_ref.len(),
        quote: None,
        editable: false,
        env_target: None,
        local_context: None,
    };
    let total = vulns.len();
    let fixable = vulns.iter().filter(|v| v.fixed_version.is_some()).count();

    match info.status {
        ImageUpdateStatus::UpdateAvailable => {
            let Some(suggested_tag) = info
                .recommended
                .as_ref()
                .or_else(|| info.newer_versions.first())
                .cloned()
            else {
                return (None, None);
            };
            let suggested_ref = query.unquoted_ref_for_tag(&suggested_tag);
            let major_tag = find_higher_major_tag(info, &suggested_tag);
            let reason = if info.remote_tag.is_some() {
                let running = info.closest_version.as_ref().map(|c| {
                    if c.kind == dockyard_editor::VersionMatchKind::BuildDate {
                        format!("~{}", c.tag)
                    } else {
                        c.tag.clone()
                    }
                });
                match (running, total > 0 && fixable > 0) {
                    (Some(run), true) => format!(
                        "Newer :latest available (running {run} → {suggested_tag}; {fixable} of {total} vulnerabilities have upstream fixes)"
                    ),
                    (Some(run), false) => format!(
                        "Newer :latest available (running {run} → {suggested_tag}); pin an explicit version"
                    ),
                    (None, true) => format!(
                        "Newer :latest available (→ {suggested_tag}); {fixable} of {total} vulnerabilities have upstream fixes"
                    ),
                    (None, false) => format!(
                        "Newer :latest available (→ {suggested_tag}); pin an explicit version"
                    ),
                }
            } else if total > 0 && fixable > 0 {
                format!(
                    "Newer tag on this track; {fixable} of {total} vulnerabilities have upstream fixes"
                )
            } else if total > 0 {
                format!("Newer release on this track ({total} advisories reported)")
            } else {
                "Newer version available on this track".to_owned()
            };
            (
                Some(ImageUpdateSuggestion {
                    current_ref: image_ref.to_owned(),
                    current_tag: info.current_tag.clone(),
                    suggested_tag,
                    suggested_ref,
                    major_tag,
                    reason,
                }),
                None,
            )
        }
        ImageUpdateStatus::MutableTag => {
            let Some(suggested_tag) = info.newer_versions.first().cloned() else {
                return (
                    None,
                    Some(
                        "Mutable :latest tag; pin a specific version tag for reproducible updates."
                            .into(),
                    ),
                );
            };
            let suggested_ref = query.unquoted_ref_for_tag(&suggested_tag);
            let reason = if total > 0 {
                format!(
                    "Pin to explicit version {suggested_tag} (replaces mutable :{}; {total} advisories found)",
                    info.current_tag
                )
            } else {
                format!(
                    "Pin explicit version {suggested_tag} instead of mutable :{}",
                    info.current_tag
                )
            };
            (
                Some(ImageUpdateSuggestion {
                    current_ref: image_ref.to_owned(),
                    current_tag: info.current_tag.clone(),
                    suggested_tag,
                    suggested_ref,
                    major_tag: None,
                    reason,
                }),
                None,
            )
        }
        ImageUpdateStatus::UpToDate => {
            if info.remote_tag.is_some()
                && info.current_tag.eq_ignore_ascii_case("latest")
                && let Some(tag) = info.recommended.clone()
            {
                let suggested_ref = query.unquoted_ref_for_tag(&tag);
                let reason = format!(
                    "Running container matches remote :latest ({tag}); pin for reproducible deploys"
                );
                return (
                    Some(ImageUpdateSuggestion {
                        current_ref: image_ref.to_owned(),
                        current_tag: info.current_tag.clone(),
                        suggested_tag: tag,
                        suggested_ref,
                        major_tag: None,
                        reason,
                    }),
                    None,
                );
            }
            if let Some(major_tag) = find_any_newer_tag(info) {
                let suggested_ref = query.unquoted_ref_for_tag(&major_tag);
                let reason = if total > 0 {
                    format!(
                        "On newest patch for :{}; newer major release {major_tag} is available",
                        info.current_tag
                    )
                } else {
                    format!("Newer major release {major_tag} is available")
                };
                return (
                    Some(ImageUpdateSuggestion {
                        current_ref: image_ref.to_owned(),
                        current_tag: info.current_tag.clone(),
                        suggested_tag: major_tag,
                        suggested_ref,
                        major_tag: None,
                        reason,
                    }),
                    None,
                );
            }
            let note = (total > 0).then(|| {
                "Already on newest matching tag for this track; pull to refresh base image patches."
                    .to_owned()
            });
            (None, note)
        }
        ImageUpdateStatus::Loading | ImageUpdateStatus::Unavailable => (None, info.note.clone()),
    }
}

fn find_higher_major_tag(info: &ImageUpdateInfo, recommended: &str) -> Option<String> {
    let rec_major = info
        .all_tags
        .iter()
        .find(|e| e.tag == recommended)
        .and_then(|e| e.major)
        .or_else(|| leading_major(&info.current_tag));
    let mut best: Option<(u64, &str)> = None;
    for entry in &info.all_tags {
        if entry.category == TagCategory::Prerelease || entry.category == TagCategory::Channel {
            continue;
        }
        if let Some(m) = entry.major
            && rec_major.is_some_and(|rm| m > rm)
            && best.is_none_or(|(bm, _)| m > bm)
        {
            best = Some((m, entry.tag.as_str()));
        }
    }
    if let Some((_, tag)) = best {
        return Some(tag.to_owned());
    }
    info.newer_versions
        .iter()
        .find(|t| *t != recommended && leading_major(t) > rec_major)
        .cloned()
}

fn find_any_newer_tag(info: &ImageUpdateInfo) -> Option<String> {
    info.all_tags
        .iter()
        .find(|e| e.category == TagCategory::Newer)
        .map(|e| e.tag.clone())
        .or_else(|| info.newer_versions.first().cloned())
}

fn leading_major(tag: &str) -> Option<u64> {
    let stripped = tag.strip_prefix('v').unwrap_or(tag);
    let end = stripped
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(stripped.len());
    stripped[..end].parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::VulnSeverity;
    use dockyard_editor::ImageTagEntry;

    fn sample_vuln(fixed: Option<&str>) -> Vulnerability {
        Vulnerability {
            id: "CVE-2025-1094".into(),
            aliases: Vec::new(),
            severity: VulnSeverity::High,
            cvss: Some(8.1),
            package: "openssl".into(),
            installed_version: "3.3.0-r0".into(),
            fixed_version: fixed.map(str::to_owned),
            summary: "test".into(),
            url: None,
        }
    }

    #[test]
    fn suggests_same_major_and_tracks_higher_major() {
        let info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpdateAvailable,
            registry: "docker.io".into(),
            repository: "postgres".into(),
            current_tag: "16-alpine".into(),
            recommended: Some("16.8-alpine".into()),
            newer_versions: vec!["16.8-alpine".into(), "17.4-alpine".into()],
            all_tags: vec![
                ImageTagEntry {
                    tag: "17.4-alpine".into(),
                    category: TagCategory::Newer,
                    variant: Some("alpine".into()),
                    major: Some(17),
                    updated: None,
                    size_bytes: None,
                },
                ImageTagEntry {
                    tag: "16.8-alpine".into(),
                    category: TagCategory::Recommended,
                    variant: Some("alpine".into()),
                    major: Some(16),
                    updated: None,
                    size_bytes: None,
                },
            ],
            closest_version: None,
            remote_tag: None,
            note: None,
        };
        let (suggestion, note) = suggest_update(
            "postgres:16-alpine",
            &info,
            &[sample_vuln(Some("3.3.2-r0")), sample_vuln(None)],
        );
        let s = suggestion.unwrap();
        assert_eq!(s.suggested_tag, "16.8-alpine");
        assert_eq!(s.suggested_ref, "postgres:16.8-alpine");
        assert_eq!(s.major_tag.as_deref(), Some("17.4-alpine"));
        assert!(s.reason.contains("1 of 2"));
        assert!(note.is_none());
    }

    #[test]
    fn suggests_pinning_mutable_latest_and_preserves_custom_registry_port() {
        let info = ImageUpdateInfo {
            status: ImageUpdateStatus::MutableTag,
            registry: "localhost:5000".into(),
            repository: "org/app".into(),
            current_tag: "latest".into(),
            recommended: None,
            newer_versions: vec!["2.4.1".into()],
            all_tags: Vec::new(),
            closest_version: None,
            remote_tag: None,
            note: None,
        };
        let (suggestion, _) = suggest_update("localhost:5000/org/app:latest", &info, &[]);
        let s = suggestion.unwrap();
        assert_eq!(s.suggested_ref, "localhost:5000/org/app:2.4.1");
        assert!(s.reason.contains("Pin explicit version"));
    }

    #[test]
    fn up_to_date_with_vulns_emits_pull_note_when_no_newer_tag() {
        let info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpToDate,
            registry: "docker.io".into(),
            repository: "redis".into(),
            current_tag: "7.4.3".into(),
            recommended: None,
            newer_versions: Vec::new(),
            all_tags: Vec::new(),
            closest_version: None,
            remote_tag: None,
            note: None,
        };
        let (suggestion, note) = suggest_update("redis:7.4.3", &info, &[sample_vuln(None)]);
        assert!(suggestion.is_none());
        assert!(note.unwrap().contains("newest matching tag"));
    }

    #[test]
    fn suggests_latest_update_with_running_closest_version_and_remote_tag() {
        use dockyard_editor::{ClosestVersion, RemoteTagStatus, VersionMatchKind};

        let info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpdateAvailable,
            registry: "ghcr.io".into(),
            repository: "org/app".into(),
            current_tag: "latest".into(),
            recommended: Some("v1.4.0".into()),
            newer_versions: vec!["v1.4.0".into()],
            all_tags: Vec::new(),
            closest_version: Some(ClosestVersion {
                tag: "v1.2.0".into(),
                kind: VersionMatchKind::BuildDate,
                reason: "Built 3d before running image".into(),
                previous: None,
                next: Some("v1.3.0".into()),
                image_created: None,
                revision: None,
            }),
            remote_tag: Some(RemoteTagStatus {
                tag: "latest".into(),
                remote_digest: Some("sha256:new".into()),
                remote_updated: None,
                remote_version: Some("v1.4.0".into()),
                update_available: Some(true),
            }),
            note: None,
        };
        let (suggestion, _) = suggest_update("ghcr.io/org/app:latest", &info, &[]);
        let s = suggestion.unwrap();
        assert_eq!(s.suggested_tag, "v1.4.0");
        assert_eq!(s.suggested_ref, "ghcr.io/org/app:v1.4.0");
        assert!(s.reason.contains("~v1.2.0"));
        assert!(s.reason.contains("v1.4.0"));
    }
}
