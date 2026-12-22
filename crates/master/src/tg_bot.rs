//! Telegram bot: one live anchor message per chat and finish notices.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use cluster_protocol::Report;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{FromRow, types::Json};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::{
    config::AdminAuth,
    db::{self, Db},
    pending,
    service::{AppState, fmt_cost, fmt_tokens},
};

pub const API_BASE: &str = "https://api.telegram.org";
const POLL_TIMEOUT_SEC: u64 = 30;
const API_TIMEOUT_SEC: u64 = 15;
const TICK_SEC: u64 = 10;
const HIDE_OLD_TEXT: &str = "Сообщение старше 48 часов, удалите его вручную";
const ANCHOR_FIELD_CAP: usize = 32;
const NOTICE_TITLE_CAP: usize = 256;
const NOTICE_REASON_CAP: usize = 3000;
const NOTICE_SHORT_CAP: usize = 128;
const NOTICE_URL_CAP: usize = 256;

pub fn spawn(st: AppState, shutdown: CancellationToken) {
    let Some(tg) = &st.cfg.telegram else {
        return;
    };
    if !tg.bot {
        return;
    }
    let AdminAuth::Telegram { bot_token, .. } = &st.secrets.admin else {
        return;
    };
    let api = TelegramApi::new(API_BASE, bot_token.clone(), st.gh.http_client().clone());
    let bot = Arc::new(Bot {
        db: st.db.clone(),
        api,
        allowed: tg.allowed_ids.clone(),
        currency: st.cfg.currency.clone(),
        offline_sec: st.cfg.worker_offline_sec,
        locks: StdMutex::new(HashMap::new()),
        rate_until: StdMutex::new(HashMap::new()),
        last_edit_attempt: StdMutex::new(HashMap::new()),
        reminder_edit_attempt: StdMutex::new(HashMap::new()),
        public_url: st.cfg.public_url.clone(),
    });
    tracing::info!("telegram bot: polling started");
    tokio::spawn(updates_loop(bot.clone(), shutdown.clone()));
    tokio::spawn(tick_loop(bot, shutdown));
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ApiErrorKind {
    NotModified,
    MessageNotFound,
    MessageCantBeEdited,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ApiError {
    method: String,
    error_code: i64,
    retry_after: Option<i64>,
    kind: ApiErrorKind,
}

impl ApiError {
    fn from_response(method: &str, value: &Value) -> Self {
        let description = value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let kind = if description.contains("message is not modified") {
            ApiErrorKind::NotModified
        } else if description.contains("message to edit not found") {
            ApiErrorKind::MessageNotFound
        } else if description.contains("message can't be edited") {
            ApiErrorKind::MessageCantBeEdited
        } else {
            ApiErrorKind::Other
        };
        Self {
            method: method.to_string(),
            error_code: value.get("error_code").and_then(Value::as_i64).unwrap_or(0),
            retry_after: value
                .pointer("/parameters/retry_after")
                .and_then(Value::as_i64),
            kind,
        }
    }

    fn is_not_modified(&self) -> bool {
        self.kind == ApiErrorKind::NotModified
    }

    fn is_anchor_gone(&self) -> bool {
        matches!(
            self.kind,
            ApiErrorKind::MessageNotFound | ApiErrorKind::MessageCantBeEdited
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CallError {
    Api(ApiError),
    Transport(String),
    Protocol(String),
    RateLimited,
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Api(e) => {
                write!(f, "telegram API error in {}: {}", e.method, e.error_code)
            }
            CallError::Transport(s) | CallError::Protocol(s) => f.write_str(s),
            CallError::RateLimited => f.write_str("rate limited"),
        }
    }
}

fn parse_api_response(method: &str, value: Value) -> Result<Value, CallError> {
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if ok {
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(CallError::Api(ApiError::from_response(method, &value)))
    }
}

fn format_transport_error(err: reqwest::Error) -> String {
    err.without_url().to_string()
}

struct TelegramApi {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl TelegramApi {
    fn new(base: impl Into<String>, token: String, http: reqwest::Client) -> Self {
        Self {
            base: base.into(),
            token,
            http,
        }
    }

    fn url(&self, method: &str) -> String {
        format!(
            "{}/bot{}/{}",
            self.base.trim_end_matches('/'),
            self.token,
            method
        )
    }

    async fn call(&self, method: &str, body: Value, timeout: Duration) -> Result<Value, CallError> {
        let url = self.url(method);
        let resp = self
            .http
            .post(url)
            .json(&body)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| CallError::Transport(format_transport_error(e)))?;
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| CallError::Transport(format_transport_error(e)))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| CallError::Protocol(format!("{method}: bad JSON response: {e}")))?;
        parse_api_response(method, value)
    }

    async fn get_updates(&self, offset: i64) -> Result<Vec<Update>, CallError> {
        let body = json!({
            "offset": offset,
            "timeout": POLL_TIMEOUT_SEC,
            "allowed_updates": ["message", "callback_query"],
        });
        let result = self
            .call(
                "getUpdates",
                body,
                Duration::from_secs(POLL_TIMEOUT_SEC + 10),
            )
            .await?;
        serde_json::from_value::<Vec<Update>>(result)
            .map_err(|e| CallError::Protocol(format!("getUpdates: {e}")))
    }

    async fn send_rich_message(
        &self,
        chat_id: i64,
        html: &str,
        disable_notification: bool,
        reply_markup: Option<Value>,
    ) -> Result<Value, CallError> {
        let mut body = json!({
            "chat_id": chat_id,
            "rich_message": {"html": html},
            "disable_notification": disable_notification,
        });
        if let Some(markup) = reply_markup {
            body["reply_markup"] = markup;
        }
        self.call(
            "sendRichMessage",
            body,
            Duration::from_secs(API_TIMEOUT_SEC),
        )
        .await
    }

    async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        html: &str,
        reply_markup: Option<Value>,
    ) -> Result<Value, CallError> {
        let mut body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "rich_message": {"html": html},
        });
        if let Some(markup) = reply_markup {
            body["reply_markup"] = markup;
        }
        self.call(
            "editMessageText",
            body,
            Duration::from_secs(API_TIMEOUT_SEC),
        )
        .await
    }

    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<Value, CallError> {
        let body = json!({"chat_id": chat_id, "message_id": message_id});
        self.call("deleteMessage", body, Duration::from_secs(API_TIMEOUT_SEC))
            .await
    }

    async fn answer_callback_query(
        &self,
        callback_query_id: &str,
        text: Option<&str>,
    ) -> Result<Value, CallError> {
        let mut body = json!({"callback_query_id": callback_query_id});
        if let Some(text) = text {
            let text: String = text.chars().take(200).collect();
            body["text"] = json!(text);
        }
        self.call(
            "answerCallbackQuery",
            body,
            Duration::from_secs(API_TIMEOUT_SEC),
        )
        .await
    }
}

#[derive(Debug, Deserialize)]
struct Update {
    update_id: i64,
    #[serde(default)]
    message: Option<Message>,
    #[serde(default)]
    callback_query: Option<CallbackQuery>,
}

