# Провайдерный интерфейс источников сессий: дизайн и план миграции

- Дата: 2026-12-07. Статус: дизайн, принят. Реализация — отдельное усилие.
- База: main `f71d98b`. Все ссылки `path:line` — по этому коммиту, только прод-код (до `mod tests`).
- Сборка и тесты при подготовке спеки не запускались. Замеры — из [10](../wayfinder/tickets/10-perf-guardrail.md), Grok — из [02](../wayfinder/tickets/02-grok-format.md) и [07](../wayfinder/tickets/07-paper-fit.md).

## 1. Цель и критерий готовности

Сегодня знание о провайдерах размазано по ядру. PR #1 (Opencode) тронул 19 файлов. Строк с `SessionProvider`/`SessionSource` в проде 122 в 14 файлах, в июле было 97 в 10 ([01](../wayfinder/tickets/01-inventory.md)). Провайдер выводят из пути заново в рендере, фильтре, сервере и CLI, а не хранят. Цель — trait `Provider`, за которым прячется всё, чем Claude Code CLI, Claude Desktop, Codex, Opencode и следующий харнес отличаются друг от друга, и план переезда нынешнего кода на него без регрессий вывода и скорости.

**Критерий готовности.** Новый провайдер — это:
1. один модуль `src/provider/<name>.rs` (или каталог);
2. две строки в `src/provider/registry.rs`: `#[path = "<name>.rs"] mod <name>;` и `<name>::ID,` в `PROVIDERS` (почему `#[path]` — раздел 4.1);
3. фикстуры в настоящей раскладке харнеса, файл ожиданий контрактного теста рядом с ними и строка в golden-матрице способностей (всё в `tests/`);
4. цвет бейджа — внутри модуля, в `Descriptor`.

Других файлов в `src/` новый провайдер не правит. Документация (`README.md`, `SKILL.md`, `CLAUDE.md`, `CHANGELOG.md`) обновляется, но это не код. Первый провайдер, подключаемый по этому правилу, — Grok Build (раздел 8).

Вне скоупа: динамическая загрузка плагинов (провайдеры compiled-in), облачные и API-источники сессий, Cursor (с 2026-11-30 это Grok Build), сам рефакторинг.

## 2. Что решено и где

Трекер `docs/wayfinder/` локальный и в git не попадает. Ссылки ниже — для автора; всё, от чего зависит реализация, перенесено в эту спеку.

- [01 Инвентаризация](../wayfinder/tickets/01-inventory.md) — 13+ способностей и все точки ветвления на main; ~60% кода PR #1 уже модульно, остальное — 8 hook-точек и UI. Общий IR (`SessionRecord`, `ContentBlock`, `SessionDag`) готов и в trait не входит.
- [02 Формат Grok](../wayfinder/tickets/02-grok-format.md) — каталог на сессию в `~/.grok/sessions/<url-encoded-cwd>/<uuid7>/`; контент — `updates.jsonl`, метаданные — `summary.json`; resume — `grok --resume <uuid>` из любой cwd; FTS-индекс Grok не использовать.
- [03 Формат Cursor](../wayfinder/tickets/03-cursor-format.md) — снят с карты: Cursor стал Grok Build. Только справка.
- [04 Ось Desktop](../wayfinder/tickets/04-desktop-axis.md) — Desktop — четвёртый провайдер; `SessionSource` удаляется целиком; `family()` нет; контракт CLI чистится без deprecation; бейдж — только ярлык, у Desktop свой цвет.
- [05 Поверхность trait-а](../wayfinder/tickets/05-trait-surface.md) — один object-safe trait, 5 обязательных методов, остальное default; `Descriptor` + `Caps`; корни с глобами и владельцем; `OpCtx` на операцию; `ResumePlan` как данные; `latest_chain`; `Env` с `var(name)`.
- [06 Диспетчеризация](../wayfinder/tickets/06-dispatch.md) — `ProviderId`-ручка без enum-а; статический срез `PROVIDERS`; провайдер фиксируется при рождении строки; wire — аддитивное поле без подъёма версии; мост `legacy()` на время миграции.
- [07 Примерка Grok](../wayfinder/tickets/07-paper-fit.md) — Grok ложится без новых обязательных методов; добавлен default `list_row`; правило 9 поправлено; найдено 7 протечек.
- [09 Бенчмарк из ветки](../wayfinder/tickets/09-bench-archaeology.md) — харнес `bench-query` в ветке `indexed-search-migration`, eval-сет утрачен; пригодны формат отчёта, категории запросов и паттерн parity-теста.
- [10 Перф-гейт](../wayfinder/tickets/10-perf-guardrail.md) — три слоя: идентичность вывода, A/B таймингов локально, счётчики-инварианты в `cargo test`.

Решения, принятые при сборке спеки, — в разделе 10.2.

## 3. Интерфейс провайдера

### 3.1. Набросок

