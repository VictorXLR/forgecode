//! The `:dynamic` runtime option.
//!
//! Opens a full-screen, curses-style terminal window where the user chooses
//! the context and sight of a new session before it starts:
//!
//! - **Context** is what the session starts from: the agent it runs as and the
//!   token budget its conversation may reach before it is compacted.
//! - **Sight** is what the session can see and do unprompted: whether tool
//!   calls need explicit permission, and how much of a file, a search, a web
//!   page and the workspace overview each tool call or system prompt shows.
//!
//! Every choice maps onto a field of [`ForgeConfig`], so the new session is
//! simply built from an adjusted configuration. Nothing is written to disk.
//!
//! The feature is off unless `dynamic_runtime = true` is set in the config.

use std::io::{self, Stderr};

use derive_setters::Setters;
use forge_config::ForgeConfig;
use forge_domain::AgentId;
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

/// The context and sight chosen for a new session.
#[derive(Debug, Clone, PartialEq, Eq, Setters)]
#[setters(into)]
pub struct DynamicSession {
    /// Agent the new session runs as.
    pub agent: AgentId,
    /// Tokens the conversation may reach before it is compacted.
    pub token_threshold: usize,
    /// Whether tool calls need an explicit permission grant.
    pub restricted: bool,
    /// Lines a single file read shows.
    pub max_read_lines: u64,
    /// Lines a single search shows.
    pub max_search_lines: usize,
    /// Characters a single web fetch shows.
    pub max_fetch_chars: usize,
    /// File extensions listed in the workspace overview of the system prompt.
    pub max_extensions: usize,
}

impl DynamicSession {
    /// Builds the starting values from the current configuration and agent.
    ///
    /// # Arguments
    /// * `config` - Configuration the new session would otherwise start with
    /// * `agent` - Agent the new session would otherwise run as
    pub fn new(config: &ForgeConfig, agent: AgentId) -> Self {
        Self {
            agent,
            token_threshold: config
                .compact
                .as_ref()
                .and_then(|compact| compact.token_threshold)
                .unwrap_or_default(),
            restricted: config.restricted,
            max_read_lines: config.max_read_lines,
            max_search_lines: config.max_search_lines,
            max_fetch_chars: config.max_fetch_chars,
            max_extensions: config.max_extensions,
        }
    }

    /// Returns `config` with this context and sight applied.
    ///
    /// A token threshold of zero leaves the compaction threshold unset.
    ///
    /// # Arguments
    /// * `config` - Configuration to adjust
    pub fn apply(&self, mut config: ForgeConfig) -> ForgeConfig {
        let token_threshold = (self.token_threshold > 0).then_some(self.token_threshold);
        if token_threshold.is_some() || config.compact.is_some() {
            let mut compact = config.compact.take().unwrap_or_default();
            compact.token_threshold = token_threshold;
            config.compact = Some(compact);
        }
        config.restricted = self.restricted;
        config.max_read_lines = self.max_read_lines;
        config.max_search_lines = self.max_search_lines;
        config.max_fetch_chars = self.max_fetch_chars;
        config.max_extensions = self.max_extensions;
        config
    }
}

/// Which half of the window a field belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// What the session starts from.
    Context,
    /// What the session can see and do unprompted.
    Sight,
}

/// One editable row of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The agent to run as.
    Agent,
    /// The compaction token threshold.
    TokenThreshold,
    /// Whether tool calls need permission.
    Restricted,
    /// Lines per file read.
    MaxReadLines,
    /// Lines per search.
    MaxSearchLines,
    /// Characters per web fetch.
    MaxFetchChars,
    /// Extensions in the workspace overview.
    MaxExtensions,
}

impl Field {
    /// Every field, in display order.
    pub const ALL: [Field; 7] = [
        Field::Agent,
        Field::TokenThreshold,
        Field::Restricted,
        Field::MaxReadLines,
        Field::MaxSearchLines,
        Field::MaxFetchChars,
        Field::MaxExtensions,
    ];

