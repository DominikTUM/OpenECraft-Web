use super::*;
use openecraft_core::model::{FORMAT, NEWEST_FORMAT, STANDARDS_FORMAT};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("openecraft-project-server-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn create_save_and_reload() {
    let dir = temp_dir("reload");
    let mut store = Store::open(&dir).unwrap();
    assert!(store.projects.is_empty());
    let mut prj = Project::default();
    prj.info.name = "Plant".into();
    store.create("Plant 1", prj.clone(), "anna", 100, None).unwrap();
    assert_eq!(store.get("Plant 1").unwrap().revision, 1);
    let first = store.reserve_ids("Plant 1").unwrap();
    assert_eq!(store.get("Plant 1").unwrap().next_id, first + ID_BLOCK);

    // Unchanged project: same revision.
    let same = store.get("Plant 1").unwrap().project.clone();
    assert_eq!(store.save("Plant 1", same, "ben", 200).unwrap(), 1);
    prj.info.name = "Plant (changed)".into();
    assert_eq!(store.save("Plant 1", prj, "ben", 200).unwrap(), 2);
    assert!(store.save("missing", Project::default(), "ben", 200).is_err());

    let reloaded = Store::open(&dir).unwrap();
    let entry = reloaded.get("Plant 1").unwrap();
    assert_eq!(entry.revision, 2);
    assert_eq!(entry.next_id, first + ID_BLOCK);
    assert_eq!(entry.project.info.name, "Plant (changed)");
    // The folder of the project is a normal split project.
    let index = dir.join("Plant 1").join("Plant 1.oecp");
    assert_eq!(folder::open(&index).unwrap().0.info.name, "Plant (changed)");
    assert!(dir.join("Plant 1").join("pages").is_dir());
    assert!(!dir.join("Plant 1.oec").exists());

    let mut store = reloaded;
    store.delete("Plant 1").unwrap();
    assert!(store.delete("Plant 1").is_err());
    assert!(!dir.join("Plant 1").exists() && !dir.join("Plant 1.state.json").exists());
    assert!(Store::open(&dir).unwrap().projects.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ignores_other_files() {
    let dir = temp_dir("other");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    std::fs::write(dir.join(".hidden.oec"), "{}").unwrap();
    std::fs::create_dir_all(dir.join("backup")).unwrap();
    std::fs::write(dir.join("backup").join("other.oecp"), "{}").unwrap();
    let store = Store::open(&dir).unwrap();
    assert!(store.projects.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_save_writes_only_the_files_that_changed() {
    let dir = temp_dir("changed");
    let mut store = Store::open(&dir).unwrap();
    store.create("p", openecraft_core::sample::demo_project(), "anna", 100, None).unwrap();
    let folder = dir.join("p");
    let page = |store: &Store, i: usize| folder.join("pages").join(format!("{}.json", store.get("p").unwrap().project.pages[i].id));
    let modified = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
    let (first, second) = (page(&store, 0), page(&store, 1));
    let before = (modified(&first), modified(&second), std::fs::read(&second).unwrap());
    std::thread::sleep(std::time::Duration::from_millis(50));

    let mut prj = store.get("p").unwrap().project.clone();
    prj.pages[0].description = "Changed".into();
    store.save("p", prj, "ben", 200).unwrap();
    assert!(modified(&first) > before.0);
    assert_eq!((modified(&second), std::fs::read(&second).unwrap()), (before.1, before.2));
    // Reserving ids touches the id counter only.
    store.reserve_ids("p").unwrap();
    assert_eq!(modified(&second), before.1);
    assert!(Store::open(&dir).unwrap().get("p").unwrap() == store.get("p").unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_project_of_the_server_replaces_files_changed_by_another_program() {
    let dir = temp_dir("foreign");
    let mut store = Store::open(&dir).unwrap();
    store.create("p", openecraft_core::sample::demo_project(), "anna", 100, None).unwrap();
    let id = store.get("p").unwrap().project.pages[0].id;
    let page = dir.join("p").join("pages").join(format!("{id}.json"));
    let mut text = std::fs::read_to_string(&page).unwrap();
    text.insert(text.len() - 1, ' ');
    std::fs::write(&page, text).unwrap();
    // The same page is saved by the server: its content counts.
    let mut prj = store.get("p").unwrap().project.clone();
    prj.pages[0].description = "Server".into();
    assert_eq!(store.save("p", prj.clone(), "ben", 200).unwrap(), 2);
    assert!(Store::open(&dir).unwrap().get("p").unwrap().project == store.get("p").unwrap().project);
    assert_eq!(store.get("p").unwrap().project.pages[0].description, "Server");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn project_files_of_earlier_versions_are_converted() {
    let dir = temp_dir("convert");
    std::fs::create_dir_all(&dir).unwrap();
    let mut prj = openecraft_core::sample::demo_project();
    prj.info.name = "Old plant".into();
    std::fs::write(dir.join("Plant.oec"), prj.to_json()).unwrap();
    std::fs::write(dir.join("Plant.state.json"), r#"{ "revision": 7, "next_id": 5000000 }"#).unwrap();

    let store = Store::open(&dir).unwrap();
    let entry = store.get("Plant").unwrap();
    assert_eq!((entry.revision, entry.next_id), (7, 5_000_000));
    // The counter of the project is the one of the state file.
    prj.next_id = 5_000_000;
    assert!(entry.project == prj);
    assert!(dir.join("Plant").join("Plant.oecp").is_file());
    // The project file is kept, but no longer read.
    assert!(!dir.join("Plant.oec").exists() && dir.join("Plant.oec.bak").is_file());
    let again = Store::open(&dir).unwrap();
    assert_eq!(again.projects.len(), 1);
    assert!(again.get("Plant").unwrap().project == prj);

    // A project file next to the folder of the project is left alone.
    std::fs::write(dir.join("Plant.oec"), Project::default().to_json()).unwrap();
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.get("Plant").unwrap().project.info.name, "Old plant");
    assert!(dir.join("Plant.oec").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ids_never_go_below_the_project() {
    let mut store = Store::in_memory();
    let prj = Project { next_id: 500, ..Default::default() };
    store.create("p", prj, "anna", 100, None).unwrap();
    let first = store.reserve_ids("p").unwrap();
    assert!(first >= 500);
    assert!(store.reserve_ids("p").unwrap() >= first + ID_BLOCK);
}

#[test]
fn earlier_revisions_are_kept_for_a_while() {
    let mut store = Store::in_memory();
    store.create("p", Project::default(), "anna", 100, None).unwrap();
    for i in 0..KEPT_REVISIONS + 2 {
        let mut prj = store.get("p").unwrap().project.clone();
        prj.info.name = format!("v{i}");
        store.save("p", prj, "ben", 200).unwrap();
    }
    let current = store.get("p").unwrap().revision;
    assert_eq!(store.at("p", current).unwrap().info.name, format!("v{}", KEPT_REVISIONS + 1));
    assert_eq!(store.at("p", current - 1).unwrap().info.name, format!("v{}", KEPT_REVISIONS));
    assert!(store.at("p", current - KEPT_REVISIONS as u64).is_some());
    assert!(store.at("p", 1).is_none(), "too old");
    store.delete("p").unwrap();
    assert!(store.at("p", current - 1).is_none());
}

#[test]
fn keeps_who_created_and_changed() {
    let dir = temp_dir("meta");
    let mut store = Store::open(&dir).unwrap();
    store.create("p", Project::default(), "anna", 100, None).unwrap();
    assert_eq!(store.get("p").unwrap().meta, ProjectMeta::created("anna", 100));
    // Reserving ids and saving the same content change nobody's project.
    store.reserve_ids("p").unwrap();
    let same = store.get("p").unwrap().project.clone();
    store.save("p", same, "ben", 200).unwrap();
    assert_eq!(store.get("p").unwrap().meta, ProjectMeta::created("anna", 100));
    let mut prj = store.get("p").unwrap().project.clone();
    prj.info.name = "changed".into();
    store.save("p", prj, "ben", 200).unwrap();
    let meta = ProjectMeta { created_by: "anna".into(), created_at: 100, changed_by: "ben".into(), changed_at: 200 };
    assert_eq!(store.get("p").unwrap().meta, meta);
    assert_eq!(Store::open(&dir).unwrap().get("p").unwrap().meta, meta);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn old_state_files_have_unknown_metadata() {
    let dir = temp_dir("old-meta");
    let mut store = Store::open(&dir).unwrap();
    store.create("p", Project::default(), "anna", 100, None).unwrap();
    std::fs::write(dir.join("p.state.json"), r#"{"revision": 4, "next_id": 9}"#).unwrap();
    let mut store = Store::open(&dir).unwrap();
    assert_eq!(store.get("p").unwrap().meta, ProjectMeta::default());
    // The first change is known, the creation stays unknown.
    let mut prj = store.get("p").unwrap().project.clone();
    prj.info.name = "changed".into();
    assert_eq!(store.save("p", prj, "ben", 200).unwrap(), 5);
    let meta = ProjectMeta { changed_by: "ben".into(), changed_at: 200, ..Default::default() };
    assert_eq!(Store::open(&dir).unwrap().get("p").unwrap().meta, meta);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_saved_project_has_the_format_its_content_needs() {
    let dir = temp_dir("content-format");
    let mut store = Store::open(&dir).unwrap();
    store.create("Plant", Project::default(), "anna", 100, None).unwrap();
    // Stamped with the older format by the client, the standards make it the newest.
    let mut prj = Project::default();
    prj.standards.libraries.entry("iec".into()).or_default().plot_frame.push(Default::default());
    assert_eq!(prj.format, FORMAT);
    assert_eq!(store.save("Plant", prj.clone(), "anna", 200).unwrap(), 2);
    assert_eq!(store.get("Plant").unwrap().project.format, STANDARDS_FORMAT);
    assert_eq!(Store::open(&dir).unwrap().get("Plant").unwrap().project.format, STANDARDS_FORMAT);
    // Back to General alone: the older format again, which older versions open.
    assert_eq!(store.save("Plant", Project::default(), "anna", 300).unwrap(), 3);
    assert_eq!(store.get("Plant").unwrap().project.format, FORMAT);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_project_of_a_newer_format_is_not_accepted_and_not_opened() {
    let dir = temp_dir("newer");
    let mut store = Store::open(&dir).unwrap();
    let newer = Project { format: NEWEST_FORMAT + 1, ..Default::default() };
    let err = store.create("Plant", newer.clone(), "anna", 100, None).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("Update the server"), "{err}");
    assert!(store.get("Plant").is_none() && !dir.join("Plant").exists());
    store.create("Plant", Project::default(), "anna", 100, None).unwrap();
    assert_eq!(store.save("Plant", newer, "anna", 200).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(store.get("Plant").unwrap().revision, 1);
    // A file of a newer version in the data directory is skipped and left alone; the other projects open.
    // Its sections are of a kind this version cannot read: the format is checked first.
    let text = Project::default().to_json().replacen(&format!("\"format\": {FORMAT},"), &format!("\"format\": {}, \"sections\": 7,", NEWEST_FORMAT + 1), 1);
    assert!(text.contains(&format!("\"format\": {},", NEWEST_FORMAT + 1)));
    assert!(Project::read_json(&text).is_err());
    std::fs::write(dir.join("Legacy.oec"), &text).unwrap();
    let reopened = Store::open(&dir).unwrap();
    assert!(reopened.get("Legacy").is_none() && reopened.get("Plant").is_some());
    assert_eq!(std::fs::read_to_string(dir.join("Legacy.oec")).unwrap(), text);
    // So is a split project whose index names a newer format: it does not stop the start.
    let mut store = reopened;
    store.create("Newer", Project::default(), "anna", 300, None).unwrap();
    let index = index(&dir, "Newer");
    let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&index).unwrap()).unwrap();
    file["project"]["format"] = (NEWEST_FORMAT + 1).into();
    let text = serde_json::to_string(&file).unwrap();
    std::fs::write(&index, &text).unwrap();
    let mut reopened = Store::open(&dir).unwrap();
    assert!(reopened.get("Newer").is_none() && reopened.get("Plant").is_some());
    assert_eq!(std::fs::read_to_string(&index).unwrap(), text);
    // Its name stays taken: a new project does not write over (or remove) its files.
    assert_eq!(reopened.taken("newer"), Some("Newer"));
    assert_eq!(reopened.taken("Legacy"), Some("Legacy"));
    let err = reopened.create("Newer", Project::default(), "ben", 400, None).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&index).unwrap(), text);
    assert!(reopened.get("Newer").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_server_uses_a_store_only_through_the_trait() {
    let mut store: Box<dyn ProjectStore> = Box::new(Store::in_memory());
    assert_eq!(store.len(), 0);
    store.create("Plant", Project::default(), "anna", 100, None).unwrap();
    store.create("Annex", Project::default(), "ben", 101, None).unwrap();
    assert_eq!(store.names().collect::<Vec<_>>(), ["Annex", "Plant"], "in order");
    assert_eq!(store.taken("PLANT"), Some("Plant"));
    let mut changed = Project::default();
    changed.info.name = "Changed".into();
    assert_eq!(store.save("Plant", changed, "ben", 200).unwrap(), 2);
    assert_eq!(store.get("Plant").unwrap().revision, 2);
    assert_eq!(store.at("Plant", 1).map(|p| p.info.name.as_str()), Some("New project"), "the earlier revision is kept");
    let first = store.reserve_ids("Plant").unwrap();
    assert_eq!(store.reserve_ids("Plant").unwrap(), first + ID_BLOCK);
    store.delete("Annex").unwrap();
    assert_eq!(store.len(), 1);
    assert!(store.delete("Annex").is_err());
}

#[test]
fn reserving_ids_writes_the_state_file_only() {
    let dir = temp_dir("reserve-only");
    let mut store = Store::open(&dir).unwrap();
    store.create("Plant", Project::default(), "anna", 100, None).unwrap();
    let files = |dir: &Path| -> Vec<(PathBuf, std::time::SystemTime)> {
        let mut found = Vec::new();
        let mut stack = vec![dir.join("Plant")];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(d).unwrap() {
                let (path, meta) = (e.as_ref().unwrap().path(), e.unwrap().metadata().unwrap());
                if meta.is_dir() {
                    stack.push(path);
                } else {
                    found.push((path, meta.modified().unwrap()));
                }
            }
        }
        found.sort();
        found
    };
    let before = files(&dir);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let first = store.reserve_ids("Plant").unwrap();
    let second = store.reserve_ids("Plant").unwrap();
    assert_eq!(second, first + ID_BLOCK);
    assert_eq!(files(&dir), before, "no file of the project is written again");
    assert!(store.reserve_ids("missing").is_err());
    let reloaded = Store::open(&dir).unwrap();
    assert_eq!(reloaded.get("Plant").unwrap().next_id, second + ID_BLOCK, "the counter is kept");
    assert_eq!(reloaded.get("Plant").unwrap().project.next_id, second + ID_BLOCK);
}
