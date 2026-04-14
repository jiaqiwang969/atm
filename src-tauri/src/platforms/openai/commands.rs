use std::collections::HashMap;
use std::fs;
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};

use base64::Engine as _;

use crate::AppState;
use crate::platforms::openai::models::{
    Account, AccountType, OpenAIAuthUrlResult, OpenAITokenInfo, TokenData,
};
use crate::platforms::openai::modules::{account as account_module, oauth, oauth_server, storage};

const OPENAI_IMPORT_PREVIEW_LIMIT: usize = 80;
const OPENAI_IMPORT_RESULT_LIMIT: usize = 200;
const OPENAI_IMPORT_PROGRESS_EVENT: &str = "openai-import-progress";
const OPENAI_IMPORT_PROGRESS_EMIT_INTERVAL: usize = 20;
const OPENAI_IMPORT_SAVE_BATCH_SIZE: usize = 200;
const OPENAI_IMPORT_SESSION_TTL_SECS: i64 = 3600;

static OPENAI_IMPORT_SESSIONS: OnceLock<StdMutex<HashMap<String, OpenAIImportSession>>> =
    OnceLock::new();

#[derive(Clone)]
struct OpenAIImportSession {
    items: Vec<OpenAIImportItem>,
    created_at: i64,
}

#[derive(Clone)]
struct PreparedOpenAIImport {
    skipped_duplicates: usize,
    skipped_invalid: usize,
    items: Vec<OpenAIImportItem>,
}

#[derive(Clone, serde::Serialize)]
struct OpenAIImportProgressPayload {
    session_id: String,
    processed: usize,
    total: usize,
    success_count: usize,
    failed_count: usize,
    done: bool,
}

fn import_sessions() -> &'static StdMutex<HashMap<String, OpenAIImportSession>> {
    OPENAI_IMPORT_SESSIONS.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn now_unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn now_unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn prune_import_sessions(sessions: &mut HashMap<String, OpenAIImportSession>) {
    let now = now_unix_timestamp();
    sessions.retain(|_, session| now - session.created_at <= OPENAI_IMPORT_SESSION_TTL_SECS);
}

fn create_import_session(items: Vec<OpenAIImportItem>) -> String {
    let session_id = format!("openai-import-{}-{}", now_unix_nanos(), items.len());
    let mut sessions = import_sessions().lock().unwrap();
    prune_import_sessions(&mut sessions);
    sessions.insert(
        session_id.clone(),
        OpenAIImportSession {
            items,
            created_at: now_unix_timestamp(),
        },
    );
    session_id
}

fn take_import_session(session_id: &str) -> Option<Vec<OpenAIImportItem>> {
    let mut sessions = import_sessions().lock().unwrap();
    prune_import_sessions(&mut sessions);
    sessions.remove(session_id).map(|session| session.items)
}

fn emit_import_progress(
    app: &AppHandle,
    session_id: &str,
    processed: usize,
    total: usize,
    success_count: usize,
    failed_count: usize,
    done: bool,
) {
    let _ = app.emit(
        OPENAI_IMPORT_PROGRESS_EVENT,
        OpenAIImportProgressPayload {
            session_id: session_id.to_string(),
            processed,
            total,
            success_count,
            failed_count,
            done,
        },
    );
}

#[tauri::command]
pub async fn openai_generate_auth_url(
    state: State<'_, AppState>,
    redirect_uri: Option<String>,
) -> Result<OpenAIAuthUrlResult, String> {
    let (session_id, session, auth_url) = oauth::create_session_and_auth_url(redirect_uri)?;

    let mut sessions = state.openai_oauth_sessions.lock().unwrap();
    sessions.insert(session_id.clone(), session);

    Ok(OpenAIAuthUrlResult {
        auth_url,
        session_id,
    })
}

#[tauri::command]
pub async fn openai_exchange_code(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    code: String,
    redirect_uri: Option<String>,
) -> Result<Account, String> {
    let session = {
        let mut sessions = state.openai_oauth_sessions.lock().unwrap();
        match sessions.get(&session_id) {
            Some(session) if !oauth::is_session_expired(session) => session.clone(),
            _ => {
                sessions.remove(&session_id);
                return Err("session not found or expired".to_string());
            }
        }
    };

    let resolved_redirect_uri = redirect_uri.unwrap_or(session.redirect_uri.clone());
    let token = oauth::exchange_code(&code, &session.code_verifier, &resolved_redirect_uri).await?;
    let user_info = token.id_token.as_deref().and_then(oauth::parse_id_token);
    let openai_auth_json = token
        .id_token
        .as_deref()
        .and_then(oauth::extract_openai_auth_json);

    {
        let mut sessions = state.openai_oauth_sessions.lock().unwrap();
        sessions.remove(&session_id);
    } // 锁在这里释放

    // 获取邮箱
    let email = user_info
        .as_ref()
        .and_then(|u| u.email.as_ref())
        .ok_or_else(|| "Failed to get email from token".to_string())?;

    // 获取 chatgpt_account_id
    let chatgpt_account_id = user_info
        .as_ref()
        .and_then(|u| u.chatgpt_account_id.clone());

    // 加载现有账号用于去重检查
    let existing_accounts = storage::list_accounts(&app).await.unwrap_or_default();

    println!("=== OpenAI Exchange Code ===");
    println!("Email: {}", email);
    println!("ChatGPT Account ID: {:?}", chatgpt_account_id);

    // 检查账号是否已存在（邮箱和 account_id 都相同）
    if Account::is_duplicate(&email, &chatgpt_account_id, &existing_accounts) {
        return Err("该账号已存在".to_string());
    }

    // 生成唯一的邮箱（相同邮箱不同 account_id 时添加序号）
    let unique_email =
        Account::generate_unique_email(&email, &chatgpt_account_id, &existing_accounts);
    println!("Unique Email: {}", unique_email);

    // 构造 TokenData
    let now = chrono::Utc::now().timestamp();
    let token_data = TokenData::new(
        token.access_token.clone(),
        token.refresh_token,
        token.id_token.clone(),
        token.expires_in,
        now + token.expires_in,
        token.token_type,
    );

    // 创建账号
    let mut account = Account::new_oauth(
        unique_email,
        token_data,
        chatgpt_account_id.clone(),
        user_info.as_ref().and_then(|u| u.chatgpt_user_id.clone()),
        user_info.as_ref().and_then(|u| u.organization_id.clone()),
    );
    account.openai_auth_json = openai_auth_json;

    // 保存账号到本地
    storage::save_account(&app, &account).await?;

    Ok(account)
}

