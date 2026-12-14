# Refactoring: den globalen Mutex des Project-Servers auflösen

Stand: 14.12.2026, Code-Stand `saas/main` nach dem `ProjectStore`-Trait.

## 1. Ist-Zustand

`AppState.server: Arc<std::sync::Mutex<Server>>`. `Server` enthält alles:

| Teil | Inhalt | Wird gebraucht von |
| --- | --- | --- |
| `store` | alle Projekte im Speicher, 16 alte Revisionen je Projekt, Datei-Tracking | fast allen Projekt-Routen |
| `sessions` | offene Sessions, Seiten-Locks, Session-Historie (Datei) | Projekt-Routen, Admin |
| `users` | Konten, Session-Tokens (Datei `users.json`) | jeder Anfrage (Anmeldung) |
| `access` | Rollen, Freigaben, Verzeichnisse (Datei `access.json`) | jeder Anfrage (Rechte) |
| `throttle` | Fehlversuche beim Login | Login |
| `views` | Cache der Web-Ansichten je Revision | Web-Seite |

Jede Route holt sich über `server(&state, &headers)` den Guard. Damit wird geprüft, wer anruft,
und die Sperre bleibt bis zum Ende des Handlers bestehen. Nur bei Login, Passwortprüfung,
Ansichtsaufbau und SVG wird der Lock vor einem `await` freigegeben. Einen Deadlock gibt es deshalb
nicht, aber **alle Anfragen aller Projekte laufen nacheinander**, und der Tokio-Worker-Thread
blockiert, während der Lock gehalten wird.

### Was unter dem Lock passiert (teuer)

- **`server()` bei jeder Anfrage:** `sessions.expire()` läuft über alle Sessions und kann die
  Historie-Datei schreiben (`append`, ab und zu `rewrite`).
- **`save`:**
  - Ganzes Projekt klonen (`stored`) und die Basis-Revision klonen.
  - `changes()` zweimal (Diff über das ganze Projekt), dann `save_plan` und `merge`.
  - `store.save` prüft `project == old.project` (Vollvergleich) und klont die alte Revision für `past`.
  - `folder::save_tracked`: Index lesen, Verzeichnis listen, Stempel, Dateien schreiben, intern
    noch ein Projekt-Klon (`last`). Danach die State-Datei schreiben.
  - Zum Schluss ein `snapshot` mit erneutem Projekt-Klon.
- **`open`:** `reserve_ids` geht über `put`, also wieder `save_tracked` und State-Datei schreiben,
  bei jedem Öffnen.
- **`snapshot` und `session_snapshot`:** Vollklon des Projekts.
- **`create`, `copy`, `delete`:** Klon, Schreiben eines ganzen Projektordners bzw. `remove_dir_all`.
- **Benutzerverwaltung, Login und Provisionierung über externe Anmeldung:** `users.save()`
  schreibt eine Datei.

Dazu nimmt die Middleware `known_callers` für jede POST/PUT-Anfrage den Lock schon einmal zur
Anmeldung, bevor der Handler ihn ein zweites Mal nimmt.

### Ausgangswerte (Schritt 0, gemessen am 14.12.2026)

Lasttest `load::tests::lock_baseline` (`cargo test --release -p openecraft-project-server --
--ignored --nocapture lock_baseline`): Projekt mit 1.000 Seiten aus `bench_project`, Datenordner
auf der Platte, 2 Worker-Threads, Release-Build, Sandbox mit 2 Kernen. Zwei Läufe, die Werte
weichen um weniger als 15 % ab. Die Wartezeiten und Haltezeiten des Locks protokolliert der Server
jetzt selbst (`locking.rs`: `debug`, Warnung ab 100 ms).

| Anfrage | p50 ms | p95 ms | max ms | davon Lock gehalten (Ø ms) |
| --- | --- | --- | --- | --- |
| Projekt anlegen, 1.000 Seiten | 1.188 | – | – | – |
| Öffnen (großes Projekt) | 286 | 345 | 345 | 224 |
| Snapshot (großes Projekt) | 78 | 92 | 92 | 21 |
| Eine Seite speichern (großes Projekt) | 521 | 614 | 614 | 356 |
| Status (kleines Projekt), Server ruhig | 0,0 | 0,0 | 2,4 | 0,0 |
| **Status (kleines Projekt), während das große gespeichert wird** | 0,1 | **329** | **412** | 0,0 |

