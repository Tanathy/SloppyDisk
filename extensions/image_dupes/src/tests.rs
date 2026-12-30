//! The window, used as by hand.

use crate::act::{tests::Quiet, Class};
use crate::groups::tests::found;
use crate::groups::Rule;
use crate::scan::lock;
use crate::settings::{Order, Settings};
use crate::view::{Tab, View};
use guirust::geom::{pos, Pos};
use guirust::keyboard::NamedKey;
use guirust::testing::Harness;
use sc_api::{tr, trf, Outcome, Pane};
use std::path::{Path, PathBuf};

pub struct A(pub View);
impl guirust::App for A {
    fn update(&mut self, fr: &mut guirust::Frame) {
        // As the app sets it.
        fr.style().spacing = guirust::geom::vec2(6.0, 6.0);
        fr.style().control_gap = Some(1.0);
        fr.style().tile_gap = 1.0;
        fr.central_panel(1.0, |ui| self.0.ui(ui));
    }
}

fn window(score: f32) -> Harness<A> {
    sc_net::testing::host();
    let mut f = found();
    f.pics.iter_mut().enumerate().for_each(|(i, p)| p.thumb = Some((60, 40, [60 + 20 * i as u8, 90, 140, 255].repeat(2400))));
    f.unreadable.push(("D:/p/broken.jpg".into(), 12));
    let mut v = View::with(Settings { folders: vec!["D:/p".into(), "D:/q".into()], score, ..Settings::default() });
    v.show(&mut f, vec!["D:/p".into(), "D:/q".into()], false);
    let mut h = Harness::new(A(v), (1100.0, 720.0));
    h.step();
    h.step();
    h
}

fn on<T: guirust::App>(h: &Harness<T>, text: &str) -> Pos {
    h.text_rects(text).first().unwrap_or_else(|| panic!("{text}: {:?}", h.texts())).center()
}

fn marked(h: &Harness<A>) -> Vec<usize> {
    let mut v: Vec<usize> = h.app.0.marked.iter().copied().collect();
    v.sort();
    v
}

fn chosen(h: &Harness<A>) -> usize {
    let (k, i) = h.app.0.chosen().unwrap();
    i.unwrap_or(k)
}

#[test]
fn a_click_chooses_a_picture_and_its_box_marks_it() {
    let mut h = window(0.0);
    // The group with 0 takes more space; its copies are marked, and the copy of the variant.
    assert_eq!((chosen(&h), marked(&h)), (1, vec![1, 2, 4, 7]));
    let row = on(&h, "hat.jpg");
    h.click(row);
    assert_eq!(chosen(&h), 3);
    h.step();
    h.click(pos(h.text_rects("hat.jpg")[0].left() - 100.0, row.y + 26.0));
    assert_eq!((chosen(&h), marked(&h)), (3, vec![1, 2, 3, 4, 7]), "the box marks");
    h.click(on(&h, tr("dup_unmark")));
    assert!(marked(&h).is_empty());
    h.double_click(on(&h, "a small.jpg"));
    assert!(matches!(h.app.0.take_outcome(), Some(Outcome::View(p)) if p == Path::new("D:/p/a small.jpg")));
}

#[test]
fn the_keyboard_walks_and_marks() {
    let mut h = window(0.0);
    let order: Vec<usize> = std::iter::once(0).chain(h.app.0.all[h.app.0.shown[0]].members.iter().map(|m| m.pic)).collect();
    for i in &order[2..] {
        h.named(NamedKey::ArrowDown);
        assert_eq!(chosen(&h), *i);
    }
    h.named(NamedKey::ArrowDown);
    assert_eq!(chosen(&h), 6, "on into the next group");
    h.named(NamedKey::Space);
    assert_eq!(marked(&h), [1, 2, 4, 7], "the one kept is never marked");
    h.named(NamedKey::ArrowUp);
    h.named(NamedKey::Space);
    assert_eq!((chosen(&h), marked(&h)), (5, vec![1, 2, 4, 5, 7]));
    h.named(NamedKey::ArrowRight);
    assert_eq!(chosen(&h), 7);
    h.named(NamedKey::ArrowLeft);
    assert_eq!(chosen(&h), 1);
}

#[test]
fn the_slider_regroups_at_once() {
    let mut h = window(0.0);
    assert_eq!(h.app.0.all.len(), 2);
    let label = h.text_rects(tr("dup_match_from"))[0];
    let y = label.center().y;
    // From the left end of its track to the right.
    h.drag(pos(label.right() + 20.0, y), pos(410.0, y));
    assert!(h.app.0.set.score > 0.9, "{}", h.app.0.set.score);
    assert_eq!(h.app.0.all.len(), 3, "the variants are a group of their own");
    assert!(h.app.0.search.is_some());
}

