use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use color_eyre::eyre::Result;
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseEventKind,
    },
    execute,
};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::{Line, Text},
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use crate::{
    catalog::{Catalog, CatalogLoad, Design, Source},
    install, live,
    mode::{self, Mode, Support},
    preview,
};

type PreviewKey = (String, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Designs,
    Preview,
}

struct MouseCapture;

impl MouseCapture {
    fn enable() -> std::io::Result<Self> {
        execute!(std::io::stdout(), EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
}

enum Preview {
    Loading,
    Ready(String),
    Failed(String),
}

struct PreviewJob {
    revision: String,
    design: Design,
}

enum Update {
    Html(std::result::Result<String, String>),
    Modes(String, std::result::Result<Support, String>),
    Catalog(std::result::Result<CatalogLoad, String>),
    Preview(PreviewKey, std::result::Result<String, String>),
}

struct HtmlJob {
    key: PreviewKey,
    mode: Mode,
    contents: String,
    retry: bool,
}

fn html_worker(
    destination: PathBuf,
    sender: Sender<Update>,
    open: impl Fn(&str) -> Result<()> + Send + 'static,
) -> Sender<HtmlJob> {
    let (jobs, receiver) = mpsc::channel::<HtmlJob>();
    thread::spawn(move || {
        let mut server = None;
        let mut attempted = false;
        let mut opened = false;
        while let Ok(mut job) = receiver.recv() {
            for mut newer in receiver.try_iter() {
                newer.retry |= job.retry;
                job = newer;
            }
            let result = (|| -> Result<String> {
                let html = preview::render_mode(&job.key.1, &job.contents, Some(job.mode));
                preview::write_html(&destination, &html)?;
                if server.is_none() {
                    server = Some(live::Server::start()?);
                }
                let server = server.as_ref().expect("server started");
                server.publish(html);
                if !attempted || (job.retry && !opened) {
                    attempted = true;
                    open(server.url())?;
                    opened = true;
                }
                Ok(if opened {
                    format!(
                        "Live HTML · {} · {} mode · follows selection",
                        job.key.1,
                        job.mode.name()
                    )
                } else {
                    "HTML saved; browser unavailable · r to retry opening".into()
                })
            })()
            .map_err(|error| format!("{error:#} · r to retry"));
            if sender.send(Update::Html(result)).is_err() {
                break;
            }
        }
    });
    jobs
}

pub struct App {
    source: Source,
    pub destination: PathBuf,
    catalog: Option<Catalog>,
    query: String,
    mode: Mode,
    modes: HashMap<String, Support>,
    modes_requested: HashSet<String>,
    modes_failed: HashSet<String>,
    html_jobs: Option<Sender<HtmlJob>>,
    html_requested: Option<(PreviewKey, Mode)>,
    searching: bool,
    focus: Focus,
    filtered: Vec<usize>,
    selection: ListState,
    scroll: u16,
    preview_height: u16,
    pending_g: bool,
    previews: HashMap<PreviewKey, Preview>,
    updates: Receiver<Update>,
    sender: Sender<Update>,
    jobs: Sender<PreviewJob>,
    refreshing: bool,
    status: String,
    error: Option<String>,
    confirming: bool,
}

impl App {
    pub fn new(source: Source, destination: PathBuf, refresh: bool) -> Self {
        let (sender, updates) = mpsc::channel();
        let (jobs, receiver) = mpsc::channel::<PreviewJob>();
        let worker_source = source.clone();
        let worker_sender = sender.clone();
        thread::spawn(move || {
            while let Ok(mut job) = receiver.recv() {
                // Skip queued selections when the user moves rapidly through the list.
                for newer in receiver.try_iter() {
                    job = newer;
                }
                let result = worker_source
                    .document(&job.revision, &job.design)
                    .map_err(|e| format!("{e:#}"));
                if worker_sender
                    .send(Update::Preview((job.revision, job.design.slug), result))
                    .is_err()
                {
                    break;
                }
            }
        });
        let html_jobs = Some(html_worker(
            destination.with_file_name("preview.html"),
            sender.clone(),
            |url| preview::open_url(url),
        ));
        let catalog = source.cached_catalog().map(|index| index.catalog);
        let mut app = Self {
            source,
            destination,
            catalog,
            query: String::new(),
            mode: Mode::Dark,
            modes: HashMap::new(),
            modes_requested: HashSet::new(),
            modes_failed: HashSet::new(),
            html_jobs,
            html_requested: None,
            searching: false,
            focus: Focus::Designs,
            filtered: Vec::new(),
            selection: ListState::default(),
            scroll: 0,
            preview_height: 10,
            pending_g: false,
            previews: HashMap::new(),
            updates,
            sender,
            jobs,
            refreshing: false,
            status: "Loading catalogue…".into(),
            error: None,
            confirming: false,
        };
        app.filter();
        app.index_modes();
        app.request_preview();
        app.refresh(refresh);
        app
    }

    fn refresh(&mut self, force: bool) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        self.status = "Checking GitHub for designs… (cached designs remain available)".into();
        let source = self.source.clone();
        let sender = self.sender.clone();
        thread::spawn(move || {
            let result = source.catalog(force).map_err(|e| format!("{e:#}"));
            let _ = sender.send(Update::Catalog(result));
        });
    }

    fn selected(&self) -> Option<&Design> {
        let index = *self.filtered.get(self.selection.selected()?)?;
        self.catalog.as_ref()?.designs.get(index)
    }

    fn key(&self) -> Option<PreviewKey> {
        Some((
            self.catalog.as_ref()?.revision.clone(),
            self.selected()?.slug.clone(),
        ))
    }

    fn filter(&mut self) {
        self.filtered = self
            .catalog
            .as_ref()
            .map(|catalog| {
                matching(&catalog.designs, &self.query)
                    .into_iter()
                    .filter(|&index| {
                        self.modes
                            .get(&catalog.designs[index].blob)
                            .is_some_and(|modes| modes.includes(self.mode))
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.selection
            .select((!self.filtered.is_empty()).then_some(0));
        self.scroll = 0;
    }

    fn index_modes(&mut self) {
        let Some(catalog) = &self.catalog else { return };
        let designs: Vec<_> = catalog
            .designs
            .iter()
            .filter(|design| self.modes_requested.insert(design.blob.clone()))
            .cloned()
            .collect();
        // A small bounded pool keeps first-run indexing responsive without a request burst.
        for chunk in designs.chunks(designs.len().div_ceil(4).max(1)) {
            let source = self.source.clone();
            let sender = self.sender.clone();
            let revision = catalog.revision.clone();
            let chunk = chunk.to_vec();
            thread::spawn(move || {
                let mut uncached = Vec::new();
                for design in chunk {
                    if let Some(document) = source.cached_document(&design) {
                        let _ =
                            sender.send(Update::Modes(design.blob, Ok(mode::support(&document))));
                    } else {
                        uncached.push(design);
                    }
                }
                for design in uncached {
                    let result = source
                        .document(&revision, &design)
                        .map(|document| mode::support(&document))
                        .map_err(|e| format!("{e:#}"));
                    if sender.send(Update::Modes(design.blob, result)).is_err() {
                        break;
                    }
                }
            });
        }
    }

    fn refilter_preserving_selection(&mut self) {
        let selected = self.selected().map(|design| design.slug.clone());
        let scroll = self.scroll;
        self.filter();
        if let Some(slug) = selected
            && let Some(position) = self.filtered.iter().position(|&index| {
                self.catalog
                    .as_ref()
                    .is_some_and(|catalog| catalog.designs[index].slug == slug)
            })
        {
            self.selection.select(Some(position));
            self.scroll = scroll;
        }
        self.request_preview();
    }

    fn toggle_mode(&mut self) {
        self.mode = self.mode.toggle();
        self.pending_g = false;
        self.refilter_preserving_selection();
    }

    fn sync_html(&mut self, retry: bool) {
        let Some(key) = self.key() else { return };
        if !retry && self.html_requested.as_ref() == Some(&(key.clone(), self.mode)) {
            return;
        }
        let Some(Preview::Ready(contents)) = self.previews.get(&key) else {
            return;
        };
        let Some(jobs) = &self.html_jobs else { return };
        let _ = jobs.send(HtmlJob {
            key: key.clone(),
            mode: self.mode,
            contents: contents.clone(),
            retry,
        });
        self.html_requested = Some((key, self.mode));
    }

    fn request_preview(&mut self) {
        let Some(key) = self.key() else {
            return;
        };
        if matches!(
            self.previews.get(&key),
            Some(Preview::Ready(_) | Preview::Failed(_))
        ) {
            self.sync_html(false);
            return;
        }
        let Some(design) = self.selected().cloned() else {
            return;
        };
        self.previews.insert(key.clone(), Preview::Loading);
        let _ = self.jobs.send(PreviewJob {
            revision: key.0,
            design,
        });
    }

    fn move_selection(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            return;
        }
        let selected = self.selection.selected().unwrap_or(0);
        self.selection.select(Some(
            selected
                .saturating_add_signed(delta)
                .min(self.filtered.len() - 1),
        ));
        self.scroll = 0;
        self.request_preview();
    }

    fn apply(&mut self, update: Update) {
        match update {
            Update::Html(result) => {
                // Automatic preview failures are non-modal; browsing and installation still work.
                self.status = result.unwrap_or_else(|error| format!("HTML preview: {error}"));
            }
            Update::Modes(blob, result) => {
                match result {
                    Ok(support) => {
                        self.modes.insert(blob, support);
                    }
                    Err(_) => {
                        self.modes_failed.insert(blob);
                    }
                }
                if !self.confirming {
                    self.refilter_preserving_selection();
                }
            }
            Update::Catalog(result) => {
                self.refreshing = false;
                match result {
                    Ok(loaded) => {
                        let selected = self.selected().map(|design| design.slug.clone());
                        self.catalog = Some(loaded.catalog);
                        self.status = loaded.notice;
                        self.filter();
                        if let Some(slug) = selected
                            && let Some(position) = self.filtered.iter().position(|&index| {
                                self.catalog
                                    .as_ref()
                                    .is_some_and(|catalog| catalog.designs[index].slug == slug)
                            })
                        {
                            self.selection.select(Some(position));
                        }
                        self.index_modes();
                        self.request_preview();
                    }
                    Err(error) => self.status = format!("{error} · r to retry"),
                }
            }
            Update::Preview(key, result) => {
                self.previews.insert(
                    key,
                    match result {
                        Ok(contents) => Preview::Ready(contents),
                        Err(error) => Preview::Failed(error),
                    },
                );
                self.sync_html(false);
            }
        }
    }

    fn install(&mut self, replace: bool) -> Option<String> {
        let key = self.key()?;
        let Some(Preview::Ready(contents)) = self.previews.get(&key) else {
            self.error =
                Some("Wait for the preview to finish downloading, or press r to retry.".into());
            return None;
        };
        match install::exists(&self.destination) {
            Ok(true) if !replace => {
                self.confirming = true;
                return None;
            }
            Err(error) => {
                self.error = Some(error.to_string());
                return None;
            }
            _ => {}
        }
        match install::write(&self.destination, contents, replace) {
            Ok(()) => Some(key.1),
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                None
            }
        }
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<Option<String>> {
        let _mouse_capture = MouseCapture::enable()?;
        let mut dirty = true;
        loop {
            while let Ok(update) = self.updates.try_recv() {
                // Keep the selection stable while replacement is being confirmed.
                if self.confirming && matches!(update, Update::Catalog(_)) {
                    self.confirming = false;
                    self.error = Some("Catalogue changed; please select the design again.".into());
                }
                self.apply(update);
                dirty = true;
            }
            if dirty {
                terminal.draw(|frame| self.view(frame))?;
                dirty = false;
            }
            if !event::poll(Duration::from_millis(80))? {
                continue;
            }
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    dirty = true;
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c')
                    {
                        return Ok(None);
                    }
                    if self.confirming {
                        match key.code {
                            KeyCode::Char('y' | 'Y') => {
                                self.confirming = false;
                                if let Some(name) = self.install(true) {
                                    return Ok(Some(name));
                                }
                            }
                            _ => self.confirming = false,
                        }
                    } else if self.error.is_some() {
                        self.error = None;
                    } else if self.searching {
                        self.search_key(key);
                    } else {
                        if self.navigation_key(key) {
                            continue;
                        }
                        match key.code {
                            KeyCode::Char('q') | KeyCode::Esc => return Ok(None),
                            KeyCode::Char('/') => {
                                self.searching = true;
                                self.focus = Focus::Designs;
                            }
                            KeyCode::Char('m') => self.toggle_mode(),
                            KeyCode::Char('r') => {
                                for blob in self.modes_failed.drain() {
                                    self.modes_requested.remove(&blob);
                                }
                                self.index_modes();
                                self.sync_html(true);
                                if let Some(key) = self.key()
                                    && matches!(self.previews.get(&key), Some(Preview::Failed(_)))
                                {
                                    self.previews.remove(&key);
                                }
                                self.refresh(true);
                                self.request_preview();
                            }
                            KeyCode::Enter => {
                                if let Some(name) = self.install(false) {
                                    return Ok(Some(name));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Event::Mouse(mouse) => dirty |= self.mouse_scroll(mouse.kind),
                Event::Resize(_, _) => dirty = true,
                _ => {}
            }
        }
    }

    fn focus_key(&mut self, key: KeyEvent) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        self.focus = match key.code {
            KeyCode::Tab | KeyCode::BackTab => match self.focus {
                Focus::Designs => Focus::Preview,
                Focus::Preview => Focus::Designs,
            },
            KeyCode::Left => Focus::Designs,
            KeyCode::Right => Focus::Preview,
            _ => return false,
        };
        self.pending_g = false;
        self.searching = false;
        true
    }

    fn move_focused(&mut self, delta: i16) {
        match self.focus {
            Focus::Designs => self.move_selection(isize::from(delta)),
            Focus::Preview => {
                self.scroll = self.scroll.saturating_add_signed(delta);
            }
        }
    }

    fn mouse_scroll(&mut self, kind: MouseEventKind) -> bool {
        if self.confirming || self.error.is_some() {
            return false;
        }
        let delta = match kind {
            MouseEventKind::ScrollDown => 1,
            MouseEventKind::ScrollUp => -1,
            _ => return false,
        };
        self.pending_g = false;
        self.move_focused(delta);
        true
    }

    /// Focused-pane navigation and Vim-style preview scrolling in browse mode.
    fn navigation_key(&mut self, key: KeyEvent) -> bool {
        if self.focus_key(key) {
            return true;
        }
        let previous_g = std::mem::take(&mut self.pending_g);
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            let half_page = (self.preview_height / 2).max(1);
            let page = self.preview_height.max(1);
            match key.code {
                KeyCode::Char('d') => self.scroll = self.scroll.saturating_add(half_page),
                KeyCode::Char('u') => self.scroll = self.scroll.saturating_sub(half_page),
                KeyCode::Char('f') => self.scroll = self.scroll.saturating_add(page),
                KeyCode::Char('b') => self.scroll = self.scroll.saturating_sub(page),
                KeyCode::Char('e') => self.scroll = self.scroll.saturating_add(1),
                KeyCode::Char('y') => self.scroll = self.scroll.saturating_sub(1),
                _ => return false,
            }
            return true;
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_focused(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_focused(-1),
            KeyCode::Char('g') => {
                if previous_g {
                    self.move_selection(isize::MIN);
                } else {
                    self.pending_g = true;
                }
            }
            KeyCode::Char('G') => self.move_selection(isize::MAX),
            _ => return false,
        }
        true
    }

    fn search_key(&mut self, key: KeyEvent) {
        if self.focus_key(key) {
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Enter => {
                self.searching = false;
                return;
            }
            KeyCode::Down => {
                self.move_selection(1);
                return;
            }
            KeyCode::Up => {
                self.move_selection(-1);
                return;
            }
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query.clear()
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.query.push(c)
            }
            _ => return,
        }
        self.filter();
        self.request_preview();
    }

    fn focus_style(&self, focus: Focus) -> Style {
        if !self.searching && self.focus == focus {
            Style::new().cyan()
        } else {
            Style::new().dim()
        }
    }

    fn view(&mut self, frame: &mut Frame) {
        let area = frame.area();
        if area.width < 50 || area.height < 18 {
            frame.render_widget(
                Paragraph::new("Enlarge terminal to at least 50 × 18.\nq / Ctrl-C to quit."),
                area,
            );
            return;
        }
        let hints = key_hints(area.width, self.searching);
        let [header, target, search, modes, body, status, help] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(2),
            Constraint::Length(hints.len() as u16),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![" design ".bold().cyan(), " / awesome-design-md".dim()]),
                Line::from(" Choose a design language for your next project".dim()),
            ]),
            header,
        );
        frame.render_widget(
            Paragraph::new(format!(" → {}", self.destination.display())).dim(),
            target,
        );
        frame.render_widget(
            Paragraph::new(if self.query.is_empty() && !self.searching {
                "/ to search designs".into()
            } else {
                format!("/ {}{}", self.query, if self.searching { "▏" } else { "" })
            })
            .block(
                Block::bordered()
                    .title(if self.searching {
                        " Search · Enter to browse · Ctrl-U to clear "
                    } else {
                        " Search "
                    })
                    .border_style(if self.searching {
                        Style::new().cyan()
                    } else {
                        Style::new().dim()
                    }),
            ),
            search,
        );
        let total = self
            .catalog
            .as_ref()
            .map_or(0, |catalog| catalog.designs.len());
        let checked = self.catalog.as_ref().map_or(0, |catalog| {
            catalog
                .designs
                .iter()
                .filter(|design| {
                    self.modes.contains_key(&design.blob)
                        || self.modes_failed.contains(&design.blob)
                })
                .count()
        });
        frame.render_widget(
            Line::from(vec![
                " Mode  ".into(),
                if self.mode == Mode::Dark {
                    " Dark ".bold().black().on_cyan()
                } else {
                    " Dark ".dim()
                },
                " / ".dim(),
                if self.mode == Mode::Light {
                    " Light ".bold().black().on_cyan()
                } else {
                    " Light ".dim()
                },
                if area.width < 65 {
                    format!("  · m · {checked}/{total}").dim()
                } else {
                    format!("  · m toggle · {checked}/{total} checked").dim()
                },
            ]),
            modes,
        );
        let [list_area, preview_area] = Layout::horizontal([
            Constraint::Length((area.width * 28 / 100).max(20)),
            Constraint::Fill(1),
        ])
        .areas(body);
        self.preview_height = preview_area.height.saturating_sub(2);
        let items: Vec<_> = self
            .filtered
            .iter()
            .filter_map(|&i| self.catalog.as_ref()?.designs.get(i))
            .map(|design| ListItem::new(format!(" {}", design.slug)))
            .collect();
        let count = self
            .catalog
            .as_ref()
            .map_or(0, |catalog| catalog.designs.len());
        let list = List::new(items)
            .block(
                Block::bordered()
                    .title(format!(" Designs {}/{} ", self.filtered.len(), count))
                    .border_style(self.focus_style(Focus::Designs)),
            )
            .highlight_style(Style::new().cyan().bold().reversed())
            .highlight_symbol("›");
        frame.render_stateful_widget(list, list_area, &mut self.selection);
        let title = self.selected().map_or(" Preview ".into(), |design| {
            format!(" {} · live HTML ", design.slug)
        });
        let text = match self.key().and_then(|key| self.previews.get(&key)) {
            Some(Preview::Ready(contents)) => preview_text(contents),
            Some(Preview::Loading) => Text::from("Downloading preview…"),
            Some(Preview::Failed(error)) => Text::from(format!(
                "{error}\n\nPress r to retry. Offline? Only previously downloaded designs are available."
            )),
            None if self.catalog.is_none() => Text::from("Loading designs from GitHub…"),
            None => Text::from(if checked < total {
                "Checking design modes… Matching designs appear as documents are read."
            } else {
                "No designs match this mode and search. Press m to switch modes, / then Ctrl-U to clear, or r to retry unavailable documents."
            }),
        };
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0))
                .block(
                    Block::bordered()
                        .title(title)
                        .border_style(self.focus_style(Focus::Preview)),
                ),
            preview_area,
        );
        frame.render_widget(
            Paragraph::new(format!(
                " {}{}",
                if self.refreshing { "↻ " } else { "" },
                self.status
            ))
            .dim()
            .wrap(Wrap { trim: false }),
            status,
        );
        frame.render_widget(Paragraph::new(hints), help);
        if self.confirming {
            popup(
                frame,
                " Replace DESIGN.md? ",
                "An existing DESIGN.md will be replaced.\nThis cannot be undone.\n\ny: replace    any other key: cancel",
                false,
            );
        } else if let Some(error) = &self.error {
            popup(
                frame,
                " Could not complete action ",
                &format!("{error}\n\nPress any key to dismiss."),
                true,
            );
        }
    }
}

