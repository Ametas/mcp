//! GitHub integration through a GitHub App.
//!
//! The App is created from the admin (manifest flow) and installed on the
//! accounts whose repositories agents may use; *which* repositories is chosen
//! on GitHub's installation page. There are no long-lived tokens: the master
//! signs a JWT with the App's key and exchanges it for installation tokens
//! (1 h). Workers get a token scoped to one repository with `contents: write`
//! only, requested per run.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock};

use crate::db::Db;

const REPO_CACHE_TTL: Duration = Duration::from_secs(60);
const CI_CACHE_TTL: Duration = Duration::from_secs(30);
const CI_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CI_PERMISSIONS_HINT: &str =
    "у GitHub App нет прав checks/statuses/actions: read — см. INSTALL";

pub const NOT_CONNECTED: &str =
    "GitHub App не подключён: открой админку и нажми «Подключить GitHub»";

#[derive(Clone)]
pub struct GitHub {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    api: String,
    web: String,
    db: Db,
    app: RwLock<Option<App>>,
    /// installation id → full-permission token and its expiry
    tokens: Mutex<HashMap<i64, (String, DateTime<Utc>)>>,
    /// installations and their repositories, cached for `REPO_CACHE_TTL`
    repos: Mutex<Option<Snapshot>>,
    /// (repo, sha) → CI summary, cached for `CI_CACHE_TTL`
    ci: Mutex<HashMap<(String, String), (Instant, CiStatus)>>,
}

/// When it was fetched, installations, repositories.
type Snapshot = (Instant, Vec<Installation>, Vec<Repo>);