```rust
// ===== src/provider/mod.rs — ядро. Имён провайдеров здесь нет. =====

/// Статика провайдера. Читается без IO, в том числе из рендера.
pub struct Descriptor {
    pub name: &'static str,            // контракт CLI JSON, pick, wire: "Claude" | "ClaudeDesktop" | "Codex" | "Opencode" | "Grok"
    pub display_name: &'static str,    // "Claude Code", "Claude Desktop", "Grok Build": промпт Ctrl+G, хинты, ошибки
    pub badge: &'static str,           // "CC" | "CD" | "CX" | "OC" | "GB"
    pub badge_rgb: (u8, u8, u8),       // TUI делает Color::Rgb; слой провайдеров не зависит от ratatui
    pub assistant_label: &'static str, // "Claude:", "Codex:", "Opencode:", "Grok:"
    pub history_globs: &'static [&'static str], // файлы с историей: глоб своих корней и маска хитов под корнем без владельца
    pub short_id: ShortId,
    pub caps: Caps,
}

pub enum ShortId { Prefix(usize), UuidV7, SuffixAfter { sigil: &'static str, keep: usize } }

/// То, что UI, CLI и сервер проверяют до вызова метода.
pub struct Caps {
    pub line_numbers: bool,     // нет -> `ccs show` только по --uuid / --tail
    pub tree: bool,             // Ctrl+B, --tree, `tree` в ccs serve
    pub fork: bool,             // fork-aware resume (`prepare_fork`)
    pub terminal: bool,         // сессия идёт в этом терминале, возврат в пикер
    pub exec: bool,             // можно заменить процесс ccs; false — всегда child (Codex)
    pub remote_resume: bool,    // ssh -t host ccs resume
    pub agent_openable: bool,   // хиты Ctrl+G
    pub project_scope: ProjectScope,
}

pub enum ProjectScope {
    /// Сессия принадлежит ровно каталогу проекта. Локально — только через
    /// `project_roots` (префикс пути файла); `project_roots` == None значит, что
    /// локально под Ctrl+A не попадает ни одна сессия провайдера, а его корни
    /// исключаются из поиска по проекту (Desktop). На сервере — cwd == проект.
    Exact,
    /// cwd сессии внутри проекта или равен ему (асимметрично). Локально и на сервере.
    Within,
}

/// Снимок окружения: один на процесс, тесты собирают свой.
/// Провайдер читает свои переменные сам; новая переменная ядро не правит.
pub struct Env { home: Option<PathBuf>, vars: HashMap<OsString, OsString> }
impl Env {
    pub fn process() -> &'static Env;                              // LazyLock
    pub fn for_test(home: &Path, vars: &[(&str, &str)]) -> Env;
    pub fn home(&self) -> Option<&Path>;
    pub fn var(&self, name: &str) -> Option<&OsStr>;               // значение как есть, пустое тоже; «пусто = нет» решает провайдер
}

pub struct Root { pub path: PathBuf, pub owner: Option<ProviderId>, pub kind: RootKind }
pub enum RootKind {
    /// Ядро гонит rg по корню с этими глобами.
    Files { globs: &'static [&'static str] },
    /// Провайдер ищет сам (`search_native`): файл БД Opencode.
    Native,
}
// owner == None только у корня из CCFS_SEARCH_PATH, который не забрал ни один
// провайдер. Его обходит общий конвейер: rg с `*.jsonl`, провайдер файла —
// `registry::detect` один раз на файл (кэш в OpCtx). Хит принимается, если имя
// файла подходит под `history_globs` этого провайдера: та же маска, что у его
// своих корней. Хиты в субагентах принимаются и уходят к родителю, как по корню
// с владельцем. `is_content_file` в поиске не участвует.

/// Состояние одной операции: поиск, скан recent, CLI-команда, запрос ccs serve.
/// Передаётся по `&` и делится между потоками rayon: индекс строится один раз
/// на операцию, а не на поток.
pub struct OpCtx {
    slots: Mutex<HashMap<(ProviderId, TypeId), Arc<dyn Any + Send + Sync>>>,
    pub cancel: Arc<AtomicBool>,
    #[cfg(test)] pub probe: Probe,          // счётчики инвариантов I1, I2 (раздел 9.4)
}
impl OpCtx {
    pub fn new(cancel: Arc<AtomicBool>) -> Self;
    /// Слот провайдера. Внутренняя изменяемость — забота `T` (OnceLock, Mutex).
    pub fn slot<T: Default + Send + Sync + 'static>(&self, p: ProviderId) -> Arc<T>;
}

pub struct Candidate {
    pub key: String,
    pub mtime: SystemTime,
    pub provider: ProviderId,
    pub auto_by_path: bool,                 // квота automation до чтения файла (recent.rs:1153-1155)
    pub ready: Option<Box<RecentSession>>,  // Opencode отдаёт готовую строку из одного JOIN
}
pub enum HistoryScope { Own, Stitched }     // свой файл | вся история (Codex history_base)
pub struct HistoryLine { pub file: PathBuf, pub line: usize, pub raw: String }
pub enum ShowAnchor { Tail(usize), Line { file: String, line: usize, context: usize }, Uuid { uuid: String, context: usize } }
pub struct SearchRequest<'a> { pub query: &'a str, pub regex: Option<&'a Regex>, pub max_per_file: usize }
#[derive(Default)]
pub struct SearchChunk { pub matches: Vec<RipgrepMatch>, pub truncated: bool, pub warning: Option<String> }
pub enum HitFate { Keep, Drop }
/// Строка `ccs list`: счётчик — вся история (`count_messages`), не текущая линия.
pub struct ListRow { pub session_id: String, pub project: String, pub last_active: DateTime<Utc>, pub message_count: usize }
pub struct ResumeRequest<'a> { pub session_id: &'a str, pub key: &'a str, pub child: bool }
pub enum IdPass { Exact, Mention }  // проход registry::find_by_id: точный ключ | упоминание в содержимом
pub enum ResumePlan {
    /// `label` — имя в текстах ошибок исполнителя: "{label} binary not found in PATH",
    /// "{label} exited with status {code}" (сегодня resume/launcher.rs:405-416, :477-484).
    Command { program: &'static str, label: &'static str, args: Vec<OsString>, cwd: PathBuf },
    /// Desktop: `open [-W] -a Claude`; -W ставит исполнитель в режиме child.
    /// Код выхода `open -W` не проверяется, как сегодня (resume/launcher.rs:578-585).
    OpenApp { app: &'static str },
}
// ShowRows — нынешние строки окна `ccs show` (cli.rs:408-870: cli_show, show_jsonl,
// show_jsonl_tail, show_opencode*), переезжают в provider как есть.

pub trait Provider: Send + Sync + 'static {
    // ---- обязательные ----
    fn descriptor(&self) -> &'static Descriptor;
    /// Только строковые проверки, без IO. Зовётся в порядке реестра.
    fn owns_path(&self, path: &str, env: &Env) -> bool;
    fn default_roots(&self, env: &Env) -> Vec<Root>;
    fn project_label(&self, key: &str) -> String;
    fn resume_plan(&self, req: &ResumeRequest) -> Result<ResumePlan, String>;

    // ---- идентичность ----
    /// Корень из CCFS_SEARCH_PATH: забирает ли его провайдер и какого он вида.
    fn claim_root(&self, _path: &Path, _env: &Env) -> Option<RootKind> { None }
    /// Отдельная сессия для walker-а recent, list и find_by_id: без субагентов и
    /// служебных файлов. В поиске не участвует (там маска — `history_globs`).
    fn is_content_file(&self, path: &Path) -> bool { jsonl::is_jsonl(path) }
    /// Ключ сессии по пути хита или аргумента CLI.
    fn session_key(&self, path: &str) -> Option<String> { Some(path.to_owned()) }
    /// Может читать файл (default — до 50 строк, как cli.rs:586-594). Горячий путь
    /// (`parse_hit`) зовёт его не чаще раза на файл: результат — в слоте `OpCtx`.
    fn own_session_id(&self, key: &str) -> Option<String> { jsonl::own_session_id(key) }
    /// id сессии или синтетический ключ без `/` (Opencode `<db>#<id>`). Сюда идёт всё,
    /// что `ccs show <target>` и `--tree` не признали путём. Реестр делает два прохода:
    /// `Exact` по всем провайдерам, затем `Mention` (Desktop: `audit.jsonl`).
    fn find_by_id(&self, _id: &str, _pass: IdPass, _roots: &[Root], _ctx: &OpCtx) -> Option<String> { None }

    // ---- recent / list: двухфазный конвейер ----
    fn enumerate(&self, root: &Root, ctx: &OpCtx, out: &mut Vec<Candidate>) { jsonl::walk(self, root, ctx, out) }
    /// Общая реализация кладёт `self.session_cwd` в `RecentSession.cwd` только при
    /// `caps.project_scope == Within` и канонизирует путь (как recent.rs:733-743, :1042-1047).
    fn summarize(&self, c: &Candidate, ctx: &OpCtx) -> Option<RecentSession> { jsonl::summarize(self, c, ctx) }
    /// `ccs list`: все кандидаты без квот. Default = нынешний `extract_session_metadata`.
    fn list_row(&self, c: &Candidate, ctx: &OpCtx) -> Option<ListRow> { jsonl::list_row(self, c, ctx) }

    // ---- поиск ----
    fn search_native(&self, _root: &Root, _req: &SearchRequest, _ctx: &OpCtx) -> Result<SearchChunk, String> {
        Ok(SearchChunk::default())
    }
    /// id сессии без поля в строке берётся из `self.own_session_id(file)`,
    /// один вызов на файл (слот `OpCtx`, счётчик I1).
    fn parse_hit(&self, line: &str, line_no: usize, file: &str, ctx: &OpCtx) -> Option<Message> {
        jsonl::parse_hit(self, line, line_no, file, ctx)
    }
    /// Постобработка хита. Родителя субагента берёт из `self.resolve_parent`
    /// (раз на файл, слот `OpCtx`) и не дублирует его; сверх того — `Drop` и
    /// текущий роллаут Codex. Провайдера не меняет.
    fn finish_hit(&self, hit: &mut RipgrepMatch, ctx: &OpCtx) -> HitFate { jsonl::finish_hit(self, hit, ctx) }

    // ---- чтение и метаданные ----
    /// Хук общих JSONL-реализаций. Код вне src/provider/ его не зовёт.
    fn history(&self, key: &str, _scope: HistoryScope, _ctx: &OpCtx)
        -> Result<Box<dyn Iterator<Item = HistoryLine> + '_>, String> { jsonl::own_lines(key) }
    fn count_messages(&self, key: &str, ctx: &OpCtx) -> (usize, bool) { jsonl::count(self, key, ctx) }
    fn show(&self, key: &str, anchor: &ShowAnchor, ctx: &OpCtx) -> Result<ShowRows, String> { jsonl::show(self, key, anchor, ctx) }
    /// Сырое значение, без канонизации: его берёт сервер (`in_project`, как
    /// remote/server.rs:107-114). Канонизирует вызывающий: recent и фильтр TUI.
    fn session_cwd(&self, _key: &str, _ctx: &OpCtx) -> Option<String> { None }
    fn detect_automation(&self, key: &str) -> Option<String> { jsonl::detect_automation(key) }
    /// id сообщений текущей линии; None — линия неизвестна, всё на ней.
    /// id — это `Message.uuid` хитов того же провайдера; несколько строк одного
    /// сообщения могут делить id. Маркер `[fork]` в TUI, `on_latest_chain`
    /// сервера и `show --tail` зовут только этот метод.
    fn latest_chain(&self, _key: &str, _ctx: &OpCtx) -> Option<HashSet<String>> { None }

    // ---- дерево, проект, субагенты, resume ----
    fn load_tree(&self, _key: &str, _ctx: &OpCtx) -> Result<SessionTree, String> { Err(jsonl::no_tree(self)) }
    /// Сужение корней под проект (Claude: projects/<dash-cwd>). None — сужения нет:
    /// при `Within` ищем по всем корням и фильтруем по `session_cwd`, при `Exact`
    /// локально под Ctrl+A не попадает ничего (см. `ProjectScope::Exact`).
    fn project_roots(&self, _cwd: &Path, _roots: &[Root]) -> Option<Vec<Root>> { None }
    /// Родитель субагента и правильный файл сессии (Case 1-4, session/mod.rs:526-575).
    /// Зовут `finish_hit` в поиске и исполнитель resume (раздел 7.2, PR 5).
    fn resolve_parent(&self, sid: &str, key: &str, _ctx: &OpCtx) -> (String, String) { (sid.into(), key.into()) }
    fn prepare_resume(&self, _req: &ResumeRequest) -> Result<(), String> { Ok(()) }                  // Claude: sessions-index.json
    fn prepare_fork(&self, _key: &str, _uuid: &str) -> Result<Option<String>, String> { Ok(None) }   // Some(новый ключ)
}
```

### 3.2. Пояснения

- **Object safety.** Нет generic-методов, `Self` в возвратах и `impl Trait`. Итератор — `Box<dyn Iterator>`: `show` и счётчик не горячий путь, аллокация на строку ~30 ns ([10](../wayfinder/tickets/10-perf-guardrail.md)). Generic `slot::<T>` — метод `OpCtx`, не trait-а. Помощники `provider::jsonl` — generic-функции `fn walk<P: Provider + ?Sized>(p: &P, …)`, а не функции от `&dyn Provider`: в теле default-метода `Self: ?Sized`, и привести `&Self` к `&dyn Provider` нельзя (`E0277`). Мономорфизация даёт копию помощника на провайдера, вызов через `dyn` остаётся рабочим. Тест object safety — по образцу `search_backend_trait_is_object_safe` из ветки `indexed-search-migration` (`src/search/backend.rs`), плюс вызов default-метода (`enumerate`, `summarize`) через `&dyn Provider`.
- **Send/Sync.** Провайдеры — unit-struct-ы без полей. Их зовут поток поиска, rayon в recent и поток на запрос `ccs serve`. Процессные кэши `DESKTOP_TITLE_CACHE`, `CODEX_PROJECT_CACHE`, `OPENCODE_PROJECT_CACHE` (`src/search/ripgrep.rs:20-32`) переезжают в модули провайдеров как `static LazyLock<Mutex<…>>` с прежней политикой: первые два кэшируют и `Some`, и `None`, `OPENCODE_PROJECT_CACHE` — только успех (`:24-30`). `opencode_cwd_cache` (`src/tui/state.rs:993`, кэш фильтра Ctrl+A) — другой кэш: живёт в `App`, кэширует и `Some`, и `None` (`:405-408`). Он переезжает в модуль Opencode с той же политикой, иначе промахи cwd снова пойдут в SQLite на каждом пересчёте фильтра.
- **Ошибки.** `Result<T, String>`, как во всём крейте. Отмена — `CANCELLED_ERR` (`src/search/ripgrep.rs:38`). Сбой хранилища после частичных результатов — `SearchChunk::warning`, не `Err` (так сегодня Opencode, `src/search/ripgrep.rs:735-821`). UI до «не поддерживается» не доходит: он проверяет `Caps`.
- **`history` — хук, а не API.** Счётчик, `show`, заголовок, automation зовутся как методы провайдера. `history` нужен default-реализациям, чтобы Codex подставил склейку `history_base`. Opencode его не реализует: всё, что на него опирается, он переопределяет.
- **Ключ сессии — `String` в поле `file_path`.** Newtype `SessionKey` не вводим. Смысл ключа фиксирует правило 5 в разделе 6.
- **IR не меняется:** `SessionRecord`, `ContentBlock`, `SessionDag`, `Message`, `RecentSession`, `SessionTree`. Codex-ветки разбора записей (`src/session/record.rs:89`, `:268-446`) остаются в общем парсере; перенос — отдельная чистка вне плана.
- **Ширина.** ~26 методов, обязательных 5. Grok переопределяет 8 из 10 JSONL-default-ов, но это его формат, а не правки ядра. Второй trait `JsonlLayout` не вводим ([07](../wayfinder/tickets/07-paper-fit.md), решение 7).

### 3.3. Правила опциональных способностей

1. Способность, которую вызывающий проверяет заранее (показать ли Ctrl+B, звать ли `ssh -t`, можно ли `--line`), — флаг в `Caps`. Способность, которую просто вызывают, — default-метод с нейтральным ответом (`None`, `Keep`, `Ok(None)`, `Err(no_tree)`).
2. Флаг и метод согласованы: `caps.tree == true` ⇔ `load_tree` переопределён и строит дерево на фикстуре. Это проверяет контрактный тест (раздел 6, правило 9), компилятор этого не видит.
3. Вне `src/provider/` нет сравнений провайдеров по `name()` и `matches!` по провайдеру. Поведение берётся из `Caps` и методов.
4. Метод, которого нет у провайдера, не зовётся «на всякий случай» с обработкой ошибки. Сначала флаг.

### 3.4. Способности пяти провайдеров

CC — Claude Code CLI, CD — Claude Desktop, CX — Codex, OC — Opencode, GB — Grok Build.

| Способность | CC | CD | CX | OC | GB |
|---|---|---|---|---|---|
| `name` / бейдж | `Claude` / CC | `ClaudeDesktop` / CD, свой цвет | `Codex` / CX | `Opencode` / OC | `Grok` / GB |
| Ключ сессии | `projects/<dash-cwd>/<sid>.jsonl` | `*.jsonl` под корнем Desktop, как сегодня¹ | файл роллаута; у треда их несколько | `<db>#<sid>` | `<enc-cwd>/<uuid7>/updates.jsonl` |
| Корень, вид | `$CLAUDE_CONFIG_DIR/projects`, `Files[*.jsonl]` | `local-agent-mode-sessions` (macOS, Linux), `Files[*.jsonl]` | `$CODEX_HOME/{sessions,archived_sessions}`, `Files[*.jsonl]` | файл БД, `Native` | `$GROK_HOME/sessions` или `~/.grok/sessions`, `Files[updates.jsonl]` |
| `owns_path` | всегда (fallback, последний) | содержит `local-agent-mode-sessions` | `/.codex/{sessions,archived_sessions}/` или под `CODEX_HOME` | `is_opencode_session_path` | `/.grok/sessions/` или под `GROK_HOME` |
| `history_globs` (глоб корня, маска хитов) | `*.jsonl` | `*.jsonl` | `*.jsonl` | — (`Native`) | `updates.jsonl` |
| `is_content_file` / walker | без `subagents/`, `agent-*` | все `*.jsonl`, кроме `subagents/` и `agent-*` (как сегодня) | без роллаутов субагентов | — | только `updates.jsonl`; `summary.json` до top-N не читается |
| Поиск | rg | rg | rg + `finish_hit` | `search_native` (SQL, кап 100 на сессию) | rg + свой `parse_hit` |
| `resolve_parent` (зовут `finish_hit` и resume) | Case 2-3 (`src/session/mod.rs:539-569`), общий помощник `provider::jsonl` | Case 2-3, тот же помощник | Case 1 | — | субагентская сессия → родитель² |
| `finish_hit` сверх `resolve_parent` | — | — | ключ → текущий роллаут | — | `hidden` → `Drop` |
| `history`: `Stitched` ≠ `Own` | нет | нет | да (`history_base`) | не реализует | нет (fork копирует историю) |
| `caps.line_numbers` | да | да | да | нет | да |
| `latest_chain` | DAG от вершины | DAG | `None` | `None` | `None` без `rewind_marker`; иначе `eventId` выживших строк³ |
| Заголовок (`summarize`) | agentName → … → первый user | общий, как CC | общий + первый user из склеенной истории | `session.title` | `generated_title` → `session_summary` → первый настоящий промпт |
| `project_label` | декод `projects/<dash-cwd>` | `-sessions-<name>` из пути; у `audit.jsonl` — заголовок из `local_xxx.json` (`src/search/ripgrep.rs:913-928, 994-997`) | проект из cwd роллаута | проект из БД | последний компонент имени группы |
| `session_cwd` | первая запись с `cwd` (нужен серверу) | то же | `session_meta.payload.cwd` | БД `directory` | `summary.info.cwd` |
| Ветка | да | нет | `payload.git.branch` | нет | `summary.head_branch` |
| `caps.project_scope` | `Exact` + `project_roots` | `Exact` без `project_roots`⁴ | `Within` | `Within` | `Within` |
| `caps.tree` | да (DAG) | да (DAG) | да, дерево пустое, до PR 12a (нет) или 12b (линейное)⁵ | да (линейная цепочка) | нет |
| `caps.fork` | да | нет | нет | нет | нет |
| `resume_plan` | `claude --resume <id\|path>`, cwd: decode → родитель → `$HOME` → `/tmp`; `prepare_resume` пишет `sessions-index.json` | `OpenApp("Claude")` | `codex resume -C <cwd> <id>` | `opencode --session <id>` в `directory` → `worktree` | `grok --resume <uuid>` в `info.cwd` с тем же фолбэком; `Err` без `summary.json` |
| `terminal` / `exec` / `remote_resume` | да / да / да | нет / да / нет | да / нет / да | да / да / да | да / да / да |
| `caps.agent_openable` | да | да | да | нет | да |
| `detect_automation` | контент + путь | контент | контент | `None` | маркеры в настоящих промптах; `headless` не тег |
| `find_by_id` | `Exact`: `<sid>.jsonl` | `Exact`: `<sid>.jsonl` под своим корнем; `Mention`: скан `audit.jsonl` | `Exact`: имя роллаута, текущий | `Exact`: `ses_*` и `<db>#<id>` в БД | `Exact`: `<корень>/*/<id>/summary.json` |
| `short_id` | `Prefix(8)` | `Prefix(8)` | `UuidV7` (13) | `SuffixAfter("ses_", 8)` | `UuidV7` (13) |

