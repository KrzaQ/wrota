//! The full-screen picker: one column per server.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout as Split, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};
use tokio::runtime::Runtime;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::config::{Config, Layout};
use crate::printable;
use crate::probe::{self, ProbeResult, Session};

/// How long to wait for a key before looking for new results.
const TICK: Duration = Duration::from_millis(50);
/// In the rows layout: two borders and at least three sessions.
const MIN_ROW_HEIGHT: u16 = 5;
const HELP: &str = "enter attach · d attach, detach others · / filter · r refresh · q quit";

#[derive(Debug, PartialEq, Eq)]
pub struct Choice {
    pub server: usize,
    pub session: String,
    pub detach_others: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    None,
    Quit,
    Refresh,
    Attach(Choice),
}

struct Column {
    title: String,
    /// The last answer. A refresh keeps it on the screen until the next one.
    result: Option<ProbeResult>,
    loading: bool,
    list: ListState,
}

struct App {
    columns: Vec<Column>,
    layout: Layout,
    min_column_width: u16,
    inside_tmux: bool,
    focus: usize,
    /// The first column on the screen, when not all of them fit.
    first: usize,
    filter: String,
    typing: bool,
    /// The user has pressed a key, so the focus must not move by itself.
    touched: bool,
    /// The user tried to attach inside tmux.
    refused: bool,
}

/// Case-insensitive substring match, used by the filter and by `wr SESSION`.
pub fn matches(name: &str, filter: &str) -> bool {
    name.to_lowercase().contains(&filter.to_lowercase())
}

pub fn run(
    config: &Config,
    inside_tmux: bool,
    filter: String,
    known: Option<Vec<ProbeResult>>,
) -> Result<Option<Choice>> {
    let runtime = Runtime::new()?;
    let (tx, rx) = channel();
    let mut app = App::new(config, inside_tmux, filter);
    match known {
        Some(results) => {
            for (i, result) in results.into_iter().enumerate() {
                app.set_result(i, result);
            }
        }
        None => app.refresh(config, &runtime, &tx),
    }

    let mut terminal = ratatui::try_init()?;
    let choice = event_loop(&mut terminal, &mut app, config, &runtime, &tx, &rx);
    ratatui::restore();
    // Dropping the runtime here also kills the probes that still run.
    choice
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    config: &Config,
    runtime: &Runtime,
    tx: &Sender<(usize, ProbeResult)>,
    rx: &Receiver<(usize, ProbeResult)>,
) -> Result<Option<Choice>> {
    // One thread polls both sources. A separate input thread could still be
    // reading the keyboard when ssh takes over the terminal.
    let mut dirty = true;
    loop {
        for (i, result) in rx.try_iter() {
            app.set_result(i, result);
            dirty = true;
        }
        if dirty {
            terminal.draw(|frame| app.draw(frame))?;
            dirty = false;
        }
        if !event::poll(TICK)? {
            continue;
        }
        dirty = true;
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            match app.handle_key(key) {
                Action::None => {}
                Action::Quit => return Ok(None),
                Action::Refresh => app.refresh(config, runtime, tx),
                Action::Attach(choice) => return Ok(Some(choice)),
            }
        }
    }
}

impl Column {
    fn sessions(&self) -> &[Session] {
        match &self.result {
            Some(Ok(sessions)) => sessions,
            _ => &[],
        }
    }

    fn visible(&self, filter: &str) -> Vec<&Session> {
        self.sessions()
            .iter()
            .filter(|s| matches(&s.name, filter))
            .collect()
    }

    fn selected<'a>(&'a self, filter: &str) -> Option<&'a Session> {
        self.visible(filter).get(self.list.selected()?).copied()
    }

    /// Selects the named session, or the first one when it is gone.
    fn select(&mut self, name: Option<&str>, filter: &str) {
        let visible = self.visible(filter);
        let same = visible.iter().position(|s| Some(s.name.as_str()) == name);
        let index = if visible.is_empty() {
            None
        } else {
            Some(same.unwrap_or(0))
        };
        self.list.select(index);
    }
}

impl App {
    fn new(config: &Config, inside_tmux: bool, filter: String) -> Self {
        let columns = config
            .servers
            .iter()
            .map(|s| Column {
                title: s.ssh.clone(),
                result: None,
                loading: false,
                list: ListState::default(),
            })
            .collect();
        Self {
            columns,
            layout: config.layout,
            min_column_width: config.min_column_width,
            inside_tmux,
            focus: 0,
            first: 0,
            filter,
            typing: false,
            touched: false,
            refused: false,
        }
    }

