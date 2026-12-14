# Code-Analyse und Vorschlag für den Service-Schnitt

Stand: 14.12.2026, Basis `master` 10d038a (v0.1.6). Gemessen mit `wc -l` auf allen
`*.rs`-Dateien (ohne `target/`), Abhängigkeiten aus den `Cargo.toml` der Workspace-Mitglieder,
Routen und Zustand aus dem Quelltext der beiden Server gelesen.

## 1. Kernbefund

Von rund **555 000 Zeilen Rust** ist nur ein kleiner Teil Server-Code:

| Gruppe | Crates | Zeilen | Anteil |
| --- | --- | --- | --- |
| Domänenkern (Bibliothek) | core 88,6k, design 71,5k, model 49,6k, analysis 44,7k, base 17,0k | ≈ 271 000 | 49 % |
| Erweiterungs-API und CLI | api 39,2k, cli 14,4k, assistant 4,0k | ≈ 58 000 | 10 % |
| Editor / Oberfläche (egui, läuft auch als WASM) | openecraft 48,5k, panes 33,1k, canvas 29,2k, ui 10,1k, shell 7,8k, session 7,7k, remote 5,7k | ≈ 142 000 | 26 % |
| Formate und Austausch | formats, pdf, dwg, dxf, step, epr, edz, kicad, … | ≈ 40 000 | 7 % |
| **Server** | parts-server 7,5k, project-server 4,6k, auth 2,2k, web 0,5k | **≈ 14 800** | **2,7 %** |

Der Editor rechnet im Browser (Checks, Auswertungen, Zeichnen, 3D). Die Server speichern, teilen
und sperren nur. **Ein Zerlegen in Microservices betrifft damit rund 15 000 Zeilen, nicht
555 000.** Der Domänenkern bleibt eine Bibliothek, die Client, Server und Worker gemeinsam
einbinden (`core -> model, design, base, parts, query`; keine UI-Abhängigkeit, die Schichten werden
von `openecraft/src/conventions/tests.rs` erzwungen).

## 2. Befunde an den Servern

**Parts-Server** (`parts-server/`, 7,5k Zeilen)
- Hängt nur an `openecraft-parts`, `-auth`, `-i18n`, `-web`; **nicht** am Domänenkern. Sauberste Naht.
- Speicher hinter einem Trait-artigen `Store` mit zwei Backends (`storage/json.rs`, `storage/sqlite.rs`).
- Zustand im Prozess: `Arc<Mutex<Store>>`, `Arc<Mutex<AccessFile>>`, Login-Drosselung (`Throttle`).
- Rund 45 Pfade, davon etwa ein Drittel Identität (login, logout, register, users, approval,
  sessions, directories, access, groups); der Rest ist Katalog/Teile/Dateien/Historie/Dashboard.

**Project-Server** (`project-server/`, 4,6k Zeilen)
- Hängt am Kern: `core::{model, collab, store::split_folder, inspection, index}`, dazu `analysis`, `view`.
- **Alle Projekte werden beim Start vollständig in den Speicher geladen**
  (`Store::open` liest jedes Projekt, `projects: BTreeMap<String, Entry>`), dazu je Projekt die
  letzten 16 Revisionen (`KEPT_REVISIONS`, `past`).
- **Ein globaler `Arc<Mutex<Server>>`** schützt Store, Sessions, Benutzer, Rechte, Drosselung und
  Ansichten zugleich. Das Guard wird pro Anfrage genommen und im Save-Handler über die gesamte
  Zusammenführung und Sperrentscheidung gehalten (`routes.rs`, `save`). In `routes.rs` stehen 40 `async fn`, aber nur 4 Stellen mit
  `spawn_blocking`. Ob die Dateischreibvorgänge ebenfalls unter dem Guard laufen,
  habe ich nicht geprüft.
- **Sessions und Seiten-Locks liegen nur im Speicher** (`sessions.rs`) und enden mit dem Prozess.
- Merge- und Sperrregeln sowie die Protokolltypen (`ProjectUser`, `Lock`, `Session`, Rechte) liegen
  im **Kern** (`core::collab`, 1 374 Zeilen), nicht im Server.
