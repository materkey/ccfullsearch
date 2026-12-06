# ccs в общем тапе `materkey/apps`

## Overview

Сейчас ccs ставится только командой `brew install materkey/ccs/ccs`. Нужно, чтобы работала
и `brew install materkey/apps/ccs`, а старая команда не сломалась.

`materkey/homebrew-apps` — общий тап для всех инструментов (решение от 2026-11-10, принято
при выпуске recog, по образцу `umputun/homebrew-apps`). Сейчас в нём только
`Formula/recog.rb`. `materkey/homebrew-ccs` остаётся: на него ссылаются старые установки
и чужие инструкции.

Обе команды будут работать, если в каждом тапе лежит своя `Formula/ccs.rb` и каждый релиз
обновляет обе. cargo-dist (утилита, которая собирает релизы и публикует формулу) умеет
писать только в один тап. Этим тапом становится основной `materkey/homebrew-apps`, а
`materkey/homebrew-ccs` получает копию формулы через свою задачу публикации (custom
publish job) в том же workflow релиза.

Побочный эффект: если у пользователя подключены оба тапа, короткое имя `ccs` в Homebrew
становится неоднозначным, и `brew upgrade ccs` падает. Поэтому ccs перестаёт советовать
`brew upgrade ccs` и называет полное имя формулы.

Первая формула попадает в `materkey/apps` из следующего релиза, через задачу cargo-dist, а
не ручной копией 0.18.1. Так ни одна версия ccs из `materkey/apps` не советует короткое
имя, которое там уже неоднозначно, а обе задачи публикации проходят настоящую проверку уже
на первом релизе.

## Context (from discovery)

- `dist-workspace.toml`: `tap = "materkey/homebrew-ccs"`, `publish-jobs = ["homebrew"]`,
  `formula = "ccs"`, cargo-dist 0.34.0. Поле `tap` принимает одну строку.
- `.github/workflows/release.yml` генерирует `dist generate`, руками не правится (так
  записано в `.claude/skills/release-ccs/SKILL.md`). Задача `build-global-artifacts`
  выкладывает `ccs.rb` в артефакт `artifacts-build-global`. Задача
  `publish-homebrew-formula` клонирует тап с секретом `HOMEBREW_TAP_TOKEN` (создан
  2026-03-09), прогоняет `brew style --fix` и коммитит `Formula/ccs.rb` от `axo bot` с
  текстом `ccs X.Y.Z`, пушит один раз без повтора. GitHub Release создаёт задача `host`,
  `announce` только ждёт задачи публикации.
- Из того же `tap` cargo-dist пишет строку установки Homebrew в текст каждого GitHub
  Release (у v0.18.1: `brew install materkey/ccs/ccs`). `ccs.rb` лежит и среди файлов
  релиза.
- В `release.yml` уже сейчас `actionlint` находит 6 замечаний ShellCheck (строки 125, 153,
  197, 275 ×2, 308). Это сгенерированный код cargo-dist, их не чиним, но новых
  появиться не должно.
- Свои задачи публикации в cargo-dist 0.34: `publish-jobs = ["homebrew", "./<имя>"]` и
  переиспользуемый workflow `.github/workflows/<имя>.yml` с `on: workflow_call` и входом
  `plan`. Сгенерированная задача `custom-<имя>` зовётся с `secrets: inherit`, пропускается
  на пре-релизах, и `announce` ждёт её (шаблон `release.yml.j2`, строки 692–743 в v0.34.0).
- `materkey/homebrew-apps`: `Formula/recog.rb`, `README.md` с разделом на каждый
  инструмент. Локальная копия лежит в `~/projects/homebrew-apps`, recog пушит туда руками
  (`git pull --ff-only`, коммит `Update Recog to X.Y.Z`).
