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
            "metadata": "read"
        },
        "default_events": []
    })
}
