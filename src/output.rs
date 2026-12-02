//! Table rendering, independent of credential, network, and clockless
//! platforms alike.
use crate::clock;
use crate::{
    provider::Report,
    usage::{Reset, Window},
};
use smallvec::SmallVec;
use std::fmt::Write as _;

const HEADER: [&str; 4] = ["Provider", "Window", "Usage remaining", "Resets"];
const NOT_EXPOSED: &str = "Not Exposed";
/// Assumed width when output is not a terminal (pipes, tests). Matches the
/// classic terminal default.
const DEFAULT_TERM_COLS: usize = 80;
const METER_WIDTH: usize = 10;
const MIN_METER_WIDTH: usize = 3;
/// Width of a fully-labeled meter cell (`[##########] 100%`) beyond the
/// meter bar itself: both end glyphs, one space, and `100%`.
const METER_CELL_OVERHEAD: usize = 7;
const MIN_NAME_WIDTH: usize = 8;
const MIN_RESETS_WIDTH: usize = 4;
const COLS: usize = HEADER.len();
const PROVIDER_COL: usize = 0;
const NAME_COL: usize = 1;
const METER_COL: usize = 2;
const RESETS_COL: usize = 3;

/// Terminal width for layout; the classic default when output is not a
/// queryable terminal (pipes, redirects, tests).
fn terminal_cols() -> usize {
    terminal_size::terminal_size()
        .map(|(terminal_size::Width(w), _)| w as usize)
        .unwrap_or(DEFAULT_TERM_COLS)
}

#[derive(Debug)]
pub struct Theme {
    pub top_left: char,
    pub top_right: char,
    pub horizontal: char,
    pub vertical: char,

    pub horizontal_down: char,
    pub horizontal_up: char,
    pub cross: char,
    pub vertical_down: char,
    pub vertical_up: char,
    pub bottom_left: char,
    pub bottom_right: char,

    pub meter_start: char,
    pub meter_end: char,
    pub meter_full: char,
    pub meter_empty: char,
}

const ASCII: Theme = Theme {
    top_left: '+',
    top_right: '+',
    horizontal: '-',
    vertical: '|',
    horizontal_down: '+',
    horizontal_up: '+',
    cross: '+',
    vertical_down: '+',
    vertical_up: '+',
    bottom_left: '+',
    bottom_right: '+',
    meter_start: '[',
    meter_end: ']',
    meter_full: '#',
    meter_empty: '-',
};
const ROUNDED: Theme = Theme {
    top_left: '╭',
    top_right: '╮',
    horizontal: '─',
    vertical: '│',
    horizontal_down: '┬',
    horizontal_up: '┴',
    cross: '┼',
    vertical_down: '├',
    vertical_up: '┤',
    bottom_left: '╰',
    bottom_right: '╯',
    meter_start: '(',
    meter_end: ')',
    meter_full: '▰',
    meter_empty: '▱',
};
const SQUARE: Theme = Theme {
    top_left: '┌',
    top_right: '┐',
    horizontal: '─',
    vertical: '│',
    horizontal_down: '┬',
    horizontal_up: '┴',
    cross: '┼',
    vertical_down: '├',
    vertical_up: '┤',
    bottom_left: '└',
    bottom_right: '┘',
    meter_start: '[',
    meter_end: ']',
    meter_full: '■',
    meter_empty: '·',
};

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum ThemeSelection {
    AsciiOnly,
    RoundedBoxDrawn,
    SquareBoxDrawn,
}
impl ThemeSelection {
    /// Returns static ref to avoid constructing the theme on each call.
    pub fn theme(&self) -> &'static Theme {
        match self {
            Self::AsciiOnly => &ASCII,
            Self::RoundedBoxDrawn => &ROUNDED,
            Self::SquareBoxDrawn => &SQUARE,
        }
    }
}
impl ThemeSelection {
    /// Unicode support from a TERM value: the linux console draws boxes,
    // terminals that set their own TERM are assumed capable.
    pub fn from_term(term: Option<&str>) -> Self {
        match term {
            // The linux console has no Unicode glyph coverage.
            Some("linux") => Self::AsciiOnly,
            // Terminal authors set their own TERM nowadays; assume
            // anything else can draw box glyphs.
            Some(_) => Self::RoundedBoxDrawn,
            None => Self::AsciiOnly,
        }
    }
}