- `src/update.rs:47-58`: `is_homebrew_install` (путь содержит `/Cellar/`) и
  `ensure_not_homebrew`, которая отвечает `Run \`brew upgrade ccs\` instead.`. Тесты в том же
  файле (`ensure_not_homebrew_rejects_cellar_installs` и соседние). `serde_json` и
  `tempfile` уже в зависимостях.
- Homebrew 7.0.19, по исходникам `$(brew --repo)/Library/Homebrew`:
  - одинаковое имя формулы в двух тапах даёт `TapFormulaAmbiguityError` (`formulary.rb:622`).
    `Formulary.resolve` (через него работает `brew upgrade ccs`) перехватывает только
    `FormulaUnavailableError`, а эта ошибка наследует `RuntimeError`, поэтому
    `brew upgrade ccs` падает. `brew upgrade` без аргументов идёт по тапу из чека
    установки и работает;
  - доверие к тапам включено по умолчанию (`HOMEBREW_REQUIRE_TAP_TRUST`).
    `brew install a/b/x` доверяет формуле сам, если `x.rb` есть в тапе `a/b`
    (`trust.rb:106`). Поэтому вариант с переездом через `tap_migrations.json` отклонён:
    `materkey/ccs/ccs` перестал бы устанавливаться без `brew trust`;
  - тап, из которого поставлена формула, записан в `Cellar/<name>/<version>/INSTALL_RECEIPT.json`
    в поле `source.tap` (проверено на `azure/azd`).
- Скилл `release-ccs` ждёт, пока весь workflow Release закончится успешно, и только потом
  вручную запускает публикацию в crates.io. Если задача публикации упадёт, без правки скилла
  встанет и crates.io, хотя crates.io зависит только от GitHub Release, который создаёт
  `host`. При сбое скилл советует полный `gh run rerun <run-id>` (`SKILL.md`, около
  строки 106): он перезапускает и `host`, а `gh release create` на уже созданном релизе
  падает, и задачи публикации снова пропускаются.
- Скилл `release-ccs` пушит `main` до тега. `Cargo.toml` берёт `readme = "README.md"`, а
  страница версии на crates.io хранит README того релиза и больше не меняется.
- Упоминания тапа в репозитории: `README.md:22,48`, `docs/use-cases.md:240`,
  `CONTRIBUTING.md:66`, `CLAUDE.md` (раздел Release), `.claude/skills/release-ccs/SKILL.md`,
  `.claude/skills/ccs/SKILL.md:14`. CHANGELOG пишет скилл релиза из коммитов, в этом плане
  его не трогаем.

## Development Approach

- **testing approach**: Regular — код, затем тесты в той же задаче.
- complete each task fully before moving to the next
- make small, focused changes
- **CRITICAL: every task MUST include new/updated tests** for code changes in that task
- **CRITICAL: all tests must pass before starting next task** - no exceptions
- **CRITICAL: update this plan file when scope changes during implementation**
- run tests after each change
- maintain backward compatibility: `brew install materkey/ccs/ccs` и обновление старых
  установок из `materkey/ccs` работают как раньше
- коммиты: одна мысль на коммит (update.rs; задача публикации и скилл релиза;
  документация процесса; README и скилл ccs после релиза); в `homebrew-apps` — отдельный
  коммит в его репозитории
- имена новых тестов в форме given_when_then

## Testing Strategy

- **unit tests**: `src/update.rs` — как получается совет `brew upgrade` из чека установки
  (временный каталог с поддельным кегом).
- **CI-конфигурация**: тестов у YAML нет. Проверяем так: новый workflow проходит
  `actionlint` без замечаний, в `release.yml` после `dist generate` замечаний ровно те же 6,
  `dist plan` проходит, diff `release.yml` читаем глазами. Скрипт задачи-копии гоняем
  локально на поддельном тапе (Task 2).
- **приёмка в Homebrew**: чистые контейнеры `homebrew/brew` на Z270XX (Linux x86_64) после
  релиза, см. Task 6. e2e-тестов UI в проекте нет.

## Progress Tracking