¹ Walker сегодня берёт все `*.jsonl` под корнем Desktop, включая вложенный `.claude/projects/-sessions-<name>/*.jsonl`, кроме каталогов `subagents/` и файлов `agent-*` (`src/session/mod.rs:412-423`, проверка от провайдера не зависит). Нынешнее поведение фиксирует тест в PR 1; менять — отдельным PR.
² У `session_kind: "subagent"` нет `parent_session_id`; связь — только `<родитель>/subagents/<child-id>/meta.json`. У `subagent_fork` есть `parent_session_id`. По пути субагента не отличить: `finish_hit` читает `summary.json` раз на файл (слот `OpCtx`).
³ Rewind дописывает `rewind_marker` с `target_prompt_index`. Всё от первого чанка промпта N до маркера — мёртвая ветка. N — порядковый номер засчитанной серии промптов среди выживших строк, а не значение `promptIndex` (исходник Grok `xai-grok-shell/src/session/storage/mod.rs:1010-1050, 1572-1660`). `eventId` почти уникален: в локальной сессии `01a14ae5` 13 384 строки и 13 382 id (дубли — текст и картинка одной вставки). Поэтому якорь `show` у Grok — номер строки.
⁴ Сохраняет поведение: локально под Ctrl+A не попадает ни одна сессия Desktop (путь не под `current_project_paths`, проверка по cwd есть только у Codex и Opencode, `src/tui/state.rs:349-372`; в поиске то же отсекает `group_matches_project`, `:374-403`, а `project_scoped_search_paths` корень Desktop отдельно не добавляет, `:1151-1167`). На сервере — равенство cwd (`src/project_match.rs:41-55`).
⁵ `src/tree/mod.rs:513-516` пропускает записи без `uuid`; у роллаутов их нет, дерево Codex сегодня пустое, а Ctrl+B его всё равно открывает (`src/tui/dispatch.rs:183-196`). PR 12 это сохраняет (`caps.tree = true`, общий DAG). Скрыть Ctrl+B и вернуть `Err` из `tree` — поведенческий PR 12a; настоящее дерево — PR 12b вместо 12a. До них контрактный тест для Codex проверяет только, что дерево строится без ошибки: правило 3.3.2 тут выполнено формально, пустое дерево — нынешнее поведение.

### 3.5. Отвергнутые формы интерфейса

| Вариант | Почему нет |
|---|---|
| Способности как отдельные trait-ы с `fn x(&self) -> Option<&dyn X>` (10 штук) | Десять trait-ов, две строки обвязки на способность, выигрыша нет. От этого варианта взяты контрактный тест и golden-матрица |
| `MetaPolicies`, общий `MetaCache`, `meta(field) -> MetaValue` | Фреймворк кэширования ради четырёх кэшей; строковый тип вместо методов. Взято только правило: рендер читает поля строки, IO — при её рождении |
| `resume()`, который сам запускает процесс | Выбор «что запускать» не отделён от запуска; тестировать можно только процессами |
| Newtype `SessionKey` | Тронул бы все структуры и wire ради типа |
| `OpCtx` из двух частей (`shared` и `local`) | Слоты с внутренней изменяемостью за `&OpCtx` дают то же одним механизмом |
| Grok через `chat_history.jsonl` | Кэш контекста модели: переписывается при компакции, содержит системный промпт и тексты CLAUDE.md/AGENTS.md |
| FTS-индексы харнесов как поисковый бэкенд | Индекс Grok неполный (24 строки на 28 сессий) и обрезан, база в WAL создаёт файлы в `GROK_HOME`. Позже может встать за `search_native` без смены интерфейса |
| `family()` у провайдера | Решено в 04: Desktop — пир, не под-вид |

## 4. Диспетчеризация, идентичность, реестр

### 4.1. Ручка и реестр

```rust
// ===== src/provider/id.rs =====
/// Copy-ручка. Живёт в строках данных. Два слова.
#[derive(Clone, Copy)]
pub struct ProviderId(&'static dyn Provider);
impl ProviderId {
    pub const fn new(p: &'static dyn Provider) -> Self { Self(p) }
    pub fn name(self) -> &'static str { self.0.descriptor().name }
}
impl Deref for ProviderId { type Target = dyn Provider; fn deref(&self) -> &Self::Target { self.0 } }
// PartialEq, Eq, Hash, Debug — по name. Fat-указатели не сравниваем: vtable может
// задвоиться между codegen units (lint ambiguous_wide_pointer_comparisons).
// Serialize — строкой name. Deserialize не нужен: wire несёт Option<String>.

// ===== src/provider/registry.rs — единственный список провайдеров =====
// `mod x;` в registry.rs искал бы src/provider/registry/x.rs. `#[path]` в файле
// не-mod.rs считается от его каталога, то есть ведёт в src/provider/x.rs.
// Каталог модуля: #[path = "grok/mod.rs"] mod grok;
#[path = "claude.rs"] mod claude;
#[path = "claude_desktop.rs"] mod claude_desktop;
#[path = "codex.rs"] mod codex;
#[path = "opencode.rs"] mod opencode;
#[path = "grok.rs"] mod grok;

/// Порядок = порядок детекции.
pub static PROVIDERS: &[ProviderId] = &[
    opencode::ID,
    codex::ID,
    grok::ID,
    claude_desktop::ID,   // до claude: путь Desktop содержит .claude/projects/ (04, ограничение 1)
    claude::ID,           // fallback: owns_path всегда true
];

pub fn all() -> &'static [ProviderId];
pub fn detect(path: &str) -> ProviderId;                       // detect_with(path, Env::process())
pub fn detect_with(path: &str, env: &Env) -> ProviderId;       // первый owns_path
pub fn by_name(name: &str) -> Option<ProviderId>;
pub fn default_roots(env: &Env) -> Vec<Root>;                  // flat_map по PROVIDERS, порядок реестра
pub fn classify_root(path: &Path, env: &Env) -> Root;          // первый claim_root, иначе owner: None
/// Проход `Exact` по порядку реестра, затем `Mention`; первый `Some`. Каждый провайдер
/// получает свои корни и корни без владельца; ключ под корнем без владельца
/// принимается, только если `detect(key)` — этот же провайдер.
pub fn find_by_id(id: &str, roots: &[Root], ctx: &OpCtx) -> Option<(ProviderId, String)>;

// ===== src/provider/<name>.rs =====
pub struct Grok;
pub const ID: ProviderId = ProviderId::new(&Grok);
static DESCRIPTOR: Descriptor = Descriptor { name: "Grok", badge: "GB", /* … */ };
impl Provider for Grok { /* … */ }
```

Почему `#[path]`: так обе строки регистрации остаются в одном файле, а модули — в `src/provider/<name>.rs`. Без него `mod grok;` из `registry.rs` не собирается (`E0583`, rustc ищет `src/provider/registry/grok.rs`). Отвергнуто: `mod <name>;` в `src/provider/mod.rs` (две строки в двух файлах, имена провайдеров попадают в ядро); модули в `src/provider/registry/` (провайдер — не часть реестра, путь врёт).

Порядок поиска по id задают проходы, а не только порядок реестра: сегодня точное `<sid>.jsonl` под любым корнем выигрывает у упоминания в `audit.jsonl` (`src/session/mod.rs:430-460`, `.or(audit_match)` последним). С одним проходом Desktop, стоящий до Claude, отдал бы `audit.jsonl` вместо `<sid>.jsonl`. Внутри `Exact` Codex теперь стоит до точного имени Claude и Desktop; расходится с сегодняшним порядком только при одинаковом UUID у треда Codex и файла `<sid>.jsonl`.

Почему ручка, а не enum: с enum-ом `match provider` всегда под рукой, и ветвления прорастают снова (97 → 122 строк за полгода). С ручкой `match` по провайдеру невозможен по построению. Enum + таблица — два списка, их синхронность держит макрос или тест; срез ручек — один список, `mod` виден grep-у.

### 4.2. Откуда берётся провайдер

Провайдер определяется один раз, при рождении строки, и дальше читается из поля.

| Вход | Как | Детекций |
|---|---|---|
| Хит rg по корню с владельцем | `Root.owner` | 0 |
| Хит rg по корню без владельца (`CCFS_SEARCH_PATH`) | `registry::detect(path)`, кэш на файл в `OpCtx` | 1 на файл |
| Хит `search_native` | сам провайдер | 0 |
| Кандидат recent / list | провайдер, который его перечислил | 0 |
| Строка с wire | `by_name(provider)`; поля нет или имя незнакомо — `detect(file_path)` | 1 на строку при приёме |
| Аргумент CLI (`ccs show <path>`, `--tree <file>`, `ccs resume --file`) | `detect(path)` | 1 |
| id сессии (`ccs show <id>`, `--tree <id>`) | `registry::find_by_id`: проход `Exact` по порядку реестра, затем `Mention`; первый `Some` | 1 |
| Хит Ctrl+G | локальный — `detect(file_path)`; удалённый — по строке хоста | 1 |

`finish_hit` провайдера не меняет: субагент Claude ведёт к Claude, роллаут Codex к Codex (`debug_assert` в ядре). Аргумент `ccs show <target>` и `--tree` считается путём, если в нём есть `/` или он оканчивается на `.jsonl`. Всё остальное идёт в `registry::find_by_id`, и Opencode сам узнаёт `<db>#<id>`. Проверка Opencode-формата в ядре (`src/cli.rs:452-457`) уходит.

### 4.3. Где хранится

`provider: ProviderId` заменяет `source` в шести структурах:

- `RecentSession` (`src/recent.rs:23`);
- `RipgrepMatch` (`src/search/ripgrep.rs:45`);
- `SessionTree` (`src/tree/mod.rs:57`);
- `PickedSession` (`src/tui/state.rs:740`);
- `TuiOutcome::Resume` (`src/tui/state.rs:792`);
- `ResumeTarget` (`src/tui/state.rs:944`).

Седьмая — `SessionGroup` (`src/search/group.rs:8`) — получает поле при группировке. Рендер, фильтр, resume и сервер читают поле. С горячих путей уходит `from_path` с чтением `CODEX_HOME` (`src/session/mod.rs:57`): рендер (`src/tui/render_search.rs:76, 1173, 1341`), walker (`src/session/mod.rs:419-424`), фильтр (`src/tui/state.rs:360, 387`).

`SessionGroup.project_label` сегодня `Some` только у удалённых групп. Он заполняется и у локальных — при сборке группы в потоке поиска. Сегодня локальные группы собирает UI-поток при приёме результата (`group_by_session` в `handle_search_result`, `src/tui/state.rs:1742`), поэтому `group_by_session` и метка переезжают в поток поиска: `BackgroundSearchResult` несёт готовые группы. Инвариант: в `handle_search_result` ноль вызовов `project_label`. Сейчас `group_project` (`src/tui/render_search.rs:881-887`) на каждом кадре зовёт `extract_project_from_path` с `Mutex` и IO при промахе кэша. После — рендер читает только `Descriptor` и поля строки.

### 4.4. Детекция

- Порядок `PROVIDERS` — порядок `detect`. Claude последний и забирает всё. Desktop до Claude ([04](../wayfinder/tickets/04-desktop-axis.md), ограничение 1: путь Desktop содержит `.claude/projects/`).
- `owns_path` — только строки и `Env`, без IO. `Env::process()` строится один раз; тесты зовут `detect_with` и `Env::for_test`, процессный env не трогают.
- Тест реестра гоняет фикстуры всех провайдеров через `detect` и проверяет, что каждый путь достался своему. Тест паритета с нынешней парой `(SessionProvider, SessionSource)` живёт до удаления моста.

### 4.5. Wire `ccs serve` и совместимость со старым ccs

1. `WireGroup` (`src/remote/wire.rs:117`), `WireRecent` (`:135`), `WireTree` (`:168`) получают `#[serde(default)] provider: Option<String>`. Новый сервер заполняет поле всегда. `WireMatch` (`:101`) поле не получает: хит наследует провайдера группы.
2. Клиент: имя известно — `by_name`. Имени нет (старый сервер) или оно незнакомо (сервер новее на провайдера) — `detect(file_path)`, как сегодня (`src/remote/wire.rs:183, 258`, `src/tree/mod.rs:243`).
3. **`PROTOCOL_VERSION` (`src/remote/wire.rs:16`) остаётся `1`.** Клиент требует точного равенства (`src/remote/client.rs:254-258`), подъём версии выключил бы любой необновлённый хост целиком. Шапка `src/remote/wire.rs:1-4` и комментарий golden-теста (`:387-388`) переписываются: поле с `#[serde(default)]` версию не поднимает; удаление, переименование, смена типа или смысла поля — поднимает.
4. Тесты: JSON нынешнего golden (`tests/fixtures/wire_golden.json`) декодируется в новые структуры; новый JSON декодируется в замороженную копию структур v1 (модуль в тестах). Отдельный тест запрещает `deny_unknown_fields` в `src/remote/`.
5. Сервер считает за клиента через свой реестр: `in_project` (`src/remote/server.rs:107-114`) — по `caps.project_scope` провайдера строки; `on_latest_chain` в `wire_match` (`:146-156`) — из `latest_chain`; `show` и `tree` — методы провайдера. Клиент для удалённых строк методов с IO не зовёт (`SessionRef::local_path`, `src/remote/mod.rs:95`).
6. Удалённый resume запрещён, только если клиент знает провайдера и у того `remote_resume == false` (сегодня — проверка Desktop в `src/main.rs:566-580`). Иначе `ssh -t host ccs resume --file …`, провайдера выбирает удалённый ccs.

