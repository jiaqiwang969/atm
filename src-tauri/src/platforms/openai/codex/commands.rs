//! Codex 模块 Tauri Commands
//!
//! 提供给前端调用的 Codex API 管理命令
use std::fs;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tokio::sync::Mutex as TokioMutex;
use uuid::Uuid;

use super::logger::RequestLogger;
use super::models::{
    DailyStatsResponse, LogPage, LogQuery, ModelTokenStats, PeriodTokenStats, PoolStrategy,
    RequestEvent, RequestLog, TokenStats,
};
use super::pool::{
    CodexRelayConfig, CodexRelayHealthSnapshot, CodexServerConfig, CodexServerStatus,
};
use crate::AppState;
use crate::core::gateway_access::{GatewayAccessProfile, GatewayAccessProfiles, GatewayTarget};
use crate::platforms::openai::codex::server::CodexServer;
use crate::platforms::openai::codex::team_profiles::{
    generate_team_gateway_api_key, import_team_template_into_profiles, normalize_member_code,
};
static QUOTA_REFRESH_TASK: std::sync::LazyLock<TokioMutex<Option<tokio::task::JoinHandle<()>>>> =
    std::sync::LazyLock::new(|| TokioMutex::new(None));

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexAccessConfig {
    pub server_url: String,
    pub local_base_url: String,
    pub public_base_url: Option<String>,
    pub base_url: String,
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexRuntimeSettings {
    pub quota_refresh_enabled: bool,
    pub quota_refresh_interval_seconds: u64,
    pub fast_mode_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexGatewayProfileEntry {
    pub id: String,
    pub name: String,
    pub api_key: String,
    pub enabled: bool,
    pub is_primary: bool,
    pub member_code: Option<String>,
    pub role_title: Option<String>,
    pub persona_summary: Option<String>,
    pub color: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct CodexGatewayProfileMutation {
    name: Option<String>,
    api_key: Option<String>,
    enabled: Option<bool>,
    member_code: Option<String>,
    role_title: Option<String>,
    persona_summary: Option<String>,
    color: Option<String>,
    notes: Option<String>,
}

const CODEX_CONFIG_FILE: &str = "openai_codex_config.json";
const SHARED_API_SERVER_PORT: u16 = 8766;
const MIN_QUOTA_REFRESH_INTERVAL_SECONDS: u64 = 60;
const MAX_QUOTA_REFRESH_INTERVAL_SECONDS: u64 = 24 * 60 * 60;
const CODEX_GATEWAY_PROFILE_ID: &str = "codex-default";
const CODEX_GATEWAY_PROFILE_NAME: &str = "Codex Default";
const CODEX_GATEWAY_PROFILE_NAME_PREFIX: &str = "Codex Key";
const PERIODIC_QUOTA_REFRESH_TRANSIENT_FAILURE_STREAK_LIMIT: usize = 5;
const PERIODIC_QUOTA_REFRESH_TRANSIENT_FAILURE_SAMPLE_LIMIT: usize = 3;

fn normalize_optional_text(value: Option<&String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_optional_url(value: Option<&String>) -> Option<String> {
    normalize_optional_text(value).and_then(|text| {
        let trimmed = text.trim_end_matches('/').to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    })
}

fn compact_periodic_quota_refresh_error(error: &str) -> String {
    const MAX_LEN: usize = 180;

    let single_line = error.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= MAX_LEN {
        return single_line;
    }

    let truncated: String = single_line.chars().take(MAX_LEN).collect();
    format!("{}...", truncated)
}

fn normalize_access_fields(config: &mut CodexServerConfig) {
    config.api_key = normalize_optional_text(config.api_key.as_ref());
}

fn normalize_server_port(config: &mut CodexServerConfig) {
    config.port = SHARED_API_SERVER_PORT;
}

fn normalize_runtime_fields(config: &mut CodexServerConfig) {
    let defaults = CodexServerConfig::default();

    if config.pool_strategy.trim().is_empty() {
        config.pool_strategy = defaults.pool_strategy;
    }

    if config.quota_refresh_interval_seconds < MIN_QUOTA_REFRESH_INTERVAL_SECONDS {
        config.quota_refresh_interval_seconds = defaults
            .quota_refresh_interval_seconds
            .max(MIN_QUOTA_REFRESH_INTERVAL_SECONDS);
    }
    if config.quota_refresh_interval_seconds > MAX_QUOTA_REFRESH_INTERVAL_SECONDS {
        config.quota_refresh_interval_seconds = MAX_QUOTA_REFRESH_INTERVAL_SECONDS;
    }

    let legacy_public_base_url = normalize_optional_url(config.legacy_public_base_url.as_ref());
    if config.relay.public_base_url.trim().is_empty() {
        config.relay.public_base_url = legacy_public_base_url.unwrap_or_default();
    } else if config.relay.public_base_url == defaults.relay.public_base_url
        && legacy_public_base_url.is_some()
    {
        config.relay.public_base_url = legacy_public_base_url.unwrap_or_default();
    } else {
        config.relay.public_base_url = normalize_optional_url(Some(&config.relay.public_base_url))
            .unwrap_or_else(|| config.relay.public_base_url.trim().to_string());
    }

    config.legacy_public_base_url = None;
    config.relay.host = normalize_optional_text(config.relay.host.as_ref());
    config.relay.control_socket = normalize_optional_text(config.relay.control_socket.as_ref());
    config.relay.remote_port = if config.relay.remote_port == 0 {
        defaults.relay.remote_port
    } else {
        config.relay.remote_port
    };
    config.relay.local_port = SHARED_API_SERVER_PORT;
    config.relay.health_check_interval_seconds = config.relay.health_check_interval_seconds.max(1);
    config.relay.auto_repair_cooldown_seconds = config.relay.auto_repair_cooldown_seconds.max(1);
}

fn runtime_settings_from_config(config: &CodexServerConfig) -> CodexRuntimeSettings {
    CodexRuntimeSettings {
        quota_refresh_enabled: config.quota_refresh_enabled,
        quota_refresh_interval_seconds: config.quota_refresh_interval_seconds,
        fast_mode_enabled: config.fast_mode_enabled,
    }
}

/// 根据快速模式开关同步编辑用户目录下的 ~/.codex/config.toml：
/// 开启时写入 service_tier = "fast" 和 [features] fast_mode = true；
/// 关闭时移除这两处。路径与 Codex 切换账号一致。
fn apply_fast_mode_to_codex_config_toml(
    app: &tauri::AppHandle,
    fast_mode_enabled: bool,
) -> Result<(), String> {
    let home_dir = app
        .path()
        .home_dir()
        .map_err(|e| format!("Failed to get home directory: {}", e))?;
    let codex_dir = home_dir.join(".codex");
    let config_path = codex_dir.join("config.toml");

    if !fast_mode_enabled && !config_path.exists() {
        return Ok(());
    }

    let mut config: toml::Table = if config_path.exists() {
        let content = fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read config.toml: {}", e))?;
        toml::from_str(&content).map_err(|e| format!("Failed to parse config.toml: {}", e))?
    } else {
        fs::create_dir_all(&codex_dir)
            .map_err(|e| format!("Failed to create .codex directory: {}", e))?;
        toml::Table::new()
    };

    if fast_mode_enabled {
        config.insert(
            "service_tier".to_string(),
            toml::Value::String("fast".to_string()),
        );
        let mut features = toml::Table::new();
        features.insert("fast_mode".to_string(), toml::Value::Boolean(true));
        config.insert("features".to_string(), toml::Value::Table(features));
    } else {
        config.remove("service_tier");
        config.remove("features");
    }

    let content = toml::to_string_pretty(&config)
        .map_err(|e| format!("Failed to serialize config.toml: {}", e))?;
    fs::write(&config_path, content).map_err(|e| format!("Failed to write config.toml: {}", e))?;
    Ok(())
}

fn read_persisted_config(app: &tauri::AppHandle) -> Result<Option<CodexServerConfig>, String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;
    let config_path = app_data_dir.join(CODEX_CONFIG_FILE);
    if !config_path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&config_path)
        .map_err(|e| format!("Failed to read {}: {}", CODEX_CONFIG_FILE, e))?;
    if content.trim().is_empty() {
        return Ok(None);
    }
    let mut config: CodexServerConfig = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse {}: {}", CODEX_CONFIG_FILE, e))?;
    normalize_access_fields(&mut config);
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);
    Ok(Some(config))
}

fn write_persisted_config(
    app: &tauri::AppHandle,
    config: &CodexServerConfig,
) -> Result<(), String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;
    fs::create_dir_all(&app_data_dir)
        .map_err(|e| format!("Failed to create app data directory: {}", e))?;
    let config_path = app_data_dir.join(CODEX_CONFIG_FILE);
    let content = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize codex config: {}", e))?;
    fs::write(&config_path, content)
        .map_err(|e| format!("Failed to write {}: {}", CODEX_CONFIG_FILE, e))?;
    Ok(())
}

