# OpenECraft als SaaS – Umbauplan

Ziel: Aus dem Fork von `nilres/OpenECraft` wird ein mandantenfähiger Webdienst –
Web-Anwendung, Microservices auf k3s, zentrale Benutzerverwaltung –, ohne den Anschluss
an das sehr aktive Original zu verlieren.

Stand des Originals bei der Planung: v0.1.6 (13.12.2026), 873 Commits, ca. 600 000
Zeilen Rust in 45 Crates, Lizenz MIT / Apache-2.0.

---

## 1. Ausgangslage (was schon da ist)

| Baustein | Heute | Bedeutung für den Umbau |
| --- | --- | --- |
| `openecraft/` (Editor) | egui/eframe, läuft nativ **und** als WebAssembly im Browser | Die Web-App existiert bereits. Rechenlogik (Analyse, Checks, Simulation, 3D) läuft im Browser. |
| `crates/openecraft-core`, `-model`, `-design`, `-analysis` | Monolithische Domänenbibliothek (~250k Zeilen) | **Nicht** in Microservices zerschneiden – bleibt eine Bibliothek, die Client und Services gemeinsam nutzen. |
| `project-server/` | axum 0.8, Projekte als Ordner im Dateisystem, `users.json`, Seiten-Locks, Sessions, Web-Seite | Wird zum **Project Service**. Hauptumbau: Auth, Mandanten, Storage. |
| `parts-server/` | axum 0.8, SQLite (`rusqlite`), Herstellerkataloge, Datenportal | Wird zum **Parts Service**. |
| `crates/openecraft-auth` | Argon2, Session-Tokens, AD/LDAP, Access-Settings-Datei | Wird durch OIDC ersetzt bzw. ergänzt. |
| `crates/openecraft-parts::access` | Rollen, Grants, Auswertung für beide Server | Bleibt das Rechtemodell; Rollen kommen künftig aus OIDC-Claims. |
| `cli/`, `crates/openecraft-assistant` | Kommandozeile, MCP-Server, `batch` | Basis für den **Job Worker** und einen gehosteten MCP-Endpunkt. |
| `installer/docker/` | Dockerfile, `compose.yaml`, Images auf ghcr.io für Web-Editor, Parts- und Project-Server | Startpunkt für Helm/Kustomize auf k3s. |
| Cloudflare-Access-Anbindung | OAuth-Metadaten, JWT aus Access | Beweis, dass Token-basierte Auth im Code schon vorgesehen ist. |

**Kernaussage:** Die Grenze für Microservices verläuft entlang der *Server-Aufgaben*
(Identität, Mandanten, Projekte, Teile, Jobs), nicht quer durch das Domänenmodell.
Das hält den Fork merge-fähig und vermeidet einen Rewrite von 600k Zeilen.

---

## 2. Zielarchitektur

```
                    Internet
                       │
              ┌────────▼────────┐
              │ Traefik Ingress │  (k3s-Standard) + cert-manager (Let's Encrypt)
              └─┬──────┬──────┬─┘
     app.<dom>  │      │      │ api.<dom>/…            auth.<dom>
   ┌────────────▼┐  ┌──▼──────▼───────────┐   ┌────────────────────┐
   │ Web-Frontend│  │ API-Routen          │   │ Identity (Zitadel) │
   │ - Portal    │  │ /projects → Project │   │ OIDC, Orgs, SSO,   │
   │ - Editor    │  │ /parts    → Parts   │◄──┤ MFA, Einladungen   │
   │   (WASM)    │  │ /tenants  → Tenant  │JWKS└────────────────────┘
   └─────────────┘  │ /jobs     → Jobs    │
                    │ /mcp      → MCP     │
                    └──┬────┬────┬────┬───┘
         ┌─────────────┘    │    │    └───────────────┐
 ┌───────▼───────┐ ┌────────▼──┐ ┌▼─────────────┐ ┌───▼──────────┐
 │Tenant Service │ │ Project   │ │ Parts        │ │ Job API      │
 │(neu, axum)    │ │ Service   │ │ Service      │ │ + Worker     │
 │Orgs, Pläne,   │ │(project-  │ │(parts-server)│ │(cli/api:     │
 │Quotas, Billing│ │ server)   │ │              │ │ PDF, DXF,    │
 └───────┬───────┘ └──┬─────┬──┘ └──┬────────┬──┘ │ STEP, Checks,│
         │            │     │       │        │    │ Simulation)  │
         ▼            ▼     ▼       ▼        ▼    └──┬────────┬──┘
   ┌───────────────────────┐  ┌──────────────┐       │        │
   │ PostgreSQL (CNPG)     │  │ S3 (MinIO /  │◄──────┘        │
   │ ein DB-Schema je      │  │ Hetzner OS)  │   ┌────────────▼┐
   │ Service               │  │ Projektdatei,│   │ NATS        │
   └───────────────────────┘  │ Exporte, 3D  │   │ JetStream   │
                              └──────────────┘   └─────────────┘
```