#[derive(Debug, Deserialize)]
struct Message {
    message_id: i64,
    chat: Chat,
    #[serde(default)]
    from: Option<User>,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Chat {
    id: i64,
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct User {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    id: String,
    from: User,
    #[serde(default)]
    data: Option<String>,
    #[serde(default)]
    message: Option<Message>,
}

#[derive(Debug, FromRow)]
struct ChatRow {
    chat_id: i64,
    anchor_message_id: Option<i64>,
    last_render: Option<String>,
}

#[derive(Debug, FromRow)]
struct TransitionTask {
    id: i64,
    title: String,
    status: String,
    iteration: i32,
    worker: Option<String>,
    model: Option<String>,
    key_name: Option<String>,
    report: Option<Json<Report>>,
    pr_url: Option<String>,
    pr_number: Option<i32>,
    failure_reason: Option<String>,
    review_note: Option<String>,
}

#[derive(Debug, FromRow)]
struct PendingNotice {
    id: i64,
    chat_id: i64,
    task_id: i64,
    html: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReminderRow {
    #[allow(dead_code)]
    pub chat_id: i64,
    pub message_id: Option<i64>,
    pub stale_message_id: Option<i64>,
    pub render: String,
    pub first_at: DateTime<Utc>,
    pub sent_at: DateTime<Utc>,
    pub repeats: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderPlan {
    Nothing,
    Send,
    Repeat,
    Edit,
    Remove,
}

struct ReminderContent {
    text: String,
    keyboard: Value,
    render: String,
}

impl ReminderContent {
    fn new(text: String, keyboard: Value) -> Self {
        let render = format!("{text}\n{keyboard}");
        Self {
            text,
            keyboard,
            render,
        }
    }
}

struct Bot {
    db: Db,
    api: TelegramApi,
    allowed: Vec<i64>,
    currency: String,
    offline_sec: i64,
    locks: StdMutex<HashMap<i64, Arc<AsyncMutex<()>>>>,
    rate_until: StdMutex<HashMap<i64, Instant>>,
    last_edit_attempt: StdMutex<HashMap<i64, Instant>>,
    reminder_edit_attempt: StdMutex<HashMap<i64, Instant>>,
    public_url: Option<String>,
}

impl Bot {
    fn chat_lock(&self, chat_id: i64) -> Arc<AsyncMutex<()>> {
        self.locks
            .lock()
            .expect("chat lock map poisoned")
            .entry(chat_id)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn check_rate(&self, chat_id: i64) -> Result<(), CallError> {
        let until = self
            .rate_until
            .lock()
            .expect("rate limit map poisoned")
            .get(&chat_id)
            .copied();
        match until {
            Some(until) if Instant::now() < until => Err(CallError::RateLimited),
            _ => Ok(()),
        }
    }

    fn note_rate_limit(&self, chat_id: Option<i64>, res: &Result<Value, CallError>) {
        if let Err(CallError::Api(e)) = res
            && e.error_code == 429
        {
            let wait = e.retry_after.unwrap_or(1).max(1) as u64;
            if let Some(chat_id) = chat_id {
                self.rate_until
                    .lock()
                    .expect("rate limit map poisoned")
                    .insert(chat_id, Instant::now() + Duration::from_secs(wait));
                tracing::warn!("telegram bot: rate limited in chat {chat_id}, waiting {wait}s");
            } else {
                tracing::warn!("telegram bot: rate limited, waiting {wait}s");
            }
        }
    }

    async fn wait_cooldown(&self, chat_id: i64) {
        loop {
            let until = self
                .rate_until
                .lock()
                .expect("rate limit map poisoned")
                .get(&chat_id)
                .copied();
            match until {
                Some(until) if Instant::now() < until => {
                    tokio::time::sleep(until - Instant::now()).await;
                }
                _ => return,
            }
        }
    }

    async fn send_rich(
        &self,
        chat_id: i64,
        html: &str,
        disable_notification: bool,
        reply_markup: Option<Value>,
    ) -> Result<i64, CallError> {
        self.check_rate(chat_id)?;
        let res = self
            .api
            .send_rich_message(chat_id, html, disable_notification, reply_markup)
            .await;
        self.note_rate_limit(Some(chat_id), &res);
        let value = match res {
            Ok(value) => value,
            Err(CallError::Api(e)) if e.error_code == 429 => return Err(CallError::RateLimited),
            Err(e) => return Err(e),
        };
        value
            .get("message_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| CallError::Protocol("sendRichMessage: no message_id".into()))
    }

    async fn send_rich_retry(
        &self,
        chat_id: i64,
        html: &str,
        disable_notification: bool,
        reply_markup: Option<Value>,
    ) -> Result<i64, CallError> {
        loop {
            self.wait_cooldown(chat_id).await;
            match self
                .send_rich(chat_id, html, disable_notification, reply_markup.clone())
                .await
            {
                Err(CallError::RateLimited) => continue,
                other => return other,
            }
        }
    }

    async fn edit_text(
        &self,
        chat_id: i64,
        message_id: i64,
        html: &str,
        reply_markup: Option<Value>,
    ) -> Result<(), CallError> {
        self.check_rate(chat_id)?;
        let res = self
            .api
            .edit_message_text(chat_id, message_id, html, reply_markup)
            .await;
        self.note_rate_limit(Some(chat_id), &res);
        match res {
            Ok(_) => Ok(()),
            Err(CallError::Api(e)) if e.error_code == 429 => Err(CallError::RateLimited),
            Err(e) => Err(e),
        }
    }

    async fn delete_msg(&self, chat_id: i64, message_id: i64) -> Result<(), CallError> {
        self.check_rate(chat_id)?;
        let res = self.api.delete_message(chat_id, message_id).await;
        self.note_rate_limit(Some(chat_id), &res);
        match res {
            Ok(_) => Ok(()),
            Err(CallError::Api(e)) if e.error_code == 429 => Err(CallError::RateLimited),
            Err(e) => Err(e),
        }
    }

    async fn delete_msg_retry(&self, chat_id: i64, message_id: i64) -> Result<(), CallError> {
        loop {
            self.wait_cooldown(chat_id).await;
            match self.delete_msg(chat_id, message_id).await {
                Err(CallError::RateLimited) => continue,
                other => return other,
            }
        }
    }

    async fn answer_cb(&self, id: &str, text: Option<&str>, chat_id: Option<i64>) {
        loop {
            if let Some(chat_id) = chat_id {
                self.wait_cooldown(chat_id).await;
            }
            let res = self.api.answer_callback_query(id, text).await;
            self.note_rate_limit(chat_id, &res);
            match res {
                Ok(_) => return,
                Err(CallError::Api(e)) if e.error_code == 429 => {
                    if chat_id.is_none() {
                        let wait = e.retry_after.unwrap_or(1).max(1) as u64;
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                    }
                }
                Err(CallError::RateLimited) => {}
                Err(e) => {
                    tracing::warn!("telegram bot: answerCallbackQuery: {e}");
                    return;
                }
            }
        }
    }

    async fn handle_update(&self, update: Update) {
        if let Some(message) = update.message {
            if message.chat.kind != "private" {
                return;
            }
            let Some(from) = message.from else {
                return;
            };
            if !self.allowed.contains(&from.id) {
                return;
            }
            if message.text.as_deref().is_some_and(is_start_command) {
                self.handle_start(message.chat.id, message.message_id).await;
            } else {
                self.delete_incoming(message.chat.id, message.message_id)
                    .await;
            }
            return;
        }
        if let Some(cb) = update.callback_query {
            if !self.allowed.contains(&cb.from.id) {
                self.answer_cb(&cb.id, None, None).await;
                return;
            }
            if let Some(message) = &cb.message
                && !message.chat.kind.is_empty()
                && message.chat.kind != "private"
            {
                self.answer_cb(&cb.id, None, Some(message.chat.id)).await;
                return;
            }
            self.handle_callback(cb).await;
        }
    }

    async fn handle_start(&self, chat_id: i64, message_id: i64) {
        let lock = self.chat_lock(chat_id);
        let _guard = lock.lock().await;
        if let Err(e) = self.delete_msg_retry(chat_id, message_id).await {
            tracing::warn!("telegram bot: deleting /start in chat {chat_id}: {e}");
        }
        let old = match load_chat(&self.db, chat_id).await {
            Ok(row) => row.and_then(|r| r.anchor_message_id),
            Err(e) => {
                tracing::warn!("telegram bot: loading chat {chat_id}: {e}");
                return;
            }
        };
        if let Some(old_id) = old
            && let Err(e) = self.delete_msg_retry(chat_id, old_id).await
        {
            tracing::warn!("telegram bot: deleting old anchor in chat {chat_id}: {e}");
        }
        let data = match self.build_anchor_data().await {
            Ok(data) => data,
            Err(e) => {
                tracing::warn!("telegram bot: building anchor: {e}");
                return;
            }
        };
        let html = render_anchor(&data);
        match self.send_rich_retry(chat_id, &html, true, None).await {
            Ok(new_id) => {
                if let Err(e) = set_anchor(&self.db, chat_id, new_id, &html).await {
                    tracing::warn!("telegram bot: saving anchor for chat {chat_id}: {e}");
                }
            }
            Err(e) => {
                tracing::warn!("telegram bot: sending anchor in chat {chat_id}: {e}");
                if let Err(e) = clear_anchor(&self.db, chat_id).await {
                    tracing::warn!("telegram bot: clearing anchor for chat {chat_id}: {e}");
                }
            }
        }
    }

    async fn delete_incoming(&self, chat_id: i64, message_id: i64) {
        let lock = self.chat_lock(chat_id);
        let _guard = lock.lock().await;
        if let Err(e) = self.delete_msg_retry(chat_id, message_id).await {
            tracing::warn!("telegram bot: deleting message in chat {chat_id}: {e}");
        }
    }

    async fn handle_callback(&self, cb: CallbackQuery) {
        let Some(message) = &cb.message else {
            self.answer_cb(&cb.id, None, None).await;
            return;
        };
        let chat_id = message.chat.id;
        let message_id = message.message_id;
        match cb.data.as_deref() {
            Some("hide") => {
                let res = {
                    let lock = self.chat_lock(chat_id);
                    let _guard = lock.lock().await;
                    self.delete_msg_retry(chat_id, message_id).await
                };
                match res {
                    Ok(()) => {
                        if let Err(e) = self.forget_notice(chat_id, message_id).await {
                            tracing::warn!(
                                "telegram bot: forgetting notice in chat {chat_id}: {e}"
                            );
                        }
                        self.answer_cb(&cb.id, None, Some(chat_id)).await
                    }
                    Err(e) => {
                        if is_permanent_api_error(&e)
                            && let Err(e) = self.forget_notice(chat_id, message_id).await
                        {
                            tracing::warn!(
                                "telegram bot: forgetting notice in chat {chat_id}: {e}"
                            );
                        }
                        tracing::warn!("telegram bot: deleting notice in chat {chat_id}: {e}");
                        self.answer_cb(&cb.id, Some(HIDE_OLD_TEXT), Some(chat_id))
                            .await;
                    }
                }
            }
            Some("snooze") => {
                let res = {
                    let lock = self.chat_lock(chat_id);
                    let _guard = lock.lock().await;
                    self.delete_msg_retry(chat_id, message_id).await
                };
                match res {
                    Ok(()) => {
                        if let Err(e) = self.snooze_reminder(chat_id, message_id).await {
                            tracing::warn!(
                                "telegram bot: snoozing reminder in chat {chat_id}: {e}"
                            );
                        }
                        self.answer_cb(&cb.id, None, Some(chat_id)).await
                    }
                    Err(e) => {
                        if is_permanent_api_error(&e)
                            && let Err(e) = self.snooze_reminder(chat_id, message_id).await
                        {
                            tracing::warn!(
                                "telegram bot: snoozing reminder in chat {chat_id}: {e}"
                            );
                        }
                        tracing::warn!("telegram bot: deleting reminder in chat {chat_id}: {e}");
                        self.answer_cb(&cb.id, Some(HIDE_OLD_TEXT), Some(chat_id))
                            .await;
                    }
                }
            }
            _ => self.answer_cb(&cb.id, None, Some(chat_id)).await,
        }
    }

    async fn snooze_reminder(&self, chat_id: i64, message_id: i64) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE tg_reminders SET message_id = NULL WHERE chat_id = $1 AND message_id = $2",
        )
        .bind(chat_id)
        .bind(message_id)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    async fn forget_notice(&self, chat_id: i64, message_id: i64) -> sqlx::Result<()> {
        sqlx::query("DELETE FROM tg_sent_notices WHERE chat_id = $1 AND message_id = $2")
            .bind(chat_id)
            .bind(message_id)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    async fn remove_notice(&self, chat_id: i64, message_id: i64) -> sqlx::Result<bool> {
        match self.delete_msg(chat_id, message_id).await {
            Ok(()) => {
                self.forget_notice(chat_id, message_id).await?;
                Ok(true)
            }
            Err(e) if is_permanent_api_error(&e) => {
                self.forget_notice(chat_id, message_id).await?;
                Ok(true)
            }
            Err(CallError::RateLimited) => Ok(false),
            Err(e) => {
                if matches!(e, CallError::Transport(_)) {
                    tracing::warn!("telegram bot: deleting notice in chat {chat_id}: {e}");
                }
                Ok(false)
            }
        }
    }

    fn allow_edit(&self, chat_id: i64) -> bool {
        let mut map = self
            .last_edit_attempt
            .lock()
            .expect("edit attempt map poisoned");
        let now = Instant::now();
        match map.get(&chat_id) {
            Some(last) if now.duration_since(*last) < Duration::from_secs(TICK_SEC) => false,
            _ => {
                map.insert(chat_id, now);
                true
            }
        }
    }

    fn allow_reminder_edit(&self, chat_id: i64) -> bool {
        let mut map = self
            .reminder_edit_attempt
            .lock()
            .expect("reminder edit attempt map poisoned");
        let now = Instant::now();
        match map.get(&chat_id) {
            Some(last) if now.duration_since(*last) < Duration::from_secs(5 * 60) => false,
            _ => {
                map.insert(chat_id, now);
                true
            }
        }
    }

    async fn tick(&self) {
        if let Err(e) = self.update_anchors().await {
            tracing::warn!("telegram bot: updating anchors: {e}");
        }
        if let Err(e) = self.process_transitions().await {
            tracing::warn!("telegram bot: task transitions: {e}");
        }
        if let Err(e) = self.deliver_pending_notices().await {
            tracing::warn!("telegram bot: delivering notices: {e}");
        }
        if let Err(e) = self.delete_expired_notices().await {
            tracing::warn!("telegram bot: deleting expired notices: {e}");
        }
        if let Err(e) = self.update_reminders().await {
            tracing::warn!("telegram bot: updating reminders: {e}");
        }
    }

    async fn build_anchor_data(&self) -> sqlx::Result<AnchorData> {
        let now = Utc::now();
        let workers = db::list_workers(&self.db, self.offline_sec).await?;
        let workers_total = workers.len();
        let workers_online = workers
            .iter()
            .filter(|w| (now - w.last_seen).num_seconds() <= self.offline_sec)
            .count();
        let agents_busy: i64 = workers.iter().map(|w| i64::from(w.slots_busy)).sum();
        let agents_total: i64 = workers.iter().map(|w| i64::from(w.slots_total)).sum();

        let mut active = Vec::new();
        for status in ["queued", "running", "pre_review", "review", "needs_input"] {
            active.extend(db::list_tasks(&self.db, Some(status), 25).await?);
        }
        active.sort_by_key(|t| std::cmp::Reverse(t.id));
        let pre_ids: Vec<i64> = active
            .iter()
            .filter(|t| t.status == "pre_review")
            .map(|t| t.id)
            .collect();
        let reviewers: HashMap<i64, Option<String>> = db::running_reviews(&self.db, &pre_ids)
            .await?
            .into_iter()
            .map(|r| (r.task_id, r.worker))
            .collect();
        let active = active
            .into_iter()
            .map(|t| {
                let worker = if t.status == "pre_review" {
                    reviewers
                        .get(&t.id)
                        .and_then(|w| w.clone())
                        .or_else(|| t.worker.clone())
                } else {
                    t.worker.clone()
                };
                let (steps, phase) = if t.status == "running" {
                    match &t.activity {
                        Some(a) => (Some(a.0.steps), Some(a.0.phase.clone())),
                        None => (None, None),
                    }
                } else {
                    (None, None)
                };
                AnchorTask {
                    id: t.id,
                    title: t.title,
                    status: t.status,
                    worker,
                    steps,
                    phase,
                }
            })
            .collect();
        let active = order_active_tasks(active);

        let recent_rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT id, title, status FROM tasks \
             WHERE status IN ('merged', 'failed', 'cancelled', 'resolved') \
             ORDER BY finished_at DESC NULLS LAST, id DESC LIMIT 5",
        )
        .fetch_all(&self.db)
        .await?;
        let recent = recent_rows
            .into_iter()
            .map(|(id, title, status)| AnchorTask {
                id,
                title,
                status,
                worker: None,
                steps: None,
                phase: None,
            })
            .collect();

        Ok(AnchorData {
            workers_online,
            workers_total,
            agents_busy,
            agents_total,
            active,
            recent,
            now,
        })
    }

    async fn update_anchors(&self) -> sqlx::Result<()> {
        let chats: Vec<ChatRow> = sqlx::query_as(
            "SELECT chat_id, anchor_message_id, last_render FROM tg_chats ORDER BY chat_id",
        )
        .fetch_all(&self.db)
        .await?;
        if chats.is_empty() {
            return Ok(());
        }
        let data = self.build_anchor_data().await?;
        let html = render_anchor(&data);
        let new_key = anchor_key(&html).to_string();
        for chat in chats {
            if !self.allowed.contains(&chat.chat_id) {
                continue;
            }
            if chat.anchor_message_id.is_none() {
                continue;
            }
            let chat_id = chat.chat_id;
            let lock = self.chat_lock(chat_id);
            let _guard = lock.lock().await;
            let Some(current) = load_chat(&self.db, chat_id).await? else {
                continue;
            };
            let Some(message_id) = current.anchor_message_id else {
                continue;
            };
            let old_key = current.last_render.as_deref().map(anchor_key).unwrap_or("");
            if new_key == old_key {
                continue;
            }
            if !self.allow_edit(chat_id) {
                continue;
            }
            match self.edit_text(chat_id, message_id, &html, None).await {
                Ok(()) => save_render(&self.db, chat_id, &html).await?,
                Err(CallError::RateLimited) => {}
                Err(CallError::Api(e)) => {
                    if e.is_not_modified() {
                        save_render(&self.db, chat_id, &html).await?;
                    } else if e.is_anchor_gone() {
                        clear_anchor(&self.db, chat_id).await?;
                    } else if e.error_code == 400 {
                        self.replace_anchor(chat_id, message_id, &html).await?;
                    } else {
                        tracing::warn!(
                            "telegram bot: editing anchor in chat {chat_id}: telegram API error in {}: {}",
                            e.method,
                            e.error_code
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!("telegram bot: editing anchor in chat {chat_id}: {e}");
                }
            }
        }
        Ok(())
    }

    async fn replace_anchor(&self, chat_id: i64, old_id: i64, html: &str) -> sqlx::Result<()> {
        if self.check_rate(chat_id).is_err() {
            return Ok(());
        }
        match self.delete_msg(chat_id, old_id).await {
            Ok(()) => {}
            Err(CallError::RateLimited) => return Ok(()),
            Err(e) => {
                tracing::warn!("telegram bot: deleting old anchor in chat {chat_id}: {e}");
            }
        }
        match self.send_rich_retry(chat_id, html, true, None).await {
            Ok(new_id) => {
                set_anchor(&self.db, chat_id, new_id, html).await?;
            }
            Err(e) => {
                tracing::warn!("telegram bot: sending anchor in chat {chat_id}: {e}");
                clear_anchor(&self.db, chat_id).await?;
            }
        }
        Ok(())
    }

    async fn process_transitions(&self) -> sqlx::Result<()> {
        let stored_rows: Vec<(i64, String, i32)> =
            sqlx::query_as("SELECT task_id, status, iteration FROM tg_task_status")
                .fetch_all(&self.db)
                .await?;
        let seed = stored_rows.is_empty();
        let sql = if seed {
            "SELECT t.id, t.title, t.status, t.iteration, t.worker, t.model, \
                (SELECT k.name FROM provider_keys k WHERE k.id = t.key_id) AS key_name, \
                t.report, t.pr_url, t.pr_number, t.failure_reason, t.review_note \
             FROM tasks t ORDER BY t.id"
        } else {
            "SELECT t.id, t.title, t.status, t.iteration, t.worker, t.model, \
                (SELECT k.name FROM provider_keys k WHERE k.id = t.key_id) AS key_name, \
                t.report, t.pr_url, t.pr_number, t.failure_reason, t.review_note \
             FROM tasks t WHERE t.updated_at > now() - interval '24 hours' ORDER BY t.id"
        };
        let tasks: Vec<TransitionTask> = sqlx::query_as(sql).fetch_all(&self.db).await?;
        if tasks.is_empty() && seed {
            return Ok(());
        }
        let stored: HashMap<i64, (String, i32)> = stored_rows
            .into_iter()
            .map(|(id, status, iteration)| (id, (status, iteration)))
            .collect();
        let current: Vec<(i64, String, i32)> = tasks
            .iter()
            .map(|t| (t.id, t.status.clone(), t.iteration))
            .collect();
        let plan = plan_transitions(&current, &stored, seed);
        if plan.updates.is_empty() {
            return Ok(());
        }
        let by_id: HashMap<i64, &TransitionTask> = tasks.iter().map(|t| (t.id, t)).collect();
        let mut pending: Vec<(i64, i32, String, i64, String)> = Vec::new();
        if !plan.notices.is_empty() {
            let chats: Vec<i64> =
                sqlx::query_scalar("SELECT chat_id FROM tg_chats ORDER BY chat_id")
                    .fetch_all(&self.db)
                    .await?;
            let chats: Vec<i64> = chats
                .into_iter()
                .filter(|chat_id| self.allowed.contains(chat_id))
                .collect();
            if !chats.is_empty() {
                for id in &plan.notices {
                    if let Some(task) = by_id.get(id) {
                        let html = self.build_notice_html(task).await;
                        for &chat_id in &chats {
                            pending.push((
                                task.id,
                                task.iteration,
                                task.status.clone(),
                                chat_id,
                                html.clone(),
                            ));
                        }
                    }
                }
            }
        }
        let mut tx = self.db.begin().await?;
        for (id, status, iteration) in plan.updates {
            sqlx::query(
                "INSERT INTO tg_task_status (task_id, status, iteration) VALUES ($1,$2,$3) \
                 ON CONFLICT (task_id) DO UPDATE SET status = EXCLUDED.status, \
                 iteration = EXCLUDED.iteration",
            )
            .bind(id)
            .bind(&status)
            .bind(iteration)
            .execute(&mut *tx)
            .await?;
        }
        for (task_id, iteration, status, chat_id, html) in pending {
            sqlx::query(
                "INSERT INTO tg_pending_notices (task_id, iteration, status, chat_id, html) \
                 VALUES ($1,$2,$3,$4,$5)",
            )
            .bind(task_id)
            .bind(iteration)
            .bind(&status)
            .bind(chat_id)
            .bind(&html)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn deliver_pending_notices(&self) -> sqlx::Result<()> {
        let rows: Vec<PendingNotice> =
            sqlx::query_as("SELECT id, task_id, chat_id, html FROM tg_pending_notices ORDER BY id")
                .fetch_all(&self.db)
                .await?;
        for row in rows {
            if !self.allowed.contains(&row.chat_id) {
                sqlx::query("DELETE FROM tg_pending_notices WHERE id = $1")
                    .bind(row.id)
                    .execute(&self.db)
                    .await?;
                continue;
            }
            let res = {
                let lock = self.chat_lock(row.chat_id);
                let _guard = lock.lock().await;
                if self.check_rate(row.chat_id).is_err() {
                    continue;
                }
                self.send_rich(row.chat_id, &row.html, false, Some(hide_keyboard()))
                    .await
            };
            match res {
                Ok(message_id) => {
                    let mut tx = self.db.begin().await?;
                    sqlx::query(
                        "INSERT INTO tg_sent_notices (chat_id, message_id, task_id) \
                         VALUES ($1,$2,$3)",
                    )
                    .bind(row.chat_id)
                    .bind(message_id)
                    .bind(row.task_id)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query("DELETE FROM tg_pending_notices WHERE id = $1")
                        .bind(row.id)
                        .execute(&mut *tx)
                        .await?;
                    tx.commit().await?;
                    let old_ids: Vec<i64> = sqlx::query_scalar(
                        "SELECT message_id FROM tg_sent_notices \
                         WHERE chat_id = $1 AND task_id = $2 AND message_id <> $3 \
                         ORDER BY message_id",
                    )
                    .bind(row.chat_id)
                    .bind(row.task_id)
                    .bind(message_id)
                    .fetch_all(&self.db)
                    .await?;
                    if !old_ids.is_empty() {
                        let lock = self.chat_lock(row.chat_id);
                        let _guard = lock.lock().await;
                        for old_id in old_ids {
                            self.remove_notice(row.chat_id, old_id).await?;
                        }
                    }
                }
                Err(CallError::RateLimited) => {}
                Err(e) => {
                    tracing::warn!("telegram bot: sending notice to chat {}: {e}", row.chat_id);
                    if is_permanent_api_error(&e) {
                        sqlx::query("DELETE FROM tg_pending_notices WHERE id = $1")
                            .bind(row.id)
                            .execute(&self.db)
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn delete_expired_notices(&self) -> sqlx::Result<()> {
        let ttl = crate::ui::notice_ttl_min(&self.db).await?;
        sqlx::query("DELETE FROM tg_sent_notices WHERE sent_at < now() - interval '48 hours'")
            .execute(&self.db)
            .await?;
        if ttl <= 0 {
            return Ok(());
        }
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT chat_id, message_id FROM tg_sent_notices \
             WHERE chat_id = ANY($1) AND sent_at <= now() - make_interval(mins => $2::int) \
             ORDER BY sent_at LIMIT 50",
        )
        .bind(self.allowed.as_slice())
        .bind(ttl)
        .fetch_all(&self.db)
        .await?;
        let mut failed = HashSet::new();
        for (chat_id, message_id) in rows {
            if failed.contains(&chat_id) {
                continue;
            }
            let lock = self.chat_lock(chat_id);
            let _guard = lock.lock().await;
            if !self.remove_notice(chat_id, message_id).await? {
                failed.insert(chat_id);
            }
        }
        Ok(())
    }

    async fn update_reminders(&self) -> sqlx::Result<()> {
        let delay = crate::ui::reminder_min(&self.db).await?;
        let now = Utc::now();
        let tasks = if delay <= 0 {
            Vec::new()
        } else {
            let min_wait = chrono::Duration::minutes(delay);
            let max_wait = chrono::Duration::days(7);
            pending::waiting(&self.db, None)
                .await?
                .into_iter()
                .filter(|task| {
                    let waited = now - pending::since(task);
                    waited >= min_wait && waited <= max_wait
                })
                .collect::<Vec<_>>()
        };
        let content = if tasks.is_empty() {
            None
        } else {
            let text = render_reminder(&tasks, now);
            let keyboard = reminder_keyboard(&tasks, self.public_url.as_deref());
            Some(ReminderContent::new(text, keyboard))
        };
        let chats: Vec<i64> = sqlx::query_scalar("SELECT chat_id FROM tg_chats ORDER BY chat_id")
            .fetch_all(&self.db)
            .await?;
        for chat_id in chats {
            if !self.allowed.contains(&chat_id) {
                continue;
            }
            if let Err(e) = self
                .update_reminder_chat(chat_id, content.as_ref(), now)
                .await
            {
                tracing::warn!("telegram bot: reminder in chat {chat_id}: {e}");
            }
        }
        Ok(())
    }

    async fn update_reminder_chat(
        &self,
        chat_id: i64,
        content: Option<&ReminderContent>,
        now: DateTime<Utc>,
    ) -> sqlx::Result<()> {
        let lock = self.chat_lock(chat_id);
        let _guard = lock.lock().await;
        let mut row = load_reminder(&self.db, chat_id).await?;
        if let Some(current) = row.as_ref()
            && let Some(stale) = current.stale_message_id
            && current.message_id != Some(stale)
        {
            match self.delete_msg(chat_id, stale).await {
                Ok(()) => {
                    finalize_stale_reminder(&self.db, chat_id, stale).await?;
                    row = load_reminder(&self.db, chat_id).await?;
                }
                Err(e) if is_permanent_api_error(&e) => {
                    finalize_stale_reminder(&self.db, chat_id, stale).await?;
                    row = load_reminder(&self.db, chat_id).await?;
                }
                Err(e) => {
                    tracing::warn!("telegram bot: deleting stale reminder in chat {chat_id}: {e}");
                    return Ok(());
                }
            }
        }
        let plan = plan_reminder(row.as_ref(), content.map(|c| c.render.as_str()), now);
        match plan {
            ReminderPlan::Nothing => {}
            ReminderPlan::Remove => {
                let Some(row) = row.as_ref() else {
                    return Ok(());
                };
                if let Some(message_id) = row.message_id {
                    match self.delete_msg(chat_id, message_id).await {
                        Ok(()) => delete_reminder(&self.db, chat_id).await?,
                        Err(e) if is_permanent_api_error(&e) => {
                            delete_reminder(&self.db, chat_id).await?;
                        }
                        Err(e) => {
                            tracing::warn!(
                                "telegram bot: deleting reminder in chat {chat_id}: {e}"
                            );
                        }
                    }
                } else {
                    delete_reminder(&self.db, chat_id).await?;
                }
            }
            ReminderPlan::Send => {
                let Some(content) = content else {
                    return Ok(());
                };
                match self
                    .send_rich_retry(
                        chat_id,
                        &content.text,
                        false,
                        Some(content.keyboard.clone()),
                    )
                    .await
                {
                    Ok(message_id) => {
                        sqlx::query(
                            "INSERT INTO tg_reminders \
                             (chat_id, message_id, render, first_at, sent_at, repeats) \
                             VALUES ($1, $2, $3, now(), now(), 0)",
                        )
                        .bind(chat_id)
                        .bind(message_id)
                        .bind(&content.render)
                        .execute(&self.db)
                        .await?;
                    }
                    Err(e) => {
                        tracing::warn!("telegram bot: sending reminder in chat {chat_id}: {e}");
                    }
                }
            }
            ReminderPlan::Repeat => {
                let (Some(content), Some(row)) = (content, row.as_ref()) else {
                    return Ok(());
                };
                match self
                    .send_rich_retry(
                        chat_id,
                        &content.text,
                        false,
                        Some(content.keyboard.clone()),
                    )
                    .await
                {
                    Ok(message_id) => {
                        if let Some(old_id) = row.message_id {
                            sqlx::query(
                                "UPDATE tg_reminders SET message_id = $2, \
                                 stale_message_id = $3, render = $4, sent_at = now() \
                                 WHERE chat_id = $1",
                            )
                            .bind(chat_id)
                            .bind(message_id)
                            .bind(old_id)
                            .bind(&content.render)
                            .execute(&self.db)
                            .await?;
                            if self.delete_stale_reminder(chat_id, old_id).await {
                                finalize_stale_reminder(&self.db, chat_id, old_id).await?;
                            }
                        } else {
                            sqlx::query(
                                "UPDATE tg_reminders SET message_id = $2, \
                                 stale_message_id = NULL, render = $3, sent_at = now(), \
                                 repeats = repeats + 1 WHERE chat_id = $1",
                            )
                            .bind(chat_id)
                            .bind(message_id)
                            .bind(&content.render)
                            .execute(&self.db)
                            .await?;
                        }
                    }
                    Err(e) => {
                        tracing::warn!("telegram bot: repeating reminder in chat {chat_id}: {e}");
                    }
                }
            }
            ReminderPlan::Edit => {
                let (Some(content), Some(row)) = (content, row.as_ref()) else {
                    return Ok(());
                };
                let Some(message_id) = row.message_id else {
                    return Ok(());
                };
                if !self.allow_reminder_edit(chat_id) {
                    return Ok(());
                }
                match self
                    .edit_text(
                        chat_id,
                        message_id,
                        &content.text,
                        Some(content.keyboard.clone()),
                    )
                    .await
                {
                    Ok(()) => {
                        update_reminder_render(&self.db, chat_id, &content.render).await?;
                    }
                    Err(CallError::RateLimited) => {}
                    Err(CallError::Api(e)) => {
                        if e.is_not_modified() {
                            update_reminder_render(&self.db, chat_id, &content.render).await?;
                        } else if e.is_anchor_gone() {
                            sqlx::query(
                                "UPDATE tg_reminders SET message_id = NULL WHERE chat_id = $1",
                            )
                            .bind(chat_id)
                            .execute(&self.db)
                            .await?;
                        } else {
                            tracing::warn!(
                                "telegram bot: editing reminder in chat {chat_id}: \
                                 telegram API error in {}: {}",
                                e.method,
                                e.error_code
                            );
                        }
                    }
                    Err(e) => {
                        tracing::warn!("telegram bot: editing reminder in chat {chat_id}: {e}");
                    }
                }
            }
        }
        Ok(())
    }

    async fn delete_stale_reminder(&self, chat_id: i64, message_id: i64) -> bool {
        match self.delete_msg(chat_id, message_id).await {
            Ok(()) => true,
            Err(e) if is_permanent_api_error(&e) => true,
            Err(e) => {
                tracing::warn!("telegram bot: deleting old reminder in chat {chat_id}: {e}");
                false
            }
        }
    }

    async fn build_notice_html(&self, task: &TransitionTask) -> String {
        let usage = match db::task_usage(&self.db, task.id).await {
            Ok(usage) => usage,
            Err(e) => {
                tracing::warn!("telegram bot: usage for task {}: {e}", task.id);
                Default::default()
            }
        };
        let report = task.report.as_ref().map(|r| &r.0);
        let verify = report.and_then(|r| r.verify.as_ref()).map(|v| v.passed);
        let duration_sec = report.map(|r| r.duration_sec);
        let reason = task
            .failure_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                task.review_note
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let (tokens, cost_usd) = if usage.runs > 0 {
            (Some(usage.tokens()), Some(usage.cost_usd()))
        } else {
            (None, None)
        };
        let data = NoticeData {
            id: task.id,
            title: task.title.clone(),
            status: task.status.clone(),
            worker: task.worker.clone(),
            model: task.model.clone(),
            key: task.key_name.clone(),
            verify,
            duration_sec,
            tokens,
            cost_usd,
            // The admin can change the currency label at run time (ui_settings).
            currency: crate::ui::currency(&self.db, &self.currency)
                .await
                .unwrap_or_else(|_| self.currency.clone()),
            pr_url: task.pr_url.clone(),
            pr_number: task.pr_number,
            reason,
        };
        render_notice(&data)
    }
}

fn is_permanent_api_error(e: &CallError) -> bool {
    matches!(e, CallError::Api(api) if api.error_code != 429 && (400..500).contains(&api.error_code))
}

fn is_start_command(text: &str) -> bool {
    let Some(first) = text.split_whitespace().next() else {
        return false;
    };
    first == "/start" || first.starts_with("/start@")
}

async fn load_chat(db: &Db, chat_id: i64) -> sqlx::Result<Option<ChatRow>> {
    sqlx::query_as(
        "SELECT chat_id, anchor_message_id, last_render FROM tg_chats WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_optional(db)
    .await
}

async fn set_anchor(db: &Db, chat_id: i64, message_id: i64, render: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO tg_chats (chat_id, anchor_message_id, last_render, updated_at) \
         VALUES ($1,$2,$3,now()) ON CONFLICT (chat_id) DO UPDATE SET \
         anchor_message_id = EXCLUDED.anchor_message_id, last_render = EXCLUDED.last_render, \
         updated_at = now()",
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(render)
    .execute(db)
    .await?;
    Ok(())
}

async fn save_render(db: &Db, chat_id: i64, render: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE tg_chats SET last_render = $2, updated_at = now() WHERE chat_id = $1")
        .bind(chat_id)
        .bind(render)
        .execute(db)
        .await?;
    Ok(())
}

async fn clear_anchor(db: &Db, chat_id: i64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE tg_chats SET anchor_message_id = NULL, updated_at = now() WHERE chat_id = $1",
    )
    .bind(chat_id)
    .execute(db)
    .await?;
    Ok(())
}

async fn load_reminder(db: &Db, chat_id: i64) -> sqlx::Result<Option<ReminderRow>> {
    sqlx::query_as(
        "SELECT chat_id, message_id, stale_message_id, render, first_at, sent_at, repeats \
         FROM tg_reminders WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_optional(db)
    .await
}

async fn delete_reminder(db: &Db, chat_id: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM tg_reminders WHERE chat_id = $1")
        .bind(chat_id)
        .execute(db)
        .await?;
    Ok(())
}

async fn finalize_stale_reminder(db: &Db, chat_id: i64, message_id: i64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE tg_reminders SET stale_message_id = NULL, repeats = repeats + 1 \
         WHERE chat_id = $1 AND stale_message_id = $2",
    )
    .bind(chat_id)
    .bind(message_id)
    .execute(db)
    .await?;
    Ok(())
}

async fn update_reminder_render(db: &Db, chat_id: i64, render: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE tg_reminders SET render = $2 WHERE chat_id = $1")
        .bind(chat_id)
        .bind(render)
        .execute(db)
        .await?;
    Ok(())
}

async fn sleep_or_shutdown(shutdown: &CancellationToken, duration: Duration) {
    tokio::select! {
        _ = shutdown.cancelled() => {}
        _ = tokio::time::sleep(duration) => {}
    }
}

async fn updates_loop(bot: Arc<Bot>, shutdown: CancellationToken) {
    let mut offset = 0i64;
    let mut webhook_logged = false;
    loop {
        if shutdown.is_cancelled() {
            return;
        }
        let res = tokio::select! {
            _ = shutdown.cancelled() => return,
            res = bot.api.get_updates(offset) => res,
        };
        match res {
            Ok(updates) => {
                webhook_logged = false;
                for update in updates {
                    offset = offset.max(update.update_id + 1);
                    bot.handle_update(update).await;
                }
            }
            Err(CallError::Api(e)) if e.error_code == 409 => {
                if !webhook_logged {
                    tracing::warn!(
                        "telegram bot: getUpdates returned {} (a webhook must not be set for this bot)",
                        e.error_code
                    );
                    webhook_logged = true;
                }
                sleep_or_shutdown(&shutdown, Duration::from_secs(60)).await;
            }
            Err(CallError::Api(e)) if e.error_code == 429 => {
                let wait = e.retry_after.unwrap_or(1).max(1) as u64;
                tracing::warn!("telegram bot: getUpdates rate limited, waiting {wait}s");
                sleep_or_shutdown(&shutdown, Duration::from_secs(wait)).await;
            }
            Err(e) => {
                tracing::warn!("telegram bot: getUpdates: {e}");
                sleep_or_shutdown(&shutdown, Duration::from_secs(5)).await;
            }
        }
    }
}

async fn tick_loop(bot: Arc<Bot>, shutdown: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(TICK_SEC));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tick.tick() => {}
        }
        bot.tick().await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorTask {
    pub id: i64,
    pub title: String,
    pub status: String,
    pub worker: Option<String>,
    pub steps: Option<u32>,
    pub phase: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AnchorData {
    pub workers_online: usize,
    pub workers_total: usize,
    pub agents_busy: i64,
    pub agents_total: i64,
    pub active: Vec<AnchorTask>,
    pub recent: Vec<AnchorTask>,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NoticeData {
    pub id: i64,
    pub title: String,
    pub status: String,
    pub worker: Option<String>,
    pub model: Option<String>,
    pub key: Option<String>,
    pub verify: Option<bool>,
    pub duration_sec: Option<u64>,
    pub tokens: Option<i64>,
    pub cost_usd: Option<f64>,
    pub currency: String,
    pub pr_url: Option<String>,
    pub pr_number: Option<i32>,
    pub reason: Option<String>,
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn status_label(status: &str) -> &str {
    match status {
        "queued" => "в очереди",
        "running" => "в работе",
        "pre_review" => "пред-ревью",
        "review" => "на ревью",
        "merged" => "смержено",
        "failed" => "ошибка",
        "needs_input" => "вопрос",
        "cancelled" => "отменено",
        "resolved" => "закрыта",
        other => other,
    }
}

pub fn notify_status(status: &str) -> bool {
    matches!(
        status,
        "review" | "merged" | "failed" | "needs_input" | "cancelled"
    )
}

fn cut_title(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    } else {
        s.to_string()
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        s.to_string()
    }
}

fn fmt_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} с")
    } else if secs < 3600 {
        format!("{} мин {} с", secs / 60, secs % 60)
    } else {
        format!("{} ч {} мин", secs / 3600, (secs % 3600) / 60)
    }
}

fn active_rank(status: &str) -> u8 {
    match status {
        "needs_input" => 0,
        "review" => 1,
        _ => 2,
    }
}

fn order_active_tasks(mut tasks: Vec<AnchorTask>) -> Vec<AnchorTask> {
    tasks.sort_by_key(|t| active_rank(&t.status));
    tasks.truncate(25);
    tasks
}

pub fn render_anchor(data: &AnchorData) -> String {
    let mut s = String::new();
    s.push_str("<h3>Кластер</h3>\n");
    s.push_str(&format!(
        "<p>Воркеры: {}/{} онлайн · агенты: {}/{} заняты</p>\n",
        data.workers_online, data.workers_total, data.agents_busy, data.agents_total
    ));
    if data.active.is_empty() {
        s.push_str("<p>Активных задач нет</p>\n");
    } else {
        s.push_str("<table bordered striped compact><tr><th>#</th><th>Задача</th><th>Статус</th><th>Воркер</th><th>Ход</th></tr>");
        let active = order_active_tasks(data.active.clone());
        for t in &active {
            let progress = if t.status == "running" {
                let phase = t
                    .phase
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .map(|p| truncate_chars(p, ANCHOR_FIELD_CAP));
                match (t.steps, phase.as_deref()) {
                    (Some(steps), Some(phase)) => format!("шаг {steps} · {phase}"),
                    (Some(steps), None) => format!("шаг {steps}"),
                    (None, Some(phase)) => phase.to_string(),
                    (None, None) => "—".into(),
                }
            } else {
                "—".into()
            };
            s.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                t.id,
                escape_html(&cut_title(&t.title, 40)),
                escape_html(&truncate_chars(status_label(&t.status), ANCHOR_FIELD_CAP)),
                escape_html(&truncate_chars(
                    t.worker.as_deref().unwrap_or("—"),
                    ANCHOR_FIELD_CAP
                )),
                escape_html(&progress),
            ));
        }
        s.push_str("</table>\n");
    }
    s.push_str("<h4>Недавно завершённые</h4>\n");
    s.push_str("<table bordered striped compact><tr><th>#</th><th>Задача</th><th>Статус</th></tr>");
    for t in data.recent.iter().take(5) {
        s.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
            t.id,
            escape_html(&cut_title(&t.title, 40)),
            escape_html(&truncate_chars(status_label(&t.status), ANCHOR_FIELD_CAP)),
        ));
    }
    s.push_str("</table>\n");
    s.push_str(&format!(
        "<p>обновлено {}</p>",
        data.now.format("%H:%M UTC")
    ));
    s
}

pub fn anchor_key(rendered: &str) -> &str {
    let trimmed = rendered.trim_end_matches('\n');
    match trimmed.rsplit_once('\n') {
        Some((body, last)) if last.starts_with("<p>обновлено ") => body,
        _ => trimmed,
    }
}

pub fn render_notice(data: &NoticeData) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "<h3>#{} {}</h3>\n",
        data.id,
        escape_html(&truncate_chars(&data.title, NOTICE_TITLE_CAP))
    ));
    s.push_str("<table compact>");
    let row = |s: &mut String, label: &str, value: &str| {
        s.push_str(&format!("<tr><td>{label}</td><td>{value}</td></tr>"));
    };
    row(
        &mut s,
        "Статус",
        &escape_html(&truncate_chars(
            status_label(&data.status),
            NOTICE_SHORT_CAP,
        )),
    );
    row(
        &mut s,
        "Воркер",
        &escape_html(&truncate_chars(
            data.worker
                .as_deref()
                .filter(|w| !w.is_empty())
                .unwrap_or("—"),
            NOTICE_SHORT_CAP,
        )),
    );
    let model = match (
        data.model.as_deref().filter(|m| !m.is_empty()),
        data.key.as_deref().filter(|k| !k.is_empty()),
    ) {
        (Some(model), Some(key)) => format!(
            "{} @ {}",
            truncate_chars(model, NOTICE_SHORT_CAP),
            truncate_chars(key, NOTICE_SHORT_CAP)
        ),
        (Some(model), None) => truncate_chars(model, NOTICE_SHORT_CAP),
        (None, Some(key)) => format!("@ {}", truncate_chars(key, NOTICE_SHORT_CAP)),
        (None, None) => "—".into(),
    };
    row(&mut s, "Модель", &escape_html(&model));
    let verify = match data.verify {
        Some(true) => "✓",
        Some(false) => "✗",
        None => "—",
    };
    row(&mut s, "Проверка", verify);
    let duration = data
        .duration_sec
        .map(fmt_duration)
        .unwrap_or_else(|| "—".into());
    row(&mut s, "Длительность", &escape_html(&duration));
    let cost = match (data.tokens, data.cost_usd) {
        (Some(tokens), Some(cost)) => {
            format!(
                "{} токенов · {}",
                fmt_tokens(tokens),
                fmt_cost(cost, &data.currency)
            )
        }
        (Some(tokens), None) => format!("{} токенов", fmt_tokens(tokens)),
        (None, Some(cost)) => fmt_cost(cost, &data.currency),
        (None, None) => "—".into(),
    };
    row(&mut s, "Затраты", &escape_html(&cost));
    let pr = match (
        data.pr_url.as_deref().filter(|u| !u.is_empty()),
        data.pr_number,
    ) {
        (Some(url), Some(number)) => {
            let url = escape_html(&truncate_chars(url, NOTICE_URL_CAP));
            format!("<a href=\"{url}\">#{number}</a>")
        }
        (Some(url), None) => {
            let url = escape_html(&truncate_chars(url, NOTICE_URL_CAP));
            format!("<a href=\"{url}\">{url}</a>")
        }
        (None, Some(number)) => format!("#{number}"),
        (None, None) => "—".into(),
    };
    row(&mut s, "PR", &pr);
    if let Some(reason) = data
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        row(
            &mut s,
            "Причина",
            &escape_html(&truncate_chars(reason, NOTICE_REASON_CAP)),
        );
    }
    s.push_str("</table>");
    s
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TransitionPlan {
    pub updates: Vec<(i64, String, i32)>,
    pub notices: Vec<i64>,
}

pub fn plan_transitions(
    tasks: &[(i64, String, i32)],
    stored: &HashMap<i64, (String, i32)>,
    seed: bool,
) -> TransitionPlan {
    let mut plan = TransitionPlan::default();
    for (id, status, iteration) in tasks {
        if seed {
            plan.updates.push((*id, status.clone(), *iteration));
        } else if stored.get(id) != Some(&(status.clone(), *iteration)) {
            plan.updates.push((*id, status.clone(), *iteration));
            if notify_status(status) {
                plan.notices.push(*id);
            }
        }
    }
    plan
}

pub fn plan_reminder(
    row: Option<&ReminderRow>,
    content: Option<&str>,
    now: DateTime<Utc>,
) -> ReminderPlan {
    let Some(content) = content else {
        return if row.is_some() {
            ReminderPlan::Remove
        } else {
            ReminderPlan::Nothing
        };
    };
    let Some(row) = row else {
        return ReminderPlan::Send;
    };
    if reminder_repeat_due(row, now) {
        return ReminderPlan::Repeat;
    }
    if row.message_id.is_none() {
        return ReminderPlan::Nothing;
    }
    if row.render != content {
        return ReminderPlan::Edit;
    }
    ReminderPlan::Nothing
}

fn reminder_repeat_due(row: &ReminderRow, now: DateTime<Utc>) -> bool {
    let due = match row.repeats {
        0 => row.first_at + chrono::Duration::hours(2),
        1 => row.first_at + chrono::Duration::hours(8),
        _ => row.sent_at + chrono::Duration::hours(24),
    };
    // After a long stop of the master several repeats can be overdue: send one.
    now >= due && now - row.sent_at >= chrono::Duration::hours(1)
}

const REMINDER_TITLE_CAP: usize = 60;
const REMINDER_TASK_LIMIT: usize = 10;
const REMINDER_BUTTON_TASKS: usize = 5;

fn reminder_wait_text(since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - since).num_seconds().max(0);
    if secs < 3600 {
        format!("{} мин", (secs / 600) * 10)
    } else {
        pending::wait_text(since, now)
    }
}

pub fn render_reminder(tasks: &[db::TaskRow], now: DateTime<Utc>) -> String {
    let total = tasks.len();
    let mut lines = vec![format!("⏰ Ждут решения: {total}")];
    let shown = &tasks[..total.min(REMINDER_TASK_LIMIT)];
    let mut repos: Vec<&str> = Vec::new();
    for task in tasks {
        if !repos.contains(&task.repo.as_str()) {
            repos.push(&task.repo);
        }
    }
    let grouped = repos.len() > 1;
    let task_line = |task: &db::TaskRow| {
        format!(
            "#{} {}, {} — {}",
            task.id,
            escape_html(status_label(&task.status)),
            escape_html(&reminder_wait_text(pending::since(task), now)),
            escape_html(&cut_title(&task.title, REMINDER_TITLE_CAP)),
        )
    };
    if grouped {
        let mut groups: Vec<(&str, Vec<&db::TaskRow>)> = Vec::new();
        for task in shown {
            if let Some((_, items)) = groups
                .iter_mut()
                .find(|(repo, _)| *repo == task.repo.as_str())
            {
                items.push(task);
            } else {
                groups.push((task.repo.as_str(), vec![task]));
            }
        }
        for (repo, items) in groups {
            lines.push(format!("<b>{}</b>", escape_html(repo)));
            for task in items {
                lines.push(task_line(task));
            }
        }
    } else {
        for task in shown {
            lines.push(task_line(task));
        }
    }
    if total > shown.len() {
        lines.push(format!("и ещё {}", total - shown.len()));
    }
    // Line breaks alone are not kept in a rich message.
    let mut html = format!("<h4>{}</h4>", lines[0]);
    for line in &lines[1..] {
        html.push_str(&format!("\n<p>{line}</p>"));
    }
    html
}

fn valid_http_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "http" | "https"))
}

