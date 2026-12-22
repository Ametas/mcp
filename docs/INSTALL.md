# Установка ai-cluster

Пошагово: управляющий сервер, Caddy, GitHub, два воркера и подключение Claude Code. В примерах:

| Что | Значение в примерах |
|---|---|
| Управляющий сервер | `ai-master` (имя в Tailscale) |
| Рабочие серверы | `worker-01`, `worker-02` |
| Публичный домен мастера | `cluster.example.com` |

Подставь свои значения.

## 0. Что нужно заранее

- Три сервера с Docker (с плагином compose) и git.
- На мастере Caddy.
- DNS: A-запись `cluster.example.com` → публичный IP мастера.
- Ключ модели (например A-hub) — его добавишь в админке на шаге 7.
- Telegram, чтобы входить в админку.

## 0.1. Сеть Tailscale

Воркеры подключаются к мастеру по частной сети Tailscale, снаружи API воркеров не виден. Нужен аккаунт: вход через Google, GitHub или Microsoft на https://login.tailscale.com, сеть (tailnet) создаётся при первом входе. Для трёх серверов хватает бесплатного тарифа Personal (он для некоммерческого использования).

**Ключ для серверов.** В админке Tailscale: **Settings → Keys → Generate auth key**, отметь **Reusable** (один ключ на все три сервера). С ним серверы подключаются без браузера.

**Имена.** Имя сервера в tailnet — это адрес, по которому его находят остальные (MagicDNS включён по умолчанию). Дальше в конфигах используются именно эти имена:

| Сервер | Имя в tailnet | Где это имя используется |
|---|---|---|
| Мастер | `ai-master` | `master_url` у воркеров (`http://ai-master:8080`, порт = `MASTER_PORT`), `mcp_allowed_hosts` в `master.toml` |
| Воркер 1 | `worker-01` | для удобства совпадает с `name` в его `worker.toml` |
| Воркер 2 | `worker-02` | то же |

`name` в `worker.toml` — это имя воркера в админке и логах, к Tailscale оно не привязано. Но проще, когда они совпадают.

**На каждом сервере** (имя своё):

```bash
curl -fsSL https://tailscale.com/install.sh | sh
```

```bash
sudo tailscale up --authkey=tskey-auth-XXXX --hostname=ai-master
```

**Отключи истечение ключа.** В админке Tailscale: **Machines → ⋯ у каждого из трёх серверов → Disable key expiry**. Иначе примерно через полгода серверы выпадут из сети и потребуют повторного входа.

**Проверка.** С каждого воркера:

```bash
tailscale ping ai-master
```

Адрес мастера в tailnet (понадобится в `.env` как `TAILSCALE_IP`):

```bash
tailscale ip -4
```

**Порядок запуска после перезагрузки.** Мастер публикует порт на адресе Tailscale. Если Docker стартует раньше Tailscale, контейнер не сможет занять этот адрес. Сделай так, чтобы Docker ждал Tailscale (на мастере):

```bash
sudo mkdir -p /etc/systemd/system/docker.service.d && printf '[Unit]\nAfter=tailscaled.service\nWants=tailscaled.service\n' | sudo tee /etc/systemd/system/docker.service.d/tailscale.conf && sudo systemctl daemon-reload
```

## 1. Бот для входа в админку и уведомлений

1. В Telegram открой @BotFather → `/newbot`, придумай имя и сохрани **токен бота**.
2. Там же: `/setdomain` → выбери бота → `cluster.example.com`. Без этого кнопка входа покажет «Bot domain invalid».
3. Узнай свой Telegram ID, например у @userinfobot.

Этот же бот работает как чат-бот кластера. В `master.toml` в секции `[telegram]` включи `bot = true` (это значение по умолчанию). Открой бота в Telegram и отправь `/start` — он создаст одно живое сообщение со статусом кластера и будет обновлять его при изменениях. Уведомления о завершённых задачах приходят с кнопкой «Скрыть» и автоматически удаляются через час (время настраивается в админке, раздел «Отображение», 0 — не удалять). Бот также держит одно общее сообщение-напоминание о задачах, которые ждут решения дольше настроенного времени, и обновляет его при изменениях; оно исчезает, когда все задачи решены. Порог напоминания задаётся в админке, раздел «Отображение», поле «Напоминать о задачах без решения через, мин» (по умолчанию 30, 0 — выключить). Команду `/start` можно отправить в любой момент, чтобы пересоздать якорь. Вебхук для этого бота не устанавливай: бот сам опрашивает Telegram через `getUpdates`, и при установленном вебхуке получает ошибку 409.

