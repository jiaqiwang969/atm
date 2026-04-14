use crate::platforms::openai::models::{Account, AccountType, QuotaData, TokenData};
use crate::platforms::openai::modules::{oauth, quota};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use tokio::sync::Mutex as TokioMutex;

static ACCOUNT_REFRESH_LOCKS: LazyLock<StdMutex<HashMap<String, Arc<TokioMutex<()>>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

const INVALID_REFRESH_TOKEN_MESSAGE: &str =
    "Refresh token is invalid or already rotated; please sign in again";

fn get_account_refresh_lock(account_id: &str) -> Arc<TokioMutex<()>> {
    let mut locks = ACCOUNT_REFRESH_LOCKS.lock().unwrap();
    locks
        .entry(account_id.to_string())
        .or_insert_with(|| Arc::new(TokioMutex::new(())))
        .clone()
}

pub async fn with_account_refresh_lock<T, F, Fut>(account_id: &str, op: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    let lock = get_account_refresh_lock(account_id);
    let _guard = lock.lock().await;
    op().await
}

pub fn invalid_refresh_token_error_message() -> String {
    INVALID_REFRESH_TOKEN_MESSAGE.to_string()
}

pub fn is_invalid_refresh_token_error(error: &str) -> bool {
    error.contains("refresh_token_reused")
        || error.contains("invalid_grant")
        || error.contains(INVALID_REFRESH_TOKEN_MESSAGE)
}

pub fn is_transient_transport_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "error sending request for url",
        "error trying to connect",
        "connection closed via error",
        "connection reset",
        "connection refused",
        "connection aborted",
        "broken pipe",
        "unexpected eof",
        "peer closed connection",
        "operation timed out",
        "timed out",
        "deadline has elapsed",
        "dns error",
        "temporary failure in name resolution",
        "failed to lookup address information",
        "network is unreachable",
        "no route to host",
        "tls handshake eof",
        "proxy connect",
        "tunnel error",
        "channel closed",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

pub fn ensure_refreshable_oauth_account(account: &Account, action: &str) -> Result<(), String> {
    if account.account_type == AccountType::API {
        return Err(format!("API accounts do not support {}", action));
    }
    if account.rt_invalid {
        return Err(invalid_refresh_token_error_message());
    }
    Ok(())
}

/// 带有重试机制的配额查询
pub async fn fetch_quota_with_retry(account: &mut Account) -> Result<QuotaData, String> {
    ensure_refreshable_oauth_account(account, "quota fetching")?;

    // 1. 尝试刷新 Token（提前 5 天刷新），失败则 fallback 用现有 token
    match refresh_token_if_needed(account, 432000, false).await {
        Ok(_) => {}
        Err(e) => {
            if account.rt_invalid || is_invalid_refresh_token_error(&e) {
                return Err(invalid_refresh_token_error_message());
            }
        }
    }

    let access_token = account
        .token
        .as_ref()
        .map(|t| t.access_token.clone())
        .ok_or_else(|| "OAuth account missing token".to_string())?;

    // 2. 查询配额
    let result = quota::fetch_quota(&access_token, account.chatgpt_account_id.as_deref()).await;

    // 3. 处理 401 错误 - 强制刷新 token 后重试
    if let Err(ref e) = result {
        if e.contains("401") || e.contains("unauthorized") {
            match refresh_token_if_needed(account, 0, true).await {
                Ok(true) => {
                    let new_access_token =
                        account
                            .token
                            .as_ref()
                            .map(|t| t.access_token.clone())
                            .ok_or_else(|| "OAuth account missing token".to_string())?;

                    let retry = quota::fetch_quota(
                        &new_access_token,
                        account.chatgpt_account_id.as_deref(),
                    )
                    .await;
                    if let Err(ref e) = retry {
                        if e.contains("401") || e.contains("unauthorized") {
                            account.rt_invalid = true;
                            return Err(invalid_refresh_token_error_message());
                        }
                    }
                    return retry;
                }
                Ok(false) => {
                    account.rt_invalid = true;
                    return Err(invalid_refresh_token_error_message());
                }
                Err(e) => {
                    if account.rt_invalid || is_invalid_refresh_token_error(&e) {
                        return Err(invalid_refresh_token_error_message());
                    }
                    return Err(format!("Token refresh failed: {}", e));
                }
            }
        }
    }

    result
}

