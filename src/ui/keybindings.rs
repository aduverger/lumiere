use crate::ui::state::FocusedPanel;

#[derive(Clone)]
pub struct KeyBind {
    pub key: &'static str,
    pub description: &'static str,
}

#[derive(Clone)]
pub struct KeyBindSection {
    pub title: &'static str,
    pub bindings: Vec<KeyBind>,
}

const fn bind(key: &'static str, description: &'static str) -> KeyBind {
    KeyBind { key, description }
}

pub const HELP_TAB_DIFF: usize = 1;
pub const HELP_TAB_SIDEBAR: usize = 2;

pub fn help_initial_tab(focused_panel: FocusedPanel) -> usize {
    match focused_panel {
        FocusedPanel::Sidebar => HELP_TAB_SIDEBAR,
        FocusedPanel::DiffView => HELP_TAB_DIFF,
    }
}

pub fn help_sections() -> Vec<KeyBindSection> {
    vec![
        KeyBindSection {
            title: "General",
            bindings: vec![
                bind("q / ctrl+c", "Quit"),
                bind("tab", "Toggle sidebar"),
                bind("1 / 2", "Focus sidebar / diff"),
                bind("{ / } or opt+up/down", "Previous / next file"),
                bind("ctrl+p", "Open file picker"),
                bind("u", "Unviewed files only / all files"),
                bind("r", "Refresh diff / PR"),
                bind("C", "Compare branches / commits"),
                bind("R", "Switch repository (workspace folder)"),
                bind("A", "Choose the agent that answers comments"),
                bind("e", "Edit file (at hunk line if focused)"),
                bind("o", "Open file in browser (PR mode)"),
                bind("ctrl+h / ctrl+l", "Prev / next commit (stacked)"),
                bind("?", "Show keybindings"),
            ],
        },
        KeyBindSection {
            title: "Diff",
            bindings: vec![
                bind("j/k or down/up", "Scroll vertically"),
                bind("h/l or left/right", "Scroll horizontally"),
                bind("ctrl+d / ctrl+u", "Scroll half page down / up"),
                bind("pgdn / pgup", "Scroll full page down / up"),
                bind("gg / G or home/end", "Jump to top / bottom"),
                bind("[ / ]", "Focus prev / next hunk or thread"),
                bind("v", "Select lines (v or J/K for range, tab side)"),
                bind("y", "Copy selection (or filename)"),
                bind("m", "Mark hunk viewed & next hunk"),
                bind("space", "Mark file viewed & next file"),
                bind("z", "Hunks only / full file"),
                bind("w", "Toggle watch mode"),
                bind("0 / - / =", "Old only / new only / side-by-side"),
                bind("esc", "Clear selection or search"),
            ],
        },
        KeyBindSection {
            title: "Sidebar",
            bindings: vec![
                bind("j/k or down/up", "Navigate files"),
                bind("h/l or left/right", "Scroll horizontally"),
                bind("gg / G or home/end", "Jump to top / bottom"),
                bind("enter", "Open file in diff view / toggle directory"),
                bind("space", "Toggle file or folder as viewed"),
                bind("u", "Unviewed files only / all files"),
            ],
        },
        KeyBindSection {
            title: "Search",
            bindings: vec![
                bind("/", "In-file incremental search"),
                bind("ctrl+f", "Global fuzzy search (all files, with preview)"),
                bind("n / N", "Next / previous match (in-file)"),
                bind("esc / ctrl+c", "Cancel or clear search"),
            ],
        },
        KeyBindSection {
            title: "Threads",
            bindings: vec![
                bind("i", "Comment on selection / hunk / file, or reply"),
                bind(
                    "enter",
                    "Open thread ([/] switch, or resume draft; send when typing)",
                ),
                bind("d", "Discard draft on focused thread"),
                bind("x", "Resolve / reopen the thread here"),
                bind(
                    "I",
                    "Threads inbox (tab/1-3 tabs, enter open, g jump, x resolve, m read, d del)",
                ),
                bind("s", "Send queued comments (exports if no agent)"),
                bind("alt+enter / ctrl+s", "In a comment: save and queue"),
                bind("shift+enter / ctrl+j", "In a comment: new line"),
                bind(
                    "esc / ctrl+c",
                    "In a comment: save draft (or cancel) / discard",
                ),
            ],
        },
    ]
}
