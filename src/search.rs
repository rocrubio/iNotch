//! The Settings window's search: page names and setting names.

use crate::notch::PANELS;

/// Page names, in sidebar order.
pub const PAGES: [&str; 8] = [
    "General",
    "Appearance",
    "Panels",
    "Weather",
    "Ask Matthew",
    "Clipboard",
    "Notifications",
    "About",
];

const PANELS_PAGE: usize = 2;

/// The setting names on each page, as their rows are labelled. The Panels page's
/// rows are the panels themselves.
const SETTINGS: &[(usize, &str)] = &[
    (0, "Notch visibility"),
    (0, "Hide while music plays"),
    (0, "Start with Windows"),
    (0, "Show icon in the system tray"),
    (0, "Keyboard shortcut"),
    (1, "Notch"),
    (1, "Colours"),
    (1, "Accent colour"),
    (1, "Overview clock"),
    (PANELS_PAGE, "Panel order"),
    (3, "City"),
    (3, "Units"),
    (4, "Provider"),
    (4, "Base URL"),
    (4, "API key"),
    (4, "Model"),
    (4, "Effort"),
    (4, "Permanent chat"),
    (5, "History"),
    (5, "Pinned"),
    (6, "Notification access"),
    (7, "Version"),
    (7, "User interface"),
    (7, "Icons"),
    (7, "License"),
];

/// A match: the page, and the setting's name (empty when the page's name matched).
#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub page: usize,
    pub setting: &'static str,
}

/// Pages and settings whose name contains `query`, ignoring case, page by page.
pub fn search(query: &str) -> Vec<Hit> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let matches = |name: &str| name.to_lowercase().contains(&query);
    let mut hits = Vec::new();
    for (page, name) in PAGES.iter().enumerate() {
        if matches(name) {
            hits.push(Hit { page, setting: "" });
        }
        let panels = PANELS.iter().map(|p| (PANELS_PAGE, p.label));
        for (_, setting) in SETTINGS
            .iter()
            .copied()
            .chain(panels)
            .filter(|&(p, setting)| p == page && matches(setting))
        {
            hits.push(Hit { page, setting });
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_pages_and_settings_ignoring_case() {
        assert_eq!(search(""), []);
        assert_eq!(search("   "), []);
        assert_eq!(search("zzz"), []);
        assert_eq!(search("APPEAR"), [Hit { page: 1, setting: "" }]);
        assert_eq!(
            search(" hide while "),
            [Hit {
                page: 0,
                setting: "Hide while music plays"
            }]
        );
        assert_eq!(
            search("shelf"),
            [Hit {
                page: 2,
                setting: "Shelf"
            }]
        );
        let weather = search("weather");
        assert_eq!(
            weather[0],
            Hit {
                page: 2,
                setting: "Weather"
            }
        );
        assert_eq!(weather[1], Hit { page: 3, setting: "" });
    }

    #[test]
    fn every_indexed_setting_is_on_the_settings_window() {
        let ui = include_str!("../ui/settings.slint");
        for (_, setting) in SETTINGS.iter().filter(|(p, _)| *p != PANELS_PAGE) {
            assert!(ui.contains(&format!("label: \"{setting}\"")), "{setting}");
        }
        for page in PAGES {
            assert!(ui.contains(&format!("\"{page}\"")), "{page}");
        }
    }
}