### Services und Zuschnitt

| Service | Herkunft | Verantwortung | Daten |
| --- | --- | --- | --- |
| **identity** | Zitadel (fertig, nicht selbst bauen) | Login, Registrierung, MFA, Passkeys, SSO (Entra ID / Google), Organisationen | eigene Postgres-DB |
| **tenant-service** | neu (Rust/axum) | Organisation ↔ Plan, Quotas (Projekte, Speicher, Jobs), Einladungen, später Billing | Postgres `tenant` |
| **project-service** | `project-server/` | Projekte, Revisionen, Seiten-Locks, Sessions, Freigaben, Web-Ansicht | Postgres `project` + S3 |
| **parts-service** | `parts-server/` | globale Herstellerkataloge + mandanteneigene Teile, Datenportal | Postgres `parts` + S3 (3D-Modelle) |
| **job-service** | neu, nutzt `cli/` + `openecraft-api` + `openecraft-jobs` | serverseitige Exporte, Projekt-Checks, Simulationsszenarien, Lichtberechnung | NATS-Queue, Ergebnisse in S3 |
| **web** | `openecraft/` (WASM) + neues Portal | Editor im Browser, Portal (Dashboard, Team, Abrechnung) | statisch (nginx) |
| **mcp-gateway** (später) | `openecraft-assistant` | gehosteter MCP-Endpunkt pro Mandant für KI-Agenten | – |

Bewusst **wenige** Services: Für ein kleines Team kostet jeder Service Betrieb. Weitere
Aufteilung erst, wenn Last oder Teamgröße es verlangen.

### Technologieentscheidungen (Vorschlag)

| Thema | Empfehlung | Alternative | Begründung |
| --- | --- | --- | --- |
| Identity | **Zitadel** | Keycloak | Organisationen (= Mandanten) nativ, schlanker, Passkeys, gute API |
| Ingress | Traefik (in k3s enthalten) | ingress-nginx | keine Extra-Installation |
| Datenbank | PostgreSQL via **CloudNativePG** | Postgres als StatefulSet | Backups nach S3, Failover, PITR |
| Objektspeicher | Hetzner Object Storage (prod), MinIO (dev) | – | S3-API, Projekte und Exporte |
| Queue | NATS JetStream | Postgres-Queue (`pgmq`) | leicht, Rust-Client, Streams für Job-Fortschritt |
| GitOps | **ArgoCD** | Flux | App-of-Apps, eine Repo-Struktur für alle Umgebungen |
| Infrastruktur | Terraform + Hetzner Cloud | – | k3s-Knoten, Netz, Firewall, Volumes reproduzierbar |
| Secrets | SOPS + age (oder Sealed Secrets) | External Secrets | Secrets verschlüsselt im Git |
| Observability | kube-prometheus-stack, Loki, Tempo (OpenTelemetry) | – | Metriken, Logs, Traces über alle Services |
| Portal-Frontend | SvelteKit (oder Leptos, wenn alles Rust bleiben soll) | React | Portal ist klassische Web-UI; der Editor bleibt egui |

---

## 3. Leitplanken für den Fork

1. **Upstream-fähig bleiben.** Das Original veröffentlicht fast täglich. Neues kommt in
   eigene Ordner (`saas/`, `services/`, `deploy/`); Änderungen an bestehenden Crates
   nur über schmale Schnittstellen (Traits, Feature-Flags `saas`).