impl Default for ThemeSelection {
    fn default() -> Self {
        // Unicode support comes from TERM instead of an OSC query: OSC
        // replies are asynchronous, unreliable in pipes, and would hang
        // status-line usage where output is not a terminal. TERM is wrong
        // only for exotic setups, where --theme is the override.
        let term = std::env::var_os("TERM");
        Self::from_term(term.as_deref().and_then(std::ffi::OsStr::to_str))
    }
}

/// One rendered table row. Cells are stored pre-sanitized; the meter is
/// regenerated at the final fitted width instead of being stored, so narrow
/// terminals do not need a second formatting pass over the report.
struct Row {
    provider: String,
    name: String,
    used: f64,
    reset: String,
}

/// Remaining usage is rounded down, both in the percentage and in the meter,
/// so a full meter always means a full 100%.
fn write_meter(out: &mut String, used_percent: f64, width: usize, theme: &Theme) {
    let remaining = (100.0 - used_percent).clamp(0.0, 100.0).floor();
    let percent = remaining as usize;
    let filled = (percent / width).min(width);
    out.push(theme.meter_start);
    for _ in 0..filled {
        out.push(theme.meter_full);
    }
    for _ in filled..width {
        out.push(theme.meter_empty);
    }
    out.push(theme.meter_end);
    // String's fmt::Write never fails.
    let _ = write!(out, " {percent}%");
}

fn reset_time(reset: Option<&Reset>) -> String {
    let Some(reset) = reset else {
        return NOT_EXPOSED.into();
    };
    if let Some(formatted) = clock::format(reset) {
        return formatted;
    }
    // Keep the provider's value visible instead of hiding a reset we could
    // not parse.
    reset.to_string()
}

fn char_len(cell: &str) -> usize {
    cell.chars().count()
}

/// Shrink columns to fit the terminal, sacrificing in priority order: meter
/// width, then window names, then reset times. Provider names are short and
/// never sacrificed. If even the minimums exceed the terminal, the table
/// simply stays wider than it.
fn fit(widths: &mut [usize; COLS], cols: usize) {
    let total = |w: &[usize; COLS]| w.iter().sum::<usize>() + w.len() * 3 + 1;
    while total(widths) > cols && widths[METER_COL] > MIN_METER_WIDTH + METER_CELL_OVERHEAD {
        widths[METER_COL] -= 1;
    }
    while total(widths) > cols && widths[NAME_COL] > MIN_NAME_WIDTH {
        widths[NAME_COL] -= 1;
    }
    while total(widths) > cols && widths[RESETS_COL] > MIN_RESETS_WIDTH {
        widths[RESETS_COL] -= 1;
    }
}