#[tauri::command]
pub async fn openai_refresh_token(refresh_token: String) -> Result<OpenAITokenInfo, String> {
    let token = oauth::refresh_token(&refresh_token).await?;
    let user_info = token.id_token.as_deref().and_then(oauth::parse_id_token);
    let mut info = oauth::build_token_info(token, user_info)?;
    info.refresh_token = info.refresh_token.or(Some(refresh_token));
    Ok(info)
}

/// 列出所有 OpenAI 账号
#[tauri::command]
pub async fn openai_list_accounts(app: AppHandle) -> Result<Vec<Account>, String> {
    storage::list_accounts(&app).await
}

/// 加载单个 OpenAI 账号
#[tauri::command]
pub async fn openai_load_account(app: AppHandle, account_id: String) -> Result<Account, String> {
    storage::load_account(&app, &account_id).await
}

/// 保存 OpenAI 账号
#[tauri::command]
pub async fn openai_save_account(app: AppHandle, account: Account) -> Result<(), String> {
    storage::save_account(&app, &account).await
}

/// 删除 OpenAI 账号
#[tauri::command]
pub async fn openai_delete_account(app: AppHandle, account_id: String) -> Result<bool, String> {
    storage::delete_account(&app, &account_id).await
}

/// 获取当前 OpenAI 账号 ID
#[tauri::command]
pub async fn openai_get_current_account_id(app: AppHandle) -> Result<Option<String>, String> {
    storage::get_current_account_id(&app).await
}

/// 设置当前 OpenAI 账号 ID
#[tauri::command]
pub async fn openai_set_current_account_id(
    app: AppHandle,
    account_id: Option<String>,
) -> Result<(), String> {
    storage::set_current_account_id(&app, account_id).await
}

fn ensure_openai_account_can_fetch_quota(account: &Account) -> Result<(), String> {
    account_module::ensure_refreshable_oauth_account(account, "quota fetching")
}

fn ensure_openai_account_can_refresh_token(account: &Account) -> Result<(), String> {
    account_module::ensure_refreshable_oauth_account(account, "token refresh")
}

/// 刷新账号配额，返回更新后的完整账户数据
#[tauri::command]
pub async fn openai_fetch_quota(app: AppHandle, account_id: String) -> Result<Account, String> {
    account_module::with_account_refresh_lock(&account_id, || async {
        let mut acc = storage::load_account(&app, &account_id).await?;

        ensure_openai_account_can_fetch_quota(&acc)?;

        match account_module::fetch_quota_with_retry(&mut acc).await {
            Ok(quota) => acc.update_quota(quota),
            Err(e) => {
                // 保存状态变更（rt_invalid、token 更新等）后返回错误
                let _ = storage::save_account(&app, &acc).await;
                return Err(e);
            }
        }

        account_module::backfill_openai_auth_json_if_missing(&mut acc);
        storage::save_account(&app, &acc).await?;

        storage::load_account(&app, &account_id).await
    })
    .await
}

#[derive(serde::Serialize)]
pub struct RefreshStats {
    total: usize,
    success: usize,
    failed: usize,
    details: Vec<String>,
}

/// 刷新所有账号配额
#[tauri::command]
pub async fn openai_refresh_all_quotas(app: AppHandle) -> Result<RefreshStats, String> {
    let accounts = storage::list_accounts(&app).await?;
    let mut success = 0;
    let mut failed = 0;
    let mut details = Vec::new();

    for account in accounts {
        if account.rt_invalid {
            continue;
        }
        let account_id = account.id.clone();
        match account_module::with_account_refresh_lock(&account_id, || async {
            let mut account = storage::load_account(&app, &account_id).await?;
            if account.account_type == AccountType::API || account.rt_invalid {
                return Ok(false);
            }

            match account_module::refresh_quota_and_backfill(&mut account).await {
                Ok(_) => {
                    storage::save_account(&app, &account)
                        .await
                        .map_err(|e| format!("Account {}: Failed to save: {}", account.email, e))?;
                    Ok(true)
                }
                Err(e) => {
                    let _ = storage::save_account(&app, &account).await;
                    Err(format!("Account {}: {}", account.email, e))
                }
            }
        })
        .await
        {
            Ok(true) => {
                success += 1;
            }
            Ok(false) => {}
            Err(e) => {
                failed += 1;
                details.push(e);
            }
        }
    }

    Ok(RefreshStats {
        total: success + failed,
        success,
        failed,
        details,
    })
}

#[derive(serde::Serialize)]
pub struct TokenRefreshResult {
    pub account: Account,
    pub refreshed: bool,
}

#[derive(serde::Serialize)]
pub struct TokenRefreshStats {
    total: usize,
    refreshed: usize,
    skipped: usize,
    failed: usize,
    details: Vec<String>,
}

#[tauri::command]
pub async fn openai_refresh_account_token(
    app: AppHandle,
    account_id: String,
    refresh_window_secs: Option<i64>,
    force: Option<bool>,
) -> Result<TokenRefreshResult, String> {
    account_module::with_account_refresh_lock(&account_id, || async {
        let mut account = storage::load_account(&app, &account_id).await?;

        if account.account_type == AccountType::API {
            return Ok(TokenRefreshResult {
                account,
                refreshed: false,
            });
        }

        ensure_openai_account_can_refresh_token(&account)?;

        let window_secs = refresh_window_secs.unwrap_or(300);
        let force = force.unwrap_or(false);

        let refreshed =
            match account_module::refresh_token_if_needed(&mut account, window_secs, force).await {
                Ok(refreshed) => refreshed,
                Err(e) => {
                    let _ = storage::save_account(&app, &account).await;
                    return Err(e);
                }
            };

        if refreshed {
            account_module::backfill_openai_auth_json_if_missing(&mut account);
            storage::save_account(&app, &account).await?;
        }

        let updated = storage::load_account(&app, &account_id).await?;
        Ok(TokenRefreshResult {
            account: updated,
            refreshed,
        })
    })
    .await
}