| Клиент ↔ сервер | Что видит клиент |
|---|---|
| старый ↔ новый | поле игнорируется; провайдер из пути по env клиента. Grok-строка показана как CC; превью, дерево и resume идут через сервер и работают |
| новый ↔ старый | поля нет → `detect(path)`, как сегодня |
| новый ↔ новый | точный провайдер. Уходит баг «Codex из нестандартного `CODEX_HOME` сервера приходит как Claude» |
| новый ↔ новее на провайдера | имя незнакомо → `detect(path)` → CC; resume работает через сервер |

### 4.6. Отвергнутые варианты диспетчеризации

| Вариант | Почему нет |
|---|---|
| Enum с делегирующими методами | ~26 методов × 5 вариантов; новый провайдер правит каждый делегатор, «модуль + строка» недостижимо |
| Enum-id + реестр `&'static dyn`, порождённые макросом | Рабочий, но enum приглашает вернуть `match`, а макрос прячет порядок и `mod` от grep-а. Исчерпывающий `match` не нужен: поведение в `Caps` и методах |
| Ручка на `&'static ProviderDescriptor` с полем `imp` | Лишний уровень: дескриптор и так достаётся через `descriptor()` |
| Голый `&'static dyn Provider` в структурах | Нет `Eq`, `Hash`, `Debug`, serde; ручные impl-ы в каждой структуре |
| Generic `P: Provider` | В одном списке строки разных провайдеров; нужна обёртка-enum |
| Поднять `PROTOCOL_VERSION` до 2 | Необновлённый хост уходит в `Incompatible` и пропадает из поиска; Mac и Z270XX обновляются разными каналами |
| Клиент шлёт список понятных ему провайдеров, сервер отбрасывает остальные | Старый клиент теряет сессии, а не только бейдж; вечный список на сервере |
| `provider` в `WireMatch` | Избыточно: хит наследует провайдера группы |
| Провайдер-заглушка `??` для незнакомого имени | Особый случай в реестре ради переходного окна; фолбэк на путь даёт сегодняшнее поведение |

## 5. Контракт CLI

Принцип из [04](../wayfinder/tickets/04-desktop-axis.md): ось `SessionSource` удаляется целиком, включая вывод. Без deprecation, одним PR (PR 3), одним релизом с пометкой Breaking в `CHANGELOG.md`.

**Значения `provider`.** `Claude`, `ClaudeDesktop`, `Codex`, `Opencode`, `Grok` — PascalCase, как нынешние `display_name` (`src/session/mod.rs:79-85`). Одна и та же строка в `search --json`, `show`, `list --json`, `pick` и на wire. После выпуска не переименовывается.

**Что меняется.**

| Вывод | Было | Стало |
|---|---|---|
| `ccs pick` (`src/tui/state.rs:745-760`) | `source: CLI\|Desktop` третьей строкой, `provider` нет | `provider: <name>` на месте `source`. Порядок остальных строк прежний, `host` последней |
| `ccs list --json` (`ListResult`, `src/cli.rs:67-77`) | `provider` + `source` | только `provider`; у Desktop `ClaudeDesktop` |
| `ccs search --json` (`CliSearchResult`, `src/cli.rs:17-30`) | `provider` + `source` | только `provider` |
| `ccs show` summary (`ShowSummary`, `src/cli.rs:369-382`) | `provider` + `source` | только `provider` |
| Бейдж TUI (`src/tui/render_search.rs:892-919`) | `CC · cli`, `CC · desktop`, `CX · cli`, `OC · cli` | `CC`, `CD`, `CX`, `OC`; у CD свой цвет |

```text
# ccs pick: было                     # стало
session_id: abc-123                  session_id: abc-123
file_path: /path/to/session.jsonl    file_path: /path/to/session.jsonl
source: Desktop                      provider: ClaudeDesktop
project: my-project                  project: my-project
host: local                          host: local
```

**Ломающие изменения, отдельными пунктами в CHANGELOG.**
1. `source` удалён из `pick`, `list --json`, `search --json`, `show`.
2. `provider: Claude` сузился до сессий Claude Code CLI; Desktop теперь `ClaudeDesktop`.
3. `pick` печатает `provider`. Сегодня по выводу `pick` нельзя понять, какой инструмент запускать: `source: CLI` одинаков у Claude, Codex и Opencode.
4. Старый скрипт скилла `launch-ccs.sh` с новым ccs не работает: оверлей-пикер всегда выходит с кодом 1, как при отмене. Плагин обновляется вместе с бинарём.

**Что правится в том же PR.** `.claude/skills/ccs/scripts/launch-ccs.sh`: `validate_output` (`:36`) требует `^source: ` и решает исход во всех ветках tmux, kitty, wezterm (`:48-53`, `:79`). Проверка принимает любой из ключей, `grep -Eq '^(provider|source): '`: новый скрипт работает и с новым, и со старым бинарём; шапка `:4` перечисляет `provider`. Уже установленные копии плагина обновляются отдельно от бинаря, их ломку закрывает только пункт 4 CHANGELOG. `docs/cli.md` — справочник полей (строки 19, 74 и пример `pick` на 110); `docs/use-cases.md:173, 220`; `README.md:79` — описание строки TUI «provider, source»; `.claude/skills/ccs/SKILL.md` — строки 47, 72, 96, 161. Вторая копия скилла `.agents/skills/ccs/SKILL.md` разошлась с первой и лежит в `.agents/`, который игнорируется (`.gitignore:27`): в PR она не попадает, её правят руками на машине тем же текстом.

## 6. Как подключить новый провайдер

### 6.1. Чеклист файлов

- [ ] `src/provider/<name>.rs` — новый: unit-struct, `pub const ID`, `static DESCRIPTOR`, `impl Provider`. Каталог `src/provider/<name>/`, если разбор вырос.
- [ ] `src/provider/registry.rs` — `#[path = "<name>.rs"] mod <name>;` и `<name>::ID,` в `PROVIDERS` выше `claude_desktop::ID`. Позиция — до любого провайдера, чьи пути могут содержать пути нового.
- [ ] `tests/fixtures/<name>/…` — фикстуры в настоящей раскладке харнеса, от корня его дома (`tests/fixtures/grok/.grok/sessions/…`).
- [ ] `tests/fixtures/<name>/contract.toml` — ожидания контрактного теста. Сам тест (`tests/provider_contract.rs`) проходит по `registry::all()` и берёт фикстуру и ожидания по `name`; в `src/` записи нет.
- [ ] Строка в `tests/fixtures/capability_matrix.txt` (golden, строится из `Descriptor`).
- [ ] `README.md`, `docs/cli.md` (если меняются поля), `.claude/skills/ccs/SKILL.md` (и локальная `.agents/skills/ccs/SKILL.md`), `CLAUDE.md` (архитектура, env), `CHANGELOG.md`.
- [ ] Перф: собственные числа на снапшоте с данными харнеса в `docs/bench/`, A/B существующих сценариев без них (раздел 9).

`Cargo.toml` трогается, только если формату нужна новая зависимость; это повод перепроверить, нельзя ли без неё.

### 6.2. Правила

1. Один модуль и две строки в реестре. Других файлов в `src/` провайдер не правит.
2. `owns_path` — только строковые проверки, без IO. Путь узнаётся под дефолтным корнем, под своей переменной (`*_HOME`) и под произвольным корнем тестов по сегменту вида `/.grok/sessions/`. Чужие пути не забирает: тест реестра это проверяет.
3. Свои переменные окружения провайдер читает через `Env::var`. Поле в `Env` под провайдера не добавляется.
4. Корни строит `default_roots` с `owner = self` и глобом `Descriptor.history_globs`. Глоб перечисляет только файлы с историей; `*.jsonl` — только если рядом нет служебных JSONL. Под корнем без владельца хит принимается по той же маске. Глоб точный: `updates.jsonl`, а не `updates.jsonl*`. `is_content_file` — отдельное понятие, только для walker-а (recent, list, find_by_id): сверх маски он отсекает субагентов. Хиты в субагентах остаются в поиске и уходят к родителю через `resolve_parent`.
5. Ключ сессии — путь файла, на чьи строки указывают номера строк. Синтетический ключ `<хранилище>#<id>` — только когда такого файла нет. Ключ стабилен между запусками: сервер принимает его обратно в `show`, `tree`, `resume --file`.
6. Чтение (поиск, recent, list, show, tree) ничего не пишет в хранилище харнеса. Запись допустима только в `prepare_resume`/`prepare_fork` и только в формате, который харнес сам понимает (Claude: `sessions-index.json`, `src/resume/launcher.rs:135-210`; файл форка, `src/resume/fork.rs:86-94`). SQLite — read-only и `query_only`; базу, чтение которой создаёт `-wal`/`-shm` в чужом каталоге, не открываем.
7. Провайдер — unit-struct без полей. Кэш на операцию — слот `OpCtx`; процессный кэш — `static` в модуле с явной политикой для `None`.
8. Методы провайдера не зовутся из рендера. Рендер читает `Descriptor` и поля строки, заполненные при её рождении.
9. Каждый `true` в `Caps` подтверждён контрактным тестом на фикстуре: `find_by_id(own_session_id(k)) == k`; `detect(k) == p`; поиск слова из фикстуры находит ключ; на линейной фикстуре без ветвлений и компакции `summarize(k).message_count == count_messages(k)` (у Claude recent считает текущую линию, `src/recent.rs:932`, а `count_messages` всю историю, `src/search/group.rs:120`); при `caps.tree` дерево строится; при `caps.line_numbers` работает `ShowAnchor::Line`; поиск по корню без владельца находит хит в субагенте фикстуры (если он есть) и показывает родителя. Ключ фикстуры проходит через общие точки входа, которые не названы именем провайдера: план `ccs resume --file` без `--session-id` (id = `own_session_id`, без запуска), `resolve_hits` Ctrl+G, ответы `serve` на `search` и `recent`. Эти функции не публичные, поэтому эта часть — юнит-тест в `src/`, который идёт по `registry::all()` и берёт фикстуры из `tests/fixtures/<name>/` по `name`: записи под провайдера в `src/` не нужно. Golden-матрица получает строку провайдера.
10. Долгие методы проверяют `ctx.cancel` и отдают `CANCELLED_ERR`. Сбой хранилища после частичных результатов — `Ok` с предупреждением.
11. Пустые, скрытые и служебные сессии отсекает провайдер: `summarize` → `None`, `finish_hit` → `Drop`.
12. Resume — только `ResumePlan`. Запуск, ожидание, признак неудачного старта (`BOOTSTRAP_WINDOW`, код 130), тексты ошибок (из `label`) и возврат в пикер общие. Resume не запускается, если сессии нет на диске.
13. `name` — контракт CLI и wire: после выпуска не переименовывается.
14. Сравнивать провайдеров по `name()` вне `src/provider/` нельзя.
15. Работа на файл, а не на матч: `parse_hit` и `finish_hit` не делают IO, кроме чтения в слот `OpCtx` раз на файл (инвариант I1). То же для методов, которые они зовут: `own_session_id`, `resolve_parent`.

## 7. План миграции

### 7.1. Принципы

- Каждый PR собирается, проходит `make check` (fmt, clippy, test) и выкатывается сам.
- Рефакторинг не меняет вывод. Поведение меняется отдельными PR (3, 4, 6b, 7b, 12a, 12b, 13), рефакторинг с ними не смешивается.
- Каждый PR миграции проходит перф-гейт раздела 9 локально перед мержем. Вердикт — в гисте PR.
- **Мост `ProviderId::legacy() -> (SessionProvider, SessionSource)`.** Сопоставление по `name` в одном месте `src/provider/`. Старые `match` переходят на мост механически и исчезают по одному PR. Пока мост есть, он возвращает `SessionSource`, поэтому тип удаляется вместе с мостом и enum-ом `SessionProvider` в PR 12. После PR 5 у `SessionSource` остаются пользователи в recent (`middle_scan_needs`, `src/recent.rs:776-783`, уходит в PR 10).
- Каждый PR, который двигает код, обновляет дерево архитектуры в `CLAUDE.md`.
- Порядок: идентичность (1-2) первой, на поле опирается всё. Ломающий контракт (3) сразу после механики. Wire (4) раньше Grok, чтобы хосты уже несли поле. Дальше способности от холодных путей (resume, отображение) к горячим (поиск, recent). PR 5-12 почти независимы и могут меняться местами, кроме 12 (последний рефакторинг).