Was das heißt:

- Ein Save des großen Projekts hält den Lock im Mittel 356 ms. Genau so lange warten alle
  anderen Projekte: Der Status des kleinen Projekts steigt von unter 1 ms auf 329 ms (p95). Die
  Wartezeit fiel in der Middleware `known_callers` an (Stand vor Schritt 1).
- Öffnen hält den Lock 224 ms, fast nur wegen `reserve_ids`, das den ganzen Speicherpfad
  (`save_tracked`) durchläuft, und wegen des Projekt-Klons für den Snapshot.
- Etwa ein Drittel der Save-Zeit (JSON lesen und schreiben) liegt schon heute außerhalb des Locks.

### Ergebnis von Schritt 1 (Anmeldung getrennt)

`Auth { users, access, throttle }` hat ein eigenes Lock, `Server { store, sessions, views }` das
andere. Lock-Reihenfolge: `Server` vor `Auth` ist erlaubt, `Server` unter gehaltenem `Auth` nie.
Ein Regressionstest hält das Projekt-Lock in einem eigenen Thread und prüft, dass Benutzer-,
Zugriffs- und Verzeichnisverwaltung antworten, die Projektliste aber wartet.

Wiederholter Lasttest: Status des kleinen Projekts während der Saves p95 **316 ms** (vorher
329 ms), Save 706 ms (Messrauschen von etwa 15 % zwischen den Läufen). Das Ziel ist **nicht
erreicht, und das war so zu erwarten**: Die Wartezeit sitzt jetzt im Handler `status`, der für
Sessions und Projekte weiter das eine `Server`-Lock braucht. Was Schritt 1 bringt: Anmeldung,
Benutzer- und Rechteverwaltung und der Login (Argon2 und Verzeichnisse) warten nicht mehr auf
Saves, und die Middleware nimmt das Projekt-Lock nicht mehr. Die Wartezeit der anderen Projekte
beseitigt erst Schritt 5 (Lock pro Projekt); Schritt 2 senkt davor die Haltezeit von `open`.

**Ziele für Schritt 7:** Status des kleinen Projekts während Saves des großen p95 unter 5 ms;
Öffnen hält den Projekt-Lock unter 20 ms; die Save-Latenz des großen Projekts wird nicht
schlechter.

## 2. Was erhalten bleiben muss (Invarianten)

1. Die Revision eines Projekts steigt bei jeder Änderung um genau 1. Zwei Saves desselben
   Projekts laufen nie gleichzeitig.
2. Ein Projekt ändert sich im Speicher erst, wenn das Schreiben der Dateien geklappt hat (`put`).
3. Die Locks und der Save passen zusammen: `save_plan` sieht die Locks, die beim Übernehmen gelten.
   `release` nach dem Save sieht die neue Revision.
4. Eine abgelaufene Session wird abgelehnt, bevor sie etwas tut (heute: `expire` vor jeder Anfrage).
5. Projektnamen sind ohne Groß- und Kleinschreibung eindeutig (`taken`), auch wenn zwei `create`
   gleichzeitig kommen.
6. Die Objekt-ID-Blöcke (`reserve_ids`) überlappen sich nie.
7. Die bestehenden 79 Tests des Servers bleiben unverändert grün (Regression).

## 3. Zielbild

```
AppState
├── auth:     Arc<RwLock<Auth>>                    users, access, throttle (std, kurz)
├── projects: Arc<Projects>                        Registry
│   └── slots: RwLock<BTreeMap<String, Arc<Slot>>>  (std, nur für Nachschlagen/Anlegen/Löschen)
│       └── Slot: tokio::sync::Mutex<ProjectState>
│              ProjectState { entry: Arc<Entry>, past, tracked, sessions, locks, view }
├── backend:  Arc<dyn ProjectBackend>              Persistenz (blockierend, in spawn_blocking)
└── history:  Arc<Mutex<History>>                  beendete Sessions (std, Blatt)
```

- **Ein Lock pro Projekt** statt eines globalen. Anfragen an verschiedene Projekte laufen
  parallel. Anfragen an dasselbe Projekt bleiben nacheinander (Invarianten 1–3), ohne dass sich
  an der Merge-Logik etwas ändert.