#[tauri::command]
pub async fn openai_refresh_all_tokens(
    app: AppHandle,
    refresh_window_secs: Option<i64>,
    force: Option<bool>,
) -> Result<TokenRefreshStats, String> {
    let mut accounts = storage::list_accounts(&app).await?;
    let window_secs = refresh_window_secs.unwrap_or(300);
    let force = force.unwrap_or(false);

    // 过滤掉 API 账号
    accounts.retain(|a| a.account_type != AccountType::API);

    let mut refreshed = 0;
    let mut skipped = 0;
    let mut failed = 0;
    let mut details = Vec::new();

    for account in accounts {
        let account_id = account.id.clone();
        match account_module::with_account_refresh_lock(&account_id, || async {
            let mut account = storage::load_account(&app, &account_id).await?;
            if account.account_type == AccountType::API || account.rt_invalid {
                return Ok(None);
            }

            match account_module::refresh_token_if_needed(&mut account, window_secs, force).await {
                Ok(true) => {
                    account_module::backfill_openai_auth_json_if_missing(&mut account);
                    storage::save_account(&app, &account)
                        .await
                        .map_err(|e| format!("Account {}: Failed to save: {}", account.email, e))?;
                    Ok(Some(true))
                }
                Ok(false) => Ok(Some(false)),
                Err(e) => {
                    let _ = storage::save_account(&app, &account).await;
                    Err(format!("Account {}: {}", account.email, e))
                }
            }
        })
        .await
        {
            Ok(Some(true)) => {
                refreshed += 1;
            }
            Ok(Some(false)) | Ok(None) => {
                skipped += 1;
            }
            Err(e) => {
                failed += 1;
                details.push(e);
            }
        }
    }

    Ok(TokenRefreshStats {
        total: refreshed + skipped + failed,
        refreshed,
        skipped,
        failed,
        details,
    })
}