Размер: S — до ~200 строк диффа, M — до ~600, L — больше.

### 7.2. Последовательность PR

**PR 0. Перф-гейт и golden CLI.** Инструмент, S-M.
- Golden и слой 1 гейта сравнивают вывод с порядком (раздел 9.3), поэтому порядок, который сегодня зависит от `HashMap` или от порядка корней, нормализует jq: группы поиска — по (timestamp, session_id), матчи внутри группы — по (timestamp, file_path, line_number).
- Цель: зафиксировать вывод и скорость до первой правки.
- Что: `scripts/perf-gate.sh`, `scripts/perf-serve.py` (раздел 9.5); `docs/bench/<дата>-provider-refactor-baseline.md` с A/A-прогоном main против main; интеграционный тест с golden-выводом `search --json`, `list --json`, `show`, `pick` на фикстурном корпусе всех четырёх провайдеров (`tests/cli_golden.rs`).
- Не меняется: `src/`.
- Проверка: A/A побайтно совпал, шум записан.

**PR 1. Скелет `src/provider/`.** Рефакторинг, M.
- Цель: trait, ручка, реестр, `Env` — без вызывающих.
- Что: `Provider` с `descriptor` и `owns_path` (остальные методы — по мере PR), `ProviderId`, `Env`, `registry` с четырьмя провайдерами (Desktop отдельно), `legacy()`, `Descriptor` и `Caps` со значениями таблицы 3.4.
- Не меняется: ни один вызывающий.
- Тесты: паритет `detect` ↔ нынешняя пара `(from_path, SessionSource::from_path)` на путях всех фикстур; порядок реестра (Desktop до Claude); object safety; тест-фиксация «что считается сессией Desktop» (сноска ¹).

**PR 2. Поле `provider` вместо `source`.** Рефакторинг, механика, M-L (основной объём — ~118 правок тестов).
- Цель: провайдер хранится, а не выводится.
- Что: `provider: ProviderId` в шести структурах и `SessionGroup` (раздел 4.3); рендер, walker, фильтр, сервер читают поле; все ветвления — через `legacy()`.
- Не меняется: вывод CLI, рендер, wire. `source` в выводе пока выводится из `legacy()`.
- Проверка: в тестах меняются только типы и конструкторы; golden PR 0 без дифа. Это отдельный PR, не смешанный с функциональными правками (04, ограничение 2).

**PR 3. Контракт 04.** Поведение, ломающее, S.
- Что: раздел 5 целиком: бейдж без суффикса, `CD` со своим цветом, `source` уходит из четырёх выводов, `provider` в `pick`; `launch-ccs.sh` скилла, `docs/cli.md`, `docs/use-cases.md`, README, SKILL.md, CHANGELOG (Breaking, четыре пункта).
- Проверка вручную: оверлей-пикер скилла (`launch-ccs.sh`) с новым бинарём возвращает выбор и код 0.
- Тесты: снапшоты рендера (`tests/render_snapshots.rs`), `tests/cli_list.rs`, `tests/cli_pick.rs`, golden PR 0 обновлён ровно этими изменениями.
- Перф-гейт: jq-нормализация перечисляет только эти поля.

**PR 4. Wire.** Поведение, аддитивное, S-M.
- Что: раздел 4.5: поле `provider` в трёх структурах, клиент с фолбэком, новое правило в шапке `wire.rs`. `docs/remote-hosts.md:14` требует одинаковую версию ccs на хостах; уточнить: достаточно общего `PROTOCOL_VERSION`.
- Тесты: golden v1 → новые структуры; новое → замороженный v1; запрет `deny_unknown_fields`; `tests/serve_stdio.rs`, `tests/remote_client.rs`.
- Проверка вручную: новый клиент против установленного 0.19.0 на Z270XX через `CCS_SSH` и наоборот.

**PR 5. Resume.** Рефакторинг, M.
- Что: `resume_plan`, `prepare_resume`, `prepare_fork`, `resolve_parent` (Case 1-4 из `src/session/mod.rs:526-575` переезжают сюда, поиск переходит на них в PR 9), `caps.fork/terminal/exec/remote_resume`; общий исполнитель из `src/resume/launcher.rs`. Удаляются `LauncherTable` и `dispatch_launch` (`src/resume/mod.rs:51-98`), `fork_applies` (`:103-105`), `runs_in_terminal` (`:26-28`), проверка Desktop в `src/main.rs:566-580`.
- Исполнитель по шагам, как `resume_inner` сегодня (`src/resume/mod.rs:169-196`): `p = provider(key)`; `(sid, key2) = p.resolve_parent(sid, key)`; `file_changed = key2 != key`; если `uuid` есть, `p.caps.fork` и не `file_changed` — `p.prepare_fork(key2, uuid)`: `Some(новый ключ)` значит форк, и дальше идут его id и ключ (проверку `should_fork_for_resume` делает сам Claude); иначе `p.prepare_resume`, затем `p.resume_plan`. После подмены файла форк запрещён: uuid принадлежит исходному файлу.
- Тексты ошибок берутся из `ResumePlan::Command.label`. Единственная смена текста: `opencode binary not found in PATH` → `Opencode binary not found in PATH` (сегодня у Opencode в этом месте нижний регистр, `src/resume/launcher.rs:520-531`, а в «exited with status» — `Opencode`); отдельным коммитом с правкой теста. `OpenApp` код выхода не проверяет.
- Не меняется: команды, аргументы, cwd-фолбэк, exec/child, `BOOTSTRAP_WINDOW`, остальные тексты ошибок.
- Тесты: чистые тесты `ResumePlan` для каждого провайдера вместо тестов `dispatch_launch`; `tests/resume_resolution.rs`, `tests/cli_resume_remote.rs`.

**PR 6. Отображение.** Рефакторинг, S-M.
- Что: бейдж, цвет, `ShortId` из `Descriptor` (`src/tui/render_search.rs:51-53, 892-957`); фильтр хитов Ctrl+G по `caps.agent_openable` вместо `contains('#')` (`src/agent_search.rs:583`); процессные кэши — в модули провайдеров. Префикс превью (`:59-80`) остаётся как есть и читает поле `provider` через мост: с `assistant_label` у Codex он сменил бы `Claude:` на `Codex:`.
- Не меняется: ни одного пикселя снапшотов, текст промпта Ctrl+G.

**PR 6b. Подписи и промпт.** Поведение, S.
- Что: префикс превью recent и свёрнутых групп из `assistant_label` (сегодня свой только у Opencode, остальные `Claude:`, `src/tui/render_search.rs:75-80`, применяется на `:734`, `:1232`; меняются строки Codex); подпись под-матчей из `assistant_label` (сегодня всегда `Claude:`, `:1376-1380`); промпт Ctrl+G перечисляет `display_name` провайдеров с `agent_openable` (сегодня «Claude Code / Codex», `src/agent_search.rs:116`).
- Тесты: снапшот, тест текста промпта.

**PR 7. Корни.** Рефакторинг, M.
- Что: `default_roots`, `claim_root`, `classify_root`, `RootKind`; `build_search_paths` (`src/lib.rs:39-62`) → `registry::default_roots`, `CCFS_SEARCH_PATH` → `classify_root`; walker (`src/session/mod.rs:383-424`) → `enumerate` провайдера-владельца.
- Не меняется: множество корней, глобов и найденных файлов. `Env::var` отдаёт пустую строку как есть, поэтому пустые `CODEX_HOME` и `CLAUDE_CONFIG_DIR` по-прежнему дают относительные корни `sessions`, `archived_sessions`, `projects` (`src/lib.rs:69-71, 85-87`), а Codex фактически выключен.
- Меняется только порядок корней: сегодня Claude, Codex, Desktop, Opencode (`src/lib.rs:47-56`), после — порядок реестра. От него зависят тай-брейки: первое совпадение имени в `find_session_file_in_paths` до PR 8, порядок матчей с равным timestamp внутри группы и `file_path` группы (берётся у первого матча, `src/search/group.rs:79-84`). Различие возможно только при равных timestamp или одинаковом UUID; слой 1 его нормализует (раздел 9.3).
- Тесты: инвариант I4 (множества и случай с пустыми переменными); отдельный тест фиксирует порядок `default_roots`.

**PR 7b. Пустые `*_HOME`.** Поведение, по желанию, S.
- Что: пустые `CODEX_HOME` и `CLAUDE_CONFIG_DIR` считаются незаданными, корни идут от `~/.codex` и `~/.claude`. Вероятно, это исправление, но вывод меняется, поэтому отдельно.

**PR 8. Чтение.** Рефакторинг, L.
- Что: `history`, `own_session_id`, `find_by_id`, `count_messages`, `show`, `detect_automation`, `latest_chain`. Уходят: `find_session_file_in_paths` (`src/session/mod.rs:430-500`) → `registry::find_by_id`; `is_path_like` с Opencode (`src/cli.rs:452-457`); `count_session_messages` (`src/search/group.rs:120-187`); `cli_show` и соседи (`src/cli.rs:408-870`: `cli_show` :408, `show_jsonl` :510, `show_jsonl_tail` :547, `show_opencode*` :777-870); прямой DAG мимо `latest_chain` (`src/tui/search_mode.rs:148`, `src/remote/server.rs:119`, `src/cli.rs:547-566`); общий построчный читатель (`src/dag/mod.rs:65` → `provider::jsonl`). Общие JSONL-читатели без имени провайдера: `session_id_for_resume` (`src/main.rs:131-143, 181-183`; зовут `run_resume` через `resume_session_id` :545 и `run_direct_resume` :669) → `detect(key).own_session_id(key)`, фолбэк на имя файла остаётся; `detect_session_automation` в `src/tui/state.rs:713` и `src/remote/server.rs:135` → `provider.detect_automation`.
- Тесты: `tests/cli_show.rs`, цепочки Codex (`history_base`), I5 на каждый метод. I5 для `find_by_id` — на фикстуре, где id есть и как `<sid>.jsonl` (в том числе вложенный под корнем Desktop), и в `audit.jsonl`: выигрывает `<sid>.jsonl`.

**PR 9. Поиск.** Рефакторинг, L, горячий путь.
- Что: `search_native` (`src/search/ripgrep.rs:253-271`, `:735-821`), `parse_hit`, `finish_hit`, глобы из корня (`:80-88`), слоты `OpCtx` вместо кэшей `MatchProcessor` (`:583-593`), провайдер из корня, кэш детекции на файл. Id Codex из имени роллаута (`src/search/message.rs:57-58`) → `self.own_session_id(file)`. Поиск переходит на `resolve_parent` из PR 5: Case 1 в Codex, Case 2-3 — общий помощник `provider::jsonl`, его зовут Claude и Desktop. Сегодня Case 2-3 работают для любого пути (`src/session/mod.rs:539-569`, `src/search/ripgrep.rs:825-835`). Под корнем без владельца маска хитов — `history_globs` провайдера файла, хиты в субагентах не отсекаются.
- Тесты: паритет выдачи, в том числе фикстура Desktop с субагентом и поиск по корню без владельца с хитом в субагенте; инварианты I1, I2 (I1 считает и `own_session_id`).
- Перф: полный набор, особое внимание T2 (время и RSS).

**PR 10. Recent и `ccs list`.** Рефакторинг, L, горячий путь.
- Что: `collect_recent_sessions` с Opencode-хуком (`src/recent.rs:1130-1188`) → `enumerate` → общая сортировка по mtime и квоты → `summarize` пачками (`collect_from_files`, `:1200`) с одним `&OpCtx`. `codex_cwd_for_path` (`:733-743, 892`) → `self.session_cwd`, в `RecentSession.cwd` только у `Within`-провайдеров и с канонизацией, как сегодня у Codex и Opencode (`:1042-1047`); у Claude и Desktop `cwd` остаётся `None`, `serve recent` не меняется. Квоты: кандидаты провайдера с `Native`-корнями (сегодня Opencode) идут вне квот manual и auto, со своей квотой `limit` на все его корни вместе и без общего усечения, как сегодня (`:1106-1126`, `:1166-1177`). `resolve_hits` Ctrl+G (`src/agent_search.rs:581-603`, сегодня `recent::extract_summary`) → `detect(file_path).summarize(Candidate)`. `ccs list` (`src/cli.rs:967-1072`, Opencode-хук `:977-1015`) → `enumerate` без квот → `list_row`.
- Не меняется: список recent, `list --limit 100000` побайтно.
- Тесты: паритет recent на фикстуре, где в Opencode больше `limit` сессий новее всех JSONL.
- Перф: T4, T8.

