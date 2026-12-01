//! Table rendering, independent of credential and network access.
#[cfg(unix)]
use crate::clock;
use crate::{
    provider::Report,
    usage::{Reset, Window},
};

const HEADER: [&str; 4] = ["Provider", "Window", "Usage remaining", "Resets"];
const METER_WIDTH: usize = 10;

pub fn pretty(reports: &[Report], windows: &[Window]) -> String {
    let mut groups: Vec<Vec<[String; 4]>> = Vec::new();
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
                    remaining_meter(usage.used_percent),
                    reset_time(usage.resets_at.as_ref()),
                ],
                None => [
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
    let mut widths = [0; 4];
    for (width, title) in widths.iter_mut().zip(HEADER) {
        *width = title.chars().count();
    }
    for cells in groups.iter().flatten() {
        for (width, cell) in widths.iter_mut().zip(cells) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let rule = |left: char, middle: char, right: char| {
        let mut line = String::new();
        line.push(left);
        for (index, width) in widths.iter().enumerate() {
            if index > 0 {
                line.push(middle);
            }
            line.push_str(&"─".repeat(width + 2));
        }
        line.push(right);
        line.push('\n');
        line
    };
    let row = |cells: &[String; 4]| {
        let mut line = String::from("│");
        for (cell, width) in cells.iter().zip(widths) {
            line.push(' ');
            line.push_str(cell);
            line.push_str(&" ".repeat(width - cell.chars().count()));
            line.push_str(" │");
        }
        line.push('\n');
        line
    };
    let header = HEADER.map(str::to_owned);
    let mut output = rule('╭', '┬', '╮');
    output.push_str(&row(&header));
    output.push_str(&rule('├', '┼', '┤'));
    for (index, group) in groups.iter().enumerate() {
        if index > 0 {
            output.push_str(&rule('├', '┼', '┤'));
        }
        for cells in group {
            output.push_str(&row(cells));
        }
    }
    output.push_str(&rule('╰', '┴', '╯'));
    output
}

/// Remaining usage is rounded down, both in the percentage and in the meter,
/// so a full meter always means a full 100%.
fn remaining_meter(used_percent: f64) -> String {
    let remaining = (100.0 - used_percent).clamp(0.0, 100.0).floor();
    let percent = remaining as usize;
    let filled = percent / METER_WIDTH;
    format!(
        "[{}{}] {percent}%",
        "#".repeat(filled),
        "-".repeat(METER_WIDTH - filled)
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