/// 直接从本地文件加载账号（返回 JSON 字符串）
#[tauri::command]
pub async fn openai_load_accounts_json(app: AppHandle) -> Result<String, String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;

    let storage_path = app_data_dir.join("openai_accounts.json");

    if storage_path.exists() {
        let content = fs::read_to_string(&storage_path)
            .map_err(|e| format!("Failed to read accounts file: {}", e))?;

        if content.trim().is_empty() {
            return Ok(r#"{"accounts":[],"current_account_id":null}"#.to_string());
        }

        Ok(content)
    } else {
        Ok(r#"{"accounts":[],"current_account_id":null}"#.to_string())
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct OpenAIImportSourceFile {
    name: String,
    content: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum OpenAIImportItem {
    Rt {
        value: String,
        source_name: String,
    },
    Cpa {
        email: String,
        account_id: Option<String>,
        access_token: String,
        refresh_token: Option<String>,
        id_token: Option<String>,
        source_name: String,
    },
}

#[derive(serde::Serialize)]
pub struct OpenAIImportPreview {
    selected_files: usize,
    skipped_duplicates: usize,
    skipped_invalid: usize,
    total_items: usize,
    session_id: String,
    preview_truncated: bool,
    items: Vec<OpenAIImportItem>,
}

#[derive(serde::Serialize)]
pub struct OpenAIImportResultItem {
    success: bool,
    email: String,
    error: Option<String>,
}

#[derive(serde::Serialize)]
pub struct OpenAIBatchImportResult {
    success_count: usize,
    failed_count: usize,
    total: usize,
    results: Vec<OpenAIImportResultItem>,
    account_ids: Vec<String>,
    result_sample_mode: String,
    results_truncated: bool,
    session_id: Option<String>,
}

#[derive(Clone)]
struct ScoredImportCandidate {
    item: OpenAIImportItem,
    last_refresh: Option<String>,
    expired: Option<String>,
}

fn parse_optional_string(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn normalize_refresh_token_item(value: &str, source_name: &str) -> Option<OpenAIImportItem> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(OpenAIImportItem::Rt {
            value: trimmed.to_string(),
            source_name: source_name.to_string(),
        })
    }
}

fn normalize_import_candidate(
    value: &serde_json::Value,
    source_name: &str,
) -> Option<ScoredImportCandidate> {
    let item = if let Some(access_token) = parse_optional_string(value, "access_token") {
        OpenAIImportItem::Cpa {
            email: parse_optional_string(value, "email").unwrap_or_default(),
            account_id: parse_optional_string(value, "account_id"),
            access_token,
            refresh_token: parse_optional_string(value, "refresh_token"),
            id_token: parse_optional_string(value, "id_token"),
            source_name: source_name.to_string(),
        }
    } else if let Some(token) = value.get("token") {
        if matches!(
            value
                .get("account_type")
                .and_then(serde_json::Value::as_str),
            Some("api")
        ) {
            return None;
        }

        let access_token = parse_optional_string(token, "access_token")?;
        OpenAIImportItem::Cpa {
            email: parse_optional_string(value, "email").unwrap_or_default(),
            account_id: parse_optional_string(value, "chatgpt_account_id")
                .or_else(|| parse_optional_string(value, "account_id")),
            access_token,
            refresh_token: parse_optional_string(token, "refresh_token"),
            id_token: parse_optional_string(token, "id_token"),
            source_name: source_name.to_string(),
        }
    } else {
        return None;
    };

    Some(ScoredImportCandidate {
        item,
        last_refresh: parse_optional_string(value, "last_refresh"),
        expired: parse_optional_string(value, "expired"),
    })
}

fn import_item_key(item: &OpenAIImportItem) -> String {
    match item {
        OpenAIImportItem::Rt { value, .. } => format!("rt::{}", value.trim()),
        OpenAIImportItem::Cpa {
            email,
            account_id,
            refresh_token,
            access_token,
            ..
        } => {
            let email = email.trim().to_lowercase();
            let account_id = account_id.as_deref().unwrap_or("").trim().to_lowercase();

            if !email.is_empty() || !account_id.is_empty() {
                format!("cpa::{email}::{account_id}")
            } else if let Some(refresh_token) = refresh_token
                .as_deref()
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                format!("cpa_rt::{refresh_token}")
            } else {
                format!("cpa_at::{}", access_token.trim())
            }
        }
    }
}

fn compare_candidate_recency(
    left: &ScoredImportCandidate,
    right: &ScoredImportCandidate,
) -> std::cmp::Ordering {
    (
        left.last_refresh.as_deref().unwrap_or(""),
        left.expired.as_deref().unwrap_or(""),
    )
        .cmp(&(
            right.last_refresh.as_deref().unwrap_or(""),
            right.expired.as_deref().unwrap_or(""),
        ))
}

fn import_item_sort_key(item: &OpenAIImportItem) -> (u8, String, String) {
    match item {
        OpenAIImportItem::Cpa {
            email, source_name, ..
        } => (0, email.to_lowercase(), source_name.to_lowercase()),
        OpenAIImportItem::Rt { value, source_name } => (
            1,
            source_name.to_lowercase(),
            format!(
                "{}::{}",
                value.len(),
                &value.chars().take(8).collect::<String>()
            ),
        ),
    }
}

fn import_item_display_name(item: &OpenAIImportItem) -> String {
    match item {
        OpenAIImportItem::Cpa {
            email, source_name, ..
        } => {
            if email.trim().is_empty() {
                source_name.clone()
            } else {
                email.clone()
            }
        }
        OpenAIImportItem::Rt { source_name, .. } => source_name.clone(),
    }
}

fn preview_import_sources(
    files: Vec<OpenAIImportSourceFile>,
) -> Result<PreparedOpenAIImport, String> {
    if files.is_empty() {
        return Err("No files selected".to_string());
    }

    let mut skipped_duplicates = 0usize;
    let mut skipped_invalid = 0usize;
    let mut cpa_items: HashMap<String, ScoredImportCandidate> = HashMap::new();
    let mut rt_items: HashMap<String, OpenAIImportItem> = HashMap::new();

    for file in &files {
        let source_name = file.name.trim();
        let source_name = if source_name.is_empty() {
            "import.json"
        } else {
            source_name
        };

        let content = file
            .content
            .strip_prefix('\u{feff}')
            .unwrap_or(&file.content);
        let json: serde_json::Value = match serde_json::from_str(content) {
            Ok(value) => value,
            Err(_) => {
                skipped_invalid += 1;
                continue;
            }
        };

        let mut candidates = Vec::new();
        match &json {
            serde_json::Value::Array(items) => {
                for item in items {
                    match item {
                        serde_json::Value::String(value) => {
                            if let Some(candidate) =
                                normalize_refresh_token_item(value, source_name)
                            {
                                candidates.push(candidate);
                            } else {
                                skipped_invalid += 1;
                            }
                        }
                        other => {
                            if let Some(candidate) = normalize_import_candidate(other, source_name)
                            {
                                let key = import_item_key(&candidate.item);
                                match cpa_items.get_mut(&key) {
                                    Some(existing) => {
                                        skipped_duplicates += 1;
                                        if compare_candidate_recency(&candidate, existing).is_gt() {
                                            *existing = candidate;
                                        }
                                    }
                                    None => {
                                        cpa_items.insert(key, candidate);
                                    }
                                }
                            } else {
                                skipped_invalid += 1;
                            }
                        }
                    }
                }
            }
            serde_json::Value::String(value) => {
                if let Some(candidate) = normalize_refresh_token_item(value, source_name) {
                    candidates.push(candidate);
                } else {
                    skipped_invalid += 1;
                }
            }
            other => {
                if let Some(candidate) = normalize_import_candidate(other, source_name) {
                    let key = import_item_key(&candidate.item);
                    match cpa_items.get_mut(&key) {
                        Some(existing) => {
                            skipped_duplicates += 1;
                            if compare_candidate_recency(&candidate, existing).is_gt() {
                                *existing = candidate;
                            }
                        }
                        None => {
                            cpa_items.insert(key, candidate);
                        }
                    }
                } else {
                    skipped_invalid += 1;
                }
            }
        }

        for candidate in candidates {
            let key = import_item_key(&candidate);
            if rt_items.insert(key, candidate).is_some() {
                skipped_duplicates += 1;
            }
        }
    }

    let mut items = cpa_items
        .into_values()
        .map(|candidate| candidate.item)
        .collect::<Vec<_>>();
    items.extend(rt_items.into_values());
    items.sort_by_key(import_item_sort_key);

    if items.is_empty() {
        return Err("No valid account data found in selected files".to_string());
    }

    Ok(PreparedOpenAIImport {
        skipped_duplicates,
        skipped_invalid,
        items,
    })
}

fn create_import_preview(
    selected_files: usize,
    prepared: PreparedOpenAIImport,
) -> OpenAIImportPreview {
    let total_items = prepared.items.len();
    let preview_truncated = total_items > OPENAI_IMPORT_PREVIEW_LIMIT;
    let preview_items = prepared
        .items
        .iter()
        .take(OPENAI_IMPORT_PREVIEW_LIMIT)
        .cloned()
        .collect::<Vec<_>>();
    let session_id = create_import_session(prepared.items);

    OpenAIImportPreview {
        selected_files,
        skipped_duplicates: prepared.skipped_duplicates,
        skipped_invalid: prepared.skipped_invalid,
        total_items,
        session_id,
        preview_truncated,
        items: preview_items,
    }
}

async fn openai_add_account_internal(
    _app: &AppHandle,
    refresh_token: String,
    existing_accounts: &mut Vec<Account>,
) -> Result<Account, String> {
    // 1. 使用 refresh_token 获取 access_token
    let token_res = oauth::refresh_token(&refresh_token).await?;

    println!("=== OpenAI Add Account id_token Debug ===");
    if let Some(id_token) = token_res.id_token.as_deref() {
        if let Some(payload) = id_token.split('.').nth(1) {
            match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.as_bytes()) {
                Ok(decoded) => match serde_json::from_slice::<serde_json::Value>(&decoded) {
                    Ok(claims) => match serde_json::to_string_pretty(&claims) {
                        Ok(pretty) => println!("Decoded id_token claims:\n{}", pretty),
                        Err(err) => {
                            println!("Failed to pretty-print id_token claims: {}", err);
                            println!("Decoded id_token claims (compact): {}", claims);
                        }
                    },
                    Err(err) => println!("Failed to parse id_token claims JSON: {}", err),
                },
                Err(err) => println!("Failed to decode id_token payload: {}", err),
            }
        } else {
            println!("Invalid id_token format: missing payload segment");
        }
    } else {
        println!("Refresh token response does not contain id_token");
    }

    let user_info = token_res
        .id_token
        .as_deref()
        .and_then(oauth::parse_id_token);
    let openai_auth_json = token_res
        .id_token
        .as_deref()
        .and_then(oauth::extract_openai_auth_json);
    println!("Parsed OpenAIUserInfo: {:?}", user_info);

    let chatgpt_account_id = user_info
        .as_ref()
        .and_then(|u| u.chatgpt_account_id.clone());
    let email = user_info
        .as_ref()
        .and_then(|u| u.email.as_ref())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "Failed to get email from token".to_string())?;

    println!("=== OpenAI Add Account ===");
    println!("Email: {}", email);
    println!("ChatGPT Account ID: {:?}", chatgpt_account_id);

    if Account::is_duplicate(&email, &chatgpt_account_id, existing_accounts) {
        return Err("该账号已存在".to_string());
    }

    let unique_email =
        Account::generate_unique_email(&email, &chatgpt_account_id, existing_accounts);
    println!("Unique Email: {}", unique_email);

    let now = chrono::Utc::now().timestamp();
    let token = TokenData::new(
        token_res.access_token.clone(),
        token_res
            .refresh_token
            .clone()
            .or(Some(refresh_token.clone())),
        token_res.id_token.clone(),
        token_res.expires_in,
        now + token_res.expires_in,
        token_res.token_type,
    );

    let mut account = Account::new_oauth(
        unique_email,
        token,
        chatgpt_account_id.clone(),
        user_info.as_ref().and_then(|u| u.chatgpt_user_id.clone()),
        user_info.as_ref().and_then(|u| u.organization_id.clone()),
    );
    account.openai_auth_json = openai_auth_json;

    existing_accounts.push(account.clone());

    Ok(account)
}

