use hangar_control::LuauContext;

use super::*;
use crate::bridge::{CommandResult, Extra, Hydrated, ReportedLine};

/// Routes polls by place: a place file's name, or a published place's ID. A Studio on a place file
/// counts as opened by the host, as the app's own Studios are.
#[derive(Default)]
struct TestHost {
    places: Mutex<Vec<(u64, Option<String>, TargetId)>>,
    events: Mutex<Vec<Event>>,
    rojo: Mutex<Option<RojoOffer>>,
    keep_cursor: std::sync::atomic::AtomicBool,
    /// The files `open_script` was asked to open.
    opened: Mutex<Vec<PathBuf>>,
    /// Each bridge's Studio process and the Edit Studio's it belongs to (see `Route::studio`), and
    /// the Edit Studio's process Output comes from.
    processes: Mutex<HashMap<u64, (u32, u32)>>,
    output_studio: Mutex<Option<u32>>,
    /// How often bridges came or went (see `Host::bridges_changed`).
    bridges_changed: std::sync::atomic::AtomicUsize,
    /// See `Host::sets_place_ids`.
    sets_place_ids: std::sync::atomic::AtomicBool,
    /// Whether its Studios can rest, and how many do now (see `Host::rest`).
    rests: std::sync::atomic::AtomicBool,
    resting: Arc<std::sync::atomic::AtomicUsize>,
}

impl TestHost {
    fn find(&self, place_id: u64, place_name: Option<&str>) -> Option<TargetId> {
        let places = self.places.lock().unwrap();
        let found = places.iter().find(|(id, name, _)| *id == place_id && (*id != 0 || name.as_deref() == place_name));
        found.map(|(_, _, target)| target.clone())
    }
}

