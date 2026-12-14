use super::*;
use crate::history::History;
use crate::routes::{router, AppState, Auth, Server};
use crate::sessions::Sessions;
use crate::store::Store;
use crate::users::Users;
use crate::views::Views;
use openecraft_auth::{AccessFile, Throttle};
use openecraft_core::collab::{CreateRequest, OpenRequest, Opened, SaveRequest, Session, Snapshot, Status};
use openecraft_core::model::Project;
use openecraft_core::sample::{bench_project, BENCH_SEED};
use std::sync::{Arc, Mutex};

const PAGES: usize = 1_000;
const SAVES: usize = 10;
const POLL: Duration = Duration::from_millis(20);

#[test]
fn percentiles_by_nearest_rank() {
    let l = Latencies((1..=20).map(Duration::from_millis).collect());
    assert_eq!((l.percentile(50.0), l.percentile(95.0), l.percentile(100.0)), (Duration::from_millis(10), Duration::from_millis(19), Duration::from_millis(20)));
    assert_eq!(Latencies::default().percentile(50.0), Duration::ZERO);
}

fn app(dir: &std::path::Path) -> Router {
    let server = Server { store: Box::new(Store::open(dir).unwrap()), sessions: Sessions::with_history(History::open(dir).unwrap()), views: Views::default() };
    let auth = Auth { users: Users::default(), access: AccessFile::in_memory(Default::default()), throttle: Throttle::default() };
    router(AppState { server: Arc::new(Mutex::new(server)), auth: Arc::new(Mutex::new(auth)), token: None, web: false, legal: Arc::new(Default::default()), external: None, trusted_proxies: Default::default() })
}

/// The project of `snapshot` with the description of a page changed.
fn edited(snapshot: &Snapshot, n: usize) -> Project {
    let mut project = snapshot.project.clone();
    let page = &mut project.pages[n % 50];
    page.description = format!("edit {n}");
    project
}

async fn save(app: &Router, session: &Session, base: &Snapshot, n: usize) -> (Snapshot, Duration) {
    let req = SaveRequest { session: session.clone(), project: edited(base, n), release: Vec::new(), base_revision: base.revision, ..Default::default() };
    send(app, "PUT", "/api/v1/projects/Big", &req).await
}

/// The times of the lock by place since the last reset.
fn lock_table(phase: &str) -> Vec<String> {
    let mut lines = vec![format!("\nLock by place, {phase}:\n"), "| Place | n | waited max ms | held avg ms | held max ms |".into(), "| --- | --- | --- | --- | --- |".into()];
    for (place, t) in crate::locking::times() {
        lines.push(format!("| {place} | {} | {:.1} | {:.1} | {:.1} |", t.count, ms(t.waited_max), ms(t.held) / t.count as f64, ms(t.held_max)));
    }
    lines
}

/// Step 0 of `saas/LOCKING.md`: what one large project costs the others today. Run with
/// `cargo test --release -p openecraft-project-server -- --ignored --nocapture lock_baseline`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "load test, minutes in a debug build"]
async fn lock_baseline() {
    let dir = std::env::temp_dir().join(format!("openecraft-lock-baseline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let app = app(&dir);
    let mut report = vec![format!("Project of {PAGES} pages (bench_project), data directory on disk, 2 worker threads.\n"), "| Request | n | p50 ms | p95 ms | max ms |".into(), "| --- | --- | --- | --- | --- |".into()];

    let big = bench_project(PAGES, BENCH_SEED);
    let (_, took): (Opened, _) = send(&app, "POST", "/api/v1/projects", &CreateRequest { name: "Big".into(), user: "anna".into(), project: big }).await;
    report.push(Latencies(vec![took]).line(&format!("create, {PAGES} pages")));
    let small: Opened = send(&app, "POST", "/api/v1/projects", &CreateRequest { name: "Small".into(), user: "ben".into(), project: Project::default() }).await.0;

    crate::locking::reset();
    let mut opens = Latencies::default();
    let mut anna = None;
    for _ in 0..SAVES {
        let (opened, took): (Opened, _) = send(&app, "POST", "/api/v1/projects/Big/open", &OpenRequest { user: "anna".into() }).await;
        opens.add(took);
        anna = Some(opened);
    }
    report.push(opens.line("open (big)"));
    let anna = anna.unwrap();

    let mut snapshots = Latencies::default();
    for _ in 0..SAVES {
        snapshots.add(send::<Snapshot>(&app, "POST", "/api/v1/projects/Big/snapshot", &anna.session).await.1);
    }
    report.push(snapshots.line("snapshot (big)"));

    let mut saves = Latencies::default();
    let mut base = anna.snapshot.clone();
    for n in 0..SAVES {
        let (next, took) = save(&app, &anna.session, &base, n).await;
        saves.add(took);
        base = next;
    }
    report.push(saves.line("save one page (big), alone"));

    let mut idle = Latencies::default();
    for _ in 0..100 {
        idle.add(send::<Status>(&app, "POST", "/api/v1/projects/Small/status", &small.session).await.1);
    }
    report.push(idle.line("status (small), idle server"));

    report.extend(lock_table("one request at a time (open, snapshot, save, status)"));
    report.extend(["\n| Request | n | p50 ms | p95 ms | max ms |".into(), "| --- | --- | --- | --- | --- |".into()]);
    // Saves of the large project while the editor of the small one asks for its status.
    crate::locking::reset();
    let saving = {
        let (app, session) = (app.clone(), anna.session.clone());
        tokio::spawn(async move {
            let mut saves = Latencies::default();
            let mut base = base;
            for n in SAVES..2 * SAVES {
                let (next, took) = save(&app, &session, &base, n).await;
                saves.add(took);
                base = next;
            }
            saves
        })
    };
    let mut busy = Latencies::default();
    while !saving.is_finished() {
        busy.add(send::<Status>(&app, "POST", "/api/v1/projects/Small/status", &small.session).await.1);
        tokio::time::sleep(POLL).await;
    }
    report.push(saving.await.unwrap().line("save one page (big), with polling"));
    report.push(busy.line("status (small), during saves of big"));

    report.extend(lock_table("saves of big with polling of small"));
    let _ = std::fs::remove_dir_all(&dir);
    println!("\n{}\n", report.join("\n"));
}