async fn openai_import_account_direct_internal(
    _app: &AppHandle,
    email: String,
    account_id: Option<String>,
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    existing_accounts: &mut Vec<Account>,
) -> Result<Account, String> {
    let chatgpt_account_id = account_id.clone().or_else(|| {
        id_token
            .as_deref()
            .and_then(oauth::parse_id_token)
            .and_then(|u| u.chatgpt_account_id)
    });

    if Account::is_duplicate(&email, &chatgpt_account_id, existing_accounts) {
        return Err(format!("账号已存在: {}", email));
    }

    let unique_email =
        Account::generate_unique_email(&email, &chatgpt_account_id, existing_accounts);

    let user_info = id_token.as_deref().and_then(oauth::parse_id_token);
    let openai_auth_json = id_token
        .as_deref()
        .and_then(oauth::extract_openai_auth_json);

    let now = chrono::Utc::now().timestamp();
    let expires_at = parse_jwt_exp(&access_token).unwrap_or(now + 864000);
    let expires_in = (expires_at - now).max(0);

    let token = TokenData::new(
        access_token,
        refresh_token,
        id_token,
        expires_in,
        expires_at,
        Some("Bearer".to_string()),
    );

    let mut account = Account::new_oauth(
        unique_email,
        token,
        chatgpt_account_id,
        user_info.as_ref().and_then(|u| u.chatgpt_user_id.clone()),
        user_info.as_ref().and_then(|u| u.organization_id.clone()),
    );
    account.openai_auth_json = openai_auth_json;

    existing_accounts.push(account.clone());

    Ok(account)
}

async fn flush_import_accounts(
    app: &AppHandle,
    pending_accounts: &mut Vec<Account>,
) -> Result<(), String> {
    if pending_accounts.is_empty() {
        return Ok(());
    }

    storage::save_accounts_batch(app, pending_accounts).await?;
    pending_accounts.clear();
    Ok(())
}

#[tauri::command]
pub async fn openai_preview_import_files(
    files: Vec<OpenAIImportSourceFile>,
) -> Result<OpenAIImportPreview, String> {
    let selected_files = files.len();
    let prepared = preview_import_sources(files)?;
    Ok(create_import_preview(selected_files, prepared))
}

#[tauri::command]
pub async fn openai_preview_import_paths(
    paths: Vec<String>,
) -> Result<OpenAIImportPreview, String> {
    if paths.is_empty() {
        return Err("No files selected".to_string());
    }

    let mut files = Vec::with_capacity(paths.len());
    for raw_path in paths {
        let path = raw_path.trim();
        if path.is_empty() {
            continue;
        }

        let source_name = std::path::Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("import.json")
            .to_string();

        let content = fs::read_to_string(path)
            .map_err(|error| format!("Failed to read {}: {}", source_name, error))?;
        files.push(OpenAIImportSourceFile {
            name: source_name,
            content,
        });
    }

    let selected_files = files.len();
    let prepared = preview_import_sources(files)?;
    Ok(create_import_preview(selected_files, prepared))
}

#[tauri::command]
pub async fn openai_import_accounts_batch(
    app: AppHandle,
    session_id: Option<String>,
    items: Option<Vec<OpenAIImportItem>>,
) -> Result<OpenAIBatchImportResult, String> {
    let session_id = session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let items = if let Some(ref active_session_id) = session_id {
        take_import_session(active_session_id)
            .ok_or_else(|| "Import session expired or not found".to_string())?
    } else {
        items.unwrap_or_default()
    };

    if items.is_empty() {
        return Err("No accounts to import".to_string());
    }

    let total = items.len();
    let mut existing_accounts = storage::list_accounts(&app).await.unwrap_or_default();
    let mut results = Vec::new();
    let mut account_ids = Vec::new();
    let mut pending_accounts = Vec::new();
    let mut success_count = 0usize;
    let mut failed_count = 0usize;
    let result_sample_mode = if total > OPENAI_IMPORT_RESULT_LIMIT {
        "failed".to_string()
    } else {
        "all".to_string()
    };
    let mut results_truncated = false;

    if let Some(ref active_session_id) = session_id {
        emit_import_progress(
            &app,
            active_session_id,
            0,
            total,
            success_count,
            failed_count,
            false,
        );
    }

    for (index, item) in items.into_iter().enumerate() {
        let label = import_item_display_name(&item);
        let result = match item {
            OpenAIImportItem::Rt { value, .. } => {
                openai_add_account_internal(&app, value, &mut existing_accounts).await
            }
            OpenAIImportItem::Cpa {
                email,
                account_id,
                access_token,
                refresh_token,
                id_token,
                ..
            } => {
                openai_import_account_direct_internal(
                    &app,
                    email,
                    account_id,
                    access_token,
                    refresh_token,
                    id_token,
                    &mut existing_accounts,
                )
                .await
            }
        };

        match result {
            Ok(account) => {
                account_ids.push(account.id.clone());
                pending_accounts.push(account.clone());
                if result_sample_mode == "all" {
                    if results.len() < OPENAI_IMPORT_RESULT_LIMIT {
                        results.push(OpenAIImportResultItem {
                            success: true,
                            email: account.email,
                            error: None,
                        });
                    } else {
                        results_truncated = true;
                    }
                }
                success_count += 1;
            }
            Err(error) => {
                if results.len() < OPENAI_IMPORT_RESULT_LIMIT {
                    results.push(OpenAIImportResultItem {
                        success: false,
                        email: label,
                        error: Some(error),
                    });
                } else {
                    results_truncated = true;
                }
                failed_count += 1;
            }
        }

        let processed = index + 1;

        if pending_accounts.len() >= OPENAI_IMPORT_SAVE_BATCH_SIZE || processed == total {
            flush_import_accounts(&app, &mut pending_accounts).await?;
        }

        if let Some(ref active_session_id) = session_id {
            let should_emit =
                processed == total || processed % OPENAI_IMPORT_PROGRESS_EMIT_INTERVAL == 0;
            if should_emit {
                emit_import_progress(
                    &app,
                    active_session_id,
                    processed,
                    total,
                    success_count,
                    failed_count,
                    processed == total,
                );
            }
        }
    }

    flush_import_accounts(&app, &mut pending_accounts).await?;

    Ok(OpenAIBatchImportResult {
        success_count,
        failed_count,
        total,
        results,
        account_ids,
        result_sample_mode,
        results_truncated,
        session_id,
    })
}