## 2. Управляющий сервер

```bash
sudo git clone https://github.com/Ametas/mcp.git /opt/ai-cluster
cd /opt/ai-cluster/deploy/master
sudo cp env.example .env && sudo chmod 600 .env
sudo cp master.example.toml master.toml
```

Сгенерируй четыре случайных секрета, по одному запуску на каждый:

```bash
openssl rand -hex 32
```

Заполни `.env`:

```ini
TAILSCALE_IP=100.x.y.z            # вывод: tailscale ip -4 (на мастере)
POSTGRES_PASSWORD=<секрет 1>
CLUSTER_MCP_TOKEN=<секрет 2>      # с ним Claude Code ходит в /mcp
CLUSTER_WORKER_TOKEN=<секрет 3>   # тот же впишешь на обоих воркерах
TELEGRAM_BOT_TOKEN=<токен бота>
CLUSTER_SESSION_SECRET=<секрет 4>
CLUSTER_ADMIN_PASSWORD=           # пусто: вход через Telegram
```

В `master.toml` поменяй:

```toml
public_url = "https://cluster.example.com"
mcp_allowed_hosts = ["cluster.example.com", "ai-master"]

agent_token_budget_m = 10        # остановить агента после стольких млн токенов (0 — без лимита)

[telegram]
bot_username = "имя_бота_без_@"
allowed_ids = [123456789]         # твой Telegram ID
```

Запусти (первая сборка займёт несколько минут):

```bash
sudo docker compose up -d --build
```

Проверка, ожидается `ok`:

```bash
curl -s http://127.0.0.1:8080/healthz   # или твой MASTER_PORT
```

Если не отвечает, смотри логи:

```bash
sudo docker compose logs -f master
```

Порт 8080 открыт только на Tailscale-адресе и на `127.0.0.1` (для Caddy), из интернета напрямую он недоступен. Если 8080 на сервере занят, задай в `.env` другой, например `MASTER_PORT=8100`, и укажи этот же порт в Caddy (`reverse_proxy 127.0.0.1:8100`) и в `master_url` воркеров. `listen` в `master.toml` не трогай: это порт внутри контейнера.

## 3. Caddy

Добавь в свой Caddyfile блок из [`deploy/master/Caddyfile.example`](../deploy/master/Caddyfile.example) и замени в нём `cluster.example.com` на свой домен. Если каталога `/var/log/caddy` нет, поменяй путь лога или удали блок `log`.

```bash
sudo caddy validate --config /etc/caddy/Caddyfile
sudo systemctl reload caddy
```

Проверка снаружи:

```bash
curl -s -o /dev/null -w "%{http_code}\n" -X POST https://cluster.example.com/mcp               # 401
curl -s -o /dev/null -w "%{http_code}\n" -X POST https://cluster.example.com/api/worker/claim  # 404
curl -s -o /dev/null -w "%{http_code} %{redirect_url}\n" https://cluster.example.com/          # 303 …/login
```

Если DNS домена проксирует Cloudflare (оранжевое облако), он обрывает запросы через 100 секунд. Claude Code это не мешает: `wait_tasks` для него работает как фоновая MCP-задача и опрашивается короткими запросами. Но клиентам без поддержки MCP Tasks блокирующий `wait_tasks` держит запрос до `max_wait_sec` (240 с): для них поставь `max_wait_sec = 90` или сделай запись DNS-only (серое облако). Ещё Cloudflare может отсекать запросы с «небраузерным» User-Agent (ошибка 1010): Claude Code и curl проходят, скрипты на Python — нет.

## 4. Вход в админку

Открой `https://cluster.example.com` и нажми «Log in with Telegram». Если твоего ID нет в `allowed_ids`, страница покажет его. Добавь ID в `master.toml` и перезапусти мастер:

```bash
sudo docker compose restart master
```

## 5. GitHub

Токены GitHub создавать не нужно, всё делается кнопками в админке, блок **GitHub**.

