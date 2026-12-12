//! Timings for a large generated project. Ignored: run with
//! `cargo test -p hangar-sync --release --test perf -- --ignored --nocapture`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;

use hangar_sync::{Format, Tree};

/// Live heap bytes, for `large_project_memory`.
static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: forwards every call to the system allocator unchanged, only counting sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller promised for `layout`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `alloc` or `realloc` with `layout`.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as the caller promised for `ptr`, `layout` and `new_size`.
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            LIVE.fetch_add(new_size as isize - layout.size() as isize, Ordering::Relaxed);
        }
        moved
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn live_mb(since: isize) -> f64 {
    (LIVE.load(Ordering::Relaxed) - since) as f64 / (1024.0 * 1024.0)
}

/// Scripts per folder, folders per level, and levels: 10 * 8^3 = 5120 scripts by default.
const PER_FOLDER: usize = 10;
const FANOUT: usize = 8;
const DEPTH: usize = 3;

fn source(i: usize) -> String {
    let mut s = format!("-- script {i}\nlocal M = {{}}\n");
    for n in 0..60 {
        s.push_str(&format!("function M.f{n}(x) return x + {n} * {i} end\n"));
    }
    s.push_str("return M\n");
    s
}

fn folder(dir: &Path, level: usize, counter: &mut usize, files: &mut Vec<PathBuf>) {
    std::fs::create_dir_all(dir).unwrap();
    for _ in 0..PER_FOLDER {
        *counter += 1;
        let file = dir.join(format!("Module{}.luau", *counter));
        std::fs::write(&file, source(*counter)).unwrap();
        files.push(file);
    }
    if level < DEPTH {
        for f in 0..FANOUT {
            folder(&dir.join(format!("Folder{f}")), level + 1, counter, files);
        }
    }
}

/// A model with `parts` parts, as an rbxm built from a `.model.json`.
fn big_model(dir: &Path, parts: usize) -> Vec<u8> {
    let children: Vec<String> = (0..parts)
        .map(|i| {
            format!(r#"{{"Name":"Part{i}","ClassName":"Part","Properties":{{"Position":[{i},1,2],"Anchored":true}}}}"#)
        })
        .collect();
    let json = format!(r#"{{"ClassName":"Model","Children":[{}]}}"#, children.join(","));
    let model_dir = dir.join("model-src");
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("Big.model.json"), json).unwrap();
    std::fs::write(model_dir.join("default.project.json"), r#"{"name":"Big","tree":{"$path":"Big.model.json"}}"#)
        .unwrap();
    let bytes = Tree::open(&model_dir.join("default.project.json")).unwrap().build(Format::Rbxm).unwrap();
    std::fs::remove_dir_all(&model_dir).unwrap();
    bytes
}

/// A place: ReplicatedStorage and ServerScriptService full of scripts, and Workspace with a big
/// binary model. Returns the project file and every script file.
pub fn generate(dir: &Path) -> (PathBuf, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut counter = 0;
    folder(&dir.join("src/shared"), 0, &mut counter, &mut files);
    folder(&dir.join("src/server"), 1, &mut counter, &mut files);
    std::fs::create_dir_all(dir.join("src/workspace")).unwrap();
    let model = big_model(dir, 20_000);
    std::fs::write(dir.join("src/workspace/Map.rbxm"), model).unwrap();
    let project = dir.join("default.project.json");
    std::fs::write(
        &project,
        r#"{"name":"MyGame","tree":{"$className":"DataModel",
            "ReplicatedStorage":{"$path":"src/shared"},
            "ServerScriptService":{"$path":"src/server"},
            "Workspace":{"$path":"src/workspace"}}}"#,
    )
    .unwrap();
    (project, files)
}

fn time<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let at = Instant::now();
    let out = f();
    println!("{what:<40} {:>9.1} ms", at.elapsed().as_secs_f64() * 1000.0);
    out
}

/// Run unchanged on both revisions. A watcher can report an editor's save after Studio
/// submits a different Source. Count actual lost saves, independent of OS watch timing.
#[test]
#[ignore]
fn saves_before_watch_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("default.project.json");
    let file = dir.path().join("Code.luau");
    std::fs::write(&project, r#"{"name":"Example","tree":{"$className":"Folder","Code":{"$path":"Code.luau"}}}"#)
        .unwrap();
    std::fs::write(&file, "return false").unwrap();
    let mut tree = Tree::open(&project).unwrap();
    let id = tree.made_from(&file).pop().unwrap();
    let mut lost = 0;
    for i in 1..=100 {
        let saved = format!("return {i}\r\n");
        std::fs::write(&file, &saved).unwrap();
        let edit = hangar_sync::Change::Source { id: id.clone(), source: format!("return -{i}") };
        tree.write_back(&[edit], None, &|_| {});
        lost += usize::from(std::fs::read_to_string(&file).unwrap() != saved);
        tree.refresh(std::slice::from_ref(&file));
    }
    println!("overwritten editor saves before watch delivery: {lost}/100");
}

