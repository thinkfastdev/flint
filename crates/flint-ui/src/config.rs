//! Lightweight persistent user config (`%LOCALAPPDATA%\Flint\flint.cfg`).
//! Plain `key=value` UTF-8 format — zero serde/JSON dependencies, < 4 KB on disk.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemePref {
    System,
    Dark,
    Light,
}

impl ThemePref {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::System,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyPreset {
    AltSpace,
    CtrlShiftSpace,
    AltShiftSpace,
    WinShiftF,
}

impl HotkeyPreset {
    pub const ALL: [Self; 4] = [
        Self::AltSpace,
        Self::CtrlShiftSpace,
        Self::AltShiftSpace,
        Self::WinShiftF,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AltSpace => "Alt+Space",
            Self::CtrlShiftSpace => "Ctrl+Shift+Space",
            Self::AltShiftSpace => "Alt+Shift+Space",
            Self::WinShiftF => "Win+Shift+F",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AltSpace => "alt_space",
            Self::CtrlShiftSpace => "ctrl_shift_space",
            Self::AltShiftSpace => "alt_shift_space",
            Self::WinShiftF => "win_shift_f",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ctrl_shift_space" => Self::CtrlShiftSpace,
            "alt_shift_space" => Self::AltShiftSpace,
            "win_shift_f" => Self::WinShiftF,
            _ => Self::AltSpace,
        }
    }

    /// Returns `(win32_modifiers, virtual_key)`.
    pub fn to_win32(self) -> (u32, u32) {
        const MOD_ALT: u32 = 0x0001;
        const MOD_CONTROL: u32 = 0x0002;
        const MOD_SHIFT: u32 = 0x0004;
        const MOD_WIN: u32 = 0x0008;
        const VK_SPACE: u32 = 0x20;
        const VK_F: u32 = 0x46;
        match self {
            Self::AltSpace => (MOD_ALT, VK_SPACE),
            Self::CtrlShiftSpace => (MOD_CONTROL | MOD_SHIFT, VK_SPACE),
            Self::AltShiftSpace => (MOD_ALT | MOD_SHIFT, VK_SPACE),
            Self::WinShiftF => (MOD_WIN | MOD_SHIFT, VK_F),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub theme: ThemePref,
    pub hotkey: HotkeyPreset,
    pub show_preview: bool,
    pub start_in_table: bool,
    pub start_with_windows: bool,
    pub name_col_ratio: f32,
    pub path_col_ratio: f32,
    pub recent_queries: Vec<String>,
    pub bookmarks: Vec<String>,
    /// Local frecency table: `(full_path, open_count)` — promotes files you open often.
    pub frequent_paths: Vec<(String, u32)>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemePref::System,
            hotkey: HotkeyPreset::AltSpace,
            show_preview: false,
            start_in_table: false,
            start_with_windows: true,
            name_col_ratio: 0.34,
            path_col_ratio: 0.44,
            recent_queries: Vec::new(),
            bookmarks: Vec::new(),
            frequent_paths: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join("Flint").join("flint.cfg")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, self.serialize());
    }

    pub fn record_recent(&mut self, query: &str) {
        let q = query.trim();
        if q.len() < 2 {
            return;
        }
        self.recent_queries
            .retain(|item| !item.eq_ignore_ascii_case(q));
        self.recent_queries.insert(0, q.to_owned());
        self.recent_queries.truncate(12);
    }