1. **Название приложения**: любое уникальное на всём GitHub, например `ai-cluster-<твой-ник>`.
2. **Организация**: пусто, если репозитории в личном аккаунте; логин организации, если в ней. Для организации нужны права её владельца.
3. Нажми **«Подключить GitHub»**. GitHub покажет создаваемое приложение (права: Contents и Pull requests на запись, Metadata на чтение, Checks, Commit statuses и Actions на чтение), подтверди **Create GitHub App**.
4. Сразу откроется установка: выбери **Only select repositories**, отметь репозитории для агентов и нажми **Install**.
5. Вернёшься в админку и увидишь там приложение и список репозиториев.

Если приложение уже создано раньше, добавь ему чтение CI: GitHub → Settings → Developer settings → GitHub Apps → приложение → **Permissions & events** → **Repository permissions**: Actions: **Read-only**, Checks: **Read-only**, Commit statuses: **Read-only** → **Save changes**. Затем владелец установки принимает новые права на странице установки (GitHub покажет баннер и пришлёт письмо). Без этих прав статус CI будет «неизвестно».

Изменить набор репозиториев потом можно кнопкой **«Выбрать репозитории»** (или ссылкой «настроить»). Изменения подхватываются в течение минуты.

**Рекомендую** в каждом репозитории агентов защитить `main`: Settings → Rules → Rulesets → New branch ruleset → цель `main` → *Require a pull request before merging*. Тогда напрямую в `main` не запушит никто, а мерж PR через мастер будет работать.

## 6. Воркеры (на каждом из двух)

Пользователь, от которого работает воркер:

```bash
sudo useradd -m -s /bin/bash cluster && sudo usermod -aG docker cluster
```