pub(crate) fn get_or_load_codex_config(
    app: &tauri::AppHandle,
    state: &AppState,
) -> Result<CodexServerConfig, String> {
    if let Some(config) = state.codex_server_config.lock().unwrap().clone() {
        return Ok(config);
    }
    if let Some(config) = read_persisted_config(app)? {
        let _ = write_persisted_config(app, &config);
        *state.codex_server_config.lock().unwrap() = Some(config.clone());
        return Ok(config);
    }
    let mut config = CodexServerConfig::default();
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);
    let _ = write_persisted_config(app, &config);
    *state.codex_server_config.lock().unwrap() = Some(config.clone());
    Ok(config)
}

pub(crate) fn current_api_server_port(state: &AppState) -> u16 {
    state
        .api_server
        .lock()
        .unwrap()
        .as_ref()
        .map(|server| server.get_port())
        .unwrap_or(SHARED_API_SERVER_PORT)
}

fn current_local_base_url(state: &AppState) -> String {
    format!("http://127.0.0.1:{}/v1", current_api_server_port(state))
}

fn build_codex_access_config(state: &AppState, config: &CodexServerConfig) -> CodexAccessConfig {
    let server_url = format!("http://127.0.0.1:{}", current_api_server_port(state));
    let local_base_url = current_local_base_url(state);
    let public_base_url = super::relay::resolved_public_relay_base_url(&config.relay);
    let relay_health = state.codex_relay_health_snapshot.lock().unwrap().clone();
    let base_url = if relay_health.public.healthy {
        public_base_url
            .clone()
            .unwrap_or_else(|| local_base_url.clone())
    } else {
        local_base_url.clone()
    };

    CodexAccessConfig {
        server_url,
        local_base_url,
        public_base_url,
        base_url,
        api_key: config.api_key.clone(),
    }
}

