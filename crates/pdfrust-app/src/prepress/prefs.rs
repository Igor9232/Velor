//! What the print-production tools remember between runs: the ICC
//! profiles chosen for soft proofing (most recent first) and the unit of
//! the rulers. Kept in `prepress.txt` next to the settings, read and
//! written only when the settings are (`settings::persists`, not in the
//! automation modes and tests).

use std::path::PathBuf;
use std::sync::Mutex;

/// Unit of the rulers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RulerUnit {
    #[default]
    Mm,
    Pt,
    In,
}

impl RulerUnit {
    pub const ALL: [RulerUnit; 3] = [RulerUnit::Mm, RulerUnit::Pt, RulerUnit::In];

    pub fn code(self) -> &'static str {
        match self {
            RulerUnit::Mm => "mm",
            RulerUnit::Pt => "pt",
            RulerUnit::In => "in",
        }
    }

    fn from_code(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|u| u.code() == s)
    }

    /// Units per point.
    pub fn per_pt(self) -> f64 {
        match self {
            RulerUnit::Mm => 25.4 / 72.0,
            RulerUnit::Pt => 1.0,
            RulerUnit::In => 1.0 / 72.0,
        }
    }
}

/// Profiles remembered at most.
pub const MAX_RECENT: usize = 6;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prefs {
    /// ICC profiles chosen for soft proofing, most recent first.
    pub recent_profiles: Vec<PathBuf>,
    pub ruler_unit: RulerUnit,
}

impl Prefs {
    pub fn format(&self) -> String {
        let mut s = String::from("# Velor print production (key=value)\n");
        s.push_str(&format!("ruler_unit={}\n", self.ruler_unit.code()));
        for p in &self.recent_profiles {
            s.push_str(&format!("profile={}\n", p.display()));
        }
        s
    }

    /// What can be read of `text`; the rest stays at its default.
    pub fn parse(text: &str) -> Self {
        let mut p = Prefs::default();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "ruler_unit" => {
                    if let Some(u) = RulerUnit::from_code(v.trim()) {
                        p.ruler_unit = u;
                    }
                }
                "profile" if !v.trim().is_empty() && p.recent_profiles.len() < MAX_RECENT => p.recent_profiles.push(PathBuf::from(v.trim())),
                _ => {}
            }
        }
        p
    }

    /// `path` becomes the most recent profile.
    pub fn add_recent(&mut self, path: PathBuf) {
        self.recent_profiles.retain(|p| !same_path(p, &path));
        self.recent_profiles.insert(0, path);
        self.recent_profiles.truncate(MAX_RECENT);
    }
}

fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

fn file() -> Option<PathBuf> {
    if !crate::settings::persists() {
        return None;
    }
    Some(crate::previews::data_root()?.join("prepress.txt"))
}

static STATE: Mutex<Option<Prefs>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Prefs) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let p = g.get_or_insert_with(|| file().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| Prefs::parse(&t)).unwrap_or_default());
    f(p)
}

pub fn get() -> Prefs {
    with(|p| p.clone())
}

/// Change the preferences (and save them when settings are saved).
pub fn update(f: impl FnOnce(&mut Prefs)) {
    let text = with(|p| {
        f(p);
        p.format()
    });
    if let Some(path) = file() {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, &text)?;
            std::fs::rename(&tmp, &path).inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
        };
        if let Err(e) = write() {
            log::warn!("could not save the print production preferences {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_recent_list() {
        let mut p = Prefs { ruler_unit: RulerUnit::In, ..Default::default() };
        for i in 0..8 {
            p.add_recent(PathBuf::from(format!(r"C:\p\{i}.icc")));
        }
        assert_eq!(p.recent_profiles.len(), MAX_RECENT);
        assert_eq!(p.recent_profiles[0], PathBuf::from(r"C:\p\7.icc"));
        // Choosing one again moves it to the front (case does not matter).
        p.add_recent(PathBuf::from(r"c:\P\5.ICC"));
        assert_eq!(p.recent_profiles.len(), MAX_RECENT);
        assert_eq!(p.recent_profiles[0], PathBuf::from(r"c:\P\5.ICC"));
        let q = Prefs::parse(&p.format());
        assert_eq!(q, p);
        // Damage means defaults.
        let d = Prefs::parse("ruler_unit=furlong\nprofile=\nnonsense");
        assert_eq!(d, Prefs::default());
        assert!((RulerUnit::Mm.per_pt() * 72.0 - 25.4).abs() < 1e-12);
    }
}
