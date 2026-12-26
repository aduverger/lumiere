use std::collections::{BTreeMap, HashMap, HashSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;

use crate::ui::state::FocusedPanel;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBind {
    pub key: String,
    pub description: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBindSection {
    pub title: &'static str,
    pub bindings: Vec<KeyBind>,
}

pub const HELP_TAB_DIFF: usize = 1;
pub const HELP_TAB_SIDEBAR: usize = 2;

pub fn help_initial_tab(focused_panel: FocusedPanel) -> usize {
    match focused_panel {
        FocusedPanel::Sidebar => HELP_TAB_SIDEBAR,
        FocusedPanel::DiffView => HELP_TAB_DIFF,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Quit,
    ToggleSidebar,
    FocusSidebar,
    FocusDiff,
    PrevFile,
    NextFile,
    FilePicker,
    ToggleUnviewedOnly,
    Refresh,
    Compare,
    SwitchRepo,
    ChooseAgent,
    EditFile,
    OpenInBrowser,
    PrevCommit,
    NextCommit,
    Help,
    ScrollDown,
    ScrollUp,
    ScrollLeft,
    ScrollRight,
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
    JumpTop,
    JumpBottom,
    PrevHunk,
    NextHunk,
    LineSelect,
    ToggleHunkViewed,
    ToggleViewed,
    ToggleHunksOnly,
    ToggleWatch,
    OldOnly,
    NewOnly,
    #[serde(alias = "side_by_side")]
    ToggleLayout,
    Clear,
    Open,
    Search,
    GlobalSearch,
    NextMatch,
    PrevMatch,
    Comment,
    DiscardDraft,
    ResolveThread,
    ThreadsInbox,
    SendComments,
    ProjectionPicker,
    ProjectionDiff,
    PrevProjection,
    NextProjection,
}

impl Action {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Quit => "quit",
            Self::ToggleSidebar => "toggle_sidebar",
            Self::FocusSidebar => "focus_sidebar",
            Self::FocusDiff => "focus_diff",
            Self::PrevFile => "prev_file",
            Self::NextFile => "next_file",
            Self::FilePicker => "file_picker",
            Self::ToggleUnviewedOnly => "toggle_unviewed_only",
            Self::Refresh => "refresh",
            Self::Compare => "compare",
            Self::SwitchRepo => "switch_repo",
            Self::ChooseAgent => "choose_agent",
            Self::EditFile => "edit_file",
            Self::OpenInBrowser => "open_in_browser",
            Self::PrevCommit => "prev_commit",
            Self::NextCommit => "next_commit",
            Self::Help => "help",
            Self::ScrollDown => "scroll_down",
            Self::ScrollUp => "scroll_up",
            Self::ScrollLeft => "scroll_left",
            Self::ScrollRight => "scroll_right",
            Self::HalfPageDown => "half_page_down",
            Self::HalfPageUp => "half_page_up",
            Self::PageDown => "page_down",
            Self::PageUp => "page_up",
            Self::JumpTop => "jump_top",
            Self::JumpBottom => "jump_bottom",
            Self::PrevHunk => "prev_hunk",
            Self::NextHunk => "next_hunk",
            Self::LineSelect => "line_select",
            Self::ToggleHunkViewed => "toggle_hunk_viewed",
            Self::ToggleViewed => "toggle_viewed",
            Self::ToggleHunksOnly => "toggle_hunks_only",
            Self::ToggleWatch => "toggle_watch",
            Self::OldOnly => "old_only",
            Self::NewOnly => "new_only",
            Self::ToggleLayout => "toggle_layout",
            Self::Clear => "clear",
            Self::Open => "open",
            Self::Search => "search",
            Self::GlobalSearch => "global_search",
            Self::NextMatch => "next_match",
            Self::PrevMatch => "prev_match",
            Self::Comment => "comment",
            Self::DiscardDraft => "discard_draft",
            Self::ResolveThread => "resolve_thread",
            Self::ThreadsInbox => "threads_inbox",
            Self::SendComments => "send_comments",
            Self::ProjectionPicker => "projection_picker",
            Self::ProjectionDiff => "projection_diff",
            Self::PrevProjection => "prev_projection",
            Self::NextProjection => "next_projection",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    pub fn from_event(key: KeyEvent) -> Self {
        normalize_chord(key.code, key.modifiers)
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut rest = raw;
        let mut modifiers = KeyModifiers::NONE;

        while let Some((prefix, tail)) = split_modifier_prefix(rest) {
            if modifiers.contains(prefix) {
                return Err(format!("duplicate modifier in key '{raw}'"));
            }
            modifiers |= prefix;
            rest = tail;
        }

        if rest.is_empty() {
            return Err(format!("missing key after modifier in '{raw}'"));
        }

        let code = parse_key_code(rest, raw)?;
        Ok(normalize_chord(code, modifiers))
    }

    pub fn display_label(self) -> String {
        let mut out = String::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            out.push_str("ctrl+");
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            out.push_str("alt+");
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            out.push_str("shift+");
        }
        match self.code {
            KeyCode::Char(' ') => out.push_str("space"),
            KeyCode::Char(c) => out.push(c),
            KeyCode::Enter => out.push_str("enter"),
            KeyCode::Tab => out.push_str("tab"),
            KeyCode::BackTab => out.push_str("shift+tab"),
            KeyCode::Esc => out.push_str("esc"),
            KeyCode::Backspace => out.push_str("backspace"),
            KeyCode::Delete => out.push_str("del"),
            KeyCode::Up => out.push_str("up"),
            KeyCode::Down => out.push_str("down"),
            KeyCode::Left => out.push_str("left"),
            KeyCode::Right => out.push_str("right"),
            KeyCode::Home => out.push_str("home"),
            KeyCode::End => out.push_str("end"),
            KeyCode::PageUp => out.push_str("pgup"),
            KeyCode::PageDown => out.push_str("pgdn"),
            KeyCode::F(n) => {
                out.push('f');
                out.push_str(&n.to_string());
            }
            _ => out.push('?'),
        }
        out
    }
}

fn split_modifier_prefix(s: &str) -> Option<(KeyModifiers, &str)> {
    let plus = s.find('+')?;
    if plus == 0 {
        return None;
    }
    let head = &s[..plus];
    let tail = &s[plus + 1..];
    let modifier = if head.eq_ignore_ascii_case("ctrl") || head.eq_ignore_ascii_case("control") {
        KeyModifiers::CONTROL
    } else if head.eq_ignore_ascii_case("alt")
        || head.eq_ignore_ascii_case("opt")
        || head.eq_ignore_ascii_case("option")
    {
        KeyModifiers::ALT
    } else if head.eq_ignore_ascii_case("shift") {
        KeyModifiers::SHIFT
    } else {
        return None;
    };
    Some((modifier, tail))
}

fn parse_key_code(token: &str, raw: &str) -> Result<KeyCode, String> {
    let mut chars = token.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(KeyCode::Char(c));
    }
    match token.to_ascii_lowercase().as_str() {
        "space" => Ok(KeyCode::Char(' ')),
        "enter" | "return" | "cr" => Ok(KeyCode::Enter),
        "tab" => Ok(KeyCode::Tab),
        "backtab" => Ok(KeyCode::BackTab),
        "esc" | "escape" => Ok(KeyCode::Esc),
        "backspace" | "bs" => Ok(KeyCode::Backspace),
        "delete" | "del" => Ok(KeyCode::Delete),
        "up" => Ok(KeyCode::Up),
        "down" => Ok(KeyCode::Down),
        "left" => Ok(KeyCode::Left),
        "right" => Ok(KeyCode::Right),
        "home" => Ok(KeyCode::Home),
        "end" => Ok(KeyCode::End),
        "pgup" | "pageup" | "page_up" => Ok(KeyCode::PageUp),
        "pgdn" | "pagedown" | "page_down" => Ok(KeyCode::PageDown),
        lower => {
            if let Some(num) = lower.strip_prefix('f') {
                if let Ok(n @ 1..=12) = num.parse::<u8>() {
                    return Ok(KeyCode::F(n));
                }
            }
            Err(format!("unknown key '{raw}'"))
        }
    }
}

fn normalize_chord(code: KeyCode, modifiers: KeyModifiers) -> KeyChord {
    match code {
        KeyCode::Tab if modifiers.contains(KeyModifiers::SHIFT) => KeyChord {
            code: KeyCode::BackTab,
            modifiers: modifiers - KeyModifiers::SHIFT,
        },
        KeyCode::BackTab => KeyChord {
            code: KeyCode::BackTab,
            modifiers: modifiers - KeyModifiers::SHIFT,
        },
        KeyCode::Char(mut c) => {
            if modifiers.contains(KeyModifiers::SHIFT) && c.is_ascii_lowercase() {
                c = c.to_ascii_uppercase();
            }
            if modifiers.contains(KeyModifiers::CONTROL) && c.is_ascii_uppercase() {
                c = c.to_ascii_lowercase();
            }
            KeyChord {
                code: KeyCode::Char(c),
                modifiers: modifiers - KeyModifiers::SHIFT,
            }
        }
        other => KeyChord {
            code: other,
            modifiers,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyBinding {
    Single(KeyChord),
    Sequence(KeyChord, KeyChord),
}

impl KeyBinding {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw == " " {
            return Err("use 'space' to bind the spacebar, or \"\" / [] to unbind".to_string());
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty key binding".to_string());
        }
        if trimmed == "gg" {
            let g = chord_char('g');
            return Ok(Self::Sequence(g, g));
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        match parts.as_slice() {
            [single] => Ok(Self::Single(KeyChord::parse(single)?)),
            [first, second] => Ok(Self::Sequence(
                KeyChord::parse(first)?,
                KeyChord::parse(second)?,
            )),
            _ => Err(format!(
                "key sequence '{raw}' can have at most 2 keys (e.g. 'g g')"
            )),
        }
    }

    pub fn display_label(self) -> String {
        match self {
            Self::Single(chord) => chord.display_label(),
            Self::Sequence(first, second) => match (first, second) {
                (
                    KeyChord {
                        code: KeyCode::Char(a),
                        modifiers: KeyModifiers::NONE,
                    },
                    KeyChord {
                        code: KeyCode::Char(b),
                        modifiers: KeyModifiers::NONE,
                    },
                ) if a != ' ' && b != ' ' => format!("{a}{b}"),
                _ => format!("{} {}", first.display_label(), second.display_label()),
            },
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum KeyBindingSpec {
    Single(String),
    Multiple(Vec<String>),
}

impl KeyBindingSpec {
    pub fn parse(&self) -> Result<Vec<KeyBinding>, String> {
        match self {
            Self::Single(raw) => {
                if raw.is_empty() {
                    Ok(Vec::new())
                } else {
                    Ok(vec![KeyBinding::parse(raw)?])
                }
            }
            Self::Multiple(list) => list.iter().map(|raw| KeyBinding::parse(raw)).collect(),
        }
    }
}

const fn chord(code: KeyCode, modifiers: KeyModifiers) -> KeyChord {
    KeyChord { code, modifiers }
}

const fn chord_char(c: char) -> KeyChord {
    chord(KeyCode::Char(c), KeyModifiers::NONE)
}

const fn single_char(c: char) -> KeyBinding {
    KeyBinding::Single(chord_char(c))
}

const fn single_ctrl(c: char) -> KeyBinding {
    KeyBinding::Single(chord(KeyCode::Char(c), KeyModifiers::CONTROL))
}

const fn single_alt(code: KeyCode) -> KeyBinding {
    KeyBinding::Single(chord(code, KeyModifiers::ALT))
}

const fn single_code(code: KeyCode) -> KeyBinding {
    KeyBinding::Single(chord(code, KeyModifiers::NONE))
}

const fn seq_chars(first: char, second: char) -> KeyBinding {
    KeyBinding::Sequence(chord_char(first), chord_char(second))
}

const DEFAULT_BINDINGS: &[(Action, &[KeyBinding])] = &[
    (Action::Quit, &[single_char('q'), single_ctrl('c')]),
    (Action::ToggleSidebar, &[single_code(KeyCode::Tab)]),
    (Action::FocusSidebar, &[single_char('1')]),
    (Action::FocusDiff, &[single_char('2')]),
    (
        Action::PrevFile,
        &[single_char('{'), single_alt(KeyCode::Up)],
    ),
    (
        Action::NextFile,
        &[single_char('}'), single_alt(KeyCode::Down)],
    ),
    (Action::FilePicker, &[single_ctrl('p')]),
    (Action::ToggleUnviewedOnly, &[single_char('u')]),
    (Action::Refresh, &[single_char('r')]),
    (Action::Compare, &[single_char('C')]),
    (Action::SwitchRepo, &[single_char('R')]),
    (Action::ChooseAgent, &[single_char('A')]),
    (Action::EditFile, &[single_char('e')]),
    (Action::OpenInBrowser, &[single_char('o')]),
    (Action::PrevCommit, &[single_ctrl('h')]),
    (Action::NextCommit, &[single_ctrl('l')]),
    (Action::Help, &[single_char('?')]),
    (
        Action::ScrollDown,
        &[single_char('j'), single_code(KeyCode::Down)],
    ),
    (
        Action::ScrollUp,
        &[single_char('k'), single_code(KeyCode::Up)],
    ),
    (
        Action::ScrollLeft,
        &[single_char('h'), single_code(KeyCode::Left)],
    ),
    (
        Action::ScrollRight,
        &[single_char('l'), single_code(KeyCode::Right)],
    ),
    (Action::HalfPageDown, &[single_ctrl('d')]),
    (Action::HalfPageUp, &[single_ctrl('u')]),
    (Action::PageDown, &[single_code(KeyCode::PageDown)]),
    (Action::PageUp, &[single_code(KeyCode::PageUp)]),
    (
        Action::JumpTop,
        &[seq_chars('g', 'g'), single_code(KeyCode::Home)],
    ),
    (
        Action::JumpBottom,
        &[single_char('G'), single_code(KeyCode::End)],
    ),
    (Action::PrevHunk, &[single_char('[')]),
    (Action::NextHunk, &[single_char(']')]),
    (Action::LineSelect, &[single_char('v'), single_char('V')]),
    (Action::ToggleHunkViewed, &[single_char('m')]),
    (Action::ToggleViewed, &[single_char(' ')]),
    (Action::ToggleHunksOnly, &[single_char('z')]),
    (Action::ToggleWatch, &[single_char('w')]),
    (Action::OldOnly, &[single_char('0')]),
    (Action::NewOnly, &[single_char('-')]),
    (Action::ToggleLayout, &[single_char('=')]),
    (Action::Clear, &[single_code(KeyCode::Esc)]),
    (Action::Open, &[single_code(KeyCode::Enter)]),
    (Action::Search, &[single_char('/')]),
    (Action::GlobalSearch, &[single_ctrl('f')]),
    (Action::NextMatch, &[single_char('n')]),
    (Action::PrevMatch, &[single_char('N')]),
    (Action::Comment, &[single_char('i')]),
    (Action::DiscardDraft, &[single_char('d')]),
    (Action::ResolveThread, &[single_char('x')]),
    (Action::ThreadsInbox, &[single_char('I')]),
    (Action::SendComments, &[single_char('s')]),
    (Action::ProjectionPicker, &[single_char('P')]),
    (Action::ProjectionDiff, &[single_char('D')]),
    (Action::PrevProjection, &[single_char(',')]),
    (Action::NextProjection, &[single_char('.')]),
];

#[derive(Clone, Debug)]
pub struct KeyMap {
    bindings: HashMap<Action, Vec<KeyBinding>>,
    single: HashMap<KeyChord, Action>,
    sequences: HashMap<(KeyChord, KeyChord), Action>,
    sequence_prefixes: HashSet<KeyChord>,
}

impl Default for KeyMap {
    fn default() -> Self {
        let mut map = Self {
            bindings: DEFAULT_BINDINGS
                .iter()
                .map(|&(action, keys)| (action, keys.to_vec()))
                .collect(),
            single: HashMap::new(),
            sequences: HashMap::new(),
            sequence_prefixes: HashSet::new(),
        };
        let empty = HashSet::new();
        let _ = map.rebuild_tables(&empty);
        map
    }
}

impl KeyMap {
    pub fn with_overrides(overrides: &BTreeMap<Action, KeyBindingSpec>) -> Result<Self, String> {
        let mut map = Self::default();
        if overrides.is_empty() {
            return Ok(map);
        }

        let mut user_actions = HashSet::with_capacity(overrides.len());
        for (&action, spec) in overrides {
            let parsed = spec
                .parse()
                .map_err(|err| format!("keys.{}: {err}", action.name()))?;
            let mut deduped = Vec::with_capacity(parsed.len());
            for binding in parsed {
                if !deduped.contains(&binding) {
                    deduped.push(binding);
                }
            }
            map.bindings.insert(action, deduped);
            user_actions.insert(action);
        }

        map.rebuild_tables(&user_actions)?;
        Ok(map)
    }

    fn rebuild_tables(&mut self, user_actions: &HashSet<Action>) -> Result<(), String> {
        self.single.clear();
        self.sequences.clear();
        self.sequence_prefixes.clear();

        let mut user_list: Vec<Action> = user_actions.iter().copied().collect();
        user_list.sort();
        for action in user_list {
            let keys = self.bindings.get(&action).cloned().unwrap_or_default();
            for binding in keys {
                self.insert_binding_strict(action, binding)?;
            }
        }

        for &(action, _) in DEFAULT_BINDINGS {
            if user_actions.contains(&action) {
                continue;
            }
            let keys = self.bindings.get(&action).cloned().unwrap_or_default();
            let mut kept = Vec::with_capacity(keys.len());
            for binding in keys {
                if self.try_insert_default_binding(action, binding) {
                    kept.push(binding);
                }
            }
            self.bindings.insert(action, kept);
        }

        Ok(())
    }

    fn insert_binding_strict(&mut self, action: Action, binding: KeyBinding) -> Result<(), String> {
        match binding {
            KeyBinding::Single(chord) => {
                if let Some(&other) = self.single.get(&chord) {
                    return Err(format!(
                        "key '{}' is bound to both '{}' and '{}'",
                        chord.display_label(),
                        other.name(),
                        action.name()
                    ));
                }
                if self.sequence_prefixes.contains(&chord) {
                    return Err(format!(
                        "key '{}' for '{}' conflicts with a key sequence starting with '{}'",
                        chord.display_label(),
                        action.name(),
                        chord.display_label()
                    ));
                }
                self.single.insert(chord, action);
            }
            KeyBinding::Sequence(first, second) => {
                if let Some(&other) = self.single.get(&first) {
                    return Err(format!(
                        "sequence '{}' for '{}' conflicts with key '{}' bound to '{}'",
                        binding.display_label(),
                        action.name(),
                        first.display_label(),
                        other.name()
                    ));
                }
                if let Some(&other) = self.sequences.get(&(first, second)) {
                    return Err(format!(
                        "key sequence '{}' is bound to both '{}' and '{}'",
                        binding.display_label(),
                        other.name(),
                        action.name()
                    ));
                }
                self.sequence_prefixes.insert(first);
                self.sequences.insert((first, second), action);
            }
        }
        Ok(())
    }

    fn try_insert_default_binding(&mut self, action: Action, binding: KeyBinding) -> bool {
        match binding {
            KeyBinding::Single(chord) => {
                if self.single.contains_key(&chord) || self.sequence_prefixes.contains(&chord) {
                    return false;
                }
                self.single.insert(chord, action);
                true
            }
            KeyBinding::Sequence(first, second) => {
                if self.single.contains_key(&first) || self.sequences.contains_key(&(first, second))
                {
                    return false;
                }
                self.sequence_prefixes.insert(first);
                self.sequences.insert((first, second), action);
                true
            }
        }
    }

    pub fn resolve(&self, pending: &mut Option<KeyChord>, key: KeyEvent) -> Option<Action> {
        let chord = KeyChord::from_event(key);
        if let Some(first) = pending.take() {
            if let Some(&action) = self.sequences.get(&(first, chord)) {
                return Some(action);
            }
        }
        if self.sequence_prefixes.contains(&chord) {
            *pending = Some(chord);
            return None;
        }
        self.single.get(&chord).copied()
    }

    pub fn primary_key(&self, action: Action) -> Option<String> {
        self.bindings
            .get(&action)
            .and_then(|keys| keys.first())
            .map(|b| b.display_label())
    }

    pub fn display_for(&self, action: Action) -> String {
        let Some(keys) = self.bindings.get(&action).filter(|k| !k.is_empty()) else {
            return "(unbound)".to_string();
        };
        keys.iter()
            .map(|b| b.display_label())
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn display_pair(&self, first: Action, second: Action) -> String {
        format!("{} / {}", self.display_for(first), self.display_for(second))
    }

    fn display_triple(&self, a: Action, b: Action, c: Action) -> String {
        format!(
            "{} / {} / {}",
            self.display_for(a),
            self.display_for(b),
            self.display_for(c)
        )
    }

    fn help_one(&self, action: Action, description: &'static str) -> KeyBind {
        KeyBind {
            key: self.display_for(action),
            description,
        }
    }

    fn help_pair(&self, first: Action, second: Action, description: &'static str) -> KeyBind {
        KeyBind {
            key: self.display_pair(first, second),
            description,
        }
    }

    pub fn help_sections(&self, projections_enabled: bool) -> Vec<KeyBindSection> {
        let mut sections = vec![
            self.help_general_section(),
            self.help_diff_section(),
            self.help_sidebar_section(),
            self.help_search_section(),
            self.help_threads_section(),
        ];
        if projections_enabled {
            sections.push(self.help_projections_section());
        }
        sections
    }

    fn help_projections_section(&self) -> KeyBindSection {
        KeyBindSection {
            title: "Projections",
            bindings: vec![
                self.help_one(Action::ProjectionPicker, "Switch view (Code Diff / Impact)"),
                self.help_pair(
                    Action::PrevProjection,
                    Action::NextProjection,
                    "Previous / next view",
                ),
                self.help_one(
                    Action::ProjectionDiff,
                    "Toggle Impact call graph / filtered code diff",
                ),
                self.help_pair(
                    Action::PrevHunk,
                    Action::NextHunk,
                    "Focus prev / next card in call graph",
                ),
                self.help_one(
                    Action::ToggleHunksOnly,
                    "This tier's hunks / full file (in filtered diff)",
                ),
            ],
        }
    }

    fn help_general_section(&self) -> KeyBindSection {
        KeyBindSection {
            title: "General",
            bindings: vec![
                self.help_one(Action::Quit, "Quit"),
                self.help_one(Action::ToggleSidebar, "Toggle sidebar"),
                self.help_pair(
                    Action::FocusSidebar,
                    Action::FocusDiff,
                    "Focus sidebar / diff",
                ),
                self.help_pair(Action::PrevFile, Action::NextFile, "Previous / next file"),
                self.help_one(Action::FilePicker, "Open file picker"),
                self.help_one(
                    Action::ToggleUnviewedOnly,
                    "Unviewed files only / all files",
                ),
                self.help_one(Action::Refresh, "Refresh diff / PR"),
                self.help_one(Action::Compare, "Compare branches / commits"),
                self.help_one(Action::SwitchRepo, "Switch repository (workspace folder)"),
                self.help_one(
                    Action::ChooseAgent,
                    "Choose the agent that answers comments",
                ),
                self.help_one(Action::EditFile, "Edit file (at hunk line if focused)"),
                self.help_one(Action::OpenInBrowser, "Open file in browser (PR mode)"),
                self.help_pair(
                    Action::PrevCommit,
                    Action::NextCommit,
                    "Prev / next commit (stacked)",
                ),
                self.help_one(Action::Help, "Show keybindings"),
            ],
        }
    }

    fn help_diff_section(&self) -> KeyBindSection {
        KeyBindSection {
            title: "Diff",
            bindings: vec![
                self.help_pair(Action::ScrollDown, Action::ScrollUp, "Scroll vertically"),
                self.help_pair(
                    Action::ScrollLeft,
                    Action::ScrollRight,
                    "Scroll horizontally",
                ),
                self.help_pair(
                    Action::HalfPageDown,
                    Action::HalfPageUp,
                    "Scroll half page down / up",
                ),
                self.help_pair(
                    Action::PageDown,
                    Action::PageUp,
                    "Scroll full page down / up",
                ),
                self.help_pair(Action::JumpTop, Action::JumpBottom, "Jump to top / bottom"),
                self.help_pair(
                    Action::PrevHunk,
                    Action::NextHunk,
                    "Focus prev / next hunk or thread",
                ),
                self.help_one(
                    Action::LineSelect,
                    "Select lines (v or J/K for range, tab side)",
                ),
                self.help_one(Action::ToggleHunkViewed, "Mark hunk viewed & next hunk"),
                self.help_one(Action::ToggleViewed, "Mark file viewed & next file"),
                self.help_one(Action::ToggleHunksOnly, "Hunks only / full file"),
                self.help_one(Action::ToggleWatch, "Toggle watch mode"),
                KeyBind {
                    key: self.display_triple(
                        Action::OldOnly,
                        Action::NewOnly,
                        Action::ToggleLayout,
                    ),
                    description: "Old only / new only / toggle split-unified",
                },
                self.help_one(Action::Clear, "Clear selection or search"),
            ],
        }
    }

    fn help_sidebar_section(&self) -> KeyBindSection {
        KeyBindSection {
            title: "Sidebar",
            bindings: vec![
                self.help_pair(Action::ScrollDown, Action::ScrollUp, "Navigate files"),
                self.help_pair(
                    Action::ScrollLeft,
                    Action::ScrollRight,
                    "Scroll horizontally",
                ),
                self.help_pair(Action::JumpTop, Action::JumpBottom, "Jump to top / bottom"),
                self.help_one(Action::Open, "Open file in diff view / toggle directory"),
                self.help_one(Action::ToggleViewed, "Toggle file or folder as viewed"),
                self.help_one(
                    Action::ToggleUnviewedOnly,
                    "Unviewed files only / all files",
                ),
            ],
        }
    }

    fn help_search_section(&self) -> KeyBindSection {
        KeyBindSection {
            title: "Search",
            bindings: vec![
                self.help_one(Action::Search, "In-file incremental search"),
                self.help_one(
                    Action::GlobalSearch,
                    "Global fuzzy search (all files, with preview)",
                ),
                self.help_pair(
                    Action::NextMatch,
                    Action::PrevMatch,
                    "Next / previous match (in-file)",
                ),
                self.help_one(Action::Clear, "Cancel or clear search"),
            ],
        }
    }

    fn help_threads_section(&self) -> KeyBindSection {
        KeyBindSection {
            title: "Threads",
            bindings: vec![
                self.help_one(
                    Action::Comment,
                    "Comment on selection / hunk / file, or reply",
                ),
                self.help_one(
                    Action::Open,
                    "Open thread ([/] switch, or resume draft; send when typing)",
                ),
                self.help_one(Action::DiscardDraft, "Discard draft on focused thread"),
                self.help_one(Action::ResolveThread, "Resolve / reopen the thread here"),
                self.help_one(
                    Action::ThreadsInbox,
                    "Threads inbox (tab/1-3 tabs, enter open, g jump, x resolve, m read, d del)",
                ),
                self.help_one(
                    Action::SendComments,
                    "Send queued comments (exports if no agent)",
                ),
                KeyBind {
                    key: "alt+enter / ctrl+s".to_string(),
                    description: "In a comment: save and queue",
                },
                KeyBind {
                    key: "shift+enter / ctrl+j".to_string(),
                    description: "In a comment: new line",
                },
                KeyBind {
                    key: "esc / ctrl+c".to_string(),
                    description: "In a comment: save draft (or cancel) / discard",
                },
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn test_key_chord_parse_and_normalization() {
        assert_eq!(
            KeyChord::parse("ctrl+c").unwrap(),
            KeyChord::from_event(press(KeyCode::Char('c'), KeyModifiers::CONTROL))
        );
        assert_eq!(
            KeyChord::parse("opt+down").unwrap(),
            KeyChord::from_event(press(KeyCode::Down, KeyModifiers::ALT))
        );
        assert_eq!(
            KeyChord::parse("C").unwrap(),
            KeyChord::from_event(press(KeyCode::Char('C'), KeyModifiers::SHIFT))
        );
        assert_eq!(
            KeyChord::parse("shift+c").unwrap(),
            KeyChord::from_event(press(KeyCode::Char('C'), KeyModifiers::NONE))
        );
        assert_eq!(
            KeyChord::parse("space").unwrap(),
            KeyChord::from_event(press(KeyCode::Char(' '), KeyModifiers::NONE))
        );
        assert_eq!(
            KeyChord::parse("shift+tab").unwrap(),
            KeyChord::from_event(press(KeyCode::BackTab, KeyModifiers::SHIFT))
        );
        assert_eq!(
            KeyChord::parse("shift+tab").unwrap(),
            KeyChord::from_event(press(KeyCode::Tab, KeyModifiers::SHIFT))
        );
        assert_eq!(
            KeyChord::parse("alt+A").unwrap(),
            KeyChord::from_event(press(
                KeyCode::Char('a'),
                KeyModifiers::ALT | KeyModifiers::SHIFT
            ))
        );
        assert_eq!(
            KeyChord::parse("ctrl+c").unwrap(),
            KeyChord::from_event(press(
                KeyCode::Char('C'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            ))
        );
        assert_eq!(
            KeyChord::parse("ctrl++").unwrap(),
            KeyChord {
                code: KeyCode::Char('+'),
                modifiers: KeyModifiers::CONTROL,
            }
        );

        assert!(KeyChord::parse("bogus").is_err());
        assert!(KeyChord::parse("ctrl+").is_err());
        assert!(KeyChord::parse("ctrl+ctrl+a").is_err());
    }

    #[test]
    fn test_keymap_resolves_sequences_and_user_overrides() {
        let mut overrides = BTreeMap::new();
        overrides.insert(Action::Compare, KeyBindingSpec::Single("r".to_string()));
        overrides.insert(Action::JumpTop, KeyBindingSpec::Single("g t".to_string()));
        overrides.insert(Action::OpenInBrowser, KeyBindingSpec::Multiple(vec![]));

        let keymap = KeyMap::with_overrides(&overrides).expect("valid overrides");
        let mut pending = None;

        // User override steals 'r' cleanly from default Refresh.
        assert_eq!(
            keymap.resolve(&mut pending, press(KeyCode::Char('r'), KeyModifiers::NONE)),
            Some(Action::Compare)
        );
        assert_eq!(keymap.display_for(Action::Refresh), "(unbound)");
        assert_eq!(keymap.display_for(Action::OpenInBrowser), "(unbound)");

        // Custom 2-key sequence 'g t'.
        assert_eq!(
            keymap.resolve(&mut pending, press(KeyCode::Char('g'), KeyModifiers::NONE)),
            None
        );
        assert!(pending.is_some());
        assert_eq!(
            keymap.resolve(&mut pending, press(KeyCode::Char('t'), KeyModifiers::NONE)),
            Some(Action::JumpTop)
        );
        assert!(pending.is_none());

        // Broken sequence falls through to single-key binding.
        assert_eq!(
            keymap.resolve(&mut pending, press(KeyCode::Char('g'), KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            keymap.resolve(&mut pending, press(KeyCode::Char('q'), KeyModifiers::NONE)),
            Some(Action::Quit)
        );

        let legacy: BTreeMap<Action, KeyBindingSpec> =
            toml::from_str("side_by_side = \"u\"").expect("legacy side_by_side alias parses");
        assert!(legacy.contains_key(&Action::ToggleLayout));
    }

    #[test]
    fn test_keymap_rejects_conflicting_user_bindings() {
        let mut dup = BTreeMap::new();
        dup.insert(Action::Compare, KeyBindingSpec::Single("b".to_string()));
        dup.insert(Action::Refresh, KeyBindingSpec::Single("b".to_string()));
        assert!(KeyMap::with_overrides(&dup).is_err());

        let mut prefix_conflict = BTreeMap::new();
        prefix_conflict.insert(Action::Compare, KeyBindingSpec::Single("g".to_string()));
        prefix_conflict.insert(Action::JumpTop, KeyBindingSpec::Single("g g".to_string()));
        assert!(KeyMap::with_overrides(&prefix_conflict).is_err());
    }
}