pub fn pretty(reports: &[Report], windows: &[Window], theme: ThemeSelection) -> String {
    let theme = theme.theme();
    let cols = terminal_cols();

    // Windows the provider does not expose are omitted entirely: a present
    // window is data, an absent one is absence, and "—" rows carried no
    // information. Providers with no exposed windows contribute no rows.
    // A provider has at most one row per requested window (three), and
    // there are at most four providers: both levels stay inline.
    let mut groups: SmallVec<[SmallVec<[Row; 3]>; 4]> = SmallVec::new();
    for report in reports {
        let mut rows: SmallVec<[Row; 3]> = SmallVec::new();
        for window in windows {
            let Some(usage) = report.windows.iter().find(|w| w.window == *window) else {
                continue;
            };
            // Provider-supplied text can contain terminal control characters.
            let mut name = format!("{} ({})", window.label(), usage.name);
            name.retain(|c| !c.is_control());
            let mut reset = reset_time(usage.resets_at.as_ref());
            reset.retain(|c| !c.is_control());
            rows.push(Row {
                provider: report.provider.name(),
                name,
                used: usage.used_percent,
                reset,
            });
        }
        if !rows.is_empty() {
            groups.push(rows);
        }
    }
    if groups.is_empty() {
        return String::new();
    }

    let mut widths = [0; COLS];
    for (width, title) in widths.iter_mut().zip(HEADER) {
        *width = char_len(title);
    }
    for row in groups.iter().flatten() {
        widths[PROVIDER_COL] = widths[PROVIDER_COL].max(char_len(&row.provider));
        widths[NAME_COL] = widths[NAME_COL].max(char_len(&row.name));
        widths[METER_COL] = METER_WIDTH + METER_CELL_OVERHEAD;
        widths[RESETS_COL] = widths[RESETS_COL].max(char_len(&row.reset));
    }
    fit(&mut widths, cols);
    let meter_width = widths[METER_COL] - METER_CELL_OVERHEAD;

    // Everything renders into one buffer sized up front: rules and rows are
    // appended in place rather than built as separate strings.
    let line_width = widths.iter().sum::<usize>() + widths.len() * 3 + 1;
    let row_count: usize = groups.iter().map(|group| group.len()).sum();
    let rule_count = 3 + groups.len() - 1;
    let mut out = String::with_capacity(line_width * (row_count + rule_count));

    write_rule(
        &mut out,
        theme,
        &widths,
        theme.top_left,
        theme.horizontal_down,
        theme.top_right,
    );
    write_row(&mut out, theme, &widths, HEADER);
    write_rule(
        &mut out,
        theme,
        &widths,
        theme.vertical_down,
        theme.cross,
        theme.vertical_up,
    );
    let mut meter = String::with_capacity(widths[METER_COL]);
    for (index, group) in groups.iter().enumerate() {
        if index > 0 {
            write_rule(
                &mut out,
                theme,
                &widths,
                theme.vertical_down,
                theme.cross,
                theme.vertical_up,
            );
        }
        for row in group {
            meter.clear();
            write_meter(&mut meter, row.used, meter_width, theme);
            write_row(
                &mut out,
                theme,
                &widths,
                [&row.provider, &row.name, &meter, &row.reset],
            );
        }
    }
    write_rule(
        &mut out,
        theme,
        &widths,
        theme.bottom_left,
        theme.horizontal_up,
        theme.bottom_right,
    );
    out
}

fn write_rule(
    out: &mut String,
    theme: &Theme,
    widths: &[usize; COLS],
    left: char,
    middle: char,
    right: char,
) {
    out.push(left);
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            out.push(middle);
        }
        for _ in 0..width + 2 {
            out.push(theme.horizontal);
        }
    }
    out.push(right);
    out.push('\n');
}