/// A Studio at rest, until dropped.
struct Rests(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Rests {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Host for Arc<TestHost> {
    fn name(&self) -> String {
        "test".into()
    }
    fn emit(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
    fn route(&self, bridge: u64, poll: &Poll, _: Option<Connection>) -> Route {
        let target = self.find(poll.place_id, poll.place_name.as_deref());
        let (pid, studio) = self.processes.lock().unwrap().get(&bridge).copied().unzip();
        Route { target, pid, studio, opened: poll.place_id == 0 }
    }
    fn rojo_offer(&self, _: u64) -> Option<RojoOffer> {
        self.rojo.lock().unwrap().clone()
    }
    fn route_output(&self, batch: &OutputBatch, _: Option<Connection>) -> Route {
        let target = self.find(batch.place_id, batch.place_name.as_deref());
        Route { target, studio: *self.output_studio.lock().unwrap(), ..Route::default() }
    }
    fn bridge_keeps_cursor(&self, _: u64) -> bool {
        self.keep_cursor.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn open_script(&self, file: &Path) -> bool {
        self.opened.lock().unwrap().push(file.to_path_buf());
        true
    }
    fn bridges_changed(&self) {
        self.bridges_changed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn rest(&self, _: u64) -> Option<Box<dyn Send>> {
        self.rests.load(std::sync::atomic::Ordering::SeqCst).then(|| {
            self.resting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::new(Rests(Arc::clone(&self.resting))) as Box<dyn Send>
        })
    }
    fn sets_place_ids(&self) -> bool {
        self.sets_place_ids.load(std::sync::atomic::Ordering::SeqCst)
    }
}

const FILE: &str = "Lobby-a1-00000000.rbxl";

fn poll(place_id: u64, place_name: Option<&str>, context: Context) -> Poll {
    Poll {
        place_id,
        place_name: place_name.map(str::to_string),
        context,
        status: Reported { bridge: Some(SYNC_BRIDGE), ..Reported::default() },
        ..Poll::default()
    }
}

/// A lane syncing a one-script place, its place file built as for a Studio the host opens.
fn hangar_lane() -> (tempfile::TempDir, Arc<Server>, Arc<TestHost>, TargetId) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("game");
    std::fs::create_dir_all(folder.join("src")).unwrap();
    let project = r#"{"name": "Game", "tree": {"$className": "DataModel",
        "ServerScriptService": {"$className": "ServerScriptService", "Main": {"$path": "src/main.server.luau"}}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    std::fs::write(folder.join("src/main.server.luau"), "print(1)").unwrap();
    let host = Arc::new(TestHost::default());
    let server = Server::new(dir.path().join("data"), Arc::clone(&host));
    let lane = TargetId::lane("Lobby", "a1");
    host.places.lock().unwrap().push((0, Some(FILE.into()), lane.clone()));
    server.add_target(&lane, &folder, Some("default.project.json".into()));
    server.start(&lane).unwrap();
    server.build_for_studio(&lane, &[], None, Dialect::Rojo).unwrap();
    (dir, server, host, lane)
}

/// Edit the lane's script and refresh as the watcher would.
fn edit(server: &Arc<Server>, lane: &TargetId, source: &str) {
    let script = server.status(lane).unwrap().folder.join("src/main.server.luau");
    std::fs::write(&script, source).unwrap();
    let sync = server.lock().targets[lane].hangar.clone().unwrap();
    server.on_files(lane, &sync, vec![std::path::absolute(script).unwrap()]);
}

/// The `hydrate` or `sync` a bridge's answer carries.
fn next(server: &Arc<Server>, bridge: u64) -> Option<(&'static str, Value)> {
    let answer = server.sync_answer(bridge);
    ["hydrate", "sync"].into_iter().find_map(|key| Some((key, answer.get(key)?.clone())))
}

fn synced(revision: Option<u64>) -> Poll {
    Poll { synced: revision, ..poll(0, Some(FILE), Context::Edit) }
}

#[test]
fn a_change_of_source_path_without_a_studio_patch_updates_the_sourcemap() {
    let (dir, server, _host, lane) = hangar_lane();
    let folder = dir.path().join("game");
    let project = folder.join("default.project.json");
    let map = folder.join("sourcemap.json");
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    let moved = folder.join("src/other.server.luau");
    std::fs::copy(folder.join("src/main.server.luau"), &moved).unwrap();
    let text = std::fs::read_to_string(&project).unwrap().replace("main.server", "other.server");
    std::fs::write(&project, text).unwrap();
    server.on_files(&lane, &sync, vec![project, moved]);
    assert_eq!(sync.tree().revision(), 0);
    let text = std::fs::read_to_string(map).unwrap();
    assert!(text.contains("src/other.server.luau"), "{text}");
    assert!(!text.contains("src/main.server.luau"));
}

/// Time the server's work for an editor save and the next Studio lookup, without debounce or IPC.
/// Run with cargo test -p hangar-server --release edit_large_place -- --ignored --nocapture
#[test]
#[ignore = "benchmark"]
fn edit_large_place() {
    let dir = tempfile::tempdir().unwrap();
    let folder = std::path::absolute(dir.path()).unwrap().join("game");
    let scripts = folder.join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    for i in 0..300 {
        std::fs::write(scripts.join(format!("Module{i}.luau")), "return {}").unwrap();
    }
    let children: Vec<_> = (0..20_000).map(|i| json!({"Name":format!("Part{i}"),"ClassName":"Part"})).collect();
    let model = json!({"ClassName":"Model","Children":children});
    std::fs::write(folder.join("Map.model.json"), model.to_string()).unwrap();
    let project = r#"{"name":"Game","tree":{"$className":"DataModel",
        "Workspace":{"Map":{"$path":"Map.model.json"}},"ReplicatedStorage":{"$path":"scripts"}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    let server = Server::new(dir.path().join("data"), Arc::new(TestHost::default()));
    let lane = TargetId::lane("Lobby", "a1");
    server.add_target(&lane, &folder, Some("default.project.json".into()));
    server.start(&lane).unwrap();
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    let script = scripts.join("Module42.luau");
    let id = sync.tree().made_from(&script).pop().unwrap();
    let mut samples = [Vec::new(), Vec::new(), Vec::new()];
    for i in 0..31 {
        let source = format!("return {i}");
        sync.watcher.get().unwrap().ignore_next_write(&script);
        std::fs::write(&script, &source).unwrap();
        let start = Instant::now();
        server.on_files(&lane, &sync, vec![script.clone()]);
        let refreshed = Instant::now();
        let tree = sync.tree();
        assert_eq!(tree.source(&id), Some(source.as_str()));
        let inspected = Instant::now();
        assert_eq!(tree.made_from(&script), [id.as_str()]);
        let selected = Instant::now();
        if i > 0 {
            samples[0].push(refreshed - start);
            samples[1].push(inspected - refreshed);
            samples[2].push(selected - inspected);
        }
    }
    for (name, mut times) in ["refresh", "source by id", "ids by file"].into_iter().zip(samples) {
        times.sort();
        println!("{name}: p50 {:?}, p90 {:?}", times[15], times[27]);
    }
}

#[test]
fn output_and_playtests_reach_the_target_of_their_studio() {
    let (_dir, server, _host, lane) = hangar_lane();
    let batch = |lines: &[(&str, Level)]| OutputBatch {
        place_id: 0,
        place_name: Some(FILE.into()),
        context: Context::Edit,
        lines: lines.iter().map(|(text, kind)| ReportedLine { text: text.to_string(), kind: *kind }).collect(),
    };
    server.report_output(batch(&[("hello", Level::Output), ("oops", Level::Error)]), None);
    let read = |after: u64, level: Level, oldest: bool| {
        let read = ReadOutput { after: Some(after), limit: Some(10), level: Some(level), oldest, contains: None };
        let page = server.output(&lane, &read).unwrap();
        (page.lines.into_iter().map(|l| l.text).collect::<Vec<_>>(), page.next)
    };
    let (lines, next) = read(0, Level::Output, false);
    assert_eq!(lines, ["hello", "oops"]);
    assert_eq!(read(0, Level::Warning, false).0, ["oops"]);
    assert!(read(next, Level::Output, false).0.is_empty());
    let search = ReadOutput { contains: Some("OOP".into()), ..ReadOutput::default() };
    assert_eq!(server.output(&lane, &search).unwrap().lines[0].text, "oops", "any case");
    // A game printing every frame pushes the first error out of the newest lines, never out of reach.
    let spam: Vec<(&str, Level)> = vec![("tick", Level::Output); OUTPUT_CAP];
    server.report_output(batch(&spam), None);
    assert_eq!(read(0, Level::Output, true).0[0], "oops");
    assert_eq!(read(0, Level::Warning, true).0, ["oops"]);

    // A multiplayer playtest and the bridge version show in the status; bridges before 4 report
    // them as `rojo`.
    let old: Poll = serde_json::from_value(json!({ "placeId": 0, "placeName": FILE, "context": "edit",
        "rojo": { "status": "Connected", "bridge": 3, "playtest": "multi", "players": 3 } }))
    .unwrap();
    server.report_bridge(1, old, None);
    let status = server.status(&lane).unwrap();
    assert_eq!((status.playtest, status.bridge), (Some(Playtest::Multiplayer(3)), Some(3)));

    // One the user started in Studio shows through its server, with the players it has now, and its
    // server goes as soon as its Edit Studio says it is over.
    let studio = |playtest: Option<&str>| Poll {
        status: Reported { bridge: Some(20), playtest: playtest.map(str::to_string), ..Reported::default() },
        ..poll(0, Some(FILE), Context::Edit)
    };
    server.report_bridge(1, studio(Some("studio")), None);
    assert_eq!(server.status(&lane).unwrap().playtest, None, "not before its server reports");
    let status = Reported { bridge: Some(20), players: Some(2), ..Reported::default() };
    server.report_bridge(2, Poll { status, ..poll(0, Some(FILE), Context::Server) }, None);
    assert_eq!(server.status(&lane).unwrap().playtest, Some(Playtest::Multiplayer(2)));
    // Its clients render their own view only from bridge 21; a bridge 20 is never asked to.
    let client = Render { context: LuauContext::Client, ..Render::default() };
    assert!(server.render(&lane, &client).unwrap_err().message().contains("needs Hangar bridge 21"));
    server.report_bridge(1, studio(None), None);
    assert_eq!(server.status(&lane).unwrap().playtest, None);
    assert!(server.server_bridge(&lane).is_err(), "its server is gone");
}

#[test]
fn a_picked_studio_reaches_its_own_playtest_and_output() {
    let (_dir, server, host, lane) = hangar_lane();
    // Two Studios on the lane run a multiplayer playtest each, whose servers are processes of their own.
    host.processes.lock().unwrap().extend([(1, (100, 100)), (2, (200, 200)), (3, (300, 100)), (4, (400, 200))]);
    let edit = |playtest: Option<&str>| Poll {
        status: Reported {
            bridge: Some(CAPTURE_BRIDGE),
            playtest: playtest.map(str::to_string),
            ..Reported::default()
        },
        ..poll(0, Some(FILE), Context::Edit)
    };
    // Servers run a bridge too old to render, so a render shows which path it took by what it refuses.
    let playing = |players: u64| Poll {
        status: Reported { bridge: Some(CLIENT_BRIDGE), players: Some(players), ..Reported::default() },
        ..poll(0, Some(FILE), Context::Server)
    };
    server.report_bridge(1, edit(Some("multi")), None);
    server.report_bridge(2, edit(Some("multi")), None);
    server.report_bridge(3, playing(2), None);
    server.report_bridge(4, playing(3), None);
    assert_eq!(server.server_bridge(&lane), Ok(3), "the first Studio's, though the other's reported last");
    assert_eq!(aimed(Some(2), || server.server_bridge(&lane)), Ok(4));
    assert_eq!(server.status(&lane).unwrap().playtest, Some(Playtest::Multiplayer(2)));
    assert_eq!(aimed(Some(2), || server.playtest(&lane)), Ok(Some(Playtest::Multiplayer(3))));

    // Each reads its own Studio's Output and its playtest's.
    let batch = |text: &str| OutputBatch {
        place_id: 0,
        place_name: Some(FILE.into()),
        context: Context::Server,
        lines: vec![ReportedLine { text: text.into(), kind: Level::Output }],
    };
    for (studio, text) in [(100, "first"), (200, "second")] {
        *host.output_studio.lock().unwrap() = Some(studio);
        server.report_output(batch(text), None);
    }
    let read = ReadOutput::default();
    let texts = |page: Result<OutputPage, String>| page.unwrap().lines.into_iter().map(|l| l.text).collect::<Vec<_>>();
    assert_eq!(texts(server.output(&lane, &read)), ["first"]);
    assert_eq!(texts(aimed(Some(2), || server.output(&lane, &read))), ["second"]);

    // Studio tells every Studio's Edit mode its test ended when any playtest ends, so that alone
    // leaves a multiplayer playtest's server, a process of its own, in play.
    server.report_bridge(1, edit(None), None);
    assert_eq!(server.server_bridge(&lane), Ok(3));
    // The first Studio's playtest ends: its server goes, and the second's plays on.
    server.forget_process(300, Exit::Closed);
    let ended = server.server_bridge(&lane).unwrap_err();
    assert!(ended.starts_with("No playtest is running"), "{ended}");
    assert_eq!(aimed(Some(2), || server.server_bridge(&lane)), Ok(4));

    // The first Studio plays solo while the second plays multiplayer: each renders its client the
    // way its own playtest needs, a solo client read back through Edit mode, a multiplayer one never.
    server.report_bridge(1, edit(Some("play")), None);
    server.report_bridge(3, playing(1), None);
    let storyboard = Render { context: LuauContext::Client, seconds: Some(1.0), ..Render::default() };
    let solo = server.render(&lane, &storyboard).unwrap_err().to_string();
    assert!(solo.starts_with("A storyboard needs Hangar bridge 21"), "{solo}");
    let multi = aimed(Some(2), || server.render(&lane, &storyboard)).unwrap_err().to_string();
    assert!(multi.starts_with("A storyboard needs a solo playtest's client"), "{multi}");
}

#[test]
fn patches_queue_for_every_studio_until_each_applies_them() {
    let (dir, server, host, lane) = hangar_lane();
    assert!(dir.path().join("game/sourcemap.json").is_file(), "the sourcemap is written");
    // The Studio the host opened starts at its place file's revision: nothing to send.
    server.report_bridge(1, synced(None), None);
    assert_eq!(next(&server, 1), None);
    assert_eq!(server.synced(&lane), Ok(true));
    let connected = Event::Studio { target: lane.clone(), place: FILE.into(), connected: true };
    assert!(host.events.lock().unwrap().contains(&connected));

    edit(&server, &lane, "print(2)");
    let (kind, patch) = next(&server, 1).unwrap();
    assert_eq!((kind, patch["revision"].as_u64()), ("sync", Some(1)));
    assert_eq!(patch["updated"][0]["source"], "print(2)");
    assert_eq!(server.synced(&lane), Ok(false), "sent is not applied");
    assert_eq!(server.status(&lane).unwrap().sync.state, SyncState::Serving);

    // Another Studio of the lane (a reloaded plugin) matches the tree first.
    server.report_bridge(2, synced(Some(9)), None);
    let (kind, tree) = next(&server, 2).unwrap();
    assert_eq!(kind, "hydrate");
    assert_eq!(tree[0]["name"], "ServerScriptService");
    assert_eq!(next(&server, 2), None, "a hydrated Studio is at the tree's revision");

    server.report_bridge(1, synced(Some(1)), None);
    assert_eq!(next(&server, 1), None);
    // A call in that Studio waits for the poll that says how the hydrate went: it may have to choose
    // a side. The first Studio's calls do not wait on it.
    assert_eq!(server.synced(&lane), Ok(true));
    assert_eq!(aimed(Some(2), || server.synced(&lane)), Ok(false));
    let hydrated = Poll { hydrated: Some(Hydrated { matched: 2, missing: 0, extra: 0 }), ..synced(None) };
    server.report_bridge(2, hydrated, None);
    assert_eq!(aimed(Some(2), || server.synced(&lane)), Ok(true));
    assert_eq!(server.status(&lane).unwrap().sync.state, SyncState::Connected);

    // A patch the Studio failed to apply is reported, and the Studio matches the tree again.
    edit(&server, &lane, "print(3)");
    assert_eq!(next(&server, 1).unwrap().0, "sync");
    let failed = Poll { sync_error: Some("Unknown instance id".into()), ..synced(Some(1)) };
    server.report_bridge(1, failed, None);
    let error = server.synced(&lane).unwrap_err();
    assert!(error.contains("could not apply revision 2: Unknown instance id"), "{error}");
    assert_eq!(next(&server, 1).unwrap().0, "hydrate");
    // Its next change applies, which clears the error.
    edit(&server, &lane, "print(4)");
    assert_eq!(next(&server, 1).unwrap().0, "sync");
    server.report_bridge(
        1,
        Poll { hydrated: Some(Hydrated { matched: 2, missing: 0, extra: 0 }), ..synced(Some(3)) },
        None,
    );
    for revision in [2, 3] {
        server.report_bridge(2, synced(Some(revision - 1).filter(|r| *r > 1)), None);
        assert_eq!(next(&server, 2).unwrap().1["revision"], revision, "it catches up one by one");
    }
    server.report_bridge(2, synced(Some(3)), None);
    assert_eq!(server.synced(&lane), Ok(true));
}

#[test]
fn a_hydrate_whose_answer_never_arrived_is_sent_again() {
    let (_dir, server, _host, lane) = hangar_lane();
    let now = |synced| writer(synced, HYDRATED_BRIDGE);
    // A Studio Hangar did not open (a reloaded plugin) is handed a hydrate, but that answer is lost
    // (Studio gave up on the poll), so its next poll says nothing of it. The Studio the host opened
    // reports first.
    server.report_bridge(1, synced(None), None);
    server.report_bridge(2, now(None), None);
    assert_eq!(next(&server, 2).unwrap().0, "hydrate");
    server.report_bridge(2, now(None), None);
    assert_eq!(aimed(Some(2), || server.synced(&lane)), Ok(false), "it never matched the files");
    assert_eq!(next(&server, 2).unwrap().0, "hydrate", "so it is matched again");
    // One that says how it went counts, a failed hydrate included (it is not retried).
    server.report_bridge(2, Poll { hydrated: Some(Hydrated { matched: 2, missing: 0, extra: 0 }), ..now(None) }, None);
    assert_eq!(aimed(Some(2), || server.synced(&lane)), Ok(true));
    server.report_bridge(3, now(None), None);
    assert_eq!(next(&server, 3).unwrap().0, "hydrate");
    server.report_bridge(3, Poll { sync_error: Some("Hydrate failed: oops".into()), ..now(None) }, None);
    assert_eq!(next(&server, 3), None);
    // An older bridge may not say how a hydrate went: its next poll is not taken for a lost one.
    server.report_bridge(4, synced(None), None);
    assert_eq!(next(&server, 4).unwrap().0, "hydrate");
    server.report_bridge(4, synced(None), None);
    assert_eq!(next(&server, 4), None);
}

#[test]
fn a_studio_whose_bridge_skips_service_properties_is_told_to_update() {
    // A service's properties need bridge 11; its attributes and tags, sent apart, need 12.
    let cases = [
        (r#""$properties": {"Sandboxed": true}"#, "properties", PROPERTIES_BRIDGE),
        (r#""$attributes": {"Round": 1}"#, "attributes", SERVICE_ATTRIBUTES_BRIDGE),
    ];
    for (set, field, needs) in cases {
        let (_dir, server, _host, lane) = hangar_lane();
        server.report_bridge(1, writer(None, needs - 1), None);
        server.report_bridge(2, writer(None, needs), None);
        assert_eq!(next(&server, 2).unwrap().0, "hydrate", "a second Studio matches the tree first");
        let project = server.status(&lane).unwrap().folder.join("default.project.json");
        let text = std::fs::read_to_string(&project).unwrap();
        let text = text.replace(
            r#""$className": "ServerScriptService","#,
            &format!(r#""$className": "ServerScriptService", {set},"#),
        );
        std::fs::write(&project, text).unwrap();
        let sync = server.lock().targets[&lane].hangar.clone().unwrap();
        server.on_files(&lane, &sync, vec![std::path::absolute(&project).unwrap()]);
        for bridge in [1, 2] {
            let (_, patch) = next(&server, bridge).unwrap();
            assert!(patch["updated"][0].get(field).is_some(), "{patch}");
        }
        // A warning, not a sync problem: the rest of each patch applies, so the barrier still passes.
        let status = server.status(&lane).unwrap();
        let warning = status.sync.warning.unwrap_or_default();
        assert!(warning.contains(&format!("bridge {}, which misses", needs - 1)), "{field}: {warning}");
        assert!(status.sync.studios.iter().all(|s| s.problem.is_none()), "{field}");
        server.report_bridge(1, writer(Some(1), needs - 1), None);
        server.report_bridge(2, writer(Some(1), needs), None);
        assert_eq!(server.synced(&lane), Ok(true), "{field}");
    }
}

#[test]
fn an_older_bridge_never_gets_an_update_meant_for_one_the_files_share() {
    // Bridge 21 takes only the files' properties onto a shared instance (`keys`); an older one
    // would copy the whole model over it and wipe what only Studio set, so it skips the update.
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, SHARED_BRIDGE - 1), None);
    server.report_bridge(2, writer(None, SHARED_BRIDGE), None);
    assert_eq!(next(&server, 2).unwrap().0, "hydrate");
    let project = std::path::absolute(server.status(&lane).unwrap().folder.join("default.project.json")).unwrap();
    let text = std::fs::read_to_string(&project).unwrap();
    let set = |reset: bool| {
        let gui = format!(
            r#""Gui": {{"$className": "ScreenGui", "$ignoreUnknownInstances": true,
                "$properties": {{"ResetOnSpawn": {reset}}}}}, "Main""#
        );
        std::fs::write(&project, text.replace(r#""Main""#, &gui)).unwrap();
        let sync = server.lock().targets[&lane].hangar.clone().unwrap();
        server.on_files(&lane, &sync, vec![project.clone()]);
    };
    set(false);
    for bridge in [1, 2] {
        assert_eq!(next(&server, bridge).unwrap().1["added"].as_array().map(Vec::len), Some(1));
    }
    server.report_bridge(1, writer(Some(1), SHARED_BRIDGE - 1), None);
    let hydrated = Some(Hydrated { matched: 2, missing: 0, extra: 0 });
    server.report_bridge(2, Poll { hydrated, ..writer(Some(1), SHARED_BRIDGE) }, None);
    set(true);
    assert_eq!(next(&server, 2).unwrap().1["updated"][0]["keys"], json!(["ResetOnSpawn"]));
    assert_eq!(next(&server, 1).unwrap().1["updated"], json!([]));
    let warning = server.status(&lane).unwrap().sync.warning.unwrap_or_default();
    assert!(warning.contains(&format!("bridge {}, which misses", SHARED_BRIDGE - 1)), "{warning}");
}

#[test]
fn the_barrier_waits_for_the_studio_a_call_uses_and_names_why_it_cannot_sync() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, synced(None), None);
    assert_eq!(server.sync_barrier(&lane, Duration::ZERO), Ok(0));

    // An edit the watcher has not delivered yet: the barrier flushes it, then waits for Studio.
    let folder = server.status(&lane).unwrap().folder;
    std::fs::write(folder.join("src/main.server.luau"), "print(2)").unwrap();
    let error = server.sync_barrier(&lane, Duration::from_millis(100)).unwrap_err();
    assert!(error.contains("has not applied revision 1"), "{error}");
    let studio = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            server.report_bridge(1, synced(Some(1)), None);
        })
    };
    assert_eq!(server.sync_barrier(&lane, Duration::from_secs(5)), Ok(1));
    studio.join().unwrap();

    // A Studio whose bridge cannot sync fails at once, not after the timeout; another Studio's
    // calls do not wait on it.
    let old = Poll { status: Reported { bridge: Some(3), ..Reported::default() }, ..synced(None) };
    server.report_bridge(2, old, None);
    assert_eq!(server.sync_barrier(&lane, Duration::ZERO), Ok(1));
    let started = Instant::now();
    let error = aimed(Some(2), || server.sync_barrier(&lane, Duration::from_secs(5))).unwrap_err();
    assert!(error.contains("runs Hangar bridge 3"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_tool_that_only_reads_runs_while_sync_is_stuck_and_says_so() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, LOAD_OPS_BRIDGE), None);
    let failed = Poll { sync_error: Some("Hydrate failed: boom".into()), ..writer(None, LOAD_OPS_BRIDGE) };
    server.report_bridge(1, failed, None);
    let refused = server.studio(&lane, "set", json!({ "path": "Workspace" }), Context::Edit).unwrap_err();
    assert!(refused.contains("Hydrate failed: boom"), "{refused}");

    let reading = {
        let (server, lane) = (Arc::clone(&server), lane.clone());
        std::thread::spawn(move || server.studio(&lane, "tree", json!({}), Context::Edit))
    };
    let command = server.link.poll(1, None, Duration::from_secs(5)).unwrap();
    server.link.poll(1, Some((command.id, Ok(json!({ "roots": [] })))), Duration::ZERO);
    let (result, _) = reading.join().unwrap().unwrap();
    assert!(result["unsynced"].as_str().is_some_and(|note| note.contains("Hydrate failed: boom")), "{result}");
}

/// The lane's Main script id, from its tree.
fn main_id(server: &Arc<Server>, lane: &TargetId) -> String {
    let sync = server.lock().targets[lane].hangar.clone().unwrap();
    let tree = sync.tree().hydrate();
    tree["children"][0]["children"][0]["id"].as_str().unwrap().to_string()
}

fn writer(synced: Option<u64>, bridge: u32) -> Poll {
    let status = Reported { bridge: Some(bridge), ..Reported::default() };
    Poll { status, synced, ..poll(0, Some(FILE), Context::Edit) }
}

fn source_change(id: &str, source: &str, synced: Option<u64>) -> Changes {
    Changes { synced, changes: vec![json!({ "kind": "source", "id": id, "source": source })] }
}

