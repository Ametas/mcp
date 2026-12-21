//! Model API keys and sandboxes: what agents run with.
//!
//! A *key* is an account at an OpenAI-compatible provider: base URL, secret,
//! the models it may call, how many agents may use it at once and its price.
//! A *sandbox* is an environment for a stack: the agent's Docker image and the
//! models allowed in it. A task runs in one sandbox with one model; it gets a
//! slot on a key serving that model when it starts (see `db::claim`).

use std::collections::HashMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, types::Json};

use crate::db::Db;

#[derive(Debug, Clone, FromRow)]
pub struct KeyRow {
    pub id: i32,
    pub name: String,
    pub base_url: String,
    pub api_format: String,
    pub api_key: String,
    pub models: Vec<String>,
    pub max_concurrent: i32,
    pub price_input: f64,
    pub price_output: f64,
    pub model_prices: Json<HashMap<String, ModelPrice>>,
    pub context_limit: Option<i32>,
    pub output_limit: Option<i32>,
    pub enabled: bool,
}

/// Price per 1M tokens for one model, in the cluster's currency.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
}

/// A key as shown in the admin: the secret is masked.
#[derive(Debug, Clone, Serialize)]
pub struct KeyView {
    pub id: i32,
    pub name: String,
    pub base_url: String,
    pub api_format: String,
    pub api_key_masked: String,
    pub models: Vec<String>,
    pub max_concurrent: i32,
    pub busy: i64,
    pub price_input: f64,
    pub price_output: f64,
    pub model_prices: HashMap<String, ModelPrice>,
    pub context_limit: Option<i32>,
    pub output_limit: Option<i32>,
    pub enabled: bool,
    /// All tokens spent through this key.
    pub tokens_used: i64,
    pub cost_used: f64,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Sandbox {
    pub name: String,
    /// Ready-made image; empty: built by the workers from `setup_script`.
    pub image: String,
    pub description: String,
    pub models: Vec<String>,
    pub default_model: String,
    pub enabled: bool,
    pub setup_script: String,
    pub instructions: String,
    pub review_checklist: String,
    /// Memory and CPU cap of an agent container in this sandbox.
    pub memory_mb: i32,
    pub cpus: f64,
    /// Incremented by a rebuild request; workers rebuild when it changes.
    pub rebuild_seq: i32,
}

impl Sandbox {
    pub fn resources(&self) -> cluster_protocol::Resources {
        cluster_protocol::Resources {
            memory_mb: Some(self.memory_mb as u64),
            cpus: Some(self.cpus),
        }
    }