fn normalize_gateway_api_key(api_key: Option<String>) -> Option<String> {
    api_key.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn generate_gateway_api_key() -> String {
    format!("sk-{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn normalize_optional_gateway_field(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_gateway_profile_name(name: Option<String>) -> Option<String> {
    normalize_optional_gateway_field(name)
}

fn normalize_gateway_member_code(member_code: Option<String>) -> Option<String> {
    member_code.and_then(|value| normalize_member_code(&value))
}

fn generate_gateway_api_key_for_member_code(member_code: Option<&str>) -> String {
    match member_code.and_then(normalize_member_code) {
        Some(member_code) => generate_team_gateway_api_key(&member_code),
        None => generate_gateway_api_key(),
    }
}

fn ensure_unique_codex_member_code(
    profiles: &GatewayAccessProfiles,
    member_code: Option<&str>,
    ignored_profile_id: Option<&str>,
) -> Result<Option<String>, String> {
    let normalized = member_code.and_then(normalize_member_code);
    let Some(expected) = normalized.clone() else {
        return Ok(None);
    };

    let has_conflict = profiles
        .list_by_target(GatewayTarget::Codex)
        .into_iter()
        .any(|profile| {
            ignored_profile_id != Some(profile.id.as_str())
                && profile
                    .member_code
                    .as_deref()
                    .and_then(normalize_member_code)
                    .as_deref()
                    == Some(expected.as_str())
        });

    if has_conflict {
        Err(format!(
            "Codex gateway member code already exists: {}",
            expected
        ))
    } else {
        Ok(Some(expected))
    }
}

fn ensure_unique_codex_api_key(
    profiles: &GatewayAccessProfiles,
    api_key: &str,
    ignored_profile_id: Option<&str>,
) -> Result<(), String> {
    let expected = api_key.trim();
    if expected.is_empty() {
        return Err("Codex gateway API key cannot be empty".to_string());
    }

    let has_conflict = profiles
        .list_by_target(GatewayTarget::Codex)
        .into_iter()
        .any(|profile| {
            ignored_profile_id != Some(profile.id.as_str()) && profile.api_key.trim() == expected
        });

    if has_conflict {
        Err("Codex gateway API key already exists".to_string())
    } else {
        Ok(())
    }
}

fn default_codex_gateway_profile_name(profiles: &GatewayAccessProfiles) -> String {
    let next_index = profiles
        .list_by_target(GatewayTarget::Codex)
        .len()
        .saturating_add(1);
    format!("{} {}", CODEX_GATEWAY_PROFILE_NAME_PREFIX, next_index)
}

fn codex_gateway_profile_entry(
    profile: GatewayAccessProfile,
    primary_profile_id: Option<&str>,
) -> CodexGatewayProfileEntry {
    let GatewayAccessProfile {
        id,
        name,
        api_key,
        enabled,
        member_code,
        role_title,
        persona_summary,
        color,
        notes,
        ..
    } = profile;

    CodexGatewayProfileEntry {
        is_primary: primary_profile_id
            .map(|expected| expected == id)
            .unwrap_or(false),
        id,
        name,
        api_key: api_key.trim().to_string(),
        enabled,
        member_code,
        role_title,
        persona_summary,
        color,
        notes,
    }
}

fn primary_codex_gateway_profile_id(profiles: &GatewayAccessProfiles) -> Option<String> {
    profiles
        .api_key_for_profile(CODEX_GATEWAY_PROFILE_ID)
        .map(|_| CODEX_GATEWAY_PROFILE_ID.to_string())
        .or_else(|| {
            profiles
                .list_by_target(GatewayTarget::Codex)
                .into_iter()
                .find_map(|profile| {
                    if profile.enabled && !profile.api_key.trim().is_empty() {
                        Some(profile.id)
                    } else {
                        None
                    }
                })
        })
}

fn codex_gateway_profiles(profiles: &GatewayAccessProfiles) -> Vec<CodexGatewayProfileEntry> {
    let primary_profile_id = primary_codex_gateway_profile_id(profiles);
    profiles
        .list_by_target(GatewayTarget::Codex)
        .into_iter()
        .map(|profile| codex_gateway_profile_entry(profile, primary_profile_id.as_deref()))
        .collect()
}

fn codex_gateway_profile_entry_by_id(
    profiles: &GatewayAccessProfiles,
    profile_id: &str,
) -> Result<CodexGatewayProfileEntry, String> {
    codex_gateway_profiles(profiles)
        .into_iter()
        .find(|profile| profile.id == profile_id)
        .ok_or_else(|| format!("Codex gateway profile not found: {}", profile_id))
}

fn codex_gateway_profile_by_id(
    profiles: &GatewayAccessProfiles,
    profile_id: &str,
) -> Result<GatewayAccessProfile, String> {
    profiles
        .list_by_target(GatewayTarget::Codex)
        .into_iter()
        .find(|profile| profile.id == profile_id)
        .ok_or_else(|| format!("Codex gateway profile not found: {}", profile_id))
}

fn import_codex_team_template_profiles(profiles: GatewayAccessProfiles) -> GatewayAccessProfiles {
    import_team_template_into_profiles(profiles)
}

fn sync_codex_team_template_profiles(
    app: &tauri::AppHandle,
    state: &AppState,
) -> Result<GatewayAccessProfiles, String> {
    let profiles = crate::core::gateway_access::get_or_load_gateway_access_profiles(app, state)?;
    let synced = import_codex_team_template_profiles(profiles.clone());

    if synced == profiles {
        return Ok(profiles);
    }

    let synced = crate::core::gateway_access::set_gateway_access_profiles(app, state, synced)?;
    sync_codex_config_api_key_from_profiles(app, state, &synced)?;
    Ok(synced)
}

fn create_codex_gateway_profile_in_profiles(
    profiles: &mut GatewayAccessProfiles,
    mutation: CodexGatewayProfileMutation,
) -> Result<GatewayAccessProfile, String> {
    let member_code =
        ensure_unique_codex_member_code(profiles, mutation.member_code.as_deref(), None)?;
    let api_key = normalize_gateway_api_key(mutation.api_key)
        .unwrap_or_else(|| generate_gateway_api_key_for_member_code(member_code.as_deref()));
    ensure_unique_codex_api_key(profiles, &api_key, None)?;

    let entry = GatewayAccessProfile {
        id: format!("codex-{}", Uuid::new_v4().simple()),
        name: normalize_gateway_profile_name(mutation.name)
            .unwrap_or_else(|| default_codex_gateway_profile_name(profiles)),
        target: GatewayTarget::Codex,
        api_key,
        enabled: mutation.enabled.unwrap_or(true),
        member_code,
        role_title: normalize_optional_gateway_field(mutation.role_title),
        persona_summary: normalize_optional_gateway_field(mutation.persona_summary),
        color: normalize_optional_gateway_field(mutation.color),
        notes: normalize_optional_gateway_field(mutation.notes),
    };

    profiles.upsert_profile(entry.clone());
    Ok(entry)
}

fn update_codex_gateway_profile_in_profiles(
    profiles: &mut GatewayAccessProfiles,
    profile_id: &str,
    mutation: CodexGatewayProfileMutation,
) -> Result<GatewayAccessProfile, String> {
    let mut existing = codex_gateway_profile_by_id(profiles, profile_id)?;
    let current_member_code = existing
        .member_code
        .as_deref()
        .and_then(normalize_member_code);

    if let Some(name_input) = mutation.name {
        if let Some(name) = normalize_gateway_profile_name(Some(name_input)) {
            existing.name = name;
        }
    }

    if let Some(api_key_input) = mutation.api_key {
        let api_key = normalize_gateway_api_key(Some(api_key_input))
            .ok_or_else(|| "Codex gateway API key cannot be empty".to_string())?;
        ensure_unique_codex_api_key(profiles, &api_key, Some(existing.id.as_str()))?;
        existing.api_key = api_key;
    }

    if let Some(enabled) = mutation.enabled {
        existing.enabled = enabled;
    }

    if let Some(member_code_input) = mutation.member_code {
        let normalized_member_code = normalize_gateway_member_code(Some(member_code_input));
        if normalized_member_code != current_member_code {
            ensure_unique_codex_member_code(
                profiles,
                normalized_member_code.as_deref(),
                Some(existing.id.as_str()),
            )?;
        }
        existing.member_code = normalized_member_code;
    }

    if mutation.role_title.is_some() {
        existing.role_title = normalize_optional_gateway_field(mutation.role_title);
    }
    if mutation.persona_summary.is_some() {
        existing.persona_summary = normalize_optional_gateway_field(mutation.persona_summary);
    }
    if mutation.color.is_some() {
        existing.color = normalize_optional_gateway_field(mutation.color);
    }
    if mutation.notes.is_some() {
        existing.notes = normalize_optional_gateway_field(mutation.notes);
    }

    let updated_id = existing.id.clone();
    profiles.upsert_profile(existing.clone());

    codex_gateway_profile_by_id(profiles, &updated_id)
}

fn regenerate_codex_gateway_profile_api_key_in_profiles(
    profiles: &mut GatewayAccessProfiles,
    profile_id: &str,
) -> Result<GatewayAccessProfile, String> {
    let mut existing = codex_gateway_profile_by_id(profiles, profile_id)?;

    loop {
        let next_key = generate_gateway_api_key_for_member_code(existing.member_code.as_deref());
        if ensure_unique_codex_api_key(profiles, &next_key, Some(existing.id.as_str())).is_ok() {
            existing.api_key = next_key;
            break;
        }
    }

    let updated_id = existing.id.clone();
    profiles.upsert_profile(existing);
    codex_gateway_profile_by_id(profiles, &updated_id)
}

fn delete_codex_gateway_profile_in_profiles(
    profiles: &mut GatewayAccessProfiles,
    profile_id: &str,
) -> Result<(), String> {
    codex_gateway_profile_by_id(profiles, profile_id)?;

    if profiles.remove_profile(profile_id) {
        Ok(())
    } else {
        Err(format!("Codex gateway profile not found: {}", profile_id))
    }
}

fn sync_legacy_codex_access_profile(
    mut profiles: GatewayAccessProfiles,
    api_key: Option<String>,
) -> GatewayAccessProfiles {
    match normalize_gateway_api_key(api_key) {
        Some(api_key) => {
            profiles.upsert_profile(GatewayAccessProfile {
                id: CODEX_GATEWAY_PROFILE_ID.to_string(),
                name: CODEX_GATEWAY_PROFILE_NAME.to_string(),
                target: GatewayTarget::Codex,
                api_key,
                enabled: true,
                member_code: None,
                role_title: None,
                persona_summary: None,
                color: None,
                notes: None,
            });
        }
        None => {
            profiles.remove_profile(CODEX_GATEWAY_PROFILE_ID);
        }
    }

    profiles
}

fn sync_codex_gateway_profile(
    app: &tauri::AppHandle,
    state: &AppState,
    api_key: Option<String>,
) -> Result<(), String> {
    let profiles = crate::core::gateway_access::get_or_load_gateway_access_profiles(app, state)?;
    let profiles = sync_legacy_codex_access_profile(profiles, api_key);
    let profiles = crate::core::gateway_access::set_gateway_access_profiles(app, state, profiles)?;
    sync_codex_config_api_key_from_profiles(app, state, &profiles)?;
    Ok(())
}

fn sync_codex_config_api_key_from_profiles(
    app: &tauri::AppHandle,
    state: &AppState,
    profiles: &GatewayAccessProfiles,
) -> Result<(), String> {
    let mut config = get_or_load_codex_config(app, state)?;
    config.api_key = primary_codex_gateway_profile_id(profiles)
        .and_then(|profile_id| profiles.api_key_for_profile(&profile_id));
    normalize_access_fields(&mut config);
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);
    *state.codex_server_config.lock().unwrap() = Some(config.clone());
    write_persisted_config(app, &config)?;
    Ok(())
}

async fn apply_periodic_tasks(app: tauri::AppHandle, state: &AppState, config: &CodexServerConfig) {
    if config.enabled && config.quota_refresh_enabled {
        start_periodic_quota_refresh(app.clone(), state, config.quota_refresh_interval_seconds)
            .await;
    } else {
        stop_periodic_quota_refresh().await;
    }

    if config.enabled {
        start_periodic_relay_health_refresh(app, state, config.relay.health_check_interval_seconds)
            .await;
    } else {
        stop_periodic_relay_health_refresh(state).await;
    }
}

async fn refresh_relay_health_snapshot(app: &tauri::AppHandle, state: &AppState) {
    let _ = super::relay::refresh_codex_relay_health_snapshot(app, state).await;
}

async fn init_codex_runtime(
    app: &tauri::AppHandle,
    state: &AppState,
    config: &CodexServerConfig,
) -> Result<(), String> {
    let pool = if let Some(existing) = state.codex_pool.lock().unwrap().clone() {
        existing
    } else {
        let created = Arc::new(crate::platforms::openai::codex::pool::CodexPool::new());
        *state.codex_pool.lock().unwrap() = Some(created.clone());
        created
    };

    let accounts = crate::platforms::openai::modules::storage::list_accounts(app).await?;
    pool.refresh_from_accounts(&accounts).await;
    let strategy = match config.pool_strategy.as_str() {
        "single" => PoolStrategy::Single,
        "smart" => PoolStrategy::Smart,
        _ => PoolStrategy::RoundRobin,
    };
    pool.set_strategy(strategy).await;
    if let Some(ref account_id) = config.selected_account_id {
        pool.set_selected_account_id(account_id.clone()).await;
    }

    let executor =
        Arc::new(crate::platforms::openai::codex::executor::CodexExecutor::new(pool.clone())?);
    *state.codex_executor.lock().unwrap() = Some(executor);

    // 初始化 logger
    if state.codex_logger.lock().unwrap().is_none() {
        let logger = Arc::new(tokio::sync::RwLock::new(RequestLogger::new(3000)));
        *state.codex_logger.lock().unwrap() = Some(logger);
    }

    Ok(())
}

fn sync_running_codex_route(state: &AppState, config: &CodexServerConfig) {
    *state.codex_server.lock().unwrap() = Some(CodexServer::new(config.port));
}

pub(crate) async fn ensure_local_codex_relay_core_running(
    app: &tauri::AppHandle,
    state: &AppState,
) -> Result<CodexServerConfig, String> {
    let mut config = get_or_load_codex_config(app, state)?;
    config.enabled = true;
    normalize_access_fields(&mut config);
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);

    if state.api_server.lock().unwrap().is_none() {
        let server = crate::core::api_server::start_api_server(
            crate::core::api_server::clone_runtime_app_state(state),
            SHARED_API_SERVER_PORT,
        )
        .await?;
        *state.api_server.lock().unwrap() = Some(server);
        let _ = app.emit("api-server-status-changed", true);
    }

    init_codex_runtime(app, state, &config).await?;
    sync_running_codex_route(state, &config);
    *state.codex_server_config.lock().unwrap() = Some(config.clone());
    write_persisted_config(app, &config)?;

    Ok(config)
}