/// 添加账号（使用 refresh_token，邮箱必须来自 id_token）
#[tauri::command]
pub async fn openai_add_account(app: AppHandle, refresh_token: String) -> Result<Account, String> {
    let mut existing_accounts = storage::list_accounts(&app).await.unwrap_or_default();
    let account = openai_add_account_internal(&app, refresh_token, &mut existing_accounts).await?;
    storage::save_account(&app, &account).await?;
    Ok(account)
}

/// 从 JWT 的 payload 中解析 exp 字段
fn parse_jwt_exp(jwt: &str) -> Option<i64> {
    let payload = jwt.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.as_bytes())
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    claims.get("exp")?.as_i64()
}

/// 直接导入 CPA 格式账号（无需调用 OpenAI API）
#[tauri::command]
pub async fn openai_import_account_direct(
    app: AppHandle,
    email: String,
    account_id: Option<String>,
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
) -> Result<Account, String> {
    let mut existing_accounts = storage::list_accounts(&app).await.unwrap_or_default();
    let account = openai_import_account_direct_internal(
        &app,
        email,
        account_id,
        access_token,
        refresh_token,
        id_token,
        &mut existing_accounts,
    )
    .await?;
    storage::save_account(&app, &account).await?;
    Ok(account)
}

/// 添加 API 类型账号
#[tauri::command]
pub async fn openai_add_api_account(
    app: AppHandle,
    model_provider: String,
    model: String,
    reasoning_effort: Option<String>,
    wire_api: Option<String>,
    base_url: String,
    key: String,
) -> Result<Account, String> {
    use crate::platforms::openai::models::account::{Account, ApiConfig};

    // wire_api 默认值统一在此处处理
    let wire_api_value = wire_api
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| "responses".to_string());

    let api_config = ApiConfig {
        model_provider: if model_provider.is_empty() {
            None
        } else {
            Some(model_provider)
        },
        model: if model.is_empty() { None } else { Some(model) },
        model_reasoning_effort: reasoning_effort.filter(|s| !s.is_empty()),
        wire_api: Some(wire_api_value),
        base_url: if base_url.is_empty() {
            None
        } else {
            Some(base_url)
        },
        key: if key.is_empty() { None } else { Some(key) },
    };

    // 生成唯一 ID
    let id = format!("api_{}", chrono::Utc::now().timestamp_millis());

    // 使用 model_provider 作为邮箱显示名称
    let email = api_config
        .model_provider
        .as_deref()
        .unwrap_or("API Account")
        .to_string();

    let account = Account::new_api(id, email, api_config);

    // 保存账号
    storage::save_account(&app, &account).await?;

    Ok(account)
}

/// 更新 API 类型账号
#[tauri::command]
pub async fn openai_update_api_account(
    app: AppHandle,
    account_id: String,
    model_provider: String,
    model: String,
    reasoning_effort: Option<String>,
    wire_api: Option<String>,
    base_url: String,
    key: String,
) -> Result<Account, String> {
    use crate::platforms::openai::models::account::{AccountType, ApiConfig};

    // 加载现有账号
    let mut account = storage::load_account(&app, &account_id).await?;

    // 确保是 API 类型账号
    if account.account_type != AccountType::API {
        return Err("Only API accounts can be updated with this command".to_string());
    }

    // wire_api 默认值
    let wire_api_value = wire_api
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| "responses".to_string());

    // 更新 API 配置
    let api_config = ApiConfig {
        model_provider: if model_provider.is_empty() {
            None
        } else {
            Some(model_provider.clone())
        },
        model: if model.is_empty() { None } else { Some(model) },
        model_reasoning_effort: reasoning_effort.filter(|s| !s.is_empty()),
        wire_api: Some(wire_api_value),
        base_url: if base_url.is_empty() {
            None
        } else {
            Some(base_url)
        },
        key: if key.is_empty() { None } else { Some(key) },
    };

    // 更新账号的 api_config 和 email
    account.api_config = Some(api_config);
    account.email = if !model_provider.is_empty() {
        model_provider
    } else {
        "API Account".to_string()
    };
    account.updated_at = chrono::Utc::now().timestamp();

    // 保存账号
    storage::save_account(&app, &account).await?;

    Ok(account)
}

/// 保存多个账号
#[tauri::command]
pub async fn openai_save_accounts(app: AppHandle, accounts: Vec<Account>) -> Result<(), String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;

    let storage_path = app_data_dir.join("openai_accounts.json");

    // 获取 current_account_id
    let current_id = storage::get_current_account_id(&app).await?;

    let data = serde_json::json!({
        "accounts": accounts,
        "current_account_id": current_id
    });

    let content = serde_json::to_string_pretty(&data)
        .map_err(|e| format!("Failed to serialize accounts: {}", e))?;

    fs::write(&storage_path, content)
        .map_err(|e| format!("Failed to write accounts file: {}", e))?;

    Ok(())
}

/// 更新账号
#[tauri::command]
pub async fn openai_update_account(app: AppHandle, account: Account) -> Result<(), String> {
    storage::save_account(&app, &account).await
}

/// 刷新账号（刷新 token）
#[tauri::command]
pub async fn openai_refresh_account(app: AppHandle, account_id: String) -> Result<Account, String> {
    account_module::with_account_refresh_lock(&account_id, || async {
        let mut acc = storage::load_account(&app, &account_id).await?;

        if acc.account_type == AccountType::API {
            return Err("API accounts do not support token refresh".to_string());
        }
        ensure_openai_account_can_refresh_token(&acc)?;

        // 刷新 token（强制刷新，窗口 0）
        match account_module::refresh_token_if_needed(&mut acc, 0, true).await {
            Ok(true) => {
                if let Some(id_token) = &acc.token.as_ref().and_then(|t| t.id_token.as_ref()) {
                    if let Some(user_info) = oauth::parse_id_token(id_token) {
                        if let Some(new_chatgpt_id) = user_info.chatgpt_account_id {
                            acc.chatgpt_account_id = Some(new_chatgpt_id);
                        }
                    }
                }
                account_module::backfill_openai_auth_json_if_missing(&mut acc);
                storage::save_account(&app, &acc).await?;
            }
            Ok(false) => {}
            Err(e) => {
                let _ = storage::save_account(&app, &acc).await;
                return Err(e);
            }
        }

        Ok(acc)
    })
    .await
}