    fn refresh(&mut self, config: &Config, runtime: &Runtime, tx: &Sender<(usize, ProbeResult)>) {
        for (i, column) in self.columns.iter_mut().enumerate() {
            if std::mem::replace(&mut column.loading, true) {
                continue;
            }
            let probe = probe::probe(config.servers[i].clone(), config.timeout());
            let tx = tx.clone();
            runtime.spawn(async move {
                // The send fails only when the TUI has already closed.
                let _ = tx.send((i, probe.await));
            });
        }
    }

    fn set_result(&mut self, i: usize, result: ProbeResult) {
        let column = &mut self.columns[i];
        let name = column.selected(&self.filter).map(|s| s.name.clone());
        column.result = Some(result);
        column.loading = false;
        column.select(name.as_deref(), &self.filter);
        let focused = &self.columns[self.focus];
        let answered = focused.result.is_some() && !focused.loading;
        if answered && (!self.touched || !self.filter.is_empty()) {
            self.leave_empty_column();
        }
    }

    fn set_filter(&mut self, filter: String) {
        for column in &mut self.columns {
            let name = column.selected(&self.filter).map(|s| s.name.clone());
            column.select(name.as_deref(), &filter);
        }
        self.filter = filter;
        self.leave_empty_column();
    }

    /// Moves the focus to a server with something to pick, if there is one.
    fn leave_empty_column(&mut self) {
        if self.columns[self.focus].list.selected().is_none()
            && let Some(i) = self
                .columns
                .iter()
                .position(|c| c.list.selected().is_some())
        {
            self.focus = i;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Action {
        self.touched = true;
        self.refused = false;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => Action::Quit,
                _ => Action::None,
            };
        }
        match key.code {
            KeyCode::Enter => return self.attach(false),
            KeyCode::Esc if self.typing || !self.filter.is_empty() => {
                self.typing = false;
                self.set_filter(String::new());
            }
            KeyCode::Esc => return Action::Quit,
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Left | KeyCode::BackTab => self.move_focus(-1),
            KeyCode::Right | KeyCode::Tab => self.move_focus(1),
            KeyCode::Backspace if self.typing => {
                let mut filter = self.filter.clone();
                filter.pop();
                self.set_filter(filter);
            }
            KeyCode::Char(c) if self.typing => self.set_filter(format!("{}{c}", self.filter)),
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Char('h') => self.move_focus(-1),
            KeyCode::Char('l') => self.move_focus(1),
            KeyCode::Char('d') => return self.attach(true),
            KeyCode::Char('r') => return Action::Refresh,
            KeyCode::Char('q') => return Action::Quit,
            _ => {}
        }
        Action::None
    }

    fn attach(&mut self, detach_others: bool) -> Action {
        let Some(session) = self.columns[self.focus].selected(&self.filter) else {
            return Action::None;
        };
        if self.inside_tmux {
            self.refused = true;
            return Action::None;
        }
        Action::Attach(Choice {
            server: self.focus,
            session: session.name.clone(),
            detach_others,
        })
    }

    /// Leaves the filter field, so that the letter keys work on the list.
    fn move_selection(&mut self, step: isize) {
        self.typing = false;
        let column = &mut self.columns[self.focus];
        let count = column.visible(&self.filter).len();
        if let Some(i) = column.list.selected() {
            column
                .list
                .select(Some(i.saturating_add_signed(step).min(count - 1)));
        }
    }