#[test]
fn studio_edits_are_written_and_reach_the_other_studios_without_echoing_back() {
    let (dir, server, _host, lane) = hangar_lane();
    let script = dir.path().join("game/src/main.server.luau");
    // The Studio the host opened gets the owned ids once; another Studio of the lane matches the tree.
    server.report_bridge(1, writer(None, WRITEBACK_BRIDGE), None);
    server.report_bridge(2, writer(None, WRITEBACK_BRIDGE), None);
    let first = server.sync_answer(1);
    assert!(first.contains_key("owned") && !first.contains_key("sync"), "{first:?}");
    assert!(server.sync_answer(1).is_empty(), "owned goes once");
    let other = server.sync_answer(2);
    assert!(other.contains_key("hydrate") && other.contains_key("hydrateKeys") && !other.contains_key("owned"));
    assert_eq!(server.writeback_for(1), Some(true));
    assert_eq!(server.writeback_for(2), Some(false), "no edits are sent back while a Studio hydrates");

    let main = main_id(&server, &lane);
    let reply = server.studio_changes(1, source_change(&main, "print('studio')", None));
    assert_eq!((&reply["skipped"], &reply["unwritten"]), (&json!([]), &json!([])));
    assert_eq!(std::fs::read_to_string(&script).unwrap(), "print('studio')");
    // The Studio that made the edit gets only its revision; the other gets the change.
    assert_eq!(
        server.sync_answer(1).get("sync"),
        Some(&json!({ "revision": 1, "removed": [], "added": [], "updated": [] }))
    );
    assert_eq!(server.sync_answer(2)["sync"]["updated"][0]["source"], "print('studio')");
    // The watcher sees the server's own write, which changes nothing more.
    // Settled without the server's lock: delivering a change takes it.
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    sync.settle();
    assert_eq!(server.status(&lane).unwrap().sync.revision, 1);
    assert!(server.logs(&lane).iter().any(|l| l.text == "Studio edit: wrote src/main.server.luau"));
    let journal = std::fs::read_dir(dir.path().join("data/journal")).unwrap().next().unwrap().unwrap().path();
    let entry = std::fs::read_dir(journal).unwrap().next().unwrap().unwrap().path();
    assert_eq!(std::fs::read_to_string(entry.join("src/main.server.luau")).unwrap(), "print(1)");

    // A file change the Studio has not applied yet wins over its edit to the same script.
    edit(&server, &lane, "print('agent')");
    let reply = server.studio_changes(1, source_change(&main, "print('stale')", Some(1)));
    assert!(reply["skipped"][0].as_str().unwrap().contains("its file changed meanwhile"), "{reply}");
    assert_eq!(reply["unwritten"], json!([1]), "Studio holds it as unwritten until the file's version arrives");
    assert_eq!(std::fs::read_to_string(&script).unwrap(), "print('agent')");
}

#[test]
fn a_stale_studio_cannot_overwrite_an_edit_after_its_patch_was_evicted() {
    let (dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, WRITEBACK_BRIDGE), None);
    let main = main_id(&server, &lane);
    edit(&server, &lane, "print('saved')");
    edit(&server, &lane, "print('current')");
    {
        // Only a later, unrelated patch remains in the queue.
        let mut state = server.lock();
        let target = state.targets.get_mut(&lane).unwrap();
        let mut latest = target.patches.pop_back().unwrap();
        target.patch_bytes -= latest.size;
        latest.touched.clear();
        latest.size = PATCH_BYTES;
        target.queue(latest);
    }
    let reply = server.studio_changes(1, source_change(&main, "print('stale')", Some(0)));
    assert!(reply["skipped"][0].as_str().unwrap().contains("patch history"));
    assert_eq!(reply["unwritten"], json!([1]));
    let script = dir.path().join("game/src/main.server.luau");
    assert_eq!(std::fs::read_to_string(script).unwrap(), "print('current')");
}

#[test]
fn two_way_sync_can_be_off_and_lanes_follow_their_place() {
    let (dir, server, _host, lane) = hangar_lane();
    let folder = dir.path().join("game");
    let place = TargetId::place("Lobby");
    server.add_target(&place, &folder, Some("default.project.json".into()));
    server.report_bridge(1, writer(None, WRITEBACK_BRIDGE), None);
    server.set_writeback(&place, false).unwrap();
    assert!(!server.status(&lane).unwrap().writeback, "the lane follows its place");
    assert_eq!(server.writeback_for(1), Some(false));
    let reply = server.studio_changes(1, source_change(&main_id(&server, &lane), "print(9)", None));
    assert!(reply["skipped"][0].as_str().unwrap().contains("Two-way sync is off"));
    assert_eq!(std::fs::read_to_string(folder.join("src/main.server.luau")).unwrap(), "print(1)");
    // A Studio whose place Hangar does not know (removed, or a restarted host) stops watching.
    server.report_bridge(9, Poll { place_name: Some("Other.rbxl".into()), ..writer(None, WRITEBACK_BRIDGE) }, None);
    assert_eq!(server.writeback_for(9), Some(false));
    // A new lane of a place with it off starts off.
    let other = TargetId::lane("Lobby", "b2");
    server.add_target(&other, &folder, Some("default.project.json".into()));
    assert!(!server.status(&other).unwrap().writeback);
}

/// A hydrate from a bridge of version `bridge` that found Main differing and a Studio-only script.
fn diverged_hydrate(server: &Arc<Server>, lane: &TargetId, bridge: u32) -> Poll {
    let sync = server.lock().targets[lane].hangar.clone().unwrap();
    let parent = sync.tree().hydrate()["children"][0]["id"].as_str().unwrap().to_string();
    Poll {
        hydrated: Some(Hydrated { matched: 2, missing: 0, extra: 1 }),
        diverged: Some(Diverged {
            differs: vec![main_id(server, lane)],
            details: Vec::new(),
            missing: Vec::new(),
            extra: vec![Extra { key: "x1".into(), parent, name: "Spare".into(), class_name: "Script".into() }],
            capped: false,
        }),
        ..writer(None, bridge)
    }
}

/// The bridge must answer while the caller waits for resolve.
fn start_resolve(
    server: &Arc<Server>,
    lane: &TargetId,
    keys: Vec<String>,
    keep: Keep,
) -> std::thread::JoinHandle<Result<String, String>> {
    let (server, lane) = (Arc::clone(server), lane.clone());
    std::thread::spawn(move || server.resolve(&lane, &keys, keep))
}

/// The resolve command bridge 1 gets, past the copy of Studio's differing scripts Use files takes
/// first (bridge 15).
fn resolve_command(server: &Arc<Server>) -> crate::link::Command {
    let command = next_command(server);
    if command.action != "capture" {
        return command;
    }
    server.upload(1, json!({ "entries": [{ "path": ["ServerScriptService", "Main"], "count": 1 }], "data": "AAEC" }));
    let done = Some((command.id, Ok(json!({ "entries": 1 }))));
    // A nudge can end that poll before the resolve is queued.
    server.link.poll(1, done, Duration::from_secs(5)).unwrap_or_else(|| next_command(server))
}

#[test]
fn a_divergence_is_listed_and_holds_back_studio_edits_there() {
    let (dir, server, _host, lane) = hangar_lane();
    let main = main_id(&server, &lane);
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.report_bridge(1, diverged_hydrate(&server, &lane, STATE_BRIDGE), None);
    let diverged = server.status(&lane).unwrap().sync.diverged;
    assert_eq!(
        diverged,
        vec![
            Divergence {
                key: format!("1:{main}"),
                kind: DivergenceKind::Differs,
                instance: "ServerScriptService/Main".into(),
                file: Some("src/main.server.luau".into()),
                detail: None,
            },
            Divergence {
                key: "1:x1".into(),
                kind: DivergenceKind::StudioOnly,
                instance: "ServerScriptService/Spare".into(),
                file: None,
                detail: None,
            },
        ]
    );
    let reply = server.studio_changes(1, source_change(&main, "print('studio')", None));
    // Held back: this bridge has the widget, so it waits for a side to be picked.
    assert!(reply["skipped"][0].as_str().unwrap().contains("Use files or Keep Studio"), "{reply}");
    assert_eq!(std::fs::read_to_string(dir.path().join("game/src/main.server.luau")).unwrap(), "print(1)");
    assert!(server.resolve(&lane, &["1:nope".into()], Keep::Files).is_err());

    // Use files hands Studio the files' whole version of what differs: its source and the rest
    // (properties, attributes and tags, in a model).
    let resolving = start_resolve(&server, &lane, vec![format!("1:{main}")], Keep::Files);
    let command = resolve_command(&server);
    let updated = &command.args["updated"][0];
    assert!(updated["source"] == "print(1)" && updated["model"].is_string(), "{updated}");
    server.link.poll(1, Some((command.id, Ok(json!({ "kept": "files" })))), Duration::ZERO);
    assert!(resolving.join().unwrap().is_ok());
}

#[test]
fn an_older_build_of_21_still_saves_its_lane_but_takes_nothing_only_this_build_takes() {
    let (_dir, server, _host, lane) = hangar_lane();
    // As a poll reads another build of BRIDGE_VERSION (see effective_version).
    let older = Reported { bridge: Some(STATE_BRIDGE - 1), older_build: true, ..Reported::default() };
    server.report_bridge(1, Poll { status: older, ..writer(Some(0), 0) }, None);
    let checked = json!({ "path": "x", "source": "", "expect": "" });
    let refused = server.studio(&lane, "write", checked, Context::Edit).unwrap_err();
    let needed = "This Studio tool needs Hangar bridge 21; this Studio runs an older build of bridge 21.";
    assert!(refused.starts_with(needed), "{refused}");
    // Its lane, open across a Hangar update, is still asked what lives only in its Studio.
    let asking = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.studio_only(1, None, Dialect::Rojo))
    };
    let unsaved = (0..2).find_map(|_| server.link.poll(1, None, Duration::from_secs(5))).expect("unsaved");
    assert_eq!(unsaved.action, "unsaved");
    server.link.poll(1, Some((unsaved.id, Ok(json!({ "known": false })))), Duration::ZERO);
    assert!(matches!(asking.join().unwrap(), Ok(StudioOnly::Unknown)));
}

#[test]
fn a_bridge_update_waits_for_studios_at_rest_that_hold_nothing_the_files_do_not() {
    let (_dir, server, host, _lane) = hangar_lane();
    let changes = || host.bridges_changed.load(std::sync::atomic::Ordering::SeqCst);
    host.processes.lock().unwrap().insert(1, (100, 100));
    server.report_bridge(1, writer(None, UNSAVED_BRIDGE), None);
    server.report_bridge(1, writer(None, UNSAVED_BRIDGE), None);
    assert_eq!(changes(), 1, "a bridge connecting tells the host, which tries a waiting update");
    assert_eq!(server.bridges_at_rest(), Some(vec![(1, 100)]));
    let command = || (0..2).find_map(|_| server.link.poll(1, None, Duration::from_secs(5))).expect("unsaved");
    let accounted = json!({ "known": true, "groups": 0, "terrain": 0, "accounted": true, "services": [] });
    let with = |key: &str, value: Value| {
        let mut reply = accounted.clone();
        reply[key] = value;
        reply
    };
    for (reply, holds) in [
        (accounted.clone(), false),
        // Counted, never sent: models and Terrain only this Studio has.
        (with("groups", json!(1)), true),
        (with("terrain", json!(1)), true),
        (with("cleared", json!(true)), true),
        (with("accounted", json!(false)), true),
        // An older build of 21 cannot check everything, and one with no record cannot tell.
        (json!({ "known": true, "groups": 0, "terrain": 0 }), true),
        (json!({ "known": false }), true),
    ] {
        let asking = {
            let server = Arc::clone(&server);
            std::thread::spawn(move || server.holds_studio_only(1, Dialect::Rojo))
        };
        let unsaved = command();
        assert_eq!((unsaved.action.as_str(), &unsaved.args["check"]), ("unsaved", &json!(true)));
        assert_eq!(server.bridges_at_rest(), None, "a command runs");
        server.link.poll(1, Some((unsaved.id, Ok(reply.clone()))), Duration::ZERO);
        assert_eq!(asking.join().unwrap(), Ok(holds), "{reply}");
    }
    // A playtest's bridge keeps it waiting until it leaves.
    host.processes.lock().unwrap().insert(2, (100, 100));
    server.report_bridge(2, poll(0, Some(FILE), Context::Server), None);
    assert_eq!(server.bridges_at_rest(), None);
    server.disconnect(2);
    assert_eq!(changes(), 3);
    assert_eq!(server.bridges_at_rest(), Some(vec![(1, 100)]));
    // A bridge before 21 cannot say, so its Studio holds what it may.
    server.report_bridge(1, writer(None, UNSAVED_BRIDGE - 1), None);
    assert!(server.holds_studio_only(1, Dialect::Rojo).is_err());
}

#[test]
fn an_edit_made_while_a_place_file_saves_still_counts_as_unsaved() {
    let (_dir, server, _host, _lane) = hangar_lane();
    server.report_bridge(1, writer(None, crate::plugin::BRIDGE_VERSION), None);
    // A Studio as its bridge answers `edits`, until `made` is dropped here.
    let made = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let studio = {
        let (server, made) = (Arc::clone(&server), Arc::clone(&made));
        std::thread::spawn(move || {
            let (mut saved, mut done) = (0, None);
            while Arc::strong_count(&made) > 1 {
                let Some(asked) = server.link.poll(1, done.take(), Duration::from_millis(50)) else { continue };
                assert_eq!(asked.action, "edits");
                saved = asked.args["saved"].as_u64().unwrap_or(saved);
                let edits = made.load(std::sync::atomic::Ordering::SeqCst);
                done = Some((asked.id, Ok(json!({ "edits": edits, "saved": saved }))));
            }
        })
    };
    let edit = || made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(server.edited(1), Ok(false), "as it opened");
    edit();
    assert_eq!(server.edited(1), Ok(true));
    assert_eq!(server.note_saved(1, || Err::<(), _>("no".into())), Err("no".into()));
    assert_eq!(server.edited(1), Ok(true), "the save failed");
    assert_eq!(server.note_saved(1, || Ok(())), Ok(()));
    assert_eq!(server.edited(1), Ok(false));
    let saved = server.note_saved(1, || {
        edit();
        Ok(())
    });
    assert_eq!((saved, server.edited(1)), (Ok(()), Ok(true)));
    drop(made);
    studio.join().unwrap();
}