    pub fn toggle_bookmark(&mut self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return false;
        }
        if let Some(pos) = self
            .bookmarks
            .iter()
            .position(|b| b.eq_ignore_ascii_case(q))
        {
            self.bookmarks.remove(pos);
            false
        } else {
            self.bookmarks.insert(0, q.to_owned());
            self.bookmarks.truncate(20);
            true
        }
    }

    pub fn record_open(&mut self, full_path: &str) {
        if full_path.is_empty() || full_path.contains('\n') || full_path.contains('\r') {
            return;
        }
        if let Some(entry) = self
            .frequent_paths
            .iter_mut()
            .find(|(p, _)| p.eq_ignore_ascii_case(full_path))
        {
            entry.1 = entry.1.saturating_add(1);
        } else {
            self.frequent_paths.push((full_path.to_owned(), 1));
        }
        self.frequent_paths
            .sort_unstable_by_key(|b| std::cmp::Reverse(b.1));
        self.frequent_paths.truncate(200);
    }

    pub fn frecency_bonus(&self, full_path: &str) -> i32 {
        self.frequent_paths
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(full_path))
            .map(|(_, c)| (*c as i32 * 40).min(400))
            .unwrap_or(0)
    }

    pub fn is_bookmarked(&self, query: &str) -> bool {
        let q = query.trim();
        !q.is_empty() && self.bookmarks.iter().any(|b| b.eq_ignore_ascii_case(q))
    }

    fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "theme" => cfg.theme = ThemePref::parse(v),
                "hotkey" => cfg.hotkey = HotkeyPreset::parse(v),
                "show_preview" => cfg.show_preview = v == "1" || v.eq_ignore_ascii_case("true"),
                "start_in_table" => cfg.start_in_table = v == "1" || v.eq_ignore_ascii_case("true"),
                "start_with_windows" => {
                    cfg.start_with_windows = v == "1" || v.eq_ignore_ascii_case("true")
                }
                "name_col_ratio" => {
                    if let Ok(r) = v.parse::<f32>() {
                        cfg.name_col_ratio = r.clamp(0.15, 0.60);
                    }
                }
                "path_col_ratio" => {
                    if let Ok(r) = v.parse::<f32>() {
                        cfg.path_col_ratio = r.clamp(0.15, 0.65);
                    }
                }
                "recent" if !v.is_empty() && cfg.recent_queries.len() < 12 => {
                    cfg.recent_queries.push(v.to_owned());
                }
                "bookmark" if !v.is_empty() && cfg.bookmarks.len() < 20 => {
                    cfg.bookmarks.push(v.to_owned());
                }
                "freq" if cfg.frequent_paths.len() < 200 => {
                    if let Some((cnt_s, path)) = v.split_once('|')
                        && let Ok(cnt) = cnt_s.parse::<u32>()
                        && !path.is_empty()
                    {
                        cfg.frequent_paths.push((path.to_owned(), cnt));
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    fn serialize(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("theme={}\n", self.theme.as_str()));
        out.push_str(&format!("hotkey={}\n", self.hotkey.as_str()));
        out.push_str(&format!("show_preview={}\n", u8::from(self.show_preview)));
        out.push_str(&format!(
            "start_in_table={}\n",
            u8::from(self.start_in_table)
        ));
        out.push_str(&format!(
            "start_with_windows={}\n",
            u8::from(self.start_with_windows)
        ));
        out.push_str(&format!("name_col_ratio={:.3}\n", self.name_col_ratio));
        out.push_str(&format!("path_col_ratio={:.3}\n", self.path_col_ratio));
        for r in &self.recent_queries {
            if !r.contains('\n') && !r.contains('\r') {
                out.push_str(&format!("recent={r}\n"));
            }
        }
        for b in &self.bookmarks {
            if !b.contains('\n') && !b.contains('\r') {
                out.push_str(&format!("bookmark={b}\n"));
            }
        }
        for (p, cnt) in &self.frequent_paths {
            if !p.contains('\n') && !p.contains('\r') {
                out.push_str(&format!("freq={cnt}|{p}\n"));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_bookmarks() {
        let mut cfg = AppConfig {
            theme: ThemePref::Light,
            hotkey: HotkeyPreset::CtrlShiftSpace,
            show_preview: true,
            ..Default::default()
        };
        cfg.record_recent("cargo.toml");
        cfg.record_recent("ext:rs");
        assert!(cfg.toggle_bookmark("ext:rs main"));
        assert!(cfg.is_bookmarked("ext:rs main"));
        cfg.record_open(r"E:\Coding\FileSearch\Cargo.toml");
        cfg.record_open(r"E:\Coding\FileSearch\Cargo.toml");

        let parsed = AppConfig::parse(&cfg.serialize());
        assert_eq!(parsed.theme, ThemePref::Light);
        assert_eq!(parsed.hotkey, HotkeyPreset::CtrlShiftSpace);
        assert!(parsed.show_preview);
        assert!(parsed.start_with_windows);
        assert_eq!(parsed.recent_queries, vec!["ext:rs", "cargo.toml"]);
        assert_eq!(parsed.bookmarks, vec!["ext:rs main"]);
        assert_eq!(
            parsed.frecency_bonus(r"E:\Coding\FileSearch\Cargo.toml"),
            80
        );
    }
}