#[test]
fn another_one_is_kept_and_a_group_is_skipped() {
    let mut h = window(0.9);
    h.click(on(&h, "a small.jpg"));
    h.step();
    h.click(on(&h, tr("dup_keep")));
    assert_eq!(h.app.0.chosen(), Some((2, None)), "it stays chosen");
    assert_eq!(marked(&h), [0, 1, 4, 7]);
    h.step();
    let n = h.app.0.all.len();
    h.click(on(&h, tr("dup_skip")));
    assert_eq!((h.app.0.all.len(), h.app.0.skipped.len()), (n - 1, 1));
    h.app.0.tab = Tab::Folders;
    h.step();
    h.click(on(&h, tr("dup_forget_skipped")));
    assert_eq!((h.app.0.all.len(), h.app.0.skipped.len()), (n, 0));
}

#[test]
fn nothing_is_marked_where_everything_stays() {
    let mut h = window(0.9);
    h.app.0.tab = Tab::Folders;
    h.step();
    h.click(h.text_rects(tr("dup_primary"))[1].center());
    assert_eq!(h.app.0.set.primary, Some(1));
    // Of D:/q are 1 and 4: they are kept, and their twins marked.
    assert_eq!(marked(&h), [0, 2, 3, 7]);
    h.app.0.mark(1, true);
    assert!(!h.app.0.marked.contains(&1));
}

#[test]
fn rules_are_dragged_into_order() {
    let mut h = window(0.9);
    h.app.0.tab = Tab::Folders;
    h.step();
    h.step();
    let (from, to) = (on(&h, tr("dup_rule_oldest")), on(&h, tr("dup_rule_resolution")));
    h.drag(from, to);
    assert_eq!(h.app.0.set.rules, [Rule::Oldest, Rule::Resolution, Rule::Size]);
    assert!(h.app.0.all.iter().any(|g| g.kept == 2), "the oldest is kept now");
}

#[test]
fn the_overview_leads_to_the_groups_of_two_folders() {
    let mut h = window(0.9);
    h.click(on(&h, tr("dup_overview")));
    h.step();
    h.step();
    // Row 1, column 2: D:/p and D:/q, with two groups in common.
    let (row, col) = (h.text_rects("1   D:/p")[0], h.text_rects("2")[0]);
    h.click(pos(col.center().x, row.center().y));
    assert_eq!(h.app.0.tab, Tab::Results);
    assert_eq!((h.app.0.shown.len(), h.app.0.all.len()), (2, 3));
    h.step();
    h.click(on(&h, tr("dup_every_folder")));
    assert_eq!(h.app.0.shown.len(), 3);
}

#[test]
fn groups_are_sorted() {
    let mut h = window(0.9);
    let kept = |h: &Harness<A>| h.app.0.shown.iter().map(|&g| h.app.0.all[g].kept).collect::<Vec<_>>();
    assert_eq!(kept(&h), [0, 6, 3], "by space");
    for (o, want) in [(Order::Count, [0, 6, 3]), (Order::Folder, [0, 3, 6]), (Order::Date, [6, 0, 3])] {
        h.app.0.set.order = o;
        h.app.0.arrange();
        assert_eq!(kept(&h), want, "{o:?}");
    }
}

/// The marked pictures are summed up, moved, and what failed is tried again.
#[test]
fn the_marked_ones_go_after_the_summary() {
    let d = std::env::temp_dir().join(format!("sc_image_dupes_go_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("p")).unwrap();
    std::fs::create_dir_all(d.join("q")).unwrap();
    let mut h = window(0.9);
    let s = h.app.0.search.as_mut().unwrap();
    for (i, p) in s.found.pics.iter_mut().enumerate() {
        p.path = d.join(p.path.strip_prefix("D:/").unwrap());
        // 2 is not there: it cannot be moved.
        if i != 2 {
            std::fs::write(&p.path, "x").unwrap();
        }
    }
    h.app.0.set.to_folder = true;
    h.app.0.set.target = d.join("out").to_string_lossy().into_owned();
    h.step();
    h.click(on(&h, tr("dup_run")));
    let Some(Outcome::Window(mut w)) = h.app.0.take_outcome() else { panic!("asked first") };
    assert!(h.app.0.take_outcome().is_none() && !h.app.0.idle());
    // 7 is a turned copy of the same area but smaller; 4 has another name and fewer pixels.
    let mut sum = Harness::new(W(&mut w), (460.0, 320.0));
    sum.step();
    assert!(!sum.text_rects(tr("dup_sum_lower")).is_empty() && !sum.text_rects(tr("dup_sum_same")).is_empty(), "{:?}", sum.texts());
    sum.click(on(&sum, &trf("dup_run_n", &["4", &sc_api::fmt_size(h.app.0.marked.iter().map(|&i| h.app.0.search.as_ref().unwrap().found.pics[i].bytes).sum())])));
    drop(sum);
    assert!(w.closed());
    h.step();
    let Some(Outcome::Job { work, .. }) = h.app.0.take_outcome() else { panic!("then done") };
    work(&Quiet).unwrap();
    h.step();
    let o = h.app.0.outcomes.as_ref().unwrap();
    assert_eq!((o.n, o.failed.len()), (3, 1));
    assert!(d.join("out/a.jpg").exists() && !d.join("q/a.jpg").exists() && d.join("p/a.jpg").exists());
    assert_eq!(h.app.0.all.len(), 1, "only the one that failed is still a duplicate");
    std::fs::write(d.join("p/a small.jpg"), "x").unwrap();
    h.step();
    h.click(on(&h, tr("dup_retry")));
    let Some(Outcome::Job { work, .. }) = h.app.0.take_outcome() else { panic!("tried again") };
    work(&Quiet).unwrap();
    h.step();
    assert!(d.join("out/a small.jpg").exists() && h.app.0.all.is_empty());
    std::fs::remove_dir_all(&d).unwrap();
}

struct W<'a>(&'a mut Box<dyn Pane>);
impl guirust::App for W<'_> {
    fn update(&mut self, fr: &mut guirust::Frame) {
        fr.central_panel(1.0, |ui| self.0.ui(ui));
    }
}