2. **Generische Verbesserungen upstreamen.** OIDC-Login, ein `Store`-Trait für den
   Project-Server oder S3-Storage nützen auch dem Original – als PR anbieten, dann
   entfällt die Pflege im Fork.
3. **Domänenlogik nicht duplizieren.** Services binden `openecraft-core`/`-api` als
   Bibliothek ein, statt Logik neu zu schreiben.
4. **Branching:** `master` = Spiegel des Originals, `saas/main` = Integrationszweig,
   Feature-Branches `saas/<thema>`. Wöchentlich `master` aus `upstream` holen und in
   `saas/main` mergen.
5. **Lizenz:** MIT/Apache-2.0 erlaubt kommerziellen SaaS-Betrieb; `LICENSE-*` und
   Copyright-Hinweise bleiben erhalten. Für den Dienst einen **eigenen Produktnamen**
   wählen (Markenrecht am Namen „OpenECraft“ liegt beim Original).

### Zielstruktur im Repo

```
saas/                     Plan, ADRs zum SaaS-Umbau, Runbooks
services/
  tenant-service/         neuer Rust-Service (axum)
  job-service/            Job-API + Worker (nutzt cli/ und openecraft-api)
  portal/                 Portal-Frontend
crates/
  openecraft-oidc/        neu: JWT/JWKS-Prüfung, Claim → Rolle/Mandant (für alle Services)
  openecraft-store-s3/    neu: S3/Postgres-Implementierung des Projekt-Stores
deploy/
  terraform/              Hetzner: Netz, Knoten, Firewall, Object Storage
  charts/                 Helm-Charts je Service (oder kustomize/base + overlays)
  argocd/                 App-of-Apps: platform/ (Traefik, cert-manager, CNPG, Zitadel,
                          NATS, Monitoring) und apps/ (Services)
  envs/{dev,staging,prod} Werte je Umgebung
```

---

## 4. Umbau Schritt für Schritt

Jede Phase endet mit einem lauffähigen Zustand. Aufwand grob für eine Person nebenberuflich.

### Phase 0 – Fork und Fundament (≈ 1 Woche)

1. Fork auf GitHub anlegen (`DominikTUM/<name>`), `upstream` = `nilres/OpenECraft`.
2. Branches `master` (Spiegel) und `saas/main` anlegen; Branch-Schutz für `saas/main`.
3. CI im Fork prüfen: `.github/workflows/ci.yml` läuft; unnötige Workflows des Originals
   (Discord, MCP-Registry, Website-Release, Store-Uploads) im Fork deaktivieren.
4. Container-Images in die eigene Registry (`ghcr.io/dominiktum/...`) bauen lassen.
5. Lokale Entwicklungsumgebung: `k3d` (k3s in Docker) + `Tiltfile` oder `skaffold` für
   schnelles Neu-Deployen.
6. Diesen Plan und ADR-0 („Schnitt entlang der Server-Aufgaben“) in `saas/` committen.

**Fertig, wenn:** Fork baut grün, Images liegen in der eigenen Registry, `k3d` läuft lokal.

### Phase 1 – Bestehendes unverändert auf k3s (≈ 1–2 Wochen)

1. `deploy/terraform`: Hetzner-Server (Start: 1 Knoten CPX41 o. ä.), Firewall, privates Netz.
2. k3s installieren; ArgoCD per Helm; App-of-Apps unter `deploy/argocd`.
3. Plattform: Traefik (vorhanden), cert-manager, Wildcard-DNS (`*.<domain>`).
4. Helm-Charts für die drei vorhandenen Images aus `installer/docker/compose.yaml`
   übernehmen: `editor-web`, `parts-server`, `project-server` (PVCs für `/data`).
5. Ingress: `app.<domain>` → Editor, `api.<domain>/parts` → Parts, `api.<domain>/projects` → Project.
6. Health- und Readiness-Probes, Ressourcenlimits, tägliches Volume-Backup.

