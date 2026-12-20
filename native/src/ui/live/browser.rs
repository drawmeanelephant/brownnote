use super::*;
use brownnote_native::plugins::catalog::{self, Catalog, Class};

type ScanResult = Result<(PathBuf, Class), String>;

#[derive(Default)]
pub(super) struct Browser {
    open: bool,
    pending: Option<mpsc::Receiver<ScanResult>>,
    catalog: Catalog,
    query: TextEdit,
    page: usize,
}

impl Browser {
    pub(super) fn scanning(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Ok(Ok(entry)) => self.catalog.entries.push(entry),
                Ok(Err(error)) => self.catalog.errors.push(error),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    return true;
                }
            }
            changed = true;
        }
        changed
    }
    pub(super) fn visible(&self) -> bool {
        self.open
    }
}

pub(super) fn start(s: &mut State) {
    let path = PathBuf::from(s.live.path.text.trim());
    let (tx, rx) = mpsc::channel();
    s.live.browser = Browser {
        open: true,
        pending: Some(rx),
        ..Browser::default()
    };
    std::thread::spawn(move || catalog::discover(path, tx));
}

fn select(s: &mut State, index: usize) {
    let Some((path, class)) = s.live.browser.catalog.entries.get(index) else {
        return;
    };
    let path = TextEdit::new(path.to_string_lossy());
    let id = TextEdit::new(class.id.clone());
    if class.kind == "effect" {
        s.pedals.plugins.path = path;
        s.pedals.plugins.plugin_id = id;
        s.pedals.plugins.shown = true;
        s.pedals.plugins.adding = true;
        s.pedals.tab = crate::ui::pedals::Tab::Pedals;
        s.live.visible = false;
    } else {
        s.live.path = path;
        s.live.plugin_id = id;
        s.live.error = None;
        s.live.notice = Some(format!(
            "{} selected. Choose plugin to load it.",
            class.name
        ));
    }
    s.live.browser.open = false;
}

pub(super) fn panel(s: &State) -> El {
    let b = &s.live.browser;
    let query = b.query.text.to_lowercase();
    let results: Vec<_> = b
        .catalog
        .entries
        .iter()
        .enumerate()
        .filter(|(_, (_, c))| {
            format!("{} {} {}", c.vendor, c.name, c.kind)
                .to_lowercase()
                .contains(&query)
        })
        .collect();
    let pages = results.len().div_ceil(4).max(1);
    let page = b.page.min(pages - 1);
    let mut body=col().key("live-panel").role("group").label("VST3 browser").padding(12.).gap(8.)
        .child(row().gap(8.)
        .child(button("vst3-back","BACK").on_press(|s:&mut State|s.live.browser.open=false))
        .child(button("vst3-rescan","RESCAN").disabled(b.scanning()).on_press(start))
        .child(caption(format!("VST3  ·  {} matches  ·  {} skipped  {}",results.len(),b.catalog.errors.len(),if b.scanning(){"Scanning…"}else{""}))))
        .child(text_input(&b.query,TextStyle::new(13.,500.)).key("vst3-query").label("Filter by name, vendor, instrument or effect").single_line().h(32.).px(8.).fill(ink("#28382f")).on_edit(|s:&mut State|{s.live.browser.page=0;&mut s.live.browser.query}))
        .child(caption("Search by name, vendor, instrument or effect. Effects open in the selected pad’s plugin strip."));
    for (i, (_, c)) in results.into_iter().skip(page * 4).take(4) {
        let label = format!("{}  /  {}  ·  {}", c.kind.to_uppercase(), c.name, c.vendor);
        body = body.child(
            button(&format!("vst3-result-{i}"), &label).on_press(move |s: &mut State| select(s, i)),
        );
    }
    if pages > 1 {
        body =
            body.child(
                row()
                    .gap(8.)
                    .child(button("vst3-prev", "PREV").disabled(page == 0).on_press(
                        move |s: &mut State| s.live.browser.page = page.saturating_sub(1),
                    ))
                    .child(caption(format!("{} / {pages}", page + 1)))
                    .child(
                        button("vst3-next", "NEXT")
                            .disabled(page + 1 >= pages)
                            .on_press(move |s: &mut State| s.live.browser.page = page + 1),
                    ),
            );
    }
    if let Some(error) = b.catalog.errors.last() {
        body = body.child(caption(error).truncate());
    } else if !b.scanning() && b.catalog.entries.is_empty() {
        body=body.child(caption("No VST3 bundles found. Enter an absolute bundle or directory path in LIVE and scan again.").wrap());
    }
    body
}