/// A folder is searched from the button to the results; the settings and the skipped groups
/// are there the next time.
#[test]
fn a_search_from_the_window() {
    sc_net::testing::host();
    let d = std::env::temp_dir().join(format!("sc_image_dupes_window_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let img = crate::compare::tests::noisy(&crate::compare::tests::scene(300, 200), 10);
    crate::compare::tests::save(&img, d.join("one.png"));
    crate::compare::tests::save(&img, d.join("two.png"));
    std::fs::write(d.join("bad.png"), "x").unwrap();
    let mut v = View::with(Settings { folders: vec![d.to_string_lossy().into_owned()], ..Settings::default() });
    v.store = Some(crate::view::Store { settings: d.join("set.ini"), skipped: d.join("skipped.txt") });
    let mut h = Harness::new(A(v), (900.0, 700.0));
    h.step();
    h.click(on(&h, tr("dup_start")));
    assert!(h.app.0.busy());
    for _ in 0..500 {
        h.step();
        if !h.app.0.busy() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!((h.app.0.tab, h.app.0.all.len(), h.app.0.marked.len()), (Tab::Results, 1, 1));
    // The two at their full size, then with the line, dragged to the left.
    for _ in 0..200 {
        h.step();
        if h.app.0.pair.is_ready(2) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(h.app.0.pair.is_ready(2));
    h.click(on(&h, tr("dup_divider")));
    h.click(on(&h, tr("dup_loupe")));
    let (a, b) = (h.app.0.pair.line(), pos(560.0, 300.0));
    h.click(b);
    assert!(h.app.0.set.divider && h.app.0.set.loupe && h.app.0.pair.line() != a);
    h.step();
    assert_eq!(h.app.0.pair.lenses(), 2, "the loupe shows both");
    h.click(on(&h, &format!("{} 1", tr("dup_unreadable"))));
    h.step();
    h.click(on(&h, tr("dup_show")));
    assert!(matches!(h.app.0.take_outcome(), Some(Outcome::Navigate(p)) if p == d));
    h.app.0.tab = Tab::Results;
    h.step();
    h.click(on(&h, tr("dup_skip")));
    drop(h);
    assert!(Settings::read(&std::fs::read_to_string(d.join("set.ini")).unwrap()).divider);
    let skipped = std::fs::read_to_string(d.join("skipped.txt")).unwrap();
    assert!(skipped.contains("one.png") && skipped.contains("two.png"));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn an_exact_copy_under_another_name_is_said_to_be_one() {
    let mut h = window(0.9);
    let s = h.app.0.search.as_mut().unwrap();
    s.found.pics[1].path = PathBuf::from("D:/q/b.jpg");
    assert!(h.app.0.plan().contains(&(1, Class::Renamed)) && h.app.0.plan().contains(&(2, Class::Lower)));
}

#[test]
fn the_buttons_for_the_marked_are_there_at_every_width() {
    for (w, to_folder) in [(480.0, false), (480.0, true), (640.0, true), (1100.0, true)] {
        let mut h = window(0.0);
        h.app.0.set.to_folder = to_folder;
        let v = std::mem::replace(&mut h.app.0, View::with(Settings::default()));
        let mut h = Harness::new(A(v), (w, 640.0));
        h.step();
        h.step();
        let at: Vec<_> = ["dup_unmark", "dup_list", if to_folder { "dup_act_move" } else { "dup_act_trash" }, "dup_run"]
            .map(|k| *h.text_rects(tr(k)).last().unwrap_or_else(|| panic!("{w}: {k}")))
            .to_vec();
        assert!(at.iter().all(|r| r.left() >= 0.0 && r.right() <= w && r.bottom() <= 640.0), "{w}: {at:?}");
        for (i, a) in at.iter().enumerate() {
            assert!(at[i + 1..].iter().all(|b| a.right() <= b.left() || b.right() <= a.left() || a.bottom() <= b.top() || b.bottom() <= a.top()), "{w}: {at:?}");
        }
        h.click(at[1].center());
        assert!(matches!(h.app.0.take_outcome(), Some(Outcome::List(v)) if v.len() == 4), "{w}");
    }
}

#[test]
fn a_row_not_filled_in_yet_is_no_missing_folder() {
    let mut h = window(0.0);
    h.app.0.tab = Tab::Folders;
    let missing = sc_api::tr("dup_no_folder");
    for (folder, n) in [("", 0), ("no/such/folder", 1)] {
        h.app.0.set.folders = vec![std::env::temp_dir().to_string_lossy().into(), folder.into()];
        h.step();
        assert_eq!(h.text_rects(missing).len(), n, "{folder}");
    }
}

/// Pictures of the pages: SC_PICS=<folder> cargo test -p ext_image_dupes pictures -- --ignored
/// With SC_SET=<folder> of the results of a search there.
#[test]
#[ignore]
fn pictures() {
    let Some(dir) = std::env::var_os("SC_PICS").map(PathBuf::from) else { return };
    for (w, hh) in [(1100.0, 720.0), (640.0, 640.0)] {
        let mut h = window(0.0);
        if let Some(set) = std::env::var_os("SC_SET") {
            let st = std::sync::Arc::new(crate::scan::State::default());
            crate::scan::run(crate::scan::Opts { roots: vec![(&set).into()], recursive: true, min_side: 64, turned: true, crops: true, across: false }, st.clone());
            let mut f = lock(&st.found).take().unwrap();
            f.unreadable.push((PathBuf::from(&set).join("broken.jpg"), 12));
            h.app.0.show(&mut f, vec![(&set).into()], false);
        }
        let v = std::mem::replace(&mut h.app.0, View::with(Settings::default()));
        let mut h = Harness::new(A(v), (w, hh));
        let shoot = |h: &mut Harness<A>, name: &str| {
            for _ in 0..12 {
                h.step();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            h.save_png(&dir.join(format!("{name}_{w}.png")));
        };
        shoot(&mut h, "results");
        h.app.0.set.divider = true;
        h.app.0.set.loupe = true;
        h.move_to(pos(w * 0.75, hh * 0.35));
        shoot(&mut h, "divider");
        (h.app.0.set.divider, h.app.0.set.loupe) = (false, false);
        let mut shot: Vec<String> = Vec::new();
        for (g, m, name) in (0..h.app.0.shown.len()).flat_map(|g| (1..=h.app.0.all[h.app.0.shown[g]].members.len()).map(move |m| (g, m))).filter_map(|(g, m)| {
            let k = h.app.0.all[h.app.0.shown[g]].members[m - 1].rel.kind;
            matches!(k, crate::groups::Kind::Differs | crate::groups::Kind::Part).then(|| (g, m, format!("{k:?}")))
        }).collect::<Vec<_>>() {
            if shot.iter().filter(|s| **s == name).count() == 2 {
                continue;
            }
            shot.push(name.clone());
            h.app.0.at = (g, m);
            shoot(&mut h, &format!("{name}_{}", shot.len()));
        }
        for (t, name) in [(Tab::Folders, "folders"), (Tab::Overview, "overview"), (Tab::Unreadable, "unreadable")] {
            h.app.0.tab = t;
            shoot(&mut h, name);
        }
        h.app.0.tab = Tab::Results;
        h.app.0.outcomes = Some(crate::view::Outcomes { n: 12, bytes: 34_000_000, to_folder: true, failed: vec![("D:/p/a.jpg".into(), "Access is denied.".into())], open: true });
        shoot(&mut h, "done");
        let st = std::sync::Arc::new(crate::scan::State::default());
        *lock(&st.phase) = crate::scan::Phase::Reading;
        for (n, v) in [(&st.listed, 23_423), (&st.total, 23_423), (&st.done, 9_120), (&st.read, 9_118), (&st.possible, 312), (&st.unreadable, 2)] {
            n.store(v, std::sync::atomic::Ordering::Relaxed);
        }
        h.app.0.st = Some(st);
        shoot(&mut h, "progress");
        h.app.0.st = None;
        h.app.0.ask();
        if let Some(Outcome::Window(mut s)) = h.app.0.take_outcome() {
            let mut hs = Harness::new(W(&mut s), (460.0, 320.0));
            hs.step();
            hs.step();
            hs.save_png(&dir.join("summary.png"));
        }
    }
}