**Fertig, wenn:** Der Web-Editor unter `https://app.<domain>` öffnet Projekte vom
Project-Server im selben Cluster – noch mit den eingebauten Token-Benutzern.

### Phase 2 – Zentrale Benutzerverwaltung mit OIDC (≈ 3–4 Wochen)

1. Zitadel deployen (eigene Postgres-DB über CloudNativePG), Domain `auth.<domain>`.
2. In Zitadel: Projekt „OpenECraft SaaS“, Apps `portal` (PKCE), `editor` (PKCE),
   `api` (Ressourcen-Server); Rollen `admin`, `manager`, `editor`, `reviewer`, `viewer`
   passend zu den Rollen aus `openecraft_parts::access`.
3. Neues Crate `crates/openecraft-oidc`: JWKS laden und cachen, JWT prüfen (Issuer,
   Audience, Ablauf), Claims → `{ user_id, tenant_id, roles }`.
4. `project-server` und `parts-server`: zusätzlicher Auth-Modus `oidc` neben Token/
   Passwort/AD (Feature-Flag, damit Upstream-Verhalten unverändert bleibt). Die
   Cloudflare-Access-Integration zeigt, wo der Token heute schon eingehängt wird.
5. Web-Editor: Login per OIDC Authorization Code + PKCE im Browser
   (`openecraft-ui/src/io.rs`, `openecraft-remote`), Bearer-Token an alle API-Aufrufe;
   Refresh still im Hintergrund. Zwischenlösung: Portal übergibt Token per
   `postMessage` an den Editor, der schon Links wie `#server=…&open=…` versteht.
6. `users.json` und Access-Settings-Datei bleiben nur für den Self-Hosted-Modus.

**Fertig, wenn:** Registrierung/Login über `auth.<domain>`, der Editor arbeitet mit
OIDC-Token, Rollen aus Zitadel steuern Rechte im Project- und Parts-Service.

### Phase 3 – Mandantenfähigkeit (≈ 3–4 Wochen)

1. **Tenant = Zitadel-Organisation.** `tenant_id` kommt als Claim im Token.
2. `services/tenant-service` (axum + sqlx + Postgres): Organisationen, Plan
   (Free/Team/Business), Quotas, Einladungen (über Zitadel-API), Audit-Log.
3. Project-Service: jede Anfrage auf `tenant_id` beschränken; Projekt-IDs global
   eindeutig, Pfade `tenants/<tenant>/projects/<id>/…`; Admin-Bereich nur mandantenweit.
4. Parts-Service: globaler Katalog (read-only für alle) + private Teile je Mandant.
5. Quotas durchsetzen (Projektanzahl, Speicher, gleichzeitige Sessions).
6. Tests: kein Zugriff über Mandantengrenzen (Integrationstests mit zwei Test-Orgs).

**Fertig, wenn:** Zwei Organisationen arbeiten parallel und sehen nur ihre Daten.

### Phase 4 – Skalierbarer Speicher: Postgres + S3 (≈ 4–6 Wochen)

Heute lädt der Project-Server beim Start **alle** Projekte in den Speicher, schützt alles mit
einem globalen Mutex und hält Sessions und Locks nur im Prozess (Details: `saas/ANALYSE.md`).
Gleiche Replicas hinter einem Loadbalancer gehen damit nicht. Vorher wird der globale Mutex aufgelöst (Lock pro Projekt, `saas/LOCKING.md`). Der Parts-Service wird
zustandslos, der Project-Service bleibt zustandsbehaftet und wird nach Mandanten aufgeteilt.

1. Im Project-Server einen `ProjectStore`-Trait aus `project-server/src/store.rs`
   herauslösen (Lesen, Schreiben einzelner Seiten/Records, Revision, Meta).
   Bestehende Ordner-Implementierung = `FsStore` (Upstream-kompatibel).
2. `crates/openecraft-store-s3`: Metadaten (Projekt, Revision, Ersteller, Grants) in
   Postgres, Seiten- und Record-Dateien des Split-Formats (`.oecp`) als S3-Objekte,
   Revisionen über S3-Versionierung oder Objekt-Präfix je Revision.