- mark completed items with `[x]` immediately when done
- add newly discovered tasks with ➕ prefix
- document issues/blockers with ⚠️ prefix
- update plan if implementation deviates from original scope
- keep plan in sync with actual work done

## Solution Overview

```
 тег vX.Y.Z
     |
     v
 release.yml:  plan -> build -> host --+--> publish-homebrew-formula -----> homebrew-apps/Formula/ccs.rb  (tap из dist-workspace.toml)
                                       |
                                       +--> custom-publish-homebrew-ccs --> homebrew-ccs/Formula/ccs.rb   (копия, новое)
                                       |
                                       v
                                    announce (ждёт обе)
```

- Сгенерированная задача cargo-dist переключается на основной тап:
  `tap = "materkey/homebrew-apps"`. Из `tap` cargo-dist пишет и строку установки в текст
  GitHub Release, поэтому страница релиза, README и поддерживаемая cargo-dist задача
  смотрят на один тап. В `homebrew-apps` коммиты ccs будут от `axo bot` с текстом
  `ccs X.Y.Z`, а не в стиле `Update Recog to …`. Это допустимо.
- `homebrew-ccs` получает копию через свою задачу `custom-publish-homebrew-ccs`. Она
  берёт тот же `ccs.rb` из `artifacts-build-global` и прогоняет тот же `brew style --fix`
  с теми же исключениями. Формулы в двух тапах получаются одинаковыми по содержанию.
- Задача-копия безопасна при повторном запуске: если в тапе уже та же или более новая
  версия, она завершается успешно ещё до `brew update` и ничего не пишет.
- Используем тот же секрет `HOMEBREW_TAP_TOKEN`. Его доступ к `homebrew-apps` ты
  подтверждаешь до первого тега (Task 4).
- GitHub Release создаёт `host` до задач публикации, и crates.io зависит только от него.
  Скилл публикует crates.io, если `host` прошёл и релиз не черновик, какие бы задачи
  публикации ни упали. Обе задачи берут один `HOMEBREW_TAP_TOKEN`, поэтому вероятнее всего
  они упадут вместе. Упавшие задачи перезапускаются через `gh run rerun <run-id> --failed`.
- ccs при попытке `ccs update` на установке из Homebrew читает `INSTALL_RECEIPT.json` и
  советует `brew upgrade materkey/apps/ccs` или `brew upgrade materkey/ccs/ccs`. Если тап
  узнать не удалось, ccs называет обе полные команды и просит выбрать ту, из которой
  ставили.

## Technical Details

### `.github/workflows/publish-homebrew-ccs.yml` (набросок)

```yaml
name: Mirror Homebrew formula to materkey/homebrew-ccs

on:
  workflow_call:
    inputs:
      plan:
        required: true
        type: string

jobs:
  publish-homebrew-ccs:
    runs-on: ubuntu-22.04
    timeout-minutes: 10
    steps:
      - uses: actions/checkout@v6
        with:
          repository: materkey/homebrew-ccs
          token: ${{ secrets.HOMEBREW_TAP_TOKEN }}
          persist-credentials: true
      - uses: actions/download-artifact@v8
        with:
          name: artifacts-build-global
          path: ${{ runner.temp }}/dist-artifacts
      - name: Commit formula
        run: |
          set -euo pipefail
          src="$RUNNER_TEMP/dist-artifacts/ccs.rb"
          dst="Formula/ccs.rb"
          if [ ! -f "$src" ]; then
            echo "::error::ccs.rb is missing from artifacts-build-global"
            exit 1
          fi
          formula_version() { sed -n 's/^  version "\(.*\)"$/\1/p' "$1"; }
          version=$(formula_version "$src")
          [ -n "$version" ] || { echo "::error::cannot read version from $src"; exit 1; }
          if [ -f "$dst" ]; then
            current=$(formula_version "$dst")
            newest=$(printf '%s\n%s\n' "$current" "$version" | sort -V | tail -n 1)
            if [ "$newest" = "$current" ]; then
              echo "homebrew-ccs already has ccs $current (release $version); skipping"
              exit 0
            fi
          fi
          export PATH="/home/linuxbrew/.linuxbrew/bin:$PATH"
          brew update
          cp "$src" "$dst"
          brew style --except-cops FormulaAudit/Homepage,FormulaAudit/Desc,FormulaAuditStrict --fix "$dst" || true
          git add "$dst"
          if git diff --cached --quiet; then
            echo "homebrew-ccs already has this ccs $version formula"
            exit 0
          fi
          git config user.name "github-actions[bot]"
          git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
          git commit -m "ccs $version"
          git push
```