    /// Returns the section the field is shown under.
    pub fn section(self) -> Section {
        match self {
            Field::Agent | Field::TokenThreshold => Section::Context,
            _ => Section::Sight,
        }
    }

    /// Returns the short label shown in the window.
    pub fn label(self) -> &'static str {
        match self {
            Field::Agent => "Agent",
            Field::TokenThreshold => "Compact after (tokens)",
            Field::Restricted => "Ask before tool calls",
            Field::MaxReadLines => "Lines per file read",
            Field::MaxSearchLines => "Lines per search",
            Field::MaxFetchChars => "Characters per web fetch",
            Field::MaxExtensions => "Workspace file types",
        }
    }

    /// Returns the one-line explanation shown for the selected field.
    pub fn help(self) -> &'static str {
        match self {
            Field::Agent => "The agent the new session runs as.",
            Field::TokenThreshold => {
                "How large the conversation may grow before it is compacted. 0 leaves it unset."
            }
            Field::Restricted => "When on, every tool call waits for your permission.",
            Field::MaxReadLines => "How many lines of a file one read can show.",
            Field::MaxSearchLines => "How many matching lines one search can show.",
            Field::MaxFetchChars => "How much of a web page one fetch can show.",
            Field::MaxExtensions => {
                "How many file types the workspace overview in the system prompt lists."
            }
        }
    }

    fn is_numeric(self) -> bool {
        !matches!(self, Field::Agent | Field::Restricted)
    }
}

/// What the window should do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormAction {
    /// Keep the window open.
    Continue,
    /// Close the window and start a session with these choices.
    Start(DynamicSession),
    /// Close the window without starting a session.
    Cancel,
}

/// State of the `:dynamic` window, independent of any terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicForm {
    /// Current choices.
    pub session: DynamicSession,
    /// Agents that can be chosen.
    pub agents: Vec<AgentId>,
    /// Index into [`Field::ALL`] of the selected row.
    pub selected: usize,
    /// Text typed so far while a numeric field is being edited.
    pub editing: Option<String>,
    /// Message shown when the last edit could not be used.
    pub error: Option<String>,
}

impl DynamicForm {
    /// Creates a form showing `session`, with `agents` to choose from.
    ///
    /// # Arguments
    /// * `session` - Starting choices
    /// * `agents` - Agents that can be chosen; the current agent is added if
    ///   missing
    pub fn new(session: DynamicSession, mut agents: Vec<AgentId>) -> Self {
        if !agents.contains(&session.agent) {
            agents.insert(0, session.agent.clone());
        }
        Self { session, agents, selected: 0, editing: None, error: None }
    }

    /// Returns the selected field.
    pub fn field(&self) -> Field {
        Field::ALL
            .get(self.selected)
            .copied()
            .unwrap_or(Field::Agent)
    }

    /// Returns the displayed value of `field`.
    pub fn value(&self, field: Field) -> String {
        let session = &self.session;
        match field {
            Field::Agent => session.agent.as_str().to_string(),
            Field::TokenThreshold => session.token_threshold.to_string(),
            Field::Restricted => if session.restricted { "on" } else { "off" }.to_string(),
            Field::MaxReadLines => session.max_read_lines.to_string(),
            Field::MaxSearchLines => session.max_search_lines.to_string(),
            Field::MaxFetchChars => session.max_fetch_chars.to_string(),
            Field::MaxExtensions => session.max_extensions.to_string(),
        }
    }

    /// Applies one key press and returns what the window should do next.
    ///
    /// # Arguments
    /// * `key` - The key that was pressed
    pub fn handle_key(&mut self, key: KeyEvent) -> FormAction {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return FormAction::Cancel;
        }
        if self.editing.is_some() {
            self.handle_edit_key(key);
            return FormAction::Continue;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return FormAction::Cancel,
            KeyCode::Char('s') => return FormAction::Start(self.session.clone()),
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => self.move_selection(1),
            KeyCode::Left | KeyCode::Char('h') => self.cycle(-1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => self.cycle(1),
            KeyCode::Enter => {
                if self.field().is_numeric() {
                    self.error = None;
                    self.editing = Some(self.value(self.field()));
                } else {
                    self.cycle(1);
                }
            }
            _ => {}
        }
        FormAction::Continue
    }