/// 启动 OAuth 授权流程（使用本地服务器自动处理回调）
#[tauri::command]
pub async fn openai_start_oauth_login(app: AppHandle) -> Result<Account, String> {
    println!("开始 OpenAI OAuth 授权流程...");

    // 启动 OAuth 流程获取账号
    let mut account = oauth_server::start_oauth_flow(app.clone()).await?;

    println!("=== OpenAI OAuth Login ===");
    println!("Email: {}", account.email);
    println!("ChatGPT Account ID: {:?}", account.chatgpt_account_id);

    // 加载现有账号用于去重检查
    let existing_accounts = storage::list_accounts(&app).await.unwrap_or_default();

    // 检查账号是否已存在（邮箱和 account_id 都相同）
    if Account::is_duplicate(
        &account.email,
        &account.chatgpt_account_id,
        &existing_accounts,
    ) {
        return Err("该账号已存在".to_string());
    }

    // 生成唯一的邮箱（相同邮箱不同 account_id 时添加序号）
    let unique_email = Account::generate_unique_email(
        &account.email,
        &account.chatgpt_account_id,
        &existing_accounts,
    );

    // 如果邮箱需要修改（添加了序号），则更新
    if unique_email != account.email {
        println!("邮箱去重: {} -> {}", account.email, unique_email);
        account.email = unique_email;
    }

    // 保存账号到本地
    storage::save_account(&app, &account).await?;

    println!("OpenAI OAuth 授权完成，账号已保存: {}", account.email);

    Ok(account)
}

/// 取消 OAuth 授权流程
#[tauri::command]
pub async fn openai_cancel_oauth_login() -> Result<(), String> {
    oauth_server::cancel_oauth_flow();
    Ok(())
}

fn switch_codex_to_api_profile(
    app: &AppHandle,
    model_provider: &str,
    model: &str,
    reasoning_effort: Option<&str>,
    wire_api: Option<&str>,
    base_url: &str,
    api_key: &str,
) -> Result<(), String> {
    let model_provider = model_provider.trim();
    let model = model.trim();
    let base_url = base_url.trim();
    let api_key = api_key.trim();

    if model_provider.is_empty() {
        return Err("model_provider is required".to_string());
    }
    if model.is_empty() {
        return Err("model is required".to_string());
    }
    if base_url.is_empty() {
        return Err("base_url is required".to_string());
    }
    if api_key.is_empty() {
        return Err("api_key is required".to_string());
    }

    let wire_api_value = wire_api
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("responses");
    let reasoning_effort_value = reasoning_effort.map(str::trim).filter(|v| !v.is_empty());

    let home_dir = app
        .path()
        .home_dir()
        .map_err(|e| format!("Failed to get home directory: {}", e))?;

    let codex_dir = home_dir.join(".codex");
    let auth_file = codex_dir.join("auth.json");
    let config_file = codex_dir.join("config.toml");

    // 确保目录存在
    std::fs::create_dir_all(&codex_dir)
        .map_err(|e| format!("Failed to create .codex directory: {}", e))?;

    // 1. 处理 config.toml
    let mut config: toml::Table = if config_file.exists() {
        let content = std::fs::read_to_string(&config_file)
            .map_err(|e| format!("Failed to read config.toml: {}", e))?;
        toml::from_str(&content).map_err(|e| format!("Failed to parse config.toml: {}", e))?
    } else {
        toml::Table::new()
    };

    config.insert(
        "model_provider".to_string(),
        toml::Value::String(model_provider.to_string()),
    );
    config.insert("model".to_string(), toml::Value::String(model.to_string()));

    if let Some(value) = reasoning_effort_value {
        config.insert(
            "model_reasoning_effort".to_string(),
            toml::Value::String(value.to_string()),
        );
    } else {
        config.remove("model_reasoning_effort");
    }

    // 重建 [model_providers]，仅保留当前 provider，其他同级 provider 全部清理
    let mut provider_config = toml::Table::new();
    provider_config.insert(
        "name".to_string(),
        toml::Value::String(model_provider.to_string()),
    );
    provider_config.insert(
        "base_url".to_string(),
        toml::Value::String(base_url.to_string()),
    );
    provider_config.insert(
        "wire_api".to_string(),
        toml::Value::String(wire_api_value.to_string()),
    );
    let mut providers = toml::Table::new();
    providers.insert(
        model_provider.to_string(),
        toml::Value::Table(provider_config),
    );
    config.insert("model_providers".to_string(), toml::Value::Table(providers));

    let config_content = toml::to_string_pretty(&config)
        .map_err(|e| format!("Failed to serialize config.toml: {}", e))?;
    std::fs::write(&config_file, config_content)
        .map_err(|e| format!("Failed to write config.toml: {}", e))?;

    // 2. 处理 auth.json
    let mut auth: serde_json::Map<String, serde_json::Value> = if auth_file.exists() {
        let content = std::fs::read_to_string(&auth_file)
            .map_err(|e| format!("Failed to read auth.json: {}", e))?;
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse auth.json: {}", e))?
    } else {
        serde_json::Map::new()
    };

    auth.insert(
        "OPENAI_API_KEY".to_string(),
        serde_json::Value::String(api_key.to_string()),
    );
    auth.remove("tokens");

    let auth_content = serde_json::to_string_pretty(&auth)
        .map_err(|e| format!("Failed to serialize auth.json: {}", e))?;
    std::fs::write(&auth_file, auth_content)
        .map_err(|e| format!("Failed to write auth.json: {}", e))?;

    Ok(())
}

/// 直接切换 Codex API 配置（不新增账号）
#[tauri::command]
pub async fn codex_switch_account(
    app: AppHandle,
    model_provider: String,
    model: String,
    reasoning_effort: Option<String>,
    wire_api: Option<String>,
    base_url: String,
    api_key: String,
) -> Result<(), String> {
    switch_codex_to_api_profile(
        &app,
        &model_provider,
        &model,
        reasoning_effort.as_deref(),
        wire_api.as_deref(),
        &base_url,
        &api_key,
    )?;
    println!(
        "Codex profile switched directly: provider={}, model={}",
        model_provider.trim(),
        model.trim()
    );
    Ok(())
}