    fn move_focus(&mut self, step: isize) {
        self.typing = false;
        self.focus = self
            .focus
            .saturating_add_signed(step)
            .min(self.columns.len() - 1);
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [warning, header, body, footer] = Split::vertical([
            Constraint::Length(self.inside_tmux.into()),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        if self.inside_tmux {
            let mut style = Style::new().fg(Color::Black).bg(Color::Yellow);
            if self.refused {
                style = style.fg(Color::White).bg(Color::Red).bold();
            }
            let text = " Inside tmux: wr only shows sessions here. Detach first to attach.";
            frame.render_widget(Paragraph::new(text).style(style), warning);
        }

        let shown = self.scroll_to_focus(body);
        self.draw_header(frame, header, shown);
        self.draw_columns(frame, body, shown);
        frame.render_widget(Paragraph::new(HELP).dim(), footer);
    }

    /// Returns how many columns fit, and moves the first one if necessary.
    fn scroll_to_focus(&mut self, body: Rect) -> usize {
        let fit = match self.layout {
            Layout::Columns => body.width / self.min_column_width.max(1),
            Layout::Rows => body.height / MIN_ROW_HEIGHT,
        };
        let shown = usize::from(fit).clamp(1, self.columns.len());
        self.first = self
            .first
            .clamp((self.focus + 1).saturating_sub(shown), self.focus)
            .min(self.columns.len() - shown);
        shown
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect, shown: usize) {
        let (before, after) = (self.first, self.columns.len() - self.first - shown);
        let mut hidden = String::new();
        if before > 0 {
            hidden += &format!("◂ {before} more ");
        }
        if after > 0 {
            hidden += &format!(" {after} more ▸");
        }
        let mut left = vec![
            Span::from("wrota").bold(),
            Span::from(concat!(" ", env!("CARGO_PKG_VERSION"))),
        ];
        if self.typing || !self.filter.is_empty() {
            left.push(Span::from("  /").cyan());
            left.push(Span::from(printable(&self.filter)));
            if self.typing {
                left.push(Span::from("█").cyan());
            }
        }
        frame.render_widget(Line::from(left), area);
        frame.render_widget(
            Paragraph::new(hidden).alignment(Alignment::Right).yellow(),
            area,
        );
    }

    fn draw_columns(&mut self, frame: &mut Frame, body: Rect, shown: usize) {
        let equal = vec![Constraint::Fill(1); shown];
        let areas = match self.layout {
            Layout::Columns => Split::horizontal(equal),
            Layout::Rows => Split::vertical(equal),
        }
        .split(body);

        for (i, area) in (self.first..).zip(areas.iter().copied()) {
            let focused = i == self.focus;
            let filter = &self.filter;
            let column = &mut self.columns[i];
            let border = if focused {
                Style::new().cyan()
            } else {
                Style::new().dark_gray()
            };
            let mut title = Style::new();
            if focused {
                title = title.bold();
            }
            let mut block = Block::bordered()
                .border_style(border)
                .title(Span::styled(format!(" {} ", column.title), title));
            if column.loading {
                block = block.title(Line::from(" … ").yellow().right_aligned());
            }
            let inner = block.inner(area);
            frame.render_widget(block, area);

            let message = match &column.result {
                None => Some(Paragraph::new("connecting…").dim()),
                Some(Err(e)) => Some(Paragraph::new(printable(&e.to_string())).red()),
                Some(Ok(s)) if s.is_empty() => Some(Paragraph::new("no sessions").dim()),
                Some(Ok(_)) if column.list.selected().is_none() => {
                    Some(Paragraph::new("no match").dim())
                }
                Some(Ok(_)) => None,
            };
            if let Some(message) = message {
                frame.render_widget(message.wrap(Wrap { trim: true }), inner);
                continue;
            }
            let items: Vec<ListItem> = column
                .visible(filter)
                .into_iter()
                .map(|s| session_row(s, inner.width.into()))
                .collect();
            let highlight = if focused {
                Style::new().add_modifier(Modifier::REVERSED)
            } else {
                Style::new()
            };
            let list = List::new(items).highlight_style(highlight);
            frame.render_stateful_widget(list, inner, &mut column.list);
        }
    }
}

/// `● name            3h`, where the dot marks a session with a client.
fn session_row(session: &Session, width: usize) -> ListItem<'static> {
    let age = probe::age(session.last_used);
    let room = width.saturating_sub(2 + 1 + age.len());
    let name = shorten(&printable(&session.name), room);
    let gap = " ".repeat(room - name.width() + 1);
    let dot = if session.clients > 0 { "● " } else { "  " };
    ListItem::new(Line::from(vec![
        Span::from(dot).green(),
        Span::from(name),
        Span::from(gap),
        Span::from(age).dim(),
    ]))
}

fn shorten(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += c.width().unwrap_or(0);
        if used + 1 > room {
            break;
        }
        out.push(c);
    }
    if room > 0 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::ProbeError;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn app(servers: usize, inside_tmux: bool) -> App {
        let text: String = (0..servers)
            .map(|i| format!("[[server]]\nssh = 's{i}'\n"))
            .collect();
        App::new(&toml::from_str(&text).unwrap(), inside_tmux, String::new())
    }

