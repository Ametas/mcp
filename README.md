# ai-cluster

Слой, через который Claude Code раздаёт задачи на реализацию агентам на рабочих серверах, проверяет результат и сам решает, мержить ли.

```
Claude Code ──MCP (HTTP + токен)──▶ cluster-master ◀──HTTP (воркеры подключаются сами)── cluster-worker ×2
                                     │  PostgreSQL                                          │  Docker: OpenCode + DeepSeek
                                     │  веб-админка                                         │  git clone / push ветки
                                     └─ GitHub App: PR, merge, токены для воркеров           └─ проверка (verify_cmd)
```

- **cluster-master**: один бинарник на управляющем сервере. В нём MCP-сервер (`/mcp`), API для воркеров, очередь задач в Postgres (`FOR UPDATE SKIP LOCKED`) и веб-админка (`/`).
- **cluster-worker**: по одному на каждый рабочий сервер. Сам подключается к мастеру, забирает задачи (long-poll) и запускает агента в одноразовом Docker-контейнере.
- Права мержить в `main` есть только у мастера, и мержит он только по команде оркестратора (`merge_task`). У агентов нет ни токена, ни права пушить куда-то, кроме своей ветки.

![админка](docs/admin.png)

## Жизненный цикл задачи

```
queued ──▶ running ──▶ review ──merge_task──▶ merged
              │           │
              │           └─request_changes──▶ queued (итерация +1, та же ветка, тот же PR)
              ▼
            failed ──request_changes──▶ queued
   (cancel_task из любого незавершённого статуса → cancelled)
```

Один прогон на воркере устроен так:

1. Свежий `git clone`, ветка `agent/task-<id>-<slug>` от `base_branch`. Для доработки берётся существующая ветка.
2. Агент получает промпт (постановка, критерии приёмки, замечания прошлых ревью) и работает в контейнере, где смонтирован только чекаут.
3. Воркер коммитит изменения, запускает `verify_cmd` и пушит ветку.
4. Отчёт уходит мастеру: короткое резюме агента, список файлов, результат проверки, дифф и хвост лога.
5. Мастер открывает PR (на следующих итерациях пишет комментарий) и переводит задачу в `review`.

Если воркер пропал, задача возвращается в очередь, когда истекает lease (по умолчанию через 90 с), и её подхватывает другой воркер.

## MCP-инструменты

| Тул | Что делает |
|---|---|
| `cluster_status` | воркеры (online, занятые слоты), счётчики, активные задачи |
| `list_repos` | репозитории, доступные GitHub App |
| `submit_task` | поставить задачу: `title`, `spec`, `acceptance[]`, `verify_cmd`, `repo`, `base_branch`, `model`, `timeout_min`, `priority`, `idempotency_key`. Сразу возвращает id |
| `wait_tasks` | ждать, пока задачи (`any`/`all`) выйдут из queued/running, но не дольше `max_wait_sec` |
| `get_task` | статус, PR, head sha, отчёт агента, файлы, проверка, история ревью и событий. Без диффа |
| `get_diff` | дифф всего PR, можно отфильтровать по `path` и ограничить `max_bytes` |
| `request_changes` | вернуть задачу агенту с замечаниями |
| `merge_task` | смержить PR. С `sha` мерж пройдёт, только если head совпадает с тем, что было на ревью |
| `cancel_task` | остановить агента и закрыть PR |
| `list_tasks` | список задач, можно с фильтром по статусу |

Ответы короткие, и это сделано специально: дифф и логи оркестратор запрашивает отдельно и только нужные куски. Иначе экономия квоты съедается на чтении.

## Развёртывание

Нужно 3 сервера в одной сети Tailscale (ниже `ai-master`, `worker-01`, `worker-02`) с Docker и git, на мастере Caddy. Наружу через Caddy открыты только `/mcp` (с токеном) и админка (вход через Telegram). Воркеры общаются с мастером внутри tailnet. Домен в примерах — `cluster.example.com`, A-запись должна указывать на мастер.

