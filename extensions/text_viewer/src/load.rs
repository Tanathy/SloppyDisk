//! Reads a file for the view on one thread for all views: while the cursor runs over many
//! files only the newest is read, and what is under way for an older one stops.

use crate::document::{self, Fault};
use crate::encoding::{self, Encoding};
use crate::lists::{self, Kind};
use crate::page::{self, Page, Picture};
use crate::syntax::{self, Language};
use crate::markdown;
use guirust::html::Document;
use guirust::image::Image;
use guirust::RepaintHandle;
use std::cell::Cell;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

/// Longer texts are cut.
pub const MAX_TEXT: u64 = 64 << 20;
/// Longer ones have no colours, and markdown no page.
pub const MAX_COLORED: usize = 8 << 20;
const MAX_DOCUMENT: u64 = 512 << 20;

pub struct Text {
    pub text: String,
    /// None: taken out of a document, there is nothing to choose.
    pub encoding: Option<Encoding>,
    pub language: Option<&'static Language>,
    /// Of `language`, for every line.
    pub states: Vec<u32>,
    pub cut: bool,
}

pub enum News {
    /// What the file holds: text, a page, or both (markdown).
    Loaded(Option<Text>, Option<Box<Document>>),
    /// Of the page, in the order of its `<img>` tags: the picture and its size there.
    Picture(usize, Image, (f32, f32)),
    /// A file of ours that cannot be shown: a language key.
    Fault(Fault),
    /// Nothing for this view.
    Other,
}

struct Job {
    id: u64,
    file: PathBuf,
    encoding: Option<Encoding>,
    back: Sender<(u64, News)>,
    repaint: RepaintHandle,
}

static LATEST: AtomicU64 = AtomicU64::new(0);

thread_local!(static NOW: Cell<u64> = const { Cell::new(0) });

/// The work of this thread is no longer wanted.
pub fn stale() -> bool {
    NOW.get() != 0 && NOW.get() != LATEST.load(Ordering::Relaxed)
}

fn worker() -> &'static Mutex<Sender<Job>> {
    static W: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        // Nested tags and lists are walked by recursion.
        let _ = std::thread::Builder::new().stack_size(16 << 20).spawn(move || {
            while let Ok(mut job) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                NOW.set(job.id);
                // A bug met on a crafted file must not take the app down.
                if std::panic::catch_unwind(|| work(&job)).is_err() {
                    job.tell(News::Fault(document::BAD));
                }
            }
        });
        Mutex::new(tx)
    })
}

impl Job {
    fn tell(&self, n: News) {
        let _ = self.back.send((self.id, n));
        self.repaint.request();
    }
}

fn shown(html: &str) -> Document {
    let mut d = Document::new(&format!("<body>{html}</body>"));
    // Its pictures are handed to it.
    d.set_load_files(false);
    d.set_selectable(true);
    d
}

fn work(job: &Job) {
    let (news, pictures) = match read(&job.file, job.encoding) {
        None => (News::Other, Vec::new()),
        Some(Err(e)) => (News::Fault(e), Vec::new()),
        Some(Ok((text, page))) => {
            let (doc, pictures) = page.map(|p| (Box::new(shown(&p.html)), p.pictures)).unzip();
            (News::Loaded(text, doc), pictures.unwrap_or_default())
        }
    };
    if stale() {
        return;
    }
    job.tell(news);
    for (i, p) in pictures.iter().enumerate() {
        if stale() {
            return;
        }
        if let Some((img, size)) = page::decode(p) {
            job.tell(News::Picture(i, img, size));
        }
    }
}

/// Stops what runs.
pub fn cancel() {
    LATEST.fetch_add(1, Ordering::Relaxed);
}

/// The news of one file.
pub struct Inbox {
    id: u64,
    tx: Sender<(u64, News)>,
    rx: Receiver<(u64, News)>,
}

impl Default for Inbox {
    fn default() -> Self {
        let (tx, rx) = channel();
        Inbox { id: 0, tx, rx }
    }
}

impl Inbox {
    /// `encoding`: picked by the user.
    pub fn ask(&mut self, file: &Path, encoding: Option<Encoding>, repaint: &RepaintHandle) {
        self.id = LATEST.fetch_add(1, Ordering::Relaxed) + 1;
        let job = Job { id: self.id, file: file.to_path_buf(), encoding, back: self.tx.clone(), repaint: repaint.clone() };
        let _ = worker().lock().unwrap_or_else(|e| e.into_inner()).send(job);
    }

    pub fn next(&self) -> Option<News> {
        self.rx.try_iter().find(|n| n.0 == self.id).map(|n| n.1)
    }
}

type Content = (Option<Text>, Option<Page>);