**PR 11. Проект.** Рефакторинг, M.
- Что: `ProjectScope`, `project_roots`, `session_cwd`. Уходят `derive_current_project_paths` (`src/tui/state.rs:241-266`), `codex_cwd_scope_supported` и чтение `CODEX_HOME` в TUI (`:270-331, 1139-1168`, `src/tui/search_mode.rs:202`), union `Codex | Opencode` в фильтре (`src/tui/state.rs:349-403, 574, 653`). `remote_project_matches` (`src/project_match.rs:41-55`) принимает `ProjectScope`. Метка группы — при сборке в потоке поиска, не в кадре и не в UI-потоке: `group_by_session` переезжает из `handle_search_result` (`src/tui/state.rs:1742`) в поток поиска, `BackgroundSearchResult` несёт готовые группы (раздел 4.3). `Exact` без `project_roots` (Desktop) локально под Ctrl+A не даёт ни одной сессии, как сегодня. Хинт `· Codex: ≤100` (`src/tui/render_search.rs:242-249`) строится из реестра; если его текст для нынешних провайдеров меняется, это отдельный коммит со снапшотом.
- Тесты: `project_match`, Ctrl+A (в том числе: сессии Desktop под Ctrl+A не попадают), инвариант I3, ноль вызовов `project_label` в `handle_search_result`.

**PR 12. Дерево и удаление моста.** Рефакторинг, M.
- Что: `load_tree` (`src/tree/mod.rs:75-188`), `caps.tree` для Ctrl+B, `--tree`, `tree` сервера. Удаляются `legacy()`, enum `SessionProvider`, тип `SessionSource`, тесты паритета. Codex сохраняет нынешнее поведение: `caps.tree = true`, `load_tree` — общий DAG (дерево пустое, как сегодня).
- Тесты: деревья Claude и Opencode, `tests/tree_parsing.rs`.
- Перф: накопительная проверка против бинаря до миграции (раздел 9.3).

**PR 12a. Codex без дерева.** Поведение, S. Делается, если не делается 12b.
- Что: `caps.tree = false` у Codex: Ctrl+B для него не показывается, `--tree` и `tree` сервера отдают `Err(no_tree)`. Сегодня они открывают пустое дерево.
- Перф-гейт: jq-нормализация перечисляет ответ `serve tree` для Codex.

**PR 12b. Дерево Codex.** Поведение, по желанию, S. Заменяет 12a.
- Что: линейная цепочка по номерам строк, `caps.tree` у Codex остаётся `true`.
- Тесты: дерево на роллауте с `history_base`.

**PR 13. Grok Build.** Поведение, L.
- Раздел 8. Критерий спеки проверяется буквально: `git diff --stat` по `src/` — два файла.

### 7.3. Судьба нынешних ветвлений

Карта для автора PR: каждый провайдер-специфичный сайт main и его место после миграции.

| Сайт на main | Станет | PR |
|---|---|---|
| `src/session/mod.rs:45-77` `SessionProvider`, `from_path`; `:16-41` `SessionSource` | `registry::detect`, поле `provider`; оба типа удалены вместе с мостом | 1, 2, 12 |
| `src/resume/mod.rs:51-98` `LauncherTable`, `dispatch_launch` | `prepare_resume` + `resume_plan` + общий исполнитель | 5 |
| `src/resume/mod.rs:103-105` `fork_applies`; `:169-196` `resolve_parent_session` и `file_changed` в `resume_inner` | `caps.fork` + `prepare_fork`; шаги исполнителя `resolve_parent` → `file_changed` → `prepare_fork` → `resume_plan` | 5 |
| `src/resume/mod.rs:26-28` `runs_in_terminal`; `src/main.rs:566-580` | `caps.terminal`, `caps.remote_resume` | 5 |
| `src/tui/render_search.rs:51-53, 892-957` цвета, бейдж, суффикс, `display_session_id` | `Descriptor`; суффикс удалён | 3, 6 |
| `src/tui/render_search.rs:75-80, 1376-1380` `Opencode:` / `Claude:` | `assistant_label` | 6b |
| `src/tui/render_search.rs:242-249` хинт `· Codex: ≤100` | из реестра: `Within`-провайдеры без `project_roots`, имена из `display_name` | 11 |
| `src/tui/state.rs:241-266` `derive_current_project_paths` | `project_roots` Claude | 11 |
| `src/tui/state.rs:349-403, 574, 653` project-фильтр, union `Codex \| Opencode` | `caps.project_scope` + `session_cwd` | 11 |
| `src/tui/state.rs:270-331, 1139-1168`, `src/tui/search_mode.rs:202` `CODEX_HOME` в TUI | `Root.owner` + `caps.project_scope`, `project_roots` | 11 |
| `src/project_match.rs:41-55` `remote_project_matches` | принимает `ProjectScope` | 11 |
| `src/search/ripgrep.rs:80-88` глоб `*.jsonl` для всех | `RootKind::Files { globs }` | 9 |
| `src/search/ripgrep.rs:253-271` диспетч на SQLite | `match root.kind { Files => rg, Native => owner.search_native }` | 9 |
| `src/search/ripgrep.rs:583-701` `MatchProcessor` | ядро: `--max-count`, пост-фильтр; провайдер: `parse_hit`, `finish_hit`; кэши — слоты `OpCtx` | 9 |
| `src/search/ripgrep.rs:904-1093` `extract_project_from_path`, `read_desktop_session_title` | `project_label`; заголовок из `local_xxx.json` остаётся меткой проекта Desktop, `summarize` у Desktop общий | 9, 10 |
| `src/search/message.rs:57-58` id из имени роллаута | `jsonl::parse_hit(self, …)` → `self.own_session_id(file)` | 9 |
| `src/session/mod.rs:383-424` walker | `enumerate` провайдера-владельца | 7 |
| `src/session/mod.rs:430-500` `find_session_file_in_paths` | `registry::find_by_id`, проходы `Exact` и `Mention` | 8 |
| `src/session/mod.rs:526-575` `resolve_parent_session_with` | `resolve_parent`: Case 1 → Codex, Case 2-3 → общий помощник для Claude и Desktop | 5, 9 |
| `src/recent.rs:1130-1188` `collect_recent_sessions` + Opencode-хук | двухфазный конвейер с одним `&OpCtx` | 10 |
| `src/recent.rs:733-743, 892` `codex_cwd_for_path` | `jsonl::summarize` → `self.session_cwd` при `Within`, канонизация в recent | 10 |
| `src/recent.rs:776-783` `middle_scan_needs` с `SessionSource::CLI` | признак ветки из провайдера | 10 |
| `src/main.rs:131-143, 181-183` `read_session_id_from_file`, `session_id_for_resume` | `own_session_id` провайдера, фолбэк на имя файла | 8 |
| `src/agent_search.rs:581-603` `resolve_hits` через `recent::extract_summary` | `summarize` провайдера | 10 |
| `src/tui/state.rs:713`, `src/remote/server.rs:135` `detect_session_automation` | `detect_automation` провайдера | 8 |
| `src/tui/state.rs:1742` `group_by_session` в UI-потоке | поток поиска, метка при сборке | 11 |
| `src/cli.rs:967-1072` `local_list`, `extract_session_metadata`, Opencode-хук `:977-1015` | `enumerate` без квот → `list_row` | 10 |
| `src/search/group.rs:120-187` подсчёт | `count_messages` | 8 |
| `src/tree/mod.rs:75-188` `from_file`, `from_opencode_file` | `caps.tree` + `load_tree` | 12 |
| `src/cli.rs:408-870` (`cli_show` :408, `show_jsonl` :510, `show_jsonl_tail` :547, `show_opencode*` :777-870), `:433-441` `line_number: None` | `show(anchor)`, `caps.line_numbers` | 8 |
| `src/cli.rs:452-457` `is_path_like` с Opencode | путь — `/` или `.jsonl`, остальное — `registry::find_by_id` | 8 |
| `src/tui/search_mode.rs:148`, `src/remote/server.rs:119`, `src/cli.rs:547-566` DAG напрямую | `latest_chain` | 8 |
| `src/dag/mod.rs:65` `codex_history::file_lines` | общий читатель в `provider::jsonl` | 8 |
| `src/agent_search.rs:113-131, 583` промпт, фильтр `#` | промпт из реестра; фильтр по `agent_openable` | 6, 6b |
| `src/lib.rs:39-62` `build_search_paths` | `registry::default_roots`; `CCFS_SEARCH_PATH` → `classify_root` | 7 |
| `src/remote/wire.rs:183, 258`, `src/tree/mod.rs:243`, `src/cli.rs:955` | поле wire, фолбэк на путь | 4 |
| `src/remote/server.rs:107-114` `in_project`, `:146-156` `wire_match` (`on_latest_chain`) | `caps.project_scope`, `latest_chain` | 8, 11 |
| `src/session/record.rs:89` Codex-ветка `from_value` | остаётся в общем парсере | — |

## 8. Grok Build: первый провайдер на новом интерфейсе

Подключается PR 13, после миграции. Формат — [02](../wayfinder/tickets/02-grok-format.md), примерка — [07](../wayfinder/tickets/07-paper-fit.md). Проверено на 28 локальных сессиях (`grok` 1.0.104) и по исходнику `xai-org/grok-build` (синк 2026-09-29).

### 8.1. Формат коротко

- Корень: `$GROK_HOME/sessions`, если `GROK_HOME` непустая, иначе `~/.grok/sessions`. Раскладка `<корень>/<группа>/<uuid7>/`. Группа — percent-encoding cwd; длиннее 255 байт — `{slug}-{blake3_16}` с файлом `.cwd`.
- Каталог — сессия, только если есть `summary.json`. id = имя каталога = `summary.info.id` = `params.sessionId`.
- Контент — `updates.jsonl`: конверт `{timestamp, method, params: {sessionId, update: {sessionUpdate: <tag>, …}, _meta: {eventId, agentTimestampMs, …}}}`. Метаданные — `summary.json`.
- Рядом лежат служебные `chat_history.jsonl`, `events.jsonl`, `rewind_points.jsonl`, `<группа>/prompt_history.jsonl`, `updates.jsonl.lock`, `updates.jsonl.wakatime`. Отсюда точный глоб `updates.jsonl`.

### 8.2. Методы

| Метод | Реализация |
|---|---|
| `descriptor` | `Grok`, `Grok Build`, `GB`, `Grok:`, `ShortId::UuidV7` (все id начинаются с `01a1`/`01a2`, префикс 8 бесполезен) |
| `owns_path` | содержит `/.grok/sessions/` или под `Env::var("GROK_HOME")` + `/sessions` |
| `default_roots` / `claim_root` | один корень `Files { globs: ["updates.jsonl"] }`, если каталог есть |
| `is_content_file` | имя файла ровно `updates.jsonl` |
| `session_key` | любой путь внутри каталога сессии → `<каталог>/updates.jsonl` |
| `own_session_id` | имя каталога сессии |
| `find_by_id` | `<корень>/*/<id>/summary.json` и `updates.jsonl` есть → ключ |
| `enumerate` | общий walk, `mtime` файла `updates.jsonl`; `summary.json` до top-N не читается |
| `summarize` | `None`, если `hidden`, `session_kind` начинается с `subagent` или нет настоящего промпта (10 из 28 локально). Заголовок: `generated_title` → `session_summary` → первый настоящий промпт. Время: `last_active_at` → `updated_at` → mtime |
| `list_row` | поля `summarize` + `count_messages` |
| `parse_hit` | белый список тегов: `user_message_chunk`, `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, `tool_call_update`; остальное → `None`. Промпт отбрасывается при `syntheticPrompt`, `hideFromScrollback`, `content._meta.bash_command`. Текст вставки — `content._meta.displayText`, иначе снять `<user_query>`; снять `<fork-context>`, `<resume-context>`. Картинки без текста. `tool_call` → `ToolUse`, `tool_call_update` → `ToolResult` из `content[]`; `rawOutput` и base64 в контент не идут. Время — `_meta.agentTimestampMs`, `uuid` — `eventId`, ветка — `head_branch` из слота `OpCtx` |
| `finish_hit` | `hidden` → `Drop`. Субагент → родитель: `subagent_fork` — `summary.parent_session_id`, `subagent` — `<корень>/*/*/subagents/<id>/meta.json` (индекс — слот `OpCtx`). `summary.json` — раз на файл |
| `count_messages` | после фильтра rewind: серии настоящих `user_message_chunk` + серии `agent_message_chunk`. `summary.num_messages` — число строк, не сообщений |
| `show` | строки = единицы `parse_hit`; строки с одним `eventId` сливаются. `Line` — номер строки, `Uuid` — первый `eventId`, `Tail(n)` — по выжившим после rewind |
| `session_cwd` | `summary.info.cwd` (совпал с декодом группы во всех 28) |
| `latest_chain` | `None`, если в файле нет `rewind_marker` (тег в конверте, не подстрока). Иначе `eventId` выживших строк |
| `project_label` | последний компонент декодированного имени группы, без IO; длинные имена — из `.cwd` с процессным кэшем |
| `resume_plan` | `Command { "grok", ["--resume", <uuid>], cwd: info.cwd → родитель → $HOME → /tmp }`. `Err` без `summary.json`: иначе grok пойдёт восстанавливать сессию с сервера xAI. Никогда `--restore-code` (откатывает репозиторий) и `--fork-session`. Только uuid: `--resume` принимает и заголовок |
| `load_tree`, `project_roots`, `prepare_*`, `history` | default |

`Caps`: `line_numbers: true`, `tree: false`, `fork: false`, `terminal: true`, `exec: true`, `remote_resume: true`, `agent_openable: true`, `project_scope: Within`.

Решения внутри модуля: `grok -p` (`session_kind: headless`) не тег automation — Claude `-p` и Codex `exec` тоже не тегируются; `session_cwd` — `info.cwd`, а не `source_workspace_dir`; хит в отмотанной ветке получает общий маркер `[fork]`, Enter открывает вершину (resume с сообщения у Grok невозможен).

### 8.3. Что трогает PR

- `src/provider/grok.rs` (новый; каталог, если разбор вырастет: фильтр rewind ~40 строк, percent-декод ~15). Зависимость для декода не нужна.
- `src/provider/registry.rs` — две строки: `#[path = "grok.rs"] mod grok;` и `grok::ID` выше `claude_desktop::ID`.
- `tests/fixtures/grok/.grok/sessions/<%2F…>/<uuid7>/{summary.json,updates.jsonl}`: обычная сессия; с `rewind_marker`; со вставкой (текст и картинка); пустая (только `hook_execution`); субагент с `<родитель>/subagents/<id>/meta.json`; `subagent_fork`; `updates.jsonl.wakatime` рядом. Случаи rewind — из тестов Grok `search_content_tests.rs:116`, `replay_tests.rs:356, 436`.
- `tests/fixtures/grok/contract.toml` (ожидания контрактного теста), строка golden-матрицы, документация.
- Не трогает: `Cargo.toml`, ядро поиска, TUI, `remote/`, `cli.rs`, `main.rs`.

