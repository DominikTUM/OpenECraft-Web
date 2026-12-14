# Übergabe an die nächste KI / den nächsten Entwickler

Stand: 14.12.2026, ca. 20:00. Branch `saas/main` in **DominikTUM/OpenECraft-Web**
(Fork von nilres/OpenECraft, Version 0.1.6). Der Nutzer (Dominik) spricht Deutsch, will kurze
ehrliche Antworten, die Code-Kommentare und die Repo-Sprache sind Englisch bzw. Deutsch wie in
den vorhandenen Dateien. Antworten auf Deutsch.

## 1. Ziel

Der Nutzer will OpenECraft (Rust/egui-CAE-Editor für Elektroplanung, ~555k Zeilen, 45 Crates)
als **SaaS** betreiben: Microservices, Web-Anwendung (WASM-Editor), **k3s**, **Benutzerverwaltung**
und Mandanten. Der Fork ist sein eigenes Repo. Upstream soll weiter mergebar bleiben
(Änderungen hinter Traits, kleine Diffs in `routes.rs`).

Maßgebliche Dokumente (zuerst lesen):

- `saas/PLAN.md`: 9 Phasen (0 Fork/CI, 1 k3s, 2 OIDC, 3 Mandanten, 4 Postgres+S3, 5 Jobs,
  6 Portal, 7 Betrieb/Billing/DSGVO, 8 Härtung).
- `saas/ANALYSE.md`: gemessene Codegrößen, Servercode ist nur ~2,7 % (parts-server 7,5k,
  project-server 4,6k, auth 2,2k Zeilen), Zerlegungsvorschlag, offene Prüfpunkte.
- `saas/LOCKING.md`: Refactoring des globalen Mutex im Project-Server mit Ausgangswerten,
  Invarianten, Schritten und Tests. **Das ist die aktuelle Arbeit.**
- `AGENTS.md`: Repo-Regeln (siehe 5.).

## 2. Was fertig ist (alles gepusht außer der letzte Punkt)

| Commit | Inhalt |
| --- | --- |
| 96137f9, 92b43cb | CI aufgeräumt: `discord.yml`, `mcp-registry.yml` entfernt. `release.yml` **muss bleiben** (ein Convention-Test liest sie). |
| 593277c, fb08ddf | `deploy/`: Kustomize (base, overlays dev/prod), k3d, ArgoCD, Terraform (Hetzner, Platzhalter; **nicht validiert**, kein terraform in der Sandbox). |
| 7431f0f | `saas/ANALYSE.md`. |
| df7436b | `openecraft-auth::external`: Trait `ExternalAuth`, Middleware, `Outcome`, `Incoming`; Cloudflare Access implementiert ihn. |
| 4db9395 | `openecraft-auth::jwks` (JWT/JWKS, RS256, KeyCache) und `oidc` (`OidcAuth`, `OidcConfig`, Discovery, Claims, Gruppen aus Liste/Text/Objekt). `access.json` kennt `oidc`; nur ein externer Provider (Cloudflare **oder** OIDC). |
| 0efe86a | `ProjectStore`-Trait im Project-Server (`Server.store: Box<dyn ProjectStore>`). |
| cc2a07f | `saas/LOCKING.md` (Plan). |
| 4d0855a | Schritt 0: `project-server/src/locking.rs` (Warte-/Haltezeit je Aufrufstelle, Warnung ab 100 ms) und Lasttest `load::tests::lock_baseline` (ignoriert). |
| 3a432ae, 8d51eb3 | Schritt 1: `Auth {users, access, throttle}` und `Server {store, sessions, views}` mit je eigenem Lock; `authenticate()`; Regressionstest. |
| (letzter Commit) | Schritt 2 (Teil): `Store::reserve_ids` schreibt nur noch die State-Datei. **Tests grün (84), Clippy sauber, aber nicht gepusht/gemessen, als der Nutzer unterbrach.** Der Push gehört zu dieser Übergabe. |

## 3. Messwerte (Release, 1.000 Seiten, 2 Kerne; `saas/LOCKING.md` hat die Tabelle)

- Save einer Seite im großen Projekt: p50 ~520–650 ms, Lock gehalten Ø 356 ms.
- Öffnen: ~290 ms, Lock gehalten Ø 224 ms (**vor** Schritt 2; neu messen).
- Status eines kleinen Projekts während Saves des großen: p95 ~316–329 ms. Das ist das Problem.
  Nach Schritt 1 sitzt die Wartezeit im Handler `status` (braucht das `Server`-Lock). Beseitigt
  wird sie erst vom **Lock pro Projekt (Schritt 5)**. Ziel: unter 5 ms p95.
- Messrauschen zwischen Läufen etwa 15 %.

## 4. Nächste Schritte (Reihenfolge in `saas/LOCKING.md`, Abschnitt 4)