/// None: nothing for this view.
fn read(file: &Path, chosen: Option<Encoding>) -> Option<Result<Content, Fault>> {
    // Not a pipe or a device: reading those may never end.
    let size = std::fs::metadata(file).ok().filter(|m| m.is_file())?.len();
    let name = file.file_name()?.to_string_lossy();
    let kind = lists::kind(&name);
    let mut from = File::open(file).ok()?;
    let mut b = Vec::new();
    from.by_ref().take(MAX_TEXT).read_to_end(&mut b).ok()?;
    if matches!(kind, None | Some(Kind::Document)) && document::looks(&b) {
        if size > MAX_DOCUMENT {
            return Some(Err(document::BAD));
        }
        from.take(MAX_DOCUMENT).read_to_end(&mut b).ok()?;
        if let Some(d) = document::read(&b) {
            return Some(d.map(|d| match d {
                document::Document::Page(p) => (None, Some(p)),
                document::Document::Text(text) => (Some(Text { text, encoding: None, language: None, states: Vec::new(), cut: false }), None),
            }));
        }
    }
    let encoding = match chosen {
        Some(e) => e,
        None if kind.is_some() => encoding::detect_listed(&b)?,
        None => encoding::detect(&b)?,
    };
    let text = encoding.decode(&b);
    let small = text.len() <= MAX_COLORED;
    let page = (kind == Some(Kind::Markdown) && small).then(|| {
        let base = file.parent().unwrap_or(Path::new(""));
        page::clean(&markdown::to_html(&text, &syntax::html), &mut |src| page::local(src, base).map(Picture::File))
    });
    let language = if kind == Some(Kind::Markdown) { syntax::named("markdown") } else { syntax::of_file(&name, &text) }.filter(|_| small);
    let states = language.map_or_else(Vec::new, |l| syntax::states(l, &text));
    Some(Ok((Some(Text { text, encoding: Some(encoding), language, states, cut: size > b.len() as u64 }), page)))
}

/// Its content is what the lists say of its name.
pub fn is_text(file: &Path) -> bool {
    let mut b = Vec::new();
    let read = File::open(file).and_then(|f| f.take(4096).read_to_end(&mut b));
    read.is_ok() && (document::looks(&b) || encoding::detect_listed(&b).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait(inbox: &Inbox) -> News {
        let t = Instant::now();
        loop {
            if let Some(n) = inbox.next() {
                return n;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "no news");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn files_by_name_and_content() {
        let _one = crate::view::one();
        sc_net::testing::host();
        let dir = std::env::temp_dir().join(format!("sc_text_load_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png: &[u8] = include_bytes!("../../../source/src/icon.png");
        std::fs::write(dir.join("p.png"), png).unwrap();
        let data: String = png.iter().map(|b| format!("%{b:02x}")).collect();
        let md = format!("# Cím\n\n![a](p.png) ![no](https://example.invalid/x.png) ![b](data:image/png,{data})\n\n```rust\nfn a() {{}}\n```\n");
        let ask = |name: &str, b: &[u8], e: Option<Encoding>| {
            std::fs::write(dir.join(name), b).unwrap();
            read(&dir.join(name), e)
        };
        let text = |r: Option<Result<Content, Fault>>| r.and_then(Result::ok).and_then(|c| c.0).expect("a text");

        let t = text(ask("a.rs", "// ő\nfn a() {}\n".as_bytes(), None));
        assert!(t.language.is_some() && t.states.len() == 3 && t.encoding == Some(Encoding::Utf8) && !t.cut);
        // Any other name: the content tells.
        assert_eq!(text(ask("x.unknown", b"some words\r\n", None)).text, "some words\n");
        assert!(ask("x.bin", b"\x00\x01\x02\xff\x00\x9c\x07", None).is_none());
        assert_eq!(text(ask("log.log", b"one\n\0\0\0\0\0\0two\n", None)).text, "one\n      two\n");
        assert_eq!(text(ask("e.txt", b"", None)).text, "");
        let picked = Encoding::named("windows-1250").or(Encoding::named("cp1250")).expect("a code page");
        assert_eq!(text(ask("h.txt", b"\xf5", Some(picked))).text, "ő");
        // A document by its content only where the name does not say that it is a text.
        assert!(text(ask("about.txt", b"{\\rtf1 x}", None)).text.contains("rtf1"));
        assert!(matches!(ask("r.bak", b"{\\rtf1 x}", None), Some(Ok((None, Some(_))))));
        assert!(matches!(ask("d.pdf", b"%PDF-1.4 nothing", None), Some(Err(_))));
        assert!(ask("z.zip", b"PK\x03\x04\0\0\0\0", None).is_none());
        assert!(read(&dir, None).is_none() && read(&dir.join("none.txt"), None).is_none());

        std::fs::write(dir.join("m.md"), md).unwrap();
        let mut inbox = Inbox::default();
        let repaint = RepaintHandle::headless();
        inbox.ask(&dir.join("a.rs"), None, &repaint);
        inbox.ask(&dir.join("m.md"), None, &repaint);
        let News::Loaded(Some(t), Some(doc)) = wait(&inbox) else { panic!("markdown is text and page") };
        assert!(t.text.starts_with("# Cím") && doc.query("h1").is_some() && doc.query("code span").is_some());
        let (News::Picture(a, _, size), News::Picture(b, ..)) = (wait(&inbox), wait(&inbox)) else { panic!("two pictures") };
        assert!((a, b) == (0, 1) && size.0 > 0.0 && doc.query_all("img").len() == 2, "the one on the net is left out");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