- Скачивается только `artifacts-build-global`, а не архивы всех платформ. Если `ccs.rb`
  там нет или в нём не читается версия, задача падает, а не «успешно» оставляет тап старым.
- Версия берётся из самой формулы. Вход `plan` нужен контракту cargo-dist, задача его не
  читает.
- Та же версия в тапе значит ту же формулу: sha256 в ней берутся из файлов этого релиза.
  Поэтому та же или более новая версия выходит с 0 до `brew update`, и повтор не зависит
  от сети Homebrew. `git diff --cached --quiet` остаётся страховкой.
- В `homebrew-ccs` пишет только релиз ccs, поэтому `git push` без повтора.
- Текст коммита `ccs X.Y.Z` следует истории `homebrew-ccs` (так коммитила задача
  cargo-dist).

### `dist-workspace.toml`

```toml
tap = "materkey/homebrew-apps"
publish-jobs = ["homebrew", "./publish-homebrew-ccs"]
```

`release.yml` после `dist generate`: в `publish-homebrew-formula` `repository:` становится
`"materkey/homebrew-apps"`, появляется задача `custom-publish-homebrew-ccs`
(`needs: plan, host`, `uses: ./.github/workflows/publish-homebrew-ccs.yml`,
`secrets: inherit`), а в `announce` — `needs` и условие на её результат. Других изменений
в diff быть не должно.

Сгенерированная задача пушит в `homebrew-apps` один раз, без повтора. Если в ту же минуту
recog запушит свою формулу, пуш отобьётся. Лечится `gh run rerun <run-id> --failed`:
задача заново клонирует тап.

`dist` 0.34.0 запускаем из архива релиза, скачанного в scratch-каталог, и в систему не
ставим.

### `src/update.rs`

```rust
/// How to upgrade this Homebrew install. Homebrew records the tap a keg came from in
/// `<keg>/INSTALL_RECEIPT.json` as `source.tap`. The formula lives in two taps, which
/// makes the short name `ccs` ambiguous, so the advice always uses a full name.
fn homebrew_upgrade_hint(exe_path: &Path) -> String
```

- кег — это `exe_path.parent().parent()` (`…/Cellar/ccs/<версия>/bin/ccs` → `…/Cellar/ccs/<версия>`);
- `source.tap` — непустая строка и не `homebrew/core` → ``Run `brew upgrade {tap}/ccs` instead.``;
- нет файла, JSON не разбирается, нет поля, `null`, `homebrew/core` →
  ``Run `brew upgrade materkey/apps/ccs` or `brew upgrade materkey/ccs/ccs`, whichever tap you installed from.``;
- `ensure_not_homebrew` возвращает `ccs is managed by Homebrew. {совет}`.

### Приёмка в контейнере (Z270XX)

```bash
ssh Z270XX 'docker run --rm homebrew/brew:latest bash -lc "brew install materkey/apps/ccs && ccs --version && cat \$(brew --cellar)/ccs/*/INSTALL_RECEIPT.json"'
```

