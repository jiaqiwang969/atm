//! Codex 日志持久化存储
//!
//! 使用 SQLite 存储请求日志，支持高效的查询和筛选

use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::PathBuf;

use super::models::{
    DailyStats, DailyStatsResponse, LogPage, LogQuery, MemberDailyStatsSeries, ModelTokenStats,
    PeriodTokenStats, RequestEvent, RequestLog, normalize_log_transport_filter,
};

/// 日志存储管理器
#[derive(Debug)]
pub struct CodexLogStorage {
    db_path: PathBuf,
}

fn normalize_member_code_filter(member_code: Option<&str>) -> Option<String> {
    member_code.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn escape_sql_text(value: &str) -> String {
    value.replace('\'', "''")
}

fn normalize_optional_db_text(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn websocket_log_sql_predicate() -> &'static str {
    "(format IN ('responses-websocket', 'openai-responses-websocket')
      OR upstream_status_code = 101
      OR (websocket_stage IS NOT NULL AND TRIM(websocket_stage) <> '')
      OR (websocket_proxy_type IS NOT NULL AND TRIM(websocket_proxy_type) <> '')
      OR (websocket_proxy_endpoint IS NOT NULL AND TRIM(websocket_proxy_endpoint) <> '')
      OR (websocket_upstream_target IS NOT NULL AND TRIM(websocket_upstream_target) <> '')
      OR websocket_retryable IS NOT NULL
      OR (error_message IS NOT NULL AND LOWER(error_message) LIKE '%websocket%'))"
}

impl CodexLogStorage {
    /// 创建新的日志存储
    pub fn new(data_dir: PathBuf) -> Result<Self, String> {
        let logs_dir = data_dir.join("logs");
        std::fs::create_dir_all(&logs_dir)
            .map_err(|e| format!("Failed to create logs directory: {}", e))?;

        let db_path = logs_dir.join("codex_logs.db");
        let storage = Self { db_path };

        // 初始化数据库表
        let mut conn = storage
            .get_connection()
            .map_err(|e| format!("Failed to open database: {}", e))?;
        storage
            .init_schema(&mut conn)
            .map_err(|e| format!("Failed to initialize schema: {}", e))?;

        Ok(storage)
    }

    /// 获取数据库连接
    fn get_connection(&self) -> Result<Connection, String> {
        Connection::open(&self.db_path)
            .map_err(|e| format!("Failed to open database connection: {}", e))
    }