#[test]
fn a_bridge_before_21_is_matched_without_states_and_cannot_resolve() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.sync_answer(1); // owned
    server.report_bridge(2, writer(None, STATE_BRIDGE), None);
    server.report_bridge(3, writer(None, LOAD_OPS_BRIDGE), None);
    let (current, old) = (server.sync_answer(2), server.sync_answer(3));
    assert!(current["hydrate"].to_string().contains(r#""state""#), "{current:?}");
    // Bridges 20 read states two ways, so one gets none to misread.
    assert!(!old["hydrate"].to_string().contains(r#""state""#), "{old:?}");
    assert_eq!(old["hydrateKeys"], json!([]));
    assert!(server.status(&lane).unwrap().sync.warning.unwrap_or_default().contains("bridge 20, which misses"));
    // Its resolve would neither set references nor fail when Studio's side went unwritten.
    server.report_bridge(3, diverged_hydrate(&server, &lane, LOAD_OPS_BRIDGE), None);
    let refused = server.resolve(&lane, &[], Keep::Files).unwrap_err();
    assert!(refused.starts_with("Resolving needs Hangar bridge 21; this Studio runs bridge 20."), "{refused}");
}

#[test]
fn a_capped_hydrate_lists_the_rest_once_the_listed_are_resolved() {
    let (_dir, server, _host, lane) = hangar_lane();
    let main = main_id(&server, &lane);
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.sync_answer(1); // owned
    let mut hydrate = diverged_hydrate(&server, &lane, STATE_BRIDGE);
    hydrate.diverged = Some(Diverged { differs: vec![main.clone()], capped: true, ..Diverged::default() });
    server.report_bridge(1, hydrate, None);
    assert!(!server.sync_answer(1).contains_key("hydrate"));
    let resolving = start_resolve(&server, &lane, vec![format!("1:{main}")], Keep::Files);
    let command = resolve_command(&server);
    server.link.poll(1, Some((command.id, Ok(json!({ "kept": "files" })))), Duration::ZERO);
    assert!(resolving.join().unwrap().is_ok());
    // The bridge listed only the first divergences: matching again lists the rest.
    assert!(server.sync_answer(1).contains_key("hydrate"));
}

/// The id of the node named `name` in a hydrate's tree.
fn node_id(node: &Value, name: &str) -> Option<String> {
    if node["name"] == name {
        return node["id"].as_str().map(str::to_string);
    }
    node["children"].as_array()?.iter().find_map(|child| node_id(child, name))
}

#[test]
fn use_files_from_a_tree_that_moved_on_and_the_patches_after_it_never_overlap() {
    let (dir, server, _host, lane) = hangar_lane();
    let folder = dir.path().join("game");
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    let changed = |path: &str| server.on_files(&lane, &sync, vec![std::path::absolute(folder.join(path)).unwrap()]);
    let id = |name: &str| node_id(&sync.tree().hydrate(), name).unwrap();
    std::fs::create_dir_all(folder.join("src/lib")).unwrap();
    std::fs::write(folder.join("src/lib/a.luau"), "return 1").unwrap();
    let project = r#"{"name": "Game", "tree": {"$className": "DataModel", "ServerScriptService": {
        "$className": "ServerScriptService", "Main": {"$path": "src/main.server.luau"}, "Lib": {"$path": "src/lib"}}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    changed("default.project.json");
    server.build_for_studio(&lane, &[], None, Dialect::Rojo).unwrap();
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.sync_answer(1); // owned
    let start = server.status(&lane).unwrap().sync.revision;
    // Its Studio lacks Lib, and waits for a side to be picked while the files move on: a script
    // added in Lib, another removed, and Main edited.
    let lacking = Diverged { missing: vec![id("Lib")], ..Diverged::default() };
    let hydrated = Some(Hydrated { matched: 2, missing: 1, extra: 0 });
    server.report_bridge(1, Poll { hydrated, diverged: Some(lacking), ..writer(None, STATE_BRIDGE) }, None);
    std::fs::write(folder.join("src/lib/b.luau"), "return 2").unwrap();
    changed("src/lib/b.luau");
    std::fs::remove_file(folder.join("src/lib/a.luau")).unwrap();
    changed("src/lib/a.luau");
    edit(&server, &lane, "print(2)");
    let end = server.status(&lane).unwrap().sync.revision;
    assert_eq!(end, start + 3);

    // Use files gives it Lib as the files have it now.
    let resolving = start_resolve(&server, &lane, vec![], Keep::Files);
    let command = resolve_command(&server);
    assert_eq!(command.args["added"].as_array().unwrap().len(), 1, "{}", command.args);
    server.link.poll(1, Some((command.id, Ok(json!({ "kept": "files" })))), Duration::ZERO);
    assert!(resolving.join().unwrap().is_ok());
    // The patches since its hydrate still come, for what it matched (Main's edit), without what
    // Use files gave it: b is not added twice.
    let mut patches = Vec::new();
    for revision in start + 1..=end {
        let (kind, patch) = next(&server, 1).unwrap();
        assert_eq!((kind, patch["revision"].as_u64()), ("sync", Some(revision)));
        patches.push(patch);
        server.report_bridge(1, writer(Some(revision), STATE_BRIDGE), None);
    }
    let added: usize = patches.iter().map(|patch| patch["added"].as_array().map_or(0, Vec::len)).sum();
    assert_eq!(added, 0, "{patches:?}");
    let updated = patches.iter().flat_map(|patch| patch["updated"].as_array().cloned().unwrap_or_default());
    assert!(updated.into_iter().any(|update| update["source"] == "print(2)"), "{patches:?}");
    assert_eq!(next(&server, 1), None);
}

#[test]
fn a_studio_with_the_widget_holds_sync_until_a_side_is_picked() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.sync_answer(1); // owned
    let started = Instant::now();
    let answer = server.poll_bridge(1, diverged_hydrate(&server, &lane, STATE_BRIDGE), None);
    assert!(started.elapsed() < Duration::from_secs(1), "the widget hears at once, not after a held poll");
    let pending = &answer["pending"];
    let counts = (&pending["differs"], &pending["filesOnly"], &pending["studioOnly"]);
    assert_eq!(counts, (&json!(1), &json!(0), &json!(1)));
    // And which they are, by kind and path (bridge 24).
    let examples = pending["examples"].as_array().unwrap();
    let mut kinds: Vec<&str> = examples.iter().filter_map(|e| e["kind"].as_str()).collect();
    kinds.sort_unstable();
    assert_eq!(kinds, ["differs", "studioOnly"]);
    assert!(examples.iter().all(|e| e["instance"].is_string()), "{examples:?}");
    assert_eq!((answer["host"].as_str(), answer["project"].as_str()), (Some("test"), Some("Lobby/a1")));

    // No file change, no Studio edit, and the barrier says why at once.
    edit(&server, &lane, "print(2)");
    assert_eq!(next(&server, 1), None);
    assert_eq!(server.writeback_for(1), Some(false));
    let reply = server.studio_changes(1, source_change(&main_id(&server, &lane), "print(9)", None));
    assert!(reply["skipped"][0].as_str().unwrap().contains("Use files or Keep Studio"), "{reply}");
    let error = server.sync_barrier(&lane, Duration::from_secs(5)).unwrap_err();
    assert!(error.contains("Use files or Keep Studio"), "{error}");

    // Picking a side ends the hold before Studio confirms it.
    let resolving = start_resolve(&server, &lane, vec![], Keep::Studio);
    // The first poll may end on the nudge that tells the widget.
    let command = (0..2).find_map(|_| server.link.poll(1, None, Duration::from_secs(5))).expect("a resolve command");
    assert!(!server.connection_answer(1).contains_key("pending"));
    assert_eq!(server.writeback_for(1), Some(true));
    server.link.poll(1, Some((command.id, Ok(json!(null)))), Duration::ZERO);
    assert!(resolving.join().unwrap().is_ok());
}

#[test]
fn large_keep_studio_batches_send_each_key_once_with_time_for_serialization() {
    assert_eq!(keep_studio_timeout(108, Duration::from_secs(60)), Some(Duration::from_secs(45)));
    assert_eq!(keep_studio_timeout(108, Duration::from_secs(100)), None);
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    let mut hydrate = diverged_hydrate(&server, &lane, STATE_BRIDGE);
    let found = hydrate.diverged.as_mut().unwrap();
    let main = found.differs[0].clone();
    found.differs.push(main.clone());
    found.details.push(crate::bridge::Difference {
        id: main,
        property: "Source".into(),
        studio: Some("s8:print(2)".into()),
    });
    let extra = found.extra[0].clone();
    found.extra.extend((1..=107).map(|i| Extra { key: format!("x{i}"), ..extra.clone() }));
    server.report_bridge(1, hydrate, None);
    let status = server.status(&lane).unwrap().sync;
    assert_eq!(status.diverged.len(), 108);
    assert_eq!(status.diverged[0].detail.as_deref(), Some("Source"));
    let mut keys: Vec<_> = status.diverged.into_iter().map(|d| d.key).collect();
    keys.extend_from_within(..);
    let resolving = start_resolve(&server, &lane, keys, Keep::Studio);
    let command = resolve_command(&server);
    assert_eq!(command.args["send"].as_array().unwrap().len(), 1);
    assert_eq!(command.args["extra"].as_array().unwrap().len(), 107);
    assert!(command.seconds >= 60 && command.seconds < 120);
    server.link.poll(1, Some((command.id, Err("Studio timed out".into()))), Duration::ZERO);
    assert!(resolving.join().unwrap().is_err());
    assert_eq!(server.status(&lane).unwrap().sync.diverged.len(), 108);
}

#[test]
fn keeping_a_project_service_in_studio_marks_the_refusal_and_ends_the_choice() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.sync_answer(1);
    let mut hydrate = diverged_hydrate(&server, &lane, STATE_BRIDGE);
    let found = hydrate.diverged.as_mut().unwrap();
    let service = found.extra.pop().unwrap().parent;
    found.differs = vec![service.clone()];
    server.report_bridge(1, hydrate, None);
    assert_eq!(server.writeback_for(1), Some(false));
    let resolving = start_resolve(&server, &lane, vec![], Keep::Studio);
    let command = resolve_command(&server);
    assert_eq!(command.args["send"], json!([service]));
    // Positions refer to the original batch, including anything filtered before writeback.
    // A repeat may suppress a log line, but must carry the same ownership information.
    for _ in 0..2 {
        let changes = vec![json!({"kind": "unknown"}), json!({"kind": "properties", "id": service})];
        let reply = server.studio_changes(1, Changes { synced: Some(0), changes });
        assert_eq!(reply["studioOnly"], json!([2]));
        assert!(reply["unwritten"].as_array().unwrap().contains(&json!(2)));
    }
    server.link.poll(1, Some((command.id, Ok(json!({ "kept": "studio" })))), Duration::ZERO);
    resolving.join().unwrap().unwrap();
    assert!(server.status(&lane).unwrap().sync.diverged.is_empty());
    assert_eq!(server.writeback_for(1), Some(true));
}

#[test]
fn keeping_studio_touches_the_files_only_once_studio_has_kept_its_side() {
    let (_dir, server, _host, lane) = hangar_lane();
    // A file Studio lacks would go; Main's is declared in the project file, so the attempt is logged.
    let tried = || server.logs(&lane).iter().any(|line| line.text.contains("ServerScriptService/Main"));
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.sync_answer(1); // owned
    // Studio lacks Main and has a script of its own.
    let mut hydrate = diverged_hydrate(&server, &lane, STATE_BRIDGE);
    let diverged = hydrate.diverged.as_mut().unwrap();
    diverged.missing = std::mem::take(&mut diverged.differs);
    server.report_bridge(1, hydrate, None);
    let keep_studio = |answer: Result<Value, String>| {
        let resolving = start_resolve(&server, &lane, vec![], Keep::Studio);
        let command = (0..2).find_map(|_| server.link.poll(1, None, Duration::from_secs(5))).expect("a resolve");
        assert_eq!(server.writeback_for(1), Some(true), "Studio watches as it sends its side");
        server.link.poll(1, Some((command.id, answer)), Duration::ZERO);
        resolving.join().unwrap()
    };

    // Studio fails: the files, the list and the choice stay.
    assert!(keep_studio(Err("Two-way sync is not running in this Studio".into())).is_err());
    assert!(!tried());
    let status = server.status(&lane).unwrap();
    assert_eq!(status.sync.diverged.len(), 2);
    assert!(status.sync.studios[0].problem.as_deref().unwrap().contains("Use files or Keep Studio"));

    // With two-way sync off, Studio's side has nowhere to go.
    server.set_writeback(&lane, false).unwrap();
    assert!(server.resolve(&lane, &[], Keep::Studio).unwrap_err().contains("Two-way sync is off"));
    server.set_writeback(&lane, true).unwrap();

    // Keeping Studio for all leaves what only the files have: deleting it takes picking it.
    let kept = keep_studio(Ok(json!({ "kept": "studio" }))).unwrap();
    assert!(kept.contains("1 only in files stay listed"), "{kept}");
    assert!(!tried());
    let left = server.status(&lane).unwrap().sync.diverged;
    assert_eq!(left.iter().map(|d| d.kind).collect::<Vec<_>>(), [DivergenceKind::FilesOnly]);
    assert_eq!(server.writeback_for(1), Some(true), "Studio stopped choosing");
    assert!(server.resolve(&lane, &[left[0].key.clone()], Keep::Studio).is_ok());
    assert!(tried());
    assert!(server.status(&lane).unwrap().sync.diverged.is_empty());
}