Каждая проверка запускается в новом контейнере `--rm`. Старую версию из
`materkey/ccs` ставим так: `HOMEBREW_NO_AUTO_UPDATE=1`, `brew tap materkey/ccs`,
`git -C "$(brew --repo materkey/ccs)" checkout 62ad601` (коммит `ccs 0.18.1`),
`brew install materkey/ccs/ccs`, затем возвращаем тап на `main`. Список проверок — в Task 6.

## What Goes Where

- **Implementation Steps** (`[ ]` checkboxes): правки в этом репозитории, релиз и коммит в
  `~/projects/homebrew-apps` (пуш тега, пуш в тап и пуш README после релиза — после твоего
  подтверждения), проверки, которые агент может выполнить сам.
- **Post-Completion** (no checkboxes): что остаётся после первого релиза.

## Implementation Steps

### Task 1: ccs советует полное имя формулы для `brew upgrade`

**Files:**
- Modify: `src/update.rs`

- [x] добавить `homebrew_upgrade_hint(exe_path)`, который читает `source.tap` из `INSTALL_RECEIPT.json` кега
- [x] подставить совет в сообщение `ensure_not_homebrew`
- [x] тесты на известный тап: чек с `materkey/apps` → `brew upgrade materkey/apps/ccs`; чек с `materkey/ccs` → `brew upgrade materkey/ccs/ccs` (временный каталог `Cellar/ccs/0.18.1/bin/ccs`)
- [x] тесты на неизвестный тап: нет чека, битый JSON, `source.tap` равен `null` или `homebrew/core` → совет называет обе полные команды и не содержит короткого `brew upgrade ccs`; существующий `ensure_not_homebrew_rejects_cellar_installs` остаётся зелёным
- [x] `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test` — must pass before next task

### Task 2: релиз публикует формулу в `materkey/homebrew-apps` и копию в `materkey/homebrew-ccs`

**Files:**
- Create: `.github/workflows/publish-homebrew-ccs.yml`
- Modify: `dist-workspace.toml`
- Modify: `.github/workflows/release.yml` (только через `dist generate`)
- Modify: `.claude/skills/release-ccs/SKILL.md`

- [x] создать переиспользуемый workflow `publish-homebrew-ccs.yml` по наброску из Technical Details
- [x] в `dist-workspace.toml`: `tap = "materkey/homebrew-apps"`, добавить `./publish-homebrew-ccs` в `publish-jobs`
- [x] скачать `dist` 0.34.0 в scratch-каталог, запустить `dist generate`, проверить, что diff `release.yml` — только `repository: "materkey/homebrew-apps"` в `publish-homebrew-formula`, новая задача `custom-publish-homebrew-ccs` и её связь с `announce`
- [x] в скилле `release-ccs`, шаг 7: если `host` прошёл и `gh release view v{version}` показывает релиз не-черновик, crates.io публиковать, какие бы задачи публикации ни упали; в отчёте назвать каждую упавшую задачу и команду `gh run rerun <run-id> --failed --repo materkey/ccfullsearch`; проверять версию `Formula/ccs.rb` в обоих тапах; в отчёте и в «Important notes» назвать оба тапа (`publish-homebrew-formula` → `homebrew-apps`, `custom-publish-homebrew-ccs` → `homebrew-ccs`) и полные команды `brew upgrade`
- [x] в скилле `release-ccs`, около строки 106: `gh run rerun <run-id> --repo materkey/ccfullsearch` заменить на `gh run rerun <run-id> --failed --repo materkey/ccfullsearch` и написать почему: полный перезапуск повторяет `host`, его `gh release create` падает на уже созданном релизе, и задачи публикации снова пропускаются
- [x] проверка конфигурации: `actionlint .github/workflows/publish-homebrew-ccs.yml` без замечаний; `actionlint .github/workflows/release.yml` выдаёт те же 6 замечаний ShellCheck, что до правки (номера строк могут сдвинуться), и ни одного нового; `dist plan` проходит без жалоб на устаревший `release.yml` ⚠️ `dist generate` 0.34.0 пишет `uses: $/.github/workflows/publish-homebrew-ccs.yml` (синтаксис self-repository от GitHub), actionlint 1.7.12 его не знает и даёт одно новое замечание `[workflow-call]`; оставлено как есть, `release.yml` руками не правится
- [x] проверка скрипта задачи-копии локально, без сети и без настоящего тапа, в scratch-каталоге `<s>`:
  - вынуть блок `run:` шага `Commit formula` из yml байт в байт: `ruby -ryaml -e 'print YAML.load_file(ARGV[0])["jobs"]["publish-homebrew-ccs"]["steps"].find { |s| s["name"] == "Commit formula" }["run"]' .github/workflows/publish-homebrew-ccs.yml > <s>/publish.sh` (`yq` на Маке нет);
  - `git init --bare <s>/tap.git`, засеять его коммитом с `Formula/ccs.rb` 0.18.1; рабочий клон `<s>/tap` с `origin` на `<s>/tap.git`, не на GitHub;
  - `export RUNNER_TEMP=<s>`, формулу релиза класть в `<s>/dist-artifacts/ccs.rb` (`ccs.rb` из v0.18.1 через `gh release download`, с подменённой строкой `version`);
  - первой в `PATH` положить заглушку `brew`, которая пишет вызов в лог и выходит с 0: настоящие `brew update` и `brew style` на Маке не запускаются;
  - запускать `bash <s>/publish.sh` из `<s>/tap`. Ожидаемо: новая версия → выход 0 и новый коммит `ccs X.Y.Z` в `tap.git`; та же версия → выход 0, коммита нет, `brew` не вызывался; более старая → выход 0, тап не изменился; нет `ccs.rb` → выход 1; `ccs.rb` без строки `version` → выход 1