    /// 初始化数据库表结构
    fn init_schema(&self, conn: &mut Connection) -> Result<(), String> {
        conn.execute(
            "CREATE TABLE IF NOT EXISTS codex_requests (
                id TEXT PRIMARY KEY,
                timestamp INTEGER NOT NULL,
                account_id TEXT NOT NULL,
                account_email TEXT NOT NULL,
                model TEXT NOT NULL,
                format TEXT NOT NULL,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                total_tokens INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                error_message TEXT,
                request_duration_ms INTEGER,
                request_path TEXT,
                upstream_path TEXT,
                upstream_status_code INTEGER,
                upstream_request_id TEXT,
                upstream_cf_ray TEXT,
                websocket_stage TEXT,
                websocket_proxy_type TEXT,
                websocket_proxy_endpoint TEXT,
                websocket_upstream_target TEXT,
                websocket_retryable INTEGER,
                date_key INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| format!("Failed to create table: {}", e))?;

        ensure_column_exists(conn, "codex_requests", "request_path", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "upstream_path", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "upstream_status_code", "INTEGER")?;
        ensure_column_exists(conn, "codex_requests", "upstream_request_id", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "upstream_cf_ray", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "websocket_stage", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "websocket_proxy_type", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "websocket_proxy_endpoint", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "websocket_upstream_target", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "websocket_retryable", "INTEGER")?;
        ensure_column_exists(conn, "codex_requests", "gateway_profile_id", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "gateway_profile_name", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "member_code", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "role_title", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "display_label", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "api_key_suffix", "TEXT")?;
        ensure_column_exists(conn, "codex_requests", "color", "TEXT")?;

        // 创建索引
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_timestamp ON codex_requests(timestamp DESC)",
            [],
        )
        .map_err(|e| format!("Failed to create timestamp index: {}", e))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_date_key ON codex_requests(date_key)",
            [],
        )
        .map_err(|e| format!("Failed to create date_key index: {}", e))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_status ON codex_requests(status)",
            [],
        )
        .map_err(|e| format!("Failed to create status index: {}", e))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_model ON codex_requests(model)",
            [],
        )
        .map_err(|e| format!("Failed to create model index: {}", e))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_gateway_profile_id ON codex_requests(gateway_profile_id)",
            [],
        )
        .map_err(|e| format!("Failed to create gateway profile index: {}", e))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_member_code ON codex_requests(member_code)",
            [],
        )
        .map_err(|e| format!("Failed to create member_code index: {}", e))?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS codex_request_events (
                id TEXT PRIMARY KEY,
                request_id TEXT NOT NULL,
                timestamp_ms INTEGER NOT NULL,
                sequence INTEGER NOT NULL,
                stage TEXT NOT NULL,
                source TEXT NOT NULL,
                event_type TEXT,
                status TEXT NOT NULL,
                message TEXT NOT NULL,
                upstream_status_code INTEGER,
                upstream_request_id TEXT,
                upstream_cf_ray TEXT,
                websocket_stage TEXT,
                websocket_proxy_type TEXT,
                websocket_proxy_endpoint TEXT,
                websocket_upstream_target TEXT,
                websocket_retryable INTEGER,
                date_key INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| format!("Failed to create request event table: {}", e))?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_request_events_request_id_ts
             ON codex_request_events(request_id, timestamp_ms ASC, sequence ASC)",
            [],
        )
        .map_err(|e| format!("Failed to create request event request index: {}", e))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_request_events_date_key
             ON codex_request_events(date_key)",
            [],
        )
        .map_err(|e| format!("Failed to create request event date index: {}", e))?;

        Ok(())
    }

    /// 批量写入日志（内部使用，由 flush 方法调用）
    fn write_logs_internal(&self, logs: &[RequestLog]) -> Result<(), String> {
        if logs.is_empty() {
            return Ok(());
        }

        let mut conn = self.get_connection()?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed to begin transaction: {}", e))?;

        for log in logs {
            let date_key = calculate_date_key(log.timestamp);

            tx.execute(
                "INSERT OR REPLACE INTO codex_requests
                 (id, timestamp, account_id, account_email, model, format,
                  input_tokens, output_tokens, total_tokens, status,
                  error_message, request_duration_ms, request_path, upstream_path,
                  upstream_status_code, upstream_request_id, upstream_cf_ray,
                  websocket_stage, websocket_proxy_type, websocket_proxy_endpoint,
                  websocket_upstream_target, websocket_retryable, date_key,
                  gateway_profile_id, gateway_profile_name, member_code, role_title,
                  display_label, api_key_suffix, color)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30)",
                params![
                    log.id.clone(),
                    log.timestamp,
                    log.account_id.clone(),
                    log.account_email.clone(),
                    log.model.clone(),
                    log.format.clone(),
                    log.input_tokens,
                    log.output_tokens,
                    log.total_tokens,
                    log.status.clone(),
                    log.error_message.clone(),
                    log.request_duration_ms,
                    log.request_path.clone(),
                    log.upstream_path.clone(),
                    log.upstream_status_code.map(i64::from),
                    log.upstream_request_id.clone(),
                    log.upstream_cf_ray.clone(),
                    log.websocket_stage.clone(),
                    log.websocket_proxy_type.clone(),
                    log.websocket_proxy_endpoint.clone(),
                    log.websocket_upstream_target.clone(),
                    log.websocket_retryable.map(i64::from),
                    date_key,
                    log.gateway_profile_id.clone(),
                    log.gateway_profile_name.clone(),
                    log.member_code.clone(),
                    log.role_title.clone(),
                    log.display_label.clone(),
                    log.api_key_suffix.clone(),
                    log.color.clone(),
                ],
            )
            .map_err(|e| format!("Failed to insert log: {}", e))?;
        }

        tx.commit()
            .map_err(|e| format!("Failed to commit transaction: {}", e))?;
        Ok(())
    }

    fn write_request_events_internal(&self, events: &[RequestEvent]) -> Result<(), String> {
        if events.is_empty() {
            return Ok(());
        }

        let mut conn = self.get_connection()?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed to begin request event transaction: {}", e))?;

        for event in events {
            let date_key = calculate_date_key(event.timestamp_ms.div_euclid(1000));

            tx.execute(
                "INSERT OR REPLACE INTO codex_request_events
                 (id, request_id, timestamp_ms, sequence, stage, source, event_type,
                  status, message, upstream_status_code, upstream_request_id,
                  upstream_cf_ray, websocket_stage, websocket_proxy_type,
                  websocket_proxy_endpoint, websocket_upstream_target,
                  websocket_retryable, date_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    event.id.clone(),
                    event.request_id.clone(),
                    event.timestamp_ms,
                    event.sequence,
                    event.stage.clone(),
                    event.source.clone(),
                    event.event_type.clone(),
                    event.status.clone(),
                    event.message.clone(),
                    event.upstream_status_code.map(i64::from),
                    event.upstream_request_id.clone(),
                    event.upstream_cf_ray.clone(),
                    event.websocket_stage.clone(),
                    event.websocket_proxy_type.clone(),
                    event.websocket_proxy_endpoint.clone(),
                    event.websocket_upstream_target.clone(),
                    event.websocket_retryable.map(i64::from),
                    date_key,
                ],
            )
            .map_err(|e| format!("Failed to insert request event: {}", e))?;
        }

        tx.commit()
            .map_err(|e| format!("Failed to commit request events: {}", e))?;
        Ok(())
    }

    /// 添加日志（立即写入数据库）
    pub async fn add_log(&self, log: RequestLog) {
        // 直接写入数据库，不使用缓冲区
        if let Err(e) = self.write_logs_internal(&[log]) {
            eprintln!("[CodexLog] Failed to write log to database: {}", e);
        }
    }

    pub async fn add_request_event(&self, event: RequestEvent) {
        if let Err(e) = self.write_request_events_internal(&[event]) {
            eprintln!(
                "[CodexLog] Failed to write request event to database: {}",
                e
            );
        }
    }

    /// 刷新缓冲区到数据库（已改为立即写入，此方法保留为空操作以保持兼容性）
    pub async fn flush(&self) {
        // 由于已改为立即写入模式，缓冲区始终为空，无需操作
    }

    /// 查询日志
    pub fn query_logs(&self, query: &LogQuery) -> Result<LogPage, String> {
        let conn = self.get_connection()?;

        let mut sql = String::from(
            "SELECT
                id,
                timestamp,
                account_id,
                account_email,
                model,
                format,
                input_tokens,
                output_tokens,
                total_tokens,
                status,
                error_message,
                request_duration_ms,
                request_path,
                upstream_path,
                upstream_status_code,
                upstream_request_id,
                upstream_cf_ray,
                websocket_stage,
                websocket_proxy_type,
                websocket_proxy_endpoint,
                websocket_upstream_target,
                websocket_retryable,
                gateway_profile_id,
                gateway_profile_name,
                member_code,
                role_title,
                display_label,
                api_key_suffix,
                color
             FROM codex_requests
             WHERE 1=1",
        );

        if let Some(start_ts) = query.start_ts {
            sql.push_str(&format!(" AND timestamp >= {}", start_ts));
        }
        if let Some(end_ts) = query.end_ts {
            sql.push_str(&format!(" AND timestamp <= {}", end_ts));
        }
        if let Some(model) = &query.model {
            if !model.trim().is_empty() {
                sql.push_str(&format!(
                    " AND model LIKE '%{}%'",
                    model.trim().replace('\'', "''")
                ));
            }
        }
        if let Some(format) = &query.format {
            if !format.trim().is_empty() {
                sql.push_str(&format!(
                    " AND format LIKE '%{}%'",
                    format.trim().replace('\'', "''")
                ));
            }
        }
        if let Some(status) = &query.status {
            if !status.trim().is_empty() {
                sql.push_str(&format!(" AND status = '{}'", status.trim()));
            }
        }
        if let Some(account_id) = &query.account_id {
            if !account_id.trim().is_empty() {
                sql.push_str(&format!(
                    " AND account_id = '{}'",
                    account_id.trim().replace('\'', "''")
                ));
            }
        }
        if let Some(member_code) = &query.member_code {
            if !member_code.trim().is_empty() {
                sql.push_str(&format!(
                    " AND member_code = '{}'",
                    member_code.trim().replace('\'', "''")
                ));
            }
        }
        if let Some(transport) = normalize_log_transport_filter(query.transport.as_deref()) {
            let websocket_filter = websocket_log_sql_predicate();
            match transport {
                "websocket" => sql.push_str(&format!(" AND {websocket_filter}")),
                "http" => sql.push_str(&format!(" AND NOT {websocket_filter}")),
                _ => {}
            }
        }

        // 先获取总数
        let count_sql = format!("SELECT COUNT(*) FROM ({sql}) AS filtered_logs");
        let total: i64 = conn
            .query_row(&count_sql, [], |row| row.get(0))
            .map_err(|e| format!("Failed to count logs: {}", e))?;
        let total = total as usize;

        // 排序和分页
        sql.push_str(&format!(
            " ORDER BY timestamp DESC LIMIT {} OFFSET {}",
            query.limit.unwrap_or(100).max(1),
            query.offset.unwrap_or(0)
        ));

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("Failed to prepare query: {}", e))?;

        let mut items = Vec::new();
        let log_rows = stmt
            .query_map([], |row| {
                Ok(RequestLog {
                    id: row.get(0)?,
                    timestamp: row.get(1)?,
                    account_id: row.get(2)?,
                    account_email: row.get(3)?,
                    model: row.get(4)?,
                    format: row.get(5)?,
                    input_tokens: row.get(6)?,
                    output_tokens: row.get(7)?,
                    total_tokens: row.get(8)?,
                    status: row.get(9)?,
                    error_message: row.get(10)?,
                    request_duration_ms: row.get(11)?,
                    request_path: row.get(12)?,
                    upstream_path: row.get(13)?,
                    upstream_status_code: row
                        .get::<_, Option<i64>>(14)?
                        .and_then(|value| u16::try_from(value).ok()),
                    upstream_request_id: row.get(15)?,
                    upstream_cf_ray: row.get(16)?,
                    websocket_stage: row.get(17)?,
                    websocket_proxy_type: row.get(18)?,
                    websocket_proxy_endpoint: row.get(19)?,
                    websocket_upstream_target: row.get(20)?,
                    websocket_retryable: row.get::<_, Option<i64>>(21)?.map(|value| value != 0),
                    gateway_profile_id: row.get(22)?,
                    gateway_profile_name: row.get(23)?,
                    member_code: row.get(24)?,
                    role_title: row.get(25)?,
                    display_label: row.get(26)?,
                    api_key_suffix: row.get(27)?,
                    color: row.get(28)?,
                })
            })
            .map_err(|e| format!("Failed to execute query: {}", e))?;

        for log in log_rows {
            items.push(log.map_err(|e| format!("Failed to read log row: {}", e))?);
        }

        Ok(LogPage { total, items })
    }

    pub fn get_request_events(&self, request_id: &str) -> Result<Vec<RequestEvent>, String> {
        let trimmed_request_id = request_id.trim();
        if trimmed_request_id.is_empty() {
            return Ok(vec![]);
        }

        let conn = self.get_connection()?;
        let mut stmt = conn
            .prepare(
                "SELECT
                    id,
                    request_id,
                    timestamp_ms,
                    sequence,
                    stage,
                    source,
                    event_type,
                    status,
                    message,
                    upstream_status_code,
                    upstream_request_id,
                    upstream_cf_ray,
                    websocket_stage,
                    websocket_proxy_type,
                    websocket_proxy_endpoint,
                    websocket_upstream_target,
                    websocket_retryable
                 FROM codex_request_events
                 WHERE request_id = ?1
                 ORDER BY timestamp_ms ASC, sequence ASC",
            )
            .map_err(|e| format!("Failed to prepare request events query: {}", e))?;

        let rows = stmt
            .query_map([trimmed_request_id], |row| {
                Ok(RequestEvent {
                    id: row.get(0)?,
                    request_id: row.get(1)?,
                    timestamp_ms: row.get(2)?,
                    sequence: row.get(3)?,
                    stage: row.get(4)?,
                    source: row.get(5)?,
                    event_type: row.get(6)?,
                    status: row.get(7)?,
                    message: row.get(8)?,
                    upstream_status_code: row
                        .get::<_, Option<i64>>(9)?
                        .and_then(|value| u16::try_from(value).ok()),
                    upstream_request_id: row.get(10)?,
                    upstream_cf_ray: row.get(11)?,
                    websocket_stage: row.get(12)?,
                    websocket_proxy_type: row.get(13)?,
                    websocket_proxy_endpoint: row.get(14)?,
                    websocket_upstream_target: row.get(15)?,
                    websocket_retryable: row.get::<_, Option<i64>>(16)?.map(|value| value != 0),
                })
            })
            .map_err(|e| format!("Failed to execute request events query: {}", e))?;

        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|e| format!("Failed to read request event row: {}", e))?);
        }

        Ok(items)
    }

    /// 获取模型统计
    pub fn get_model_stats(
        &self,
        start_ts: i64,
        end_ts: i64,
        member_code: Option<&str>,
    ) -> Result<Vec<ModelTokenStats>, String> {
        let conn = self.get_connection()?;

        let mut sql = String::from(
            "SELECT model,
                    COUNT(*) as requests,
                    SUM(input_tokens) as input_tokens,
                    SUM(output_tokens) as output_tokens,
                    SUM(total_tokens) as total_tokens
             FROM codex_requests
             WHERE timestamp >= ?1 AND timestamp <= ?2",
        );
        if let Some(member_code) = normalize_member_code_filter(member_code) {
            sql.push_str(&format!(
                " AND member_code = '{}'",
                escape_sql_text(&member_code)
            ));
        }
        sql.push_str(" GROUP BY model ORDER BY total_tokens DESC");

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("Failed to prepare stats query: {}", e))?;

        let mut stats = Vec::new();
        let rows = stmt
            .query_map([start_ts, end_ts], |row| {
                Ok(ModelTokenStats {
                    model: row.get(0)?,
                    requests: row.get(1)?,
                    input_tokens: row.get::<_, Option<u64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<u64>>(3)?.unwrap_or(0),
                    total_tokens: row.get::<_, Option<u64>>(4)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("Failed to execute stats query: {}", e))?;

        for stat in rows {
            stats.push(stat.map_err(|e| format!("Failed to read stat row: {}", e))?);
        }

        Ok(stats)
    }

    /// 获取周期统计
    pub fn get_period_stats(
        &self,
        now_ts: i64,
        member_code: Option<&str>,
    ) -> Result<PeriodTokenStats, String> {
        let conn = self.get_connection()?;

        let calculate_stats = |period_start: i64| -> Result<(u64, u64), String> {
            let mut sql = String::from(
                "SELECT COUNT(*) as requests, COALESCE(SUM(total_tokens), 0) as tokens
                 FROM codex_requests
                 WHERE timestamp >= ?1 AND timestamp <= ?2",
            );
            if let Some(member_code) = normalize_member_code_filter(member_code) {
                sql.push_str(&format!(
                    " AND member_code = '{}'",
                    escape_sql_text(&member_code)
                ));
            }

            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| format!("Failed to prepare period query: {}", e))?;

            stmt.query_row([period_start, now_ts], |row| {
                let requests: i64 = row.get(0)?;
                let tokens: i64 = row.get(1)?;
                Ok((requests.max(0) as u64, tokens.max(0) as u64))
            })
            .map_err(|e| format!("Failed to read period result: {}", e))
        };

        let now = chrono::DateTime::from_timestamp(now_ts, 0)
            .unwrap_or_else(chrono::Utc::now)
            .with_timezone(&chrono::Utc);

        let today_start = now
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .map(|d| d.and_utc().timestamp())
            .unwrap_or(0);
        let week_start = (now - chrono::Duration::days(6))
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .map(|d| d.and_utc().timestamp())
            .unwrap_or(0);
        let month_start = (now - chrono::Duration::days(29))
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .map(|d| d.and_utc().timestamp())
            .unwrap_or(0);

        let (today_requests, today_tokens) = calculate_stats(today_start)?;
        let (week_requests, week_tokens) = calculate_stats(week_start)?;
        let (month_requests, month_tokens) = calculate_stats(month_start)?;

        Ok(PeriodTokenStats {
            today_requests,
            today_tokens,
            week_requests,
            week_tokens,
            month_requests,
            month_tokens,
        })
    }

    /// 获取每日统计数据（过去30天）
    pub fn get_daily_stats(
        &self,
        days: u32,
        member_code: Option<&str>,
    ) -> Result<DailyStatsResponse, String> {
        let conn = self.get_connection()?;
        if days == 0 {
            return Ok(DailyStatsResponse {
                stats: vec![],
                series: vec![],
            });
        }

        let now = chrono::Utc::now();
        let mut date_points: Vec<(i64, String, i64, i64)> = Vec::with_capacity(days as usize);
        for offset in (0..days).rev() {
            let date = (now - chrono::Duration::days(offset as i64)).date_naive();
            let date_key = date
                .format("%Y%m%d")
                .to_string()
                .parse::<i64>()
                .unwrap_or(0);
            let date_str = date.format("%Y-%m-%d").to_string();
            let day_start = date
                .and_hms_opt(0, 0, 0)
                .map(|d| d.and_utc().timestamp())
                .unwrap_or(0);
            let day_end = date
                .and_hms_opt(23, 59, 59)
                .map(|d| d.and_utc().timestamp())
                .unwrap_or(0);
            date_points.push((date_key, date_str, day_start, day_end));
        }

        let range_start = date_points
            .first()
            .map(|(_, _, start, _)| *start)
            .unwrap_or(0);
        let range_end = date_points.last().map(|(_, _, _, end)| *end).unwrap_or(0);
        let member_filter = normalize_member_code_filter(member_code);

        let mut totals_by_day: HashMap<i64, (u64, u64)> = HashMap::new();
        if let Some(member_code) = member_filter.as_deref() {
            let mut stmt = conn
                .prepare(
                    "SELECT date_key, COUNT(*) as requests, COALESCE(SUM(total_tokens), 0) as tokens
                     FROM codex_requests
                     WHERE timestamp >= ?1 AND timestamp <= ?2 AND member_code = ?3
                     GROUP BY date_key
                     ORDER BY date_key ASC",
                )
                .map_err(|e| format!("Failed to prepare daily stats query: {}", e))?;

            let rows = stmt
                .query_map(params![range_start, range_end, member_code], |row| {
                    let date_key: i64 = row.get(0)?;
                    let requests: i64 = row.get(1)?;
                    let tokens: i64 = row.get(2)?;
                    Ok((date_key, requests.max(0) as u64, tokens.max(0) as u64))
                })
                .map_err(|e| format!("Failed to read daily stats result: {}", e))?;

            for row in rows {
                let (date_key, requests, tokens) =
                    row.map_err(|e| format!("Failed to parse daily stats row: {}", e))?;
                totals_by_day.insert(date_key, (requests, tokens));
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT date_key, COUNT(*) as requests, COALESCE(SUM(total_tokens), 0) as tokens
                     FROM codex_requests
                     WHERE timestamp >= ?1 AND timestamp <= ?2
                     GROUP BY date_key
                     ORDER BY date_key ASC",
                )
                .map_err(|e| format!("Failed to prepare daily stats query: {}", e))?;

            let rows = stmt
                .query_map(params![range_start, range_end], |row| {
                    let date_key: i64 = row.get(0)?;
                    let requests: i64 = row.get(1)?;
                    let tokens: i64 = row.get(2)?;
                    Ok((date_key, requests.max(0) as u64, tokens.max(0) as u64))
                })
                .map_err(|e| format!("Failed to read daily stats result: {}", e))?;

            for row in rows {
                let (date_key, requests, tokens) =
                    row.map_err(|e| format!("Failed to parse daily stats row: {}", e))?;
                totals_by_day.insert(date_key, (requests, tokens));
            }
        }

        let stats = date_points
            .iter()
            .map(|(date_key, date, _, _)| {
                let (requests, tokens) = totals_by_day.get(date_key).copied().unwrap_or((0, 0));
                DailyStats {
                    date: date.clone(),
                    requests,
                    tokens,
                }
            })
            .collect::<Vec<_>>();

        if member_filter.is_some() {
            return Ok(DailyStatsResponse {
                stats,
                series: vec![],
            });
        }

        #[derive(Default)]
        struct MemberSeriesAccumulator {
            display_label: Option<String>,
            color: Option<String>,
            totals_by_day: HashMap<i64, (u64, u64)>,
        }

        let mut grouped_series: HashMap<String, MemberSeriesAccumulator> = HashMap::new();
        let mut stmt = conn
            .prepare(
                "SELECT member_code,
                        date_key,
                        MAX(CASE
                                WHEN display_label IS NOT NULL AND TRIM(display_label) <> ''
                                THEN display_label
                            END) as display_label,
                        MAX(CASE
                                WHEN color IS NOT NULL AND TRIM(color) <> ''
                                THEN color
                            END) as color,
                        COUNT(*) as requests,
                        COALESCE(SUM(total_tokens), 0) as tokens
                 FROM codex_requests
                 WHERE timestamp >= ?1 AND timestamp <= ?2
                   AND member_code IS NOT NULL
                   AND TRIM(member_code) <> ''
                 GROUP BY member_code, date_key
                 ORDER BY date_key DESC, member_code ASC",
            )
            .map_err(|e| format!("Failed to prepare member daily stats query: {}", e))?;

        let rows = stmt
            .query_map(params![range_start, range_end], |row| {
                let member_code: String = row.get(0)?;
                let date_key: i64 = row.get(1)?;
                let display_label: Option<String> = row.get(2)?;
                let color: Option<String> = row.get(3)?;
                let requests: i64 = row.get(4)?;
                let tokens: i64 = row.get(5)?;
                Ok((
                    member_code,
                    date_key,
                    normalize_optional_db_text(display_label),
                    normalize_optional_db_text(color),
                    requests.max(0) as u64,
                    tokens.max(0) as u64,
                ))
            })
            .map_err(|e| format!("Failed to query member daily stats: {}", e))?;

        for row in rows {
            let (member_code, date_key, display_label, color, requests, tokens) =
                row.map_err(|e| format!("Failed to parse member daily stats row: {}", e))?;
            let entry = grouped_series.entry(member_code).or_default();
            if entry.display_label.is_none() && display_label.is_some() {
                entry.display_label = display_label;
            }
            if entry.color.is_none() && color.is_some() {
                entry.color = color;
            }
            entry.totals_by_day.insert(date_key, (requests, tokens));
        }

        let mut series = grouped_series
            .into_iter()
            .map(|(member_code, data)| {
                let stats = date_points
                    .iter()
                    .map(|(date_key, date, _, _)| {
                        let (requests, tokens) =
                            data.totals_by_day.get(date_key).copied().unwrap_or((0, 0));
                        DailyStats {
                            date: date.clone(),
                            requests,
                            tokens,
                        }
                    })
                    .collect::<Vec<_>>();

                MemberDailyStatsSeries {
                    member_code,
                    display_label: data.display_label,
                    color: data.color,
                    stats,
                }
            })
            .collect::<Vec<_>>();

        series.sort_by(|left, right| {
            let left_tokens: u64 = left.stats.iter().map(|item| item.tokens).sum();
            let right_tokens: u64 = right.stats.iter().map(|item| item.tokens).sum();
            let left_requests: u64 = left.stats.iter().map(|item| item.requests).sum();
            let right_requests: u64 = right.stats.iter().map(|item| item.requests).sum();

            right_tokens
                .cmp(&left_tokens)
                .then_with(|| right_requests.cmp(&left_requests))
                .then_with(|| left.member_code.cmp(&right.member_code))
        });

        Ok(DailyStatsResponse { stats, series })
    }

    /// 清空所有日志
    pub fn clear_all(&self) -> Result<usize, String> {
        let mut conn = self.get_connection()?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed to begin clear transaction: {}", e))?;
        let count = tx
            .execute("DELETE FROM codex_requests", [])
            .map_err(|e| format!("Failed to clear logs: {}", e))?;
        tx.execute("DELETE FROM codex_request_events", [])
            .map_err(|e| format!("Failed to clear request events: {}", e))?;
        tx.commit()
            .map_err(|e| format!("Failed to commit clear transaction: {}", e))?;
        Ok(count)
    }

    /// 删除指定日期之前的日志
    pub fn delete_before(&self, date_key: i64) -> Result<usize, String> {
        let mut conn = self.get_connection()?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("Failed to begin delete transaction: {}", e))?;
        let count = tx
            .execute("DELETE FROM codex_requests WHERE date_key < ?1", [date_key])
            .map_err(|e| format!("Failed to delete old logs: {}", e))?;
        tx.execute(
            "DELETE FROM codex_request_events WHERE date_key < ?1",
            [date_key],
        )
        .map_err(|e| format!("Failed to delete old request events: {}", e))?;
        tx.commit()
            .map_err(|e| format!("Failed to commit delete transaction: {}", e))?;
        Ok(count)
    }

    /// 获取数据库大小（字节）
    pub fn db_size(&self) -> Result<u64, String> {
        let metadata = std::fs::metadata(&self.db_path)
            .map_err(|e| format!("Failed to get db metadata: {}", e))?;
        Ok(metadata.len())
    }

    /// 获取日志总数
    pub fn total_logs(&self) -> Result<i64, String> {
        let conn = self.get_connection()?;
        conn.query_row("SELECT COUNT(*) FROM codex_requests", [], |row| row.get(0))
            .map_err(|e| format!("Failed to count logs: {}", e))
    }

    /// 获取全时间累计统计
    pub fn get_all_time_stats(&self, member_code: Option<&str>) -> Result<(u64, u64), String> {
        let conn = self.get_connection()?;

        let mut sql = String::from(
            "SELECT COUNT(*) as requests, COALESCE(SUM(total_tokens), 0) as tokens FROM codex_requests",
        );
        if let Some(member_code) = normalize_member_code_filter(member_code) {
            sql.push_str(&format!(
                " WHERE member_code = '{}'",
                escape_sql_text(&member_code)
            ));
        }

        conn.query_row(&sql, [], |row| {
            let requests: i64 = row.get(0)?;
            let tokens: i64 = row.get(1)?;
            Ok((requests.max(0) as u64, tokens.max(0) as u64))
        })
        .map_err(|e| format!("Failed to get all time stats: {}", e))
    }
}