pub(crate) async fn ensure_local_codex_relay_running(
    app: &tauri::AppHandle,
    state: &AppState,
    manage_periodic_tasks: bool,
) -> Result<(), String> {
    let config = ensure_local_codex_relay_core_running(app, state).await?;

    if manage_periodic_tasks {
        apply_periodic_tasks(app.clone(), state, &config).await;
    }

    Ok(())
}

pub(crate) async fn handle_api_server_stopped(app: &tauri::AppHandle, state: &AppState) {
    stop_periodic_quota_refresh().await;
    stop_periodic_relay_health_refresh(state).await;
    let _ = super::relay::refresh_codex_relay_health_snapshot(app, state).await;
}

pub async fn init_codex_enabled_state_on_startup(
    app: &tauri::AppHandle,
    state: &AppState,
) -> Result<(), String> {
    if let Ok(profiles) =
        crate::core::gateway_access::get_or_load_gateway_access_profiles(app, state)
    {
        sync_codex_config_api_key_from_profiles(app, state, &profiles)?;
    }

    let mut config = get_or_load_codex_config(app, state)?;
    normalize_access_fields(&mut config);
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);

    if config.enabled {
        init_codex_runtime(app, state, &config).await?;
        sync_running_codex_route(state, &config);
    } else {
        *state.codex_server.lock().unwrap() = None;
    }

    apply_periodic_tasks(app.clone(), state, &config).await;

    *state.codex_server_config.lock().unwrap() = Some(config.clone());
    write_persisted_config(app, &config)?;
    if config.enabled {
        refresh_relay_health_snapshot(app, state).await;
    } else {
        super::relay::reset_codex_relay_health_snapshot(state);
    }
    Ok(())
}