Rust для сборки:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"
sudo apt-get install -y build-essential git
```

Код и бинарник:

```bash
sudo git clone https://github.com/Ametas/mcp.git /opt/ai-cluster && sudo chown -R $USER /opt/ai-cluster
cd /opt/ai-cluster
cargo build --release -p cluster-worker
sudo install -m755 target/release/cluster-worker /usr/local/bin/
```

Образы агентов собирать руками не нужно: воркер делает это сам (шаг 7). Базовый образ с OpenCode, git, Node и Python вшит в бинарник воркера, а образ каждой песочницы — это базовый образ плюс её скрипт установки. В базовом образе есть и headless Chromium с Playwright: агент открывает страницы командой `ui-check` и сам видит ошибки, выезды за экран и перекрытые кнопки. В песочницах с готовым образом (поле «Образ») браузера нет, если его нет в самом образе.

Конфиги:

```bash
sudo mkdir -p /etc/ai-cluster /srv/ai-cluster/work && sudo chown cluster /srv/ai-cluster/work
sudo cp deploy/worker/worker.toml /etc/ai-cluster/
sudo cp deploy/worker/worker.env.example /etc/ai-cluster/worker.env && sudo chmod 600 /etc/ai-cluster/worker.env
```

В `/etc/ai-cluster/worker.toml`:

```toml
name = "worker-01"                     # на втором: worker-02
master_url = "http://ai-master:8080"
slots = 2                              # сколько агентов параллельно на этом сервере
```

В `/etc/ai-cluster/worker.env`:

```ini
CLUSTER_WORKER_TOKEN=<секрет 3 с мастера>
```

Ни токен GitHub, ни ключи моделей воркеру не нужны: на каждую задачу мастер выдаёт их сам.

Запуск:

```bash
sudo cp deploy/worker/cluster-worker.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now cluster-worker
sudo journalctl -u cluster-worker -f
```

Через 10–20 секунд воркер появится в админке со статусом online.

**Ресурсы агентов решает мастер.** Память и CPU агента задаются в песочнице (админка → песочницы: «Память агента», «CPU агента»), и менять их можно без перезапуска воркеров. Воркер сообщает мастеру, сколько памяти может отдать агентам: RAM сервера минус `reserve_mb` из `worker.toml` (по умолчанию 2048 МБ для системы и Docker). Мастер отдаёт воркеру задачу, только если память её песочницы помещается в то, что осталось после уже запущенных агентов. Пример: сервер 8 ГБ, резерв 2 ГБ, под агентов 6 ГБ — это две задачи Rust по 3 ГБ, или одна Rust и три по 1 ГБ. `slots` теперь лишь верхняя граница числа агентов.

Пока памяти не хватает, задача ждёт. Задачи одной песочницы идут строго по очереди, но задача лёгкой песочницы может обогнать тяжёлую, если влезает, а тяжёлая — нет.

`cpu_shares = 256` даёт агентам низкий приоритет: пока сервер свободен, агент использует до своих CPU, а под нагрузкой процессор первыми получают остальные процессы сервера. `oom_score_adj = 500` — если память всё-таки кончится, ядро убьёт контейнер агента, а не процессы самого сервера. Больше CPU — быстрее сборка, но cargo запускает больше параллельных rustc и берёт больше памяти: поднимай CPU песочницы вместе с её памятью.

## 7. Ключи моделей и песочницы

### Воркер пред-ревью

Пред-ревью выполняется отдельным воркером с ролью `reviewer` на master-сервере
или рядом с ним. Установите `cluster-worker` и его systemd-сервис по шагу 6. Если
на сервере уже работает coder, используйте отдельный unit, файл конфигурации,
уникальное имя и свою рабочую папку для reviewer. В верхнем уровне его `worker.toml`:

```toml
name = "reviewer-master"
master_url = "http://<TAILSCALE_IP мастера>:<MASTER_PORT>"   # тот же адрес, что у остальных воркеров
role = "reviewer"
slots = 1
reserve_mb = 5000          # пример для 8 ГБ, из которых 3–4 заняты мастером, Postgres и прочим
workspace_dir = "/srv/ai-cluster/reviews"
```

`master_url` — тот же адрес, что у воркеров: docker-compose мастера слушает на
`TAILSCALE_IP`, а не на `127.0.0.1`. Создайте рабочую папку с владельцем `cluster`.
`reserve_mb` — сколько памяти оставить серверу: бюджет ревьюера = RAM − `reserve_mb`,
и он должен вмещать память одного ревью. У пред-ревью два режима: «Встроенный» —
модель читает код без контейнера и резервирует всего 128 МБ, «OpenCode в контейнере» —
полный агент, которому по умолчанию нужно 1536 МБ и 1 CPU. Ревьюер не собирает проект
и не гоняет тесты (это уже сделала проверка у кодера). Во встроенном режиме память
больше не ограничивает число ревью, поэтому `slots` в `worker.toml` ревьюера можно
поднять до 6. Когда воркер появится онлайн в админке,
откройте «Проверки задач» → «Пред-ревью» → «Настроить» и выберите модель из включённого ключа. По умолчанию
на ревью выделено 1536 МБ и 1 CPU, 20 минут на ожидание свободного ревьюера и 20 минут на сам прогон, максимум —
две автоматические доработки по замечаниям ревьюера. `submit_task(review: false)`
отключает этот этап для отдельной задачи.
Команды для master-сервера (имена не пересекаются с обычным воркером, если он тоже
стоит на этом сервере):

```bash
id cluster || sudo useradd -m -s /bin/bash cluster
sudo usermod -aG docker cluster
sudo mkdir -p /etc/ai-cluster /srv/ai-cluster/reviews && sudo chown cluster /srv/ai-cluster/reviews
sudo cp /opt/ai-cluster/deploy/worker/worker.toml /etc/ai-cluster/reviewer.toml
sudo cp /opt/ai-cluster/deploy/worker/worker.env.example /etc/ai-cluster/reviewer.env && sudo chmod 600 /etc/ai-cluster/reviewer.env
sed -e 's|Description=AI cluster worker|Description=AI cluster reviewer|' \
    -e 's|/etc/ai-cluster/worker.env|/etc/ai-cluster/reviewer.env|' \
    -e 's|/etc/ai-cluster/worker.toml|/etc/ai-cluster/reviewer.toml|' \
    /opt/ai-cluster/deploy/worker/cluster-worker.service | sudo tee /etc/systemd/system/cluster-reviewer.service
