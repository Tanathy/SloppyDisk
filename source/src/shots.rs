//! A scripted walk through the app, one picture per step:
//! `SC_WALK=<folder> cargo test shots::walk -- --ignored`; `SC_SIZE=<w>x<h>` sets the window size.

use crate::*;
use guirust::input::Mods;

type Harness = guirust::testing::Harness<App>;

fn size() -> (f32, f32) {
    std::env::var("SC_SIZE").ok().and_then(|s| {
        let (w, h) = s.split_once('x')?;
        Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
    }).unwrap_or((1280.0, 820.0))
}

/// The main window, plus each open dialog's own window as "<name>_<id>.png".
fn save_shot(h: &mut Harness, path: &Path) {
    h.save_png(path);
    let stem = path.with_extension("");
    INLINE.store(false, std::sync::atomic::Ordering::Relaxed);
    for id in h.app.window_ids() {
        h.save_window_png(id, &PathBuf::from(format!("{}_{id}.png", stem.display())));
    }
    INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[test]
#[ignore]
fn walk() {
    let Some(dir) = std::env::var_os("SC_WALK").map(PathBuf::from) else { return };
    let dir = dir.as_path();
    INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut h = Harness::new(App::new(), size());
    h.step();
    save_shot(&mut h, &dir.join("s0_start.png"));
    // Enter goes through the key table (Open), cursor on [..].
    let start = h.app.panels[0].path.clone();
    if let Some(up) = start.parent().map(|p| p.to_path_buf()) {
        h.app.active = 0;
        h.app.panels[0].move_cursor(isize::MIN / 2, false);
        h.named(NamedKey::Enter);
        assert_eq!(h.app.panels[0].path, up, "Enter opens [..]");
        let _ = h.app.panels[0].load(&start, None);
        h.step();
    }
    for _ in 0..3 {
        h.named(NamedKey::ArrowDown);
    }
    h.named(NamedKey::Insert);
    h.named(NamedKey::Insert);
    save_shot(&mut h, &dir.join("s1_cursor_marks.png"));
    h.named(NamedKey::F7);
    h.type_text("new_dir");
    save_shot(&mut h, &dir.join("s2_mkdir.png"));
    h.named(NamedKey::Escape);
    h.app.close_windows();
    h.key(Key::Character("q".into()), Mods { ctrl: true, ..Default::default() });
    save_shot(&mut h, &dir.join("s3_quickview.png"));
    h.named(NamedKey::Escape);
    h.app.close_windows();
    h.named(NamedKey::F9);
    h.step();
    h.save_viewport_png("prefs", (760.0, 600.0), &dir.join("s4_prefs.png"));
    let lang = i18n::display_name(&h.app.settings.lang);
    let at = h.viewport_text_rects("prefs", (760.0, 600.0), &lang)[0].center();
    h.viewport_click("prefs", (760.0, 600.0), at);
    let shown = h.viewport_text_rects("prefs", (760.0, 600.0), &lang);
    assert!(shown.len() > 1 && shown.iter().all(|r| r.bottom() <= 600.0), "the list of languages is open and inside: {shown:?}");
    h.viewport_click("prefs", (760.0, 600.0), at);
    // The drives of the IO page arrive from a thread.
    speedtest::rows();
    std::thread::sleep(std::time::Duration::from_secs(1));
    for tab in 1..7 {
        h.app.prefs_tab = tab;
        h.save_viewport_png("prefs", (760.0, 600.0), &dir.join(format!("s4_prefs_{tab}.png")));
    }
    h.app.prefs_tab = 7;
    h.save_viewport_png("prefs", (760.0, 600.0), &dir.join("s12_rules.png"));
    h.app.prefs_tab = ABOUT_TAB;
    h.save_viewport_png("prefs", (760.0, 600.0), &dir.join("s12a_about.png"));
    // Extension pages follow the app's own (the archive extension has one).
    h.app.prefs_tab = 9;
    h.save_viewport_png("prefs", (760.0, 600.0), &dir.join("s12b_ext_page.png"));
    // Without the archive extension an archive is a plain file and packing is not offered.
    let keep = h.app.settings.ext_disabled.clone();
    plugin::set_disabled(&["archive".to_string()]);
    assert!(!archive::is_archive(Path::new("x.zip")), "zip without extension");
    assert!(App::command("pack").is_none(), "pack without extension");
    plugin::set_disabled(&keep);
    assert!(archive::is_archive(Path::new("x.tar.gz")), "tar.gz with extension");
    h.app.prefs_tab = 0;
    // Esc goes to the prefs window's own viewport; close it directly.
    h.app.prefs_open = false;
    h.step();
    h.click(pos(22.0, 41.0)); // "Files" menu
    save_shot(&mut h, &dir.join("s5_menu.png"));
    let at = h.text_rects(i18n::tr("pack"))[0].center();
    h.right_click(at);
    h.step();
    save_shot(&mut h, &dir.join("s5a_pin.png"));
    h.named(NamedKey::Escape);
    // The shell's context menu, read out and drawn by the app; Esc closes it.
    h.move_to(pos(300.0, 300.0));
    h.app.shell_menu = Some(vec![std::env::current_exe().unwrap()]);
    h.step();
    h.step();
    assert!(h.app.ctx.as_ref().and_then(|m| m.shell.as_ref()).is_some_and(|s| s.items.is_empty() != cfg!(windows)), "shell menu entries");
    save_shot(&mut h, &dir.join("s5b_context_menu.png"));
    h.named(NamedKey::Escape);
    assert!(h.app.ctx.is_none(), "Esc closes the context menu");
    // Texts: the app's from data/langs/<code>/core.lang, an extension's from its own folder.
    i18n::load("hu");
    assert_eq!(i18n::tr("name"), "Név", "core text");
    assert_eq!(i18n::tr("rec_name"), "Helyreállítás", "extension text");
    i18n::load(&h.app.settings.lang);
    // An extension view in a window of its own.
    h.app.apply_outcome(plugin::Outcome::Window(Box::new(plugins::ini::TextPane::new("ext.txt".into(), Arc::new(Mutex::new(Some("window".into())))))));
    h.step();
    assert_eq!(h.app.ext_windows.len(), 1, "extension window opened");
    h.save_viewport_png("ext:1", (760.0, 600.0), &dir.join("s5c_ext_window.png"));
    h.app.ext_windows.clear();
    h.app.close_windows();
    // Terminal column, then a widened first column (dragged splitter).
    h.app.run_cmd(Cmd::Terminal);
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        h.step();
    }
    save_shot(&mut h, &dir.join("s6_terminal.png"));
    let x = 1280.0 / 3.0;
    h.drag(pos(x, 400.0), pos(x + 180.0, 400.0));
    h.step();
    save_shot(&mut h, &dir.join("s7_split.png"));
    // Many tabs in the third column: they shrink and wrap inside it.
    let exe = std::env::current_exe().unwrap_or_default();
    // The hex editor is a native extension now (extensions/hex): opened through it.
    if let Some(hex) = plugin::all().iter().find(|p| p.id() == "hex") {
        let rp = h.repaint_handle();
        for _ in 0..5 {
            let ctx = plugin::Ctx { file: Some(&exe), dir: &exe, other: &exe, selected: &[], repaint: &rp };
            if let plugin::Outcome::Pane(v) = hex.run("open", &ctx) {
                h.app.side.push(plugin::Tab::Pane(v));
            }
        }
    }
    h.app.side_tab = h.app.side.len().saturating_sub(1);
    h.step();
    save_shot(&mut h, &dir.join("s7b_tabs.png"));
    h.app.side.truncate(1);
    // The network test benches (extensions/websocket, extensions/sockets).
    for (id, cmd, shot) in [("websocket", "open", "s7c_websocket.png"), ("sockets", "open", "s7d_sockets.png"), ("apitest", "open", "s7e_apitest.png"), ("remote", "new", "s7f_remote.png")] {
        let Some(ws) = plugin::all().into_iter().find(|p| p.id() == id) else { continue };
        let rp = h.repaint_handle();
        let ctx = plugin::Ctx { file: None, dir: &exe, other: &exe, selected: &[], repaint: &rp };
        if let plugin::Outcome::Pane(v) = ws.run(cmd, &ctx) {
            h.app.side.push(plugin::Tab::Pane(v));
            h.app.side_tab = h.app.side.len() - 1;
            h.step();
            save_shot(&mut h, &dir.join(shot));
        }
        h.app.side.truncate(1);
    }
    h.app.side_tab = 0;
    h.app.run_cmd(Cmd::Terminal);
    h.step();
    // Do not leave the dragged widths in the ini.
    h.app.settings.split3 = [1.0 / 3.0, 2.0 / 3.0];
    h.app.settings.save();
    // Shift selection: Home, then Shift+Down x4 marks four rows (not [..]).
    h.named(NamedKey::Home);
    let sh = Mods { shift: true, ..Default::default() };
    for _ in 0..4 {
        h.key(Key::Named(NamedKey::ArrowDown), sh);
    }
    h.step();
    save_shot(&mut h, &dir.join("s9_shift.png"));
    // Copy engine: files that already exist wait for a decision while the rest is copied, then the summary.
    let base = std::env::temp_dir().join("sc_shots_copy");
    let _ = std::fs::remove_dir_all(&base);
    let (src, dst) = (base.join("src"), base.join("dst"));
    let _ = std::fs::create_dir_all(&src);
    let _ = std::fs::create_dir_all(&dst);
    for i in 0..6 {
        let _ = std::fs::write(src.join(format!("file{i}.txt")), vec![b'x'; 1000 * (i + 1)]);
    }
    let _ = std::fs::write(dst.join("file2.txt"), b"older and smaller");
    let _ = std::fs::write(dst.join("file4.txt"), b"other");
    let _ = h.app.panels[0].load(&src, None);
    let _ = h.app.panels[1].load(&dst, None);
    // A drive chip goes to the other panel's folder when it is on that drive.
    if let Some(root) = src.ancestors().last().map(Path::to_path_buf) {
        let keep = h.app.settings.drive_paths.clone();
        h.app.drive_click(1, root);
        h.app.settings.drive_paths = keep;
        assert_eq!(h.app.panels[1].path, h.app.panels[0].path, "drive click");
        let _ = h.app.panels[1].load(&dst, None);
    }
    h.app.active = 0;
    h.app.panels[0].mark_where(true, true);
    h.app.run_cmd(Cmd::Copy);
    h.step();
    h.named(NamedKey::Enter);
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.step();
    }
    save_shot(&mut h, &dir.join("s10_conflict.png"));
    // The jobs window while the copy waits for the decision, a second copy in the queue table.
    let _ = std::fs::create_dir_all(base.join("dst2"));
    h.app.jobs.add_transfer(ops::JobKind::Copy, job_label(&[src.join("file0.txt")]), vec![src.join("file0.txt")], base.join("dst2"), h.app.rules.current().clone());
    h.step();
    std::thread::sleep(std::time::Duration::from_millis(100));
    h.step();
    h.save_viewport_png(jobs::VIEWPORT, (980.0, 640.0), &dir.join("s10b_jobs.png"));
    // Quit while a job runs: the warning, then Esc keeps the app running.
    h.app.request_quit();
    h.step();
    save_shot(&mut h, &dir.join("s10c_quit.png"));
    assert!(matches!(h.app.modal, Modal::Quit { n } if n > 0) && !h.app.quit, "quit warning not shown");
    h.named(NamedKey::Escape);
    h.app.close_windows();
    h.step();
    assert!(!h.app.quit && matches!(h.app.modal, Modal::None), "Esc must cancel the quit");
    h.app.jobs.answer_first(copy::Act::Skip, true);
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.step();
    }
    save_shot(&mut h, &dir.join("s11_summary.png"));
    h.app.summary = None;
    // An extension window still working (a scan) also stops the quit.
    struct Busy;
    impl plugin::Pane for Busy {
        fn title(&self) -> String {
            "Scan E:".into()
        }
        fn ui(&mut self, _: &mut Ui) {}
        fn busy(&self) -> bool {
            true
        }
    }
    h.app.apply_outcome(plugin::Outcome::Window(Box::new(Busy)));
    h.app.request_quit();
    h.step();
    assert!(matches!(h.app.modal, Modal::Quit { n: 1 }) && !h.app.quit, "busy extension window must stop the quit");
    h.save_viewport_png("win:modal", (460.0, 300.0), &dir.join("s11b_quit_busy.png"));
    h.app.close_windows();
    h.app.ext_windows.clear();
    let _ = std::fs::remove_dir_all(&base);
    // Extensions: HEX editor on a small binary file, then the network folder.
    let hex_dir = std::env::temp_dir().join("sc_shots_hex");
    let _ = std::fs::create_dir_all(&hex_dir);
    let bytes: Vec<u8> = b"MZ\x90\x00Sloppy Disk HEX demo\x00\x01\x02\xfe\xff".iter().copied().chain(0u8..=255).collect();
    let _ = std::fs::write(hex_dir.join("demo.bin"), &bytes);
    let act = h.app.active;
    let _ = h.app.panels[act].load(&hex_dir, Some("demo.bin"));
    let by_id = |id: &str| plugin::all().iter().position(|p| p.id() == id);
    if let Some(i) = by_id("hex") {
        h.app.run_cmd(Cmd::Plugin(i, 0));
    }
    h.step();
    h.step();
    save_shot(&mut h, &dir.join("s13_hex.png"));
    h.app.side.clear();
    if let Some(i) = by_id("network") {
        h.app.run_cmd(Cmd::Plugin(i, 0));
    }
    h.step();
    save_shot(&mut h, &dir.join("s14_net.png"));
    // The servers list: its "New connection..." row opens the connection form.
    let back = h.app.panels[h.app.active].path.clone();
    if h.app.act().load(Path::new("remote:"), None).is_ok() {
        h.step();
        save_shot(&mut h, &dir.join("s14b_servers.png"));
        let last = h.app.act().entries.len().saturating_sub(1);
        h.app.act().cursor = last;
        h.app.open_current();
        h.step();
        h.step();
        save_shot(&mut h, &dir.join("s14c_new_server.png"));
        h.app.side.clear();
        let _ = h.app.act().load(&back, None);
        h.step();
    }
    let _ = std::fs::remove_dir_all(&hex_dir);
    // Keys and tools on a folder of sample files.
    let keys_dir = std::env::temp_dir().join("sc_shots_keys");
    let _ = std::fs::remove_dir_all(&keys_dir);
    let _ = std::fs::create_dir_all(keys_dir.join("sub").join("deeper"));
    for i in 0..60 {
        let ext = ["txt", "jpg", "rs", "exe"][i % 4];
        let _ = std::fs::write(keys_dir.join(format!("file_{i:02}.{ext}")), vec![b'x'; i * 100]);
    }
    let act = h.app.active;
    let _ = h.app.panels[act].load(&keys_dir, None);
    h.app.run_cmd(Cmd::Brief);
    h.step();
    save_shot(&mut h, &dir.join("s15_brief.png"));
    h.app.run_cmd(Cmd::Full);
    h.app.run_cmd(Cmd::QuickFilter(false));
    h.type_text("_1");
    h.step();
    save_shot(&mut h, &dir.join("s16_quickfilter.png"));
    h.named(NamedKey::Escape);
    h.app.close_windows();
    h.type_text("dir /w");
    h.step();
    save_shot(&mut h, &dir.join("s17_cmdline.png"));
    h.named(NamedKey::Escape);
    h.app.close_windows();
    let shots: [(Cmd, &str); 6] = [(Cmd::Copy, "s24_copy"), (Cmd::Find, "s18_find"), (Cmd::Tree, "s19_tree"), (Cmd::DriveMenu(0), "s21_drives"), (Cmd::ContextMenu, "s22_context"), (Cmd::Hotlist, "s23_hotlist")];
    for (c, name) in shots {
        h.app.panels[act].cursor = 2;
        h.app.run_cmd(c);
        h.step();
        h.step();
        save_shot(&mut h, &dir.join(format!("{name}.png")));
        h.named(NamedKey::Escape);
    h.app.close_windows();
        h.step();
    }
    h.app.run_cmd(Cmd::Find);
    if let Some(f) = h.app.find.as_mut() {
        f.tab = 1;
    }
    h.step();
    h.step();
    save_shot(&mut h, &dir.join("s18b_find_advanced.png"));
    h.app.find = None;
    h.app.close_windows();
    h.app.panels[act].mark_all(true);
    h.app.run_cmd(Cmd::MultiRename);
    h.step();
    h.step();
    save_shot(&mut h, &dir.join("s20_multirename.png"));
    h.named(NamedKey::Escape);
    h.app.close_windows();
    h.step();
    h.app.panels[act].mark_all(false);
    let _ = std::fs::remove_dir_all(&keys_dir);
    pack_shots(&mut h, dir);
    // Button bar: right click opens its menu at the pointer.
    if let Some(&(_, r)) = h.app.tbar_hits.first() {
        h.right_click(r.center());
        h.step();
        save_shot(&mut h, &dir.join("s29_bar_menu.png"));
        h.named(NamedKey::Escape);
        h.step();
    }
    // Button bar: tooltip (shortcut) on hover, then a button dragged one place left and back.
    let at = |h: &Harness, i: usize| h.app.tbar_hits.iter().find(|(j, _)| *j == i).map(|(_, r)| r.center());
    if let (Some(copy), Some(edit)) = (h.app.tbar.iter().position(|b| b.command_id() == Some("copy")), h.app.tbar.iter().position(|b| b.command_id() == Some("edit"))) {
        if let (Some(cp), Some(ep)) = (at(&h, copy), at(&h, edit)) {
            h.move_to(cp);
            std::thread::sleep(std::time::Duration::from_millis(600));
            h.move_to(pos(cp.x + 1.0, cp.y));
            save_shot(&mut h, &dir.join("s30_bar_tooltip.png"));
            h.drag(cp, ep);
            h.step();
            save_shot(&mut h, &dir.join("s31_bar_moved.png"));
            if let (Some(c2), Some(e2)) = (at(&h, edit), at(&h, copy)) {
                h.drag(e2, c2);
                h.step();
            }
        }
    }
}