/// 切换 OpenAI 账号（写入 .codex/auth.json 并更新 current_account_id）
#[tauri::command]
pub async fn openai_switch_account(app: AppHandle, account_id: String) -> Result<(), String> {
    use crate::platforms::openai::models::account::AccountType;

    // 加载账号信息
    let account = storage::load_account(&app, &account_id).await?;

    if account.account_type != AccountType::API && account.rt_invalid {
        return Err("Invalid OAuth accounts cannot be switched".to_string());
    }

    // 获取用户主目录并构造 .codex 路径
    let home_dir = app
        .path()
        .home_dir()
        .map_err(|e| format!("Failed to get home directory: {}", e))?;

    let codex_dir = home_dir.join(".codex");
    let auth_file = codex_dir.join("auth.json");
    let config_file = codex_dir.join("config.toml");

    // 确保目录存在
    std::fs::create_dir_all(&codex_dir)
        .map_err(|e| format!("Failed to create .codex directory: {}", e))?;

    if account.account_type == AccountType::API {
        // ========== API 账号切换 ==========
        let api_config = account
            .api_config
            .as_ref()
            .ok_or("API account missing configuration".to_string())?;
        let provider_name = api_config
            .model_provider
            .as_deref()
            .ok_or("API account missing model_provider".to_string())?;
        let model_name = api_config
            .model
            .as_deref()
            .ok_or("API account missing model".to_string())?;
        let base_url = api_config
            .base_url
            .as_deref()
            .ok_or("API account missing base_url".to_string())?;
        let api_key = api_config
            .key
            .as_deref()
            .ok_or("API account missing key".to_string())?;

        switch_codex_to_api_profile(
            &app,
            provider_name,
            model_name,
            api_config.model_reasoning_effort.as_deref(),
            api_config.wire_api.as_deref(),
            base_url,
            api_key,
        )?;
    } else {
        // ========== OAuth 账号切换 ==========
        let token = account
            .token
            .as_ref()
            .ok_or("OAuth account missing token".to_string())?;

        // 1. 处理 auth.json
        let auth_json = serde_json::json!({
            "OPENAI_API_KEY": null,
            "tokens": {
                "id_token": token.id_token.clone(),
                "access_token": token.access_token.clone(),
                "refresh_token": token.refresh_token.clone(),
                "account_id": account.chatgpt_account_id
            },
            "last_refresh": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });

        let auth_content = serde_json::to_string_pretty(&auth_json)
            .map_err(|e| format!("Failed to serialize auth.json: {}", e))?;
        std::fs::write(&auth_file, auth_content)
            .map_err(|e| format!("Failed to write auth.json: {}", e))?;

        // 2. 处理 config.toml - 删除 API 相关字段
        if config_file.exists() {
            let content = std::fs::read_to_string(&config_file)
                .map_err(|e| format!("Failed to read config.toml: {}", e))?;
            let mut config: toml::Table = toml::from_str(&content)
                .map_err(|e| format!("Failed to parse config.toml: {}", e))?;

            // 删除 API 相关字段
            config.remove("model_provider");
            config.remove("model");
            config.remove("model_reasoning_effort");
            config.remove("model_providers");

            let config_content = toml::to_string_pretty(&config)
                .map_err(|e| format!("Failed to serialize config.toml: {}", e))?;
            std::fs::write(&config_file, config_content)
                .map_err(|e| format!("Failed to write config.toml: {}", e))?;
        }
    }

    // 更新 current_account_id
    storage::set_current_account_id(&app, Some(account_id.clone())).await?;

    println!(
        "OpenAI account switched: {} (type: {:?})",
        account.email, account.account_type
    );

    Ok(())
}

#[tauri::command]
pub async fn droid_switch_account(
    app: AppHandle,
    model: String,
    reasoning_effort: String,
    base_url: String,
    api_key: String,
) -> Result<(), String> {
    // 获取用户主目录
    let home_dir = app
        .path()
        .home_dir()
        .map_err(|e| format!("Failed to get home directory: {}", e))?;

    let factory_dir = home_dir.join(".factory");

    // 检查 .factory 目录是否存在
    if !factory_dir.exists() {
        return Err("Droid is not installed. Please install Droid first.".to_string());
    }

    let settings_file = factory_dir.join("settings.json");

    // 读取或创建 settings.json
    let mut settings: serde_json::Value = if settings_file.exists() {
        let content = std::fs::read_to_string(&settings_file)
            .map_err(|e| format!("Failed to read settings.json: {}", e))?;
        serde_json::from_str(&content)
            .map_err(|e| format!("Failed to parse settings.json: {}", e))?
    } else {
        serde_json::json!({})
    };

    // 生成 displayName: "o3" -> "O3", "gpt-5-codex" -> "Gpt5Codex"
    let display_name: String = model
        .split(|c: char| c == '-' || c == '_')
        .map(|s| {
            let mut chars = s.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        })
        .collect();

    let custom_id = format!("custom:{}-0", display_name);

    // 构建 customModel 对象
    let custom_model = serde_json::json!({
        "model": model,
        "id": custom_id,
        "displayName": display_name,
        "baseUrl": base_url,
        "apiKey": api_key,
        "provider": "openai",
        "maxOutputTokens": 16384
    });

    // 更新 customModels 数组：
    // 清理已有 OpenAI 自定义模型，仅保留当前切换目标，避免不断累积。
    let custom_models = settings
        .as_object_mut()
        .ok_or("settings.json is not an object")?
        .entry("customModels")
        .or_insert_with(|| serde_json::json!([]));

    if let Some(arr) = custom_models.as_array_mut() {
        arr.retain(|m| m.get("provider") != Some(&serde_json::json!("openai")));
        arr.push(custom_model);
    } else {
        *custom_models = serde_json::json!([custom_model]);
    }

    // 更新 sessionDefaultSettings
    settings
        .as_object_mut()
        .ok_or("settings.json is not an object")?
        .insert(
            "sessionDefaultSettings".to_string(),
            serde_json::json!({
                "model": custom_id,
                "reasoningEffort": reasoning_effort
            }),
        );

    // 写回文件
    let content = serde_json::to_string_pretty(&settings)
        .map_err(|e| format!("Failed to serialize settings.json: {}", e))?;
    std::fs::write(&settings_file, content)
        .map_err(|e| format!("Failed to write settings.json: {}", e))?;

    println!("Droid account switched: model={}, id={}", model, custom_id);

    Ok(())
}
