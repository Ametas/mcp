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

Нужно 3 сервера в одной сети Tailscale. Наружу ничего не открывается.

### Управляющий сервер

```bash
cd deploy/master
cp env.example .env           # заполнить: TAILSCALE_IP, токены (openssl rand -hex 32), GITHUB_TOKEN
vim master.toml               # repos, default_repo
docker compose up -d --build
```

`GITHUB_TOKEN` мастера: fine-grained token на репозитории агентов с правами **Pull requests: read/write** и **Contents: read/write** (нужно для merge и удаления веток).

Админка доступна по `http://<master>:8080/`: логин любой, пароль `CLUSTER_ADMIN_PASSWORD`.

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

### Подключение Claude Code

```bash
claude mcp add --transport http ai-cluster http://<master>:8080/mcp \
  --header "Authorization: Bearer <CLUSTER_MCP_TOKEN>"
```

Так работает из локального Claude Code, если компьютер в tailnet. Облачные сессии Claude Code в tailnet не попадают: для них `/mcp` нужно опубликовать по HTTPS (например, Tailscale Funnel или reverse proxy). Токен проверяется в любом случае, а в `mcp_allowed_hosts` стоит указать публичное имя.

## Безопасность

- Агент и репозиторий, с которым он работает, считаются недоверенными. Контейнер запускается с `--cap-drop ALL`, `no-new-privileges`, лимитами CPU, памяти и pids, под uid воркера. В контейнер монтируется только чекаут.
- Git-токен в контейнер не попадает: он передаётся git'у на хосте через переменные окружения, в `.git/config` не записывается и в командной строке не виден.
- Всё, что агент мог подложить в `.git`, на хосте не исполняется: хуки отключены (`core.hooksPath=/dev/null`, `--no-verify`), `.git/config` восстанавливается из копии, сделанной до запуска агента, а символические ссылки в его файлах не разыменовываются.
- Каталог `.cluster/` (промпт, HOME агента, отчёт) удаляется до коммита.
- Мержит только мастер и только по `merge_task`. Авто-мержа нет.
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
