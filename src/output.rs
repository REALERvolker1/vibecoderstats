//! Table rendering, independent of credential and network access.
#[cfg(unix)]
use crate::clock;
use crate::{
    provider::Report,
    usage::{Reset, Window},
};

const HEADER: [&str; 4] = ["Provider", "Window", "Usage remaining", "Resets"];
const METER_WIDTH: usize = 10; // TODO: Calculate from term size
// TODO: clamp provider text with term size similarly
// TODO: clamp timestamps with term size

/// returns (y, x) window size coords
fn get_window_size_rows_cols() -> std::io::Result<(usize, usize)> {
    #[cfg(not(unix))] // TODO: cross-platform support
    return Ok((120, 80));
    #[cfg(unix)]
    {
        // Source - https://stackoverflow.com/a/1022961
        // Posted by user36457, modified by community. See post 'Timeline' for change history
        // Retrieved 2026-12-01, License - CC BY-SA 3.0
        let mut w: libc::winsize = libc::winsize::default();
        // SAFETY: we own ptr w, and we probably aren't using stdout right now
        let res = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut w) };
        if res == -1 {
            // -1 is the only error value according to ioctl(3p)
            return Err(std::io::Error::last_os_error());
        }
        Ok((w.ws_row as _, w.ws_col as _))
    }
}