#[test]
fn use_files_keeps_the_scripts_it_replaces_in_the_journal() {
    let (_dir, server, _host, lane) = hangar_lane();
    let main = main_id(&server, &lane);
    server.report_bridge(1, writer(None, STATE_BRIDGE), None);
    server.report_bridge(1, diverged_hydrate(&server, &lane, STATE_BRIDGE), None);
    let resolving = start_resolve(&server, &lane, vec![format!("1:{main}")], Keep::Files);
    let capture = (0..2).find_map(|_| server.link.poll(1, None, Duration::from_secs(5))).expect("a capture");
    let roots = json!([["ServerScriptService", "Main"]]);
    assert_eq!((capture.action.as_str(), &capture.args["roots"]), ("capture", &roots));
    server.upload(1, json!({ "entries": [{ "path": ["ServerScriptService", "Main"], "count": 1 }], "data": "AAEC" }));
    let done = Some((capture.id, Ok(json!({ "entries": 1 }))));
    let command = server.link.poll(1, done, Duration::from_secs(5)).expect("a resolve");
    assert_eq!(command.action, "resolve");
    server.link.poll(1, Some((command.id, Ok(json!({ "kept": "files" })))), Duration::ZERO);
    let message = resolving.join().unwrap().unwrap();
    let copy = message.split("the scripts Studio had are in ").nth(1).expect("where the copy is");
    assert_eq!(std::fs::read(copy).unwrap(), [0, 1, 2]);
}

fn next_command(server: &Server) -> crate::link::Command {
    (0..2).find_map(|_| server.link.poll(1, None, Duration::from_secs(5))).expect("a command")
}

type StudioAnswer = std::thread::JoinHandle<Result<StudioOnly, String>>;

fn ask_unsaved(server: &Arc<Server>, since: Option<u64>) -> (StudioAnswer, crate::link::Command) {
    let caller = Arc::clone(server);
    let asking = std::thread::spawn(move || caller.studio_only(1, since, Dialect::Rojo));
    (asking, next_command(server))
}

fn known_changes(asking: StudioAnswer) -> Unsaved {
    let Ok(StudioOnly::Known(found)) = asking.join().unwrap() else { panic!("the Studio can tell") };
    found
}

#[test]
fn a_studio_says_what_lives_only_there_with_its_changed_terrain() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, UNSAVED_BRIDGE), None);

    // A bridge with no record of what its Studio opened with cannot tell.
    let (asking, unsaved) = ask_unsaved(&server, None);
    assert_eq!(unsaved.action, "unsaved");
    server.link.poll(1, Some((unsaved.id, Ok(json!({ "known": false })))), Duration::ZERO);
    assert!(matches!(asking.join().unwrap(), Ok(StudioOnly::Unknown)));

    let (asking, unsaved) = ask_unsaved(&server, None);
    // A large Terrain comes in tiles, over as many posts as it takes.
    server.upload(1, json!({ "groups": [{ "parent": "Workspace", "count": 2, "data": "AAEC" }], "terrain": ["AwQ="] }));
    server.upload(1, json!({ "groups": [], "terrain": ["BQ=="] }));
    let changed = "Workspace.Map.Door (CFrame)";
    let known = json!({ "known": true, "groups": 1, "terrain": 2, "published": true, "changed": changed, "stamp": 7 });
    server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
    let found = known_changes(asking);
    let models: Vec<_> = found.models.iter().map(|m| (m.parent.as_str(), m.count, m.model.as_slice())).collect();
    assert_eq!(models, [("Workspace", 2, &[0, 1, 2][..])]);
    assert_eq!((found.terrain, found.cleared, found.published), (vec![vec![3, 4], vec![5]], false, true));
    assert_eq!(found.edited, Some(Edited::First(changed.into())), "an edit to the published place's own instances");

    // Asked again with its stamp just before the Studio ends: no edit came since.
    let (asking, again) = ask_unsaved(&server, found.stamp);
    assert_eq!(again.args["since"], 7);
    let unchanged = json!({ "known": true, "unchanged": true, "stamp": 7 });
    server.link.poll(1, Some((again.id, Ok(unchanged))), Duration::ZERO);
    assert!(matches!(asking.join().unwrap(), Ok(StudioOnly::Unchanged)));

    // A cleared Terrain uploads nothing, and a name past its limit is cut.
    let (asking, unsaved) = ask_unsaved(&server, None);
    let long = "a".repeat(1000);
    let known = json!({ "known": true, "groups": 0, "published": true, "cleared": true, "changed": long });
    server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
    let found = known_changes(asking);
    assert!(found.cleared && found.terrain.is_empty());
    assert!(matches!(found.edited, Some(Edited::First(changed)) if changed.len() < long.len()));

    // A tile the reply counts that never arrived saves nothing.
    let (asking, unsaved) = ask_unsaved(&server, None);
    server.upload(1, json!({ "terrain": ["AwQ="] }));
    let known = json!({ "known": true, "groups": 0, "terrain": 2, "accounted": true });
    server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
    assert!(asking.join().unwrap().is_err());

    // In any lane, every edit is accounted for only where its bridge saw them all from the start:
    // not through an older bridge's record. Nothing accounts for an edit an earlier build names as
    // unwritten, unchecked, nor for a service's own edit (the bridge's state at open takes in
    // Hangar's writes).
    let services = json!([{ "service": 5 }, { "service": "Lighting", "attribute": "Mood" }]);
    let door = "Workspace.Door (properties)";
    for (accounted, unwritten, edited) in [
        (true, None, None),
        (false, None, Some(Edited::Untracked)),
        (true, Some(door), Some(Edited::Unwritten(door.into(), NotWritten::Refused))),
        (true, None, Some(Edited::Service("Lighting (attribute Mood)".into()))),
    ] {
        let (asking, unsaved) = ask_unsaved(&server, None);
        let services = if edited.is_some() { services.clone() } else { json!([]) };
        let known = json!({ "known": true, "groups": 0, "published": false, "accounted": accounted,
            "unwritten": unwritten, "services": services });
        server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
        let found = known_changes(asking);
        assert_eq!(found.edited, edited, "accounted: {accounted}, unwritten: {unwritten:?}");
        assert_eq!(found.unchecked, None);
    }

    // Each edit the bridge lists as unwritten is checked against the files as the lane closes: one
    // they hold now counts as written, however it got there (undone with two-way sync off, or sent
    // in a batch Hangar did not answer), and an alias by what the files keep it in (Enabled in
    // Disabled, a script's default here).
    let (main, script) = (main_id(&server, &lane), "ServerScriptService.Main");
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    let service = sync.tree().hydrate()["children"][0]["id"].clone();
    let hash = hangar_sync::source_hash;
    let unwritten = |why| Some(Edited::Unwritten(script.into(), why));
    for (key, state, why, edited) in [
        ("Source", json!({ "source": hash("print(1)") }), "refused", None),
        ("Source", json!({ "source": hash("print(2)") }), "refused", unwritten(NotWritten::Refused)),
        ("Enabled", json!({ "hashes": { "Disabled": hash("pDisabled=f") } }), "unsent", None),
        ("Enabled", json!({ "hashes": { "Disabled": hash("pDisabled=t") } }), "unsent", unwritten(NotWritten::Unsent)),
        ("Parent", json!({ "parent": service }), "unanswered", None),
        ("Parent", json!({ "removed": true }), "unanswered", unwritten(NotWritten::Unanswered)),
        ("@Mood", json!({ "hashes": { "@": 0 } }), "refused", None),
        ("Name", json!({ "name": "Main2" }), "refused", unwritten(NotWritten::Refused)),
    ] {
        let (asking, unsaved) = ask_unsaved(&server, None);
        let mut entry = json!({ "id": &main, "name": "Main", "edits": { key: { "what": script, "why": why } } });
        entry.as_object_mut().unwrap().extend(state.as_object().unwrap().clone());
        let known = json!({ "known": true, "groups": 0, "published": false, "accounted": true,
            "unwrittenEdits": [entry], "services": [] });
        server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
        let found = known_changes(asking);
        assert_eq!(found.edited, edited, "{key} with {state}");
    }
    // An instance past those one reply hashes is asked for, hashed, in a page of its own; one Studio
    // does not answer for stays unwritten.
    let state = json!({ "id": &main, "name": "Main", "hashes": { "Disabled": hash("pDisabled=f") } });
    let gone = unwritten(NotWritten::Unanswered);
    for (answer, edited) in [(Ok(json!({ "entries": [state] })), None), (Err("gone".to_string()), gone)] {
        let (asking, unsaved) = ask_unsaved(&server, None);
        let edits = json!({ "Enabled": { "what": script, "why": "unanswered" } });
        let entry = json!({ "id": &main, "name": "Main", "unhashed": true, "edits": edits });
        let known = json!({ "known": true, "groups": 0, "published": false, "accounted": true,
            "unwrittenEdits": [entry], "services": [] });
        server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
        let page = next_command(&server);
        assert_eq!((page.action.as_str(), &page.args["ids"]), ("unwrittenOf", &json!([&main])));
        server.link.poll(1, Some((page.id, answer)), Duration::ZERO);
        let found = known_changes(asking);
        assert_eq!(found.edited, edited);
    }
    // A capture taken again because the stamp moved is checked the same way.
    let (asking, unsaved) = ask_unsaved(&server, Some(7));
    let entry = json!({ "id": &main, "name": "Main2", "edits": { "Name": { "what": script, "why": "refused" } } });
    let known = json!({ "known": true, "groups": 0, "published": false, "accounted": true,
        "unwrittenEdits": [entry], "services": [], "stamp": 8 });
    server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
    let found = known_changes(asking);
    assert_eq!((found.edited, found.stamp), (unwritten(NotWritten::Refused), Some(8)));

    // An older build leaves out `accounted`, so closing goes by what it reports and names what it
    // cannot check. In a published lane it tells only with `tracked`; the oldest lists no services.
    let lighting = Some(Edited::Service("Lighting (attribute Mood)".into()));
    for (published, tracked, services, edited, unchecked) in [
        (false, false, None, None, Unchecked::UnwrittenAndServices),
        (false, true, Some(services.clone()), lighting, Unchecked::Unwritten),
        (true, false, None, Some(Edited::Older), Unchecked::UnwrittenAndServices),
        (true, true, Some(json!([])), None, Unchecked::Unwritten),
    ] {
        let (asking, unsaved) = ask_unsaved(&server, None);
        let mut known = json!({ "known": true, "groups": 0, "published": published, "tracked": tracked });
        if let Some(services) = services {
            known["services"] = services;
        }
        server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
        let found = known_changes(asking);
        assert_eq!((found.edited, found.unchecked), (edited, Some(unchecked)), "published: {published}");
    }
}

#[test]
fn a_studio_hangar_does_not_sync_is_checked_against_its_files_read_as_it_closes() {
    let (dir, server, _host, lane) = hangar_lane();
    // As a Rojo or Argon lane: its files are read with its place's rules as it closes, as they are then.
    server.stop(&lane);
    let project = dir.path().join("game/default.project.json");
    let text = r#"{"name": "Game", "tree": {"$className": "DataModel",
        "Lighting": {"$className": "Lighting", "$properties": {"Brightness": 2}},
        "ServerScriptService": {"$className": "ServerScriptService", "Main": {"$path": "src/main.server.luau"}}}}"#;
    std::fs::write(&project, text).unwrap();
    server.report_bridge(1, writer(None, UNSAVED_BRIDGE), None);
    let tree = Tree::open_as(&project, Dialect::Rojo).unwrap().hydrate();
    let service = |name: &str| tree["children"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap();
    let (lighting, main) = (&service("Lighting")["id"], &service("ServerScriptService")["children"][0]["id"]);
    let hash = hangar_sync::source_hash;
    let script = "ServerScriptService.Main";
    // An edit another tool wrote from the files (Rojo sets what a file says) counts as written, of
    // a service too; one they do not hold keeps the Studio open.
    for (source, brightness, edited) in [
        ("print(1)", "pBrightness=n2000", None),
        ("print(2)", "pBrightness=n2000", Some(Edited::Unwritten(script.into(), NotWritten::Unsent))),
        ("print(1)", "pBrightness=n3000", Some(Edited::Service("Lighting (Brightness)".into()))),
    ] {
        let (asking, unsaved) = ask_unsaved(&server, None);
        // The bridge tells what lives only there by the files' paths and classes.
        let scripts = json!(["ServerScriptService", "ServerScriptService", [["Main", "Script", []]]]);
        assert!(unsaved.args["mapped"].as_array().unwrap().contains(&scripts), "{}", unsaved.args);
        let edits = json!({ "Source": { "what": script, "why": "unsent" } });
        let entry = json!({ "id": main, "name": "Main", "source": hash(source), "edits": edits });
        let hashes = json!({ "Brightness": hash(brightness) });
        let services = json!([{ "service": "Lighting", "property": "Brightness", "id": lighting, "hashes": hashes }]);
        let known = json!({ "known": true, "groups": 0, "published": false, "accounted": true,
            "unwrittenEdits": [entry], "services": services });
        server.link.poll(1, Some((unsaved.id, Ok(known))), Duration::ZERO);
        let found = known_changes(asking);
        assert_eq!(found.edited, edited, "{source}, {brightness}");
    }
}

/// A poll from a bridge 6 in `context`.
fn bridge6(place_id: u64, place_name: Option<&str>, context: Context) -> Poll {
    let status = Reported { bridge: Some(PLAYTEST_BRIDGE), ..Reported::default() };
    Poll { status, ..poll(place_id, place_name, context) }
}

#[test]
fn a_protected_place_matches_its_studio_but_never_sends_it_files() {
    let (dir, server, host, _lane) = hangar_lane();
    let place = TargetId::place("Lobby");
    host.places.lock().unwrap().push((123456, None, place.clone()));
    server.add_target(&place, &dir.path().join("game"), Some("default.project.json".into()));
    server.set_protected(&place, true).unwrap();
    assert!(server.set_protected(&TargetId::lane("Lobby", "a1"), true).is_err(), "lanes are never protected");
    server.start(&place).unwrap();
    server.report_bridge(1, bridge6(123456, None, Context::Edit), None);
    assert_eq!(next(&server, 1).unwrap().0, "hydrate", "it is matched, so its edits can come back");
    let script = dir.path().join("game/src/main.server.luau");
    std::fs::write(&script, "print(2)").unwrap();
    let sync = server.lock().targets[&place].hangar.clone().unwrap();
    server.on_files(&place, &sync, vec![std::path::absolute(&script).unwrap()]);
    assert_eq!(server.status(&place).unwrap().sync.revision, 1);
    assert_eq!(next(&server, 1), None, "no file change is sent");
    assert_eq!(server.synced(&place), Ok(true), "and nothing is waited on");
    let error = server.resolve(&place, &[], Keep::Files).unwrap_err();
    assert!(error.contains("protected"), "{error}");
}

