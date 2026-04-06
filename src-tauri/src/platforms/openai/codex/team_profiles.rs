use std::collections::HashSet;

use super::private_config::{CodexPrivateTeamProfile, load_codex_private_config};
use crate::core::gateway_access::{GatewayAccessProfile, GatewayAccessProfiles, GatewayTarget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamProfilePreset {
    pub name: String,
    pub member_code: String,
    pub role_title: String,
    pub persona_summary: String,
    pub color: String,
    pub api_key: Option<String>,
    pub sort_order: u16,
}

pub fn team_profile_presets() -> Vec<TeamProfilePreset> {
    load_codex_private_config()
        .team_profiles
        .into_iter()
        .map(team_profile_preset_from_private)
        .collect()
}

fn team_profile_preset_from_private(profile: CodexPrivateTeamProfile) -> TeamProfilePreset {
    TeamProfilePreset {
        name: profile.name,
        member_code: profile.member_code,
        role_title: profile.role_title,
        persona_summary: profile.persona_summary,
        color: profile.color,
        api_key: profile.api_key,
        sort_order: profile.sort_order,
    }
}

pub(crate) fn normalize_member_code(member_code: &str) -> Option<String> {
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

pub(crate) fn generate_team_gateway_api_key(member_code: &str) -> String {
    let normalized = normalize_member_code(member_code).unwrap_or_else(|| "member".to_string());
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!("sk-team-{}-{}", normalized, &random[..8])
}

fn normalize_optional_profile_text(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn import_team_template_into_profiles(
    mut profiles: GatewayAccessProfiles,
) -> GatewayAccessProfiles {
    for preset in team_profile_presets() {
        let preset_member_code = normalize_member_code(&preset.member_code)
            .unwrap_or_else(|| preset.member_code.clone());
        let preset_api_key = preset
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let matching_indices: Vec<usize> = profiles
            .profiles
            .iter()
            .enumerate()
            .filter(|(_, profile)| {
                profile.target == GatewayTarget::Codex
                    && profile
                        .member_code
                        .as_deref()
                        .and_then(normalize_member_code)
                        == Some(preset_member_code.clone())
            })
            .map(|(index, _)| index)
            .collect();

        if let Some((primary_index, duplicate_indices)) = matching_indices.split_first() {
            let duplicate_profiles: Vec<GatewayAccessProfile> = duplicate_indices
                .iter()
                .map(|index| profiles.profiles[*index].clone())
                .collect();

            {
                let existing = &mut profiles.profiles[*primary_index];
                existing.name = preset.name.clone();
                existing.member_code = Some(preset.member_code.clone());
                existing.role_title = normalize_optional_profile_text(&preset.role_title);
                existing.persona_summary = normalize_optional_profile_text(&preset.persona_summary);
                existing.color = normalize_optional_profile_text(&preset.color);

                if let Some(preset_api_key) = preset_api_key.clone() {
                    existing.api_key = preset_api_key;
                } else if existing.api_key.trim().is_empty() {
                    existing.api_key = preset_api_key
                        .clone()
                        .or_else(|| {
                            duplicate_profiles.iter().find_map(|profile| {
                                let trimmed = profile.api_key.trim();
                                if trimmed.is_empty() {
                                    None
                                } else {
                                    Some(trimmed.to_string())
                                }
                            })
                        })
                        .unwrap_or_else(|| generate_team_gateway_api_key(&preset.member_code));
                }

                let existing_notes_empty = existing
                    .notes
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty();
                if existing_notes_empty {
                    existing.notes = duplicate_profiles.iter().find_map(|profile| {
                        profile.notes.as_ref().and_then(|notes| {
                            let trimmed = notes.trim();
                            if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed.to_string())
                            }
                        })
                    });
                }
            }

            if !duplicate_indices.is_empty() {
                let duplicate_ids: HashSet<String> = duplicate_indices
                    .iter()
                    .map(|index| profiles.profiles[*index].id.clone())
                    .collect();
                profiles
                    .profiles
                    .retain(|profile| !duplicate_ids.contains(&profile.id));
            }

            continue;
        }

        profiles.upsert_profile(GatewayAccessProfile {
            id: format!("codex-{}", preset_member_code),
            name: preset.name.clone(),
            target: GatewayTarget::Codex,
            api_key: preset_api_key
                .clone()
                .unwrap_or_else(|| generate_team_gateway_api_key(&preset.member_code)),
            enabled: true,
            member_code: Some(preset.member_code.clone()),
            role_title: normalize_optional_profile_text(&preset.role_title),
            persona_summary: normalize_optional_profile_text(&preset.persona_summary),
            color: normalize_optional_profile_text(&preset.color),
            notes: None,
        });
    }

    profiles
}