pub fn pretty(reports: &[Report], windows: &[Window], theme: ThemeSelection) -> String {
    let theme = theme.theme();
    let mut groups: Vec<Vec<[String; HEADER.len()]>> = Vec::new();
    let _ = get_window_size_rows_cols(); // TODO: This should affect output

    for report in reports {
        let mut group = Vec::new();
        let mut has_usage = false;
        for window in windows {
            let usage = report.windows.iter().find(|w| w.window == *window);
            has_usage |= usage.is_some();
            group.push(match usage {
                Some(usage) => [
                    report.provider.executable().into(),
                    format!("{} ({})", window.label(), usage.name),
                    remaining_meter(usage.used_percent, METER_WIDTH),
                    reset_time(usage.resets_at.as_ref()),
                ],
                None => [
                    // TODO: In this case, just omit the field entirely
                    report.provider.executable().into(),
                    window.label().into(),
                    "—".into(),
                    "Not Exposed".into(),
                ],
            });
        }
        // A provider that failed, is not installed, or exposed none of the
        // requested windows contributes no rows at all. Error detail stays in
        // the JSON output and the exit code.
        if has_usage {
            groups.push(group);
        }
    }
    for cells in groups.iter_mut().flatten() {
        for cell in cells.iter_mut() {
            // Provider-supplied text can contain terminal control characters.
            *cell = cell.chars().filter(|c| !c.is_control()).collect();
        }
    }
    if groups.is_empty() {
        return String::new();
    }
    let mut widths = [0; HEADER.len()];
    for (width, title) in widths.iter_mut().zip(HEADER) {
        *width = title.chars().count();
    }
    for cells in groups.iter().flatten() {
        for (width, cell) in widths.iter_mut().zip(cells) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let horizontal_string = String::from(theme.horizontal);
    let rule = |left: char, middle: char, right: char| {
        let mut line = String::new();
        line.push(left);
        for (index, width) in widths.iter().enumerate() {
            if index > 0 {
                line.push(middle);
            }
            line.push_str(&horizontal_string.repeat(width + 2));
        }
        line.push(right);
        line.push('\n');
        line
    };
    let row = |cells: &[&str]| {
        let mut line = String::from(theme.vertical);
        for (cell, width) in cells.iter().zip(widths) {
            line.push(' ');
            line.push_str(cell);
            line.push_str(&" ".repeat(width - cell.chars().count()));
            line.push(' ');
            line.push(theme.vertical);
        }
        line.push('\n');
        line
    };
    // TODO: Fill in rest of theme
    let mut output = rule(theme.top_left, '┬', '╮');
    output.push_str(&row(&HEADER));
    output.push_str(&rule('├', '┼', '┤'));
    for (index, group) in groups.iter().enumerate() {
        if index > 0 {
            output.push_str(&rule('├', '┼', '┤'));
        }
        for cells in group {
            let group_refs = cells.each_ref().map(|c| c.as_str());
            output.push_str(&row(&group_refs));
        }
    }
    output.push_str(&rule('╰', '┴', '╯'));
    output
}

#[derive(Debug)]
struct Theme {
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

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum ThemeSelection {
    AsciiOnly,
    RoundedBoxDrawn,
    SquareBoxDrawn,
}
impl ThemeSelection {
    /// Returns static ref to avoid tons of memory writes (this struct is kind of big)
    pub fn theme(&self) -> &'static Theme {
        match self {
            Self::AsciiOnly => Theme {
                top_left: '+',
                // TODO: Finish
            },
            Self::RoundedBoxDrawn => &Theme {
                top_left: '╭',
                top_right: ' ',
                horizontal: '─',
                vertical: '│',
                // TODO: finish
            },
            Self::SquareBoxDrawn => Theme {}, // TODO: Square box-drawing chars
        }
    }
}
impl Default for ThemeSelection {
    fn default() -> Self {
        // Note: Square box-drawn should not be the default, uses rounded box-drawn instead
        // TODO: Query unicode support using osc? or some other protocol?
        let Some(term) = std::env::var_os("TERM").filter(|s| !s.is_empty()) else {
            return Self::AsciiOnly;
        };
        let Some(term_str) = term.to_str() else {
            return Self::AsciiOnly;
        };

        match term_str {
            "linux" => Self::AsciiOnly,
            // Xterm itself doesn't support unicode, it draws boxes. However, lots of terminals that do support unicode use this var
            "xterm-256color" => Self::RoundedBoxDrawn,
            // sensible default, terminal authors set their own TERM var nowadays
            _ => Self::RoundedBoxDrawn,
        }
    }
}

/// Remaining usage is rounded down, both in the percentage and in the meter,
/// so a full meter always means a full 100%.
fn remaining_meter(used_percent: f64, meter_width: usize) -> String {
    let remaining = (100.0 - used_percent).clamp(0.0, 100.0).floor();
    let percent = remaining as usize;
    let filled = percent / meter_width;
    format!(
        "[{}{}] {percent}%",
        "#".repeat(filled),
        "-".repeat(meter_width - filled)
    )
}

fn reset_time(reset: Option<&Reset>) -> String {
    let Some(reset) = reset else {
        return "Not Exposed".into();
    };
    #[cfg(unix)]
    if let Some(formatted) = clock::format(reset) {
        return formatted;
    }
    // Keep the provider's value visible instead of hiding a reset we could
    // not parse.
    reset.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        provider::{Provider, Status},
        usage::UsageWindow,
    };

    #[test]
    fn pretty_omits_providers_without_usage_and_strips_terminal_controls() {
        let failed = Report {
            provider: Provider::Codex,
            status: Status::Error,
            windows: vec![],
            message: Some("bad\n\x1b[31m".into()),
        };
        let working = Report {
            provider: Provider::Opencode,
            status: Status::Ok,
            windows: vec![UsageWindow {
                window: Window::Weekly,
                name: "Go".into(),
                used_percent: 66.9,
                resets_at: None,
            }],
            message: None,
        };
        let rendered = pretty(&[failed, working], &[Window::Weekly]);
        assert!(!rendered.contains("codex"));
        assert!(!rendered.contains('\x1b'));
        assert!(rendered.contains("opencode"));
        assert!(rendered.contains("[###-------] 33%"));
        assert!(rendered.contains("Not Exposed"));
        assert!(rendered.starts_with('╭'));
        assert!(rendered.ends_with("╯\n"));
    }

    #[test]
    fn pretty_rounds_down_and_separates_providers() {
        let reports = [
            Report {
                provider: Provider::Codex,
                status: Status::Ok,
                windows: vec![UsageWindow {
                    window: Window::FiveHour,
                    name: "account".into(),
                    used_percent: 0.0,
                    resets_at: None,
                }],
                message: None,
            },
            Report {
                provider: Provider::Claude,
                status: Status::Ok,
                windows: vec![UsageWindow {
                    window: Window::Weekly,
                    name: "account".into(),
                    used_percent: 99.9,
                    resets_at: None,
                }],
                message: None,
            },
        ];
        let rendered = pretty(&reports, &[Window::FiveHour, Window::Weekly]);
        assert!(rendered.contains("[##########] 100%"));
        assert!(rendered.contains("[----------] 0%"));
        // Header separator plus one separator between the two provider groups.
        assert_eq!(rendered.matches("├").count(), 2);
        assert_eq!(rendered.lines().count(), 9);
    }

    #[test]
    fn pretty_prints_nothing_when_no_provider_has_usage() {
        let failed = Report {
            provider: Provider::Codex,
            status: Status::Error,
            windows: vec![],
            message: Some("nope".into()),
        };
        assert_eq!(pretty(&[failed], &[Window::Weekly]), "");
    }
}