#[test]
fn a_playtest_server_takes_file_changes_only_with_playtest_sync_on() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, WRITEBACK_BRIDGE), None);
    server.report_bridge(2, bridge6(0, Some(FILE), Context::Server), None);
    assert!(server.sync_answer(2).is_empty(), "off by default");
    server.set_playtest_sync(&lane, true).unwrap();
    assert_eq!(next(&server, 2).unwrap().0, "hydrate");
    edit(&server, &lane, "print(2)");
    assert_eq!(next(&server, 2).unwrap().1["updated"][0]["source"], "print(2)");
    // The playtest is not one of the lane's Studios: it never holds up the barrier.
    server.report_bridge(1, writer(Some(1), WRITEBACK_BRIDGE), None);
    assert_eq!(server.synced(&lane), Ok(true));
    let old = Poll {
        status: Reported { bridge: Some(WRITEBACK_BRIDGE), ..Reported::default() },
        ..bridge6(0, Some(FILE), Context::Server)
    };
    server.report_bridge(3, old, None);
    assert!(server.sync_answer(3).is_empty(), "an older bridge cannot sync a playtest");
}

#[test]
fn a_client_call_goes_to_the_playtest_server_naming_the_player() {
    let (_dir, server, _host, lane) = hangar_lane();
    server.report_bridge(1, writer(None, CLIENT_BRIDGE), None);
    let playtest = |bridge| Poll {
        status: Reported { bridge: Some(bridge), ..Reported::default() },
        ..poll(0, Some(FILE), Context::Server)
    };
    server.report_bridge(2, playtest(CLIENT_BRIDGE - 1), None);
    let refused = server.studio(&lane, "tree", json!({ "player": "Player2" }), Context::Client).unwrap_err();
    assert!(refused.starts_with("This Studio tool in a client needs Hangar bridge 18"), "{refused}");

    server.report_bridge(2, playtest(CLIENT_BRIDGE), None);
    let calling = Arc::clone(&server);
    let target = lane.clone();
    let call =
        std::thread::spawn(move || calling.studio(&target, "tree", json!({ "player": "Player2" }), Context::Client));
    let command = server.link.poll(2, None, Duration::from_secs(5)).unwrap();
    assert_eq!(command.action, "tool");
    assert_eq!((&command.args["client"], command.args.get("player")), (&json!("Player2"), None));
    server.link.poll(2, Some((command.id, Ok(json!({ "roots": [] })))), Duration::ZERO);
    assert_eq!(call.join().unwrap().unwrap().0, json!({ "roots": [] }));

    // Without a player, the first ready client.
    let calling = Arc::clone(&server);
    let call = std::thread::spawn(move || {
        calling.run_luau(
            &lane,
            &RunLuau {
                code: "return 1".into(),
                context: LuauContext::Client,
                player: None,
                game: false,
                timeout: Some(300),
            },
        )
    });
    let command = server.link.poll(2, None, Duration::from_secs(5)).unwrap();
    assert_eq!((command.action.as_str(), &command.args["client"]), ("luau", &json!(true)));
    assert_eq!(command.seconds, 300, "the call's own limit, which the bridge stops it at");
    server.link.poll(2, Some((command.id, Ok(json!({ "returnValue": 1 })))), Duration::ZERO);
    call.join().unwrap().unwrap();
}

#[test]
fn stopping_a_playtest_fails_what_waits_on_its_server_at_once() {
    let (_dir, server, _host, lane) = hangar_lane();
    let edit = |playtest: Option<&str>| Poll {
        status: Reported { bridge: Some(CLIENT_BRIDGE), playtest: playtest.map(str::to_string), ..Reported::default() },
        ..poll(0, Some(FILE), Context::Edit)
    };
    server.report_bridge(1, edit(Some("play")), None);
    let status = Reported { bridge: Some(CLIENT_BRIDGE), ..Reported::default() };
    server.report_bridge(2, Poll { status, ..poll(0, Some(FILE), Context::Server) }, None);
    let stopping = {
        let (server, lane) = (Arc::clone(&server), lane.clone());
        std::thread::spawn(move || server.stop_playtest(&lane))
    };
    let stop = server.link.poll(2, None, Duration::from_secs(5)).unwrap();
    assert_eq!(stop.action, "stop");
    // Another session's Luau for that server comes meanwhile, and is handed with stop's answer as
    // the server ends.
    let luau = {
        let (server, lane) = (Arc::clone(&server), lane.clone());
        let call = RunLuau {
            code: "return 1".into(),
            context: LuauContext::Server,
            player: None,
            game: false,
            timeout: Some(60),
        };
        std::thread::spawn(move || (Instant::now(), server.run_luau(&lane, &call)))
    };
    // Queued behind stop: its 60 s come on top of stop's.
    assert!(server.wait_until(Duration::from_secs(5), || server.link.backlog(2) > Duration::from_secs(60)));
    let handed = server.link.poll(2, Some((stop.id, Ok(json!(null)))), Duration::ZERO).unwrap();
    assert_eq!(handed.action, "luau");
    // Stop lets go of the server before its Studio reports the playtest over.
    assert!(server.wait_until(Duration::from_secs(5), || !server.lock().bridges.contains_key(&2)));
    server.report_bridge(1, edit(None), None);
    stopping.join().unwrap().unwrap();
    let (started, ran) = luau.join().unwrap();
    assert_eq!(ran.unwrap_err(), PLAYTEST_ENDED);
    assert!(started.elapsed() < Duration::from_secs(10), "not after its whole wait");
}

#[test]
fn in_team_create_a_studio_locked_out_does_not_sync() {
    let (_dir, server, _host, lane) = hangar_lane();
    let locked = Poll { locked_by: Some("Alex Rivera".into()), ..bridge6(0, Some(FILE), Context::Edit) };
    server.report_bridge(1, locked, None);
    assert!(server.sync_answer(1).is_empty());
    let status = server.status(&lane).unwrap();
    assert_eq!(status.sync.locked_by.as_deref(), Some("Alex Rivera"));
    assert!(status.sync.studios.is_empty(), "it is not one of the lane's syncing Studios");
    let synced = server.synced(&lane).unwrap_err();
    assert!(synced.ends_with("does not sync: in Team Create, Alex Rivera's Studio holds the sync lock"), "{synced}");
    // Once it holds the lock, it syncs.
    server.report_bridge(1, bridge6(0, Some(FILE), Context::Edit), None);
    assert_eq!(server.status(&lane).unwrap().sync.locked_by, None);
    assert_eq!(server.status(&lane).unwrap().sync.studios.len(), 1);
}

#[test]
fn a_studio_on_a_place_the_project_refuses_takes_tools_but_does_not_sync() {
    let (dir, server, host, lane) = hangar_lane();
    let folder = dir.path().join("game");
    let project = r#"{"name": "Game", "servePlaceIds": [111], "blockedPlaceIds": [123456],
        "tree": {"$className": "DataModel", "ServerScriptService": {"$className": "ServerScriptService",
        "Main": {"$path": "src/main.server.luau"}}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    server.on_files(&lane, &sync, vec![std::path::absolute(folder.join("default.project.json")).unwrap()]);
    // The lane's Studio opened a place file Hangar built (PlaceId 0): it still syncs.
    server.report_bridge(1, writer(None, WRITEBACK_BRIDGE), None);
    assert_eq!(server.writeback_for(1), Some(true));
    // A Studio on a place servePlaceIds lists connects on its own; others wait for Connect.
    assert!(server.connects(111));
    assert!(!server.connects(123456), "blocked");
    assert!(!server.connects(222) && !server.connects(0));

    let place = TargetId::place("Lobby");
    host.places.lock().unwrap().push((123456, None, place.clone()));
    server.add_target(&place, &folder, Some("default.project.json".into()));
    server.start(&place).unwrap();
    let published = || Poll { place_id: 123456, place_name: None, ..writer(None, WRITEBACK_BRIDGE) };
    server.report_bridge(2, published(), None);
    server.report_bridge(2, published(), None);
    assert!(server.sync_answer(2).is_empty(), "it is never matched");
    assert_eq!(server.writeback_for(2), Some(false), "nor sends edits");
    let status = server.status(&place).unwrap();
    assert!(status.sync.studios.is_empty(), "it is not one of the place's syncing Studios");
    assert_eq!(status.edit_bridge, Some(2), "tools still reach it");
    // A call there, such as a render, hears that it does not sync instead of that it synced.
    let synced = server.synced(&place).unwrap_err();
    assert!(synced.contains("does not sync: the project's blockedPlaceIds lists place 123456"), "{synced}");
    let refused = "Not syncing this Studio: the project's blockedPlaceIds lists place 123456";
    assert_eq!(server.logs(&place).iter().filter(|l| l.text == refused).count(), 1, "said once");
}

#[test]
fn a_synced_studio_takes_the_projects_place_ids_only_where_the_host_gives_them() {
    let (dir, server, host, lane) = hangar_lane();
    let folder = dir.path().join("game");
    let project = r#"{"name": "Game", "placeId": 123456, "gameId": "654321",
        "tree": {"$className": "DataModel", "ServerScriptService": {"$className": "ServerScriptService",
        "Main": {"$path": "src/main.server.luau"}}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    server.on_files(&lane, &sync, vec![std::path::absolute(folder.join("default.project.json")).unwrap()]);
    // As `hangar-sync serve` routes it, the Studio stays on its target whatever place it reports.
    host.places.lock().unwrap().push((123456, None, lane.clone()));
    let matched = |place_id, game_id| Poll {
        hydrated: Some(Hydrated { matched: 2, missing: 0, extra: 0 }),
        place_id,
        game_id,
        ..writer(None, HYDRATED_BRIDGE)
    };
    server.report_bridge(1, matched(0, None), None);
    // The app never gives them: a lane would reach the live game's DataStores.
    assert_eq!(server.place_ids_for(1), None);
    host.sets_place_ids.store(true, std::sync::atomic::Ordering::SeqCst);
    let ids = Some(json!({"place": 123456, "game": 654321}));
    assert_eq!(server.place_ids_for(1), ids);
    server.report_bridge(1, matched(123456, None), None);
    assert_eq!(server.place_ids_for(1), ids, "until it reports both");
    server.report_bridge(1, matched(123456, Some(654321)), None);
    assert_eq!(server.place_ids_for(1), None);
}

#[test]
fn a_studio_not_built_from_the_files_hears_it_keeps_what_scripts_cannot_set() {
    let (dir, server, host, lane) = hangar_lane();
    let folder = dir.path().join("game");
    let project = r#"{"name": "Game", "tree": {"$className": "DataModel",
        "Workspace": {"$className": "Workspace", "$properties": {"RejectCharacterDeletions": 2, "Gravity": 100}}, "ServerScriptService": {"$className": "ServerScriptService",
        "Main": {"$path": "src/main.server.luau"}}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    server.on_files(&lane, &sync, vec![std::path::absolute(folder.join("default.project.json")).unwrap()]);
    // The lane's Studio opened Hangar's build (PlaceId 0), which has the files' value.
    server.report_bridge(1, writer(None, SHARED_BRIDGE), None);
    assert_eq!(server.status(&lane).unwrap().sync.warning, None);
    assert_eq!(server.kept_once(&lane), None);

    // One on the published place keeps its own: status says so, and the barrier once.
    let place = TargetId::place("Lobby");
    host.places.lock().unwrap().push((123456, None, place.clone()));
    server.add_target(&place, &folder, Some("default.project.json".into()));
    server.start(&place).unwrap();
    server.report_bridge(2, Poll { place_id: 123456, place_name: None, ..writer(None, SHARED_BRIDGE) }, None);
    let warning = server.status(&place).unwrap().sync.warning.unwrap_or_default();
    let set = "The project sets Workspace.RejectCharacterDeletions (Enabled), which Studio does not let plugins";
    assert!(warning.starts_with(set), "{warning}");
    assert!(!warning.contains("Gravity"), "scripts set it, so it syncs");
    assert_eq!(server.kept_once(&place), Some(warning));
    assert_eq!(server.kept_once(&place), None, "once a Studio");
}

#[test]
fn rojo_is_offered_to_edit_studios_but_never_a_protected_one() {
    let (_dir, server, host, lane) = hangar_lane();
    *host.rojo.lock().unwrap() = Some(RojoOffer { id: "1-1".into(), port: 34900, accept: true });
    server.report_bridge(1, poll(0, Some(FILE), Context::Edit), None);
    server.report_bridge(2, poll(0, Some(FILE), Context::Server), None);
    assert_eq!(server.connection_answer(1)["rojo"], json!({ "id": "1-1", "port": 34900, "accept": true }));
    assert!(!server.connection_answer(2).contains_key("rojo"), "a playtest is never synced by Rojo");
    server.lock().target(&lane).unwrap().protected = true;
    assert!(!server.connection_answer(1).contains_key("rojo"));
}

#[test]
fn a_second_tool_writing_to_a_hangar_synced_studio_warns_until_it_stops() {
    let (_dir, server, _host, lane) = hangar_lane();
    let warning = |status: Value| {
        let poll = json!({ "placeId": 0, "placeName": FILE, "status": status });
        server.report_bridge(1, serde_json::from_value(poll).unwrap(), None);
        server.status(&lane).unwrap().sync.warning
    };
    assert!(warning(json!({ "bridge": 13, "otherSync": "argon" })).unwrap().starts_with("Argon writes to this Studio"));
    assert_eq!(warning(json!({ "bridge": 13 })), None);
}

#[test]
fn a_studio_selection_names_the_files_behind_it_and_studios_are_listed() {
    let (_dir, server, _host, lane) = hangar_lane();
    let main = main_id(&server, &lane);
    server.report_bridge(1, Poll { game_id: Some(654321), ..bridge6(0, Some(FILE), Context::Edit) }, None);
    let selection = Selection { ids: vec![main, "gone".into()], others: vec!["Workspace/Camera".into()] };
    server.report_selection(1, selection);
    assert_eq!(
        server.status(&lane).unwrap().sync.selection,
        vec![
            Selected { instance: "ServerScriptService/Main".into(), file: Some("src/main.server.luau".into()) },
            Selected { instance: "Workspace/Camera".into(), file: None },
        ]
    );
    let open = server.studios();
    assert_eq!(open.len(), 1);
    assert_eq!((open[0].bridge, open[0].universe_id, open[0].syncs.as_deref()), (1, 654321, Some("Lobby/a1")));
    assert_eq!(open[0].name, FILE);
}

#[test]
fn exports_name_only_containers_hangar_imports() {
    let fine = json!({ "roots": [{ "path": ["StarterPlayer", "StarterPlayerScripts"],
        "className": "StarterPlayerScripts", "children": "" }] });
    assert_eq!(export_roots(&fine).unwrap()[0].path, ["StarterPlayer", "StarterPlayerScripts"]);
    for bad in [
        json!({}),
        json!({ "roots": [{ "path": ["../x"], "className": "Folder" }] }),
        json!({ "roots": [{ "path": ["A", "B", "C"], "className": "Folder" }] }),
    ] {
        assert!(export_roots(&bad).is_err(), "{bad}");
    }
}

#[test]
fn a_studio_only_target_takes_studios_without_syncing() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(TestHost::default());
    let server = Server::new(dir.path().join("data"), Arc::clone(&host));
    let studio = TargetId::place("Studio");
    host.places.lock().unwrap().push((0, Some(FILE.into()), studio.clone()));
    server.add_target(&studio, dir.path(), None);
    assert!(server.start(&studio).is_err(), "nothing to sync");
    let started = Instant::now();
    let answer = server.poll_bridge(1, writer(None, CHOOSE_BRIDGE), None);
    assert!(started.elapsed() < Duration::from_secs(1), "a first poll is answered at once");
    assert_eq!(answer["host"], "test");
    assert_eq!(server.edit_bridge(&studio), Ok(1), "its Studio can run Luau");
    // A second Studio there leaves the tools in the first, however the two take turns polling.
    for bridge in [2, 1, 2] {
        server.report_bridge(bridge, writer(None, CHOOSE_BRIDGE), None);
    }
    assert_eq!(server.edit_bridge(&studio), Ok(1), "tools keep to the Studio there first");
    assert!(server.sync_answer(1).is_empty());
    assert_eq!(server.writeback_for(1), Some(false), "it never watches Studio");
    assert_eq!(server.sync_barrier(&studio, Duration::from_secs(5)), Ok(0), "the barrier passes at once");
    assert!(!server.connection_answer(1).contains_key("revision"));

    // Gone with its session: its Studios belong to none at once, and report again now, so a
    // session picking the Studio next gets a target of its own instead of the one that went.
    server.remove_target(&studio);
    assert!(server.studios().iter().all(|open| open.syncs.is_none()));
    assert_eq!(server.link.hold(1, None, Duration::from_secs(5)), Held::Woken);
    server.add_target(&studio, dir.path(), None);
    assert_eq!(server.link.hold(1, None, Duration::from_secs(5)), Held::Woken, "taken without waiting out a hold");
}

/// A playtest may start any moment, so an Edit-mode bridge never waits out a held poll to learn it.
#[test]
fn a_bridge_hears_a_keep_cursor_change_at_once() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(TestHost::default());
    let server = Server::new(dir.path().join("data"), Arc::clone(&host));
    let told = |keep| Poll { keep_cursor: Some(keep), ..poll(0, Some(FILE), Context::Edit) };
    assert_eq!(server.poll_bridge(1, told(false), None)["keepCursor"], false);

    host.keep_cursor.store(true, Ordering::SeqCst);
    let started = Instant::now();
    assert_eq!(server.poll_bridge(1, told(false), None)["keepCursor"], true, "told wrong: answered at once");
    assert!(started.elapsed() < Duration::from_secs(1));

    let held = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.poll_bridge(1, told(true), None))
    };
    std::thread::sleep(Duration::from_millis(200));
    host.keep_cursor.store(false, Ordering::SeqCst);
    let started = Instant::now();
    server.recheck_keep_cursor();
    assert_eq!(held.join().unwrap()["keepCursor"], false, "a recheck ends the held poll");
    assert!(started.elapsed() < Duration::from_secs(1));
}

