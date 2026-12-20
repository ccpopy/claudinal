use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallation {
    pub path: String,
    pub version: Option<String>,
    pub runnable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallations {
    pub selected_path: Option<String>,
    pub environment_locked: bool,
    pub installations: Vec<CliInstallation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Supported,
    Unsupported,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliCapabilities {
    pub executable_path: String,
    pub resolved_version: String,
    pub install_kind: String,
    pub fingerprint: String,
    pub evidence: std::collections::BTreeMap<&'static str, &'static str>,
    pub subagent_text_forwarding: Support,
    pub core_stream: Support,
    pub user_message_replay: Support,
    pub mid_turn_input: Support,
    pub immediate_guide: Support,
    pub hook_events: Support,
    pub headless_model_command: Support,
    pub native_ultracode_effort: Support,
    pub fork_session: Support,
    pub file_checkpoints: Support,
    pub runtime_settings_control: Support,
    pub settings_probe_evidence: &'static str,
    pub settings_probe_reason: &'static str,
    pub independent_ultracode: Support,
    pub prompt_cache_ttl: Support,
    pub model_settings: Support,
    pub auto_compact_window: Support,
    pub headless_fast_mode: Support,
    pub prompt_suggestions: Support,
    pub context_usage_summary: Support,
    pub checked_at: String,
    pub certification: &'static str,
}

pub fn parse_version(version: &str) -> Option<(u32, u32, u32)> {
    version.split_whitespace().find_map(|token| {
        let core = token.trim_start_matches('v').split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let version = (
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        );
        parts.next().is_none().then_some(version)
    })
}

pub fn version_at_least(version: &str, minimum: (u32, u32, u32)) -> Support {
    let Some(current) = parse_version(version) else {
        return Support::Unknown;
    };
    if current >= minimum {
        Support::Supported
    } else {
        Support::Unsupported
    }
}

pub fn from_help(flag: &str, help: &str) -> Support {
    if help
        .split_whitespace()
        .any(|token| token.trim_end_matches(',') == flag)
    {
        Support::Supported
    } else {
        Support::Unknown
    }
}

pub fn mid_turn_input(version: &str) -> Support {
    // Plain streaming input is read once running tool calls finish. This
    // minimum is where results attribute every input UUID they consumed.
    version_at_least(version, (2, 1, 265))
}

pub fn immediate_guide(version: &str) -> Support {
    // Human priority=now moves eligible foreground work to the background, or
    // interrupts the turn when nothing can move.
    // https://code.claude.com/docs/en/agent-sdk/typescript#sdkusermessage
    version_at_least(version, (2, 1, 286))
}

pub fn human_origin(version: &str) -> Support {
    // Earlier CLIs treated an absent origin as human input.
    version_at_least(version, (2, 1, 210))
}

fn observed_control_support(version: &str) -> Support {
    match version_at_least(version, (2, 1, 296)) {
        Support::Supported => Support::Supported,
        _ => Support::Unknown,
    }
}

pub fn detect(path: &std::path::Path, version: String, help: &str) -> CliCapabilities {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hash);
    version.hash(&mut hash);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut hash);
        meta.modified().ok().hash(&mut hash);
    }
    CliCapabilities {
        fingerprint: format!("{:016x}", hash.finish()),
        evidence: std::collections::BTreeMap::from([
            ("coreStream", "help; missing entries remain unknown"),
            (
                "userMessageReplay",
                "help or documented introduction: >=1.0.86",
            ),
            (
                "midTurnInput",
                "plain streaming input with complete result input UUID attribution: >=2.1.265",
            ),
            ("immediateGuide", "human priority=now: >=2.1.286"),
            ("hookEvents", "help"),
            (
                "forkSession",
                "help lists --fork-session; --resume-session-at is the SDK's hidden resumeSessionAt flag",
            ),
            ("headlessModelCommand", "documented version rule: >=2.1.205"),
            (
                "nativeUltracodeEffort",
                "documented version rule: >=2.1.203",
            ),
            ("subagentTextForwarding", "installed public help; live child event matrix unverified"),
            ("fileCheckpoints", "SDK checkpoint env/rewind contract and link safeguards >=2.1.216; restore success unverified"),
            ("runtimeSettingsControl", "native 2.1.296 get_settings/apply_flag_settings metadata; earlier contract unknown"),
            ("independentUltracode", "documented >=2.1.284; account eligibility unverified"),
            ("promptCacheTtl", "documented main and subagent TTL settings >=2.1.243"),
            ("modelSettings", "documented per-model effort >=2.1.251"),
            ("autoCompactWindow", "documented per-model window >=2.1.288"),
            ("headlessFastMode", "documented >=2.1.205; actual init/account/provider state required"),
            ("promptSuggestions", "public help; actual suggestions/provider usage unverified"),
            ("contextUsageSummary", "native 2.1.296 explicit summary metadata; model window estimate"),
        ]),
        subagent_text_forwarding: from_help("--forward-subagent-text", help),
        file_checkpoints: version_at_least(&version, (2, 1, 216)),
        runtime_settings_control: observed_control_support(&version),
        settings_probe_evidence: "version_hint",
        settings_probe_reason: "unprobed",
        independent_ultracode: version_at_least(&version, (2,1,284)),
        prompt_cache_ttl: version_at_least(&version, (2,1,243)),
        model_settings: version_at_least(&version, (2,1,251)),
        auto_compact_window: version_at_least(&version, (2,1,288)),
        headless_fast_mode: version_at_least(&version, (2,1,205)),
        prompt_suggestions: from_help("--prompt-suggestions", help),
        context_usage_summary: observed_control_support(&version),
        executable_path: path.display().to_string(),
        install_kind: if path
            .extension()
            .is_some_and(|ext| ext == "cmd" || ext == "ps1")
        {
            "npm"
        } else {
            "native"
        }
        .into(),
        core_stream: from_help("--input-format", help),
        user_message_replay: if from_help("--replay-user-messages", help) == Support::Supported {
            Support::Supported
        } else {
            version_at_least(&version, (1, 0, 86))
        },
        mid_turn_input: mid_turn_input(&version),
        immediate_guide: immediate_guide(&version),
        hook_events: from_help("--include-hook-events", help),
        headless_model_command: version_at_least(&version, (2, 1, 205)),
        native_ultracode_effort: version_at_least(&version, (2, 1, 203)),
        // --resume-session-at backs the SDK's documented resumeSessionAt option and is
        // never listed in --help, so requiring it there left branching permanently off.
        fork_session: from_help("--fork-session", help),
        resolved_version: version,
        checked_at: chrono::Utc::now().to_rfc3339(),
        certification: "unverified; help and documented version rules only",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conditional_controls_have_distinct_evidence_and_never_certify_accounts() {
        let path = std::path::Path::new("claude");
        let old = detect(path, "2.1.295".into(), "");
        assert_eq!(old.runtime_settings_control, Support::Unknown);
        assert_eq!(old.context_usage_summary, Support::Unknown);
        let current = detect(
            path,
            "2.1.296".into(),
            "--forward-subagent-text --prompt-suggestions",
        );
        assert_eq!(current.runtime_settings_control, Support::Supported);
        assert_eq!(current.file_checkpoints, Support::Supported);
        assert_eq!(
            detect(path, "2.1.242".into(), "").prompt_cache_ttl,
            Support::Unsupported
        );
        assert_eq!(
            detect(path, "2.1.243".into(), "").prompt_cache_ttl,
            Support::Supported
        );
        assert_eq!(current.user_message_replay, Support::Supported);
        assert_eq!(current.prompt_suggestions, Support::Supported);
        assert_eq!(current.subagent_text_forwarding, Support::Supported);
        assert!(current.certification.contains("unverified"));
        assert!(current.evidence["headlessFastMode"].contains("account"));
        assert_eq!(
            detect(path, "2.1.283".into(), "").independent_ultracode,
            Support::Unsupported
        );
        assert_eq!(
            detect(path, "2.1.287".into(), "").auto_compact_window,
            Support::Unsupported
        );
        assert_eq!(
            detect(path, "unknown".into(), "").file_checkpoints,
            Support::Unknown
        );
    }
    #[test]
    fn guide_capabilities_use_minimums_not_a_version_allowlist() {
        for version in [
            "2.1.286",
            "2.1.287",
            "2.1.314 (Claude Code)",
            "2.2.0",
            "3.0.0",
        ] {
            // --help is not a complete protocol capability inventory.
            let caps = detect(std::path::Path::new("claude"), version.into(), "");
            assert_eq!(caps.mid_turn_input, Support::Supported, "{version}");
            assert_eq!(caps.immediate_guide, Support::Supported, "{version}");
            assert_eq!(caps.user_message_replay, Support::Supported, "{version}");
        }
        // Legacy guides: read after running tool calls, never priority=now.
        for version in ["2.1.265", "2.1.285"] {
            let caps = detect(std::path::Path::new("claude"), version.into(), "");
            assert_eq!(caps.mid_turn_input, Support::Supported, "{version}");
            assert_eq!(caps.immediate_guide, Support::Unsupported, "{version}");
        }
        assert_eq!(mid_turn_input("2.1.264"), Support::Unsupported);
        assert_eq!(human_origin("2.1.209"), Support::Unsupported);
        assert_eq!(human_origin("2.1.210"), Support::Supported);
        let help = "  --fork-session  When resuming, create a new session ID";
        let caps = detect(std::path::Path::new("claude"), "2.1.295".into(), help);
        assert_eq!(caps.fork_session, Support::Supported);
        assert_eq!(mid_turn_input("unknown"), Support::Unknown);
        assert_eq!(immediate_guide("unknown"), Support::Unknown);
    }

    #[test]
    fn supported_version_formats_share_the_same_numeric_comparison() {
        for version in [
            "v2.1.284",
            "Claude Code 2.1.284",
            "2.1.284-beta.1",
            "2.1.284+build.2",
        ] {
            assert_eq!(version_at_least(version, (2, 1, 265)), Support::Supported);
        }
        for version in ["", "unknown", "2.1", "2.1.bad", "2.1.284.1"] {
            assert_eq!(version_at_least(version, (2, 1, 265)), Support::Unknown);
        }
    }
    #[test]
    fn missing_help_is_unknown_and_versions_are_exact() {
        assert_eq!(
            from_help("--include-hook-events", "--help"),
            Support::Unknown
        );
        assert_eq!(from_help("--model", "--model-id"), Support::Unknown);
        assert_eq!(
            version_at_least("2.1.283 (Claude Code)", (2, 1, 203)),
            Support::Supported
        );
        assert_eq!(
            version_at_least("2.1.202", (2, 1, 203)),
            Support::Unsupported
        );
        assert_eq!(version_at_least("unknown", (2, 1, 203)), Support::Unknown);
    }
}