    fn sessions(names: &[&str]) -> ProbeResult {
        Ok(names
            .iter()
            .map(|n| Session {
                name: n.to_string(),
                clients: 1,
                last_used: 0,
            })
            .collect())
    }

    fn press(app: &mut App, keys: &str) -> Action {
        let mut last = Action::None;
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                '\x1b' => KeyCode::Esc,
                '↓' => KeyCode::Down,
                c => KeyCode::Char(c),
            };
            last = app.handle_key(code.into());
        }
        last
    }

    fn choice(server: usize, session: &str, detach_others: bool) -> Action {
        Action::Attach(Choice {
            server,
            session: session.into(),
            detach_others,
        })
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn picks_a_session_while_another_server_is_silent() {
        let mut app = app(2, false);
        app.set_result(0, sessions(&["a", "b"]));
        assert_eq!(press(&mut app, "j\n"), choice(0, "b", false));
        assert_eq!(press(&mut app, "jjjkd"), choice(0, "a", true));
        assert_eq!(press(&mut app, "l\n"), Action::None);
    }

    #[test]
    fn filter_finds_the_server() {
        let mut app = app(2, false);
        app.set_result(0, sessions(&["alpha"]));
        app.set_result(1, sessions(&["quiz", "Wrota"]));
        assert_eq!(press(&mut app, "/wro\n"), choice(1, "Wrota", false));
        // The first Esc clears the filter, the second one quits.
        assert_eq!(press(&mut app, "\x1b"), Action::None);
        assert_eq!(app.filter, "");
        assert_eq!(press(&mut app, "\x1b"), Action::Quit);
        // An arrow leaves the field, so that `d` is a command again.
        assert_eq!(press(&mut app, "/u↓d"), choice(1, "quiz", true));
    }

    #[test]
    fn refuses_to_attach_inside_tmux() {
        let mut app = app(1, true);
        app.set_result(0, sessions(&["a"]));
        assert_eq!(press(&mut app, "\n"), Action::None);
        assert_eq!(press(&mut app, "d"), Action::None);
        assert!(app.refused);
        assert!(screen(&mut app, 80, 10).contains("Inside tmux"));
    }

    #[test]
    fn refresh_keeps_the_selected_session() {
        let mut app = app(1, false);
        app.set_result(0, sessions(&["a", "b"]));
        press(&mut app, "j");
        app.set_result(0, sessions(&["new", "a", "b"]));
        assert_eq!(press(&mut app, "\n"), choice(0, "b", false));
    }

    #[test]
    fn focus_skips_a_dead_server_only_before_the_first_key() {
        let dead = || Err(ProbeError::NoTmux);
        let mut a = app(2, false);
        a.set_result(1, sessions(&["x"]));
        assert_eq!(a.focus, 0, "server 0 can still answer");
        a.set_result(0, dead());
        assert_eq!(a.focus, 1);

        let mut b = app(2, false);
        press(&mut b, "k");
        b.set_result(0, dead());
        b.set_result(1, sessions(&["x"]));
        assert_eq!(b.focus, 0);
    }

    #[test]
    fn every_column_of_ten_is_reachable() {
        let mut app = app(10, false);
        let first = screen(&mut app, 90, 10);
        assert!(first.contains(" s2 ") && !first.contains(" s3 "));
        assert!(first.contains("7 more ▸"));
        assert!(first.contains(concat!("wrota ", env!("CARGO_PKG_VERSION"))));
        press(&mut app, "lllllllll");
        let last = screen(&mut app, 90, 10);
        assert!(last.contains(" s9 ") && last.contains("◂ 7 more"));
        press(&mut app, "hhhhhhhhh");
        assert!(screen(&mut app, 90, 10).contains(" s0 "));
    }

    #[test]
    fn draws_in_any_size() {
        for layout in [Layout::Columns, Layout::Rows] {
            let mut app = app(3, true);
            app.layout = layout;
            app.set_result(0, sessions(&["zażółć-gęślą-jaźń-日本語", "b"]));
            app.set_result(1, Err(ProbeError::NoTmux));
            for (w, h) in [(1, 1), (3, 3), (7, 5), (20, 8), (200, 50)] {
                screen(&mut app, w, h);
            }
        }
    }

    #[test]
    fn shortens_by_display_width() {
        assert_eq!(shorten("abc", 3), "abc");
        assert_eq!(shorten("abcd", 3), "ab…");
        assert_eq!(shorten("日本語", 4), "日…");
        assert_eq!(shorten("abc", 0), "");
    }
}