- Rund 28 Pfade, davon 10 für Identität: Projekte, Sitzung/Sperren (open, snapshot, status, lock, release, close),
  Rechte/Eigenschaften/Kopie, Prüfprotokoll (inspection, xlsx), Ansicht (view, SVG je Seite) und
  Identität (login, users, access, sessions, directories).

**Gemeinsame Auth** (`openecraft-auth`, 2,2k Zeilen): Argon2-Passwörter, Sitzungstoken,
Drosselung, AD/LDAP (`directory.rs`), Zugriffsdatei, TOML-Konfiguration. Beide Server haben
zusätzlich ein `cloudflare.rs` (40 und 42 Zeilen), das über `auth::cloudflare::Verifier` (387
Zeilen) ein JWT von Cloudflare Access prüft. **Das ist der Vorläufer von OIDC im Code:** dieselbe
Aufgabe (Token prüfen, Identität und Gruppen daraus lesen), nur mit anderem Aussteller.

**Rechtemodell** (`openecraft_parts::access`, 411 Zeilen): generisches `Policy<R>` mit Rollen und
Grants, je Server mit eigenen Rechten (`PartsRight`, `ProjectRight`). Taugt als Ziel für Rollen
aus OIDC-Claims.

## 3. Was sich nicht eignet

- **Domänenkern in Services zerlegen.** `core`, `model`, `design` und `analysis` rufen einander
  in-process auf; ein Netzwerk dazwischen würde jede Prüfung und jeden Bericht verlangsamen,
  ohne dass jemand etwas davon hat. Bleibt Bibliothek.
- **Sperren und Projekte trennen.** Sperrentscheidungen und Merge hängen an derselben Revision
  (`save_plan` liest Locks und Projektstand zugleich). Ein eigener Lock-Service bräuchte
  verteilte Transaktionen. Bleibt im Project-Service.
- **Echte Zustandslosigkeit des Project-Servers** (siehe 5): so, wie er gebaut ist, geht das nicht
  mit „mehrere gleiche Replicas hinter einem Loadbalancer“.

## 4. Vorschlag: Services

Ausgangspunkt ist ein „modularer Monolith plus wenige Dienste“. Jeder Dienst folgt einer Naht, die
es im Code schon gibt.

| # | Dienst | Herkunft | Warum diese Grenze | Zustand / Daten |
| --- | --- | --- | --- | --- |
| 1 | **Identity** | Zitadel statt `auth`, `users.rs`, Login-/Benutzer-/Sitzungs-/Verzeichnis-Routen beider Server | Dieselbe Funktion ist in beiden Servern doppelt vorhanden; Cloudflare-Verifier zeigt den Weg | eigene Postgres-DB |
| 2 | **Parts-Service** | `parts-server/` | Hängt nicht am Kern; Storage-Backends schon austauschbar | Postgres + S3 (3D-Modelle, Anhänge); zustandslos möglich |
| 3 | **Project-Service** | `project-server/` | Merge, Sperren, Revisionen gehören zusammen | **zustandsbehaftet**, ein aktiver Besitzer je Projekt |
| 4 | **Tenant-Service** | neu | Organisationen, Pläne, Quotas; heute nirgends vorhanden | Postgres |
| 5 | **Job-Worker** | `cli/` + `openecraft-api` + `openecraft-formats` | rechenintensive Exporte; schwere Abhängigkeiten (PDF, DWG, STEP, IFC, JT) gehören nicht in die Server-Images | Queue + S3, ohne eigenen Zustand |
| 6 | **Viewer** (optional) | `view`, `page_svg`, Prüfprotokoll-XLSX aus `project-server` | nur lesend, CPU-lastig, gut cachebar; erst nötig, wenn Ansichten die Schreiblast stören | Cache |
| 7 | **KI-Gateway** (später) | `openecraft-assistant` | Schlüssel, Quotas und ausgehende Aufrufe je Mandant | – |
| 8 | **Integrationen** (später) | `openecraft-integration`, `client::{vault, eplan}` | ausgehende Verbindungen zu ERP/PLM/MCAD mit Zugangsdaten | Secrets je Mandant |