/// 刷新配额（含 token 续期、拉取配额、更新 account 配额与 openai_auth_json）。
/// 供手动刷新、批量刷新、定时任务等统一调用；调用方负责保存账号。
pub async fn refresh_quota_and_backfill(account: &mut Account) -> Result<QuotaData, String> {
    let quota = fetch_quota_with_retry(account).await?;
    account.update_quota(quota.clone());
    backfill_openai_auth_json_if_missing(account);
    Ok(quota)
}

pub async fn refresh_token_if_needed(
    account: &mut Account,
    refresh_window_secs: i64,
    force: bool,
) -> Result<bool, String> {
    // API 账号不支持 token 刷新
    if account.account_type == AccountType::API {
        return Ok(false);
    }
    if account.rt_invalid {
        return Err(invalid_refresh_token_error_message());
    }

    let refresh_window_secs = refresh_window_secs.max(0);

    let current_token = account
        .token
        .as_ref()
        .ok_or("OAuth account missing token".to_string())?;

    if !force && !oauth::token_needs_refresh(current_token, refresh_window_secs) {
        return Ok(false);
    }

    let account_token = current_token;

    let new_token = if force {
        let refresh_token_value = account_token
            .refresh_token
            .as_ref()
            .ok_or_else(|| "No refresh token available".to_string())?;
        match oauth::refresh_token(refresh_token_value).await {
            Ok(response) => {
                let now = chrono::Utc::now().timestamp();
                TokenData::new(
                    response.access_token,
                    response
                        .refresh_token
                        .or_else(|| account_token.refresh_token.clone()),
                    response.id_token.or_else(|| account_token.id_token.clone()),
                    response.expires_in,
                    now + response.expires_in,
                    response.token_type,
                )
            }
            Err(e) => {
                if is_invalid_refresh_token_error(&e) {
                    account.rt_invalid = true;
                }
                return Err(e);
            }
        }
    } else {
        match oauth::ensure_fresh_token_with_window(account_token, refresh_window_secs).await {
            Ok(token) => token,
            Err(e) => {
                if is_invalid_refresh_token_error(&e) {
                    account.rt_invalid = true;
                }
                return Err(e);
            }
        }
    };

    if let Some(ref account_token) = account.token {
        if new_token.access_token == account_token.access_token
            && new_token.expires_at == account_token.expires_at
        {
            return Ok(false);
        }
    }

    account.token = Some(new_token);
    account.updated_at = chrono::Utc::now().timestamp();
    account.rt_invalid = false;

    Ok(true)
}

fn has_empty_openai_auth_json(account: &Account) -> bool {
    account
        .openai_auth_json
        .as_ref()
        .map(|v| v.trim().is_empty())
        .unwrap_or(true)
}

/// 用当前 token 中的 id_token 解析并更新 account.openai_auth_json（订阅到期、套餐等字段）。
/// 解析逻辑在 oauth::extract_openai_auth_json：解码 JWT payload，取出 "https://api.openai.com/auth" 并序列化为 JSON。
/// 可在刷新配额/刷新 token 后调用，保证订阅信息与 id_token 一致。
pub fn backfill_openai_auth_json_if_missing(account: &mut Account) -> bool {
    let id_token = account.token.as_ref().and_then(|t| t.id_token.as_deref());
    let Some(id_token) = id_token else {
        return false;
    };
    let Some(auth_json) = oauth::extract_openai_auth_json(id_token) else {
        return false;
    };
    let was_empty = has_empty_openai_auth_json(account);
    account.openai_auth_json = Some(auth_json);
    was_empty
}

#[cfg(test)]
mod tests {
    use super::{is_invalid_refresh_token_error, is_transient_transport_error};

    #[test]
    fn detects_invalid_refresh_token_errors() {
        assert!(is_invalid_refresh_token_error(
            "Token refresh failed: {\"code\":\"refresh_token_reused\"}"
        ));
        assert!(is_invalid_refresh_token_error("invalid_grant"));
        assert!(!is_invalid_refresh_token_error(
            "Request failed: error trying to connect"
        ));
    }

    #[test]
    fn detects_transient_transport_errors() {
        assert!(is_transient_transport_error(
            "Request failed: error sending request for url (https://chatgpt.com/backend-api/wham/usage): error trying to connect: connection closed via error"
        ));
        assert!(is_transient_transport_error(
            "Token refresh failed: Refresh request failed: error sending request for url (https://auth.openai.com/oauth/token): operation timed out"
        ));
        assert!(!is_transient_transport_error(
            "Token refresh failed: {\"error\":{\"code\":\"refresh_token_reused\"}}"
        ));
    }
}