### 8.4. Не проверено

1. **Формат после 2026-11-30** (переход на обвязку Cursor). С 2026-11-01 нет ни одной локальной сессии с промптом; пять декабрьских — без `updates.jsonl`, `summary.json` прежний, `chat_format_version: 1`. В бинаре 1.0.104 строки `updates.jsonl`, `rewind_marker`, `displayText`, `interjection` есть. Закрывает одна свежая сессия с промптом, вызовом инструмента, `/rewind` и `/fork`. **Это условие старта PR 13**; запуск требует логина и шлёт данные в xAI — решение пользователя (раздел 10.3).
2. Rewind на живых данных: проверен только на синтетике в форме теста Grok.
3. `/fork` и `--fork-session` (`session_kind: "fork"`, `parent_session_id`, `forked_at`): локальных примеров нет.
4. Запуск `grok --resume <uuid>` из ccs: exec, возврат в пикер, поведение без логина. Флаг подтверждён только `grok --help`.
5. Что `rawOutput` в `tool_call_update` дублирует `content[]`. На этом держится отказ от `rawOutput` в контенте.
6. Ветки без локальных примеров: `title_is_manual`, `hidden`, worktree-сессии (`source_workspace_dir`), длинные имена групп с `.cwd`.
7. Цена base64-строк до 3 МБ в поиске: ядро разбирает многомегабайтные события rg (`src/search/ripgrep.rs:839`) до отказа в `parse_hit`. Замер — в PR 13 (раздел 9.6).

## 9. Перф-гарантии

Решение [10](../wayfinder/tickets/10-perf-guardrail.md). Гейт из трёх слоёв: идентичность вывода (жёстко), A/B таймингов (локально), счётчики-инварианты (CI).

### 9.1. Baseline

M3 Pro, 36 GiB, `ccs 0.19.0`, `rg 14.1.1`, живой корпус: Claude 20 GB / 23 701 JSONL, Codex 908 MB. Desktop и Opencode на этом Маке нет. Ориентиры, не пороги.

| Сценарий | Время | Вывод |
|---|---|---|
| `search` редкий, fixed | 5.45 ± 0.16 s | голый rg 5.11 s: 94% времени — rg |
| `search gradle`, широкий | 12.38 ± 0.61 s, 718 MiB | голый rg 6.80 s; 249 тыс. матчей; ~22 µs кода ccs на матч |
| regex, кириллица | ~5.2 s | упирается в rg |
| `list --limit 50` | 41-43 s | читает все файлы последовательно (`src/cli.rs:967-971`, `:1031`); было до рефакторинга |
| `show --tail 10`: Claude 280 MB / Codex 73 MB / по id | 416 / 169 / 744 ms | |
| `serve --stdio`: recent / tree 280 MB / search | 2.25 / 1.33 / 7.39 s | тот же код, что старт TUI и загрузка дерева |

`dyn`-диспетчеризация не риск: ~2 ns на вызов против ~22 µs на матч; 20 вызовов на матч в T2 — ~10 ms (0.08%). Перф зависит от того, где стоит вызов (на матч или на файл) и что он делает (строки или IO).

### 9.2. Сценарии

| # | Сценарий | Прогоны | Что ловит |
|---|---|---|---|
| T0 | голый `rg --json` с запросом T1 по тем же корням | 1+5 | контроль шума: код ccs не участвует |
| T1 | `search NoSuchMethodError` | 1+5 | редкий запрос, 94% времени — rg |
| T2 | `search gradle` + RSS | 1+5 | главный детектор: работа на матч, рост структуры матча |
| T3 | `search --regex 'Concurrent\w+Exception'` | 1+5 | regex-режим |
| T4 | `list --limit 50` | 1+3 | читатели целого файла |
| T5 | `show <путь Claude 280 MB> --tail 10` | 1+10 | `SessionDag` на большом файле |
| T6 | `show <путь Codex 73 MB> --tail 10` | 1+10 | склейка истории Codex |
| T7 | `show <id> --tail 10` | 1+10 | поиск файла по id |
| T8 | `serve` `recent` limit 100 | 1+5 | скан recent на старте TUI |
| T9 | `serve` `tree` 280 MB | 1+10 | загрузка дерева |
| T10 | `serve` `search` редкий | 1+5 | обогащение групп |

Полный набор ~16 минут, quick (T0, T2, T5, T8, T9 и диф T2) ~4 минуты. Холодный кэш не входит: сброс требует `sudo purge`, а байты, которые читает rg, сторожит I4. Рендер не таймится, его сторожит I3.

### 9.3. Пороги

- **Вывод** (слой 1): base и head на одном снапшоте, вывод сравнивается побайтно и с порядком. `list`, `show`, `serve recent`, `serve tree` сравниваются как есть: их порядок детерминирован (`sort_recent_sessions_desc` — timestamp, затем путь, `src/recent.rs:1018-1024`; `show` идёт по истории). У `search --json` и `serve search` jq сортирует группы по (timestamp, session_id), а матчи внутри группы — по (timestamp, file_path, line_number): порядок групп с равным timestamp сегодня зависит от `HashMap` (`src/search/group.rs:60-112`), а матчей — от порядка корней. Построчная сортировка (`LC_ALL=C sort`) не годится: она прячет смену порядка, а ответ `serve search` — одна JSON-строка. Набор: T1-T10, категории запросов из `eval_set.example.json` ветки (кириллица, путь, slash-command, regex), `serve` (`recent`, `tree`, `search`), `list --limit 100000`. jq-нормализация перечисляет только намеренные изменения PR (PR 3: `source`, `ClaudeDesktop`; PR 4: поле `provider` на wire). Любой другой диф — провал.
- **Время** (слой 2): отношение медиан head/base по сценарию. ≤ 1.05 — проходит. (1.05; 1.10] — повтор в обратном порядке; проходит, если среднее двух отношений ≤ 1.10, с пометкой в гисте. > 1.10 — провал: чинить или обосновать перед пользователем.
- T0 сдвинулся больше чем на 5% — машина шумела, прогон повторяется целиком. Контроль — голый rg, а не T1: T1 идёт через код поиска, который меняет PR 9, и его сдвиг нельзя списывать на шум.
- **Память**: пиковый RSS ≤ 1.10 (для сценариев < 50 MiB допуск ±5 MiB).
- **Накопительно**: финальный бинарь против бинаря до миграции, каждый сценарий ≤ 1.10. Иначе десять PR по +4% проходят поодиночке.
- Почему 10%: σ/среднее 2-8%, +10% — не меньше 2σ даже для самого шумного (T9). Регрессии из 9.6 (+27% за `open` на матч, ×2 за двойной разбор) ловятся с запасом. Лишний `stat` на матч (+2%) — нет, его ловит I1.

### 9.4. Инварианты (слой 3, `cargo test`, CI)

- **I1.** Фикстурный поиск: K файлов, M ≫ K матчей. Детект провайдера, `own_session_id`, резолв родителя и текущего роллаута — ровно K раз.
- **I2.** Индекс Codex `Rollouts` строится не больше раза на Codex home за поиск.
- **I3.** Повторный рендер того же списка даёт 0 новых резолвов метки и детектов. Сегодня это не так: `src/tui/render_search.rs:75-79, 881-887, 1173, 1341`.
- **I4.** Для фейкового HOME со всеми раскладками множество (корень, глоб) из реестра равно сегодняшнему `build_search_paths` (`src/lib.rs:39-62`); то же с пустыми `CODEX_HOME` и `CLAUDE_CONFIG_DIR`. Сравнение по множеству: порядок корней меняется намеренно (PR 7) и фиксируется отдельным тестом. Ни один корень не префикс другого. Один спавн rg на корень (`src/search/ripgrep.rs:223`).
- **I5.** На время миграции: путь через trait равен старой свободной функции на фикстурах (паттерн parity-теста из `src/search/backend.rs` ветки `indexed-search-migration`).

Механика счётчиков: I1 и I2 — поле `#[cfg(test)] probe` в `OpCtx` с атомиками; счётчик на операцию не зависит от параллельных тестов и считает через потоки rayon. I3 — `#[cfg(test)] thread_local!`-счётчики в `registry::detect` и `project_label`: рендер идёт в одном потоке. Поэтому I1-I3 — юнит-тесты внутри `src/` (интеграционные тесты `cfg(test)` крейта не видят). I4 и I5 — где удобнее.

### 9.5. Харнес и корпус