pub fn reminder_keyboard(tasks: &[db::TaskRow], public_url: Option<&str>) -> Value {
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let admin_base = public_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| url.trim_end_matches('/'));
    for task in tasks.iter().take(REMINDER_BUTTON_TASKS) {
        let mut row = Vec::new();
        if let Some(base) = admin_base {
            let url = format!("{base}/#/tasks?task={}", task.id);
            if valid_http_url(&url) {
                row.push(json!({
                    "text": format!("#{} в админке", task.id),
                    "url": url,
                }));
            }
        }
        if let Some(pr_url) = task.pr_url.as_deref().filter(|url| !url.is_empty())
            && valid_http_url(pr_url)
        {
            let label = match task.pr_number {
                Some(number) => format!("PR #{number}"),
                None => "PR".to_string(),
            };
            row.push(json!({"text": label, "url": pr_url}));
        }
        if !row.is_empty() {
            rows.push(row);
        }
    }
    rows.push(vec![json!({
        "text": "Скрыть до следующего напоминания",
        "callback_data": "snooze",
    })]);
    json!({"inline_keyboard": rows})
}

fn hide_keyboard() -> Value {
    json!({"inline_keyboard": [[{"text": "Скрыть", "callback_data": "hide"}]]})
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 21, hour, minute, 0).unwrap()
    }

    fn task(id: i64, title: &str, status: &str) -> AnchorTask {
        AnchorTask {
            id,
            title: title.into(),
            status: status.into(),
            worker: None,
            steps: None,
            phase: None,
        }
    }

    #[test]
    fn resolved_is_labeled_closed_and_sends_no_notice() {
        assert_eq!(status_label("resolved"), "закрыта");
        assert!(!notify_status("resolved"));
    }

    #[test]
    fn needs_input_is_labeled_as_question_and_notifies() {
        assert_eq!(status_label("needs_input"), "вопрос");
        assert!(notify_status("needs_input"));
        let tasks = vec![(1, "needs_input".to_string(), 1)];
        let mut stored = HashMap::new();
        stored.insert(1, ("running".to_string(), 1));
        let plan = plan_transitions(&tasks, &stored, false);
        assert_eq!(plan.notices, vec![1]);
    }

    #[test]
    fn anchor_orders_waiting_tasks_first_and_cuts_at_25() {
        let tasks = vec![
            task(1, "run", "running"),
            task(2, "review", "review"),
            task(3, "question", "needs_input"),
            task(4, "queued", "queued"),
            task(5, "review2", "review"),
        ];
        let ordered = order_active_tasks(tasks);
        assert_eq!(
            ordered.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![3, 2, 5, 1, 4]
        );
        let many: Vec<_> = (0..30)
            .map(|i| task(i, "x", if i == 29 { "needs_input" } else { "queued" }))
            .collect();
        let ordered = order_active_tasks(many);
        assert_eq!(ordered.len(), 25);
        assert_eq!(ordered[0].id, 29);
    }

    #[test]
    fn anchor_shows_needs_input_as_question() {
        let data = AnchorData {
            workers_online: 1,
            workers_total: 1,
            agents_busy: 0,
            agents_total: 1,
            active: vec![task(7, "Wait", "needs_input")],
            recent: vec![],
            now: at(12, 34),
        };
        let html = render_anchor(&data);
        assert!(html.contains("<td>вопрос</td>"));
    }

    #[test]
    fn escaping_handles_html_specials() {
        assert_eq!(escape_html(r#"<b>&""#), "&lt;b&gt;&amp;&quot;");
    }

    #[test]
    fn anchor_renders_tables_and_cuts_titles() {
        let long = "x".repeat(50);
        let data = AnchorData {
            workers_online: 2,
            workers_total: 3,
            agents_busy: 4,
            agents_total: 8,
            active: vec![
                AnchorTask {
                    id: 12,
                    title: long.clone(),
                    status: "running".into(),
                    worker: Some("w1".into()),
                    steps: Some(7),
                    phase: Some("agent".into()),
                },
                AnchorTask {
                    id: 11,
                    title: r#"Fix <b>&""#.into(),
                    status: "pre_review".into(),
                    worker: Some("rev".into()),
                    steps: None,
                    phase: None,
                },
                task(10, "Wait", "queued"),
            ],
            recent: vec![task(9, "Done", "merged")],
            now: at(12, 34),
        };
        let html = render_anchor(&data);
        assert!(html.contains("<h3>Кластер</h3>"));
        assert!(html.contains("2/3"));
        assert!(html.contains("4/8"));
        assert!(
            html.contains("<th>#</th><th>Задача</th><th>Статус</th><th>Воркер</th><th>Ход</th>")
        );
        assert!(html.contains("&lt;b&gt;&amp;&quot;"));
        assert!(html.contains("в работе"));
        assert!(html.contains("пред-ревью"));
        assert!(html.contains("в очереди"));
        assert!(html.contains("шаг 7"));
        assert!(html.contains("agent"));
        assert!(html.contains("Недавно завершённые"));
        assert!(html.contains("смержено"));
        assert!(html.contains("<p>обновлено 12:34 UTC</p>"));
        assert!(html.contains(&format!("{}…", "x".repeat(40))));
        assert!(!html.contains(&long));
    }

    #[test]
    fn anchor_limits_rows_and_has_empty_state() {
        let active = (0..30)
            .map(|i| task(i, &format!("t{i}"), "queued"))
            .collect();
        let data = AnchorData {
            workers_online: 0,
            workers_total: 0,
            agents_busy: 0,
            agents_total: 0,
            active,
            recent: vec![],
            now: at(0, 0),
        };
        let html = render_anchor(&data);
        assert_eq!(html.matches("<tr><td>").count(), 25);

        let empty = AnchorData {
            active: vec![],
            ..data
        };
        let html = render_anchor(&empty);
        assert!(html.contains("<p>Активных задач нет</p>"));
        assert!(!html.contains("Ход"));
    }

    #[test]
    fn anchor_comparison_key_excludes_updated_line() {
        let base = AnchorData {
            workers_online: 1,
            workers_total: 1,
            agents_busy: 0,
            agents_total: 2,
            active: vec![],
            recent: vec![],
            now: at(12, 34),
        };
        let a = render_anchor(&base);
        let b = render_anchor(&AnchorData {
            now: at(12, 35),
            ..base
        });
        assert_ne!(a, b);
        assert_eq!(anchor_key(&a), anchor_key(&b));
        assert!(!anchor_key(&a).contains("обновлено"));
    }

    #[test]
    fn notice_renders_two_column_table_and_escapes() {
        let data = NoticeData {
            id: 42,
            title: r#"Fix <b>&""#.into(),
            status: "failed".into(),
            worker: Some("w1".into()),
            model: Some("m1".into()),
            key: Some("k1".into()),
            verify: Some(false),
            duration_sec: Some(65),
            tokens: Some(1234),
            cost_usd: Some(0.42),
            currency: "$".into(),
            pr_url: Some("https://github.com/a/b/pull/1?x=1&y=2".into()),
            pr_number: Some(1),
            reason: Some("boom <x>".into()),
        };
        let html = render_notice(&data);
        assert!(html.contains("<h3>#42 Fix &lt;b&gt;&amp;&quot;</h3>"));
        assert!(html.contains("<table compact>"));
        assert!(html.contains("<tr><td>Статус</td><td>ошибка</td></tr>"));
        assert!(html.contains("<tr><td>Воркер</td><td>w1</td></tr>"));
        assert!(html.contains("<tr><td>Модель</td><td>m1 @ k1</td></tr>"));
        assert!(html.contains("<tr><td>Проверка</td><td>✗</td></tr>"));
        assert!(html.contains("1 мин 5 с"));
        assert!(html.contains("1.2k"));
        assert!(html.contains("$0.42"));
        assert!(html.contains("href=\"https://github.com/a/b/pull/1?x=1&amp;y=2\""));
        assert!(html.contains("<tr><td>Причина</td><td>boom &lt;x&gt;</td></tr>"));

        let no_reason = NoticeData {
            reason: None,
            verify: None,
            ..data
        };
        let html = render_notice(&no_reason);
        assert!(html.contains("<tr><td>Проверка</td><td>—</td></tr>"));
        assert!(!html.contains("Причина"));
    }

    #[test]
    fn transitions_seed_and_notify_only_finish_states() {
        let tasks = vec![(1, "review".to_string(), 1), (2, "running".to_string(), 1)];
        let seed = plan_transitions(&tasks, &HashMap::new(), true);
        assert_eq!(seed.updates, tasks);
        assert!(seed.notices.is_empty());

        let mut stored = HashMap::new();
        stored.insert(1, ("running".to_string(), 1));
        let plan = plan_transitions(&[(1, "review".to_string(), 1)], &stored, false);
        assert_eq!(plan.updates, vec![(1, "review".to_string(), 1)]);
        assert_eq!(plan.notices, vec![1]);

        let mut stored = HashMap::new();
        stored.insert(1, ("review".to_string(), 1));
        let plan = plan_transitions(&[(1, "running".to_string(), 1)], &stored, false);
        assert_eq!(plan.updates, vec![(1, "running".to_string(), 1)]);
        assert!(plan.notices.is_empty());

        let mut stored = HashMap::new();
        stored.insert(1, ("running".to_string(), 1));
        let plan = plan_transitions(&[(1, "merged".to_string(), 1)], &stored, false);
        assert_eq!(plan.notices, vec![1]);

        let mut stored = HashMap::new();
        stored.insert(1, ("review".to_string(), 1));
        let plan = plan_transitions(&[(1, "review".to_string(), 1)], &stored, false);
        assert!(plan.updates.is_empty());
        assert!(plan.notices.is_empty());

        let mut stored = HashMap::new();
        stored.insert(1, ("review".to_string(), 1));
        let plan = plan_transitions(&[(1, "review".to_string(), 2)], &stored, false);
        assert_eq!(plan.updates, vec![(1, "review".to_string(), 2)]);
        assert_eq!(plan.notices, vec![1]);
    }

    fn reminder_task(
        id: i64,
        repo: &str,
        title: &str,
        status: &str,
        minutes_ago: i64,
        now: DateTime<Utc>,
    ) -> db::TaskRow {
        db::TaskRow {
            id,
            title: title.into(),
            repo: repo.into(),
            base_branch: "main".into(),
            branch: format!("agent/task-{id}"),
            spec: String::new(),
            acceptance: Json(vec![]),
            verify_cmd: None,
            model: None,
            effort: None,
            timeout_sec: 60,
            priority: 0,
            status: status.into(),
            failure_reason: None,
            worker: None,
            attempt: 1,
            iteration: 1,
            lease_until: None,
            head_sha: None,
            pr_number: None,
            pr_url: None,
            merge_sha: None,
            report: None,
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: Some(now - chrono::Duration::minutes(minutes_ago)),
            sandbox: None,
            key_id: None,
            key_name: None,
            pinned_worker: None,
            review_enabled: true,
            verify_retry: false,
            review_note: None,
            activity: None,
            memory_mb: None,
            memory_request_mb: None,
            cpus_request: None,
            memory_peak_mb: None,
            resolution: None,
            resolution_note: None,
            resolution_commit: None,
            batch_id: None,
        }
    }

    fn reminder_row(
        message_id: Option<i64>,
        render: &str,
        first_at: DateTime<Utc>,
        sent_at: DateTime<Utc>,
        repeats: i32,
    ) -> ReminderRow {
        ReminderRow {
            chat_id: 1,
            message_id,
            stale_message_id: None,
            render: render.into(),
            first_at,
            sent_at,
            repeats,
        }
    }

    #[test]
    fn plan_reminder_sends_edits_and_removes() {
        let now = at(12, 0);
        assert_eq!(plan_reminder(None, Some("a"), now), ReminderPlan::Send);
        assert_eq!(plan_reminder(None, None, now), ReminderPlan::Nothing);

        let row = reminder_row(
            Some(10),
            "a",
            now - chrono::Duration::hours(1),
            now - chrono::Duration::hours(1),
            0,
        );
        assert_eq!(
            plan_reminder(Some(&row), Some("a"), now),
            ReminderPlan::Nothing
        );
        assert_eq!(
            plan_reminder(Some(&row), Some("b"), now),
            ReminderPlan::Edit
        );
        assert_eq!(plan_reminder(Some(&row), None, now), ReminderPlan::Remove);

        let hidden = reminder_row(
            None,
            "a",
            now - chrono::Duration::hours(1),
            now - chrono::Duration::hours(1),
            0,
        );
        assert_eq!(
            plan_reminder(Some(&hidden), Some("b"), now),
            ReminderPlan::Nothing
        );
        assert_eq!(
            plan_reminder(Some(&hidden), None, now),
            ReminderPlan::Remove
        );
    }

    #[test]
    fn plan_reminder_repeats_at_two_and_eight_hours_then_daily() {
        let t0 = at(12, 0);
        let mut row = reminder_row(Some(10), "a", t0, t0, 0);
        assert_eq!(
            plan_reminder(Some(&row), Some("a"), t0 + chrono::Duration::minutes(119)),
            ReminderPlan::Nothing
        );
        assert_eq!(
            plan_reminder(Some(&row), Some("a"), t0 + chrono::Duration::hours(2)),
            ReminderPlan::Repeat
        );
        row.sent_at = t0 + chrono::Duration::hours(2);
        row.repeats = 1;
        assert_eq!(
            plan_reminder(
                Some(&row),
                Some("a"),
                t0 + chrono::Duration::hours(8) - chrono::Duration::minutes(1)
            ),
            ReminderPlan::Nothing
        );
        assert_eq!(
            plan_reminder(Some(&row), Some("a"), t0 + chrono::Duration::hours(8)),
            ReminderPlan::Repeat
        );
        row.sent_at = t0 + chrono::Duration::hours(8);
        row.repeats = 2;
        assert_eq!(
            plan_reminder(
                Some(&row),
                Some("a"),
                t0 + chrono::Duration::hours(32) - chrono::Duration::minutes(1)
            ),
            ReminderPlan::Nothing
        );
        assert_eq!(
            plan_reminder(Some(&row), Some("a"), t0 + chrono::Duration::hours(32)),
            ReminderPlan::Repeat
        );
        row.sent_at = t0 + chrono::Duration::hours(32);
        row.repeats = 3;
        assert_eq!(
            plan_reminder(Some(&row), Some("a"), t0 + chrono::Duration::hours(56)),
            ReminderPlan::Repeat
        );

        let hidden = reminder_row(None, "a", t0, t0, 0);
        assert_eq!(
            plan_reminder(
                Some(&hidden),
                Some("changed"),
                t0 + chrono::Duration::hours(1)
            ),
            ReminderPlan::Nothing
        );
        assert_eq!(
            plan_reminder(Some(&hidden), Some("a"), t0 + chrono::Duration::hours(2)),
            ReminderPlan::Repeat
        );
    }

    #[test]
    fn reminder_text_groups_limits_rounds_and_escapes() {
        let now = at(12, 0);
        let one = vec![
            reminder_task(
                29,
                "a/b",
                "feat(admin): add editorial controls",
                "review",
                600,
                now,
            ),
            reminder_task(27, "a/b", "feat(cover): <fix> & more", "failed", 660, now),
            reminder_task(31, "a/b", "question", "needs_input", 47, now),
        ];
        let text = render_reminder(&one, now);
        assert_eq!(
            text,
            "<h4>⏰ Ждут решения: 3</h4>\n<p>#29 на ревью, 10 ч — feat(admin): add editorial controls</p>\n\
             <p>#27 ошибка, 11 ч — feat(cover): &lt;fix&gt; &amp; more</p>\n\
             <p>#31 вопрос, 40 мин — question</p>"
        );

        let two = vec![
            reminder_task(1, "a/b", "first", "review", 60, now),
            reminder_task(2, "c/d", "second", "review", 30, now),
        ];
        let text = render_reminder(&two, now);
        assert_eq!(
            text,
            "<h4>⏰ Ждут решения: 2</h4>\n<p><b>a/b</b></p>\n<p>#1 на ревью, 1 ч — first</p>\n\
             <p><b>c/d</b></p>\n<p>#2 на ревью, 30 мин — second</p>"
        );

        let many: Vec<_> = (0..12)
            .map(|i| reminder_task(i + 1, "a/b", &format!("task {i}"), "review", 60, now))
            .collect();
        let text = render_reminder(&many, now);
        assert!(text.starts_with("<h4>⏰ Ждут решения: 12</h4>\n"));
        assert_eq!(text.matches("\n<p>#").count(), 10);
        assert!(text.ends_with("\n<p>и ещё 2</p>"));

        let long = "x".repeat(70);
        let text = render_reminder(&[reminder_task(1, "a/b", &long, "review", 60, now)], now);
        assert!(text.contains(&format!("{}…", "x".repeat(60))));
        assert!(!text.contains(&long));
    }

    #[test]
    fn reminder_buttons_respect_urls_and_limit() {
        let now = at(12, 0);
        let mut first = reminder_task(29, "a/b", "one", "review", 60, now);
        first.pr_url = Some("https://github.com/a/b/pull/119".into());
        first.pr_number = Some(119);
        let second = reminder_task(30, "a/b", "two", "review", 60, now);
        let tasks = vec![first, second];

        let kb = reminder_keyboard(&tasks, Some("https://admin.example"));
        let rows = kb["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0][0]["text"], "#29 в админке");
        assert_eq!(rows[0][0]["url"], "https://admin.example/#/tasks?task=29");
        assert_eq!(rows[0][1]["text"], "PR #119");
        assert_eq!(rows[0][1]["url"], "https://github.com/a/b/pull/119");
        assert_eq!(rows[1].as_array().unwrap().len(), 1);
        assert_eq!(rows[1][0]["text"], "#30 в админке");
        assert_eq!(rows[2][0]["text"], "Скрыть до следующего напоминания");
        assert_eq!(rows[2][0]["callback_data"], "snooze");

        let kb = reminder_keyboard(&tasks, Some("https://admin.example/"));
        assert_eq!(
            kb["inline_keyboard"][0][0]["url"],
            "https://admin.example/#/tasks?task=29"
        );

        let kb = reminder_keyboard(&tasks, None);
        let rows = kb["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].as_array().unwrap().len(), 1);
        assert_eq!(rows[0][0]["text"], "PR #119");
        assert_eq!(rows[1][0]["callback_data"], "snooze");

        let mut bad = reminder_task(31, "a/b", "bad", "review", 60, now);
        bad.pr_url = Some("ftp://example.com/pr/1".into());
        bad.pr_number = Some(1);
        let kb = reminder_keyboard(&[bad], Some("ftp://admin.example"));
        let rows = kb["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0]["callback_data"], "snooze");

        let many: Vec<_> = (0..6)
            .map(|i| reminder_task(i + 1, "a/b", "task", "review", 60, now))
            .collect();
        let kb = reminder_keyboard(&many, Some("https://admin.example"));
        let rows = kb["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[4][0]["text"], "#5 в админке");
    }

    #[test]
    fn renderers_budget_oversized_dynamic_values() {
        let anchor = AnchorData {
            workers_online: 1,
            workers_total: 1,
            agents_busy: 1,
            agents_total: 1,
            active: (0..25)
                .map(|i| AnchorTask {
                    id: i,
                    title: "\"".repeat(500),
                    status: "running".into(),
                    worker: Some("&".repeat(500)),
                    steps: Some(1),
                    phase: Some("<".repeat(500)),
                })
                .collect(),
            recent: (0..5)
                .map(|i| AnchorTask {
                    id: i,
                    title: "\"".repeat(500),
                    status: "merged".into(),
                    worker: None,
                    steps: None,
                    phase: None,
                })
                .collect(),
            now: at(12, 34),
        };
        let html = render_anchor(&anchor);
        assert!(html.len() <= 32768, "anchor is {} chars", html.len());
        assert!(html.ends_with("</p>"));
        assert!(html.contains("&quot;&quot;"));

        let notice = NoticeData {
            id: 1,
            title: "\"".repeat(10_000),
            status: "failed".into(),
            worker: Some("&".repeat(10_000)),
            model: Some("<".repeat(10_000)),
            key: Some(">".repeat(10_000)),
            verify: Some(false),
            duration_sec: Some(1),
            tokens: Some(1),
            cost_usd: Some(0.01),
            currency: "$".into(),
            pr_url: Some("\"".repeat(10_000)),
            pr_number: Some(1),
            reason: Some("&".repeat(100_000)),
        };
        let html = render_notice(&notice);
        assert!(html.len() <= 32768, "notice is {} chars", html.len());
        assert!(html.ends_with("</table>"));
        assert!(html.contains("&amp;&amp;"));
    }

    #[tokio::test]
    async fn formatted_error_never_contains_token() {
        let token = "123456:SECRET-token";
        let url = format!("ftp://example.invalid/bot{token}/getUpdates");
        let err = reqwest::Client::new().get(url).send().await.unwrap_err();
        assert!(err.url().is_some_and(|u| u.as_str().contains(token)));
        let msg = format_transport_error(err);
        assert!(!msg.contains(token));
        assert!(!msg.contains("SECRET"));
    }

    #[test]
    fn api_error_description_with_token_is_redacted() {
        let token = "123456:SECRET-token";
        let value = json!({
            "ok": false,
            "error_code": 400,
            "description": format!("Bad Request: echo /bot{token}/editMessageText"),
        });
        let err = parse_api_response("editMessageText", value).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("editMessageText"));
        assert!(msg.contains("400"));
        assert!(!msg.contains(token));
        assert!(!msg.contains("SECRET"));
    }

    struct TestTgState {
        next_message_id: i64,
        delete_errors: HashMap<i64, i64>,
    }

    async fn spawn_telegram_server(
        state: Arc<StdMutex<TestTgState>>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    let header_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut content_len = 0usize;
                    for line in head.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    while buf.len() < header_end + content_len {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Value = serde_json::from_slice(
                        &buf[header_end..(header_end + content_len).min(buf.len())],
                    )
                    .unwrap_or(Value::Null);
                    let first = head.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let method = path.rsplit('/').next().unwrap_or("");
                    let (status, response) = {
                        let mut st = state.lock().unwrap();
                        match method {
                            "sendRichMessage" => {
                                let id = st.next_message_id;
                                st.next_message_id += 1;
                                ("200 OK", json!({"ok": true, "result": {"message_id": id}}))
                            }
                            "deleteMessage" => {
                                let mid =
                                    body.get("message_id").and_then(Value::as_i64).unwrap_or(0);
                                match st.delete_errors.get(&mid).copied() {
                                    Some(400) => (
                                        "400 Bad Request",
                                        json!({"ok": false, "error_code": 400,
                                            "description": "Bad Request: message to delete not found"}),
                                    ),
                                    Some(429) => (
                                        "429 Too Many Requests",
                                        json!({"ok": false, "error_code": 429,
                                            "description": "Too Many Requests",
                                            "parameters": {"retry_after": 1}}),
                                    ),
                                    _ => ("200 OK", json!({"ok": true, "result": true})),
                                }
                            }
                            _ => ("200 OK", json!({"ok": true, "result": true})),
                        }
                    };
                    let body = response.to_string();
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    fn test_bot(db: &crate::db::Db, base: String, allowed: Vec<i64>) -> Bot {
        Bot {
            db: db.clone(),
            api: TelegramApi::new(base, "token".into(), reqwest::Client::new()),
            allowed,
            currency: "$".into(),
            offline_sec: 300,
            locks: StdMutex::new(HashMap::new()),
            rate_until: StdMutex::new(HashMap::new()),
            last_edit_attempt: StdMutex::new(HashMap::new()),
            reminder_edit_attempt: StdMutex::new(HashMap::new()),
            public_url: None,
        }
    }

    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn notices_expire_replace_and_handle_delete_errors(
        db: crate::db::Db,
    ) -> sqlx::Result<()> {
        let state = Arc::new(StdMutex::new(TestTgState {
            next_message_id: 1000,
            delete_errors: HashMap::from([(3, 400), (4, 429)]),
        }));
        let (base, handle) = spawn_telegram_server(Arc::clone(&state)).await;
        let bot = test_bot(&db, base, vec![101, 102, 103, 104, 105]);
        crate::ui::save_notice_ttl(&db, 60).await.unwrap();

        sqlx::query(
            "INSERT INTO tg_sent_notices (chat_id, message_id, task_id, sent_at) \
             VALUES (101, 1, 10, now() - interval '2 hours')",
        )
        .execute(&db)
        .await?;
        bot.delete_expired_notices().await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tg_sent_notices WHERE chat_id = 101")
                .fetch_one(&db)
                .await?;
        assert_eq!(count, 0);

        sqlx::query(
            "INSERT INTO tg_sent_notices (chat_id, message_id, task_id) VALUES (102, 2, 10)",
        )
        .execute(&db)
        .await?;
        bot.delete_expired_notices().await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tg_sent_notices WHERE chat_id = 102")
                .fetch_one(&db)
                .await?;
        assert_eq!(count, 1);

        for html in ["<p>first</p>", "<p>second</p>"] {
            sqlx::query(
                "INSERT INTO tg_pending_notices (task_id, iteration, status, chat_id, html) \
                 VALUES (20, 1, 'review', 103, $1)",
            )
            .bind(html)
            .execute(&db)
            .await?;
            bot.deliver_pending_notices().await?;
        }
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT message_id FROM tg_sent_notices WHERE chat_id = 103 AND task_id = 20",
        )
        .fetch_all(&db)
        .await?;
        assert_eq!(rows, vec![1001]);
        let pending: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tg_pending_notices WHERE chat_id = 103")
                .fetch_one(&db)
                .await?;
        assert_eq!(pending, 0);

        sqlx::query(
            "INSERT INTO tg_sent_notices (chat_id, message_id, task_id) VALUES (104, 3, 10)",
        )
        .execute(&db)
        .await?;
        assert!(bot.remove_notice(104, 3).await?);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tg_sent_notices WHERE chat_id = 104")
                .fetch_one(&db)
                .await?;
        assert_eq!(count, 0);

        sqlx::query(
            "INSERT INTO tg_sent_notices (chat_id, message_id, task_id, sent_at) \
             VALUES (105, 4, 10, now() - interval '2 hours')",
        )
        .execute(&db)
        .await?;
        bot.delete_expired_notices().await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tg_sent_notices WHERE chat_id = 105")
                .fetch_one(&db)
                .await?;
        assert_eq!(count, 1);

        handle.abort();
        Ok(())
    }

    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn reminder_sends_once_and_removes_when_resolved(db: crate::db::Db) -> sqlx::Result<()> {
        let state = Arc::new(StdMutex::new(TestTgState {
            next_message_id: 2000,
            delete_errors: HashMap::new(),
        }));
        let (base, handle) = spawn_telegram_server(Arc::clone(&state)).await;
        let bot = test_bot(&db, base, vec![201]);
        crate::ui::save_reminder_min(&db, 30).await.unwrap();
        sqlx::query("INSERT INTO tg_chats (chat_id) VALUES (201)")
            .execute(&db)
            .await?;
        let task_id: i64 = sqlx::query_scalar(
            "INSERT INTO tasks (title, repo, base_branch, branch, spec, timeout_sec, status, \
                 finished_at, updated_at) \
             VALUES ('waiting task', 'a/b', 'main', 'feature', 'spec', 120, 'review', \
                 now() - interval '40 minutes', now() - interval '40 minutes') RETURNING id",
        )
        .fetch_one(&db)
        .await?;

        bot.update_reminders().await?;
        let row: Option<(Option<i64>, String, i32)> = sqlx::query_as(
            "SELECT message_id, render, repeats FROM tg_reminders WHERE chat_id = 201",
        )
        .fetch_optional(&db)
        .await?;
        let (message_id, render, repeats) = row.expect("reminder row");
        assert!(message_id.is_some());
        assert_eq!(repeats, 0);
        assert!(render.contains("⏰ Ждут решения: 1"));
        assert!(render.contains(&format!("#{task_id} на ревью, 40 мин")));

        let sent_before = state.lock().unwrap().next_message_id;
        bot.update_reminders().await?;
        assert_eq!(state.lock().unwrap().next_message_id, sent_before);

        sqlx::query("UPDATE tasks SET status = 'merged', finished_at = now() WHERE id = $1")
            .bind(task_id)
            .execute(&db)
            .await?;
        bot.update_reminders().await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tg_reminders WHERE chat_id = 201")
                .fetch_one(&db)
                .await?;
        assert_eq!(count, 0);

        handle.abort();
        Ok(())
    }

    #[sqlx::test]
    #[ignore = "requires a PostgreSQL test server"]
    async fn reminder_repeat_retries_failed_delete_of_old_message(
        db: crate::db::Db,
    ) -> sqlx::Result<()> {
        let state = Arc::new(StdMutex::new(TestTgState {
            next_message_id: 3000,
            delete_errors: HashMap::from([(7, 429)]),
        }));
        let (base, handle) = spawn_telegram_server(Arc::clone(&state)).await;
        let bot = test_bot(&db, base, vec![301]);
        crate::ui::save_reminder_min(&db, 30).await.unwrap();
        sqlx::query("INSERT INTO tg_chats (chat_id) VALUES (301)")
            .execute(&db)
            .await?;
        sqlx::query(
            "INSERT INTO tasks (title, repo, base_branch, branch, spec, timeout_sec, status, \
                 finished_at, updated_at) \
             VALUES ('waiting task', 'a/b', 'main', 'feature', 'spec', 120, 'review', \
                 now() - interval '40 minutes', now() - interval '40 minutes')",
        )
        .execute(&db)
        .await?;

        sqlx::query(
            "INSERT INTO tg_reminders (chat_id, message_id, render, first_at, sent_at, repeats) \
             VALUES (301, 7, 'old', now() - interval '3 hours', now() - interval '3 hours', 0)",
        )
        .execute(&db)
        .await?;
        bot.update_reminders().await?;
        let (message_id, stale, repeats): (Option<i64>, Option<i64>, i32) = sqlx::query_as(
            "SELECT message_id, stale_message_id, repeats FROM tg_reminders WHERE chat_id = 301",
        )
        .fetch_one(&db)
        .await?;
        assert_eq!(message_id, Some(3000));
        assert_eq!(stale, Some(7));
        assert_eq!(repeats, 0);
        assert_eq!(state.lock().unwrap().next_message_id, 3001);

        state.lock().unwrap().delete_errors.clear();
        // Telegram asked to wait after the 429.
        bot.rate_until.lock().unwrap().clear();
        bot.update_reminders().await?;
        let (message_id, stale, repeats): (Option<i64>, Option<i64>, i32) = sqlx::query_as(
            "SELECT message_id, stale_message_id, repeats FROM tg_reminders WHERE chat_id = 301",
        )
        .fetch_one(&db)
        .await?;
        assert_eq!(message_id, Some(3000));
        assert_eq!(stale, None);
        assert_eq!(repeats, 1);
        assert_eq!(state.lock().unwrap().next_message_id, 3001);

        handle.abort();
        Ok(())
    }

    #[tokio::test]
    async fn api_url_uses_overridable_base() {
        let api = TelegramApi::new(
            "http://127.0.0.1:9999/",
            "token".into(),
            reqwest::Client::new(),
        );
        assert_eq!(
            api.url("getUpdates"),
            "http://127.0.0.1:9999/bottoken/getUpdates"
        );
    }
}