#[derive(Clone)]
struct App {
    info: AppInfo,
    key: EncodingKey,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    pub app_id: i64,
    pub slug: String,
    pub name: String,
    pub html_url: String,
    pub owner_login: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Installation {
    pub id: i64,
    pub account: String,
    pub account_type: String,
    /// `all` or `selected`
    pub repository_selection: String,
    pub settings_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Repo {
    pub full_name: String,
    pub default_branch: String,
    pub private: bool,
    #[serde(skip)]
    pub installation_id: i64,
}

#[derive(Debug, Deserialize)]
pub struct PullRequest {
    pub number: i32,
    pub html_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CiOverall {
    None,
    Pending,
    Failure,
    Success,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct CiCheck {
    pub name: String,
    pub state: String,
    pub url: Option<String>,
    #[serde(skip)]
    pub job_id: Option<i64>,
    #[serde(skip)]
    pub github_actions: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CiStatus {
    pub overall: CiOverall,
    pub checks: Vec<CiCheck>,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CiLog {
    pub name: String,
    pub text: String,
}

impl CiStatus {
    pub fn unknown(hint: impl Into<String>) -> Self {
        Self {
            overall: CiOverall::Unknown,
            checks: Vec::new(),
            hint: Some(hint.into()),
        }
    }

    pub fn label(&self) -> String {
        match self.overall {
            CiOverall::Success => "✓ успешно".into(),
            CiOverall::Failure => "✗ упало".into(),
            CiOverall::Pending => "… идёт".into(),
            CiOverall::None => "нет проверок".into(),
            CiOverall::Unknown => match &self.hint {
                Some(h) => format!("неизвестно ({h})"),
                None => "неизвестно".into(),
            },
        }
    }
}

impl GitHub {
    pub fn http_client(&self) -> &reqwest::Client {
        &self.inner.http
    }

    /// Loads the App's credentials from the database, if it was connected before.
    pub async fn load(db: Db, api: &str, web: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("ai-cluster-master")
            .timeout(Duration::from_secs(30))
            .build()?;
        let row: Option<(i64, String, String, String, String, String)> = sqlx::query_as(
            "SELECT app_id, slug, name, html_url, owner_login, private_key_pem FROM github_app WHERE id = 1",
        )
        .fetch_optional(&db)
        .await?;
        let app = match row {
            Some((app_id, slug, name, html_url, owner_login, pem)) => Some(App {
                key: EncodingKey::from_rsa_pem(pem.as_bytes()).context("GitHub App key")?,
                info: AppInfo {
                    app_id,
                    slug,
                    name,
                    html_url,
                    owner_login,
                },
            }),
            None => None,
        };
        if let Some(a) = &app {
            tracing::info!(app = %a.info.slug, "GitHub App loaded");
        } else {
            tracing::warn!("GitHub App is not connected yet: use the admin page");
        }
        Ok(Self {
            inner: Arc::new(Inner {
                http,
                api: api.trim_end_matches('/').to_string(),
                web: web.trim_end_matches('/').to_string(),
                db,
                app: RwLock::new(app),
                tokens: Mutex::new(HashMap::new()),
                repos: Mutex::new(None),
                ci: Mutex::new(HashMap::new()),
            }),
        })
    }

    pub async fn app_info(&self) -> Option<AppInfo> {
        self.inner.app.read().await.as_ref().map(|a| a.info.clone())
    }

    /// Where the manifest form is posted: a personal account or an organization.
    pub fn manifest_url(&self, org: Option<&str>, state: &str) -> String {
        match org {
            Some(o) => format!(
                "{}/organizations/{o}/settings/apps/new?state={state}",
                self.inner.web
            ),
            None => format!("{}/settings/apps/new?state={state}", self.inner.web),
        }
    }

    pub fn install_url(&self, slug: &str) -> String {
        format!("{}/apps/{slug}/installations/new", self.inner.web)
    }

    /// Finishes the manifest flow: exchanges the code for the App's credentials and stores them.
    pub async fn convert_manifest(&self, code: &str) -> Result<AppInfo> {
        let resp = self
            .inner
            .http
            .post(format!(
                "{}/app-manifests/{code}/conversions",
                self.inner.api
            ))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .context("GitHub manifest conversion")?;
        let v: Value = check(resp, "manifest conversion").await?.json().await?;
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let info = AppInfo {
            app_id: v
                .get("id")
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow!("no app id"))?,
            slug: s("slug"),
            name: s("name"),
            html_url: s("html_url"),
            owner_login: v
                .pointer("/owner/login")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        };
        let pem = s("pem");
        let key = EncodingKey::from_rsa_pem(pem.as_bytes()).context("GitHub App key")?;
        sqlx::query(
            "INSERT INTO github_app (id, app_id, slug, name, html_url, owner_login, client_id, private_key_pem) \
             VALUES (1,$1,$2,$3,$4,$5,$6,$7) \
             ON CONFLICT (id) DO UPDATE SET app_id=$1, slug=$2, name=$3, html_url=$4, owner_login=$5, \
                 client_id=$6, private_key_pem=$7, created_at=now()",
        )
        .bind(info.app_id)
        .bind(&info.slug)
        .bind(&info.name)
        .bind(&info.html_url)
        .bind(&info.owner_login)
        .bind(s("client_id"))
        .bind(&pem)
        .execute(&self.inner.db)
        .await?;
        *self.inner.app.write().await = Some(App {
            info: info.clone(),
            key,
        });
        self.inner.tokens.lock().await.clear();
        self.invalidate().await;
        tracing::info!(app = %info.slug, owner = %info.owner_login, "GitHub App connected");
        Ok(info)
    }

    /// Forgets cached repositories (after the installation changed).
    pub async fn invalidate(&self) {
        *self.inner.repos.lock().await = None;
    }

    async fn jwt(&self) -> Result<String> {
        let guard = self.inner.app.read().await;
        let app = guard.as_ref().ok_or_else(|| anyhow!(NOT_CONNECTED))?;
        let now = Utc::now().timestamp();
        let claims =
            json!({ "iat": now - 60, "exp": now + 540, "iss": app.info.app_id.to_string() });
        Ok(jsonwebtoken::encode(
            &Header::new(Algorithm::RS256),
            &claims,
            &app.key,
        )?)
    }

    fn req(&self, method: reqwest::Method, path: &str, token: &str) -> reqwest::RequestBuilder {
        self.inner
            .http
            .request(method, format!("{}{}", self.inner.api, path))
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    pub async fn installations(&self) -> Result<Vec<Installation>> {
        let jwt = self.jwt().await?;
        let resp = self
            .req(
                reqwest::Method::GET,
                "/app/installations?per_page=100",
                &jwt,
            )
            .send()
            .await
            .context("GitHub installations")?;
        let list: Vec<Value> = check(resp, "installations").await?.json().await?;
        Ok(list
            .iter()
            .filter_map(|i| {
                Some(Installation {
                    id: i.get("id")?.as_i64()?,
                    account: i.pointer("/account/login")?.as_str()?.to_string(),
                    account_type: i
                        .pointer("/account/type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    repository_selection: i
                        .get("repository_selection")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    settings_url: i
                        .get("html_url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                })
            })
            .collect())
    }

    /// Installation token with all of the App's permissions (master's own use).
    async fn installation_token(&self, installation: i64) -> Result<String> {
        let mut tokens = self.inner.tokens.lock().await;
        if let Some((t, exp)) = tokens.get(&installation)
            && *exp - Utc::now() > chrono::Duration::minutes(5)
        {
            return Ok(t.clone());
        }
        let (t, exp) = self.mint(installation, json!({})).await?;
        tokens.insert(installation, (t.clone(), exp));
        Ok(t)
    }

    async fn mint(&self, installation: i64, body: Value) -> Result<(String, DateTime<Utc>)> {
        let jwt = self.jwt().await?;
        let resp = self
            .req(
                reqwest::Method::POST,
                &format!("/app/installations/{installation}/access_tokens"),
                &jwt,
            )
            .json(&body)
            .send()
            .await
            .context("GitHub installation token")?;
        let v: Value = check(resp, "installation token").await?.json().await?;
        let token = v
            .get("token")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("no token"))?;
        let exp = v
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| Utc::now() + chrono::Duration::minutes(50));
        Ok((token.to_string(), exp))
    }

    /// Token for a worker: one repository, `contents: write` only, valid 1 h.
    pub async fn worker_token(&self, full_name: &str, read_only: bool) -> Result<String> {
        let repo = self.repo(full_name).await?;
        let name = full_name.split_once('/').map_or(full_name, |(_, n)| n);
        let contents = if read_only { "read" } else { "write" };
        let body = json!({ "repositories": [name], "permissions": { "contents": contents } });
        Ok(self.mint(repo.installation_id, body).await?.0)
    }

    /// Repositories the App can access, across all installations (cached for a minute).
    pub async fn repos(&self) -> Result<Vec<Repo>> {
        Ok(self.snapshot().await?.1)
    }

    /// Installations and repositories, cached for a minute.
    pub async fn snapshot(&self) -> Result<(Vec<Installation>, Vec<Repo>)> {
        let mut cache = self.inner.repos.lock().await;
        if let Some((at, insts, repos)) = cache.as_ref()
            && at.elapsed() < REPO_CACHE_TTL
        {
            return Ok((insts.clone(), repos.clone()));
        }
        let insts = self.installations().await?;
        let mut all = Vec::new();
        for inst in &insts {
            let token = self.installation_token(inst.id).await?;
            for page in 1..=20 {
                let resp = self
                    .req(
                        reqwest::Method::GET,
                        &format!("/installation/repositories?per_page=100&page={page}"),
                        &token,
                    )
                    .send()
                    .await
                    .context("GitHub repositories")?;
                let v: Value = check(resp, "repositories").await?.json().await?;
                let list = v
                    .get("repositories")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let n = list.len();
                all.extend(list.iter().filter_map(|r| {
                    Some(Repo {
                        full_name: r.get("full_name")?.as_str()?.to_string(),
                        default_branch: r
                            .get("default_branch")
                            .and_then(Value::as_str)
                            .unwrap_or("main")
                            .into(),
                        private: r.get("private").and_then(Value::as_bool).unwrap_or(true),
                        installation_id: inst.id,
                    })
                }));
                if n < 100 {
                    break;
                }
            }
        }
        all.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        *cache = Some((Instant::now(), insts.clone(), all.clone()));
        Ok((insts, all))
    }

    pub async fn repo(&self, full_name: &str) -> Result<Repo> {
        let repos = self.repos().await?;
        if let Some(r) = repos
            .iter()
            .find(|r| r.full_name.eq_ignore_ascii_case(full_name))
        {
            return Ok(r.clone());
        }
        let names: Vec<&str> = repos.iter().map(|r| r.full_name.as_str()).collect();
        if names.is_empty() {
            bail!("у GitHub App нет доступа ни к одному репозиторию: выбери их в админке");
        }
        bail!("нет доступа к {full_name}. Доступны: {}", names.join(", "))
    }

    async fn token_for(&self, full_name: &str) -> Result<String> {
        let repo = self.repo(full_name).await?;
        self.installation_token(repo.installation_id).await
    }

    pub async fn create_pr(
        &self,
        repo: &str,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest> {
        let token = self.token_for(repo).await?;
        let resp = self
            .req(
                reqwest::Method::POST,
                &format!("/repos/{repo}/pulls"),
                &token,
            )
            .json(&json!({ "title": title, "head": head, "base": base, "body": body }))
            .send()
            .await
            .context("GitHub create PR")?;
        Ok(check(resp, "create PR").await?.json().await?)
    }

    pub async fn comment(&self, repo: &str, number: i32, body: &str) -> Result<()> {
        let token = self.token_for(repo).await?;
        let resp = self
            .req(
                reqwest::Method::POST,
                &format!("/repos/{repo}/issues/{number}/comments"),
                &token,
            )
            .json(&json!({ "body": body }))
            .send()
            .await
            .context("GitHub comment")?;
        check(resp, "comment").await?;
        Ok(())
    }

    /// Merges only if the PR head is still `sha`, i.e. exactly what was reviewed.
    pub async fn merge(
        &self,
        repo: &str,
        number: i32,
        sha: &str,
        method: &str,
        title: &str,
    ) -> Result<String> {
        let token = self.token_for(repo).await?;
        let resp = self
            .req(
                reqwest::Method::PUT,
                &format!("/repos/{repo}/pulls/{number}/merge"),
                &token,
            )
            .json(&json!({ "sha": sha, "merge_method": method, "commit_title": title }))
            .send()
            .await
            .context("GitHub merge")?;
        let v: Value = check(resp, "merge").await?.json().await?;
        v.get("sha")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| anyhow!("no merge sha"))
    }

    pub async fn close_pr(&self, repo: &str, number: i32) -> Result<()> {
        let token = self.token_for(repo).await?;
        let resp = self
            .req(
                reqwest::Method::PATCH,
                &format!("/repos/{repo}/pulls/{number}"),
                &token,
            )
            .json(&json!({ "state": "closed" }))
            .send()
            .await
            .context("GitHub close PR")?;
        check(resp, "close PR").await?;
        Ok(())
    }

    pub async fn delete_branch(&self, repo: &str, branch: &str) -> Result<()> {
        let token = self.token_for(repo).await?;
        let resp = self
            .req(
                reqwest::Method::DELETE,
                &format!("/repos/{repo}/git/refs/heads/{branch}"),
                &token,
            )
            .send()
            .await
            .context("GitHub delete branch")?;
        check(resp, "delete branch").await?;
        Ok(())
    }

    pub async fn cached_ci(&self, repo: &str, sha: &str) -> Option<CiStatus> {
        let cache = self.inner.ci.lock().await;
        let key = (repo.to_string(), sha.to_string());
        let (at, ci) = cache.get(&key)?;
        (at.elapsed() < CI_CACHE_TTL).then(|| ci.clone())
    }

    async fn store_ci(&self, key: (String, String), ci: CiStatus) -> CiStatus {
        let mut cache = self.inner.ci.lock().await;
        cache.retain(|_, (at, _)| at.elapsed() < CI_CACHE_TTL);
        cache.insert(key, (Instant::now(), ci.clone()));
        ci
    }

    /// Check runs and legacy commit statuses for `sha`, cached for 30 s.
    /// Missing App permissions give `unknown` with a hint instead of an error.
    pub async fn ci_status(&self, repo: &str, sha: &str) -> Result<CiStatus> {
        if let Some(ci) = self.cached_ci(repo, sha).await {
            return Ok(ci);
        }
        let ci = self.fetch_ci(repo, sha).await?;
        let key = (repo.to_string(), sha.to_string());
        Ok(self.store_ci(key, ci).await)
    }

    /// Uncached CI fetch for the merge gate: checks can change on the same SHA,
    /// so a cached green result must not authorize a merge.
    pub async fn ci_status_fresh(&self, repo: &str, sha: &str) -> Result<CiStatus> {
        self.fetch_ci(repo, sha).await
    }

    async fn fetch_ci(&self, repo: &str, sha: &str) -> Result<CiStatus> {
        let token = self.token_for(repo).await?;
        let mut run_pages = Vec::new();
        let mut fetched = 0usize;
        let mut page = 1u32;
        loop {
            let resp = self
                .req(
                    reqwest::Method::GET,
                    &format!("/repos/{repo}/commits/{sha}/check-runs?per_page=100&page={page}"),
                    &token,
                )
                .timeout(CI_REQUEST_TIMEOUT)
                .send()
                .await
                .context("GitHub check-runs")?;
            if let Some(ci) = permission_unknown(resp.status().as_u16()) {
                return Ok(ci);
            }
            let body: Value = check(resp, "check-runs").await?.json().await?;
            let page_len = body
                .get("check_runs")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let total = body.get("total_count").and_then(Value::as_u64);
            fetched += page_len;
            run_pages.push(body);
            if !has_more(fetched, page_len, total, 100) {
                break;
            }
            page += 1;
        }
        let mut status_pages = Vec::new();
        let mut fetched = 0usize;
        let mut page = 1u32;
        loop {
            let resp = self
                .req(
                    reqwest::Method::GET,
                    &format!("/repos/{repo}/commits/{sha}/status?per_page=100&page={page}"),
                    &token,
                )
                .timeout(CI_REQUEST_TIMEOUT)
                .send()
                .await
                .context("GitHub commit status")?;
            if let Some(ci) = permission_unknown(resp.status().as_u16()) {
                return Ok(ci);
            }
            let body: Value = check(resp, "commit status").await?.json().await?;
            let page_len = body
                .get("statuses")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let total = body.get("total_count").and_then(Value::as_u64);
            fetched += page_len;
            status_pages.push(body);
            if !has_more(fetched, page_len, total, 100) {
                break;
            }
            page += 1;
        }
        Ok(summarize_pages(&run_pages, &status_pages))
    }

    /// Logs of failed GitHub Actions jobs in `ci`, cleaned and trimmed.
    /// The second value is a permission hint when `actions: read` is missing.
    pub async fn failed_job_logs(&self, repo: &str, ci: &CiStatus) -> (Vec<CiLog>, Option<String>) {
        let jobs: Vec<(String, i64)> = ci
            .checks
            .iter()
            .filter(|c| c.state == "failure" && c.github_actions)
            .filter_map(|c| c.job_id.map(|id| (c.name.clone(), id)))
            .collect();
        if jobs.is_empty() {
            return (Vec::new(), None);
        }
        let Ok(token) = self.token_for(repo).await else {
            return (Vec::new(), None);
        };
        let mut logs = Vec::new();
        for (name, job_id) in jobs {
            // The log endpoint redirects to a plain-text blob on another host.
            // reqwest follows redirects by default and drops `Authorization` on
            // cross-host redirects, so the token does not leak to the CDN.
            let resp = self
                .req(
                    reqwest::Method::GET,
                    &format!("/repos/{repo}/actions/jobs/{job_id}/logs"),
                    &token,
                )
                .timeout(CI_REQUEST_TIMEOUT)
                .send()
                .await;
            let Ok(resp) = resp else { continue };
            if let Some(unknown) = permission_unknown(resp.status().as_u16()) {
                return (logs, unknown.hint);
            }
            if !resp.status().is_success() {
                continue;
            }
            let Ok(raw) = resp.text().await else {
                continue;
            };
            let text = clean_log(&raw);
            if !text.trim().is_empty() {
                logs.push(CiLog { name, text });
            }
        }
        (logs, None)
    }
}

fn permission_unknown(status: u16) -> Option<CiStatus> {
    matches!(status, 403 | 404).then(|| CiStatus::unknown(CI_PERMISSIONS_HINT))
}

fn has_more(fetched: usize, page_len: usize, total_count: Option<u64>, per_page: usize) -> bool {
    if page_len == 0 {
        return false;
    }
    match total_count {
        Some(total) => (fetched as u64) < total,
        None => page_len >= per_page,
    }
}

fn parse_check_runs(v: &Value) -> Vec<CiCheck> {
    v.get("check_runs")
        .and_then(Value::as_array)
        .map(|runs| {
            runs.iter()
                .filter_map(|r| {
                    let name = r.get("name")?.as_str()?.to_string();
                    let status = r.get("status").and_then(Value::as_str).unwrap_or("");
                    let conclusion = r.get("conclusion").and_then(Value::as_str).unwrap_or("");
                    let state = if status != "completed" {
                        "pending"
                    } else {
                        match conclusion {
                            "success" | "neutral" | "skipped" => "success",
                            "failure" | "cancelled" | "timed_out" | "action_required" | "stale" => {
                                "failure"
                            }
                            _ => "pending",
                        }
                    };
                    let github_actions =
                        r.pointer("/app/slug").and_then(Value::as_str) == Some("github-actions");
                    Some(CiCheck {
                        name,
                        state: state.into(),
                        url: r
                            .get("html_url")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        job_id: r.get("id").and_then(Value::as_i64),
                        github_actions,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_statuses(v: &Value) -> Vec<CiCheck> {
    v.get("statuses")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|s| {
                    let name = s.get("context")?.as_str()?.to_string();
                    let state = match s.get("state").and_then(Value::as_str).unwrap_or("") {
                        "success" => "success",
                        "pending" => "pending",
                        "failure" | "error" => "failure",
                        _ => "pending",
                    };
                    Some(CiCheck {
                        name,
                        state: state.into(),
                        url: s
                            .get("target_url")
                            .and_then(Value::as_str)
                            .filter(|u| !u.is_empty())
                            .map(str::to_string),
                        job_id: None,
                        github_actions: false,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn state_rank(state: &str) -> u8 {
    match state {
        "failure" | "error" => 2,
        "pending" => 1,
        _ => 0,
    }
}

fn merge_check_runs(pages: &[Value]) -> Value {
    let runs: Vec<&Value> = pages
        .iter()
        .filter_map(|p| p.get("check_runs").and_then(Value::as_array))
        .flatten()
        .collect();
    json!({ "check_runs": runs })
}

fn merge_statuses(pages: &[Value]) -> Value {
    let statuses: Vec<&Value> = pages
        .iter()
        .filter_map(|p| p.get("statuses").and_then(Value::as_array))
        .flatten()
        .collect();
    let mut worst: Option<&str> = None;
    for page in pages {
        if let Some(state) = page.get("state").and_then(Value::as_str)
            && worst.is_none_or(|w| state_rank(state) > state_rank(w))
        {
            worst = Some(state);
        }
    }
    let mut out = json!({ "statuses": statuses });
    if let Some(state) = worst {
        out["state"] = Value::String(state.to_string());
    }
    out
}

pub(crate) fn summarize_pages(check_pages: &[Value], status_pages: &[Value]) -> CiStatus {
    summarize(
        &merge_check_runs(check_pages),
        &merge_statuses(status_pages),
    )
}

pub(crate) fn summarize(check_runs: &Value, combined_status: &Value) -> CiStatus {
    let statuses = parse_statuses(combined_status);
    let has_statuses = combined_status
        .get("statuses")
        .and_then(Value::as_array)
        .is_some_and(|s| !s.is_empty());
    let mut checks = parse_check_runs(check_runs);
    checks.extend(statuses);
    let aggregate = has_statuses
        .then(|| combined_status.get("state").and_then(Value::as_str))
        .flatten();
    let aggregate_failure = matches!(aggregate, Some("failure" | "error"));
    let aggregate_pending = aggregate == Some("pending");
    let overall = if checks.is_empty() && !aggregate_failure && !aggregate_pending {
        CiOverall::None
    } else if aggregate_failure || checks.iter().any(|c| c.state == "failure") {
        CiOverall::Failure
    } else if aggregate_pending || checks.iter().any(|c| c.state == "pending") {
        CiOverall::Pending
    } else {
        CiOverall::Success
    };
    CiStatus {
        overall,
        checks,
        hint: None,
    }
}

fn strip_timestamp(line: &str) -> &str {
    if let Some((ts, rest)) = line.split_once(' ')
        && ts.len() >= 20
        && ts.as_bytes().get(4) == Some(&b'-')
        && ts.as_bytes().get(7) == Some(&b'-')
        && ts.contains('T')
        && ts.ends_with('Z')
    {
        return rest;
    }
    line
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let mut out = String::from("…");
    out.extend(s.chars().skip(n - keep));
    out
}

pub(crate) fn clean_log(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| strip_ansi(strip_timestamp(line)))
        .collect();
    let start = lines.len().saturating_sub(60);
    tail_chars(&lines[start..].join("\n"), 6000)
}

async fn check(resp: reqwest::Response, what: &str) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
        .unwrap_or(body);
    Err(anyhow!("GitHub {what}: {status}: {msg}"))
}

/// The manifest posted to GitHub to create the App.
pub fn manifest(name: &str, public_url: &str) -> Value {
    let base = public_url.trim_end_matches('/');
    json!({
        "name": name,
        "url": base,
        "description": "AI cluster: agents open pull requests, the orchestrator reviews and merges.",
        "public": false,
        "redirect_url": format!("{base}/github/callback"),
        "setup_url": format!("{base}/github/setup"),
        "setup_on_update": true,
        "hook_attributes": { "url": format!("{base}/github/webhook"), "active": false },
        "default_permissions": {
            "contents": "write",
            "pull_requests": "write",
            "metadata": "read",
            "checks": "read",
            "statuses": "read",
            "actions": "read"
        },
        "default_events": []
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_combinations() {
        let none = summarize(&json!({"check_runs": []}), &json!({"statuses": []}));
        assert_eq!(none.overall, CiOverall::None);
        assert!(none.checks.is_empty());

        let only_statuses = summarize(
            &json!({}),
            &json!({"statuses": [
                {"context": "ci/build", "state": "success", "target_url": "https://ci/1"}
            ]}),
        );
        assert_eq!(only_statuses.overall, CiOverall::Success);
        assert_eq!(only_statuses.checks.len(), 1);
        assert_eq!(only_statuses.checks[0].name, "ci/build");
        assert_eq!(only_statuses.checks[0].state, "success");
        assert_eq!(only_statuses.checks[0].url.as_deref(), Some("https://ci/1"));

        let failed_status = summarize(
            &json!({}),
            &json!({"statuses": [{"context": "old", "state": "error"}]}),
        );
        assert_eq!(failed_status.overall, CiOverall::Failure);

        let pending_status = summarize(
            &json!({}),
            &json!({"statuses": [{"context": "old", "state": "pending"}]}),
        );
        assert_eq!(pending_status.overall, CiOverall::Pending);

        let mixed = summarize(
            &json!({"check_runs": [
                {"id": 1, "name": "lint", "status": "completed", "conclusion": "success",
                 "html_url": "https://gh/1", "app": {"slug": "github-actions"}},
                {"id": 2, "name": "e2e", "status": "in_progress", "conclusion": null,
                 "html_url": "https://gh/2", "app": {"slug": "github-actions"}}
            ]}),
            &json!({"statuses": []}),
        );
        assert_eq!(mixed.overall, CiOverall::Pending);
        assert_eq!(mixed.checks.len(), 2);

        let failure_wins = summarize(
            &json!({"check_runs": [
                {"id": 1, "name": "lint", "status": "completed", "conclusion": "cancelled"},
                {"id": 2, "name": "e2e", "status": "queued", "conclusion": null}
            ]}),
            &json!({"statuses": []}),
        );
        assert_eq!(failure_wins.overall, CiOverall::Failure);

        let skipped = summarize(
            &json!({"check_runs": [
                {"id": 1, "name": "lint", "status": "completed", "conclusion": "skipped"},
                {"id": 2, "name": "test", "status": "completed", "conclusion": "neutral"}
            ]}),
            &json!({"statuses": []}),
        );
        assert_eq!(skipped.overall, CiOverall::Success);
    }

    #[test]
    fn summary_follows_pages_beyond_the_first() {
        let run_page1 = json!({
            "total_count": 2,
            "check_runs": [
                {"id": 1, "name": "lint", "status": "completed", "conclusion": "success"}
            ]
        });
        let run_page2_failure = json!({
            "total_count": 2,
            "check_runs": [
                {"id": 2, "name": "e2e", "status": "completed", "conclusion": "failure"}
            ]
        });
        let ci = summarize_pages(
            &[run_page1.clone(), run_page2_failure],
            &[json!({"statuses": []})],
        );
        assert_eq!(ci.overall, CiOverall::Failure);
        assert_eq!(ci.checks.len(), 2);

        let run_page2_pending = json!({
            "total_count": 2,
            "check_runs": [
                {"id": 2, "name": "e2e", "status": "in_progress", "conclusion": null}
            ]
        });
        let ci = summarize_pages(
            &[run_page1, run_page2_pending],
            &[json!({"statuses": [], "state": "success"})],
        );
        assert_eq!(ci.overall, CiOverall::Pending);

        let status_page1 = json!({
            "state": "success",
            "total_count": 2,
            "statuses": [{"context": "ci/a", "state": "success"}]
        });
        let status_page2 = json!({
            "state": "failure",
            "total_count": 2,
            "statuses": [{"context": "ci/b", "state": "failure"}]
        });
        let ci = summarize_pages(&[], &[status_page1, status_page2]);
        assert_eq!(ci.overall, CiOverall::Failure);
        assert_eq!(ci.checks.len(), 2);

        let empty_pending = summarize(
            &json!({"check_runs": []}),
            &json!({"state": "pending", "statuses": []}),
        );
        assert_eq!(empty_pending.overall, CiOverall::None);
        let empty_pending_with_success = summarize(
            &json!({"check_runs": [
                {"id": 1, "name": "lint", "status": "completed", "conclusion": "success"}
            ]}),
            &json!({"state": "pending", "statuses": []}),
        );
        assert_eq!(empty_pending_with_success.overall, CiOverall::Success);
    }

    #[test]
    fn pagination_continues_only_while_more_pages_exist() {
        assert!(!has_more(100, 100, Some(100), 100));
        assert!(has_more(100, 100, Some(101), 100));
        assert!(!has_more(1, 1, Some(1), 100));
        assert!(has_more(100, 100, None, 100));
        assert!(!has_more(50, 50, None, 100));
        assert!(!has_more(0, 0, Some(5), 100));
    }

    #[test]
    fn permission_errors_map_to_unknown() {
        for status in [403, 404] {
            let ci = permission_unknown(status).expect("permission error");
            assert_eq!(ci.overall, CiOverall::Unknown);
            assert_eq!(ci.hint.as_deref(), Some(CI_PERMISSIONS_HINT));
            assert!(ci.label().contains("неизвестно"));
            assert!(ci.label().contains("checks/statuses/actions: read"));
        }
        assert!(permission_unknown(500).is_none());
        assert!(permission_unknown(200).is_none());
    }

    #[test]
    fn clean_log_strips_timestamps_and_ansi() {
        let raw = "2024-01-02T03:04:05.1234567Z \u{1b}[32mPASS\u{1b}[0m ok\n\
                   2024-01-02T03:04:06.0000000Z plain line\n\
                   no timestamp\n";
        assert_eq!(clean_log(raw), "PASS ok\nplain line\nno timestamp");
    }

    #[test]
    fn clean_log_keeps_tail_lines_and_limit() {
        let raw: String = (0..100)
            .map(|i| format!("2024-01-02T03:04:05.0000000Z line {i}\n"))
            .collect();
        let cleaned = clean_log(&raw);
        let lines: Vec<&str> = cleaned.lines().collect();
        assert_eq!(lines.len(), 60);
        assert_eq!(lines[0], "line 40");
        assert_eq!(lines[59], "line 99");

        let long = format!("2024-01-02T03:04:05.0000000Z {}\n", "x".repeat(10_000));
        let cleaned = clean_log(&long);
        assert!(cleaned.chars().count() <= 6000);
        assert!(cleaned.ends_with(&"x".repeat(100)));
    }

    #[test]
    fn manifest_requests_ci_permissions() {
        let m = manifest("app", "https://example.com");
        assert_eq!(m["default_permissions"]["checks"], "read");
        assert_eq!(m["default_permissions"]["statuses"], "read");
        assert_eq!(m["default_permissions"]["actions"], "read");
    }
}