- `scripts/perf-gate.sh --base <bin> --head <bin> [--quick]` (~150-200 строк, bash + hyperfine + jq): собирает снапшот, санирует env, гоняет hyperfine с `--export-json`, считает отношения, делает диф вывода, печатает вердикт. `scripts/perf-serve.py` (~25 строк) шлёт один запрос в `serve --stdio`, ждёт ответ с `id`, закрывает stdin. Rust-кода ноль.
- `bench-query` из ветки не переносим: мерит только поиск в процессе, требует утраченного eval-сета, добавляет публичную сабкоманду. Берём из ветки формат отчёта `docs/bench/*`, категории запросов и паттерн parity-теста. Eval-сет не восстанавливаем: идентичный вывод строже MRR.
- Снапшот: `~/.cache/ccs-perf/snap-<дата>/home/` через `cp -cR` (APFS clone, места почти не занимает; диск заполнен на 95%). Desktop — из `tests/fixtures/desktop_audit_session.jsonl` в настоящей раскладке; Opencode — копия `opencode.db` с Z270XX (1.4 MB) через `sqlite3 .backup`. `.grok` в снапшоте для A/B нет.
- Запуск: `env -i PATH=… HOME=$SNAP/home CCS_HOSTS=`, без `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, `CCFS_SEARCH_PATH`, `OPENCODE_DATA`, `XDG_*`. Живой корпус не годится: первый хит T1 при замере пришёл из транскрипта самого воркфлоу.
- Перед прогоном: load average < 6, питание от сети, нет живых `cargo`/`rg`/`ccs`. Оба бинаря release одним тулчейном; base — head предыдущего PR.
- Когда: baseline (A/A) перед PR 1; каждый PR миграции — полный набор перед мержем, quick — при итерациях; PR 12 — накопительная проверка. Вердикт — таблицей в гисте PR, описание PR остаётся одним предложением. Таймингов в CI нет: раннеры шумят на десятки процентов, приватный корпус туда нельзя.

### 9.6. Где реальные риски

По убыванию цены:
1. IO на матч вместо файла. Сегодня на матч — только строки; файл читается раз через кэши `MatchProcessor` (`src/search/ripgrep.rs:583-593`). `stat` на матч +2% на T2, `open` + чтение +27%, SQLite на матч — десятки секунд. Одно соединение с БД на поиск.
2. Потерянные кэши при переезде: глобальные кэши меток (`src/search/ripgrep.rs:20-32`), один `Rollouts` на поиск.
3. Смена корней и глобов. Для Grok главная: под `~/.grok/sessions` пять видов `*.jsonl`, 525 MB, из них `updates.jsonl` 494 MB. Глоб `*.jsonl` — в 25 раз больше чтения и дубли хитов. Корень-родитель — двойной скан.
4. Двойной разбор в читателях целого файла (`list`, `show`, `tree`, обогащение `serve`).
5. Чтение содержимого в `enumerate` до отсечения top-N (`src/recent.rs:1130-1143`): 23.7 тыс. открытий.
6. Рост структуры матча (124 тыс. `RipgrepMatch` в памяти на T2): ловит RSS T2. `ProviderId` — два слова вместо однобайтного `SessionSource`, ~2 MB на T2, в пределах допуска.

### 9.7. PR Grok

A/B на снапшоте без `.grok`: существующие провайдеры не замедлились. Плюс собственные числа Grok на снапшоте с `~/.grok` новой строкой baseline (порога нет, сравнивать не с чем), объём чтения вместо холодного замера и отдельный замер короткого запроса, попадающего в base64 (риск 8.4.7). Если он заметно дороже широкого Claude-запроса на сопоставимом объёме, `parse_hit` Grok отсекает строку по тегу `tool_call_update` до полного разбора JSON. Объём чтения: «bytes searched» из `rg --stats` по корням base и head плюс I4 (PR меняет корни, холодное время — это те же байты с SSD). Холодный прогон по желанию делает пользователь: `! sudo purge` перед прогоном, на Маке sudo просит пароль, агент его не запускает.

## 10. Риски и открытые вопросы

### 10.1. Риски дизайна

- **Нет исчерпывающего `match`.** Забытый `true` в `Caps` или забытый override компилятор не поймает. Защита — контрактный тест и golden-матрица; без них дизайн теряет главный плюс.
- **Trait широкий (~26 методов).** Обязательных 5. Признак, что форма не та: у трёх и более провайдеров переопределена половина default-ов ради одного и того же. Тогда — второй trait, не раньше.
- **Корни без владельца** (`CCFS_SEARCH_PATH`, большинство тестов) — второй путь поиска рядом с основным. Паритет PR 9 покрывает оба.
- **Аддитивное поле на wire** держится на том, что serde пропускает незнакомые поля. Закреплено тестом и запретом `deny_unknown_fields`.
- **Старый клиент покажет Grok как CC.** Осознанная деградация до обновления клиента: сессия доступна, ошибочен только бейдж.
- **`OpCtx` — type-map со слотами.** Ошибка типа слота проявится паникой в тесте, а не при компиляции. `Mutex` на карте слотов — короткая блокировка при первом обращении; горячий путь держит `Arc<T>`.
- **Мост `legacy()`** даёт для Desktop `(Claude, ClaudeDesktop)`, поэтому старые ветки ведут себя как раньше до своего PR. Риск — мост переживёт миграцию. PR 12 удаляет его вместе с enum-ом и `SessionSource`; после этого любое обращение к ним не компилируется.
- **Формат Grok после перехода на обвязку Cursor не проверен** (8.4.1). Если строки `updates.jsonl` изменились, меняется модуль Grok, а не интерфейс: теги идут по белому списку.

### 10.2. Решения, принятые при сборке спеки (08)

| # | Решение | Почему | Отвергнуто |
|---|---|---|---|
| 1 | PR 0 — `perf-gate.sh`, `perf-serve.py`, baseline и golden CLI, без `bench-query` | Решение 10 заменило перенос `bench-query` из драфта 06 | PR 0 из драфта 06 (перенос `bench-query`) |
| 2 | `source` уходит также из `search --json` и `show` summary | 04 удаляет ось «включая контракт CLI-вывода»; в 04 перечислены только `pick` и `list --json`, но `source` есть ещё в `src/cli.rs:26` и `:376`. Оставить его там — держать тип ради вывода | Оставить `source` в `search`/`show` с выводом из провайдера: ось живёт в контракте |
| 3 | Значение Desktop — `ClaudeDesktop` (PascalCase) | 04 оставил регистр на спеку; совпадает с нынешними `Claude`/`Codex`/`Opencode` | `claude-desktop`: второй стиль в одном поле |
| 4 | Тип `SessionSource` удаляется вместе с мостом и `SessionProvider` в PR 12 | Мост `legacy()` возвращает `SessionSource`, пока он есть, тип нужен; после PR 5 у типа остаются пользователи в recent (`src/recent.rs:776-783`) | Удалить тип в PR 2 или PR 5: мост не собирается; сменить мосту сигнатуру на `legacy() -> SessionProvider` + `is_desktop()`: лишняя правка ради удаления на семь PR раньше |
| 5 | Промпт Ctrl+G из реестра, префикс превью и подпись под-матчей из `assistant_label` — в PR 6b (поведение), а не в PR 6 | Текст промпта меняется (сегодня «Claude Code / Codex»); префикс превью у Codex сегодня `Claude:` (`src/tui/render_search.rs:75-80`), с `assistant_label` станет `Codex:`. PR 6 обязан не менять вывод | Всё в PR 6; временное `assistant_label: "Claude:"` у Codex до 6b: значение в `Descriptor` врёт между PR |
| 6 | Счётчики I1-I3: `#[cfg(test)]` в `OpCtx` и `thread_local!` в рендер-пути; тесты внутри `src/` | 10 оставил механику на спеку. Счётчик на операцию не путается с параллельными тестами; интеграционные тесты не видят `cfg(test)` крейта | Глобальные атомики (гонки между тестами), cargo feature `perf-probe` (ещё один режим сборки) |
| 7 | `.agents/skills/ccs/SKILL.md` правится вне PR | Каталог в `.gitignore:27`, в репозитории его нет | Трекать `.agents/`: чужие сгенерированные скиллы в репо |
| 8 | Условие старта PR 13 — свежая сессия Grok с `/rewind` и `/fork` | Формат после 2026-11-30 не проверен; без образца фикстуры описывают старый формат | Писать адаптер по формату 1.0.10x вслепую |
| 9 | Модули провайдеров объявляются в `registry.rs` через `#[path = "<name>.rs"]` | `mod x;` в файле не-mod.rs ищет `src/provider/registry/x.rs` (`E0583`); с `#[path]` обе строки регистрации в одном файле, модули в `src/provider/` | `mod` в `src/provider/mod.rs`: две строки в двух файлах, имена провайдеров в ядре; модули в `src/provider/registry/`: путь врёт о смысле |
| 10 | Помощники `provider::jsonl` — generic `P: Provider + ?Sized` | В default-методе `Self: ?Sized`, `&Self` не приводится к `&dyn Provider` (`E0277`) | Шестой обязательный метод `as_dyn(&self) -> &dyn Provider`: обвязка в каждом провайдере; `where Self: Sized`: метод пропадает из `dyn` |
| 11 | Маска хитов — `Descriptor.history_globs`, одна на глоб своих корней и на корни без владельца; `is_content_file` — только walker | Сегодня хиты в субагентах находятся и уходят к родителю по любому корню (`src/search/ripgrep.rs:612-614`); если бы `is_content_file` резал хиты под корнем без владельца, два пути поиска дали бы разную выдачу | Одно понятие для walker-а и поиска; отдельный метод `accepts_hit_file`: второй источник той же маски |
| 12 | `find_by_id` в два прохода: `Exact` по реестру, затем `Mention` | Сегодня точное `<sid>.jsonl` под любым корнем выигрывает у `audit.jsonl` (`src/session/mod.rs:430-460`); Desktop стоит в реестре до Claude | Отдельный порядок поиска по id: второй список провайдеров; два метода вместо параметра: шире trait |
| 13 | `resolve_parent` — единственный источник родителя: его зовут `finish_hit` и исполнитель resume; форк только без подмены файла | Сегодня `resume_inner` сам зовёт резолв и запрещает форк при `file_changed` (`src/resume/mod.rs:169-171`, `:103-105`) | Родитель в `finish_hit` и отдельно в `resolve_parent`: две реализации одного правила |
| 14 | `session_cwd` сырой; `summarize` кладёт его в `RecentSession.cwd` только при `Within`, канонизирует recent | Сегодня `cwd` есть только у Codex и Opencode, сервер не канонизирует (`src/remote/server.rs:107-114`); иначе `serve recent` начнёт отдавать `cwd` у Claude | Заполнять `cwd` у всех: меняет wire и вывод внутри рефакторинга |
| 15 | Группы и метки собираются в потоке поиска | Сегодня группы собирает UI-поток (`src/tui/state.rs:1742`); метки всех групп в UI-потоке — пауза на широком запросе. CLI уже считает метку всех групп (`src/cli.rs:124`) | Ленивая метка в `tick` для видимых групп: меньше IO, но ещё одна очередь запросов рядом с превью и мигание метки при прокрутке |
| 16 | Слой 1 сравнивает с порядком, jq упорядочивает только группы и матчи поиска; контроль шума — голый rg (T0); холодный замер Grok заменён объёмом чтения | Построчная сортировка прячет смену порядка; T1 идёт через код PR 9; `sudo purge` на Маке просит пароль | Сортировка строк (решение 10); T1 как контроль; тай-брейк порядка групп в коде отдельным PR до PR 0: полезен, но для гейта хватает jq |
| 17 | `Env::var` отдаёт пустую строку как есть; «пусто = нет» — PR 7b | Сегодня пустые `CODEX_HOME`, `CLAUDE_CONFIG_DIR` дают относительные корни (`src/lib.rs:69-71, 85-87`); PR 7 обещает те же корни | «Пусто = нет» в `Env` сразу: смена корней внутри рефакторинга |
| 18 | Codex в PR 12 сохраняет пустое дерево (`caps.tree = true`); скрыть дерево — PR 12a, настоящее дерево — PR 12b | Сегодня Ctrl+B и `serve tree` у Codex отдают пустое дерево (`src/tui/dispatch.rs:183-196`) | `caps.tree = false` прямо в PR 12: смена вывода внутри рефакторинга |
| 19 | `ResumePlan::Command.label` для текстов ошибок; `OpenApp` код выхода не проверяет | Тексты сегодня различаются по провайдеру (`src/resume/launcher.rs:405-416, 477-484`), `open -W` код игнорирует (`:578-585`). Единственная смена: `opencode binary not found` → `Opencode …` | Два поля (`label`, `missing_label`) ради регистра одной буквы; общий текст без имени: хуже ошибка |
| 20 | `launch-ccs.sh` принимает `provider:` или `source:` | Новый скрипт работает с любой версией бинаря; старый скрипт с новым бинарём сломан, это пункт CHANGELOG | Требовать только `provider:`: новый скрипт ломается со старым бинарём; не проверять ключ: слабее защита от обрезанного вывода |
| 21 | Контрактный тест — `tests/provider_contract.rs` по `registry::all()`, ожидания — `tests/fixtures/<name>/contract.toml` | Иначе новый провайдер правит третий файл в `src/`, и проверка PR 13 по `git diff --stat` не проходит | Таблица в `src/provider/contract.rs`: третий файл в `src/` |

### 10.3. Открыто для пользователя

Решения приняты агентами; ниже — места, где вкус пользователя может их перевернуть. Выбранный вариант стоит первым.

1. **Имя и бейдж Grok.** `Grok` / `GB`. Альтернативы: `GrokBuild`, `GR`.
2. **Цвета бейджей.** Цвет в модуле провайдера: регистрация не трогает TUI. Альтернатива — вся палитра в `render_search.rs`, тогда новый провайдер правит ещё один файл. Конкретные цвета CD и GB выбирает тот, кто пишет PR 3 и PR 13; критерий — отличим от `CLAUDE_AGENT_FG` `(255, 140, 90)` на тёмном фоне.
3. **Дерево Codex.** PR 12 сохраняет пустое дерево, затем либо PR 12a (флаг `false`, Ctrl+B скрыт), либо PR 12b (линейная цепочка). Совет — 12b. Альтернатива — 12a навсегда.
4. **Ручка или enum.** Ручка: `match` по провайдеру написать нельзя. Если важнее исчерпывающий `match` и подсказки компилятора, — enum и реестр из одного макроса.
5. **Регистрация.** Две строки в `registry.rs` без макроса, модуль через `#[path = "<name>.rs"]`, grep видит `mod`. Альтернативы: `mod <name>;` в `src/provider/mod.rs` без `#[path]` (две строки в двух файлах) или макрос (одна строка).
6. **Старый клиент и Grok-строки.** Показывать с бейджем CC, сессия доступна через сервер. Альтернативы: скрывать (параметр запроса и список на сервере) или поднять версию протокола и обновлять все хосты разом.
7. **`ccs list` и recent с разными счётчиками.** `list_row`, вывод не меняется. Альтернатива — `list` через `summarize` отдельным поведенческим PR; тогда `list_row` не нужен, а счётчики ветвлёных сессий Claude в `list` станут как в recent и в удалённом `list` (`src/cli.rs:910-933`).
8. **`grok -p` как automation.** Не тег. Если скриптовые пинги мешают в списке — тег `headless` через `Candidate.auto_by_path`, интерфейс готов.
9. **Сессии `grok -w` и Ctrl+A.** По `info.cwd`: worktree-сессии в фильтр репозитория не попадают. Альтернатива — `source_workspace_dir`.
10. **Порог перф-гейта.** +10% (предупреждение с +5%). Строже, +5% жёстко, — 15-20 прогонов на шумных сценариях, ~25 минут на полный набор.
11. **Полный набор на каждый PR.** ~16 минут локально. Альтернатива — полный только на baseline и в PR 12, в промежуточных quick (~4 минуты); риск — регрессия в `list`/`show` вскроется в конце.
12. **`ccs list` за 41 s.** Не чинить в рамках миграции, гейт его только фиксирует. Альтернатива — отдельный PR после PR 10, когда `list` уже идёт через `enumerate`.
13. **Свежая сессия Grok для проверки формата.** Нужна до PR 13 (раздел 8.4.1). Запуск требует логина `grok` и шлёт данные в xAI, поэтому агент её не делает. Альтернатива — писать адаптер по формату 1.0.10x и поправить после первой живой сессии.
