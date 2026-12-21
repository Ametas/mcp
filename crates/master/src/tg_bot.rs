//! Telegram bot: one live anchor message per chat and finish notices.

use std::{
    collections::HashMap,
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
    service::{AppState, fmt_cost, fmt_tokens},
};

pub const API_BASE: &str = "https://api.telegram.org";
const POLL_TIMEOUT_SEC: u64 = 30;
const API_TIMEOUT_SEC: u64 = 15;
const TICK_SEC: u64 = 10;
const HIDE_OLD_TEXT: &str = "Сообщение старше 48 часов, удалите его вручную";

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
    });
    tracing::info!("telegram bot: polling started");
    tokio::spawn(updates_loop(bot.clone(), shutdown.clone()));
    tokio::spawn(tick_loop(bot, shutdown));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ApiError {
    error_code: i64,
    description: String,
    retry_after: Option<i64>,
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
                write!(f, "telegram API error {}: {}", e.error_code, e.description)
            }
            CallError::Transport(s) | CallError::Protocol(s) => f.write_str(s),
            CallError::RateLimited => f.write_str("rate limited"),
        }
    }
}

fn format_transport_error(err: reqwest::Error) -> String {
    err.without_url().to_string()
}

fn is_rate_error(err: &CallError) -> bool {
    matches!(err, CallError::Api(e) if e.error_code == 429)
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
        let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if ok {
            Ok(value.get("result").cloned().unwrap_or(Value::Null))
        } else {
            let error_code = value.get("error_code").and_then(Value::as_i64).unwrap_or(0);
            let description = value
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let retry_after = value
                .pointer("/parameters/retry_after")
                .and_then(Value::as_i64);
            Err(CallError::Api(ApiError {
                error_code,
                description,
                retry_after,
            }))
        }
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
    ) -> Result<Value, CallError> {
        let body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "rich_message": {"html": html},
        });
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
    worker: Option<String>,
    model: Option<String>,
    key_name: Option<String>,
    report: Option<Json<Report>>,
    pr_url: Option<String>,
    pr_number: Option<i32>,
    failure_reason: Option<String>,
    review_note: Option<String>,
}

struct Bot {
    db: Db,
    api: TelegramApi,
    allowed: Vec<i64>,
    currency: String,
    offline_sec: i64,
    locks: StdMutex<HashMap<i64, Arc<AsyncMutex<()>>>>,
    rate_until: StdMutex<HashMap<i64, Instant>>,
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
        let value = res?;
        value
            .get("message_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| CallError::Protocol("sendRichMessage: no message_id".into()))
    }

    async fn edit_text(&self, chat_id: i64, message_id: i64, html: &str) -> Result<(), CallError> {
        self.check_rate(chat_id)?;
        let res = self.api.edit_message_text(chat_id, message_id, html).await;
        self.note_rate_limit(Some(chat_id), &res);
        res.map(|_| ())
    }

    async fn delete_msg(&self, chat_id: i64, message_id: i64) -> Result<(), CallError> {
        self.check_rate(chat_id)?;
        let res = self.api.delete_message(chat_id, message_id).await;
        self.note_rate_limit(Some(chat_id), &res);
        res.map(|_| ())
    }