/// An idle Studio draws at full speed for nobody, so it rests between the things it is asked.
#[test]
fn a_studio_with_nothing_to_do_rests_until_it_hears_something() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(TestHost::default());
    host.rests.store(true, Ordering::SeqCst);
    let server = Server::new(dir.path().join("data"), Arc::clone(&host));
    let resting = || host.resting.load(Ordering::SeqCst);
    let hold = |playtest: Option<&str>, result: Option<CommandResult>| {
        let playtest = playtest.map(str::to_string);
        let status = Reported { bridge: Some(WAKE_BRIDGE), playtest, ..Reported::default() };
        let (server, poll) = (Arc::clone(&server), Poll { status, result, ..poll(0, Some(FILE), Context::Edit) });
        std::thread::spawn(move || server.poll_bridge(1, poll, None))
    };
    let until = |done: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    hold(None, None).join().unwrap();
    assert_eq!(resting(), 0, "it only just connected");

    let held = hold(None, None);
    until(&|| resting() == 1);
    server.link.nudge(1);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(resting(), 1, "nothing new for it");
    let asked = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.link.run(1, "inspect", json!({}), Duration::from_secs(5)))
    };
    let told = held.join().unwrap();
    assert_eq!(told["command"]["action"], "inspect");
    assert_eq!(resting(), 0, "awake before it hears the command");
    let result = CommandResult { id: told["command"]["id"].as_u64().unwrap(), ok: true, value: json!({}) };
    let held = hold(None, Some(result));
    assert!(asked.join().unwrap().is_ok());
    until(&|| resting() == 1); // still in the poll that brought the result
    server.wake(1);
    held.join().unwrap();

    let held = hold(Some("play"), None);
    std::thread::sleep(REST_AFTER * 3);
    assert_eq!(resting(), 0, "a playtest runs");
    server.wake(1);
    held.join().unwrap();

    let held = hold(None, None);
    until(&|| resting() == 1);
    server.rouse(1, Duration::from_secs(60));
    held.join().unwrap();
    let held = hold(None, None);
    std::thread::sleep(REST_AFTER * 3);
    assert_eq!(resting(), 0, "another program has it work");
    server.wake(1);
    held.join().unwrap();
}