3. Locks und Sessions in Postgres (Zeilen-Locks / `SELECT … FOR UPDATE`) oder Redis mit
   TTL; Änderungsbenachrichtigung über NATS statt Polling (heute 20 s).
4. `users.rs`, `sessions.rs`, `history.rs` auf Postgres umstellen.
5. Parts-Service: SQLite → Postgres (gleiche Abfragen über sqlx), 3D-Modelle (STEP,
   IGES, …) nach S3.
6. Migrationswerkzeug: bestehende Datenverzeichnisse in Postgres/S3 importieren.
7. Parts-Service mit ≥ 2 Replicas. Project-Service: ein Pod je Mandantengruppe (StatefulSet),
   Routing nach `tenant_id` am Gateway; vorher Mutex je Projekt, Laden bei Bedarf statt beim
   Start, `ProjectStore`-Trait (siehe `saas/ANALYSE.md`, Abschnitt 5).

**Fertig, wenn:** Ein Parts-Pod lässt sich jederzeit löschen, ohne dass etwas verloren geht;
ein Project-Pod startet nach einem Neustart in Sekunden wieder und die Editoren melden sich
selbst neu an (Locks gehen dabei verloren, Daten nicht).

### Phase 5 – Serverseitige Jobs (≈ 3–4 Wochen)

Rechenintensives läuft heute im Browser bzw. der CLI. Für Exporte, große Projekte und
Automatisierung braucht es Worker.

1. `services/job-service`: REST-API `POST /jobs` (Typ, Projekt, Parameter) →
   NATS-Stream → Worker; Fortschritt per Server-Sent Events.
2. Worker-Image auf Basis von `cli/` und `openecraft-api` (inkl. `batch`):
   PDF/DXF/DWG/STEP/glTF-Exporte, Projekt-Check, Simulationsszenarien, Lichtberechnung,
   Stücklisten.
3. Ergebnisse nach S3, Download per vorsignierter URL; Aufbewahrung je Plan.
4. Ressourcenlimits je Job, Timeout, Abbruch (`openecraft-jobs` kann Abbruch und Fortschritt).
5. Autoscaling der Worker nach Queue-Länge (KEDA mit NATS-Scaler).
6. Gehosteter MCP-Endpunkt (`/mcp`) pro Mandant mit OAuth – KI-Agenten arbeiten auf
   Projekten des Mandanten (`openecraft-assistant`).

**Fertig, wenn:** Ein PDF-Export eines großen Projekts läuft im Cluster, der Editor
zeigt Fortschritt und bietet den Download an.

### Phase 6 – Portal und Produkt (≈ 4 Wochen)

1. `services/portal`: Landing/Registrierung, Dashboard (zuletzt geöffnete Projekte),
   Projektliste mit Suche, „Im Editor öffnen“, Team & Rollen, Einladungen,
   Mandanteneinstellungen, Nutzung/Quotas.
2. Die vorhandene Projekt-Web-Ansicht (read-only Seiten, Prüfbericht auf dem Tablet)
   aus `project-server/src/web` im Portal einbinden.
3. Einheitliches Layout und Sprachen (Texte aus `openecraft-i18n`, 20 Sprachen).
4. Onboarding: Beispielprojekte aus dem Repo beim ersten Login anlegen.

**Fertig, wenn:** Ein neuer Nutzer registriert sich, legt ein Team an, lädt Kollegen
ein und arbeitet gemeinsam an einem Projekt – ohne Admin-Eingriff.

### Phase 7 – Betrieb, Sicherheit, Recht (≈ 3–4 Wochen, teils parallel)

1. **Abrechnung:** Stripe (Checkout, Kundenportal, Webhooks → tenant-service), Pläne und
   Nutzungsmessung (Speicher, Job-Minuten, Sitze).
2. **Backups:** CloudNativePG → S3 (PITR), S3-Versionierung + Replikation, Velero für
   Cluster-Ressourcen; Restore regelmäßig testen.
3. **Monitoring:** Dashboards je Service, Alerts (Fehlerrate, Latenz, Queue-Länge,
   Speicher), Uptime-Check von außen; Logs in Loki, Traces über OpenTelemetry.
