use std::collections::HashSet;
use std::path::PathBuf;

const ATM_PRIVATE_DIR: &str = ".atm";
const CODEX_PRIVATE_CONFIG_FILE: &str = "codex-private.toml";
const DEFAULT_TEAM_PROFILE_COLOR: &str = "#64748b";

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct CodexPrivateConfig {
    pub(crate) relay: CodexPrivateRelayConfig,
    #[serde(alias = "teamProfiles")]
    pub(crate) team_profiles: Vec<CodexPrivateTeamProfile>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct CodexPrivateRelayConfig {
    #[serde(alias = "publicBaseUrl")]
    pub(crate) public_base_url: Option<String>,
    pub(crate) host: Option<String>,
    pub(crate) remote_port: Option<u16>,
    pub(crate) local_port: Option<u16>,
    #[serde(alias = "controlSocket")]
    pub(crate) control_socket: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct CodexPrivateTeamProfile {
    pub(crate) name: String,
    #[serde(alias = "memberCode")]
    pub(crate) member_code: String,
    #[serde(alias = "roleTitle")]
    pub(crate) role_title: String,
    #[serde(alias = "personaSummary")]
    pub(crate) persona_summary: String,
    pub(crate) color: String,
    #[serde(alias = "apiKey")]
    pub(crate) api_key: Option<String>,
    #[serde(alias = "sortOrder")]
    pub(crate) sort_order: u16,
}

pub(crate) fn codex_private_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(ATM_PRIVATE_DIR).join(CODEX_PRIVATE_CONFIG_FILE))
}

pub(crate) fn load_codex_private_config() -> CodexPrivateConfig {
    let Some(path) = codex_private_config_path() else {
        return CodexPrivateConfig::default();
    };
    if !path.is_file() {
        return CodexPrivateConfig::default();
    }

    let Ok(content) = std::fs::read_to_string(&path) else {
        return CodexPrivateConfig::default();
    };

    match toml::from_str::<CodexPrivateConfig>(&content) {
        Ok(config) => config.normalized(),
        Err(err) => {
            eprintln!("Failed to parse {}: {}", path.display(), err);
            CodexPrivateConfig::default()
        }
    }
}

impl CodexPrivateConfig {
    fn normalized(mut self) -> Self {
        self.relay = self.relay.normalized();
        self.team_profiles = normalize_team_profiles(self.team_profiles);
        self
    }
}

impl CodexPrivateRelayConfig {
    fn normalized(mut self) -> Self {
        self.public_base_url = normalize_url(self.public_base_url);
        self.host = normalize_text(self.host);
        self.remote_port = normalize_port(self.remote_port);
        self.local_port = normalize_port(self.local_port);
        self.control_socket = normalize_text(self.control_socket);
        self
    }
}

fn normalize_team_profiles(profiles: Vec<CodexPrivateTeamProfile>) -> Vec<CodexPrivateTeamProfile> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();

    for mut profile in profiles {
        profile.name = profile.name.trim().to_string();
        profile.role_title = profile.role_title.trim().to_string();
        profile.persona_summary = profile.persona_summary.trim().to_string();
        profile.color = profile.color.trim().to_string();
        profile.api_key = normalize_text(profile.api_key);

        let Some(member_code) = normalize_member_code(&profile.member_code) else {
            continue;
        };
        if profile.name.is_empty() || !seen.insert(member_code.clone()) {
            continue;
        }

        profile.member_code = member_code;
        if profile.color.is_empty() {
            profile.color = DEFAULT_TEAM_PROFILE_COLOR.to_string();
        }

        normalized.push(profile);
    }

    normalized.sort_by(|left, right| {
        left.sort_order
            .cmp(&right.sort_order)
            .then_with(|| left.member_code.cmp(&right.member_code))
    });
    normalized
}

fn normalize_text(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_url(value: Option<String>) -> Option<String> {
    normalize_text(value).map(|value| value.trim_end_matches('/').to_string())
}

fn normalize_port(value: Option<u16>) -> Option<u16> {
    value.filter(|port| *port > 0)
}

fn normalize_member_code(member_code: &str) -> Option<String> {
    let normalized: String = member_code
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();

    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}
