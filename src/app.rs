use std::{
    collections::HashMap,
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use color_eyre::eyre::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::{Line, Text},
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use crate::{
    catalog::{Catalog, CatalogLoad, Design, Source},
    install,
};

type PreviewKey = (String, String);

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
    Catalog(std::result::Result<CatalogLoad, String>),
    Preview(PreviewKey, std::result::Result<String, String>),
}

pub struct App {
    source: Source,
    pub destination: PathBuf,
    catalog: Option<Catalog>,
    query: String,
    searching: bool,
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
        let catalog = source.cached_catalog().map(|index| index.catalog);
        let mut app = Self {
            source,
            destination,
            catalog,
            query: String::new(),
            searching: false,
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
            .map(|catalog| matching(&catalog.designs, &self.query))
            .unwrap_or_default();
        self.selection
            .select((!self.filtered.is_empty()).then_some(0));
        self.scroll = 0;
    }

    fn request_preview(&mut self) {
        let Some(key) = self.key() else {
            return;
        };
        if matches!(
            self.previews.get(&key),
            Some(Preview::Ready(_) | Preview::Failed(_))
        ) {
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
                            KeyCode::Char('/') => self.searching = true,
                            KeyCode::Char('r') => {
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
                Event::Resize(_, _) => dirty = true,
                _ => {}
            }
        }
    }

    /// Vim-style list navigation and preview scrolling in browse mode.
    fn navigation_key(&mut self, key: KeyEvent) -> bool {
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
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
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

    fn view(&mut self, frame: &mut Frame) {
        let area = frame.area();
        if area.width < 50 || area.height < 12 {
            frame.render_widget(
                Paragraph::new("Enlarge terminal to at least 50 × 12.\nq / Ctrl-C to quit."),
                area,
            );
            return;
        }
        let [header, target, search, body, status, help] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(2),
            Constraint::Length(1),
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
        let [list_area, preview_area] =
            Layout::horizontal([Constraint::Percentage(28), Constraint::Fill(1)]).areas(body);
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
            .block(Block::bordered().title(format!(" Designs {}/{} ", self.filtered.len(), count)))
            .highlight_style(Style::new().cyan().bold().reversed())
            .highlight_symbol("›");
        frame.render_stateful_widget(list, list_area, &mut self.selection);
        let title = self.selected().map_or(" Preview ".into(), |design| {
            format!(" {} · Ctrl-d/u scroll ", design.slug)
        });
        let text = match self.key().and_then(|key| self.previews.get(&key)) {
            Some(Preview::Ready(contents)) => preview_text(contents),
            Some(Preview::Loading) => Text::from("Downloading preview…"),
            Some(Preview::Failed(error)) => Text::from(format!(
                "{error}\n\nPress r to retry. Offline? Only previously downloaded designs are available."
            )),
            None if self.catalog.is_none() => Text::from("Loading designs from GitHub…"),
            None => Text::from("No matching designs. Press / then Ctrl-U to clear the search."),
        };
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0))
                .block(Block::bordered().title(title)),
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
        frame.render_widget(
            Paragraph::new(if self.searching {
                " ↑↓ select   Enter/Esc browse   Ctrl-U clear   Ctrl-C quit"
            } else {
                " ↑↓/jk select  gg/G ends  ^d/^u scroll  / search  Enter install  r reindex  q quit"
            })
            .cyan(),
            help,
        );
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
                " Could not install ",
                &format!("{error}\n\nPress any key to dismiss."),
                true,
            );
        }
    }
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
            searching: false,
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
}