### 1. Бот для входа в админку

В @BotFather: `/newbot` (сохрани токен), затем `/setdomain` → `cluster.example.com`. Свой Telegram ID можно узнать у @userinfobot.

### 2. Мастер

```bash
sudo git clone https://github.com/Ametas/mcp.git /opt/ai-cluster && cd /opt/ai-cluster/deploy/master
sudo cp env.example .env && sudo chmod 600 .env
```

В `.env`: `TAILSCALE_IP` (`tailscale ip -4`), `POSTGRES_PASSWORD`, `CLUSTER_MCP_TOKEN`, `CLUSTER_WORKER_TOKEN`, `CLUSTER_SESSION_SECRET` (каждый — `openssl rand -hex 32`) и `TELEGRAM_BOT_TOKEN`.

В `master.toml`: `public_url`, `mcp_allowed_hosts`, секция `[telegram]` (`bot_username`, `allowed_ids`).

```bash
sudo docker compose up -d --build
curl -s http://127.0.0.1:8080/healthz   # ok
```

### 3. Caddy

Добавь в Caddyfile блок из [`deploy/master/Caddyfile.example`](deploy/master/Caddyfile.example), замени домен, затем `caddy validate` и `systemctl reload caddy`. Снаружи: `/mcp` без токена отвечает `401`, `/api/worker/*` — `404`, `/` перенаправляет на `/login`.

Если DNS домена проксирует Cloudflare (оранжевое облако), запрос там обрывается через 100 с: поставь `max_wait_sec = 90` или сделай запись DNS-only.

### 4. GitHub

Токены GitHub создавать не нужно. В админке, в блоке **GitHub**:

1. Впиши имя приложения (должно быть уникальным на GitHub) и, если репозитории в организации, её логин. Нажми **«Подключить GitHub»**.
2. GitHub покажет, какое приложение создаётся (права: Contents и Pull requests на запись), подтверди. Мастер сохранит ключ приложения у себя в базе.
3. Сразу откроется установка: выбери **Only select repositories** и отметь репозитории для агентов. Изменить выбор потом можно кнопкой **«Выбрать репозитории»**.

Как это работает: мастер подписывает JWT ключом приложения и получает временные (1 ч) токены установки. Сам он открывает и мержит PR, а воркеру перед каждым clone и push выдаёт отдельный токен на один репозиторий только с `contents: write`, и только для задачи, которую этот воркер сейчас выполняет. Коммиты, PR и мержи на GitHub видны от имени `<имя-приложения>[bot]`. Права на `.github/workflows` у приложения нет, поэтому агент не сможет менять CI.

Рекомендую ещё включить защиту `main` (Settings → Rules → Rulesets → *Require a pull request before merging*): тогда даже с токеном на запись в `main` напрямую не запушить.

### 5. Воркеры (на каждом)

```bash
sudo useradd -m -s /bin/bash cluster && sudo usermod -aG docker cluster
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"
sudo git clone https://github.com/Ametas/mcp.git /opt/ai-cluster && sudo chown -R $USER /opt/ai-cluster && cd /opt/ai-cluster
cargo build --release -p cluster-worker && sudo install -m755 target/release/cluster-worker /usr/local/bin/
docker build -t ai-cluster-agent:latest docker/agent   # сначала добавь в Dockerfile тулчейн своего проекта
```

Проверь, что агент в образе ходит в модель:

```bash
docker run --rm -e DEEPSEEK_API_KEY=<ключ> ai-cluster-agent:latest opencode run --model deepseek/deepseek-chat "say hi"
```

Конфиги и запуск:

```bash
sudo mkdir -p /etc/ai-cluster /srv/ai-cluster/work && sudo chown cluster /srv/ai-cluster/work
sudo cp deploy/worker/worker.toml /etc/ai-cluster/        # name = "worker-01", master_url = "http://ai-master:8080"
sudo cp deploy/worker/worker.env.example /etc/ai-cluster/worker.env && sudo chmod 600 /etc/ai-cluster/worker.env
# в worker.env: CLUSTER_WORKER_TOKEN (тот же, что на мастере) и DEEPSEEK_API_KEY
sudo cp deploy/worker/cluster-worker.service /etc/systemd/system/ && sudo systemctl daemon-reload && sudo systemctl enable --now cluster-worker
```

Через 10–20 секунд воркер появится в админке как online.

### 6. Подключение Claude Code

Локально:

```bash
claude mcp add --transport http ai-cluster https://cluster.example.com/mcp \
  --header "Authorization: Bearer <CLUSTER_MCP_TOKEN>"
```

Облачные сессии не видят `claude mcp add` с твоего компьютера. Для них сервер описывается в `.mcp.json` репозитория (без токена):

```json
{ "mcpServers": { "ai-cluster": { "type": "http", "url": "https://cluster.example.com/mcp" } } }
```

Токен сохраняется в настройках облачного окружения как *network secret* для хоста `cluster.example.com` (Bearer), и прокси окружения сам подставляет его в запросы. Хост нужно разрешить в сетевых настройках окружения. Новая сессия подхватит оба изменения.

### Вход в админку

Мастер проверяет подпись Telegram (HMAC от токена бота) и возраст входа (не старше суток), затем ставит подписанную cookie `tg_session` (HttpOnly, Secure, SameSite=Lax) на `session_days`. ID сверяется с `allowed_ids` на каждом запросе: убрал ID и перезапустил мастер — доступ закрыт. Если тебя нет в списке, страница входа покажет твой ID. Без секции `[telegram]` админка спрашивает пароль `CLUSTER_ADMIN_PASSWORD` (HTTP basic auth).

## Безопасность

- Агент и репозиторий, с которым он работает, считаются недоверенными. Контейнер запускается с `--cap-drop ALL`, `no-new-privileges`, лимитами CPU, памяти и pids, под uid воркера. В контейнер монтируется только чекаут.
- Долгоживущих GitHub-токенов нет. Воркер получает токен на час, на один репозиторий и только `contents: write`, причём только для задачи, которую он сейчас выполняет. В контейнер агента токен не попадает: он передаётся git'у на хосте через переменные окружения, в `.git/config` не записывается и в командной строке не виден.
- Ключ GitHub App хранится только в базе мастера.
- Всё, что агент мог подложить в `.git`, на хосте не исполняется: хуки отключены (`core.hooksPath=/dev/null`, `--no-verify`), `.git/config` восстанавливается из копии, сделанной до запуска агента, а символические ссылки в его файлах не разыменовываются.
- Каталог `.cluster/` (промпт, HOME агента, отчёт) удаляется до коммита.
- Мержит только мастер и только по `merge_task`. Авто-мержа нет.
- Наружу через Caddy торчат только `/mcp` (bearer-токен) и админка (Telegram + подписанная cookie). API воркеров снаружи недоступен.
- Ключ модели (`DEEPSEEK_API_KEY`) пока лежит в окружении контейнера. Следующий шаг — LLM-прокси на воркере (см. ниже).

## Локальная разработка

```bash
cargo build && cargo test
```

Для проверки без Docker и GitHub у воркера есть `agent.isolation = "none"` (агент запускается прямо на хосте, **только для разработки**). Clone URL можно направить на локальный bare-репозиторий (`git.url = "file:///path/{repo}.git"`, `git.token_from_master = false`), а `github_api`/`github_web` мастера — на заглушку.

## Чего пока нет (следующие шаги)

- **LLM-прокси на воркере**: ключ модели остаётся вне контейнера, а прокси сам считает токены. Отсюда появятся бюджет и лимиты на задачу и на день.
- Учёт стоимости и токенов в админке.
- Ограничение исходящей сети контейнера (сейчас `bridge`).
- Роли агентов (reviewer, researcher) и отдельные промпты для них.