/// 获取 Codex 服务器状态
#[tauri::command]
pub async fn get_codex_server_status(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<CodexServerStatus, String> {
    let running = state.codex_server.lock().unwrap().is_some();
    let pool = state.codex_pool.lock().unwrap().clone();
    let _cfg = get_or_load_codex_config(&app, state.inner())?;

    let pool_status = if let Some(p) = pool {
        Some(p.status().await)
    } else {
        None
    };

    let status = CodexServerStatus {
        running,
        port: current_api_server_port(state.inner()),
        address: format!(
            "http://127.0.0.1:{}",
            current_api_server_port(state.inner())
        ),
        pool_status,
    };

    Ok(status)
}

/// 启动 Codex 服务器
#[tauri::command]
pub async fn start_codex_server(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    mut config: CodexServerConfig,
) -> Result<(), String> {
    {
        let server = state.codex_server.lock().unwrap();
        if server.is_some() {
            return Err("Codex server is already running".to_string());
        }
    }

    let need_start_api_server = state.api_server.lock().unwrap().is_none();
    if need_start_api_server {
        // 先更新持久化配置，确保 enabled = true
        let mut persisted_config = get_or_load_codex_config(&app, state.inner())?;
        if config.api_key.is_some() {
            persisted_config.api_key = config.api_key.clone();
            sync_codex_gateway_profile(&app, state.inner(), config.api_key.clone())?;
        }
        if config.legacy_public_base_url.is_some() {
            persisted_config.legacy_public_base_url = config.legacy_public_base_url.clone();
        }
        if config.relay != CodexRelayConfig::default() {
            persisted_config.relay = config.relay.clone();
        }
        if !config.pool_strategy.trim().is_empty() {
            persisted_config.pool_strategy = config.pool_strategy.clone();
        }
        if config.selected_account_id.is_some() {
            persisted_config.selected_account_id = config.selected_account_id.clone();
        }
        persisted_config.enabled = true;
        normalize_access_fields(&mut persisted_config);
        normalize_server_port(&mut persisted_config);
        normalize_runtime_fields(&mut persisted_config);
        write_persisted_config(&app, &persisted_config)?;
        *state.codex_server_config.lock().unwrap() = Some(persisted_config);

        crate::core::api_server::start_api_server_cmd(app.clone(), state.clone())
            .await
            .map_err(|e| format!("Failed to start API server: {}", e))?;
        return Ok(());
    }

    // 合并已有配置，避免前端只传部分字段时覆盖现有配置
    if let Ok(existing) = get_or_load_codex_config(&app, state.inner()) {
        if config.api_key.is_none() {
            config.api_key = existing.api_key;
        }
        if config.relay == CodexRelayConfig::default() && config.legacy_public_base_url.is_none() {
            config.relay = existing.relay;
        }
        if config.pool_strategy.trim().is_empty() {
            config.pool_strategy = existing.pool_strategy;
        }
        if config.selected_account_id.is_none() {
            config.selected_account_id = existing.selected_account_id;
        }
        // Runtime settings are managed separately from server start/stop dialog.
        config.quota_refresh_enabled = existing.quota_refresh_enabled;
        config.quota_refresh_interval_seconds = existing.quota_refresh_interval_seconds;
        config.fast_mode_enabled = existing.fast_mode_enabled;
    }
    normalize_access_fields(&mut config);
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);
    config.enabled = true;
    if config.api_key.is_some() {
        sync_codex_gateway_profile(&app, state.inner(), config.api_key.clone())?;
        config = get_or_load_codex_config(&app, state.inner())?;
    }

    init_codex_runtime(&app, state.inner(), &config).await?;
    sync_running_codex_route(state.inner(), &config);
    *state.codex_server_config.lock().unwrap() = Some(config.clone());
    write_persisted_config(&app, &config)?;
    apply_periodic_tasks(app.clone(), state.inner(), &config).await;
    refresh_relay_health_snapshot(&app, state.inner()).await;
    Ok(())
}

/// 停止 Codex 服务器
#[tauri::command]
pub async fn stop_codex_server(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    // 停用 Codex 路由并更新持久化状态
    let was_running = {
        let mut server = state.codex_server.lock().unwrap();
        server.take().is_some()
    };
    if was_running {
        let mut config = get_or_load_codex_config(&app, state.inner())?;
        config.enabled = false;
        normalize_access_fields(&mut config);
        normalize_server_port(&mut config);
        normalize_runtime_fields(&mut config);
        *state.codex_server_config.lock().unwrap() = Some(config.clone());
        write_persisted_config(&app, &config)?;
        apply_periodic_tasks(app.clone(), state.inner(), &config).await;
        super::relay::reset_codex_relay_health_snapshot(state.inner());
        println!("Codex routes disabled");
        Ok(())
    } else {
        Err("Codex server is not running".to_string())
    }
}

/// 获取 Codex 号池状态
#[tauri::command]
pub async fn get_codex_pool_status(
    state: State<'_, AppState>,
) -> Result<crate::platforms::openai::codex::models::PoolStatus, String> {
    let pool = state.codex_pool.lock().unwrap().clone();
    if let Some(pool_ref) = pool {
        Ok(pool_ref.status().await)
    } else {
        Err("Codex pool not initialized".to_string())
    }
}