1. **Schritt 2 abschließen:** Lasttest wiederholen (`cargo test --release -p openecraft-project-server -- --ignored --nocapture lock_baseline`) und das Ergebnis unter „Ergebnis“ in `LOCKING.md` eintragen. `open` klont außerdem noch das Projekt für den Snapshot (kommt mit Schritt 3).
2. **Schritt 3 `Arc<Project>`:** `Entry.project` und `past` als `Arc<Project>`, Snapshots/Views ohne Vollklon.
3. **Schritt 4:** `History` in eigenes `Mutex`, `Sessions::expire` als Hintergrund-Task plus Prüfung in `touch`.
4. **Schritt 5:** `Projects`-Registry mit `Slot` je Projekt (tokio-Mutex), Sessions/Locks/View-Cache im Slot, globaler Session-Index, `create` reserviert den Namen vor dem Schreiben, Merge und Schreiben in `spawn_blocking`.
5. **Schritt 6:** `ProjectBackend` mit `FsBackend` und `PgBackend` (Postgres: Seiten als Zeilen, Save in einer Transaktion; Sessions/Locks in Tabellen). Der Nutzer wollte ausdrücklich eine Datenbank im Hintergrund statt Datei-Locking; vereinbart wurde, sie **nach** den Schritten 1–5 zu bauen, weil sie das Rechnen im Prozess (`changes`, `save_plan`, `merge`) nicht ersetzt.
6. Danach Phase 3 (Mandanten): Empfehlung **eine Project-Server-Instanz pro Mandantengruppe** (Weg 1), `tenant-service` (axum), Tenant-Claim im OIDC (fehlt noch, `Identity` hat kein Tenant-Feld). Die Entscheidung Weg 1 vs. gemeinsamer Server mit Scoping hat der Nutzer noch nicht bestätigt.
7. Offen aus Phase 2/6: Login des WASM-Editors per PKCE, damit er das OIDC-Token mitschickt.

## 5. Regeln und Fallstricke

- **AGENTS.md:** Tests liegen in `src/<modul>/tests.rs` (Modul endet mit `#[cfg(test)] mod tests;`), nie inline. Neue Crates/Module in die Tabelle von `AGENTS.md`. Texte laufen durch `openecraft_i18n` (4 Pflichtsprachen), Convention-Tests dürfen nicht abgeschwächt werden. Änderungen sichtbar für Nutzer: Fragment in `changelog.d/<name>.md`. **Nur committen, wenn der Nutzer es verlangt** (er hat Commit/Push in dieser Sitzung jeweils verlangt oder bestätigt).
- **Gate:** `cargo test --workspace`, `cargo clippy --workspace --all-targets`, wasm-Clippy. In dieser Sitzung liefen nur `-p openecraft-auth -p openecraft-parts-server -p openecraft-project-server` und `cargo test -p openecraft conventions`. Den Workspace-Lauf und wasm-Clippy hat noch niemand ausgeführt.
- **Lock-Reihenfolge im Project-Server:** `Server` vor `Auth` ist erlaubt, **nie** `Server` nehmen, während `Auth` gehalten wird. Nichts Wartendes (Datei, Netz) unter `Auth`. Kein `std`-Guard über ein `await`.
- **Tests mit gehaltenem Lock:** std-Mutex in einem eigenen Thread halten und Anfragen mit `tokio::spawn` auf einer Multi-Thread-Runtime stellen, sonst blockiert der Test sich selbst (einmal passiert, endete im Hänger).
- **Sandbox:** kein Docker, kein k3d/kubectl/terraform. `cargo` geht. Erster Release-Build ~18 Minuten, danach schnell. `--offline` nur, wenn die Crates im Cache sind. Der Aufruf von `cargo test -p openecraft` baut den Editor (~20 Minuten). Foreground-Befehle brechen nach 10 Minuten ab, lange Läufe mit `timeout` oder im Hintergrund.
- **GitHub:** Der Proxy blockiert Schreibzugriffe auf die GitHub-API (Fork anlegen ging nicht, der Nutzer hat manuell geforkt). Push per git geht. Das Repo wurde von `openecraft-web` in `OpenECraft-Web` umbenannt, `git push` zeigt eine „moved“-Meldung, die harmlos ist.
- **Nicht verifiziert:** Terraform und Kustomize, Docker-Images unter `ghcr.io/dominiktum/…` (erst nach dem ersten CI-Lauf prüfbar), die Branch-Schutzregel für `saas/main` (setzt der Nutzer in GitHub), echter OIDC-Provider (nur simulierter Issuer in den Tests).
- **Entscheidungen, die gelten:** kein gemeinsamer Trait für den ganzen Login, nur `ExternalAuth` ist geteilt (die Rechte-Typen unterscheiden sich je Server). Tenant-Claim bewusst noch nicht im Code. Ein Actor pro Projekt wurde verworfen (zu große Diffs in `routes.rs`).

## 6. So macht man weiter

```bash
git clone https://github.com/DominikTUM/OpenECraft-Web && cd OpenECraft-Web && git checkout saas/main
cargo test -p openecraft-project-server            # 84 Tests, sollten grün sein
cargo clippy -p openecraft-project-server --all-targets
cargo test --release -p openecraft-project-server -- --ignored --nocapture lock_baseline
```

Dann `saas/LOCKING.md` Abschnitt 4 und diese Datei lesen, Schritt 2 mit der Messung beenden,
Schritt 3 beginnen.