- [x] `cargo test` по-прежнему зелёный — must pass before next task

### Task 3: документация процесса называет оба тапа

**Files:**
- Modify: `docs/use-cases.md`
- Modify: `CONTRIBUTING.md`
- Modify: `CLAUDE.md`

- [x] `docs/use-cases.md:240`: `ccs update` на установке из Homebrew называет полную команду `brew upgrade <tap>/ccs`
- [x] `CONTRIBUTING.md:66` и раздел Release в `CLAUDE.md`: релиз публикует формулу в `materkey/homebrew-apps` (задача cargo-dist) и копию в `materkey/homebrew-ccs` (`publish-homebrew-ccs.yml`)
- [x] команду установки в README и в скилле `ccs` здесь не трогать: до первой формулы в `materkey/homebrew-apps` `brew install materkey/apps/ccs` не работает (Task 5)
- [x] `cargo test` зелёный — must pass before next task

### Task 4: релиз и раздел ccs в `materkey/homebrew-apps`

**Files (репозиторий `~/projects/homebrew-apps`):**
- Modify: `README.md`

- [x] до тега спросить тебя одним вопросом: может ли `HOMEBREW_TAP_TOKEN` писать в `materkey/homebrew-apps` (fine-grained PAT, Personal Access Token: добавить репозиторий с `Contents: Read and write`; классическому токену с `repo` ничего не нужно) и можно ли выпускать релиз — секрет проверен временным workflow: `git push --dry-run` с ним проходит в оба тапа, а с токеном задания отклоняется; релиз выпущен по твоей просьбе
- [x] выпустить релиз скиллом `release-ccs`: обе задачи публикации зелёные, в обоих тапах `Formula/ccs.rb` новой версии, на странице релиза строка Homebrew — `brew install materkey/apps/ccs` — v0.19.0
- [x] в `~/projects/homebrew-apps`: `git pull --ff-only`, добавить в `README.md` раздел `## ccs` (`brew install materkey/apps/ccs`, ссылка на репозиторий ccs, обновление `brew upgrade materkey/apps/ccs`, пометка, что `materkey/ccs/ccs` тоже работает)
- [x] закоммитить `Add ccs to the README`; пуш в `main` — после твоего подтверждения