4. **Sicherheit:** NetworkPolicies (Default-Deny), Pod Security Standards, Image-Scan
   (Trivy), `cargo deny` und `gitleaks` (`.gitleaksignore` gibt es schon) in der CI,
   Rate-Limiting am Ingress, Content-Security-Policy (`PAGE_CSP` vorhanden).
5. **Recht/DSGVO:** Impressum und Datenschutz (Variablen `OPENECRAFT_LEGAL_*` gibt es
   schon), AVV für Geschäftskunden, Datenhaltung in DE (Hetzner Falkenstein/Nürnberg),
   Lösch- und Exportfunktion pro Mandant, AGB.

### Phase 8 – Härtung und Start (≈ 2–3 Wochen)

1. Umgebungen `staging` und `prod` getrennt (eigene Namespaces oder Cluster).
2. k3s HA: 3 Server-Knoten mit eingebettetem etcd, Worker-Knoten für Jobs.
3. Lasttests (k6): gleichzeitige Editor-Sessions, Lock-Konflikte, Job-Spitzen.
4. Chaos-Tests: Pods/Knoten wegnehmen, Restore aus Backup.
5. Beta mit wenigen Testkunden, Feedback, dann öffentlicher Start.

---

## 5. Zeitplan (grob)

| Phase | Inhalt | Dauer |
| --- | --- | --- |
| 0 | Fork, CI, lokale Umgebung | 1 Woche |
| 1 | Bestehendes auf k3s + ArgoCD | 1–2 Wochen |
| 2 | OIDC / Benutzerverwaltung | 3–4 Wochen |
| 3 | Mandanten | 3–4 Wochen |
| 4 | Postgres + S3, zustandslos | 4–6 Wochen |
| 5 | Job-Service, MCP | 3–4 Wochen |
| 6 | Portal | 4 Wochen |
| 7 | Billing, Betrieb, DSGVO | 3–4 Wochen |
| 8 | Härtung, Beta | 2–3 Wochen |

Summe: ca. 6–8 Monate nebenberuflich. **Ein erstes nutzbares Produkt (MVP) gibt es
nach Phase 3** (Login, Teams, gemeinsame Projekte im Browser) – Phasen 4–8 machen es
skalierbar und verkaufbar.

---

## 6. Risiken und offene Entscheidungen

| Risiko / Frage | Umgang |
| --- | --- |
| Upstream ändert Server-Code stark (aktive Entwicklung) | Änderungen hinter Traits/Feature-Flags, wöchentlich mergen, generische Teile upstreamen |
| WASM-Editor ist groß (~32 MB) | CDN/Cache-Header, Brotli (im Original schon vorbereitet: `compress.sh`), Ladeanzeige |
| Rechenlast im Browser bei großen Projekten | Job-Service für Exporte/Checks; Editor bleibt für interaktives Arbeiten im Client |
| Echtzeit-Kollaboration nur per Seiten-Lock | Für den Start ausreichend; CRDT/Operational Transform erst bei Bedarf (ADR 0008/0016 des Originals beachten) |
| Markenname | Eigenen Produktnamen festlegen, Hinweis „basiert auf OpenECraft“ |
| Self-Hosted-Variante weiter anbieten? | Ja empfohlen: Feature-Flags halten beide Modi im selben Code |
| Zitadel vs. Keycloak | Entscheidung in Phase 2 als ADR festhalten |
| SvelteKit vs. Leptos fürs Portal | Entscheidung in Phase 6; Leptos, wenn alles Rust bleiben soll |

---

## 7. Nächste konkrete Schritte

1. Fork `nilres/OpenECraft` → `DominikTUM/<name>` auf GitHub anlegen.
2. Lokal: `git remote add upstream https://github.com/nilres/OpenECraft`,
   Branch `saas/main` anlegen, diesen Plan committen und pushen.
3. Produktnamen und Domain festlegen.
4. ADR-0 (Schnitt der Services) und ADR-1 (Identity: Zitadel) in `saas/adr/` schreiben.
5. Phase 0, Schritt 3–5: CI im Fork aufräumen, eigene Images, `k3d`-Setup.