    async fn answer_cb(&self, id: &str, text: Option<&str>, chat_id: Option<i64>) {
        let res = self.api.answer_callback_query(id, text).await;
        self.note_rate_limit(chat_id, &res);
        if let Err(e) = res
            && !matches!(e, CallError::RateLimited)
            && !is_rate_error(&e)
        {
            tracing::warn!("telegram bot: answerCallbackQuery: {e}");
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
        if let Err(e) = self.delete_msg(chat_id, message_id).await
            && !matches!(e, CallError::RateLimited)
        {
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
            && let Err(e) = self.delete_msg(chat_id, old_id).await
            && !matches!(e, CallError::RateLimited)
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
        match self.send_rich(chat_id, &html, true, None).await {
            Ok(new_id) => {
                if let Err(e) = set_anchor(&self.db, chat_id, new_id, &html).await {
                    tracing::warn!("telegram bot: saving anchor for chat {chat_id}: {e}");
                }
            }
            Err(e) => {
                if !matches!(e, CallError::RateLimited) && !is_rate_error(&e) {
                    tracing::warn!("telegram bot: sending anchor in chat {chat_id}: {e}");
                }
                if let Err(e) = clear_anchor(&self.db, chat_id).await {
                    tracing::warn!("telegram bot: clearing anchor for chat {chat_id}: {e}");
                }
            }
        }
    }

    async fn delete_incoming(&self, chat_id: i64, message_id: i64) {
        let lock = self.chat_lock(chat_id);
        let _guard = lock.lock().await;
        if let Err(e) = self.delete_msg(chat_id, message_id).await
            && !matches!(e, CallError::RateLimited)
        {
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
        if cb.data.as_deref() != Some("hide") {
            self.answer_cb(&cb.id, None, Some(chat_id)).await;
            return;
        }
        let lock = self.chat_lock(chat_id);
        let _guard = lock.lock().await;
        match self.delete_msg(chat_id, message_id).await {
            Ok(()) => self.answer_cb(&cb.id, None, Some(chat_id)).await,
            Err(CallError::RateLimited) => self.answer_cb(&cb.id, None, Some(chat_id)).await,
            Err(e) => {
                tracing::warn!("telegram bot: deleting notice in chat {chat_id}: {e}");
                self.answer_cb(&cb.id, Some(HIDE_OLD_TEXT), Some(chat_id))
                    .await;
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
        for status in ["queued", "running", "pre_review", "review"] {
            active.extend(db::list_tasks(&self.db, Some(status), 25).await?);
        }
        active.sort_by_key(|t| std::cmp::Reverse(t.id));
        active.truncate(25);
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

        let mut recent = Vec::new();
        for status in ["merged", "failed", "cancelled"] {
            recent.extend(db::list_tasks(&self.db, Some(status), 5).await?);
        }
        recent.sort_by_key(|t| std::cmp::Reverse((t.updated_at, t.id)));
        recent.truncate(5);
        let recent = recent
            .into_iter()
            .map(|t| AnchorTask {
                id: t.id,
                title: t.title,
                status: t.status,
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
        let new_key = anchor_key(&html);
        for chat in chats {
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
            match self.edit_text(chat_id, message_id, &html).await {
                Ok(()) => save_render(&self.db, chat_id, &html).await?,
                Err(CallError::RateLimited) => {}
                Err(CallError::Api(e)) => {
                    let desc = e.description.to_ascii_lowercase();
                    if desc.contains("message is not modified") {
                        save_render(&self.db, chat_id, &html).await?;
                    } else if desc.contains("message to edit not found")
                        || desc.contains("message can't be edited")
                    {
                        clear_anchor(&self.db, chat_id).await?;
                    } else if e.error_code == 400 {
                        if let Err(de) = self.delete_msg(chat_id, message_id).await
                            && !matches!(de, CallError::RateLimited)
                        {
                            tracing::warn!(
                                "telegram bot: deleting old anchor in chat {chat_id}: {de}"
                            );
                        }
                        match self.send_rich(chat_id, &html, true, None).await {
                            Ok(new_id) => {
                                set_anchor(&self.db, chat_id, new_id, &html).await?;
                            }
                            Err(CallError::RateLimited) => {
                                clear_anchor(&self.db, chat_id).await?;
                            }
                            Err(se) => {
                                tracing::warn!(
                                    "telegram bot: sending anchor in chat {chat_id}: {se}"
                                );
                                clear_anchor(&self.db, chat_id).await?;
                            }
                        }
                    } else {
                        tracing::warn!(
                            "telegram bot: editing anchor in chat {chat_id}: telegram API error {}: {}",
                            e.error_code,
                            e.description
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

    async fn process_transitions(&self) -> sqlx::Result<()> {
        let has_statuses: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tg_task_status)")
            .fetch_one(&self.db)
            .await?;
        if !has_statuses {
            sqlx::query(
                "INSERT INTO tg_task_status (task_id, status) SELECT id, status FROM tasks \
                 ON CONFLICT (task_id) DO UPDATE SET status = EXCLUDED.status",
            )
            .execute(&self.db)
            .await?;
            return Ok(());
        }
        let tasks: Vec<TransitionTask> = sqlx::query_as(
            "SELECT t.id, t.title, t.status, t.worker, t.model, \
                (SELECT k.name FROM provider_keys k WHERE k.id = t.key_id) AS key_name, \
                t.report, t.pr_url, t.pr_number, t.failure_reason, t.review_note \
             FROM tasks t WHERE t.updated_at > now() - interval '24 hours' ORDER BY t.id",
        )
        .fetch_all(&self.db)
        .await?;
        if tasks.is_empty() {
            return Ok(());
        }
        let stored_rows: Vec<(i64, String)> =
            sqlx::query_as("SELECT task_id, status FROM tg_task_status")
                .fetch_all(&self.db)
                .await?;
        let stored: HashMap<i64, String> = stored_rows.into_iter().collect();
        let current: Vec<(i64, String)> = tasks.iter().map(|t| (t.id, t.status.clone())).collect();
        let plan = plan_transitions(&current, &stored, false);
        let by_id: HashMap<i64, &TransitionTask> = tasks.iter().map(|t| (t.id, t)).collect();
        for (id, status) in plan.updates {
            if notify_status(&status)
                && let Some(task) = by_id.get(&id)
            {
                self.send_notice(task).await;
            }
            sqlx::query(
                "INSERT INTO tg_task_status (task_id, status) VALUES ($1,$2) \
                 ON CONFLICT (task_id) DO UPDATE SET status = EXCLUDED.status",
            )
            .bind(id)
            .bind(&status)
            .execute(&self.db)
            .await?;
        }
        Ok(())
    }

    async fn send_notice(&self, task: &TransitionTask) {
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
            currency: self.currency.clone(),
            pr_url: task.pr_url.clone(),
            pr_number: task.pr_number,
            reason,
        };
        let html = render_notice(&data);
        let markup = hide_keyboard();
        let chats: Vec<i64> =
            match sqlx::query_scalar("SELECT chat_id FROM tg_chats ORDER BY chat_id")
                .fetch_all(&self.db)
                .await
            {
                Ok(chats) => chats,
                Err(e) => {
                    tracing::warn!("telegram bot: listing chats for notice: {e}");
                    return;
                }
            };
        for chat_id in chats {
            let lock = self.chat_lock(chat_id);
            let _guard = lock.lock().await;
            if let Err(e) = self
                .send_rich(chat_id, &html, false, Some(markup.clone()))
                .await
                && !matches!(e, CallError::RateLimited)
                && !is_rate_error(&e)
            {
                tracing::warn!("telegram bot: sending notice to chat {chat_id}: {e}");
            }
        }
    }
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
                        "telegram bot: getUpdates returned 409 (a webhook must not be set for this bot): {}",
                        e.description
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
        "cancelled" => "отменено",
        other => other,
    }
}

pub fn notify_status(status: &str) -> bool {
    matches!(status, "review" | "merged" | "failed" | "cancelled")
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

fn fmt_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} с")
    } else if secs < 3600 {
        format!("{} мин {} с", secs / 60, secs % 60)
    } else {
        format!("{} ч {} мин", secs / 3600, (secs % 3600) / 60)
    }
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
        for t in data.active.iter().take(25) {
            let progress = if t.status == "running" {
                match (t.steps, t.phase.as_deref().filter(|p| !p.is_empty())) {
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
                escape_html(status_label(&t.status)),
                escape_html(t.worker.as_deref().unwrap_or("—")),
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
            escape_html(status_label(&t.status)),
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
        escape_html(&data.title)
    ));
    s.push_str("<table compact>");
    let row = |s: &mut String, label: &str, value: &str| {
        s.push_str(&format!("<tr><td>{label}</td><td>{value}</td></tr>"));
    };
    row(&mut s, "Статус", &escape_html(status_label(&data.status)));
    row(
        &mut s,
        "Воркер",
        &escape_html(
            data.worker
                .as_deref()
                .filter(|w| !w.is_empty())
                .unwrap_or("—"),
        ),
    );
    let model = match (
        data.model.as_deref().filter(|m| !m.is_empty()),
        data.key.as_deref().filter(|k| !k.is_empty()),
    ) {
        (Some(model), Some(key)) => format!("{model} @ {key}"),
        (Some(model), None) => model.to_string(),
        (None, Some(key)) => format!("@ {key}"),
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
        (Some(url), Some(number)) => format!("<a href=\"{}\">#{}</a>", escape_html(url), number),
        (Some(url), None) => format!("<a href=\"{}\">{}</a>", escape_html(url), escape_html(url)),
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
        row(&mut s, "Причина", &escape_html(reason));
    }
    s.push_str("</table>");
    s
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TransitionPlan {
    pub updates: Vec<(i64, String)>,
    pub notices: Vec<i64>,
}

pub fn plan_transitions(
    tasks: &[(i64, String)],
    stored: &HashMap<i64, String>,
    seed: bool,
) -> TransitionPlan {
    let mut plan = TransitionPlan::default();
    for (id, status) in tasks {
        if seed {
            plan.updates.push((*id, status.clone()));
        } else if stored.get(id).map(String::as_str) != Some(status.as_str()) {
            plan.updates.push((*id, status.clone()));
            if notify_status(status) {
                plan.notices.push(*id);
            }
        }
    }
    plan
}

fn hide_keyboard() -> Value {
    json!({"inline_keyboard": [[{"text": "Скрыть", "callback_data": "hide"}]]})
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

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
        let tasks = vec![(1, "review".to_string()), (2, "running".to_string())];
        let seed = plan_transitions(&tasks, &HashMap::new(), true);
        assert_eq!(seed.updates, tasks);
        assert!(seed.notices.is_empty());

        let mut stored = HashMap::new();
        stored.insert(1, "running".to_string());
        let plan = plan_transitions(&[(1, "review".to_string())], &stored, false);
        assert_eq!(plan.updates, vec![(1, "review".to_string())]);
        assert_eq!(plan.notices, vec![1]);

        let mut stored = HashMap::new();
        stored.insert(1, "review".to_string());
        let plan = plan_transitions(&[(1, "running".to_string())], &stored, false);
        assert_eq!(plan.updates, vec![(1, "running".to_string())]);
        assert!(plan.notices.is_empty());

        let mut stored = HashMap::new();
        stored.insert(1, "running".to_string());
        let plan = plan_transitions(&[(1, "merged".to_string())], &stored, false);
        assert_eq!(plan.notices, vec![1]);

        let mut stored = HashMap::new();
        stored.insert(1, "review".to_string());
        let plan = plan_transitions(&[(1, "review".to_string())], &stored, false);
        assert!(plan.updates.is_empty());
        assert!(plan.notices.is_empty());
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