/// Wrap whole hints, not individual words, with clear key/action contrast and spacing.
fn key_hints(width: u16, searching: bool) -> Vec<Line<'static>> {
    let hints: &[(&str, &str)] = if searching {
        &[
            ("↑ ↓", "Select"),
            ("Tab / ← →", "Focus"),
            ("Enter / Esc", "Browse"),
            ("Ctrl-U", "Clear"),
            ("Ctrl-C", "Quit"),
        ]
    } else {
        &[
            ("↑ ↓ / j k", "Move"),
            ("Tab / ← →", "Focus"),
            ("Ctrl-d / u", "Scroll"),
            ("/", "Search"),
            ("m", "Dark / light"),
            ("Enter", "Install"),
            ("r", "Reindex / retry"),
            ("q", "Quit"),
        ]
    };
    let mut rows = Vec::new();
    let mut row = Line::from(" ");
    for &(key, action) in hints {
        let hint = Line::from(vec![
            key.to_owned().bold().cyan(),
            format!("  {action}   ").into(),
        ]);
        if row.width() + hint.width() > usize::from(width) && row.width() > 1 {
            rows.push(row);
            row = Line::from(" ");
        }
        row.spans.extend(hint.spans);
    }
    rows.push(row);
    rows
}

fn matching(designs: &[Design], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    designs
        .iter()
        .enumerate()
        .filter_map(|(i, design)| design.slug.to_lowercase().contains(&query).then_some(i))
        .collect()
}