/// Alt+F5 driven by keys: the file name typed over, volumes picked, then the archive
/// checked on disk; Alt+Shift+F5 tests and only then deletes the originals.
fn pack_shots(h: &mut Harness, dir: &Path) {
    let base = std::env::temp_dir().join(format!("sc_shots_pack_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dst) = (base.join("src"), base.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    // Incompressible, so 3 MB of data needs several 1 MB volumes.
    let mut x: u32 = 2463534242;
    let noise: Vec<u8> = (0..3_000_000).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect();
    std::fs::write(src.join("data.bin"), &noise).unwrap();
    std::fs::write(src.join("notes.txt"), b"pack me").unwrap();
    h.app.active = 0;
    h.app.panels[0].load(&src, None).unwrap();
    h.app.panels[1].load(&dst, None).unwrap();
    h.app.panels[0].mark_all(true);
    let alt = Mods { alt: true, ..Default::default() };
    h.key(Key::Named(NamedKey::F5), alt);
    h.step();
    let Modal::Pack { dir: d, name, .. } = &h.app.modal else { panic!("Alt+F5 opens the pack dialog") };
    assert_eq!(PathBuf::from(d), dst, "the folder is the other panel's");
    assert_eq!(name, &format!("src.{}", archive::pack_formats()[0].ext), "the file name is separate from the folder");
    // The name field has the focus: Ctrl+A and typing renames the archive.
    h.key(Key::Character("a".into()), Mods { ctrl: true, ..Default::default() });
    h.type_text("backup.zip");
    h.step();
    let Modal::Pack { name, format, vol, .. } = &mut h.app.modal else { unreachable!() };
    assert_eq!(name, "backup.zip", "typed into the file name field");
    *format = "zip".into();
    vol.mode = 1;
    vol.size = "1".into();
    h.step();
    save_shot(h, &dir.join("s25_pack.png"));
    h.named(NamedKey::Enter);
    let wait = |h: &mut Harness| {
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            h.step();
            if h.app.jobs.labels().is_empty() {
                break;
            }
        }
    };
    wait(h);
    let vols: Vec<PathBuf> = (1..=3).map(|i| dst.join(format!("backup.zip.{i:03}"))).collect();
    let lens: Vec<u64> = vols.iter().map(|v| std::fs::metadata(v).map_or(0, |m| m.len())).collect();
    assert!(lens[0] == 1 << 20 && lens[1] == 1 << 20 && (1..=1 << 20).contains(&lens[2]) && !dst.join("backup.zip.004").exists(), "1 MB volumes: {lens:?}");
    assert!(archive::is_archive(&vols[0]) && !archive::is_archive(&vols[1]), "a split archive opens by its first volume");
    assert!(archive::list(&vols[0], None).unwrap().iter().any(|e| e.name == "data.bin" && e.size == 3_000_000));
    assert!(src.join("data.bin").exists(), "packing keeps the originals");
    // Separate archives of 2 MB, moved: the 3 MB file cannot fit, so nothing is deleted.
    h.app.panels[0].mark_all(true);
    h.key(Key::Named(NamedKey::F5), Mods { alt: true, shift: true, ..Default::default() });
    h.step();
    let Modal::Pack { format, vol, move_files, .. } = &mut h.app.modal else { panic!("Alt+Shift+F5 opens the pack dialog") };
    assert!(*move_files, "Alt+Shift+F5 moves");
    *format = "zip".into();
    vol.mode = 2;
    vol.size = "2".into();
    h.step();
    h.step();
    save_shot(h, &dir.join("s25b_pack_separate.png"));
    h.named(NamedKey::Enter);
    wait(h);
    assert!(src.join("data.bin").exists() && !dst.join("src_001.zip").exists(), "a file over the limit stops the job");
    // Smaller than the limit: packed, tested, then the originals go.
    std::fs::remove_file(src.join("data.bin")).unwrap();
    h.app.panels[0].load(&src, None).unwrap();
    h.app.panels[0].mark_all(true);
    h.key(Key::Named(NamedKey::F5), Mods { alt: true, shift: true, ..Default::default() });
    h.step();
    let Modal::Pack { format, name, .. } = &mut h.app.modal else { unreachable!() };
    *format = "zip".into();
    *name = "moved.zip".into();
    h.named(NamedKey::Enter);
    wait(h);
    assert!(dst.join("moved.zip").is_file() && !src.join("notes.txt").exists(), "moved into a tested archive");
    h.app.summary = None;
    h.app.message = None;
    let _ = std::fs::remove_dir_all(&base);
}