    fn handle_edit_key(&mut self, key: KeyEvent) {
        let Some(buffer) = self.editing.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char(c) if c.is_ascii_digit() => buffer.push(c),
            KeyCode::Backspace => {
                buffer.pop();
            }
            KeyCode::Esc => {
                self.editing = None;
                self.error = None;
            }
            KeyCode::Enter => {
                let text = buffer.clone();
                match self.commit(&text) {
                    Ok(()) => {
                        self.editing = None;
                        self.error = None;
                    }
                    Err(message) => self.error = Some(message),
                }
            }
            _ => {}
        }
    }

    fn commit(&mut self, text: &str) -> Result<(), String> {
        let field = self.field();
        let invalid = || format!("{} needs a whole number.", field.label());
        let session = &mut self.session;
        match field {
            Field::TokenThreshold => {
                session.token_threshold = text.parse().map_err(|_| invalid())?
            }
            Field::MaxReadLines => session.max_read_lines = text.parse().map_err(|_| invalid())?,
            Field::MaxSearchLines => {
                session.max_search_lines = text.parse().map_err(|_| invalid())?
            }
            Field::MaxFetchChars => {
                session.max_fetch_chars = text.parse().map_err(|_| invalid())?
            }
            Field::MaxExtensions => session.max_extensions = text.parse().map_err(|_| invalid())?,
            Field::Agent | Field::Restricted => {}
        }
        Ok(())
    }

    fn move_selection(&mut self, step: isize) {
        let len = Field::ALL.len() as isize;
        self.selected = (self.selected as isize + step).rem_euclid(len) as usize;
        self.error = None;
    }

    fn cycle(&mut self, step: isize) {
        match self.field() {
            Field::Agent if !self.agents.is_empty() => {
                let len = self.agents.len() as isize;
                let current = self
                    .agents
                    .iter()
                    .position(|agent| *agent == self.session.agent)
                    .unwrap_or_default() as isize;
                let next = (current + step).rem_euclid(len) as usize;
                if let Some(agent) = self.agents.get(next) {
                    self.session.agent = agent.clone();
                }
            }
            Field::Restricted => self.session.restricted = !self.session.restricted,
            _ => {}
        }
    }
}

/// Draws the `:dynamic` window for `form` into `frame`.
///
/// # Arguments
/// * `frame` - Frame to draw into
/// * `form` - State to draw
pub fn render(frame: &mut Frame, form: &DynamicForm) {
    let outer = Block::default()
        .borders(Borders::ALL)
        .title(" forge :dynamic  new session ");
    let inner = outer.inner(frame.area());
    frame.render_widget(outer, frame.area());

    let [context_area, sight_area, help_area] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(7),
        Constraint::Min(4),
    ])
    .areas(inner);

    render_section(frame, form, Section::Context, "Context", context_area);
    render_section(frame, form, Section::Sight, "Sight", sight_area);

    let mut help = vec![Line::from(form.field().help())];
    if let Some(error) = &form.error {
        help.push(Line::from(Span::styled(
            error.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        )));
    }
    let keys = if form.editing.is_some() {
        "type digits  enter save  esc undo"
    } else {
        "up/down move  left/right/enter change  s start session  esc cancel"
    };
    help.push(Line::from(Span::styled(
        keys,
        Style::default().add_modifier(Modifier::DIM),
    )));
    frame.render_widget(Paragraph::new(help).wrap(Wrap { trim: true }), help_area);
}