    pub fn spec(&self) -> cluster_protocol::SandboxSpec {
        cluster_protocol::SandboxSpec {
            name: self.name.clone(),
            image: (!self.image.is_empty()).then(|| self.image.clone()),
            setup_script: self.setup_script.clone(),
            rebuild: self.rebuild_seq.max(0) as u32,
        }
    }
}

const SANDBOX_COLS: &str = "name, image, description, models, default_model, enabled, setup_script, \
    instructions, memory_mb, cpus, review_checklist, rebuild_seq";

/// A worker's report about one sandbox image.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct BuildRow {
    pub worker: String,
    pub sandbox: String,
    pub hash: String,
    pub state: String,
    pub error: Option<String>,
    pub tools: Option<String>,
    /// Unix seconds when the build started, while it is building.
    pub started_at_unix: Option<i64>,
    /// How long the build took, once it is ready or failed.
    pub duration_sec: Option<i64>,
    /// Last line of the build output while it is building.
    pub last_line: Option<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Input for creating or updating a key. On update an empty `api_key` keeps the old one.
#[derive(Debug, Deserialize)]
pub struct KeyInput {
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_api_format")]
    pub api_format: String,
    #[serde(default)]
    pub api_key: String,
    pub models: Vec<String>,
    pub max_concurrent: i32,
    #[serde(default)]
    pub price_input: f64,
    #[serde(default)]
    pub price_output: f64,
    #[serde(default)]
    pub model_prices: HashMap<String, ModelPrice>,
    pub context_limit: Option<i32>,
    pub output_limit: Option<i32>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct SandboxInput {
    pub name: String,
    /// Empty: build from `setup_script`.
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub setup_script: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub review_checklist: String,
    #[serde(default = "default_sandbox_memory")]
    pub memory_mb: i32,
    #[serde(default = "default_sandbox_cpus")]
    pub cpus: f64,
    pub models: Vec<String>,
    pub default_model: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}
fn default_api_format() -> String {
    "openai-chat".into()
}
fn default_sandbox_memory() -> i32 {
    2048
}
fn default_sandbox_cpus() -> f64 {
    2.0
}

pub fn mask(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 12 {
        return "••••".into();
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn clean_models(models: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for m in models {
        let m = m.trim();
        if m.is_empty() {
            continue;
        }
        if m.len() > 120 || m.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("неверное имя модели: {m}");
        }
        if !out.iter().any(|o| o == m) {
            out.push(m.to_string());
        }
    }
    if out.is_empty() {
        bail!("нужна хотя бы одна модель");
    }
    Ok(out)
}

impl KeyInput {
    fn validate(mut self, creating: bool) -> Result<Self> {
        self.name = self.name.trim().to_string();
        self.base_url = self.base_url.trim().trim_end_matches('/').to_string();
        self.api_key = self.api_key.trim().to_string();
        if !valid_name(&self.name) {
            bail!("имя ключа: латиница, цифры, - _ . (до 40 символов)");
        }
        if !(self.base_url.starts_with("https://") || self.base_url.starts_with("http://")) {
            bail!("base URL должен начинаться с https://");
        }
        if cluster_protocol::ApiFormat::parse(&self.api_format).is_none() {
            bail!("формат API: openai-chat, openai-responses или anthropic");
        }
        if creating && self.api_key.is_empty() {
            bail!("укажи сам ключ");
        }
        if self
            .api_key
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        {
            bail!("в ключе не должно быть пробелов");
        }
        self.models = clean_models(&self.models)?;
        if !(1..=64).contains(&self.max_concurrent) {
            bail!("одновременных запросов: от 1 до 64");
        }
        if !self.price_input.is_finite()
            || !self.price_output.is_finite()
            || self.price_input < 0.0
            || self.price_output < 0.0
        {
            bail!("цена должна быть конечной и не отрицательной");
        }
        for (model, price) in &self.model_prices {
            if !price.input.is_finite()
                || !price.output.is_finite()
                || price.input < 0.0
                || price.output < 0.0
            {
                bail!("цена модели {model} должна быть конечной и не отрицательной");
            }
        }
        let unknown: Vec<&str> = self
            .model_prices
            .keys()
            .filter(|m| !self.models.contains(m))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            bail!(
                "цены указаны для моделей, которых нет в ключе: {}",
                unknown.join(", ")
            );
        }
        for l in [self.context_limit, self.output_limit]
            .into_iter()
            .flatten()
        {
            if l <= 0 {
                bail!("лимиты токенов должны быть положительными");
            }
        }
        Ok(self)
    }
}

impl SandboxInput {
    fn validate(mut self) -> Result<Self> {
        self.name = self.name.trim().to_string();
        self.image = self.image.trim().to_string();
        self.description = self.description.trim().to_string();
        if !valid_name(&self.name) {
            bail!("имя песочницы: латиница, цифры, - _ . (до 40 символов)");
        }
        self.setup_script = self.setup_script.replace("\r\n", "\n").trim().to_string();
        self.instructions = self.instructions.trim().to_string();
        if !(256..=262_144).contains(&self.memory_mb) {
            bail!("память агента: от 256 МБ до 256 ГБ");
        }
        if !(self.cpus >= 0.1 && self.cpus <= 64.0) {
            bail!("CPU агента: от 0.1 до 64 ядер");
        }
        if self.setup_script.len() > 64 * 1024 || self.instructions.len() > 16 * 1024 {
            bail!("скрипт до 64 КБ, инструкции до 16 КБ");
        }
        if !self.image.is_empty() && !self.setup_script.is_empty() {
            bail!("либо готовый образ, либо скрипт установки: с образом скрипт не выполняется");
        }
        if !self.image.is_empty()
            && (self.image.chars().any(|c| c.is_whitespace()) || self.image.starts_with('-'))
        {
            bail!("неверное имя образа");
        }
        self.models = clean_models(&self.models)?;
        let default = self
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(&self.models[0])
            .to_string();
        if !self.models.contains(&default) {
            bail!("модель по умолчанию должна быть в списке моделей");
        }
        self.default_model = Some(default);
        Ok(self)
    }
}

/// Prices per 1M tokens for `model` on `key`: the model's entry if set, else
/// the key's default prices.
pub fn price_for(key: &KeyRow, model: &str) -> (f64, f64) {
    key.model_prices
        .0
        .get(model)
        .map_or((key.price_input, key.price_output), |p| (p.input, p.output))
}

// ---- keys ----

pub async fn keys(db: &Db) -> sqlx::Result<Vec<KeyRow>> {
    sqlx::query_as("SELECT * FROM provider_keys ORDER BY name")
        .fetch_all(db)
        .await
}

pub async fn key(db: &Db, id: i32) -> sqlx::Result<Option<KeyRow>> {
    sqlx::query_as("SELECT * FROM provider_keys WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

pub async fn key_views(db: &Db) -> sqlx::Result<Vec<KeyView>> {
    let busy: HashMap<i32, i64> = sqlx::query_as::<_, (i32, i64)>(
        "SELECT key_id, count(*) FROM active_key_runs GROUP BY key_id",
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    let spent: HashMap<i32, (i64, i64)> = sqlx::query_as::<_, (i32, i64, i64)>(
        "SELECT key_id, \
             COALESCE(SUM(input_tokens + output_tokens + reasoning_tokens + cache_read_tokens + cache_write_tokens), 0)::bigint, \
             COALESCE(SUM(cost_micro_usd), 0)::bigint \
         FROM usage WHERE key_id IS NOT NULL GROUP BY key_id",
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|(k, t, c)| (k, (t, c)))
    .collect();
    Ok(keys(db)
        .await?
        .into_iter()
        .map(|k| {
            let (tokens_used, cost_micro) = spent.get(&k.id).copied().unwrap_or((0, 0));
            KeyView {
                id: k.id,
                api_key_masked: mask(&k.api_key),
                busy: busy.get(&k.id).copied().unwrap_or(0),
                name: k.name,
                base_url: k.base_url,
                api_format: k.api_format,
                models: k.models,
                max_concurrent: k.max_concurrent,
                price_input: k.price_input,
                price_output: k.price_output,
                model_prices: k.model_prices.0,
                context_limit: k.context_limit,
                output_limit: k.output_limit,
                enabled: k.enabled,
                tokens_used,
                cost_used: cost_micro as f64 / 1e6,
            }
        })
        .collect())
}

pub async fn create_key(db: &Db, input: KeyInput) -> Result<i32> {
    let k = input.validate(true)?;
    let id: i32 = sqlx::query_scalar(
        "INSERT INTO provider_keys (name, base_url, api_key, models, max_concurrent, price_input, \
             price_output, model_prices, context_limit, output_limit, enabled, api_format) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id",
    )
    .bind(&k.name)
    .bind(&k.base_url)
    .bind(&k.api_key)
    .bind(&k.models)
    .bind(k.max_concurrent)
    .bind(k.price_input)
    .bind(k.price_output)
    .bind(Json(&k.model_prices))
    .bind(k.context_limit)
    .bind(k.output_limit)
    .bind(k.enabled)
    .bind(&k.api_format)
    .fetch_one(db)
    .await
    .map_err(unique_violation("ключ с таким именем уже есть"))?;
    Ok(id)
}

pub async fn update_key(db: &Db, id: i32, input: KeyInput) -> Result<()> {
    let k = input.validate(false)?;
    let res = sqlx::query(
        "UPDATE provider_keys SET name=$2, base_url=$3, \
             api_key = CASE WHEN $4 = '' THEN api_key ELSE $4 END, \
             models=$5, max_concurrent=$6, price_input=$7, price_output=$8, \
             model_prices=$9, context_limit=$10, output_limit=$11, enabled=$12, api_format=$13 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(&k.name)
    .bind(&k.base_url)
    .bind(&k.api_key)
    .bind(&k.models)
    .bind(k.max_concurrent)
    .bind(k.price_input)
    .bind(k.price_output)
    .bind(Json(&k.model_prices))
    .bind(k.context_limit)
    .bind(k.output_limit)
    .bind(k.enabled)
    .bind(&k.api_format)
    .execute(db)
    .await
    .map_err(unique_violation("ключ с таким именем уже есть"))?;
    if res.rows_affected() == 0 {
        bail!("ключ не найден");
    }
    Ok(())
}

pub async fn delete_key(db: &Db, id: i32) -> Result<()> {
    let running: i64 = sqlx::query_scalar("SELECT count(*) FROM active_key_runs WHERE key_id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    if running > 0 {
        bail!(
            "ключ сейчас используют {running} агент(а): сначала выключи его и дождись конца задач"
        );
    }
    sqlx::query("DELETE FROM provider_keys WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

// ---- sandboxes ----

pub async fn sandboxes(db: &Db) -> sqlx::Result<Vec<Sandbox>> {
    sqlx::query_as(&format!(
        "SELECT {SANDBOX_COLS} FROM sandboxes ORDER BY name"
    ))
    .fetch_all(db)
    .await
}

pub async fn sandbox(db: &Db, name: &str) -> sqlx::Result<Option<Sandbox>> {
    sqlx::query_as(&format!(
        "SELECT {SANDBOX_COLS} FROM sandboxes WHERE name = $1"
    ))
    .bind(name)
    .fetch_optional(db)
    .await
}

pub async fn upsert_sandbox(db: &Db, original: Option<&str>, input: SandboxInput) -> Result<()> {
    let s = input.validate()?;
    let default = s.default_model.clone().unwrap_or_default();
    match original {
        None => {
            sqlx::query(
                "INSERT INTO sandboxes (name, image, description, models, default_model, enabled, \
                      setup_script, instructions, memory_mb, cpus, review_checklist) \
                  VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
            )
            .bind(&s.name)
            .bind(&s.image)
            .bind(&s.description)
            .bind(&s.models)
            .bind(&default)
            .bind(s.enabled)
            .bind(&s.setup_script)
            .bind(&s.instructions)
            .bind(s.memory_mb)
            .bind(s.cpus)
            .bind(&s.review_checklist)
            .execute(db)
            .await
            .map_err(unique_violation("песочница с таким именем уже есть"))?;
        }
        Some(orig) => {
            let res = sqlx::query(
                "UPDATE sandboxes SET name=$2, image=$3, description=$4, models=$5, default_model=$6, \
                      enabled=$7, setup_script=$8, instructions=$9, memory_mb=$10, cpus=$11, review_checklist=$12 \
                 WHERE name = $1",
            )
            .bind(orig)
            .bind(&s.name)
            .bind(&s.image)
            .bind(&s.description)
            .bind(&s.models)
            .bind(&default)
            .bind(s.enabled)
            .bind(&s.setup_script)
            .bind(&s.instructions)
            .bind(s.memory_mb)
            .bind(s.cpus)
            .bind(&s.review_checklist)
            .execute(db)
            .await
            .map_err(unique_violation("песочница с таким именем уже есть"))?;
            if res.rows_affected() == 0 {
                bail!("песочница не найдена");
            }
            // Queued tasks follow a rename.
            if orig != s.name {
                sqlx::query(
                     "UPDATE tasks SET sandbox = $2 WHERE sandbox = $1 AND status IN ('queued', 'running', 'pre_review')",
                )
                .bind(orig)
                .bind(&s.name)
                .execute(db)
                .await?;
            }
        }
    }
    Ok(())
}

/// Requests a rebuild of a sandbox by bumping its rebuild sequence.
pub async fn bump_rebuild(db: &Db, name: &str) -> Result<i32> {
    let seq: Option<i32> = sqlx::query_scalar(
        "UPDATE sandboxes SET rebuild_seq = rebuild_seq + 1 WHERE name = $1 RETURNING rebuild_seq",
    )
    .bind(name)
    .fetch_optional(db)
    .await?;
    seq.ok_or_else(|| anyhow::anyhow!("песочница {name} не найдена"))
}

pub async fn delete_sandbox(db: &Db, name: &str) -> Result<()> {
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks WHERE sandbox = $1 AND status IN ('queued', 'running', 'pre_review')",
    )
    .bind(name)
    .fetch_one(db)
    .await?;
    if active > 0 {
        bail!("в песочнице {active} задач(и) в очереди или в работе: сначала выключи её");
    }
    sqlx::query("DELETE FROM sandboxes WHERE name = $1")
        .bind(name)
        .execute(db)
        .await?;
    Ok(())
}

/// Stores a worker's build report; forgets sandboxes it no longer reports.
pub async fn record_builds(
    db: &Db,
    worker: &str,
    builds: &[cluster_protocol::BuildStatus],
) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    let names: Vec<&str> = builds.iter().map(|b| b.sandbox.as_str()).collect();
    sqlx::query("DELETE FROM sandbox_builds WHERE worker = $1 AND NOT (sandbox = ANY($2))")
        .bind(worker)
        .bind(&names)
        .execute(&mut *tx)
        .await?;
    for b in builds {
        let state = match b.state {
            cluster_protocol::BuildState::Ready => "ready",
            cluster_protocol::BuildState::Building => "building",
            cluster_protocol::BuildState::Failed => "failed",
        };
        sqlx::query(
            "INSERT INTO sandbox_builds (worker, sandbox, hash, state, error, tools, started_at_unix, duration_sec, last_line) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (worker, sandbox) DO UPDATE SET hash=$3, state=$4, error=$5, tools=$6, \
                 started_at_unix=$7, duration_sec=$8, last_line=$9, updated_at=now() \
             WHERE sandbox_builds.hash IS DISTINCT FROM $3 OR sandbox_builds.state IS DISTINCT FROM $4 \
                OR sandbox_builds.error IS DISTINCT FROM $5 OR sandbox_builds.tools IS DISTINCT FROM $6 \
                OR sandbox_builds.started_at_unix IS DISTINCT FROM $7 \
                OR sandbox_builds.duration_sec IS DISTINCT FROM $8 \
                OR sandbox_builds.last_line IS DISTINCT FROM $9",
        )
        .bind(worker)
        .bind(&b.sandbox)
        .bind(&b.hash)
        .bind(state)
        .bind(&b.error)
        .bind(&b.tools)
        .bind(b.started_at_unix.map(|v| v as i64))
        .bind(b.duration_sec.map(|v| v as i64))
        .bind(&b.last_line)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Build reports of workers that are online.
pub async fn builds(db: &Db, online_within_sec: i64) -> sqlx::Result<Vec<BuildRow>> {
    sqlx::query_as(
        "SELECT b.* FROM sandbox_builds b JOIN workers w ON w.name = b.worker \
         WHERE w.last_seen > now() - make_interval(secs => $1) ORDER BY b.sandbox, b.worker",
    )
    .bind(online_within_sec as f64)
    .fetch_all(db)
    .await
}

fn unique_violation(msg: &'static str) -> impl Fn(sqlx::Error) -> anyhow::Error {
    move |e| match &e {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("23505") => anyhow::anyhow!(msg),
        _ => e.into(),
    }
}

/// Per model: total and free key slots, and queued tasks. For `list_sandboxes`
/// and the admin.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ModelCapacity {
    pub keys: i64,
    pub slots: i64,
    pub busy: i64,
    pub queued: i64,
}

pub async fn model_capacity(db: &Db) -> sqlx::Result<HashMap<String, ModelCapacity>> {
    let mut out: HashMap<String, ModelCapacity> = HashMap::new();
    let views = key_views(db).await?;
    for k in views.iter().filter(|k| k.enabled) {
        for m in &k.models {
            let c = out.entry(m.clone()).or_default();
            c.keys += 1;
            c.slots += k.max_concurrent as i64;
            c.busy += k.busy;
        }
    }
    let queued: Vec<(String, i64)> = sqlx::query_as(
        "SELECT model, count(*) FROM tasks WHERE status = 'queued' AND sandbox IS NOT NULL GROUP BY model",
    )
    .fetch_all(db)
    .await?;
    for (m, n) in queued {
        out.entry(m).or_default().queued = n;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_keys() {
        assert_eq!(mask("sk-ahub-1234567890abcdef"), "sk-ahub-…cdef");
        assert_eq!(mask("short"), "••••");
    }

    fn key_input(models: Vec<&str>, model_prices: HashMap<String, ModelPrice>) -> KeyInput {
        KeyInput {
            name: "key".into(),
            base_url: "https://example.invalid".into(),
            api_format: "openai-chat".into(),
            api_key: "secret".into(),
            models: models.into_iter().map(String::from).collect(),
            max_concurrent: 1,
            price_input: 1.0,
            price_output: 2.0,
            model_prices,
            context_limit: None,
            output_limit: None,
            enabled: true,
        }
    }

    #[test]
    fn validates_model_prices() {
        let prices = HashMap::from([(
            "cheap".to_string(),
            ModelPrice {
                input: 0.5,
                output: 1.5,
            },
        )]);
        let ok = key_input(vec!["cheap", "expensive"], prices)
            .validate(true)
            .unwrap();
        assert_eq!(ok.model_prices["cheap"].input, 0.5);

        let unknown = HashMap::from([(
            "other".to_string(),
            ModelPrice {
                input: 0.5,
                output: 1.5,
            },
        )]);
        let err = key_input(vec!["cheap"], unknown)
            .validate(true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("other"), "{err}");

        for price in [
            ModelPrice {
                input: -0.1,
                output: 1.0,
            },
            ModelPrice {
                input: 1.0,
                output: f64::NAN,
            },
            ModelPrice {
                input: f64::INFINITY,
                output: 1.0,
            },
        ] {
            let prices = HashMap::from([("cheap".to_string(), price)]);
            let err = key_input(vec!["cheap"], prices)
                .validate(true)
                .unwrap_err()
                .to_string();
            assert!(err.contains("cheap"), "{err}");
        }
    }

    #[test]
    fn model_prices_override_key_defaults() {
        let key = KeyRow {
            id: 1,
            name: "key".into(),
            base_url: "https://example.invalid".into(),
            api_format: "openai-chat".into(),
            api_key: "secret".into(),
            models: vec!["cheap".into(), "expensive".into()],
            max_concurrent: 1,
            price_input: 1.0,
            price_output: 2.0,
            model_prices: Json(HashMap::from([(
                "expensive".into(),
                ModelPrice {
                    input: 10.0,
                    output: 20.0,
                },
            )])),
            context_limit: None,
            output_limit: None,
            enabled: true,
        };
        assert_eq!(price_for(&key, "expensive"), (10.0, 20.0));
        assert_eq!(price_for(&key, "cheap"), (1.0, 2.0));
        assert_eq!(price_for(&key, "unlisted"), (1.0, 2.0));
    }

    #[test]
    fn validates_sandbox() {
        let s = SandboxInput {
            name: " rust ".into(),
            image: "ai-cluster-agent-rust".into(),
            description: String::new(),
            setup_script: String::new(),
            instructions: String::new(),
            review_checklist: String::new(),
            memory_mb: 2048,
            cpus: 2.0,
            models: vec!["a".into(), " b ".into(), "a".into(), "".into()],
            default_model: None,
            enabled: true,
        }
        .validate()
        .unwrap();
        assert_eq!(s.name, "rust");
        assert_eq!(s.models, vec!["a", "b"]);
        assert_eq!(s.default_model.as_deref(), Some("a"));
        let bad = SandboxInput {
            name: "x".into(),
            image: "img".into(),
            description: String::new(),
            setup_script: String::new(),
            instructions: String::new(),
            review_checklist: String::new(),
            memory_mb: 2048,
            cpus: 2.0,
            models: vec!["a".into()],
            default_model: Some("z".into()),
            enabled: true,
        };
        assert!(bad.validate().is_err());
    }

    /// The admin form posts the sandbox with its memory value; 2048 → 3072 must
    /// survive deserialization and validation, and the sandbox's resources (sent
    /// to the worker in the assignment) must carry 3072.
    #[test]
    fn sandbox_memory_survives_the_form() {
        let form = r#"{
            "name": "rust", "image": "ai-cluster-rust", "description": "",
            "setup_script": "", "instructions": "",
            "memory_mb": 3072, "cpus": 3,
            "models": ["m"], "default_model": null, "enabled": true
        }"#;
        let input: SandboxInput = serde_json::from_str(form).unwrap();
        assert_eq!(input.memory_mb, 3072);
        let s = input.validate().unwrap();
        assert_eq!(s.memory_mb, 3072);
        let sb = Sandbox {
            name: s.name.clone(),
            image: s.image.clone(),
            description: s.description.clone(),
            models: s.models.clone(),
            default_model: s.default_model.clone().unwrap_or_default(),
            enabled: s.enabled,
            setup_script: s.setup_script.clone(),
            instructions: s.instructions.clone(),
            review_checklist: s.review_checklist.clone(),
            memory_mb: s.memory_mb,
            cpus: s.cpus,
            rebuild_seq: 0,
        };
        assert_eq!(sb.resources().memory_mb, Some(3072));
        assert_eq!(sb.resources().cpus, Some(3.0));
    }
}
