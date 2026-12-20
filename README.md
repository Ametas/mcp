# ai-cluster

Слой, через который Claude Code раздаёт задачи на реализацию агентам на рабочих серверах, проверяет результат и сам решает, мержить ли.

```
Claude Code ──MCP (HTTP + токен)──▶ cluster-master ◀──HTTP (воркеры подключаются сами)── cluster-worker ×2
                                     │  PostgreSQL                                          │  Docker: OpenCode + DeepSeek
                                     │  веб-админка                                         │  git clone / push ветки
                                     └─ GitHub API: открыть PR, комментарий, merge          └─ проверка (verify_cmd)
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

Нужно 3 сервера в одной сети Tailscale. Наружу открыты только `/mcp` (с токеном) и админка (вход через Telegram), обе через Caddy на мастере. Воркеры общаются с мастером внутри tailnet.

### Управляющий сервер

```bash
cd deploy/master
cp env.example .env           # заполнить: TAILSCALE_IP, токены (openssl rand -hex 32), GITHUB_TOKEN
vim master.toml               # repos, default_repo
docker compose up -d --build
```

`GITHUB_TOKEN` мастера: fine-grained token на репозитории агентов с правами **Pull requests: read/write** и **Contents: read/write** (нужно для merge и удаления веток).

Админка доступна по `https://cluster.example.com/` (вход через Telegram, см. ниже).

### Рабочие серверы (на каждом)

```bash
# на машине со сборкой
cargo build --release -p cluster-worker
docker build -t ai-cluster-agent:latest docker/agent
```

```bash
# на воркере: Docker, git, пользователь cluster в группе docker
sudo install -m755 cluster-worker /usr/local/bin/
sudo mkdir -p /etc/ai-cluster /srv/ai-cluster/work && sudo chown cluster /srv/ai-cluster/work
sudo cp deploy/worker/worker.toml /etc/ai-cluster/          # поменять name и master_url
sudo cp deploy/worker/worker.env.example /etc/ai-cluster/worker.env && sudo chmod 600 /etc/ai-cluster/worker.env
sudo cp deploy/worker/cluster-worker.service /etc/systemd/system/
sudo systemctl enable --now cluster-worker
```

`GITHUB_TOKEN` воркера: только **Contents: read/write**, этого хватает на clone и push веток. Чтобы воркер физически не мог запушить в `main`, включи на GitHub защиту ветки *Require a pull request before merging*. Мерж через PR, который делает мастер, при этом работает.

Образ агента (`docker/agent`) должен содержать тулчейн твоего проекта, потому что `verify_cmd` выполняется в нём же.

### Публикация через Caddy

Наружу по HTTPS через Caddy на мастере выходят `/mcp` (с bearer-токеном) и админка (со входом через Telegram). API воркеров (`/api/worker/*`) Caddy не проксирует: воркеры ходят к мастеру напрямую через tailnet.

1. Добавь в Caddyfile блок из [`deploy/master/Caddyfile.example`](deploy/master/Caddyfile.example), заменив `cluster.example.com` на свой поддомен, и выполни `caddy reload`. Compose уже публикует мастер на `127.0.0.1:8080` для Caddy.
2. В `master.toml` впиши тот же поддомен в `mcp_allowed_hosts`.
3. Проверка: `https://cluster.example.com/mcp` без токена должен вернуть `401`, `https://cluster.example.com/api/worker/claim` — `404`, а `https://cluster.example.com/` — перенаправить на `/login`.

Если DNS домена проксирует Cloudflare (оранжевое облако), запрос там обрывается через 100 с: поставь `max_wait_sec = 90` или сделай запись DNS-only.

### Вход в админку через Telegram

1. В @BotFather создай бота (`/newbot`) и привяжи к нему домен: `/setdomain` → `cluster.example.com`.
2. В `.env` впиши `TELEGRAM_BOT_TOKEN` и `CLUSTER_SESSION_SECRET` (`openssl rand -hex 32`).
3. В `master.toml` заполни секцию `[telegram]`: `bot_username` и `allowed_ids`. Свой ID можно не искать: зайди на `/login`, и если тебя нет в списке, страница покажет твой Telegram ID.

Мастер проверяет подпись Telegram (HMAC от токена бота) и возраст входа (не старше суток), затем ставит подписанную cookie `tg_session` (HttpOnly, Secure, SameSite=Lax) на `session_days`. ID сверяется со списком на каждом запросе: убрал ID из `allowed_ids` и перезапустил мастер — доступ закрыт. Если секции `[telegram]` нет, админка спрашивает пароль `CLUSTER_ADMIN_PASSWORD` (HTTP basic auth).

### Подключение Claude Code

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

## Безопасность

- Агент и репозиторий, с которым он работает, считаются недоверенными. Контейнер запускается с `--cap-drop ALL`, `no-new-privileges`, лимитами CPU, памяти и pids, под uid воркера. В контейнер монтируется только чекаут.
- Git-токен в контейнер не попадает: он передаётся git'у на хосте через переменные окружения, в `.git/config` не записывается и в командной строке не виден.
- Всё, что агент мог подложить в `.git`, на хосте не исполняется: хуки отключены (`core.hooksPath=/dev/null`, `--no-verify`), `.git/config` восстанавливается из копии, сделанной до запуска агента, а символические ссылки в его файлах не разыменовываются.
- Каталог `.cluster/` (промпт, HOME агента, отчёт) удаляется до коммита.
- Мержит только мастер и только по `merge_task`. Авто-мержа нет.
- Наружу через Caddy торчат только `/mcp` (bearer-токен) и админка (Telegram + подписанная cookie). API воркеров снаружи недоступен.
- Ключ модели (`DEEPSEEK_API_KEY`) пока лежит в окружении контейнера. Следующий шаг — LLM-прокси на воркере (см. ниже).

## Локальная разработка

```bash
cargo build && cargo test
```

Для проверки без Docker и GitHub у воркера есть `agent.isolation = "none"` (агент запускается прямо на хосте, **только для разработки**). Clone URL можно направить на локальный bare-репозиторий (`git.url = "file:///path/{repo}.git"`), а `github_api` мастера — на заглушку.

## Чего пока нет (следующие шаги)

- **LLM-прокси на воркере**: ключ модели остаётся вне контейнера, а прокси сам считает токены. Отсюда появятся бюджет и лимиты на задачу и на день.
- Учёт стоимости и токенов в админке.
- Ограничение исходящей сети контейнера (сейчас `bridge`).
- Роли агентов (reviewer, researcher) и отдельные промпты для них.