#[test]
#[ignore]
fn large_project() {
    let dir = tempfile::tempdir().unwrap();
    let (project, files) = time("generate", || generate(&std::path::absolute(dir.path()).unwrap()));
    println!("{} scripts", files.len());
    // Repeat disk-heavy cases. Each open starts without the preceding tree's shared text.
    for _ in 0..2 {
        drop(time("open", || Tree::open(&project).unwrap()));
    }
    let mut tree = time("open", || Tree::open(&project).unwrap());
    time("place_file", || tree.place_file(&[("HangarToken", "x")]).unwrap().len());
    let map = time("sourcemap", || tree.sourcemap(false));
    time("sourcemap to_string", || map.to_string().len());
    time("hydrate", || tree.hydrate().to_string().len());
    let paths: Vec<_> = (0..1000).map(|i| ["Workspace".to_string(), "Map".to_string(), format!("Part{i}")]).collect();
    for pass in ["cold", "warm"] {
        time(&format!("1000 Studio paths in Map ({pass})"), || {
            for path in &paths {
                assert!(tree.owner_of_names(path).unwrap().ends_with("Map.rbxm"));
            }
        });
    }

    for n in 0..5 {
        std::fs::write(&files[0], format!("return {n}")).unwrap();
        let patch = time("refresh 1 file", || tree.refresh(&files[..1]).unwrap());
        assert_eq!(patch.updated.len(), 1);
    }
    time("refresh nothing relevant", || tree.refresh(&[dir.path().join("elsewhere.txt")]));

    for round in 0..3 {
        for (i, file) in files.iter().take(500).enumerate() {
            std::fs::write(file, format!("return {}", round * 500 + i)).unwrap();
        }
        let patch = time("refresh 500 files", || tree.refresh(&files[..500]).unwrap());
        assert_eq!(patch.updated.len(), 500);
    }
    time("sourcemap after", || tree.sourcemap(false).to_string().len());
}

#[test]
#[ignore]
fn large_write_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::absolute(dir.path()).unwrap();
    let (project, _) = generate(&root);
    let mut tree = Tree::open(&project).unwrap();
    let mut ids = Vec::new();
    fn walk(node: &serde_json::Value, ids: &mut Vec<String>) {
        if node["className"] == "ModuleScript" {
            ids.push(node["id"].as_str().unwrap().to_string());
        }
        node["children"].as_array().into_iter().flatten().for_each(|c| walk(c, ids));
    }
    walk(&tree.hydrate(), &mut ids);
    let journal = root.join("journal");
    for round in 0..3 {
        let changes: Vec<hangar_sync::Change> = ids[..1000]
            .iter()
            .map(|id| hangar_sync::Change::Source { id: id.clone(), source: format!("return {round}") })
            .collect();
        let done = time("write_back 1000 sources", || tree.write_back(&changes, Some(&journal), &|_| {}));
        assert_eq!(done.files.len(), 1000);
    }
}

/// What a synced tree keeps in memory for the large project: each lane and syncing place holds one.
#[test]
#[ignore]
fn large_project_memory() {
    let dir = tempfile::tempdir().unwrap();
    let (project, files) = generate(&std::path::absolute(dir.path()).unwrap());
    let source: u64 = files.iter().map(|f| std::fs::metadata(f).unwrap().len()).sum();
    println!("{} scripts, {:.1} MB of script source", files.len(), source as f64 / (1024.0 * 1024.0));
    let before = LIVE.load(Ordering::Relaxed);
    let mut tree = Tree::open(&project).unwrap();
    println!("{:<40} {:>9.1} MB", "tree after open", live_mb(before));
    std::fs::write(&files[0], "return 1").unwrap();
    tree.refresh(&files[..1]).unwrap();
    println!("{:<40} {:>9.1} MB", "tree after a refresh", live_mb(before));
    let id = tree.made_from(&files[1]).pop().unwrap();
    assert!(tree.instance_path(&id).is_some());
    println!("{:<40} {:>9.1} MB", "tree with its id index", live_mb(before));
    // Another lane on the same files, as lanes are working copies of one game.
    let second = LIVE.load(Ordering::Relaxed);
    let lane = Tree::open(&project).unwrap();
    println!("{:<40} {:>9.1} MB", "another tree of the same files", live_mb(second));
    drop((tree, lane));
    println!("{:<40} {:>9.1} MB", "left once both dropped", live_mb(before));
}
