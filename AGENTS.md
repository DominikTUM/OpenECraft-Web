# AGENTS.md

Guidelines for AI coding agents (and humans) working on OpenECraft – an EPLAN-style
electrical CAE editor in Rust (egui/eframe) that runs natively on Windows, Linux,
macOS and in the browser (WebAssembly).

## Build, test, lint

Run these before considering a change done. All of them must pass without warnings.

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
cargo clippy -p openecraft -p openecraft-parts-manager -p openecraft-website --target wasm32-unknown-unknown
```

- Speed budgets: `cargo bench -p openecraft-analysis --bench speed` measures open, edit + analysis
  refresh, drawing and switching a page and the full checks on the generated 1,000-page project and exits
  with an error over a limit (`-- all` or `-- 5000` adds the 5,000-page one, minutes and several
  GB of memory); CI's job `bench` runs the 1,000-page one, `bench.yml` both nightly and on the
  label `bench-5000` (`docs/architecture.md`, "Benchmarks")
- Frame budgets: `cargo bench -p openecraft-canvas --bench frame` measures a frame of the page editor
  (`Editor::ui` and egui's tessellation; pan, zoom, drag and two scales) on a page of the 1,000-page
  project and exits with an error over a limit (`-- 5000`, `-- big`: the page of 100,000 entities,
  `-- all`); CI's job `bench` runs the 1,000-page one, `bench.yml` all three nightly
- `cargo bench -p openecraft-analysis --bench reads` times every built-in check and report that still reads
  everything on the 2,000-page project: the lines of `openecraft/src/conventions/reads_everything.txt`,
  slowest first
- `cargo bench -p openecraft-core --bench storage -- 500 2000 5000` measures the project files on disk
  (today's split format, the line format, kind blocks) saved, opened and committed to git; no limits,
  not run by CI, over an hour at all three sizes (`docs/architecture/storage.md`)
- Desktop: `cargo run --release -p openecraft`
- Parts server: `cargo run -p openecraft-parts-server -- --token <secret>` (http://127.0.0.1:8090)
- Project server: `cargo run -p openecraft-project-server -- --token <secret>` (http://127.0.0.1:8091;
  `--web` serves its web page: projects read only, administration)
- Both servers also take `--config <file.toml>` with the settings of their options
  (`parts-server/parts-server.example.toml`, `project-server/project-server.example.toml`);
  a new option gets a key in the server's `settings.rs` `File` too
- Parts manager: `cargo run -p openecraft-parts-manager`; web: `cd parts-manager && trunk serve` (http://127.0.0.1:8082)
- Command line / MCP server: `cargo run -p openecraft-cli -- help`, `cargo run -p openecraft-cli -- mcp`
- Web: `cd openecraft && trunk serve` (dev server on http://127.0.0.1:8080), `cd openecraft && trunk build --release`
  (a release build of a page – editor, parts manager, website – uses the cargo profile
  `web`, optimised for size: `data-cargo-profile-release` in its `index.html`; the
  desktop builds keep `release`, optimised for speed)
- Website: `cd website && trunk serve --release` (http://127.0.0.1:8084), `cd website && trunk build --release`
  (`docs/website.md`); `cargo run -p openecraft-website` shows its demos in a window
- Windows installer: `powershell -ExecutionPolicy Bypass -File installer/windows/build.ps1`
  (Inno Setup 6, script `installer/windows/openecraft.iss`, output `target/installer/`);
  installer texts are in all four languages too (`[CustomMessages]`)
- Linux packages: `bash installer/linux/build.sh [tar.gz] [deb] [rpm] [appimage] [flatpak] [snap]`
  (desktop entries, MIME types and AppStream metainfo in `installer/linux/`, translated
  into all four languages; a new version needs a `<release>` in the metainfo)
- macOS disk image: `bash installer/macos/build.sh` (universal app bundles, output
  `target/installer/`)
- MCP bundle and registry entry: `python installer/mcp/build.py bundle` (the MCP
  server of the build machine as `target/installer/OpenECraft-MCP-<version>-<platform>.mcpb`,
  manifest `installer/mcp/manifest.json`); a published release enters its bundles in
  the official MCP Registry (`installer/mcp/server.json`, `.github/workflows/mcp-registry.yml`,
  `docs/releasing.md`); `.github/workflows/mcp-bundles.yml` builds the three bundles
  alone, started by hand
- Docker images of the servers and the web editor: `docker build -f
  installer/docker/Dockerfile --target parts-server|project-server|editor-web|website .`
  (the servers' settings in `installer/docker/*.toml`, the nginx sites of the editor and
  the website in `installer/docker/editor-web.conf` and `website.conf`; CI pushes them
  to ghcr.io on master and for release tags; `.github/workflows/docker-parts-server.yml`,
  `docker-project-server.yml`, `docker-web.yml` and `docker-website.yml` rebuild one
  image alone, started by hand: they only name their image and call `docker-image.yml`,
  and every image has a check script `installer/docker/check-*.sh` that CI runs too)
- The installer scripts and `trunk build --release` need cargo-about for the third-party
  licenses (`cargo install cargo-about@0.9.3 --locked --features cli`, configuration
  `installer/about.toml`); the installer scripts take the version from
  `[workspace.package]` of the root `Cargo.toml`, which every crate inherits
  (`version.workspace = true`)
- CI (`.github/workflows/ci.yml`) compiles the programs once per platform and the web
  pages once; the packages and the images take those builds (`OPENECRAFT_BIN_DIR` of
  the installer scripts) while the tests run beside them (`docs/releasing.md#jobs`)
- Releases: a tag `v<version>` builds a draft GitHub release (`docs/releasing.md`);
  user-visible changes reach `CHANGELOG.md` through `changelog.d` fragments (see Commits)
- The web target needs `rustup target add wasm32-unknown-unknown` and `cargo install trunk --locked`.

## Workspace layout

| Crate | Path | Purpose |
| --- | --- | --- |
| `openecraft` | `openecraft/` | Editor (desktop + web), built by trunk (own `index.html` / `Trunk.toml`): `App`, its `impl App` items and the composition of the crates below |
| `openecraft-base` | `crates/openecraft-base` | Foundation modules of the project model (geom, xml, zip, sexpr, xlsx, params, table, issue, keywords, formula, ttf, parallel, qr, units, uuid, raster, wallscan, fsys, sort_key, item_number, charset), re-exported by `openecraft-core` under their old paths (`openecraft_core::geom`, `openecraft_core::issue!`); depends on nothing else of the model; no UI |
| `openecraft-model` | `crates/openecraft-model` | The data model of a project below core: the project and its pages, symbols and symbol libraries, object ids, operations engine and undo history, structure, identity and names of devices, graphics, documents, properties and their schema, block formats, translation, the working copy; core re-exports its modules (`openecraft_core::model`); no UI |
| `openecraft-design` | `crates/openecraft-design` | The design functions below core: netlist and device index, potentials and wire numbers, edits (`ops`, macros, wire routing, boxes), electrical sizing, protection and short circuit, PLC, fluid, plugs and terminal strips, harnesses, panel layout, production and manufacturing, 3D routing, climate, building installation; feature methods on model types are extension traits (`panel::LayoutExt`); core re-exports its modules; no UI |
| `openecraft-core` | `crates/openecraft-core` | Headless project model on top of `openecraft-model` and `openecraft-design` (re-exported under their old paths): the analysis and the registry kinds of checks, reports and exports, rendering, SVG and 3D exports, report blocks, reviews and revisions, storage and the project store, sample and example projects, templates, simulation, the storage benchmark of the file formats (`benches/storage.rs`) |
| `openecraft-parts` | `crates/openecraft-parts` | Shared library: part model, function templates, CSV/JSON, catalog, EPLAN product groups, parts server API types, data portal rules (faceted search, lifecycle, update check), role based access control of both servers (`access`), the legal notice of who runs a web editor or a server (`legal`), the version history of `CHANGELOG.md` (`changelog`: editor and website) |
| `openecraft-analysis` | `crates/openecraft-analysis` | The built-in check and report registries (`checks::builtin`, `reports::builtin`), the analysis built with them (`builtin_analysis`, `checked_analysis`), the exports and `verify` that need them (`page_svg`, `pages_dxf`, `archive`), the speed benchmark (`benches/speed.rs`), the benchmark of what still reads everything (`benches/reads.rs`: the times of `openecraft/src/conventions/reads_everything.txt`) and the tests that need them (`tests/it`); core takes the analysis and the reports from its callers and never names them; depends on core, i18n and parts only |
| `openecraft-formats` | `crates/openecraft-formats` | The output and exchange formats with heavy dependencies, read from `openecraft-core`: PDF (fonts, PNG), DWG (`acadrust`), the glTF / STEP / IGES / IFC / JT / Parasolid exports of the panel layout and the harnesses, and the registry entries of these exports (`exporters::builtin()` is core's list with them inserted); the server side builds without it |
| `openecraft-integration` | `crates/openecraft-integration` | Enterprise integration: ERP, PLM and MCAD connectors, their field mappings, the bill of materials as data and the checks of the integration settings |
| `openecraft-harness-formats` | `crates/openecraft-harness-formats` | Harness exchange files: KBL (VDA 4964), the harness interface (JSON, wire processing list), the files of wire processing machines |
| `openecraft-dxf` | `crates/openecraft-dxf` | DXF drawings read into pages and symbols |
| `openecraft-dwg` | `crates/openecraft-dwg` | DWG drawings written and read (`acadrust`) |
| `openecraft-pdf` | `crates/openecraft-pdf` | PDF output (bookmarks, linked cross references, PDF/A, embedded fonts) and the comments read back from a PDF |
| `openecraft-epr` | `crates/openecraft-epr` | Projects of Elektroplanung (.epr) read: the container, its records, symbols and floor plans |
| `openecraft-epj` | `crates/openecraft-epj` | EPLAN project exports (.epj) read: the schematic pages with their devices, drawn with the symbols the export defines |
| `openecraft-kicad` | `crates/openecraft-kicad` | Exchange with KiCad: netlists, boards as devices, symbol libraries |
| `openecraft-freecad` | `crates/openecraft-freecad` | Exchange with FreeCAD: the panel layout as a macro, device positions read from a document |
| `openecraft-aml` | `crates/openecraft-aml` | AutomationML exchange of the PLC hardware |
| `openecraft-i18n` | `crates/openecraft-i18n` | Languages and UI translations (English, German, French, Spanish and 16 further languages); no dependencies |
| `openecraft-fonts` | `crates/openecraft-fonts` | Bundled Chinese, Japanese and Korean fonts (Noto Sans subsets, `subset.py`) and the order of the fallback fonts, used on screen (`openecraft-ui`) and in PDF exports (`openecraft-core`); no dependencies |
| `openecraft-step` | `crates/openecraft-step` | STEP, IGES, Parasolid and SolidCraft import (B-rep → part mesh) with the `monstertruck` CAD kernel (Parasolid parsed by `parasolid-core`, SolidCraft designs read by `openecraft_core::solidcraft`); kept out of `openecraft-parts` because of its size |
| `openecraft-scan` | `crates/openecraft-scan` | Floor plans on paper: pictures (PNG, JPEG, TIFF, …) and PDF pages (scans with their fax masks, drawings without text) read as grey images to put under a level; kept out of `openecraft-core` because of the picture decoders |
| `openecraft-edz` | `crates/openecraft-edz` | EDZ import (EPLAN Data Portal archives): unpacks the 7-Zip archive and reads its parts XML with `openecraft-parts`; kept out of `openecraft-parts` because of the 7-Zip dependency |
| `openecraft-jt` | `crates/openecraft-jt` | JT writer (panel layout export) and reader (part models) for triangle meshes |
| `openecraft-xt` | `crates/openecraft-xt` | Parasolid XT writer (panel layout export): meshes as faceted B-rep bodies; no dependencies |
| `openecraft-query` | `crates/openecraft-query` | Incremental query engine (roadmap 2.4): input keys with a fixed hash, recorded reads, memo with early cut-off, durability levels, cancellation token, recompute counters; no dependencies, no callers yet |
| `openecraft-jobs` | `crates/openecraft-jobs` | Jobs API (roadmap 2.5): `Runner` (injected spawn and notify, `inline()` without threads), `Ctx` (cancel check, progress, partial results), `Handle` (cancel, progress, partials, `Outcome`), `Slots` (a newer job of a key cancels the older), `remote` (named jobs with a text input and output for another instance of the module, roadmap 1.6); no dependencies, no UI code; `openecraft-canvas` `jobs` runs it on the editor's thread |
| `openecraft-api` | `crates/openecraft-api` | Extension API: `Plugin` trait, registry of commands, checks, reports, exporters and importers, external (process) plugins, built-in plugins, shared command parameters |
| `openecraft-auth` | `crates/openecraft-auth` | Access control of the servers: password hashes (Argon2), session tokens, throttled sign-in, JSON error answers, Active Directory / LDAP sign-in, identity providers outside the server (`external`: the `ExternalAuth` trait and its middleware, `jwks`: JWT and key set checks, `oidc`: OpenID Connect sign-in (Zitadel, Keycloak, …); Cloudflare Access is the first one), access settings file (roles and grants: `openecraft_parts::access`), configuration files of the servers (`server_config`, TOML) |
| `openecraft-client` | `crates/openecraft-client` | Requests to the parts and project servers and to Autodesk Vault (`vault`) and decoding of their answers (ehttp), shared by the UI client and the command line; `eplan` wraps the EPLAN Data Portal API as a read-only parts server |
| `openecraft-ui` | `crates/openecraft-ui` | Shared egui library: part tree / editor / previews, parts server client, file dialogs, language menu |
| `openecraft-shell` | `crates/openecraft-shell` | The shell of the editor as tables without UI code: commands, ribbon, panes (`dock`), workspaces, keys, mouse gestures, state colours; read by the editor and by the views of `openecraft-canvas` |
| `openecraft-assistant` | `crates/openecraft-assistant` | The AI assistant without UI: model providers (Anthropic, OpenAI and compatible services) and their streamed answers, the agent loop with approvals, the tools a host offers AI agents (`Host`; the editor's open project, the command line's file) and the MCP protocol of both; the editor's MCP endpoint for agents on this computer (`endpoint`); the agent programs of subscriptions (Claude Code, Codex, Gemini CLI) that run a request with the editor's tools (`program`) |
| `openecraft-session` | `crates/openecraft-session` | The open project of an application (`Session`): undo history, analysis with the checks and reports of the plugins, device index, saved state, the checks of the web editor in a worker of the page (`worker`, sent by `openecraft_ui::io::JobWorker`); the lighting results of its rooms (`lighting`); no UI |
| `openecraft-canvas` | `crates/openecraft-canvas` | The drawing views of the editor: page editor (`editor`), panel layout in 2D and 3D (`panel_ui`), lighting view (`lighting_ui`), background jobs; shared by the editor and the website; the frame benchmark (`benches/frame.rs`) and the picture tests' rasteriser (`raster`, test-only) |
| `openecraft-remote` | `crates/openecraft-remote` | The editor's link to a project server: the shared project, its sign-in and saves (`remote`, `server_save`), the projects to open at the start (`startup`); no window |
| `openecraft-panes` | `crates/openecraft-panes` | The panes, dialogs and tools of the editor outside its `App`: their state, drawing and helpers (`app::<pane>`, the counterpart of the editor's `app/<pane>.rs`, which keeps the `impl App` items), file io (`io`), the parts, mounting and wiring windows, insert center, vault, assistant, updater, autosave |
| `openecraft-site` | `crates/openecraft-site` | The pages of the website its build writes: symbol library with a page for every symbol, example projects with their sheets, documentation (Markdown of `docs/` and its translations), release notes with their feed, the content files of `website/content` (questions, guides, tools, reference tables, videos, comparisons), each in the frame of the site and in its languages, the pictures of links to the pages of the symbols and the examples, the page for a missing address, `llms.txt` and the days the pages last changed (`pages.tsv`); no UI (`docs/website.md`) |
| `openecraft-view` | `crates/openecraft-view` | Read-only views of a project shared by the editor's navigator and the project server's web page (pages by structure, devices and their places, page icons, `ProjectView`); no UI |
| `openecraft-web` | `crates/openecraft-web` | What the web pages of both servers share: `common.js` (texts, requests, sign-in, rights), `access.js` (roles, grants, directories), `web.css`, logo, `WebTexts` |
| `openecraft-parts-server` | `parts-server/` | Data portal server (axum; SQLite or JSON storage, users and roles, catalogs, files, history, web page) |
| `openecraft-project-server` | `project-server/` | Project server: shared projects, page locks for several users (axum, project files) |
| `openecraft-cli` | `cli/` | Command line and MCP server (AI agents) on top of `openecraft-core` |
| `openecraft-parts-manager` | `parts-manager/` | Standalone parts server maintenance app (desktop + web, own `index.html` / `Trunk.toml`) |
| `openecraft-website` | `website/` | The website of the project (`index.html`, `site.css`, `site.js`, built by trunk): live demos that run the views, checks, reports, commands and exports of the crates above in the browser (`docs/website.md`) |

- `docs/architecture.md` describes the crate graph, the layers inside `openecraft-core`
  and where a new feature goes; `openecraft/src/conventions/tests.rs` enforces the layer
  rules (`CORE_RULES`). Extend the table when you add or layer a module.
- Code needed by more than one executable belongs in a library crate under `crates/`,
  never duplicated.
  - `openecraft-parts` stays free of UI and platform dependencies (only `serde` /
    `serde_json`); pure logic such as 3D math (`vec3`) goes here.
  - `openecraft-core` holds everything about a project that needs no window, with the
    crates it is split into below it (`openecraft-model`: the data; `openecraft-design`:
    the design functions on it) and the format crates above it; the editor only adds the
    UI. None of them may depend on egui or an application crate. A data type goes to
    `openecraft-model`, a function on it to the lowest crate that has what it reads; a
    method of a feature on a model type is an extension trait there (`LayoutExt`).
  - The editor's panes, dialogs and tools keep their state, drawing and helpers in
    `openecraft-panes` (`app::<pane>`); the editor's `app/<pane>.rs` holds only the
    `impl App` items that join them to the window (roadmap 2.46 turns these into
    functions of the panes).
  - `openecraft-ui` holds egui widgets and platform code shared by the editor and the
    parts manager. It must not depend on an application crate.
  - `openecraft-shell`, `openecraft-session` and `openecraft-canvas` hold what the
    editor and the website both run: a view of the editor the website is to show
    moves there instead of being copied. They must not depend on an application crate.
  - `openecraft-api` depends only on `openecraft-core`, `openecraft-i18n`, `serde` and
    `serde_json`: no UI, no application crate, no `cfg(target_arch)` branches.
- API types and request paths of the parts server live in `openecraft_parts::api`, the
  requests in `openecraft-client`; change server and client together. The same holds
  for the project server with `openecraft_core::collab`, which also holds the merge and
  lock rules of shared projects.
- New crates are added to `[workspace] members` in the root `Cargo.toml`; the
  convention, glyph and catalog tests read that list, so their rules apply to every member.

## Extensibility – mandatory for every feature

OpenECraft is extended through `openecraft-api` (see `docs/plugins.md`). Plugins add
commands, checks, reports, exporters and importers to a `Registry`; the editor, the command line
and the MCP server take them from `Plugins`, so an extension is available everywhere
at once. New features must use and grow this system instead of bypassing it:

- A new check, report, export or function on the project is registered as an extension
  of a built-in plugin (`crates/openecraft-api/src/builtin.rs`, one plugin per area),
  not hard-wired into one front end. The built-in checks, report tables and exports of
  core are registry entries too (`openecraft_core::{checks, reports, exporters, importers}::builtin`,
  published by the plugins `project_checks`, `project_reports`, `project_exports`,
  `project_imports`):
  a new built-in one is a new entry there. Front ends never special-case a built-in
  plugin; they only show what `Plugins` offers.
- When a feature needs something a plugin cannot do yet (a new kind of extension such
  as symbols, importers or project events, or more data for an existing one), add the
  extension point to `Registry` first, consume it in every front end (editor, command
  line / MCP) and in the external protocol (`external.rs`, `docs/plugins.md`), then
  build the feature on it. Built-in and third-party plugins have the same powers.
- Command parameters use `openecraft_api::params` (`param`, `optional`, `Kind`); the
  built-in tools of `cli/` share it. Names of plugins, commands, checks, reports and
  exporters are snake_case and unique (`Plugins::add` refuses duplicates).
- Changes to the external protocol stay backwards compatible; a breaking change raises
  `API_VERSION`. Update `docs/plugins.md` with every change of the API.
- Extensions are tested like other code: register them in a `Plugins` in the test and
  run them through it (see `crates/openecraft-api/src/host/tests.rs`).

## Languages – mandatory for every feature

The app is available in **English, German, French and Spanish**. All four are required:
a feature, menu entry, dialog, message, tooltip, report heading or placeholder text is
not done until it is available in all of them.

It is also available in 16 further languages (`Lang::ALL`): Portuguese (Brazil), Italian,
Dutch, Polish, Czech, Russian, Ukrainian, Turkish, Swedish, Danish, Finnish, Hungarian,
Romanian, Chinese (Simplified), Japanese and Korean. Each has a catalog file in every
area folder, `crates/openecraft-i18n/src/catalog/<area>/<code>.tsv`
(`English<TAB>translation`); a text without a line there is shown in English. Add the
new texts of a feature to them too when you can (same placeholders and leading /
trailing spaces; the tests check this). Chinese, Japanese and Korean use the bundled
fonts of `openecraft-fonts`: after a translation into one of them gained characters,
run `crates/openecraft-fonts/subset.py` (see its header) or
`openecraft/src/glyphs/tests.rs` fails. A new language is a `Lang` variant, a
`<code>.tsv` in every area folder listed in `catalog.rs` and, for a script the bundled
fonts lack, a font in `openecraft-fonts`. Scripts written right to left or needing
complex shaping (Arabic, Hebrew, Indic scripts, Thai) cannot be drawn by egui.

- Write texts in English in the code and pass them through `openecraft_i18n`:
  `tr("Open")` for plain texts, `tr_fmt!("Saved {}", name)` for texts with `{}`
  placeholders (the translation may reorder with `{0}`, `{1}`), `tr_const!("…")` in
  `const` / `static` tables (translate with `tr(…)` where the text is shown), and
  `openecraft_core::issue!(severity, target, "Cable {} defined {} times", tag, n)` for
  the issues of a check (the template and its arguments are kept, `Issue::message()`
  translates where the issue is shown; plugin and generated texts use `Issue::plain`).
  Never build sentences from translated fragments (`"Macro " + tr("saved")`); translate
  the whole sentence, one catalog entry per variant.
- Every English text needs a line in `crates/openecraft-i18n/src/catalog/<area>/required.tsv`
  (`English<TAB>Deutsch<TAB>Français<TAB>Español`; `\n` and `\"` as in Rust source;
  `{}` placeholders must appear in every translation). The catalog is split by area,
  the crate group that shows the text (`editor`, `core`, `plugins`, `cli`, `ui`, `parts`,
  `website`; `common` for texts shown by several, see `openecraft_i18n::scan`), and every file is
  sorted by its English text, so that branches seldom change the same lines. Do not
  place or sort by hand: add the lines to any catalog file and run
  `cargo run -p openecraft-i18n --example tidy`, which moves each text to the file of
  its area and sorts the files (also the way to resolve a merge conflict in them). The
  catalog is checked by `cargo test`: all four languages present, placeholders equal,
  files sorted and texts in the file of their area, every literal passed to `tr` /
  `tr_fmt!` / `tr_const!` / `issue!` and every built-in symbol name is in the catalog,
  and all translated characters exist in the bundled fonts.
- `openecraft/src/conventions/tests.rs` fails for plain string literals passed to widgets
  (`ui.button("…")`, `.label("…")`, `.on_hover_text("…")`, `Window::new("…")`, …).
- Translate at the point where the text is shown, so that switching the language in
  View › Language (or the parts manager's toolbar) takes effect immediately. Texts
  that are stored in the project (user input, names of built-in forms) stay as they are;
  generated content (reports, title blocks, check messages) is translated when it is
  generated, `App` regenerates it when the language changes.
- Do not translate file formats, CSV headers of machine readable exports, JSON keys,
  part data and log messages.
- Language choice: stored by the apps (`language` key), otherwise the OS / browser
  language if supported, otherwise English (`openecraft_i18n::init`).
- The web editor is built without the catalogs of the 16 further languages (feature
  `lazy` of `openecraft-i18n`) and fetches the file of a language when it is used
  (`i18n/<code>.tsv` beside the page, written by a hook of `openecraft/Trunk.toml`;
  `openecraft_ui::io::load_language`); until then `lang()` stays the language before.
  Code that generates text in another language than the editor's (`with_lang`) has
  to ask for its catalog first.

## Unit tests – mandatory layout

**Unit tests never live inline in a module file.** Each module keeps its tests in a
separate file next to it:

```
openecraft/src/geom.rs        ← module code, ends with:
                            #[cfg(test)]
                            mod tests;
openecraft/src/geom/tests.rs  ← the tests, starting with `use super::*;`
```

Rules (for every crate of the workspace):

1. No `#[test]` functions and no `mod tests { … }` blocks in module files.
2. The module file declares its tests exactly as `#[cfg(test)]` followed by `mod tests;`
   (at the end of the file).
3. The test file is `src/<module>/tests.rs` and starts with `use super::*;` (it is a
   child module, so private items stay testable).
4. Test-only modules (e.g. `glyphs`, `conventions`) are declared in `main.rs` with
   `#[cfg(test)]` and follow the same layout: helpers in `src/<module>.rs`, tests in
   `src/<module>/tests.rs`.
5. When adding a new module with tests, create `src/<module>/tests.rs` right away – do
   not add an inline block "for now".
6. New behaviour gets a test. Bug fixes get a regression test.

These rules are enforced by `openecraft/src/conventions/tests.rs` – `cargo test` fails on
violations. Do not weaken or delete that test to make a change pass.

## Other conventions

- **Glyphs:** every character used in a string literal must exist in the bundled
  egui fonts. Native builds have no font fallback, so missing characters render as
  empty boxes (the browser hides the problem). `openecraft/src/glyphs/tests.rs` checks this for
  every workspace member; if
  it fails, pick a character the fonts contain instead of disabling the check. Keep
  the egui feature `monochrome_emoji_fonts` enabled.
- **eframe features:** default features are disabled in both app manifests; when changing
  the feature list keep `clipboard` (desktop copy/paste), `persistence`,
  `default_fonts` and `glow`.
- **Demo and example projects:** `crates/openecraft-core/src/sample.rs` (demo) and the
  example projects of `sample::EXAMPLES` (`sample/<example>.rs`, simplest first) are
  checked by `sample/tests.rs` (no check errors, no warnings). Keep them consistent when
  changing symbols, parts or checks. A new example gets the next level, an entry in
  `EXAMPLES` (title and description in the catalogs), a test of the features it shows
  and a row in the README table.
- **Rendering:** draw through the `render::Draw` trait so the canvas and SVG / print
  export stay identical.
- **Project folder:** a project opened from or saved to a `.oecproj` folder is saved on
  every change (no Save step; Save as makes a new folder); code that edits a project
  must not assume a Save follows, and must not write the folder files by hand
  (`store::layout`).
- **Undo:** every feature defines its operations and their inverses: a change of the
  project is a step of typed ops (`engine`, `TypedOp::inverse`), made through a command
  with a context body (`CtxSpec`, `Ctx`), `Session::edit_ops` / `edit_typed` /
  `apply_typed`, or a core function that takes a `&mut Project` run inside `Ctx::edit`
  (on a copy, its change recorded as ops). Nothing finds a change by comparing the open
  project afterwards: the conventions test fails a write that bypasses an operation
  (`legacy_mut()`, `track` / `track_as` / `amend`, a command without a context body).
  Derived state written beside an edit (device ids, structure boxes, cable glands, report
  block pages) joins the step of that edit (`History::track_ops`), so undo takes it back with it.
  Tests set up a project before the session is made, or write through ops or
  `Prj::test_edit()` (feature `test-support`).
- **Platform code:** keep `#[cfg(target_arch = "wasm32")]` branches confined to
  `crates/openecraft-ui/src/io.rs` and the `main.rs` files.
- **Command line / MCP:** every operation on the project is a command of a built-in
  plugin in `crates/openecraft-api/src/builtin/<area>.rs` (a new one is a `CtxSpec`
  entry: name, help text, parameters and a body that reads through `ctx.project()` and
  writes through `ctx.set` / `create` / `delete` / `ctx.edit`); the command
  line, the MCP server and the editor's Plugins tab take it from there, so add new
  functions there once. Only tools that need the session or the machine (project files,
  undo, exports to files, the parts server, plugins) are `Tool`s in
  `cli/src/tools/<area>.rs`. Help texts use `tr_const!` and need catalog entries; MCP
  clients get them in English.
- **Editor shell:** every function of the editor is a command of
  `crates/openecraft-shell/src/commands.rs` with a place in the ribbon, the backstage or View › Panes
  (`crates/openecraft-shell/src/ribbon.rs`); a tool is a pane (`ToolPane` in `crates/openecraft-shell/src/dock.rs`)
  shown by a command. The tests of both modules fail for a command without a place
  or a pane without a command. Icons are vector paths in `openecraft_ui::icons`
  (no new glyphs); state colours come from `crates/openecraft-shell/src/style.rs`.
- **Translated documentation:** the documents the website shows (`DOCUMENTS` of
  `crates/openecraft-site/src/docs.rs`: tutorial, installation, features, command
  line, plugins, servers) have a translation in `docs/de/`, `docs/fr/` and `docs/es/`
  (same path one folder deeper). Change the three translations with the document:
  same headings, code blocks, table rows, pictures and links (the tests of
  `openecraft-site` compare them and follow the links to sections), the names of the
  user interface as the catalog of the language has them (`docs/website.md`).
- **Website:** the demos of `website/` run the code of the library crates; never copy
  a view, a check or an export into it. Pages beside the main one are written by its
  build (`crates/openecraft-site`: symbols, examples, documentation, news) or are
  content files of `website/content/` with their texts in `openecraft-site`'s
  `texts.rs`; a tool of the site is a function of `website/src/tools.rs`. Texts of the page are written in English in
  `index.html` / `site.js` and listed in `website/src/texts.rs` (the tests compare
  both); what the page shows of the project comes from `Studio::call`
  (`website/src/studio.rs`, no UI code, unit tested).
- **Parts manager:** keep its editing rules (drafts, renames, unsaved changes) in
  `parts-manager/src/session.rs` (no UI code, unit tested); `app.rs` only draws.
- **Dependency APIs:** before writing or changing code that calls `egui`, `eframe`,
  `egui_tiles`, `wgpu`, `winit` or `axum`, look the API up at the version pinned in
  `Cargo.lock` (docs.rs, or a docs server such as `docs-mcp` when your agent has one)
  instead of relying on memory: these crates change their APIs between releases.
  `docs-mcp` finds items by the path where they are defined (`egui::ui::Ui`, not
  `egui::Ui`) and its signatures drop `mut` and closure arguments: check receivers,
  `&mut` parameters and closure types in the crate's source under `~/.cargo/registry`.
- **Style:** match the surrounding code; keep comments as sparse as the existing ones.

## Working on master

- Start from `master`. Claim an item on the board (https://github.com/users/nilres/projects/1)
  by a comment or by assigning it, before the work begins.
- Open a draft pull request into `master` with the label `agent` on the first day: one roadmap
  item per pull request, its description saying what was tested.
- Request the review of another contributor, a different one in turn.
- Approved pull requests labelled `ready` are merged in batches, after the full checks above
  pass on Windows and Linux.

## Commits

- Commit only when asked. Use an imperative summary line and a short body listing
  the changes.
- Never commit IDE folders (`.idea/` is ignored) or build output (`target/`, `dist/`).
- A user-visible change adds a fragment
  `changelog.d/<branch-key>.md` instead of editing `CHANGELOG.md`;
  `python changelog.d/assemble.py` moves the fragments into `CHANGELOG.md` before a
  release (`changelog.d/README.md`).
- Faster test loop: `cargo nextest run --workspace --profile quick` skips the slow tests
  listed in `.config/nextest.toml`; it never replaces `cargo test --workspace` as the
  gate above.
- Merging the base branch into a branch: when `CHANGELOG.md` is the only file with
  conflicts, keep the entries of both sides, commit and push; the tests and clippy do
  not have to run again for it. A conflict in any other file gets the checks above.