fn render_section(
    frame: &mut Frame,
    form: &DynamicForm,
    section: Section,
    title: &str,
    area: Rect,
) {
    let lines: Vec<Line> = Field::ALL
        .iter()
        .enumerate()
        .filter(|(_, field)| field.section() == section)
        .map(|(index, field)| {
            let selected = index == form.selected;
            let value = match (&form.editing, selected) {
                (Some(buffer), true) => format!("{buffer}_"),
                _ => form.value(*field),
            };
            let marker = if selected { "> " } else { "  " };
            let text = format!("{marker}{:<26}{value}", field.label());
            let style = if selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            Line::from(Span::styled(text, style))
        })
        .collect();
    let block = Block::default()
        .borders(Borders::TOP)
        .title(format!(" {title} "));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// Restores the terminal when dropped, even if the window errors out.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stderr(), LeaveAlternateScreen);
    }
}

/// Opens the `:dynamic` window on the terminal and blocks until the user
/// starts a session or cancels.
///
/// Returns the chosen context and sight, or `None` when cancelled.
///
/// # Arguments
/// * `form` - Starting state of the window
///
/// # Errors
///
/// Returns an error if the terminal cannot be put into raw mode or read from.
pub fn run(form: DynamicForm) -> anyhow::Result<Option<DynamicSession>> {
    enable_raw_mode()?;
    let _guard = TerminalGuard;
    execute!(io::stderr(), EnterAlternateScreen)?;
    let backend: CrosstermBackend<Stderr> = CrosstermBackend::new(io::stderr());
    let mut terminal = Terminal::new(backend)?;
    let result = event_loop(&mut terminal, form, || Ok(event::read()?));
    terminal.show_cursor()?;
    result
}