/// 计算日期键 (YYYYMMDD)
fn calculate_date_key(timestamp: i64) -> i64 {
    let dt = chrono::DateTime::from_timestamp(timestamp, 0).unwrap_or_else(chrono::Utc::now);
    let date = dt.format("%Y%m%d").to_string();
    date.parse().unwrap_or(0)
}

fn ensure_column_exists(
    conn: &Connection,
    table_name: &str,
    column_name: &str,
    column_type: &str,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({})", table_name))
        .map_err(|e| format!("Failed to inspect {} schema: {}", table_name, e))?;

    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| format!("Failed to read {} columns: {}", table_name, e))?;

    for column in columns {
        let column = column.map_err(|e| format!("Failed to parse column: {}", e))?;
        if column == column_name {
            return Ok(());
        }
    }

    conn.execute(
        &format!(
            "ALTER TABLE {} ADD COLUMN {} {}",
            table_name, column_name, column_type
        ),
        [],
    )
    .map_err(|e| format!("Failed to add column {}.{}: {}", table_name, column_name, e))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CodexLogStorage, LogQuery, RequestLog};
    use tempfile::tempdir;

    fn sample_request_log(id: &str) -> RequestLog {
        RequestLog {
            id: id.to_string(),
            timestamp: 1_760_000_000,
            account_id: "acc_1".to_string(),
            account_email: "demo@example.com".to_string(),
            model: "gpt-5".to_string(),
            format: "openai-responses".to_string(),
            input_tokens: 10,
            output_tokens: 20,
            total_tokens: 30,
            status: "success".to_string(),
            error_message: None,
            request_duration_ms: Some(1200),
            request_path: Some("/v1/responses".to_string()),
            upstream_path: Some("/backend-api/codex/responses".to_string()),
            upstream_status_code: Some(200),
            upstream_request_id: None,
            upstream_cf_ray: None,
            websocket_stage: None,
            websocket_proxy_type: None,
            websocket_proxy_endpoint: None,
            websocket_upstream_target: None,
            websocket_retryable: None,
            gateway_profile_id: None,
            gateway_profile_name: None,
            member_code: None,
            role_title: None,
            display_label: None,
            api_key_suffix: None,
            color: None,
        }
    }

    #[test]
    fn query_logs_filters_by_transport_for_http_and_websocket() {
        let dir = tempdir().expect("temp dir");
        let storage = CodexLogStorage::new(dir.path().to_path_buf()).expect("storage");

        let http_log = sample_request_log("req_http");
        let mut websocket_log = sample_request_log("req_ws");
        websocket_log.upstream_status_code = Some(101);

        storage
            .write_logs_internal(&[http_log.clone(), websocket_log.clone()])
            .expect("write logs");

        let websocket_page = storage
            .query_logs(&LogQuery {
                limit: Some(50),
                offset: Some(0),
                start_ts: None,
                end_ts: None,
                model: None,
                format: None,
                status: None,
                account_id: None,
                member_code: None,
                transport: Some("ws".to_string()),
            })
            .expect("query websocket logs");

        assert_eq!(websocket_page.total, 1);
        assert_eq!(websocket_page.items[0].id, websocket_log.id);

        let http_page = storage
            .query_logs(&LogQuery {
                limit: Some(50),
                offset: Some(0),
                start_ts: None,
                end_ts: None,
                model: None,
                format: None,
                status: None,
                account_id: None,
                member_code: None,
                transport: Some("http".to_string()),
            })
            .expect("query http logs");

        assert_eq!(http_page.total, 1);
        assert_eq!(http_page.items[0].id, http_log.id);
    }
}