/// 刷新 Codex 号池
#[tauri::command]
pub async fn refresh_codex_pool(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::platforms::openai::codex::models::PoolStatus, String> {
    let pool_ref = if let Some(existing) = state.codex_pool.lock().unwrap().clone() {
        existing
    } else {
        let created = Arc::new(crate::platforms::openai::codex::pool::CodexPool::new());
        *state.codex_pool.lock().unwrap() = Some(created.clone());
        created
    };

    let accounts = crate::platforms::openai::modules::storage::list_accounts(&app).await?;
    pool_ref.refresh_from_accounts(&accounts).await;
    Ok(pool_ref.status().await)
}

/// 获取内存中的请求日志
#[tauri::command]
pub async fn get_codex_logs(
    state: State<'_, AppState>,
    limit: usize,
) -> Result<Vec<RequestLog>, String> {
    let logger = state.codex_logger.lock().unwrap().clone();
    if let Some(log) = logger {
        let guard = log.read().await;
        Ok(guard.get_recent_logs(limit))
    } else {
        Ok(vec![])
    }
}

#[tauri::command]
pub async fn query_codex_logs(
    state: State<'_, AppState>,
    query: LogQuery,
) -> Result<LogPage, String> {
    let logger = state.codex_logger.lock().unwrap().clone();
    if let Some(log) = logger {
        let guard = log.read().await;
        Ok(guard.query_logs(&query))
    } else {
        Ok(LogPage {
            total: 0,
            items: vec![],
        })
    }
}

/// 获取 Token 统计
#[tauri::command]
pub async fn get_codex_stats(
    state: State<'_, AppState>,
    start_date: String,
    end_date: String,
) -> Result<TokenStats, String> {
    let logger = state.codex_logger.lock().unwrap().clone();
    if let Some(log) = logger {
        let guard = log.read().await;
        guard.get_stats(&start_date, &end_date)
    } else {
        Ok(TokenStats {
            start_date,
            end_date,
            total_requests: 0,
            total_tokens: 0,
            per_account: vec![],
        })
    }
}

#[tauri::command]
pub async fn get_codex_period_stats(
    state: State<'_, AppState>,
) -> Result<PeriodTokenStats, String> {
    let logger = state.codex_logger.lock().unwrap().clone();
    if let Some(log) = logger {
        let guard = log.read().await;
        Ok(guard.get_period_stats(chrono::Utc::now().timestamp()))
    } else {
        Ok(PeriodTokenStats {
            today_requests: 0,
            today_tokens: 0,
            week_requests: 0,
            week_tokens: 0,
            month_requests: 0,
            month_tokens: 0,
        })
    }
}

#[tauri::command]
pub async fn get_codex_model_stats(
    state: State<'_, AppState>,
    start_ts: i64,
    end_ts: i64,
) -> Result<Vec<ModelTokenStats>, String> {
    let logger = state.codex_logger.lock().unwrap().clone();
    if let Some(log) = logger {
        let guard = log.read().await;
        Ok(guard.get_model_stats(start_ts, end_ts))
    } else {
        Ok(vec![])
    }
}

#[tauri::command]
pub async fn clear_codex_logs(state: State<'_, AppState>) -> Result<(), String> {
    let logger = state.codex_logger.lock().unwrap().clone();
    if let Some(log) = logger {
        let mut guard = log.write().await;
        guard.clear();
        Ok(())
    } else {
        Ok(())
    }
}

/// 设置号池策略并持久化
#[tauri::command]
pub async fn set_codex_pool_strategy(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    strategy: String,
) -> Result<(), String> {
    let pool = state.codex_pool.lock().unwrap().clone();
    if let Some(pool_ref) = pool {
        let strategy_enum = match strategy.as_str() {
            "round-robin" => PoolStrategy::RoundRobin,
            "single" => PoolStrategy::Single,
            "smart" => PoolStrategy::Smart,
            _ => return Err(format!("Invalid strategy: {}", strategy)),
        };
        pool_ref.set_strategy(strategy_enum).await;
        let mut config = get_or_load_codex_config(&app, state.inner())?;
        config.pool_strategy = strategy;
        *state.codex_server_config.lock().unwrap() = Some(config.clone());
        write_persisted_config(&app, &config)?;

        Ok(())
    } else {
        Err("Codex pool not initialized".to_string())
    }
}

#[tauri::command]

pub async fn set_codex_selected_account(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    account_id: String,
) -> Result<(), String> {
    let pool = state.codex_pool.lock().unwrap().clone();
    if let Some(pool_ref) = pool {
        pool_ref.set_selected_account_id(account_id.clone()).await;
        let mut config = get_or_load_codex_config(&app, state.inner())?;
        config.selected_account_id = Some(account_id);
        *state.codex_server_config.lock().unwrap() = Some(config.clone());
        write_persisted_config(&app, &config)?;

        Ok(())
    } else {
        Err("Codex pool not initialized".to_string())
    }
}

#[tauri::command]
pub async fn get_codex_access_config(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<CodexAccessConfig, String> {
    if let Ok(profiles) = sync_codex_team_template_profiles(&app, state.inner()) {
        sync_codex_config_api_key_from_profiles(&app, state.inner(), &profiles)?;
    }
    let config = get_or_load_codex_config(&app, state.inner())?;
    Ok(build_codex_access_config(state.inner(), &config))
}

#[tauri::command]
pub async fn set_codex_access_config(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    api_key: Option<String>,
    public_base_url: Option<String>,
) -> Result<CodexAccessConfig, String> {
    let mut config = get_or_load_codex_config(&app, state.inner())?;
    if let Some(value) = api_key {
        sync_codex_gateway_profile(&app, state.inner(), Some(value))?;
        config = get_or_load_codex_config(&app, state.inner())?;
    }
    if let Some(value) = public_base_url {
        config.relay.public_base_url = value;
    }
    normalize_access_fields(&mut config);
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);
    *state.codex_server_config.lock().unwrap() = Some(config.clone());
    write_persisted_config(&app, &config)?;
    refresh_relay_health_snapshot(&app, state.inner()).await;

    Ok(build_codex_access_config(state.inner(), &config))
}

#[tauri::command]
pub async fn get_codex_relay_health_status(
    state: State<'_, AppState>,
) -> Result<CodexRelayHealthSnapshot, String> {
    Ok(state.codex_relay_health_snapshot.lock().unwrap().clone())
}

#[tauri::command]
pub async fn refresh_codex_relay_health_status(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<CodexRelayHealthSnapshot, String> {
    Ok(super::relay::refresh_codex_relay_health_snapshot(&app, state.inner()).await)
}

#[tauri::command]
pub async fn repair_codex_relay_health(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<CodexRelayHealthSnapshot, String> {
    super::relay::repair_codex_relay_health(&app, state.inner(), true).await
}

#[tauri::command]
pub async fn list_codex_gateway_profiles(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<CodexGatewayProfileEntry>, String> {
    let profiles = sync_codex_team_template_profiles(&app, state.inner())?;
    Ok(codex_gateway_profiles(&profiles))
}

#[tauri::command]
pub async fn create_codex_gateway_profile(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    name: Option<String>,
    api_key: Option<String>,
    enabled: Option<bool>,
    member_code: Option<String>,
    role_title: Option<String>,
    persona_summary: Option<String>,
    color: Option<String>,
    notes: Option<String>,
) -> Result<CodexGatewayProfileEntry, String> {
    let mut profiles =
        crate::core::gateway_access::get_or_load_gateway_access_profiles(&app, state.inner())?;

    let entry = create_codex_gateway_profile_in_profiles(
        &mut profiles,
        CodexGatewayProfileMutation {
            name,
            api_key,
            enabled,
            member_code,
            role_title,
            persona_summary,
            color,
            notes,
        },
    )?;
    let created_id = entry.id.clone();

    let profiles =
        crate::core::gateway_access::set_gateway_access_profiles(&app, state.inner(), profiles)?;
    sync_codex_config_api_key_from_profiles(&app, state.inner(), &profiles)?;
    refresh_relay_health_snapshot(&app, state.inner()).await;
    codex_gateway_profile_entry_by_id(&profiles, &created_id)
        .map_err(|_| "Failed to load created Codex gateway profile".to_string())
}

#[tauri::command]
pub async fn update_codex_gateway_profile(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    profile_id: String,
    name: Option<String>,
    api_key: Option<String>,
    enabled: Option<bool>,
    member_code: Option<String>,
    role_title: Option<String>,
    persona_summary: Option<String>,
    color: Option<String>,
    notes: Option<String>,
) -> Result<CodexGatewayProfileEntry, String> {
    let mut profiles =
        crate::core::gateway_access::get_or_load_gateway_access_profiles(&app, state.inner())?;
    let updated = update_codex_gateway_profile_in_profiles(
        &mut profiles,
        &profile_id,
        CodexGatewayProfileMutation {
            name,
            api_key,
            enabled,
            member_code,
            role_title,
            persona_summary,
            color,
            notes,
        },
    )?;
    let updated_id = updated.id.clone();

    let profiles =
        crate::core::gateway_access::set_gateway_access_profiles(&app, state.inner(), profiles)?;
    sync_codex_config_api_key_from_profiles(&app, state.inner(), &profiles)?;
    refresh_relay_health_snapshot(&app, state.inner()).await;
    codex_gateway_profile_entry_by_id(&profiles, &updated_id)
        .map_err(|_| "Failed to load updated Codex gateway profile".to_string())
}

#[tauri::command]
pub async fn import_codex_team_template(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<CodexGatewayProfileEntry>, String> {
    let profiles = sync_codex_team_template_profiles(&app, state.inner())?;
    refresh_relay_health_snapshot(&app, state.inner()).await;
    Ok(codex_gateway_profiles(&profiles))
}

#[tauri::command]
pub async fn regenerate_codex_gateway_profile_api_key(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<CodexGatewayProfileEntry, String> {
    let mut profiles =
        crate::core::gateway_access::get_or_load_gateway_access_profiles(&app, state.inner())?;
    let updated = regenerate_codex_gateway_profile_api_key_in_profiles(&mut profiles, &profile_id)?;
    let updated_id = updated.id.clone();
    let profiles =
        crate::core::gateway_access::set_gateway_access_profiles(&app, state.inner(), profiles)?;
    sync_codex_config_api_key_from_profiles(&app, state.inner(), &profiles)?;
    refresh_relay_health_snapshot(&app, state.inner()).await;
    codex_gateway_profile_entry_by_id(&profiles, &updated_id)
        .map_err(|_| "Failed to load regenerated Codex gateway profile".to_string())
}

#[tauri::command]
pub async fn delete_codex_gateway_profile(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<(), String> {
    let mut profiles =
        crate::core::gateway_access::get_or_load_gateway_access_profiles(&app, state.inner())?;
    delete_codex_gateway_profile_in_profiles(&mut profiles, &profile_id)?;

    let profiles =
        crate::core::gateway_access::set_gateway_access_profiles(&app, state.inner(), profiles)?;
    sync_codex_config_api_key_from_profiles(&app, state.inner(), &profiles)?;
    refresh_relay_health_snapshot(&app, state.inner()).await;
    Ok(())
}

/// 获取 Codex 运行时设置
#[tauri::command]
pub async fn get_codex_runtime_settings(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<CodexRuntimeSettings, String> {
    let mut config = get_or_load_codex_config(&app, state.inner())?;
    normalize_runtime_fields(&mut config);
    Ok(runtime_settings_from_config(&config))
}

#[tauri::command]
pub async fn set_codex_runtime_settings(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    settings: CodexRuntimeSettings,
) -> Result<CodexRuntimeSettings, String> {
    let mut config = get_or_load_codex_config(&app, state.inner())?;
    config.quota_refresh_enabled = settings.quota_refresh_enabled;
    config.quota_refresh_interval_seconds = settings.quota_refresh_interval_seconds;
    config.fast_mode_enabled = settings.fast_mode_enabled;
    normalize_access_fields(&mut config);
    normalize_server_port(&mut config);
    normalize_runtime_fields(&mut config);
    *state.codex_server_config.lock().unwrap() = Some(config.clone());
    write_persisted_config(&app, &config)?;
    apply_periodic_tasks(app.clone(), state.inner(), &config).await;
    apply_fast_mode_to_codex_config_toml(&app, settings.fast_mode_enabled)?;
    Ok(runtime_settings_from_config(&config))
}

#[tauri::command]
pub async fn query_codex_logs_from_storage(
    state: State<'_, AppState>,
    query: LogQuery,
) -> Result<LogPage, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        s.query_logs(&query).map_err(|e| e.to_string())
    } else {
        Ok(LogPage {
            total: 0,
            items: vec![],
        })
    }
}

#[tauri::command]
pub async fn get_codex_request_events(
    state: State<'_, AppState>,
    request_id: String,
) -> Result<Vec<RequestEvent>, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        s.get_request_events(&request_id).map_err(|e| e.to_string())
    } else {
        Ok(vec![])
    }
}
#[tauri::command]
pub async fn get_codex_model_stats_from_storage(
    state: State<'_, AppState>,
    start_ts: i64,
    end_ts: i64,
    member_code: Option<String>,
) -> Result<Vec<ModelTokenStats>, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        s.get_model_stats(start_ts, end_ts, member_code.as_deref())
            .map_err(|e| e.to_string())
    } else {
        Ok(vec![])
    }
}
#[tauri::command]
pub async fn get_codex_period_stats_from_storage(
    state: State<'_, AppState>,
    member_code: Option<String>,
) -> Result<PeriodTokenStats, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        let now_ts = chrono::Utc::now().timestamp();
        s.get_period_stats(now_ts, member_code.as_deref())
            .map_err(|e| e.to_string())
    } else {
        Ok(PeriodTokenStats {
            today_requests: 0,
            today_tokens: 0,
            week_requests: 0,
            week_tokens: 0,
            month_requests: 0,
            month_tokens: 0,
        })
    }
}