/// A bridge that says when its report changed is held long and ends its held poll itself; a
/// playtest's server reads keepCursor from its answers.
#[test]
fn a_bridge_ends_its_held_poll_when_its_report_changes() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new(dir.path().join("data"), Arc::new(TestHost::default()));
    let playtest = || Poll {
        keep_cursor: Some(false),
        status: Reported { bridge: Some(WAKE_BRIDGE), ..Reported::default() },
        ..poll(0, Some(FILE), Context::Server)
    };
    let first = server.poll_bridge(2, playtest(), None);
    assert_eq!(first["keepCursor"], false, "its first poll is answered at once");
    assert_eq!(first["woken"], true, "and asks it to poll again at once");
    let held = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.poll_bridge(2, playtest(), None))
    };
    while !server.link.holds(2) {
        std::thread::yield_now();
    }
    let started = Instant::now();
    server.wake(2);
    let answer = held.join().unwrap();
    assert_eq!((&answer["woken"], &answer["keepCursor"]), (&json!(true), &json!(false)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_studio_tool_names_the_files_behind_its_instances_and_what_its_edits_wrote() {
    let (dir, server, _host, lane) = hangar_lane();
    let main = main_id(&server, &lane);
    server.report_bridge(1, writer(Some(0), SYNC_BRIDGE), None);
    let refused = server.studio(&lane, "tree", json!({}), Context::Edit).unwrap_err();
    assert!(refused.starts_with("This Studio tool needs Hangar bridge 8; this Studio runs bridge 4."), "{refused}");

    server.report_bridge(1, writer(Some(0), CLIENT_BRIDGE), None);
    // An older bridge would change an arbitrary one of same-named siblings, or a script edited
    // meanwhile (bridge 20 too); and it would leave out a search's tag.
    let checked = json!({ "path": "x", "source": "", "expect": "" });
    for (tool, args, needs) in [
        ("set", json!({ "path": "Workspace/Door" }), LOAD_OPS_BRIDGE),
        ("write", checked.clone(), STATE_BRIDGE),
        ("source", json!({ "path": "x", "strict": true }), LOAD_OPS_BRIDGE),
        ("search", json!({ "tag": "Lava" }), LOAD_OPS_BRIDGE),
    ] {
        let refused = server.studio(&lane, tool, args, Context::Edit).unwrap_err();
        let needed = format!("This Studio tool needs Hangar bridge {needs}; this Studio runs bridge 18.");
        assert!(refused.starts_with(&needed), "{refused}");
    }
    server.report_bridge(1, writer(Some(0), LOAD_OPS_BRIDGE), None);
    let refused = server.studio(&lane, "write", checked, Context::Edit).unwrap_err();
    assert!(refused.starts_with("This Studio tool needs Hangar bridge 21; this Studio runs bridge 20."), "{refused}");
    server.sync_answer(1); // owned
    let write = |path: &'static str| {
        let (calling, target) = (Arc::clone(&server), lane.clone());
        std::thread::spawn(move || calling.studio(&target, "write", json!({ "path": path }), Context::Edit))
    };
    let call = write("x");
    // The bridge takes the command, sends its edit back before answering, then answers.
    let command = server.link.poll(1, None, Duration::from_secs(5)).unwrap();
    assert_eq!((command.action.as_str(), &command.args["tool"]), ("tool", &json!("write")));
    // Another call for the same Studio is queued meanwhile, past its sync barrier.
    let next = write("y");
    std::thread::sleep(Duration::from_millis(150));
    server.studio_changes(1, source_change(&main, "print(2)", Some(0)));
    server.report_bridge(1, writer(Some(1), LOAD_OPS_BRIDGE), None);
    let answer = json!({ "path": "ServerScriptService/Main", "hangarId": main });
    // Polls end early on a nudge (the revision the edit made); the bridge polls again.
    let mut result = Some((command.id, Ok(answer.clone())));
    let second = loop {
        if let Some(command) = server.link.poll(1, result.take(), Duration::from_secs(5)) {
            break command;
        }
    };
    let (result, wrote) = call.join().unwrap().unwrap();
    let file = dir.path().join("game").join("src").join("main.server.luau");
    assert_eq!(result, json!({ "path": "ServerScriptService/Main", "file": file.to_string_lossy() }));
    assert_eq!(wrote.unwrap().files, ["wrote src/main.server.luau"]);
    // Each call hears what its own edits wrote.
    server.studio_changes(1, source_change(&main, "print(3)", Some(1)));
    server.link.poll(1, Some((second.id, Ok(answer))), Duration::ZERO);
    let (_, wrote) = next.join().unwrap().unwrap();
    assert_eq!(wrote.expect("the second call's writes").files, ["wrote src/main.server.luau"]);
}

#[test]
fn a_script_opened_in_studio_opens_only_the_luau_file_its_tree_maps_it_to() {
    let (dir, server, host, lane) = hangar_lane();
    let main = main_id(&server, &lane);
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    let service = sync.tree().hydrate()["children"][0]["id"].as_str().unwrap().to_string();
    server.report_bridge(1, writer(None, LOAD_OPS_BRIDGE), None);
    assert!(server.open_script(1, &main));
    assert!(!server.open_script(1, r"C:\Windows\notepad.exe"), "an id is not a path");
    assert!(!server.open_script(1, &service), "its project file is no script's");
    assert!(!server.open_script(2, &main), "only the bridge's own tree");
    let file = dir.path().join("game").join("src").join("main.server.luau");
    assert_eq!(*host.opened.lock().unwrap(), [file]);
}

#[test]
fn roblox_ts_output_is_refused_to_every_call_and_never_named_as_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("game");
    std::fs::create_dir_all(folder.join("out/server")).unwrap();
    let project = r#"{"name": "Game", "tree": {"$className": "DataModel",
        "ServerScriptService": {"$path": "out/server"}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    std::fs::write(folder.join("tsconfig.json"), r#"{"compilerOptions": {"outDir": "out"}}"#).unwrap();
    std::fs::write(folder.join("package.json"), r#"{"devDependencies": {"roblox-ts": "^3.0.0"}}"#).unwrap();
    std::fs::write(folder.join("out/server/main.server.luau"), "print(1)").unwrap();
    let host = Arc::new(TestHost::default());
    let server = Server::new(dir.path().join("data"), Arc::clone(&host));
    let lane = TargetId::lane("Lobby", "a1");
    host.places.lock().unwrap().push((0, Some(FILE.into()), lane.clone()));
    server.add_target(&lane, &folder, Some("default.project.json".into()));
    server.start(&lane).unwrap();
    server.build_for_studio(&lane, &[], None, Dialect::Rojo).unwrap();
    let main = main_id(&server, &lane);
    // Its instances name no file, so an agent edits the .ts sources instead.
    let sync = server.lock().targets[&lane].hangar.clone().unwrap();
    let mut result = json!({ "path": "ServerScriptService/main", "hangarId": main });
    files_for_ids(&mut result, Some(&*sync.tree()));
    assert_eq!(result, json!({ "path": "ServerScriptService/main" }));

    server.report_bridge(1, writer(None, WRITEBACK_BRIDGE), None);
    server.sync_answer(1); // owned
    server.lock().writes.insert(1, (1, StudioWrite::default()));
    let refused = "out: roblox-ts compiles this folder";
    let first = server.studio_changes(1, source_change(&main, "print(2)", None));
    assert!(first["skipped"][0].as_str().unwrap().starts_with(refused), "{first}");
    let second = server.studio_changes(1, source_change(&main, "print(3)", None));
    assert_eq!(second["skipped"], json!([]), "the Studio hears it once a session");
    // A call collecting what its edits wrote hears it every time, so it never takes the edit for written.
    let collected = server.lock().writes[&1].1.skipped.clone();
    assert_eq!(collected.len(), 2, "{collected:?}");
    assert!(collected.iter().all(|line| line.starts_with(refused)), "{collected:?}");
    assert_eq!(std::fs::read_to_string(folder.join("out/server/main.server.luau")).unwrap(), "print(1)");
}

/// Waits up to 5 s for the target's file errors to satisfy `done`.
fn wait_for_errors(server: &Arc<Server>, id: &TargetId, done: impl Fn(&[String]) -> bool) -> Vec<String> {
    let start = std::time::Instant::now();
    loop {
        let errors = server.lock().targets[id].file_errors.clone();
        if done(&errors) || start.elapsed() > Duration::from_secs(5) {
            return errors;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_path_folder_made_after_the_sync_started_is_watched_inside() {
    let dir = tempfile::tempdir().unwrap();
    let folder = std::path::absolute(dir.path().join("game")).unwrap();
    std::fs::create_dir_all(folder.join("src")).unwrap();
    let project = r#"{"name": "MyGame", "tree": {"$className": "DataModel", "StarterGui": {"$path": "src/gui"}}}"#;
    std::fs::write(folder.join("default.project.json"), project).unwrap();
    let server = Server::new(dir.path().join("data"), Arc::new(TestHost::default()));
    let place = TargetId::place("Lobby");
    server.add_target(&place, &folder, Some("default.project.json".into()));
    server.start(&place).unwrap();

    // The folder appears with a meta file that only fails, so the tree changes no instance and
    // makes no patch; the folder must still be watched from then on.
    let gui = folder.join("src/gui");
    std::fs::create_dir(&gui).unwrap();
    let meta = gui.join("init.meta.json");
    std::fs::write(&meta, r#"{"properties": {"Nope": 1}}"#).unwrap();
    let errors = wait_for_errors(&server, &place, |e| e.iter().any(|e| e.contains("Nope")));
    assert!(errors.iter().any(|e| e.starts_with("src/gui/init.meta.json")), "{errors:?}");
    // Past the folder's own change notices, which a watch on its parent also reports.
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write(&meta, "{}").unwrap();
    let errors = wait_for_errors(&server, &place, |e| !e.iter().any(|e| e.contains("Nope")));
    assert!(!errors.iter().any(|e| e.contains("Nope")), "{errors:?}");
}

#[test]
fn a_sync_that_cannot_start_says_why_in_its_log() {
    let dir = tempfile::tempdir().unwrap();
    let game = std::path::absolute(dir.path().join("MyGame")).unwrap();
    std::fs::create_dir_all(&game).unwrap();
    let folder = game.join("places/Lobby");
    let server = Server::new(dir.path().join("data"), Arc::new(TestHost::default()));
    let place = TargetId::place("Lobby");
    server.add_target(&place, &folder, Some("default.project.json".into()));

    let error = server.start(&place).unwrap_err();
    assert!(error.contains("the folder places/Lobby does not exist in"), "{error}");
    assert_eq!(server.logs(&place).last().map(|l| l.text.as_str()), Some(error.as_str()));

    // Once the folder holds a project, under any name, the next start finds it.
    std::fs::create_dir_all(&folder).unwrap();
    let project = r#"{"name": "Lobby", "tree": {"$className": "DataModel"}}"#;
    std::fs::write(folder.join("lobby.project.json"), project).unwrap();
    server.start(&place).unwrap();
    assert!(server.syncing(&place));
}

#[test]
fn an_upload_belongs_to_the_command_its_bridge_runs() {
    let (_dir, server, _host, _lane) = hangar_lane();
    // A late one (its command timed out), or anything a local program posts, is dropped.
    assert!(!server.link.upload(9, json!({ "rgba": "late" })));

    // Two agents render in one Studio at once; its bridge runs one command at a time, posting each
    // result before it answers, and the next command comes with that answer's poll.
    let render = |name: &'static str| {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.run_for_upload(1, "render", json!({ "name": name })))
    };
    let (first, second) = (render("a"), render("b"));
    let mut result = None;
    for _ in 0..2 {
        let command = server.link.poll(1, result.take(), Duration::from_secs(5)).unwrap();
        server.upload(1, json!({ "rgba": command.args["name"] }));
        result = Some((command.id, Ok(json!({}))));
    }
    server.link.poll(1, result, Duration::ZERO);
    assert_eq!(first.join().unwrap(), Ok(json!({ "rgba": "a" })));
    assert_eq!(second.join().unwrap(), Ok(json!({ "rgba": "b" })));
}

#[test]
fn idle_pruning_sleeps_until_a_real_change_even_for_unassigned_studios() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::new(dir.path().into(), Arc::new(TestHost::default()));
    let generation = || *server.changes.0.lock().unwrap();
    let start = generation();
    assert_eq!(server.prune(), None);
    assert_eq!(start, generation(), "a no-op prune must not wake itself");
    server.report_bridge(1, synced(None), None);
    assert_ne!(start, generation(), "the first Studio needs a deadline even without a target");
    let seen = generation();
    server.shutdown();
    assert_ne!(seen, generation());
    // The shutdown already happened between checking the deadline and going to sleep.
    server.wait_after(seen, Some(Duration::from_secs(1)));
    assert!(!server.prune_and_wait());
}

#[test]
fn pruning_waits_out_a_long_command_and_stops_with_the_server() {
    let (_dir, server, host, _lane) = hangar_lane();
    host.processes.lock().unwrap().insert(1, (100, 100));
    server.report_bridge(1, synced(None), None);
    // Its last poll was long ago, but it runs a command: it stays, and is looked at again later.
    server.lock().bridges.get_mut(&1).unwrap().seen -= BRIDGE_TTL * 2;
    let running = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.link.run(1, "tool", json!({}), Duration::from_secs(5)))
    };
    assert!(server.wait_until(Duration::from_secs(5), || server.busy(1)));
    assert_eq!(server.prune(), Some(BRIDGE_TTL));
    // Its Studio crashing fails the command at once, saying so.
    server.forget_process(100, Exit::Crashed);
    assert!(running.join().unwrap().unwrap_err().starts_with("Studio crashed"));
    assert_eq!(server.prune(), None, "then it goes");

    server.keep_pruning();
    server.shutdown();
    assert!(server.wait_until(Duration::from_secs(5), || Arc::strong_count(&server) == 1), "its thread ends");
}

#[test]
fn a_studio_frozen_applying_a_large_hydrate_or_patch_is_not_taken_for_gone() {
    let (_dir, server, _host, lane) = hangar_lane();
    let ago =
        |server: &Arc<Server>, bridge: u64, by: Duration| server.lock().bridges.get_mut(&bridge).unwrap().seen -= by;
    let hydrated = Some(Hydrated { matched: 2, missing: 0, extra: 0 });
    server.report_bridge(1, synced(None), None);
    server.report_bridge(2, synced(None), None);
    assert_eq!(next(&server, 2).unwrap().0, "hydrate");
    // Studio applies the hydrate without polling for longer than an idle bridge may stay silent.
    ago(&server, 2, BRIDGE_TTL * 2);
    server.prune();
    assert!(server.lock().bridges.contains_key(&2), "still applying");
    server.report_bridge(2, Poll { hydrated, ..synced(None) }, None);
    assert_eq!(next(&server, 2), None, "matched once, not again");
    // A large patch alike.
    edit(&server, &lane, "print(2)");
    assert_eq!(next(&server, 2).unwrap().0, "sync");
    ago(&server, 2, BRIDGE_TTL * 2);
    server.prune();
    server.report_bridge(2, synced(Some(1)), None);
    assert_eq!(next(&server, 2), None);
    assert_eq!(aimed(Some(2), || server.synced(&lane)), Ok(true));
    // One silent with nothing to apply has gone, and so has one silent far past any apply.
    ago(&server, 2, BRIDGE_TTL * 2);
    server.prune();
    assert!(!server.lock().bridges.contains_key(&2));
    assert_eq!(next(&server, 1).unwrap().0, "sync");
    ago(&server, 1, FROZEN_TTL);
    server.prune();
    assert!(!server.lock().bridges.contains_key(&1));
}

#[test]
fn a_quiet_studio_whose_process_runs_on_is_frozen_until_its_connection_closes() {
    let (_dir, server, host, lane) = hangar_lane();
    host.processes.lock().unwrap().extend([(1, (100, 100)), (2, (200, 200))]);
    let quiet = |bridge: u64, by: Duration| {
        server.lock().bridges.get_mut(&bridge).unwrap().seen -= by;
        server.prune();
        server.lock().bridges.contains_key(&bridge)
    };
    // It answered its last poll, then froze (starting a playtest, a heavy script): still the lane's.
    server.report_bridge(1, synced(None), None);
    assert!(quiet(1, BRIDGE_TTL * 2));
    assert_eq!(server.edit_bridge(&lane), Ok(1));
    assert!(!quiet(1, FROZEN_TTL), "silent for far too long");
    // Its place closed, and its held poll's connection with it, while its process runs on.
    server.report_bridge(2, synced(None), None);
    let caller = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.link.run(2, "tool", json!({}), Duration::from_secs(1)))
    };
    assert!(server.wait_until(Duration::from_secs(5), || server.link.busy(2)));
    assert_eq!(server.link.hold_while(2, None, Duration::from_secs(10), &|| true), Held::Superseded);
    assert!(caller.join().unwrap().is_err());
    assert!(!quiet(2, BRIDGE_TTL * 2));
}

#[test]
fn a_reloaded_plugins_old_bridge_goes_at_the_idle_limit_mid_hydrate() {
    let (_dir, server, host, _lane) = hangar_lane();
    host.processes.lock().unwrap().extend([(1, (100, 100)), (2, (100, 100)), (3, (300, 300)), (9, (900, 900))]);
    // The first Studio opened the place file Hangar built; the others match with a hydrate.
    server.report_bridge(9, synced(None), None);
    server.report_bridge(1, synced(None), None);
    server.report_bridge(3, synced(None), None);
    assert_eq!(next(&server, 1).unwrap().0, "hydrate");
    assert_eq!(next(&server, 3).unwrap().0, "hydrate");
    // Its Studio reloads the plugin mid-hydrate: the old bridge never polls again.
    server.report_bridge(2, synced(None), None);
    for bridge in [1, 3] {
        server.lock().bridges.get_mut(&bridge).unwrap().seen -= BRIDGE_TTL * 2;
    }
    server.prune();
    let bridges = server.lock().bridges.keys().copied().collect::<HashSet<_>>();
    assert_eq!(bridges, HashSet::from([2, 3, 9]), "another Studio's applying bridge stays");
}

#[test]
fn a_large_studio_edit_logs_one_short_line() {
    let files: Vec<String> = (1..=300).map(|n| format!("wrote src/Module{n}.luau")).collect();
    assert_eq!(
        edit_line(&files),
        "Studio edit: wrote src/Module1.luau, wrote src/Module2.luau, wrote src/Module3.luau, wrote src/Module4.luau, \
         wrote src/Module5.luau and 295 more"
    );
    assert_eq!(edit_line(&files[..5]).matches("wrote").count(), 5);
}

#[test]
fn kept_patches_stay_under_their_byte_budget() {
    let mut target = Target::new(PathBuf::from("MyGame"), None);
    let queued = |revision: u64, size: usize| Queued {
        revision,
        patch: json!({ "revision": revision }),
        origin: None,
        touched: HashSet::new(),
        size,
    };
    // A model a fifth of the budget, added again and again, and small edits between.
    for revision in 1..=20 {
        target.queue(queued(revision, if revision % 2 == 0 { PATCH_BYTES / 5 } else { 10 }));
    }
    assert!(target.patches.iter().map(|q| q.size).sum::<usize>() <= PATCH_BYTES);
    assert_eq!(target.patches.back().map(|q| q.revision), Some(20));
    assert_eq!(target.patches.front().map(|q| q.revision), Some(13));
    // One patch bigger than the whole budget is still kept, alone.
    target.queue(queued(21, PATCH_BYTES * 2));
    assert_eq!(target.patches.iter().map(|q| q.revision).collect::<Vec<_>>(), vec![21]);
    assert_eq!(target.patch_bytes, PATCH_BYTES * 2);

    // A protected Studio keeps writing from the revision it matched. Evicting its own
    // changes is safe, but it cannot write across an evicted edit by someone else.
    target.clear_patches();
    for revision in 1..=4 {
        target.queue(Queued { origin: Some(7), ..queued(revision, PATCH_BYTES) });
    }
    assert!(target.covers(7, 0));
    assert!(!target.covers(8, 0));
    target.queue(queued(5, PATCH_BYTES));
    for revision in 6..=8 {
        target.queue(Queued { origin: Some(7), ..queued(revision, PATCH_BYTES) });
    }
    assert!(!target.covers(7, 4));
    assert!(target.covers(7, 5));
}

#[test]
fn only_cameras_right_under_workspace_count() {
    let found = |paths: &[&str], total: u64| {
        let results: Vec<Value> = paths.iter().map(|path| json!({ "path": path, "class": "Camera" })).collect();
        cameras_of(Some(&json!({ "results": results, "total": total })))
    };
    assert_eq!(found(&["Workspace/Camera", "Workspace/Map/Camera"], 2), Some(1));
    assert_eq!(found(&["Workspace/Camera", "Workspace/Camera"], 2), Some(2), "a copy keeps the name");
    assert_eq!(found(&[r"Workspace/A\/B", "Workspace/Camera"], 2), Some(2), "a slash in a name");
    assert_eq!(found(&["Workspace/Camera"], 60), None, "not all were listed");
    assert_eq!(cameras_of(None), None);
}