### Task 5: README и скилл ccs показывают `materkey/apps`

**Files:**
- Modify: `README.md`
- Modify: `.claude/skills/ccs/SKILL.md`

- [x] начинать только когда в `materkey/homebrew-apps` лежит `Formula/ccs.rb` новой версии (`gh api -H "Accept: application/vnd.github.raw" repos/materkey/homebrew-apps/contents/Formula/ccs.rb | grep '^  version'`)
- [x] `README.md`: в Install показать `brew install materkey/apps/ccs`, ниже одной строкой сказать, что `materkey/ccs/ccs` тоже работает; совет про обновление — полное имя `brew upgrade materkey/apps/ccs` (или `materkey/ccs/ccs` для старых установок)
- [x] `.claude/skills/ccs/SKILL.md:14`: та же команда установки, что в README
- [x] в отчёте сказать, что страница этой версии на crates.io остаётся со старой командой `materkey/ccs/ccs` (она работает), а новая появится со следующим релизом
- [x] `cargo test` зелёный (тесты на текст README/скиллов, если есть, не сломаны); пуш в `main` — после твоего подтверждения

### Task 6: Verify acceptance criteria

- [x] новый контейнер: `brew install materkey/apps/ccs` проходит без `brew trust`, ставится `ripgrep`, `ccs --version` печатает новую версию, в `INSTALL_RECEIPT.json` `source.tap` равен `materkey/apps`, `ccs update` советует `brew upgrade materkey/apps/ccs` — Homebrew сам печатает «Trusted formula materkey/apps/ccs», подтверждения не нужно; ripgrep 16.0.0
- [x] новый контейнер: `brew install materkey/ccs/ccs` ставит новую версию как раньше
- [x] старая установка, полное имя: поставить 0.18.1 из `materkey/ccs` (см. Technical Details), подключить `materkey/apps`, `brew upgrade materkey/ccs/ccs` → версия выросла, `source.tap` остался `materkey/ccs`, `ccs update` советует `brew upgrade materkey/ccs/ccs`; здесь же `brew upgrade ccs` падает с «multiple taps» (подтверждает, зачем нужен Task 1) — сообщение: «Please use the fully-qualified name (e.g. materkey/ccs/ccs)», в списке оба тапа
- [x] старая установка, без аргументов: то же, но `brew upgrade` без имени → версия выросла, `source.tap` остался `materkey/ccs`
- [x] full suite: `cargo fmt --check && cargo clippy --all-targets --all-features -- -D warnings && cargo test`

### Task 7: [Final] Update documentation

- [x] сверить, что README и скиллы после Task 3 и Task 5 совпадают с тем, что показала приёмка
- [x] move this plan to `docs/plans/completed/`

## Post-Completion
*Items requiring manual intervention or external systems - no checkboxes, informational only*

- Если на первом релизе `publish-homebrew-formula` всё же упала на доступе к
  `homebrew-apps`: расширить токен и запустить `gh run rerun <run-id> --failed`.
  Задача-копия при повторе тоже безопасна: версию, которая уже стоит в `homebrew-ccs`, она
  пропускает, а более новую не откатывает.
- Если задача-копия падает из-за ошибки в своём же скрипте, `gh run rerun --failed` не
  поможет: перезапуск берёт workflow из коммита тега. Тогда починить workflow в `main`, а
  формулу этого релиза опубликовать руками: в клоне тапа
  `gh release download vX.Y.Z -R materkey/ccfullsearch -p ccs.rb -O Formula/ccs.rb --clobber`,
  `brew style --except-cops FormulaAudit/Homepage,FormulaAudit/Desc,FormulaAuditStrict --fix Formula/ccs.rb`,
  коммит в стиле тапа (`ccs X.Y.Z`), пуш — только после подтверждения владельца.
- Установки 0.18.1 и раньше по-прежнему советуют `brew upgrade ccs`. После обновления до
  нового релиза совет становится полным.