/// 从 SQLite 存储获取每日统计
#[tauri::command]
pub async fn get_codex_daily_stats_from_storage(
    state: State<'_, AppState>,
    days: Option<u32>,
    member_code: Option<String>,
) -> Result<DailyStatsResponse, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        let days = days.unwrap_or(30).min(365);
        s.get_daily_stats(days, member_code.as_deref())
            .map_err(|e| e.to_string())
    } else {
        Ok(DailyStatsResponse {
            stats: vec![],
            series: vec![],
        })
    }
}

/// 清空 SQLite 存储中的日志
#[tauri::command]
pub async fn clear_codex_logs_in_storage(state: State<'_, AppState>) -> Result<usize, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        s.clear_all().map_err(|e| e.to_string())
    } else {
        Ok(0)
    }
}

/// 删除指定日期之前的 SQLite 日志
#[tauri::command]
pub async fn delete_codex_logs_before(
    state: State<'_, AppState>,
    date_key: i64,
) -> Result<usize, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        s.delete_before(date_key).map_err(|e| e.to_string())
    } else {
        Ok(0)
    }
}

/// 存储状态信息

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexLogStorageStatus {
    pub total_logs: i64,
    pub db_size_bytes: u64,
    pub db_path: String,
}

/// 获取日志存储状态
#[tauri::command]
pub async fn get_codex_log_storage_status(
    state: State<'_, AppState>,
) -> Result<CodexLogStorageStatus, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        let total_logs = s.total_logs().map_err(|e| e.to_string())?;
        let db_size = s.db_size().map_err(|e| e.to_string())?;
        Ok(CodexLogStorageStatus {
            total_logs,
            db_size_bytes: db_size,
            db_path: format!("{:?}", s),
        })
    } else {
        Err("Codex log storage not initialized".to_string())
    }
}

/// 手动刷新日志缓冲区到数据库
#[tauri::command]
pub async fn flush_codex_logs(state: State<'_, AppState>) -> Result<(), String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        s.flush().await;
        Ok(())
    } else {
        Err("Codex log storage not initialized".to_string())
    }
}

/// 全时间统计

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexAllTimeStats {
    pub requests: u64,
    pub tokens: u64,
}

/// 获取全时间累计统计
#[tauri::command]
pub async fn get_codex_all_time_stats(
    state: State<'_, AppState>,
    member_code: Option<String>,
) -> Result<CodexAllTimeStats, String> {
    let storage = state.codex_log_storage.lock().unwrap().clone();
    if let Some(s) = storage {
        let (requests, tokens) = s.get_all_time_stats(member_code.as_deref())?;
        Ok(CodexAllTimeStats { requests, tokens })
    } else {
        Ok(CodexAllTimeStats {
            requests: 0,
            tokens: 0,
        })
    }
}

// ==================== 定时任务 ====================