/// Drives `form` with events from `next_event`, redrawing after each one.
fn event_loop<B: Backend>(
    terminal: &mut Terminal<B>,
    mut form: DynamicForm,
    mut next_event: impl FnMut() -> anyhow::Result<Event>,
) -> anyhow::Result<Option<DynamicSession>>
where
    B::Error: Send + Sync + 'static,
{
    loop {
        terminal.draw(|frame| render(frame, &form))?;
        if let Event::Key(key) = next_event()?
            && key.kind == KeyEventKind::Press
        {
            match form.handle_key(key) {
                FormAction::Continue => {}
                FormAction::Start(session) => return Ok(Some(session)),
                FormAction::Cancel => return Ok(None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use forge_config::Compact;
    use pretty_assertions::assert_eq;
    use ratatui::backend::TestBackend;

    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn fixture_config() -> ForgeConfig {
        ForgeConfig {
            compact: Some(Compact::new().token_threshold(100_000usize)),
            restricted: false,
            max_read_lines: 2000,
            max_search_lines: 1000,
            max_fetch_chars: 50_000,
            max_extensions: 15,
            ..Default::default()
        }
    }

    fn fixture_form() -> DynamicForm {
        let session = DynamicSession::new(&fixture_config(), AgentId::FORGE);
        DynamicForm::new(session, vec![AgentId::FORGE, AgentId::MUSE])
    }

    #[test]
    fn test_session_new_reads_config() {
        let fixture = fixture_config();
        let actual = DynamicSession::new(&fixture, AgentId::MUSE);
        let expected = DynamicSession {
            agent: AgentId::MUSE,
            token_threshold: 100_000,
            restricted: false,
            max_read_lines: 2000,
            max_search_lines: 1000,
            max_fetch_chars: 50_000,
            max_extensions: 15,
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_session_apply_writes_config() {
        let fixture = DynamicSession::new(&fixture_config(), AgentId::FORGE)
            .token_threshold(40_000usize)
            .restricted(true)
            .max_read_lines(200u64)
            .max_search_lines(50usize)
            .max_fetch_chars(5_000usize)
            .max_extensions(3usize);
        let actual = fixture.apply(fixture_config());
        let expected = ForgeConfig {
            compact: Some(Compact::new().token_threshold(40_000usize)),
            restricted: true,
            max_read_lines: 200,
            max_search_lines: 50,
            max_fetch_chars: 5_000,
            max_extensions: 3,
            ..Default::default()
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_session_apply_zero_threshold_leaves_compaction_unset() {
        let fixture = DynamicSession::new(&ForgeConfig::default(), AgentId::FORGE);
        let actual = fixture.apply(ForgeConfig::default());
        let expected = ForgeConfig::default();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_form_adds_missing_current_agent() {
        let session = DynamicSession::new(&fixture_config(), AgentId::new("custom"));
        let actual = DynamicForm::new(session, vec![AgentId::FORGE]).agents;
        let expected = vec![AgentId::new("custom"), AgentId::FORGE];
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_form_cycles_agent_and_toggles_restricted() {
        let mut fixture = fixture_form();
        fixture.handle_key(press(KeyCode::Right));
        fixture.handle_key(press(KeyCode::Down));
        fixture.handle_key(press(KeyCode::Down));
        fixture.handle_key(press(KeyCode::Enter));
        let actual = fixture.handle_key(press(KeyCode::Char('s')));
        let expected = FormAction::Start(
            DynamicSession::new(&fixture_config(), AgentId::MUSE).restricted(true),
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_form_edits_numeric_field() {
        let mut fixture = fixture_form();
        fixture.handle_key(press(KeyCode::Up));
        fixture.handle_key(press(KeyCode::Enter));
        for _ in 0..2 {
            fixture.handle_key(press(KeyCode::Backspace));
        }
        fixture.handle_key(press(KeyCode::Char('4')));
        fixture.handle_key(press(KeyCode::Char('x')));
        fixture.handle_key(press(KeyCode::Enter));
        let actual = (fixture.editing.clone(), fixture.session.max_extensions);
        let expected = (None, 4);
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_form_rejects_empty_number_and_keeps_editing() {
        let mut fixture = fixture_form();
        fixture.handle_key(press(KeyCode::Down));
        fixture.handle_key(press(KeyCode::Enter));
        for _ in 0..6 {
            fixture.handle_key(press(KeyCode::Backspace));
        }
        fixture.handle_key(press(KeyCode::Enter));
        let actual = (
            fixture.editing.clone(),
            fixture.error.clone(),
            fixture.session.token_threshold,
        );
        let expected = (
            Some(String::new()),
            Some("Compact after (tokens) needs a whole number.".to_string()),
            100_000,
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_form_escape_while_editing_keeps_old_value() {
        let mut fixture = fixture_form();
        fixture.handle_key(press(KeyCode::Down));
        fixture.handle_key(press(KeyCode::Enter));
        fixture.handle_key(press(KeyCode::Char('9')));
        let action = fixture.handle_key(press(KeyCode::Esc));
        let actual = (
            action,
            fixture.editing.clone(),
            fixture.session.token_threshold,
        );
        let expected = (FormAction::Continue, None, 100_000);
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_form_cancels_on_escape_and_ctrl_c() {
        let mut fixture = fixture_form();
        let escape = fixture.handle_key(press(KeyCode::Esc));
        fixture.handle_key(press(KeyCode::Down));
        fixture.handle_key(press(KeyCode::Enter));
        let ctrl_c = fixture.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let actual = (escape, ctrl_c);
        let expected = (FormAction::Cancel, FormAction::Cancel);
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_event_loop_returns_started_session() {
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        let mut events = vec![
            Event::Key(press(KeyCode::Char('s'))),
            Event::Key(press(KeyCode::Right)),
        ];
        let actual =
            event_loop(&mut terminal, fixture_form(), || Ok(events.pop().unwrap())).unwrap();
        let expected = Some(DynamicSession::new(&fixture_config(), AgentId::MUSE));
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_render_shows_context_and_sight() {
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, &fixture_form()))
            .unwrap();
        let actual = terminal.backend().to_string();
        insta::assert_snapshot!(actual);
    }
}