fn write_row(out: &mut String, theme: &Theme, widths: &[usize; COLS], cells: [&str; COLS]) {
    for (cell, width) in cells.iter().zip(widths) {
        out.push(theme.vertical);
        out.push(' ');
        for c in cell.chars().take(*width) {
            out.push(c);
        }
        for _ in char_len(cell)..*width {
            out.push(' ');
        }
        out.push(' ');
    }
    out.push(theme.vertical);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        provider::{Provider, Status},
        usage::UsageWindow,
    };

    fn report(provider: Provider, windows: Vec<UsageWindow>) -> Report {
        Report {
            provider,
            status: if windows.is_empty() {
                Status::Error
            } else {
                Status::Ok
            },
            windows: windows.into(),
            message: None,
        }
    }

    fn window(kind: Window, name: &str, used_percent: f64) -> UsageWindow {
        UsageWindow {
            window: kind,
            name: name.into(),
            used_percent,
            resets_at: None,
        }
    }

    #[test]
    fn pretty_omits_absent_providers_and_strips_terminal_controls() {
        let mut failed = report(Provider::Codex, vec![]);
        failed.message = Some("bad\n\x1b[31m".into());
        let working = report(Provider::Opencode, vec![window(Window::Weekly, "Go", 66.9)]);
        let rendered = pretty(
            &[failed, working],
            &[Window::Weekly],
            ThemeSelection::RoundedBoxDrawn,
        );
        assert!(!rendered.contains("codex"));
        assert!(!rendered.contains('\x1b'));
        assert!(rendered.contains("opencode"));
        assert!(rendered.contains("(▰▰▰▱▱▱▱▱▱▱) 33%"));
        assert!(rendered.starts_with('╭'));
        assert!(rendered.ends_with("╯\n"));
    }

    #[test]
    fn pretty_omits_windows_the_provider_does_not_expose() {
        let reports = [report(
            Provider::Codex,
            vec![window(Window::FiveHour, "account", 50.0)],
        )];
        let rendered = pretty(
            &reports,
            &[Window::FiveHour, Window::Weekly, Window::Monthly],
            ThemeSelection::AsciiOnly,
        );
        assert!(rendered.contains("5hr"));
        assert!(!rendered.contains("weekly"));
        assert!(!rendered.contains("monthly"));
    }

    #[test]
    fn pretty_rounds_down_and_separates_providers() {
        let reports = [
            report(
                Provider::Codex,
                vec![window(Window::FiveHour, "account", 0.0)],
            ),
            report(
                Provider::Claude,
                vec![window(Window::Weekly, "account", 99.9)],
            ),
        ];
        let rendered = pretty(
            &reports,
            &[Window::FiveHour, Window::Weekly],
            ThemeSelection::AsciiOnly,
        );
        assert!(rendered.contains("[##########] 100%"));
        assert!(rendered.contains("[----------] 0%"));
        assert!(rendered.starts_with('+'));
        assert!(rendered.ends_with("+\n"));
        // Top rule, header, separator, two rows with a group separator, bottom.
        assert_eq!(rendered.lines().count(), 7);
    }

    #[test]
    fn pretty_prints_nothing_when_no_provider_has_usage() {
        let failed = report(Provider::Codex, vec![]);
        assert_eq!(
            pretty(&[failed], &[Window::Weekly], ThemeSelection::SquareBoxDrawn),
            ""
        );
    }

    #[test]
    fn theme_detection_follows_term_and_stays_testable() {
        assert!(matches!(
            ThemeSelection::from_term(Some("linux")),
            ThemeSelection::AsciiOnly
        ));
        // Terminal authors set their own TERM nowadays; xterm included.
        assert!(matches!(
            ThemeSelection::from_term(Some("xterm-256color")),
            ThemeSelection::RoundedBoxDrawn
        ));
        assert!(matches!(
            ThemeSelection::from_term(Some("wezterm-20240203")),
            ThemeSelection::RoundedBoxDrawn
        ));
        assert!(matches!(
            ThemeSelection::from_term(None),
            ThemeSelection::AsciiOnly
        ));
    }

    #[test]
    fn fit_shrinks_the_meter_first_then_names_and_resets() {
        let mut wide = [8, 20, METER_WIDTH + METER_CELL_OVERHEAD, 19];
        fit(&mut wide, 60);
        assert_eq!(wide[NAME_COL], 10);
        assert_eq!(wide[METER_COL], 10);
        fit(&mut wide, 40);
        // Even a 40-column terminal cannot fit the minimums; stop there
        // instead of destroying the table.
        assert_eq!(
            wide,
            [
                8,
                MIN_NAME_WIDTH,
                MIN_METER_WIDTH + METER_CELL_OVERHEAD,
                MIN_RESETS_WIDTH
            ]
        );
    }
}