async fn start_periodic_quota_refresh(
    app: tauri::AppHandle,
    state: &AppState,
    interval_seconds: u64,
) {
    stop_periodic_quota_refresh().await;

    let pool = state.codex_pool.lock().unwrap().clone();
    let Some(pool_ref) = pool else {
        return;
    };

    let tick_seconds = interval_seconds.max(1);
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(tick_seconds));
        interval.tick().await;
        loop {
            interval.tick().await;

            let accounts =
                match crate::platforms::openai::modules::storage::list_accounts(&app).await {
                    Ok(accs) => accs,
                    Err(e) => {
                        eprintln!("[Codex] Failed to list accounts for quota refresh: {}", e);
                        continue;
                    }
                };

            #[derive(Debug)]
            enum PeriodicQuotaRefreshOutcome {
                Skipped,
                Refreshed,
                Invalidated,
                Failed,
                TransientTransportFailed(Option<String>),
            }

            let total_eligible = accounts
                .iter()
                .filter(|account| {
                    account.account_type
                        != crate::platforms::openai::models::account::AccountType::API
                        && !account
                            .quota
                            .as_ref()
                            .map(|q| q.is_forbidden)
                            .unwrap_or(false)
                        && !account.rt_invalid
                })
                .count();

            let mut attempted = 0;
            let mut refreshed = 0;
            let mut invalidated = 0;
            let mut failed = 0;
            let mut transient_transport_failed = 0;
            let mut transient_failure_samples = Vec::new();
            let mut transient_failure_streak = 0;
            let mut skipped_remaining_due_to_transport = 0;
            for account in accounts {
                if account.account_type
                    == crate::platforms::openai::models::account::AccountType::API
                {
                    continue;
                }
                if account
                    .quota
                    .as_ref()
                    .map(|q| q.is_forbidden)
                    .unwrap_or(false)
                {
                    continue;
                }
                if account.rt_invalid {
                    continue;
                }

                attempted += 1;
                let account_id = account.id.clone();
                let outcome =
                    crate::platforms::openai::modules::account::with_account_refresh_lock(
                        &account_id,
                        || async {
                            let mut account =
                                match crate::platforms::openai::modules::storage::load_account(
                                    &app,
                                    &account_id,
                                )
                                .await
                                {
                                    Ok(account) => account,
                                    Err(e) => {
                                        eprintln!(
                                            "[Codex] Failed to reload account {}: {}",
                                            account_id, e
                                        );
                                        return PeriodicQuotaRefreshOutcome::Failed;
                                    }
                                };

                            if account.account_type
                                == crate::platforms::openai::models::account::AccountType::API
                            {
                                return PeriodicQuotaRefreshOutcome::Skipped;
                            }
                            if account
                                .quota
                                .as_ref()
                                .map(|q| q.is_forbidden)
                                .unwrap_or(false)
                                || account.rt_invalid
                            {
                                return PeriodicQuotaRefreshOutcome::Skipped;
                            }

                            match crate::platforms::openai::modules::account::refresh_quota_and_backfill(
                                &mut account,
                            )
                            .await
                            {
                                Ok(_) => {
                                    if let Err(e) =
                                        crate::platforms::openai::modules::storage::save_account(
                                            &app, &account,
                                        )
                                        .await
                                    {
                                        eprintln!(
                                            "[Codex] Failed to save account {}: {}",
                                            account.email, e
                                        );
                                        PeriodicQuotaRefreshOutcome::Failed
                                    } else {
                                        PeriodicQuotaRefreshOutcome::Refreshed
                                    }
                                }
                                Err(e) => {
                                    // 与 openai_fetch_quota 一致：失败时仍保存（如 refresh_token_reused 已置 rt_invalid）
                                    match crate::platforms::openai::modules::storage::save_account(
                                        &app, &account,
                                    )
                                    .await
                                    {
                                        Ok(()) if account.rt_invalid => {
                                            PeriodicQuotaRefreshOutcome::Invalidated
                                        }
                                        Ok(()) => {
                                            if crate::platforms::openai::modules::account::is_transient_transport_error(&e) {
                                                let sample = format!(
                                                    "{}: {}",
                                                    account.email,
                                                    compact_periodic_quota_refresh_error(&e)
                                                );
                                                PeriodicQuotaRefreshOutcome::TransientTransportFailed(Some(sample))
                                            } else {
                                                eprintln!(
                                                    "[Codex] Failed to refresh quota for {}: {}",
                                                    account.email, e
                                                );
                                                PeriodicQuotaRefreshOutcome::Failed
                                            }
                                        }
                                        Err(save_e) => {
                                            eprintln!(
                                                "[Codex] Failed to save account after refresh error {}: {}",
                                                account.email, save_e
                                            );
                                            PeriodicQuotaRefreshOutcome::Failed
                                        }
                                    }
                                }
                            }
                        },
                    )
                    .await;

                match outcome {
                    PeriodicQuotaRefreshOutcome::Skipped => {}
                    PeriodicQuotaRefreshOutcome::Refreshed => {
                        transient_failure_streak = 0;
                        refreshed += 1;
                    }
                    PeriodicQuotaRefreshOutcome::Invalidated => {
                        transient_failure_streak = 0;
                        invalidated += 1;
                    }
                    PeriodicQuotaRefreshOutcome::Failed => {
                        transient_failure_streak = 0;
                        failed += 1;
                    }
                    PeriodicQuotaRefreshOutcome::TransientTransportFailed(sample) => {
                        transient_transport_failed += 1;
                        transient_failure_streak += 1;
                        if let Some(sample) = sample {
                            if transient_failure_samples.len()
                                < PERIODIC_QUOTA_REFRESH_TRANSIENT_FAILURE_SAMPLE_LIMIT
                            {
                                transient_failure_samples.push(sample);
                            }
                        }
                        if transient_failure_streak
                            >= PERIODIC_QUOTA_REFRESH_TRANSIENT_FAILURE_STREAK_LIMIT
                        {
                            skipped_remaining_due_to_transport =
                                total_eligible.saturating_sub(attempted);
                            break;
                        }
                    }
                }
            }

            if refreshed > 0 || invalidated > 0 {
                if let Ok(accounts) =
                    crate::platforms::openai::modules::storage::list_accounts(&app).await
                {
                    pool_ref.refresh_from_accounts(&accounts).await;
                }
            }

            if refreshed > 0 || invalidated > 0 || failed > 0 || transient_transport_failed > 0 {
                println!(
                    "[Codex] Periodic quota refresh completed: eligible={}, attempted={}, refreshed={}, invalidated={}, failed={}, transient_network_failures={}",
                    total_eligible,
                    attempted,
                    refreshed,
                    invalidated,
                    failed,
                    transient_transport_failed
                );
                if transient_transport_failed > 0 {
                    let mut summary = format!(
                        "[Codex] Periodic quota refresh network/proxy unstable: transient_failures={}",
                        transient_transport_failed
                    );
                    if skipped_remaining_due_to_transport > 0 {
                        summary.push_str(&format!(
                            ", skipped_remaining={}",
                            skipped_remaining_due_to_transport
                        ));
                    }
                    if !transient_failure_samples.is_empty() {
                        summary.push_str(&format!(
                            ", samples={}",
                            transient_failure_samples.join(" | ")
                        ));
                    }
                    println!("{}", summary);
                }
            }
        }
    });

    *QUOTA_REFRESH_TASK.lock().await = Some(handle);
}

async fn stop_periodic_quota_refresh() {
    let mut task = QUOTA_REFRESH_TASK.lock().await;
    if let Some(handle) = task.take() {
        handle.abort();
        println!("[Codex] Periodic quota refresh task stopped");
    }
}

async fn start_periodic_relay_health_refresh(
    app: tauri::AppHandle,
    state: &AppState,
    interval_seconds: u64,
) {
    stop_periodic_relay_health_refresh(state).await;

    let shared_state = crate::core::api_server::clone_runtime_app_state(state);
    let tick_seconds = interval_seconds.max(1);
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(tick_seconds));
        interval.tick().await;
        loop {
            interval.tick().await;
            let snapshot =
                crate::platforms::openai::codex::relay::refresh_codex_relay_health_snapshot(
                    &app,
                    shared_state.as_ref(),
                )
                .await;

            let should_attempt_repair = match get_or_load_codex_config(&app, shared_state.as_ref())
            {
                Ok(config) => {
                    config.enabled
                        && config.relay.auto_repair_enabled
                        && !crate::platforms::openai::codex::relay::build_repair_sequence(&snapshot)
                            .is_empty()
                }
                Err(_) => false,
            };

            if should_attempt_repair {
                let _ = crate::platforms::openai::codex::relay::repair_codex_relay_health_auto(
                    &app,
                    shared_state.as_ref(),
                )
                .await;
            }
        }
    });

    *state.codex_relay_health_task.lock().await = Some(handle);
}

pub(crate) async fn stop_periodic_relay_health_refresh(state: &AppState) {
    let mut task = state.codex_relay_health_task.lock().await;
    if let Some(handle) = task.take() {
        handle.abort();
        println!("[Codex] Periodic relay health task stopped");
    }
}