fn preview_text(contents: &str) -> Text<'_> {
    Text::from(
        contents
            .lines()
            .map(|line| {
                let clean: String = line
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\t')
                    .collect::<String>()
                    .replace('\t', "    ");
                if clean.starts_with('#') {
                    Line::from(clean).cyan().bold()
                } else if clean == "---" {
                    Line::from(clean).dim()
                } else {
                    Line::from(clean)
                }
            })
            .collect::<Vec<_>>(),
    )
}

fn popup(frame: &mut Frame, title: &str, message: &str, error: bool) {
    let area = frame.area();
    let width = area.width.saturating_sub(4).min(70);
    let height = area.height.saturating_sub(2).min(10);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(message).wrap(Wrap { trim: false }).block(
            Block::bordered().title(title).border_style(if error {
                Style::new().red()
            } else {
                Style::new().yellow()
            }),
        ),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_is_case_insensitive_and_can_be_cleared() {
        let designs = vec![
            Design {
                slug: "anthropic".into(),
                path: String::new(),
                blob: "b".repeat(40),
            },
            Design {
                slug: "github".into(),
                path: String::new(),
                blob: "b".repeat(40),
            },
        ];
        assert_eq!(matching(&designs, "ANTH"), vec![0]);
        assert_eq!(matching(&designs, ""), vec![0, 1]);
        assert!(matching(&designs, "missing").is_empty());
    }

    #[test]
    fn preview_strips_terminal_control_characters_only_for_display() {
        let contents = "# Header\n\x1b[31mred\x07\n\tindent";
        let text = preview_text(contents);
        assert_eq!(text.lines[1].spans[0].content, "[31mred");
        assert_eq!(text.lines[2].spans[0].content, "    indent");
        assert!(contents.contains('\x1b'));
    }
    fn test_app() -> App {
        let (sender, updates) = mpsc::channel();
        let (jobs, _) = mpsc::channel();
        let mut app = App {
            source: Source::new().unwrap(),
            destination: PathBuf::from("/tmp/test/DESIGN.md"),
            catalog: Some(Catalog {
                revision: "a".repeat(40),
                designs: vec![
                    Design {
                        slug: "alpha".into(),
                        path: "design-md/alpha/DESIGN.md".into(),
                        blob: "b".repeat(40),
                    },
                    Design {
                        slug: "beta".into(),
                        path: "design-md/beta/DESIGN.md".into(),
                        blob: "c".repeat(40),
                    },
                ],
            }),
            query: String::new(),
            mode: Mode::Dark,
            modes: [
                (
                    "b".repeat(40),
                    Support {
                        dark: true,
                        light: true,
                    },
                ),
                (
                    "c".repeat(40),
                    Support {
                        dark: true,
                        light: true,
                    },
                ),
                (
                    "d".repeat(40),
                    Support {
                        dark: true,
                        light: true,
                    },
                ),
            ]
            .into(),
            modes_requested: ["b".repeat(40), "c".repeat(40), "d".repeat(40)].into(),
            modes_failed: HashSet::new(),
            html_jobs: None,
            html_requested: None,
            searching: false,
            focus: Focus::Designs,
            filtered: Vec::new(),
            selection: ListState::default(),
            scroll: 0,
            preview_height: 10,
            pending_g: false,
            previews: HashMap::new(),
            updates,
            sender,
            jobs,
            refreshing: false,
            status: "Cached".into(),
            error: None,
            confirming: false,
        };
        app.filter();
        app
    }

    #[test]
    fn navigation_is_bounded_and_search_handles_empty_results() {
        let mut app = test_app();
        app.move_selection(isize::MAX);
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.move_selection(isize::MIN);
        assert_eq!(app.selected().unwrap().slug, "alpha");
        app.search_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(app.selected().is_none());
        app.move_selection(1);
        app.search_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.selected().unwrap().slug, "alpha");
    }

    #[test]
    fn refresh_preserves_selection_and_adds_new_designs() {
        let mut app = test_app();
        app.move_selection(1);
        let mut catalog = app.catalog.clone().unwrap();
        catalog.designs.push(Design {
            slug: "gamma".into(),
            path: "design-md/gamma/DESIGN.md".into(),
            blob: "d".repeat(40),
        });
        app.apply(Update::Catalog(Ok(CatalogLoad {
            catalog,
            notice: "Refreshed".into(),
        })));
        assert_eq!(app.filtered.len(), 3);
        assert_eq!(app.selected().unwrap().slug, "beta");
    }

    #[test]
    fn renders_normal_empty_small_and_confirmation_states() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = test_app();
        for (width, height) in [(80, 24), (120, 40), (50, 12), (20, 5), (1, 1)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| app.view(frame)).unwrap();
            app.confirming = true;
            terminal.draw(|frame| app.view(frame)).unwrap();
            app.confirming = false;
        }
        app.query = "no matches".into();
        app.filter();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| app.view(frame)).unwrap();
        app.error = Some("Could not save".into());
        terminal.draw(|frame| app.view(frame)).unwrap();
    }
    #[test]
    fn vim_list_motions_and_gg_prefix_work() {
        let mut app = test_app();
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert!(app.navigation_key(key('j')));
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.navigation_key(key('k'));
        assert_eq!(app.selected().unwrap().slug, "alpha");
        app.navigation_key(key('G'));
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.navigation_key(key('g'));
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.navigation_key(key('g'));
        assert_eq!(app.selected().unwrap().slug, "alpha");
        app.navigation_key(key('G'));
        app.navigation_key(key('g'));
        app.navigation_key(key('/'));
        app.navigation_key(key('g'));
        assert_eq!(
            app.selected().unwrap().slug,
            "beta",
            "interrupted gg must not jump"
        );
        assert!(!app.navigation_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)));
        assert!(!app.navigation_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)));
    }

    #[test]
    fn vim_preview_scroll_uses_viewport_height_and_preserves_selection() {
        let mut app = test_app();
        app.preview_height = 20;
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        app.navigation_key(ctrl('d'));
        assert_eq!(app.scroll, 10);
        app.navigation_key(ctrl('f'));
        assert_eq!(app.scroll, 30);
        app.navigation_key(ctrl('e'));
        assert_eq!(app.scroll, 31);
        app.navigation_key(ctrl('y'));
        assert_eq!(app.scroll, 30);
        app.navigation_key(ctrl('u'));
        assert_eq!(app.scroll, 20);
        app.navigation_key(ctrl('b'));
        assert_eq!(app.scroll, 0);
        app.navigation_key(ctrl('u'));
        assert_eq!(app.scroll, 0);
        assert_eq!(app.selected().unwrap().slug, "alpha");
        app.scroll = u16::MAX;
        app.navigation_key(ctrl('d'));
        assert_eq!(app.scroll, u16::MAX);
        app.preview_height = 0;
        app.scroll = 0;
        app.navigation_key(ctrl('d'));
        assert_eq!(app.scroll, 1);
    }

    #[test]
    fn ctrl_u_still_clears_search_and_search_accepts_vim_letters() {
        let mut app = test_app();
        app.searching = true;
        for c in "jkgG".chars() {
            app.search_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.query, "jkgG");
        app.scroll = 20;
        app.search_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(app.query.is_empty());
        assert_eq!(app.scroll, 0);
    }
    #[test]
    fn arrow_keys_navigate_in_browse_and_search_modes() {
        let mut app = test_app();
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        assert!(app.navigation_key(up));
        assert_eq!(app.selected().unwrap().slug, "alpha");
        assert!(app.navigation_key(down));
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.navigation_key(down);
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.navigation_key(up);
        assert_eq!(app.selected().unwrap().slug, "alpha");
        app.searching = true;
        app.search_key(down);
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.search_key(up);
        assert_eq!(app.selected().unwrap().slug, "alpha");
        assert!(app.query.is_empty());
    }

    #[test]
    fn tab_and_horizontal_arrows_switch_focus_without_changing_selection() {
        let mut app = test_app();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(app.focus, Focus::Designs);
        app.pending_g = true;
        for (code, expected) in [
            (KeyCode::Tab, Focus::Preview),
            (KeyCode::Tab, Focus::Designs),
            (KeyCode::BackTab, Focus::Preview),
            (KeyCode::Left, Focus::Designs),
            (KeyCode::Left, Focus::Designs),
            (KeyCode::Right, Focus::Preview),
            (KeyCode::Right, Focus::Preview),
        ] {
            assert!(app.navigation_key(key(code)));
            assert_eq!(app.focus, expected);
            assert!(!app.pending_g);
            assert_eq!(app.selected().unwrap().slug, "alpha");
            assert_eq!(app.scroll, 0);
        }
    }

    #[test]
    fn focused_preview_receives_arrows_and_vim_steps_without_changing_design() {
        let mut app = test_app();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.navigation_key(key(KeyCode::Right));
        for code in [KeyCode::Down, KeyCode::Char('j')] {
            assert!(app.navigation_key(key(code)));
        }
        assert_eq!(app.scroll, 2);
        for code in [KeyCode::Up, KeyCode::Char('k'), KeyCode::Up] {
            assert!(app.navigation_key(key(code)));
        }
        assert_eq!(app.scroll, 0);
        assert_eq!(app.selected().unwrap().slug, "alpha");
        app.navigation_key(key(KeyCode::Left));
        app.navigation_key(key(KeyCode::Down));
        assert_eq!(app.selected().unwrap().slug, "beta");
    }

    #[test]
    fn mouse_wheel_scrolls_only_the_focused_pane_and_respects_popups() {
        let mut app = test_app();
        assert!(app.mouse_scroll(MouseEventKind::ScrollDown));
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.mouse_scroll(MouseEventKind::ScrollDown);
        assert_eq!(app.selected().unwrap().slug, "beta");
        assert_eq!(app.scroll, 0);
        app.focus = Focus::Preview;
        app.mouse_scroll(MouseEventKind::ScrollDown);
        assert_eq!(app.scroll, 1);
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.mouse_scroll(MouseEventKind::ScrollUp);
        app.mouse_scroll(MouseEventKind::ScrollUp);
        assert_eq!(app.scroll, 0);
        app.scroll = u16::MAX;
        app.mouse_scroll(MouseEventKind::ScrollDown);
        assert_eq!(app.scroll, u16::MAX);
        app.confirming = true;
        assert!(!app.mouse_scroll(MouseEventKind::ScrollUp));
        app.confirming = false;
        app.error = Some("Cannot save".into());
        assert!(!app.mouse_scroll(MouseEventKind::ScrollUp));
        assert_eq!(app.scroll, u16::MAX);
        app.error = None;
        assert!(!app.mouse_scroll(MouseEventKind::Moved));
        app.focus = Focus::Designs;
        app.mouse_scroll(MouseEventKind::ScrollUp);
        app.mouse_scroll(MouseEventKind::ScrollUp);
        assert_eq!(app.selected().unwrap().slug, "alpha");
    }

    #[test]
    fn switching_focus_from_search_keeps_the_filter_and_returns_to_browsing() {
        let mut app = test_app();
        app.searching = true;
        app.search_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        app.search_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert!(!app.searching);
        assert_eq!(app.focus, Focus::Preview);
        assert_eq!(app.query, "a");
        app.searching = true;
        app.focus = Focus::Designs;
        app.search_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(!app.searching);
        assert_eq!(app.focus, Focus::Preview);
        assert_eq!(app.query, "a");
    }

    #[test]
    fn html_worker_opens_once_and_restyles_same_server_even_on_reindex() {
        use std::sync::{Arc, Mutex};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.html");
        let (sender, updates) = mpsc::channel();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let calls = opened.clone();
        let jobs = html_worker(path.clone(), sender, move |url| {
            calls.lock().unwrap().push(url.to_owned());
            Ok(())
        });
        for (slug, mode, retry) in [
            ("one", Mode::Dark, false),
            ("two", Mode::Light, false),
            ("two", Mode::Light, true),
        ] {
            jobs.send(HtmlJob {
                key: ("revision".into(), slug.into()),
                mode,
                contents: "---\ncolors:\n  canvas-dark: '#111'\n  canvas-light: '#fff'\n---".into(),
                retry,
            })
            .unwrap();
            assert!(matches!(
                updates.recv_timeout(Duration::from_secs(3)).unwrap(),
                Update::Html(Ok(_))
            ));
        }
        let calls = opened.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let page = reqwest::blocking::get(&calls[0]).unwrap().text().unwrap();
        assert!(page.contains("two — Design preview"));
        assert!(page.contains("--canvas: #fff"));
        let saved = std::fs::read_to_string(path).unwrap();
        assert!(saved.contains("two — Design preview"));
        assert!(!saved.contains("<script"));
    }

    #[test]
    fn html_launch_failure_is_only_retried_explicitly() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let dir = tempfile::tempdir().unwrap();
        let (sender, updates) = mpsc::channel();
        let opened = Arc::new(AtomicUsize::new(0));
        let calls = opened.clone();
        let jobs = html_worker(dir.path().join("preview.html"), sender, move |_| {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                color_eyre::eyre::bail!("browser unavailable")
            }
            Ok(())
        });
        for (index, retry) in [false, false, true, true].into_iter().enumerate() {
            jobs.send(HtmlJob {
                key: ("revision".into(), format!("design-{index}")),
                mode: Mode::Dark,
                contents: "# Test".into(),
                retry,
            })
            .unwrap();
            let update = updates.recv_timeout(Duration::from_secs(3)).unwrap();
            if index == 0 {
                assert!(matches!(update, Update::Html(Err(_))));
            } else {
                assert!(matches!(update, Update::Html(Ok(_))));
            }
        }
        assert_eq!(opened.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn html_worker_never_opens_browser_when_user_html_would_be_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.html");
        std::fs::write(&path, "user page").unwrap();
        let (sender, updates) = mpsc::channel();
        let jobs = html_worker(path.clone(), sender, |_| panic!("must not open"));
        jobs.send(HtmlJob {
            key: ("revision".into(), "one".into()),
            mode: Mode::Dark,
            contents: "# Test".into(),
            retry: false,
        })
        .unwrap();
        assert!(matches!(
            updates.recv_timeout(Duration::from_secs(3)).unwrap(),
            Update::Html(Err(_))
        ));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "user page");
    }

    #[test]
    fn hints_wrap_without_clipping_and_distinguish_keys_from_actions() {
        for width in [50, 60, 80, 120] {
            for searching in [false, true] {
                let rows = key_hints(width, searching);
                assert!(rows.iter().all(|row| row.width() <= usize::from(width)));
                let text = rows
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(text.contains("Quit"));
                assert!(text.contains("Focus"));
                if !searching {
                    assert!(text.contains("Dark / light"));
                    assert!(text.contains("Install"));
                    assert!(!text.contains("p HTML"));
                }
            }
        }
    }

    #[test]
    fn narrow_layout_shows_all_hints_mode_count_and_focus_borders() {
        use ratatui::{Terminal, backend::TestBackend, style::Color};
        let mut app = test_app();
        for (width, height) in [(50, 18), (50, 24), (80, 24), (120, 40)] {
            for focus in [Focus::Designs, Focus::Preview] {
                app.focus = focus;
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| app.view(frame)).unwrap();
                let buffer = terminal.backend().buffer();
                let rows: Vec<String> = (0..height)
                    .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
                    .collect();
                let help = rows[(height as usize - key_hints(width, false).len())..].join("\n");
                assert!(help.contains("Dark / light"));
                assert!(help.contains("Install"));
                assert!(help.contains("Quit"));
                assert!(rows[6].contains("2/2"));
                let preview_x = (width * 28 / 100).max(20);
                assert_eq!(
                    buffer[(0, 7)].fg,
                    if focus == Focus::Designs {
                        Color::Cyan
                    } else {
                        Color::Reset
                    }
                );
                assert_eq!(
                    buffer[(preview_x, 7)].fg,
                    if focus == Focus::Preview {
                        Color::Cyan
                    } else {
                        Color::Reset
                    }
                );
            }
        }
    }

    #[test]
    fn mode_filter_intersects_search_and_keeps_dual_mode_selection() {
        let mut app = test_app();
        app.modes.insert(
            "b".repeat(40),
            Support {
                dark: false,
                light: true,
            },
        );
        app.filter();
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.toggle_mode();
        assert_eq!(app.mode, Mode::Light);
        assert_eq!(app.filtered.len(), 2);
        assert_eq!(app.selected().unwrap().slug, "beta");
        app.query = "alpha".into();
        app.filter();
        assert_eq!(app.selected().unwrap().slug, "alpha");
        app.toggle_mode();
        assert!(app.selected().is_none());
    }

    #[test]
    fn background_classification_preserves_selection_and_preview_scroll() {
        let mut app = test_app();
        app.move_selection(1);
        app.scroll = 17;
        app.apply(Update::Modes(
            "b".repeat(40),
            Ok(Support {
                dark: false,
                light: true,
            }),
        ));
        assert_eq!(app.selected().unwrap().slug, "beta");
        assert_eq!(app.scroll, 17);
    }

    #[test]
    fn automatic_html_follows_only_current_ready_selection_and_mode() {
        let mut app = test_app();
        let (sender, receiver) = mpsc::channel();
        app.html_jobs = Some(sender);
        let alpha = app.key().unwrap();
        app.move_selection(1);
        let beta = app.key().unwrap();
        app.apply(Update::Preview(alpha, Ok("# Alpha".into())));
        assert!(
            receiver.try_recv().is_err(),
            "stale downloads must not restyle the browser"
        );
        app.apply(Update::Preview(beta.clone(), Ok("# Beta".into())));
        let job = receiver.try_recv().unwrap();
        assert_eq!(job.key, beta);
        assert_eq!(job.mode, Mode::Dark);
        app.request_preview();
        assert!(
            receiver.try_recv().is_err(),
            "do not reopen on unchanged selection"
        );
        app.toggle_mode();
        assert_eq!(receiver.try_recv().unwrap().mode, Mode::Light);
    }
}