```

В `/etc/ai-cluster/reviewer.toml` — настройки выше, в `/etc/ai-cluster/reviewer.env` —
`CLUSTER_WORKER_TOKEN` (тот же секрет, что у воркеров). Бинарник `cluster-worker` тот же
(собрать по шагу 6 или скопировать с воркера в `/usr/local/bin/`). Запуск:

```bash
sudo systemctl daemon-reload && sudo systemctl enable --now cluster-reviewer
sudo journalctl -u cluster-reviewer -f
```

Такой воркер использует Docker, получает только read-only GitHub token и не
может брать обычные задачи. Для coder-воркеров роль по умолчанию — `coder`.

Всё в админке.

**Ключи моделей → «+ ключ».** Для A-hub:

| Поле | Значение |
|---|---|
| Имя | `ahub-1` (любое) |
| Base URL | `https://aethel-store.com/v1` |
| Ключ | `sk-ahub-…` |
| Модели | `deepseek-v4.1-flash-1214-uncensored` (ключ A-hub работает только со своей моделью) |
| Одновременных запросов | `4` (лимит A-hub для DeepSeek) |
| Цена входа / выхода за 1M | стоимость пакета ÷ объём, например 303 ₽ / 100M = `3.03` |
| Контекст / макс. ответ | `128000` / `65536` |

**Формат API** ключа зависит от провайдера: `OpenAI chat completions` (запросы на `<Base URL>/chat/completions`, большинство реселлеров, в том числе A-hub), `Anthropic messages` (Base URL как для Claude Code, без `/v1`: воркер сам обращается к `<Base URL>/v1/messages` и передаёт ключ и в `x-api-key`, и в `Authorization: Bearer`) или `OpenAI responses` (`<Base URL>/responses`). Пример: у crassus нет chat completions, только `https://crassusmarket.xyz` в формате Anthropic и `https://crassusmarket.xyz/v1` в формате responses — если выбрать chat completions, агент получит `404 page not found`.

Ключей на одну модель можно добавить несколько: слоты складываются, задачи распределяются по свободным ключам. Валюта цен задаётся в `master.toml`: `currency = "₽"` (по умолчанию `$`).

**Песочницы → «+ песочница».**

| Поле | Что это |
|---|---|
| Имя, описание | например `rust`, «Rust + cargo» |
| Скрипт установки | bash, выполняется от root при сборке образа: ставит тулчейн проекта. Как setup script облачного окружения |
| Инструкции для агента | как собирать, как тестировать, что нельзя. Попадают в промпт агента разделом Environment |
| Готовый образ | необязательно: свой образ вместо скрипта (например из реестра), тогда скрипт не используется |
| Модели, модель по умолчанию | какие модели можно выбрать для задач в этой песочнице |

Пример скрипта для Rust:

```bash
apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev
export RUSTUP_HOME=/tmp/rustup CARGO_HOME=/tmp/cargo
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal -c clippy,rustfmt
# Тулчейн целиком в /usr/local: агент работает не от root, а его HOME каждый раз новый.
TC=$(ls -d /tmp/rustup/toolchains/*) && cp -a "$TC"/bin/. /usr/local/bin/ && cp -a "$TC"/lib/. /usr/local/lib/
rm -rf /tmp/rustup /tmp/cargo
```

Для самого этого репозитория добавь в `apt-get install` ещё `postgresql`: тогда `scripts/test-db.sh` поднимет временную базу в контейнере агента, и тесты с базой пройдут до ревью. Без Postgres скрипт их пропускает.

Как собираются образы. Когда песочница создана или её скрипт изменён, мастер сообщает об этом воркерам в ответ на heartbeat, и каждый воркер собирает образ в фоне (по одной сборке за раз). Состояние видно в админке в колонке «Сборка»: ✓ готово, ⏳ собирается (сколько уже идёт, последняя строка вывода — во всплывающей подсказке), ✗ ошибка (лог сборки во всплывающей подсказке). У готового образа и у ошибки в подсказке видно, сколько шла сборка. Образы кэшируются по хэшу скрипта: пока он не меняется, пересборки нет. Если задача пришла раньше, чем образ готов, она подождёт сборку. Если сборка упала, задача завершится с логом сборки, агент не запустится и токены не потратит.

Лог сборки пишется на воркере построчно, его можно смотреть по ходу:

```bash
tail -f <workspace_dir>/.images/logs/<hash>.log
```

У базового образа агента лог лежит в `<workspace_dir>/.images/logs/base-<base hash>.log`. `<hash>` — часть после `:` в теге образа (`ai-cluster-sandbox-<имя>:<hash>`), его же видно в `journalctl -u cluster-worker`: там есть строки о начале и конце каждой сборки с длительностью в секундах. Новая сборка того же образа обнуляет файл.