- **Pro Projekt ein `tokio::sync::Mutex`**, weil der Lock über das `await` von `spawn_blocking`
  (Merge, Dateien schreiben) gehalten werden muss. Alle anderen Locks sind kurze `std`-Locks
  und werden nie über ein `await` gehalten.
- **`Arc<Project>`** in `Entry` und `past`: Snapshots, Ansichten und Basis-Revisionen sind nur
  noch Referenzzähler statt Vollklone.
- **Anmeldung getrennt vom Projekt:** `authenticate()` liest nur `auth` und liefert den `Caller`.
  Danach wird der Lock auf `auth` freigegeben, bevor ein Projekt gesperrt wird.
- **Sessions liegen beim Projekt.** Ein kleiner globaler Index `session_id → project` erlaubt
  Logout, Löschen eines Benutzers und die Admin-Liste. Ablauf: ein Hintergrund-Task alle 30 s
  pro Projekt, dazu eine Prüfung bei `touch` (Invariante 4).
- **`ProjectStore` wird zu `ProjectBackend`:** nur noch Persistenz (laden, schreiben, löschen),
  ohne Speicher-Cache. Die heutige Ordner-Implementierung wird zu `FsBackend`, später kommt
  `PgS3Backend` (Phase 4). Den Cache hält der Slot.

### Lock-Reihenfolge (verbindlich, im Code dokumentiert)

```
auth  →  (freigeben)  →  projects.slots (lesen/schreiben, kurz)  →  Slot  →  history
```

- Nie zwei Slots gleichzeitig halten. Projektübergreifende Aktionen (Logout,
  `close_user`, Admin-Sessionliste, `copy`) gehen die Slots nacheinander durch bzw. lesen die
  Quelle, geben sie frei und sperren dann das Ziel.
- `history` ist ein Blatt: unter ihm wird nichts weiter gesperrt.
- Kein `std`-Guard über ein `await` (Clippy-Lint `await_holding_lock` auf `deny` stellen).

### Alternative, bewusst nicht gewählt: Aktor pro Projekt

Ein Tokio-Task pro Projekt mit `mpsc`-Kanal wäre die sauberste Vorstufe für eine spätere
Verteilung auf Pods. Er verlangt aber, jede Route in Nachrichten umzuschreiben, und macht den
Upstream-Merge von `routes.rs` sehr teuer. Der Mutex pro Projekt bringt dieselbe Parallelität
mit kleineren Diffs. Ein Aktor lässt sich später noch einbauen, weil die Grenze (der Slot)
dieselbe ist.

## 4. Schritte

Jeder Schritt ist einzeln mergebar, mit grünen Tests und sauberem Clippy.

| # | Schritt | Inhalt | Aufwand |
| --- | --- | --- | --- |
| 0 | Messen (erledigt) | Lock-Zeiten pro Stelle (`locking.rs`) und Lasttest `lock_baseline`, Werte oben. | 1–2 Tage |
| 1 | Anmeldung lösen | `Auth { users, access, throttle }` mit eigenem Lock, `Server { store, sessions, views }` mit dem anderen. `authenticate()` liest nur `Auth` und gibt den Lock frei, bevor `Server` gesperrt wird. Die Middleware `known_callers` braucht den Projekt-Lock nicht mehr. | 2–3 Tage |
| 2 | `reserve_ids` leicht | `reserve_ids` schreibt nur die State-Datei (nicht `save_tracked` mit allen Projektdateien). Öffnen klont das Projekt nicht mehr für den Snapshot. | 1 Tag |
| 3 | `Arc<Project>` | `Entry.project` und `past` als `Arc<Project>`; Snapshots, Ansichten und Basis-Revisionen sind Referenzzähler statt Klone. | 1–2 Tage |
| 4 | Sessions und Historie | `History` in ein eigenes `Mutex`. `expire` als Hintergrund-Task plus Prüfung in `touch`. | 1–2 Tage |
| 5 | Lock pro Projekt | `Projects`-Registry mit `Slot` je Projekt (Sessions, Locks, View-Cache im Slot, globaler Session-Index). `create` reserviert den Namen vor dem Schreiben. Merge und Schreiben in `spawn_blocking`. | 5–7 Tage |
| 6 | `ProjectBackend` mit Postgres | Der Trait wird reine Persistenz: `FsBackend` (Upstream, Self-Hosting) und `PgBackend` (Seiten als Zeilen, Save in einer Transaktion, `reserve_ids` als `UPDATE … RETURNING`, Sessions und Seiten-Locks in Tabellen). Der Slot bleibt als Cache davor; die Serialisierung je Projekt übernimmt `SELECT … FOR UPDATE` bzw. die Revisionsprüfung. Danach Laden bei Bedarf und mehrere Replicas eines Mandanten. Details in Phase 4 des Plans. | 4–6 Wochen |
| 7 | Nebenläufigkeitstests und Vergleich | Siehe 5. Benchmark aus Schritt 0 wiederholen (nach Schritt 1, 5 und 6). | 2 Tage |