Zum Start reichen **vier eigene Dienste** (2, 3, 4, 5) plus Zitadel. 6 bis 8 erst bei Bedarf.

Zielbild der Abhängigkeiten (ein Pfeil = „bindet als Bibliothek ein“):

```
identity (Zitadel)          tenant-service
     │ JWT                       │ Quotas
     ▼                           ▼
parts-service ─ parts, auth-lib     project-service ─ core, collab, view, analysis
                                    job-worker      ─ api, formats, core, analysis
```

## 5. Konsequenz für den Plan

Die Annahme in `PLAN.md`, Phase 4 mache beide Server zustandslos mit mehreren Replicas, trägt
für den Project-Server nicht. Besser:

1. **Parts-Service:** SQLite nach Postgres, Dateien nach S3, dann mehrere Replicas. Login-
   Drosselung in der Datenbank oder am Ingress statt im Prozess.
2. **Project-Service:** vorerst **ein Pod pro Mandant-Gruppe** (StatefulSet, Projekte auf Volume
   oder S3). Skalieren durch **Aufteilen der Mandanten auf mehrere Instanzen** (ein Mandant ist
   immer genau einer Instanz zugeordnet, Routing am Gateway nach `tenant_id`), nicht durch
   gleiche Replicas. Hochverfügbarkeit: schneller Neustart plus Sitzungen, die sich nach
   Verbindungsverlust neu anmelden; Locks gehen heute mit dem Prozess verloren.
3. **Vorher im Project-Server** (klein, kein Eingriff in den Kern):
   - globalen Mutex durch Sperren je Projekt ersetzen, Dateizugriffe aus dem Guard nehmen
   - nicht alle Projekte beim Start laden, sondern beim ersten Zugriff (mit Obergrenze und
     Verdrängung; Voraussetzung für viele Mandanten)
   - `ProjectStore` als Trait aus `store.rs` (297 Zeilen) herauslösen

## 6. Nähte, die im Code zuerst entstehen müssen

| Naht | Heute | Ziel | Aufwand (grob) |
| --- | --- | --- | --- |
| Authentifizierung | Token, Passwort, AD, Cloudflare, je Server eigener Code | Trait `Authenticator` → `Caller { identity, groups }`; Implementierungen `Token` (bleibt) und `Oidc` (neu, baut auf `cloudflare::Verifier` auf) | 1–2 Wochen |
| Projektspeicher | `Store` mit `BTreeMap`, direkt im `Server` | Trait `ProjectStore` (`FsStore` unverändert, später `S3Store`) | 1–2 Wochen |
| Teilespeicher | `Store` mit JSON/SQLite | dritte Implementierung Postgres | 1–2 Wochen |
| Protokolltypen | in `openecraft-core::collab` | optional eigenes Crate `openecraft-collab`, damit der Project-Service nicht den ganzen Kern braucht; nur sinnvoll, wenn das Image oder die Build-Zeit stört | 1 Woche, geringe Priorität |
| Gemeinsamer Zustand | `Throttle`, Sessions im Prozess | Drosselung am Ingress/in der DB; Sessions bleiben im Project-Service | 2–3 Tage |

## 7. Offene Prüfpunkte (nicht gemessen)

- Speicherbedarf eines typischen Projekts im RAM (bestimmt, wie viele Projekte je Pod möglich sind).
- Ob Schreibzugriffe im Project-Server unter dem Mutex laufen.
- Ob der WASM-Editor Anfragen an `openecraft-remote` ohne Änderung mit Bearer-Token von einem
  OIDC-Aussteller schicken kann (`remote`, `client` lesen).
- Tatsächliche Image-Größe und Build-Zeit von Server und Worker (`docker build` konnte hier nicht laufen).