После сборки воркер проверяет, какие инструменты есть в образе (git, node, python3, cargo, go, java…), и передаёт агенту этот список вместе с инструкциями песочницы.

**Кэши инструментов** (`cargo`, `go` и `gomod`, `npm`, `pip`) воркер хранит у себя, а не в рабочей папке задачи: `<workspace_dir>/.cache/<репозиторий>/<имя>` на сервере воркера, в контейнере — `/cache/<имя>`. Кэш свой у каждого репозитория (`owner/name` → `owner__name`), поэтому задачи одного репозитория никогда не делят его с задачами другого. Зависимости при этом не скачиваются заново на каждой задаче. Набор кэшей задаётся в `worker.toml` в таблице `[agent.caches]` (имя кэша → переменная окружения); `caches = {}` кэши отключает.

**Веб-поиск агента.** OpenCode получает инструменты `websearch` и `webfetch`, чтобы агент сверялся с документацией внешних API, а не полагался на память. В `worker.toml`, в секции `[agent]`: `websearch = "parallel"` (по умолчанию, поиск parallel.ai без ключа), `"exa"` (бесплатный лимит Exa, быстро упирается в rate limit) или `"off"` (поиск и загрузка страниц выключены). Поисковые запросы агента уходят этому сервису, поэтому для закрытых проектов ставь `"off"`.

**Кэши сборки по слотам** (`[agent.slot_caches]`, по умолчанию `target = "CARGO_TARGET_DIR"`) воркер хранит отдельно для каждого слота и репозитория: `<workspace_dir>/.cache/<репозиторий>/slot-<N>/<имя>` на сервере, в контейнере — `/cache/slot/<имя>`. Слот выдаётся задаче на всё время выполнения (агент и verify), поэтому сборки инкрементальны, а параллельные задачи не делят один `target/`; ревьюеры такие кэши не получают. Если кэш слота больше `slot_cache_max_gb` ГБ (по умолчанию 15, `0` — без ограничения), воркер перед запуском удаляет его и создаёт пустой.

Как работает очередь. Задача ставится в песочницу с одной из её моделей. Когда воркер свободен, мастер отдаёт ему первую по порядку (приоритет, потом время постановки) задачу, для модели которой есть ключ со свободным слотом. Пока все ключи модели заняты, её задачи ждут, а задачи на другие модели идут дальше. Внутри одной модели порядок не нарушается. Ключ выдаётся воркеру только на время прогона и передаётся агенту через переменную окружения, в файлы не пишется.

Если песочниц нет совсем, задачи идут на агента из `worker.toml` (модель и ключ из конфига воркера), как раньше.

## 8. Подключение Claude Code

На своём компьютере:

```bash
claude mcp add --transport http ai-cluster https://cluster.example.com/mcp \
  --header "Authorization: Bearer <CLUSTER_MCP_TOKEN>"
```

В Claude Code выполни `/mcp`: сервер `ai-cluster` должен быть connected. Оркестратор начинает сессию с инструмента `guide` — это `docs/orchestrator/ORCHESTRATOR.md`, вшитый в мастер.

**Облачные сессии** Claude Code (claude.ai/code) не видят `claude mcp add` с твоего компьютера. Для них:

1. Положи в корень репозитория, с которым работаешь, файл `.mcp.json` (без токена):

   ```json
   { "mcpServers": { "ai-cluster": { "type": "http", "url": "https://cluster.example.com/mcp" } } }
   ```

2. В настройках облачного окружения (меню окружения в заголовке сессии → Edit) добавь *network secret* для хоста `cluster.example.com`: тип Bearer, значение — `CLUSTER_MCP_TOKEN`. Прокси окружения сам подставит его в запросы.
3. Если сеть окружения ограничена, добавь `cluster.example.com` в разрешённые хосты.
4. Начни новую сессию.

### Подключение Codex

На своём компьютере, в шелле, где экспортирован `CLUSTER_MCP_TOKEN`:

```bash
export CLUSTER_MCP_TOKEN=<секрет 2>
codex mcp add ai-cluster --url https://cluster.example.com/mcp \
  --bearer-token-env-var CLUSTER_MCP_TOKEN
```

То же самое в `~/.codex/config.toml`:

```toml
[mcp_servers.ai-cluster]
url = "https://cluster.example.com/mcp"
bearer_token_env_var = "CLUSTER_MCP_TOKEN"
tool_timeout_sec = 300   # должен быть больше max_wait_sec
startup_timeout_sec = 20
```

Токен `CLUSTER_MCP_TOKEN` должен быть экспортирован в том шелле, из которого запускается Codex. Проверь подключение командой `codex mcp list`. У Codex нет MCP Tasks, поэтому он ждёт задачи повторными блокирующими вызовами `wait_tasks`, а не фоновыми MCP-задачами.

## 9. Первая задача

Попроси Claude: «через ai-cluster добавь в <репозиторий> эндпоинт /health». Он вызовет `list_repos` и `list_sandboxes`, поставит задачу с критериями и `verify_cmd`, дождётся агента, посмотрит отчёт и дифф и либо смержит, либо вернёт на доработку. Ход работы виден в админке.

## Если что-то не так

| Симптом | Что проверить |
|---|---|
| После перезагрузки мастер не стартует, в логах `cannot assign requested address` | Docker поднялся раньше Tailscale: см. «Порядок запуска» в шаге 0.1 |
| Воркер offline в админке | `master_url` в `worker.toml`; `tailscale ping ai-master` с воркера; совпадает ли `CLUSTER_WORKER_TOKEN`; `journalctl -u cluster-worker` |
| Вместо кнопки Telegram «Bot domain invalid» | `/setdomain` в @BotFather должен совпадать с доменом |
| «Username invalid» на странице входа | `bot_username` в `master.toml` без `@` и с точным именем бота |
| «Не задан public_url» при подключении GitHub | впиши `public_url` в `master.toml`, перезапусти мастер |
| GitHub при создании приложения: name already taken | имя приложения уникально на всём GitHub, выбери другое |
| `submit_task`: «нет доступа к owner/repo» | репозиторий не отмечен в установке: «Выбрать репозитории» в админке |
| `submit_task`: «для модели … нет ни одного включённого ключа» | добавь или включи ключ с этой моделью в админке |
| Задача висит в очереди, воркеры свободны | все ключи её модели заняты (видно в `list_sandboxes` и в блоке «Песочницы») или выключены |
| Песочница с ✗ в колонке «Сборка» | наведи на ✗, там лог сборки. Исправь скрипт и сохрани: образ пересоберётся |
| Сборка песочницы идёт долго, непонятно что с ней | `tail -f <workspace_dir>/.images/logs/<hash>.log` (у базового образа — `.../.images/logs/base-<base hash>.log`); `<hash>` — часть после `:` в теге образа, он же в `journalctl -u cluster-worker` |
| Задача `failed` с `git token: HTTP 403` | задачу успели отменить или переназначить; если нет — смотри логи мастера |
| `wait_tasks` обрывается через ~100 с | Cloudflare-прокси перед доменом, см. шаг 3 |
| `/mcp` отвечает 403 «Host header is not allowed» | добавь домен (или Tailscale-имя, по которому подключаешься) в `mcp_allowed_hosts` |

Логи мастера:

```bash
cd /opt/ai-cluster/deploy/master && sudo docker compose logs -f master
```

## Обновление

`.env` и `master.toml` — твои файлы, git их не отслеживает, поэтому `git pull` их не трогает. Новые настройки появляются в `master.example.toml` и `env.example`.

Мастер:

```bash
cd /opt/ai-cluster && sudo git pull && cd deploy/master && sudo docker compose up -d --build
```

Воркер:

```bash
cd /opt/ai-cluster && git pull && cargo build --release -p cluster-worker && sudo install -m755 target/release/cluster-worker /usr/local/bin/ && sudo systemctl restart cluster-worker
```

Воркер пред-ревью на сервере мастера (после обновления мастера, из того же `/opt/ai-cluster`;
`-j2` и `nice` — чтобы сборка не отняла память и CPU у мастера):

```bash
cd /opt/ai-cluster && sudo git pull && sudo chown -R $USER /opt/ai-cluster && nice cargo build --release -j2 -p cluster-worker && sudo install -m755 target/release/cluster-worker /usr/local/bin/ && sudo systemctl restart cluster-reviewer
```

Миграции базы мастер применяет сам при старте. Задачи, которые выполнялись на перезапущенном воркере, вернутся в очередь примерно через 90 секунд.