Summe der Schritte 1–5: etwa 2 Wochen, jeder bringt einen messbaren Gewinn. Ein Datenbank-Backend löst das Rechnen im Prozess (`changes`, `save_plan`, `merge`) nicht und ersetzt die Trennung der Anmeldung nicht, deshalb kommt es nach den Schritten 1–5.

## 5. Tests

- **Regression:** die bestehenden Tests des Project-Servers in jedem Schritt unverändert.
- **Parallelität:**
  - Ein Fake-Backend, das beim Schreiben von Projekt A an einer Barriere wartet. Ein `status`
    auf Projekt B muss währenddessen antworten (Timeout 1 s).
  - 50 gleichzeitige Saves auf dasselbe Projekt (Tokio Multi-Thread-Runtime): Revisionen
    lückenlos 2…51, keine verlorene Änderung der jeweils gesperrten Seiten.
  - Zwei gleichzeitige `create` mit `Plant` und `PLANT`: genau einer gelingt.
  - `reserve_ids` parallel aus 20 Sessions: alle Blöcke disjunkt.
  - Logout bzw. Löschen eines Benutzers während Saves auf mehreren Projekten: keine Sessions des
    Benutzers bleiben übrig, kein Deadlock (Test mit Timeout).
- **Lint:** `clippy::await_holding_lock` als `deny` im Crate.

## 6. Folgen für die nächsten Phasen

- **Phase 3 (Mandanten):** Weg 1 (eine Instanz pro Mandantengruppe) bleibt die Empfehlung.
  Mit Slots trifft ein Mandant mit großen Projekten die anderen in derselben Instanz nicht mehr,
  es passen also mehr Mandanten in einen Pod.
- **Phase 4 (Postgres + S3):** `ProjectBackend` ist die Stelle für `PgS3Backend`. Mit Slots
  lässt sich **Lazy Loading** ergänzen (Projekt beim ersten Öffnen laden, nach Leerlauf aus dem
  Speicher werfen). Das löst das Problem „alle Projekte im RAM“ und wäre der nächste Schritt
  nach diesem Refactoring.
- **Mehrere Replicas desselben Mandanten** gehen damit weiterhin nicht: Sessions und Locks
  bleiben im Prozess. Dafür bräuchte es geteilte Locks (Postgres Advisory Locks oder NATS KV).
  Das ist erst sinnvoll, wenn ein einzelner Mandant eine Instanz auslastet.

## 7. Risiken

| Risiko | Umgang |
| --- | --- |
| Upstream ändert `routes.rs` weiter (1.246 Zeilen) | Handler-Logik möglichst wenig umstellen: der Slot-Guard bietet dieselben Methoden wie heute `server.store`/`server.sessions`. Wöchentlich mergen. Das Refactoring dem Upstream als PR anbieten, es nützt auch Self-Hosting. |
| Feine Unterschiede in der Reihenfolge (z. B. Ablauf der Sessions) | Invariante 4 explizit testen. `expire` bleibt zusätzlich in `touch`. |
| Async-Mutex im Slot wird zu lange gehalten | Haltezeit aus Schritt 0 weiter loggen. Schwere Arbeit nur in `spawn_blocking`. |
| Admin-Sessionliste ist kein atomarer Schnappschuss mehr | Akzeptiert, sie ist eine Momentaufnahme für Menschen. |
